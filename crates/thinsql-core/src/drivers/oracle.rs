//! Oracle 驱动（官方 `oracledb` thin，无需 Instant Client）。
//!
//! schema 对应 Oracle 的 owner/user；标识符用双引号；行编辑走显式事务。

use std::io::Read;
use std::time::Instant;

use oracledb::{
    connect, Config, Connection, Cursor, DbError, Error as OraError, ErrorKind as OraErrorKind,
    JsonValue, Metadata, OracleNumber, OracleTimestamp, Row, DB_TYPE_BFILE, DB_TYPE_BINARY_DOUBLE,
    DB_TYPE_BINARY_FLOAT, DB_TYPE_BLOB, DB_TYPE_BOOLEAN, DB_TYPE_CHAR, DB_TYPE_CLOB, DB_TYPE_DATE,
    DB_TYPE_JSON, DB_TYPE_LONG, DB_TYPE_LONG_NVARCHAR, DB_TYPE_LONG_RAW, DB_TYPE_NCHAR,
    DB_TYPE_NCLOB, DB_TYPE_NUMBER, DB_TYPE_NVARCHAR, DB_TYPE_RAW, DB_TYPE_ROWID, DB_TYPE_TIMESTAMP,
    DB_TYPE_TIMESTAMP_LTZ, DB_TYPE_TIMESTAMP_TZ, DB_TYPE_UROWID, DB_TYPE_VARCHAR,
};

use crate::error::{Error, ErrorKind, ServerError};
use crate::model::{
    ApplyOutcome, ColumnMeta, ColumnOp, ColumnSpec, ConnectionConfig, DriverKind, ForeignKeyMeta,
    IndexColumn, IndexKind, IndexMeta, IndexOp, IndexOrder, ObjectKind, ObjectMeta, Page,
    QueryResult, ResultColumn, RowChange, SchemaMeta, StructureChange, TableKind, TableMeta,
    TableRef,
};
use crate::provider::{self, CancelToken, Capabilities, DatabaseProvider, EscapeStyle};
use crate::value::{sql_literal, Value};

pub struct OracleProvider {
    conn: Option<Connection>,
}

impl Default for OracleProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl OracleProvider {
    pub fn new() -> Self {
        Self { conn: None }
    }

    fn conn(&mut self) -> Result<&Connection, Error> {
        self.conn
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Network, "连接尚未建立"))
    }

}

/// 拼 Easy Connect：`host:port/service`。
pub(crate) fn build_connect_string(host: &str, port: u16, service: &str) -> String {
    format!("{host}:{port}/{service}")
}

fn map_oracle_error(err: OraError) -> Error {
    match err.kind() {
        OraErrorKind::DbError(db) => map_db_error(db),
        OraErrorKind::DeadConnection | OraErrorKind::NotConnected => {
            Error::with_source(ErrorKind::Network, "与 Oracle 的连接已关闭", err)
        }
        OraErrorKind::CallTimeoutExceeded => {
            Error::with_source(ErrorKind::Timeout, "Oracle 调用超时", err)
        }
        OraErrorKind::InvalidConnectString(_, _)
        | OraErrorKind::InvalidServiceName(_, _, _, _)
        | OraErrorKind::InvalidSid(_, _, _, _)
        | OraErrorKind::NoConnectString
        | OraErrorKind::NoCredentials => {
            Error::with_source(ErrorKind::Config, format!("Oracle 连接配置错误: {err}"), err)
        }
        OraErrorKind::ListenerRefusedConnection(_, _, _, _) | OraErrorKind::TlsOperation => {
            Error::with_source(ErrorKind::Network, format!("无法连接 Oracle: {err}"), err)
        }
        _ => Error::with_source(
            ErrorKind::Protocol,
            format!("Oracle 协议错误: {err}"),
            err,
        ),
    }
}

fn map_db_error(db: &DbError) -> Error {
    let code = db.code();
    let kind = match code {
        // ORA-01017 / 01005 / 1018 等认证失败
        1005 | 1017 | 1018 | 28000 | 28001 | 28040 => ErrorKind::Auth,
        // 服务名/SID 无效
        12505 | 12514 => ErrorKind::UnknownDatabase,
        _ => ErrorKind::ServerError,
    };
    Error::from_server(
        kind,
        ServerError {
            code: Some(format!("ORA-{code:05}")),
            sql_state: None,
            message: db.message().to_string(),
            position: Some(db.offset() as u32),
        },
    )
}

fn convert_row(row: &Row) -> Vec<Value> {
    row.columns()
        .iter()
        .enumerate()
        .map(|(idx, meta)| convert_cell(row, idx, meta))
        .collect()
}

fn convert_cell(row: &Row, idx: usize, meta: &Metadata) -> Value {
    let db_type = meta.db_type();

    if db_type == DB_TYPE_NUMBER {
        return match row.get::<Option<OracleNumber>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(n)) => number_to_value(&n),
            Err(err) => {
                tracing::warn!(error = %err, "读取 NUMBER 失败");
                Value::Text("<number: 读取失败>".into())
            }
        };
    }

    if db_type == DB_TYPE_BINARY_DOUBLE || db_type == DB_TYPE_BINARY_FLOAT {
        return match row.get::<Option<f64>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(v)) => Value::Float(v),
            Err(_) => match row.get::<Option<f32>>(idx) {
                Ok(None) => Value::Null,
                Ok(Some(v)) => Value::Float(v as f64),
                Err(err) => {
                    tracing::warn!(error = %err, "读取浮点失败");
                    Value::Text("<float: 读取失败>".into())
                }
            },
        };
    }

    if db_type == DB_TYPE_BOOLEAN {
        return match row.get::<Option<bool>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(v)) => Value::Bool(v),
            Err(err) => {
                tracing::warn!(error = %err, "读取 BOOLEAN 失败");
                Value::Text("<bool: 读取失败>".into())
            }
        };
    }

    if matches!(
        db_type,
        DB_TYPE_DATE
            | DB_TYPE_TIMESTAMP
            | DB_TYPE_TIMESTAMP_TZ
            | DB_TYPE_TIMESTAMP_LTZ
    ) {
        return match row.get::<Option<OracleTimestamp>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(ts)) => timestamp_to_value(&ts),
            Err(err) => {
                tracing::warn!(error = %err, "读取时间失败");
                Value::Text("<timestamp: 读取失败>".into())
            }
        };
    }

    if matches!(
        db_type,
        DB_TYPE_RAW | DB_TYPE_LONG_RAW | DB_TYPE_BLOB | DB_TYPE_BFILE
    ) {
        return match row.get::<Option<Vec<u8>>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(bytes)) => Value::Bytes(bytes),
            Err(_) => match row.get::<Option<oracledb::Lob>>(idx) {
                Ok(None) => Value::Null,
                Ok(Some(mut lob)) => read_lob_bytes(&mut lob),
                Err(err) => {
                    tracing::warn!(error = %err, "读取二进制失败");
                    Value::Text("<bytes: 读取失败>".into())
                }
            },
        };
    }

    if db_type == DB_TYPE_JSON {
        return match row.get::<Option<JsonValue>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(v)) => Value::Json(json_to_string(&v)),
            Err(_) => match row.get::<Option<String>>(idx) {
                Ok(None) => Value::Null,
                Ok(Some(s)) => Value::Json(s),
                Err(err) => {
                    tracing::warn!(error = %err, "读取 JSON 失败");
                    Value::Text("<json: 读取失败>".into())
                }
            },
        };
    }

    if matches!(
        db_type,
        DB_TYPE_CLOB | DB_TYPE_NCLOB | DB_TYPE_LONG | DB_TYPE_LONG_NVARCHAR
    ) {
        return match row.get::<Option<String>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(s)) => Value::Text(s),
            Err(_) => match row.get::<Option<oracledb::Lob>>(idx) {
                Ok(None) => Value::Null,
                Ok(Some(mut lob)) => read_lob_text(&mut lob),
                Err(err) => {
                    tracing::warn!(error = %err, "读取 LOB 失败");
                    Value::Text("<lob: 读取失败>".into())
                }
            },
        };
    }

    if matches!(
        db_type,
        DB_TYPE_VARCHAR
            | DB_TYPE_NVARCHAR
            | DB_TYPE_CHAR
            | DB_TYPE_NCHAR
            | DB_TYPE_ROWID
            | DB_TYPE_UROWID
    ) {
        return match row.get::<Option<String>>(idx) {
            Ok(None) => Value::Null,
            Ok(Some(s)) => Value::Text(s),
            Err(err) => {
                tracing::warn!(error = %err, "读取字符串失败");
                Value::Text("<text: 读取失败>".into())
            }
        };
    }

    match row.get::<Option<String>>(idx) {
        Ok(None) => Value::Null,
        Ok(Some(s)) => Value::Text(s),
        Err(_) => Value::Text(format!("<{}>", db_type.name())),
    }
}

fn number_to_value(n: &OracleNumber) -> Value {
    let text = n.to_string();
    if text.contains('.') || text.contains('e') || text.contains('E') {
        Value::Decimal(text)
    } else if let Ok(i) = text.parse::<i64>() {
        Value::Int(i)
    } else {
        Value::Decimal(text)
    }
}

fn timestamp_to_value(ts: &OracleTimestamp) -> Value {
    let raw = ts.to_string();
    // Display 形如 2024-01-02T03:04:05Z；UI 更习惯空格分隔
    let normalized = raw.replace('T', " ").trim_end_matches('Z').to_string();
    let tz = if raw.ends_with('Z') {
        Some("UTC".into())
    } else {
        None
    };
    Value::DateTime {
        raw: normalized,
        tz,
    }
}

fn read_lob_bytes(lob: &mut oracledb::Lob) -> Value {
    let mut buf = Vec::new();
    match lob.read_to_end(&mut buf) {
        Ok(_) => Value::Bytes(buf),
        Err(err) => {
            tracing::warn!(error = %err, "读取 LOB 字节失败");
            Value::Text("<lob bytes: 读取失败>".into())
        }
    }
}

fn read_lob_text(lob: &mut oracledb::Lob) -> Value {
    let mut buf = Vec::new();
    match lob.read_to_end(&mut buf) {
        Ok(_) => Value::Text(String::from_utf8_lossy(&buf).into_owned()),
        Err(err) => {
            tracing::warn!(error = %err, "读取 LOB 文本失败");
            Value::Text("<lob text: 读取失败>".into())
        }
    }
}

fn json_to_string(value: &JsonValue) -> String {
    match value {
        JsonValue::Null => "null".into(),
        JsonValue::Boolean(v) => v.to_string(),
        JsonValue::BinaryDouble(v) => v.to_string(),
        JsonValue::BinaryFloat(v) => v.to_string(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::String(s) => serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")),
        JsonValue::JsonArray(items) => {
            let inner: Vec<String> = items.iter().map(json_to_string).collect();
            format!("[{}]", inner.join(","))
        }
        JsonValue::JsonObject(map) => {
            let mut parts = Vec::with_capacity(map.len());
            for (k, v) in map {
                let key = serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\""));
                parts.push(format!("{key}:{}", json_to_string(v)));
            }
            format!("{{{}}}", parts.join(","))
        }
        JsonValue::Raw(bytes) | JsonValue::JsonId(bytes) => {
            format!("\"\\x{}\"", to_hex(bytes))
        }
        JsonValue::Timestamp(ts) => {
            serde_json::to_string(&ts.to_string()).unwrap_or_else(|_| format!("\"{ts}\""))
        }
        JsonValue::IntervalDS(v) => {
            serde_json::to_string(&v.to_string()).unwrap_or_else(|_| format!("\"{v}\""))
        }
        JsonValue::IntervalYM(v) => {
            serde_json::to_string(&v.to_string()).unwrap_or_else(|_| format!("\"{v}\""))
        }
        JsonValue::Vector(_) => "\"<vector>\"".into(),
    }
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn collect_cursor(
    mut cursor: Cursor,
    page: Page,
    cancel: &CancelToken,
    started: Instant,
) -> Result<QueryResult, Error> {
    let mut result = QueryResult::empty(started.elapsed());
    result.columns = cursor
        .columns()
        .iter()
        .map(|c| ResultColumn {
            name: c.name().to_string(),
            type_name: c.db_type().name().to_string(),
        })
        .collect();

    let limit = page.limit as usize;
    // 不分页 offset：表预览 SQL 已含 OFFSET/FETCH；任意 SQL 的「加载更多」由上层禁用。
    // 这里只按 page.limit 物化，多读到的一行仅用于 has_more。

    while let Some(row_result) = cursor.next() {
        if provider::is_cancelled(cancel) {
            return Err(Error::cancelled());
        }
        let row = row_result.map_err(map_oracle_error)?;
        if result.rows.len() >= limit {
            result.has_more = true;
            break;
        }
        result.rows.push(convert_row(&row));
    }
    result.elapsed = started.elapsed();
    Ok(result)
}

fn current_schema(conn: &Connection) -> Result<String, Error> {
    let row = conn
        .query_row("SELECT SYS_CONTEXT('USERENV','CURRENT_SCHEMA') FROM DUAL", &[])
        .map_err(map_oracle_error)?;
    row.get::<String>(0).map_err(map_oracle_error)
}

fn resolve_owner<'a>(table: &'a TableRef, fallback: &'a str) -> &'a str {
    table.schema.as_deref().unwrap_or(fallback)
}

fn query_meta_rows(
    conn: &Connection,
    sql: &str,
    binds: &[&dyn oracledb::ToDbValue],
) -> Result<Vec<Row>, Error> {
    let cursor = conn.query(sql, binds).map_err(map_oracle_error)?;
    let mut rows = Vec::new();
    for row in cursor {
        rows.push(row.map_err(map_oracle_error)?);
    }
    Ok(rows)
}

fn collect_meta<T>(
    rows: &[Row],
    what: &str,
    mut parse: impl FnMut(&Row) -> Result<T, OraError>,
) -> Result<Vec<T>, Error> {
    let mut out = Vec::with_capacity(rows.len());
    let mut failed = 0usize;
    for (index, row) in rows.iter().enumerate() {
        match parse(row) {
            Ok(value) => out.push(value),
            Err(err) => {
                failed += 1;
                tracing::warn!(what = %what, index, error = %err, "元数据行解析失败，跳过");
            }
        }
    }
    if failed > 0 {
        tracing::warn!(what = %what, failed, total = rows.len(), "部分元数据行解析失败");
    }
    if out.is_empty() && !rows.is_empty() {
        return Err(Error::new(
            ErrorKind::Protocol,
            format!("{what}：{failed} 行全部解析失败"),
        ));
    }
    Ok(out)
}

impl DatabaseProvider for OracleProvider {
    fn connect(&mut self, cfg: &ConnectionConfig, password: Option<&str>) -> Result<(), Error> {
        // thin 模式 TLS 用 rustls；与 mysql(ring) 并存时必须先选定 CryptoProvider。
        crate::crypto_provider::ensure_rustls_crypto_provider();

        let service = cfg
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::config("Oracle 需要填写服务名（Service Name）"))?;

        let connect_string = build_connect_string(&cfg.host, cfg.port, service);
        let user = if cfg.user.is_empty() {
            return Err(Error::config("Oracle 用户名不能为空"));
        } else {
            &cfg.user
        };
        let pass = password.unwrap_or("");

        let config = Config::default()
            .set_credentials(user, pass)
            .set_connect_string(&connect_string)
            .map_err(map_oracle_error)?;

        let conn = connect(config).map_err(map_oracle_error)?;
        self.conn = Some(conn);
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), Error> {
        if let Some(mut conn) = self.conn.take() {
            let _ = conn.rollback();
            conn.close().map_err(map_oracle_error)?;
        }
        Ok(())
    }

    fn ping(&mut self) -> Result<(), Error> {
        self.conn()?.ping().map_err(map_oracle_error)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            escape: EscapeStyle::Standard,
            identifier_quote: '"',
            supports_multi_statement: true,
            supports_transactions: true,
            has_schema_layer: true,
            object_kinds: &[
                ObjectKind::Table,
                ObjectKind::View,
                ObjectKind::MaterializedView,
                ObjectKind::Procedure,
                ObjectKind::Function,
                ObjectKind::Sequence,
                ObjectKind::Trigger,
            ],
        }
    }

    fn query(&mut self, sql: &str, page: Page, cancel: &CancelToken) -> Result<QueryResult, Error> {
        let started = Instant::now();
        let statements = crate::sql::split_statements(sql);
        if statements.is_empty() {
            return Ok(QueryResult::empty(started.elapsed()));
        }

        let mut result = QueryResult::empty(started.elapsed());
        let mut affected_total = 0u64;
        let mut collected = false;

        // 多语句时，表预览分页只应用于第一条查询；后续查询丢弃行但要执行完。
        for stmt_sql in &statements {
            if provider::is_cancelled(cancel) {
                return Err(Error::cancelled());
            }

            let conn = self.conn()?;
            let mut stmt = conn
                .statement(stmt_sql)
                .map_err(map_oracle_error)?
                .build()
                .map_err(map_oracle_error)?;

            if stmt.is_query() {
                let cursor = stmt.query(&[]).map_err(map_oracle_error)?;
                if collected {
                    for row in cursor {
                        let _ = row.map_err(map_oracle_error)?;
                    }
                    continue;
                }
                result = collect_cursor(cursor, page, cancel, started)?;
                collected = true;
            } else {
                let exec = stmt.execute(&[]).map_err(map_oracle_error)?;
                affected_total = affected_total.saturating_add(exec.rows_affected());
                if stmt.is_dml() {
                    conn.commit().map_err(map_oracle_error)?;
                }
            }
        }

        if !collected {
            result.affected_rows = Some(affected_total);
            result.elapsed = started.elapsed();
        }
        Ok(result)
    }

    fn list_schemas(&mut self) -> Result<Vec<SchemaMeta>, Error> {
        let conn = self.conn()?;
        let rows = match query_meta_rows(
            conn,
            "SELECT username FROM all_users WHERE oracle_maintained = 'N' ORDER BY username",
            &[],
        ) {
            Ok(rows) => rows,
            Err(_) => query_meta_rows(
                conn,
                "SELECT username FROM all_users ORDER BY username",
                &[],
            )?,
        };
        collect_meta(&rows, "schema 列表", |row| {
            Ok(SchemaMeta {
                name: row.get::<String>(0)?,
            })
        })
    }

    fn list_tables(&mut self, schema: Option<&str>) -> Result<Vec<TableMeta>, Error> {
        let conn = self.conn()?;
        let owner = match schema {
            Some(s) => s.to_string(),
            None => current_schema(conn)?,
        };
        let rows = query_meta_rows(
            conn,
            "SELECT owner, object_name, object_type \
             FROM all_objects \
             WHERE owner = :1 \
               AND object_type IN ('TABLE','VIEW','MATERIALIZED VIEW') \
             ORDER BY object_name",
            &[&owner],
        )?;
        collect_meta(&rows, "表列表", |row| {
            let schema: String = row.get(0)?;
            let name: String = row.get(1)?;
            let kind: String = row.get(2)?;
            Ok(TableMeta {
                schema: Some(schema),
                name,
                kind: if kind.eq_ignore_ascii_case("TABLE") {
                    TableKind::Table
                } else {
                    TableKind::View
                },
                approx_rows: None,
            })
        })
    }

    fn list_objects(
        &mut self,
        schema: Option<&str>,
        kind: ObjectKind,
    ) -> Result<Vec<ObjectMeta>, Error> {
        let conn = self.conn()?;
        let owner = match schema {
            Some(s) => s.to_string(),
            None => current_schema(conn)?,
        };

        let (sql, object_kind) = match kind {
            ObjectKind::Table => (
                "SELECT owner, object_name FROM all_objects \
                 WHERE owner = :1 AND object_type = 'TABLE' ORDER BY object_name",
                ObjectKind::Table,
            ),
            ObjectKind::View => (
                "SELECT owner, view_name FROM all_views WHERE owner = :1 ORDER BY view_name",
                ObjectKind::View,
            ),
            ObjectKind::MaterializedView => (
                "SELECT owner, mview_name FROM all_mviews WHERE owner = :1 ORDER BY mview_name",
                ObjectKind::MaterializedView,
            ),
            ObjectKind::Procedure => (
                "SELECT owner, object_name FROM all_procedures \
                 WHERE owner = :1 AND object_type = 'PROCEDURE' \
                 GROUP BY owner, object_name ORDER BY object_name",
                ObjectKind::Procedure,
            ),
            ObjectKind::Function => (
                "SELECT owner, object_name FROM all_procedures \
                 WHERE owner = :1 AND object_type = 'FUNCTION' \
                 GROUP BY owner, object_name ORDER BY object_name",
                ObjectKind::Function,
            ),
            ObjectKind::Sequence => (
                "SELECT sequence_owner, sequence_name FROM all_sequences \
                 WHERE sequence_owner = :1 ORDER BY sequence_name",
                ObjectKind::Sequence,
            ),
            ObjectKind::Trigger => (
                "SELECT owner, trigger_name FROM all_triggers \
                 WHERE owner = :1 ORDER BY trigger_name",
                ObjectKind::Trigger,
            ),
            ObjectKind::Event => return Ok(Vec::new()),
        };

        let rows = query_meta_rows(conn, sql, &[&owner])?;
        collect_meta(&rows, "对象列表", |row| {
            Ok(ObjectMeta {
                schema: Some(row.get(0)?),
                name: row.get(1)?,
                kind: object_kind,
            })
        })
    }

    fn set_schema(&mut self, schema: &str) -> Result<(), Error> {
        let q = self.capabilities().quote_identifier(schema);
        let sql = format!("ALTER SESSION SET CURRENT_SCHEMA = {q}");
        let conn = self.conn()?;
        conn.execute(&sql, &[]).map(|_| ()).map_err(map_oracle_error)
    }

    fn list_columns(&mut self, table: &TableRef) -> Result<Vec<ColumnMeta>, Error> {
        let conn = self.conn()?;
        let fallback = current_schema(conn)?;
        let owner = resolve_owner(table, &fallback).to_string();
        let name = table.name.clone();

        let rows = query_meta_rows(
            conn,
            "SELECT c.column_name, c.data_type, c.nullable, c.data_default, \
                    CASE WHEN pk.column_name IS NULL THEN 'N' ELSE 'Y' END AS is_pk, \
                    CASE WHEN id.column_name IS NULL THEN 'N' ELSE 'Y' END AS is_ident \
             FROM all_tab_columns c \
             LEFT JOIN ( \
               SELECT cc.column_name \
               FROM all_constraints ac \
               JOIN all_cons_columns cc \
                 ON ac.owner = cc.owner AND ac.constraint_name = cc.constraint_name \
               WHERE ac.owner = :1 AND ac.table_name = :2 AND ac.constraint_type = 'P' \
             ) pk ON pk.column_name = c.column_name \
             LEFT JOIN all_tab_identity_cols id \
               ON id.owner = c.owner AND id.table_name = c.table_name \
              AND id.column_name = c.column_name \
             WHERE c.owner = :1 AND c.table_name = :2 \
             ORDER BY c.column_id",
            &[&owner, &name],
        )?;

        collect_meta(&rows, "列信息", |row| {
            let col_name: String = row.get(0)?;
            let type_name: String = row.get(1)?;
            let nullable: String = row.get(2)?;
            let default: Option<String> = row.get(3)?;
            let is_pk: String = row.get(4)?;
            let is_ident: String = row.get(5)?;
            let is_auto = is_ident.eq_ignore_ascii_case("Y")
                || default
                    .as_deref()
                    .map(|d| d.to_ascii_lowercase().contains(".nextval"))
                    .unwrap_or(false);
            Ok(ColumnMeta {
                name: col_name,
                type_name,
                nullable: nullable.eq_ignore_ascii_case("Y"),
                default,
                is_primary_key: is_pk.eq_ignore_ascii_case("Y"),
                is_auto_increment: is_auto,
                comment: None,
                charset: None,
                collation: None,
            })
        })
    }

    fn list_indexes(&mut self, table: &TableRef) -> Result<Vec<IndexMeta>, Error> {
        let conn = self.conn()?;
        let fallback = current_schema(conn)?;
        let owner = resolve_owner(table, &fallback).to_string();
        let name = table.name.clone();

        let rows = query_meta_rows(
            conn,
            "SELECT i.index_name, i.uniqueness, \
                    CASE WHEN c.constraint_type = 'P' THEN 'Y' ELSE 'N' END AS is_pk, \
                    ic.column_name, ic.descend, ic.column_position \
             FROM all_indexes i \
             JOIN all_ind_columns ic \
               ON i.owner = ic.index_owner AND i.index_name = ic.index_name \
             LEFT JOIN all_constraints c \
               ON c.owner = i.table_owner AND c.table_name = i.table_name \
              AND c.index_name = i.index_name AND c.constraint_type = 'P' \
             WHERE i.table_owner = :1 AND i.table_name = :2 \
             ORDER BY i.index_name, ic.column_position",
            &[&owner, &name],
        )?;

        let mut out: Vec<IndexMeta> = Vec::new();
        for row in &rows {
            let index_name: String = row.get(0).map_err(|e| {
                Error::new(ErrorKind::Internal, format!("解析索引列表失败: {e}"))
            })?;
            let uniqueness: String = row.get(1).map_err(|e| {
                Error::new(ErrorKind::Internal, format!("解析索引列表失败: {e}"))
            })?;
            let is_pk: String = row.get(2).map_err(|e| {
                Error::new(ErrorKind::Internal, format!("解析索引列表失败: {e}"))
            })?;
            let col_name: String = row.get(3).map_err(|e| {
                Error::new(ErrorKind::Internal, format!("解析索引列表失败: {e}"))
            })?;
            let descend: Option<String> = row.get(4).map_err(|e| {
                Error::new(ErrorKind::Internal, format!("解析索引列表失败: {e}"))
            })?;
            let order = if descend
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case("DESC"))
            {
                IndexOrder::Desc
            } else {
                IndexOrder::Asc
            };
            let col = IndexColumn::with_order(col_name, order);
            if let Some(last) = out.last_mut().filter(|idx| idx.name == index_name) {
                last.columns.push(col);
                continue;
            }
            let kind = if is_pk.eq_ignore_ascii_case("Y") {
                IndexKind::Primary
            } else if uniqueness.eq_ignore_ascii_case("UNIQUE") {
                IndexKind::Unique
            } else {
                IndexKind::Index
            };
            out.push(IndexMeta {
                name: index_name,
                columns: vec![col],
                kind,
                method: None,
                comment: None,
            });
        }
        Ok(out)
    }

    fn list_foreign_keys(&mut self, table: &TableRef) -> Result<Vec<ForeignKeyMeta>, Error> {
        let conn = self.conn()?;
        let fallback = current_schema(conn)?;
        let owner = resolve_owner(table, &fallback).to_string();
        let name = table.name.clone();

        let rows = query_meta_rows(
            conn,
            "SELECT ac.constraint_name, cc.column_name, \
                    rcc.table_name AS ref_table, rcc.column_name AS ref_column, \
                    cc.position \
             FROM all_constraints ac \
             JOIN all_cons_columns cc \
               ON ac.owner = cc.owner AND ac.constraint_name = cc.constraint_name \
             JOIN all_constraints rac \
               ON ac.r_owner = rac.owner AND ac.r_constraint_name = rac.constraint_name \
             JOIN all_cons_columns rcc \
               ON rac.owner = rcc.owner AND rac.constraint_name = rcc.constraint_name \
              AND cc.position = rcc.position \
             WHERE ac.constraint_type = 'R' \
               AND ac.owner = :1 AND ac.table_name = :2 \
             ORDER BY ac.constraint_name, cc.position",
            &[&owner, &name],
        )?;

        let parsed = collect_meta(&rows, "外键列表", |row| {
            Ok((
                row.get::<String>(0)?,
                row.get::<String>(1)?,
                row.get::<String>(2)?,
                row.get::<String>(3)?,
            ))
        })?;

        let mut out: Vec<ForeignKeyMeta> = Vec::new();
        for (fk_name, column, ref_table, ref_column) in parsed {
            match out.iter_mut().find(|fk| fk.name == fk_name) {
                Some(fk) => {
                    fk.columns.push(column);
                    fk.ref_columns.push(ref_column);
                }
                None => out.push(ForeignKeyMeta {
                    name: fk_name,
                    columns: vec![column],
                    ref_table,
                    ref_columns: vec![ref_column],
                }),
            }
        }
        Ok(out)
    }

    fn apply_changes(
        &mut self,
        table: &TableRef,
        changes: &[RowChange],
    ) -> Result<ApplyOutcome, Error> {
        if changes.is_empty() {
            return Ok(ApplyOutcome { affected: 0 });
        }

        let conn = self.conn()?;
        let mut affected = 0u64;

        for change in changes {
            if !matches!(change, RowChange::Insert { .. }) && change.key().is_empty() {
                let _ = conn.rollback();
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "该表没有主键，无法安全地定位要修改的行",
                ));
            }
            let sql = crate::edit::build_sql(DriverKind::Oracle, table, change);
            tracing::debug!(sql = %sql, "执行行内更新");
            match conn.execute(&sql, &[]) {
                Ok(result) => affected = affected.saturating_add(result.rows_affected()),
                Err(err) => {
                    let _ = conn.rollback();
                    return Err(map_oracle_error(err));
                }
            }
        }

        conn.commit().map_err(map_oracle_error)?;
        Ok(ApplyOutcome { affected })
    }

    fn table_ddl(&mut self, table: &TableRef) -> Result<String, Error> {
        let conn = self.conn()?;
        let fallback = current_schema(conn)?;
        let owner = resolve_owner(table, &fallback).to_string();
        let name = table.name.clone();
        let row = conn
            .query_row(
                "SELECT DBMS_METADATA.GET_DDL('TABLE', :1, :2) FROM DUAL",
                &[&name, &owner],
            )
            .map_err(map_oracle_error)?;
        match row.get::<String>(0) {
            Ok(ddl) => Ok(ddl),
            Err(_) => match row.get::<oracledb::Lob>(0) {
                Ok(mut lob) => match read_lob_text(&mut lob) {
                    Value::Text(s) => Ok(s),
                    other => Err(Error::new(
                        ErrorKind::Internal,
                        format!("未取到建表语句: {other:?}"),
                    )),
                },
                Err(err) => Err(map_oracle_error(err)),
            },
        }
    }

    fn generate_alter(
        &mut self,
        table: &TableRef,
        change: &StructureChange,
    ) -> Result<Vec<String>, Error> {
        Ok(build_oracle_alter(table, change))
    }
}

fn format_oracle_index_column(col: &IndexColumn) -> String {
    let quoted = quote_ident(&col.name);
    match col.order {
        IndexOrder::Asc => quoted,
        IndexOrder::Desc => format!("{quoted} DESC"),
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn oracle_default_sql(value: &str) -> String {
    let trimmed = value.trim();
    let upper = trimmed.to_ascii_uppercase();
    if (trimmed.starts_with('\'') && trimmed.ends_with('\''))
        || upper == "NULL"
        || upper == "SYSDATE"
        || upper == "CURRENT_TIMESTAMP"
        || trimmed.parse::<i64>().is_ok()
        || trimmed.parse::<f64>().is_ok()
    {
        trimmed.to_string()
    } else {
        crate::value::sql_literal(&Value::Text(trimmed.to_string()), EscapeStyle::Standard)
    }
}

fn oracle_column_definition(column: &ColumnSpec) -> String {
    let mut parts = vec![quote_ident(&column.name), column.type_sql()];
    if !column.nullable {
        parts.push("NOT NULL".into());
    }
    if let Some(default) = &column.default {
        parts.push(format!("DEFAULT {}", oracle_default_sql(default)));
    }
    parts.join(" ")
}

/// Oracle ALTER：删外键 → 删索引 → 列变更 → 建索引 → 建外键。
pub fn build_oracle_alter(table: &TableRef, change: &StructureChange) -> Vec<String> {
    if change.is_empty() {
        return Vec::new();
    }
    let target = Capabilities {
        escape: EscapeStyle::Standard,
        identifier_quote: '"',
        supports_multi_statement: true,
        supports_transactions: true,
        has_schema_layer: true,
        object_kinds: &[],
    }
    .quote_table(table);
    let mut sqls = Vec::new();

    for op in &change.fk_ops {
        if let crate::model::FkOp::Drop { name } = op {
            sqls.push(format!(
                "ALTER TABLE {target} DROP CONSTRAINT {}",
                quote_ident(name)
            ));
        }
    }

    for op in &change.index_ops {
        if let IndexOp::Drop { name } = op {
            sqls.push(format!("DROP INDEX {}", quote_ident(name)));
        }
    }

    for op in &change.column_ops {
        match op {
            ColumnOp::Drop { name } => {
                sqls.push(format!(
                    "ALTER TABLE {target} DROP COLUMN {}",
                    quote_ident(name)
                ));
            }
            ColumnOp::Add { column } => {
                sqls.push(format!(
                    "ALTER TABLE {target} ADD {}",
                    oracle_column_definition(column)
                ));
                if column.primary_key {
                    sqls.push(format!(
                        "ALTER TABLE {target} ADD PRIMARY KEY ({})",
                        quote_ident(&column.name)
                    ));
                }
            }
            ColumnOp::Alter {
                old_name,
                old_primary_key,
                column,
            } => {
                if old_name != &column.name {
                    sqls.push(format!(
                        "ALTER TABLE {target} RENAME COLUMN {} TO {}",
                        quote_ident(old_name),
                        quote_ident(&column.name)
                    ));
                }
                sqls.push(format!(
                    "ALTER TABLE {target} MODIFY {}",
                    oracle_column_definition(column)
                ));
                if column.primary_key && !*old_primary_key {
                    sqls.push(format!(
                        "ALTER TABLE {target} ADD PRIMARY KEY ({})",
                        quote_ident(&column.name)
                    ));
                }
            }
        }
    }

    for op in &change.index_ops {
        if let IndexOp::Create {
            name,
            columns,
            kind,
            comment,
            ..
        } = op
        {
            let cols = columns
                .iter()
                .map(format_oracle_index_column)
                .collect::<Vec<_>>()
                .join(", ");
            let unique = if kind.is_unique() { "UNIQUE " } else { "" };
            let idx_name = if name.trim().is_empty() {
                format!(
                    "{}_{}_idx",
                    table.name,
                    columns
                        .first()
                        .map(|c| c.name.as_str())
                        .unwrap_or("col")
                )
            } else {
                name.clone()
            };
            sqls.push(format!(
                "CREATE {unique}INDEX {} ON {target} ({cols})",
                quote_ident(&idx_name)
            ));
            if let Some(comment) = comment.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                sqls.push(format!(
                    "COMMENT ON INDEX {} IS {}",
                    quote_ident(&idx_name),
                    sql_literal(&Value::Text(comment.into()), EscapeStyle::Standard)
                ));
            }
        }
    }

    for op in &change.fk_ops {
        if let crate::model::FkOp::Create {
            name,
            columns,
            ref_table,
            ref_columns,
        } = op
        {
            let cols = columns
                .iter()
                .map(|c| quote_ident(c))
                .collect::<Vec<_>>()
                .join(", ");
            let refs = ref_columns
                .iter()
                .map(|c| quote_ident(c))
                .collect::<Vec<_>>()
                .join(", ");
            let constraint = if name.trim().is_empty() {
                format!(
                    "{}_{}_fk",
                    table.name,
                    columns.first().map(String::as_str).unwrap_or("col")
                )
            } else {
                name.clone()
            };
            sqls.push(format!(
                "ALTER TABLE {target} ADD CONSTRAINT {} FOREIGN KEY ({cols}) REFERENCES {} ({refs})",
                quote_ident(&constraint),
                quote_ident(ref_table)
            ));
        }
    }

    sqls
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{IndexColumn, IndexKind, IndexOp, IndexOrder, StructureChange};

    fn table() -> TableRef {
        TableRef::new(Some("SCOTT".into()), "USERS")
    }

    #[test]
    fn index_create_emits_desc_and_comment() {
        let change = StructureChange {
            column_ops: Vec::new(),
            index_ops: vec![IndexOp::Create {
                name: "IDX_CREATED".into(),
                columns: vec![IndexColumn::with_order("CREATED_AT", IndexOrder::Desc)],
                kind: IndexKind::Unique,
                method: None,
                comment: Some("by time".into()),
            }],
            fk_ops: vec![],
        };
        let sqls = build_oracle_alter(&table(), &change);
        assert_eq!(
            sqls[0],
            "CREATE UNIQUE INDEX \"IDX_CREATED\" ON \"SCOTT\".\"USERS\" (\"CREATED_AT\" DESC)"
        );
        assert_eq!(sqls[1], "COMMENT ON INDEX \"IDX_CREATED\" IS 'by time'");
    }

    #[test]
    fn connect_string_uses_easy_connect() {
        assert_eq!(
            build_connect_string("db.example", 1521, "ORCLPDB1"),
            "db.example:1521/ORCLPDB1"
        );
    }

    #[test]
    fn number_to_value_keeps_decimal_and_int() {
        // OracleNumber Display 会去掉尾随 0，因此 "12.30" → "12.3"
        let n: OracleNumber = "12.30".parse().expect("parse");
        assert_eq!(number_to_value(&n), Value::Decimal("12.3".into()));
        let n: OracleNumber = "42".parse().expect("parse");
        assert_eq!(number_to_value(&n), Value::Int(42));
    }

    #[test]
    fn connect_requires_service_name() {
        let mut provider = OracleProvider::new();
        let mut cfg = ConnectionConfig::new("o1", "ora", DriverKind::Oracle);
        cfg.host = "127.0.0.1".into();
        cfg.user = "scott".into();
        let err = provider
            .connect(&cfg, Some("tiger"))
            .expect_err("缺服务名应失败");
        assert_eq!(err.kind, ErrorKind::Config);
    }
}
