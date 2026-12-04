//! 把已安装的 Agent 进程适配为 [`DatabaseProvider`]。

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::Ordering;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::error::{Error, ErrorKind};
use crate::model::{
    ApplyOutcome, ColumnMeta, ConnectionConfig, ForeignKeyMeta, IndexMeta, ObjectKind, ObjectMeta,
    Page, QueryResult, RowChange, SchemaMeta, TableMeta, TableRef,
};
use crate::provider::{is_cancelled, CancelToken, Capabilities, DatabaseProvider, EscapeStyle};

use super::install;
use super::protocol::{
    methods, ApplyChangesParams, ConnectParams, HandshakeResult, JsonRpcRequest, JsonRpcResponse,
    ListObjectsParams, QueryParams, SchemaParams, SetSchemaParams, TableParams, WireCapabilities,
    WireQueryResult, PROTOCOL_VERSION,
};

pub struct AgentProvider {
    id: String,
    exe: PathBuf,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    next_id: u64,
    caps: Capabilities,
    /// handshake 时泄漏的 object_kinds，供 Capabilities 引用。
    _kinds: &'static [ObjectKind],
    version: String,
}

impl AgentProvider {
    pub fn open(id: &str, drivers_root: &Path) -> Result<Self, Error> {
        let (manifest, exe) = install::agent_executable_path(drivers_root, id)?;
        let mut provider = Self {
            id: manifest.id,
            exe,
            child: None,
            stdin: None,
            stdout: None,
            next_id: 1,
            caps: Capabilities {
                escape: EscapeStyle::Standard,
                identifier_quote: '"',
                supports_multi_statement: false,
                supports_transactions: false,
                has_schema_layer: false,
                object_kinds: &[],
            },
            _kinds: &[],
            version: manifest.version,
        };
        provider.spawn_and_handshake()?;
        Ok(provider)
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn agent_id(&self) -> &str {
        &self.id
    }

    fn spawn_and_handshake(&mut self) -> Result<(), Error> {
        self.kill_child();
        let mut child = Command::new(&self.exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|err| {
                Error::with_source(
                    ErrorKind::Internal,
                    format!("无法启动 Agent：{}", self.exe.display()),
                    err,
                )
            })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            Error::new(ErrorKind::Internal, "Agent 未提供 stdin")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            Error::new(ErrorKind::Internal, "Agent 未提供 stdout")
        })?;
        self.child = Some(child);
        self.stdin = Some(stdin);
        self.stdout = Some(BufReader::new(stdout));

        let hs: HandshakeResult = self.call(methods::HANDSHAKE, serde_json::json!({}))?;
        if hs.protocol_version != PROTOCOL_VERSION {
            self.kill_child();
            return Err(Error::new(
                ErrorKind::Protocol,
                format!(
                    "Agent 协议版本不匹配：Agent={}，主程序需要 {}",
                    hs.protocol_version, PROTOCOL_VERSION
                ),
            ));
        }
        if hs.agent_id != self.id {
            self.kill_child();
            return Err(Error::new(
                ErrorKind::Protocol,
                format!(
                    "Agent id 不匹配：manifest={}，handshake={}",
                    self.id, hs.agent_id
                ),
            ));
        }
        self.version = hs.version;
        self.apply_capabilities(hs.capabilities);
        Ok(())
    }

    fn apply_capabilities(&mut self, wire: WireCapabilities) {
        let kinds: &'static [ObjectKind] = Box::leak(wire.object_kinds.into_boxed_slice());
        self._kinds = kinds;
        self.caps = Capabilities {
            escape: wire.escape.into(),
            identifier_quote: wire.identifier_quote,
            supports_multi_statement: wire.supports_multi_statement,
            supports_transactions: wire.supports_transactions,
            has_schema_layer: wire.has_schema_layer,
            object_kinds: kinds,
        };
    }

    fn call_void<P: Serialize>(&mut self, method: &str, params: P) -> Result<(), Error> {
        let _: serde_json::Value = self.call(method, params)?;
        Ok(())
    }

    fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: P,
    ) -> Result<R, Error> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let req = JsonRpcRequest::new(id, method, params);
        let mut line = serde_json::to_string(&req).map_err(|err| {
            Error::with_source(ErrorKind::Internal, "序列化 Agent 请求失败", err)
        })?;
        line.push('\n');

        {
            let stdin = self
                .stdin
                .as_mut()
                .ok_or_else(|| Error::new(ErrorKind::Internal, "Agent stdin 已关闭"))?;
            stdin.write_all(line.as_bytes()).map_err(|err| {
                Error::with_source(ErrorKind::Protocol, "写入 Agent 失败", err)
            })?;
            stdin.flush().map_err(|err| {
                Error::with_source(ErrorKind::Protocol, "flush Agent stdin 失败", err)
            })?;
        }

        let mut response_line = String::new();
        {
            let stdout = self
                .stdout
                .as_mut()
                .ok_or_else(|| Error::new(ErrorKind::Internal, "Agent stdout 已关闭"))?;
            stdout.read_line(&mut response_line).map_err(|err| {
                Error::with_source(ErrorKind::Protocol, "读取 Agent 响应失败", err)
            })?;
        }
        if response_line.trim().is_empty() {
            return Err(Error::new(ErrorKind::Protocol, "Agent 返回空响应"));
        }

        let resp: JsonRpcResponse = serde_json::from_str(response_line.trim()).map_err(|err| {
            Error::with_source(ErrorKind::Protocol, "解析 Agent 响应失败", err)
        })?;
        if resp.id != id {
            return Err(Error::new(
                ErrorKind::Protocol,
                format!("Agent 响应 id 不匹配：期望 {id}，实际 {}", resp.id),
            ));
        }
        if let Some(err) = resp.error {
            return Err(Error::new(ErrorKind::ServerError, err.message));
        }
        let value = resp
            .result
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "Agent 响应缺少 result"))?;
        serde_json::from_value(value).map_err(|err| {
            Error::with_source(ErrorKind::Protocol, "Agent result 类型不匹配", err)
        })
    }

    fn kill_child(&mut self) {
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for AgentProvider {
    fn drop(&mut self) {
        if self.child.is_some() {
            let _ = self.call_void(methods::DISCONNECT, serde_json::json!({}));
        }
        self.kill_child();
    }
}

impl DatabaseProvider for AgentProvider {
    fn connect(&mut self, cfg: &ConnectionConfig, password: Option<&str>) -> Result<(), Error> {
        if self.child.is_none() {
            self.spawn_and_handshake()?;
        }
        let params = ConnectParams {
            host: cfg.host.clone(),
            port: cfg.port,
            user: cfg.user.clone(),
            password: password.map(str::to_string),
            database: cfg.database.clone(),
            ssl: cfg.ssl.into(),
        };
        self.call_void(methods::CONNECT, params)
    }

    fn disconnect(&mut self) -> Result<(), Error> {
        if self.child.is_some() {
            let _ = self.call_void(methods::DISCONNECT, serde_json::json!({}));
        }
        self.kill_child();
        Ok(())
    }

    fn ping(&mut self) -> Result<(), Error> {
        self.call_void(methods::PING, serde_json::json!({}))
    }

    fn capabilities(&self) -> Capabilities {
        self.caps
    }

    fn query(&mut self, sql: &str, page: Page, cancel: &CancelToken) -> Result<QueryResult, Error> {
        if is_cancelled(cancel) {
            return Err(Error::new(ErrorKind::Cancelled, "操作已取消"));
        }
        let wire: WireQueryResult = self.call(
            methods::QUERY,
            QueryParams {
                sql: sql.to_string(),
                page,
            },
        )?;
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new(ErrorKind::Cancelled, "操作已取消"));
        }
        Ok(wire.into())
    }

    fn list_schemas(&mut self) -> Result<Vec<SchemaMeta>, Error> {
        self.call(methods::LIST_SCHEMAS, serde_json::json!({}))
    }

    fn list_tables(&mut self, schema: Option<&str>) -> Result<Vec<TableMeta>, Error> {
        self.call(
            methods::LIST_TABLES,
            SchemaParams {
                schema: schema.map(str::to_string),
            },
        )
    }

    fn list_objects(
        &mut self,
        schema: Option<&str>,
        kind: ObjectKind,
    ) -> Result<Vec<ObjectMeta>, Error> {
        self.call(
            methods::LIST_OBJECTS,
            ListObjectsParams {
                schema: schema.map(str::to_string),
                kind,
            },
        )
    }

    fn set_schema(&mut self, schema: &str) -> Result<(), Error> {
        self.call_void(
            methods::SET_SCHEMA,
            SetSchemaParams {
                schema: schema.to_string(),
            },
        )
    }

    fn list_columns(&mut self, table: &TableRef) -> Result<Vec<ColumnMeta>, Error> {
        self.call(
            methods::LIST_COLUMNS,
            TableParams {
                table: table.clone(),
            },
        )
    }

    fn list_indexes(&mut self, table: &TableRef) -> Result<Vec<IndexMeta>, Error> {
        self.call(
            methods::LIST_INDEXES,
            TableParams {
                table: table.clone(),
            },
        )
    }

    fn list_foreign_keys(&mut self, table: &TableRef) -> Result<Vec<ForeignKeyMeta>, Error> {
        self.call(
            methods::LIST_FOREIGN_KEYS,
            TableParams {
                table: table.clone(),
            },
        )
    }

    fn apply_changes(
        &mut self,
        table: &TableRef,
        changes: &[RowChange],
    ) -> Result<ApplyOutcome, Error> {
        self.call(
            methods::APPLY_CHANGES,
            ApplyChangesParams {
                table: table.clone(),
                changes: changes.to_vec(),
            },
        )
    }
}
