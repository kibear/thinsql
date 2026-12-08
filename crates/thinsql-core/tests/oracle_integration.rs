//! Oracle 驱动的端到端验证（官方 `oracledb` thin）。
//!
//! ```bash
//! THINSQL_TEST_ORACLE=1 THINSQL_TEST_ORACLE_PASS=oracle \
//!   cargo test -p thinsql-core --test oracle_integration -- --nocapture
//! ```
//!
//! 只在当前用户 schema 下创建 `THINSQL_IT_*` 对象，测完删除，不碰既有数据。
//! 需要账号具备建表/建序列权限；服务名写入 `THINSQL_TEST_ORACLE_SERVICE`（或 `database`）。

use std::sync::atomic::AtomicBool;

use thinsql_core::edit::{build_sql, locate_key};
use thinsql_core::model::{ConnectionConfig, DriverKind, Page, RowChange, TableRef};
use thinsql_core::provider::{CancelToken, DatabaseProvider, Registry};
use thinsql_core::{ErrorKind, Value};

const PREFIX: &str = "THINSQL_IT";

fn test_config() -> Option<(ConnectionConfig, String)> {
    if std::env::var("THINSQL_TEST_ORACLE").ok().as_deref() != Some("1") {
        eprintln!("跳过：未设置 THINSQL_TEST_ORACLE=1");
        return None;
    }
    thinsql_core::ensure_rustls_crypto_provider();
    let mut cfg = ConnectionConfig::new("ora-it", "oracle-integration", DriverKind::Oracle);
    cfg.host = std::env::var("THINSQL_TEST_ORACLE_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    cfg.port = std::env::var("THINSQL_TEST_ORACLE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(1521);
    cfg.user = std::env::var("THINSQL_TEST_ORACLE_USER").unwrap_or_else(|_| "system".into());
    cfg.database = Some(
        std::env::var("THINSQL_TEST_ORACLE_SERVICE").unwrap_or_else(|_| "FREEPDB1".into()),
    );
    cfg.read_only = false;
    let pass = std::env::var("THINSQL_TEST_ORACLE_PASS").unwrap_or_else(|_| "oracle".into());
    Some((cfg, pass))
}

fn token() -> CancelToken {
    std::sync::Arc::new(AtomicBool::new(false))
}

fn run(provider: &mut Box<dyn DatabaseProvider>, sql: &str) -> thinsql_core::QueryResult {
    run_with_page(provider, sql, Page::first())
}

fn run_with_page(
    provider: &mut Box<dyn DatabaseProvider>,
    sql: &str,
    page: Page,
) -> thinsql_core::QueryResult {
    provider
        .query(sql, page, &token())
        .unwrap_or_else(|err| panic!("执行失败 [{sql}]: {} / {}", err.message, err.hint()))
}

fn cleanup(provider: &mut Box<dyn DatabaseProvider>) {
    let _ = provider.query(
        &format!("DROP TABLE {PREFIX}_CHILD PURGE"),
        Page::first(),
        &token(),
    );
    let _ = provider.query(
        &format!("DROP TABLE {PREFIX}_T PURGE"),
        Page::first(),
        &token(),
    );
    let _ = provider.query(
        &format!("DROP SEQUENCE {PREFIX}_SEQ"),
        Page::first(),
        &token(),
    );
}

#[test]
fn oracle_end_to_end() {
    let Some((cfg, password)) = test_config() else {
        return;
    };

    let mut provider = Registry::create(DriverKind::Oracle).expect("创建驱动");

    let err = provider
        .connect(&cfg, Some("definitely-wrong"))
        .expect_err("错误密码不应成功");
    assert_eq!(
        err.kind,
        ErrorKind::Auth,
        "实际: {:?} {}",
        err.kind,
        err.message
    );

    provider.connect(&cfg, Some(&password)).expect("连接失败");
    provider.ping().expect("ping 失败");

    cleanup(&mut provider);

    run(
        &mut provider,
        &format!("CREATE SEQUENCE {PREFIX}_SEQ START WITH 1 INCREMENT BY 1"),
    );
    run(
        &mut provider,
        &format!(
            "CREATE TABLE {PREFIX}_T (
                id NUMBER PRIMARY KEY,
                name VARCHAR2(64) NOT NULL,
                amount NUMBER(10,2) NULL,
                created TIMESTAMP DEFAULT TIMESTAMP '2024-01-02 03:04:05' NOT NULL,
                payload RAW(16) NULL
            )"
        ),
    );
    run(
        &mut provider,
        &format!(
            "CREATE TABLE {PREFIX}_CHILD (
                id NUMBER PRIMARY KEY,
                parent_id NUMBER NOT NULL,
                CONSTRAINT {PREFIX}_FK FOREIGN KEY (parent_id) REFERENCES {PREFIX}_T(id)
            )"
        ),
    );

    let inserted = run(
        &mut provider,
        &format!(
            "INSERT INTO {PREFIX}_T (id, name, amount, payload) VALUES
             ({PREFIX}_SEQ.NEXTVAL, 'alpha', 12.30, HEXTORAW('DEADBEEF'))"
        ),
    );
    assert_eq!(inserted.affected_rows, Some(1));
    run(
        &mut provider,
        &format!(
            "INSERT INTO {PREFIX}_T (id, name, amount, payload) VALUES
             ({PREFIX}_SEQ.NEXTVAL, 'beta', NULL, NULL)"
        ),
    );
    run(
        &mut provider,
        &format!(
            "INSERT INTO {PREFIX}_T (id, name, amount, payload) VALUES
             ({PREFIX}_SEQ.NEXTVAL, 'gamma', 0.05, NULL)"
        ),
    );
    run(
        &mut provider,
        &format!("INSERT INTO {PREFIX}_CHILD (id, parent_id) VALUES (1, 1)"),
    );

    let result = run(
        &mut provider,
        &format!(
            "SELECT id, name, amount, created, payload FROM {PREFIX}_T ORDER BY id"
        ),
    );
    assert_eq!(result.columns.len(), 5);
    assert_eq!(result.row_count(), 3);
    assert_eq!(result.rows[0][1], Value::Text("alpha".into()));
    assert!(
        matches!(&result.rows[0][2], Value::Decimal(v) if v.starts_with("12.3")),
        "NUMBER 应映射为 Decimal，实际 {:?}",
        result.rows[0][2]
    );
    assert!(
        matches!(&result.rows[0][3], Value::DateTime { raw, .. } if raw.starts_with("2024-01-02")),
        "timestamp 应映射为 DateTime，实际 {:?}",
        result.rows[0][3]
    );
    assert_eq!(
        result.rows[0][4],
        Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]),
        "RAW 应映射为 Bytes"
    );
    assert!(result.rows[1][2].is_null(), "NULL 要保留");

    let page = run_with_page(
        &mut provider,
        &format!("SELECT id FROM {PREFIX}_T ORDER BY id"),
        Page::with_limit(2),
    );
    assert_eq!(page.row_count(), 2);
    assert!(page.has_more, "共 3 行，取 2 行必须报告还有更多");

    let schemas = provider.list_schemas().expect("list_schemas");
    assert!(!schemas.is_empty(), "应至少能列出当前用户 schema");

    let owner_row = run(&mut provider, "SELECT USER FROM DUAL");
    let owner = match &owner_row.rows[0][0] {
        Value::Text(s) => s.clone(),
        other => panic!("USER 应为文本，实际 {other:?}"),
    };

    let tables = provider
        .list_tables(Some(&owner))
        .expect("list_tables");
    let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.iter().any(|n| n.eq_ignore_ascii_case(&format!("{PREFIX}_T"))),
        "表列表: {names:?}"
    );

    let table = TableRef::new(Some(owner.clone()), format!("{PREFIX}_T"));
    let columns = provider.list_columns(&table).expect("list_columns");
    let id_col = columns
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case("id"))
        .expect("id 列");
    assert!(id_col.is_primary_key, "id 应为主键");
    let amount = columns
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case("amount"))
        .expect("amount");
    assert!(amount.nullable);

    let indexes = provider.list_indexes(&table).expect("list_indexes");
    assert!(
        indexes.iter().any(|i| i.is_unique()),
        "应识别唯一/主键索引: {indexes:?}"
    );

    let child = TableRef::new(Some(owner.clone()), format!("{PREFIX}_CHILD"));
    let fks = provider.list_foreign_keys(&child).expect("list_foreign_keys");
    let fk = fks.first().expect("应有外键");
    assert!(
        fk.ref_table.eq_ignore_ascii_case(&format!("{PREFIX}_T")),
        "ref_table={}",
        fk.ref_table
    );

    let pk: Vec<String> = columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.clone())
        .collect();
    let rows = run(
        &mut provider,
        &format!("SELECT id, name, amount FROM {PREFIX}_T ORDER BY id"),
    );
    let key1 = locate_key(&pk, &rows.columns, &rows.rows[0]).expect("定位第 1 行");
    let key3 = locate_key(&pk, &rows.columns, &rows.rows[2]).expect("定位第 3 行");

    let changes = vec![
        RowChange::Update {
            key: key1,
            column: "name".into(),
            new_value: Value::Text("改过的 alpha".into()),
        },
        RowChange::Update {
            key: key3,
            column: "amount".into(),
            new_value: Value::Decimal("88.88".into()),
        },
    ];
    let preview = build_sql(DriverKind::Oracle, &table, &changes[0]);
    assert!(
        !preview.contains("LIMIT"),
        "Oracle 不应出现 LIMIT: {preview}"
    );

    let outcome = provider.apply_changes(&table, &changes).expect("提交改动");
    assert_eq!(outcome.affected, 2);

    let after = run(
        &mut provider,
        &format!("SELECT id, name, amount FROM {PREFIX}_T ORDER BY id"),
    );
    assert_eq!(after.rows[0][1], Value::Text("改过的 alpha".into()));
    assert_eq!(
        after.rows[1][1],
        Value::Text("beta".into()),
        "第 2 行不得被波及"
    );
    assert!(
        matches!(&after.rows[2][2], Value::Decimal(v) if v.starts_with("88.8")),
        "amount 应为 88.88，实际 {:?}",
        after.rows[2][2]
    );

    let bad = vec![
        RowChange::Update {
            key: locate_key(&pk, &after.columns, &after.rows[1]).unwrap(),
            column: "name".into(),
            new_value: Value::Text("不该生效".into()),
        },
        RowChange::Update {
            key: vec![("id".into(), Value::Int(1))],
            column: "no_such_column".into(),
            new_value: Value::Int(1),
        },
    ];
    assert!(
        provider.apply_changes(&table, &bad).is_err(),
        "非法列应报错"
    );
    let rolled_back = run(
        &mut provider,
        &format!("SELECT name FROM {PREFIX}_T ORDER BY id"),
    );
    assert_eq!(
        rolled_back.rows[1][0],
        Value::Text("beta".into()),
        "前一条改动必须随事务回滚"
    );

    let del = RowChange::Delete {
        key: locate_key(&pk, &after.columns, &after.rows[1]).unwrap(),
    };
    let del_outcome = provider
        .apply_changes(&table, std::slice::from_ref(&del))
        .expect("删除行");
    assert_eq!(del_outcome.affected, 1);
    let after_del = run(
        &mut provider,
        &format!("SELECT id, name FROM {PREFIX}_T ORDER BY id"),
    );
    assert_eq!(after_del.row_count(), 2, "应只剩 2 行");
    assert_eq!(
        after_del.rows[1][1],
        Value::Text("gamma".into()),
        "第 2 行应已被删除"
    );

    cleanup(&mut provider);
    provider.disconnect().expect("断开");
}
