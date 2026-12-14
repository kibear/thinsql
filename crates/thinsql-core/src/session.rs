//! 会话层：一条连接 = 一个工作线程 + 一对 channel。
//!
//! UI 线程只做两件事：`send(Command)` 和轮询 `try_recv()`。
//! 数据库 I/O 永远不会阻塞渲染线程；取消通过共享的原子标志**绕过队列**，
//! 因为工作线程此刻正阻塞在查询里，排队等它处理取消命令是没有意义的。

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};

use crate::error::{Error, ErrorKind};
use crate::model::{
    ApplyOutcome, ColumnMeta, ConnectionConfig, ForeignKeyMeta, IndexMeta, ObjectKind, ObjectMeta,
    Page, QueryResult, RowChange, SchemaMeta, StructureChange, TableMeta, TableRef,
};
use crate::provider::{self, CancelToken, DatabaseProvider};
use crate::sql::StatementReader;

/// 导入进度事件节流间隔，避免刷爆 UI 通道。
const IMPORT_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// 查询请求的唯一标识，用于把响应与发起它的请求对上。
pub type RequestId = u64;

#[derive(Debug)]
pub enum Command {
    Connect {
        cfg: Box<ConnectionConfig>,
        /// 明文密码只在这一次调用中出现，不进入配置、不进入日志
        password: Option<String>,
        /// SSH 跳板密码（与数据库密码分开）；无则走密钥 / agent
        ssh_password: Option<String>,
    },
    Disconnect,
    Query {
        request_id: RequestId,
        sql: String,
        page: Page,
    },
    ListSchemas,
    ListTables {
        schema: Option<String>,
    },
    ListObjects {
        schema: Option<String>,
        kind: ObjectKind,
    },
    SetSchema {
        schema: String,
    },
    ListColumns {
        request_id: RequestId,
        table: TableRef,
    },
    /// 只取外键：数据标签右键「跳转到关联表」用，不加载列/索引/DDL。
    LoadForeignKeys {
        request_id: RequestId,
        table: TableRef,
    },
    Apply {
        request_id: RequestId,
        table: TableRef,
        changes: Vec<RowChange>,
    },
    /// 一次性加载列、索引、外键与 DDL，避免 UI 发四条命令后自己拼装。
    LoadStructure {
        request_id: RequestId,
        table: TableRef,
    },
    ApplyStructure {
        request_id: RequestId,
        table: TableRef,
        change: StructureChange,
    },
    /// 流式读取本地 SQL 文件并逐条执行；不把全文载入内存。
    ImportSqlFile {
        request_id: RequestId,
        path: PathBuf,
    },
    Shutdown,
}

#[derive(Debug)]
pub enum Event {
    Connected,
    Disconnected,
    Result {
        request_id: RequestId,
        result: Box<QueryResult>,
    },
    Schemas(Vec<SchemaMeta>),
    Tables {
        /// 回显请求里的 schema，空结果时也能记到正确的 schema 上
        schema: Option<String>,
        tables: Vec<TableMeta>,
    },
    Objects {
        schema: Option<String>,
        kind: ObjectKind,
        objects: Vec<ObjectMeta>,
    },
    SchemaSet {
        schema: String,
    },
    Columns {
        request_id: RequestId,
        columns: Vec<ColumnMeta>,
    },
    ForeignKeys {
        request_id: RequestId,
        foreign_keys: Vec<ForeignKeyMeta>,
    },
    Applied {
        request_id: RequestId,
        outcome: ApplyOutcome,
    },
    StructureLoaded {
        request_id: RequestId,
        columns: Vec<ColumnMeta>,
        indexes: Vec<IndexMeta>,
        foreign_keys: Vec<ForeignKeyMeta>,
        /// DDL 取不到（驱动不支持/视图）时保留错误文案，由面板展示。
        ddl: Result<String, String>,
        /// 可选元数据失败时不丢弃已取到的列，只把错误摘要带给界面。
        warnings: Vec<String>,
    },
    StructureApplied {
        request_id: RequestId,
    },
    ImportProgress {
        request_id: RequestId,
        statements_done: u64,
        bytes_read: u64,
    },
    ImportFinished {
        request_id: RequestId,
        statements_done: u64,
        bytes_read: u64,
    },
    Cancelled {
        request_id: Option<RequestId>,
    },
    Failed {
        request_id: Option<RequestId>,
        error: Error,
    },
}

pub struct Session {
    tx: Sender<Command>,
    rx: Receiver<Event>,
    cancel: CancelToken,
    worker: Option<JoinHandle<()>>,
}

impl Session {
    pub fn spawn(
        provider: Box<dyn DatabaseProvider>,
        thread_name: impl Into<String>,
    ) -> Result<Self, Error> {
        let (tx, cmd_rx) = unbounded();
        let (event_tx, rx) = unbounded();
        let cancel = provider::new_cancel_token();
        let worker_cancel = cancel.clone();

        let worker = thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || run(provider, cmd_rx, event_tx, worker_cancel))
            .map_err(|err| {
                Error::with_source(ErrorKind::Internal, "无法创建数据库工作线程", err)
            })?;

        Ok(Self {
            tx,
            rx,
            cancel,
            worker: Some(worker),
        })
    }

    pub fn send(&self, cmd: Command) -> Result<(), Error> {
        self.tx
            .send(cmd)
            .map_err(|_| Error::internal("工作线程已退出"))
    }

    /// 非阻塞取事件，UI 每帧调用。
    pub fn try_recv(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }

    /// 请求取消当前操作。直接置位，不排队。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 先请求取消，尽力让卡在查询里的工作线程尽快返回；
        // 再把 join 放到后台，绝不阻塞 UI 线程（查询可能卡在网络 I/O 上）。
        provider::request_cancel(&self.cancel);
        let _ = self.tx.send(Command::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = thread::Builder::new()
                .name("db-session-reaper".into())
                .spawn(move || {
                    let _ = handle.join();
                });
        }
    }
}

fn run(
    mut provider: Box<dyn DatabaseProvider>,
    cmd_rx: Receiver<Command>,
    event_tx: Sender<Event>,
    cancel: CancelToken,
) {
    let send = |event: Event| {
        if event_tx.send(event).is_err() {
            tracing::warn!("事件通道已关闭，丢弃事件");
        }
    };

    // SSH 隧道必须与会话同寿：断开 / 重连时先 drop。
    let mut tunnel: Option<crate::ssh_tunnel::SshTunnel> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            Command::Shutdown => break,
            Command::Disconnect => {
                if let Err(err) = provider.disconnect() {
                    tracing::warn!(error = %err.log_summary(), "断开连接失败");
                }
                drop(tunnel.take());
                send(Event::Disconnected);
            }
            Command::Connect {
                cfg,
                password,
                ssh_password,
            } => {
                drop(tunnel.take());
                let outcome = crate::ssh_tunnel::maybe_open(&cfg, ssh_password.as_deref()).and_then(
                    |(effective, opened)| {
                        tunnel = opened;
                        provider.connect(&effective, password.as_deref())
                    },
                );
                match outcome {
                    Ok(()) => send(Event::Connected),
                    Err(err) => {
                        drop(tunnel.take());
                        let _ = provider.disconnect();
                        send(Event::Failed {
                            request_id: None,
                            error: err,
                        });
                    }
                }
            }
            Command::Query {
                request_id,
                sql,
                page,
            } => {
                provider::reset_cancel(&cancel);
                let quote = provider.capabilities().identifier_quote;
                let sql = crate::sql::quote_reserved_relations(&sql, quote);
                match provider.query(&sql, page, &cancel) {
                    Ok(result) => send(Event::Result {
                        request_id,
                        result: Box::new(result),
                    }),
                    Err(err) if err.kind == crate::error::ErrorKind::Cancelled => {
                        send(Event::Cancelled {
                            request_id: Some(request_id),
                        })
                    }
                    Err(err) => send(Event::Failed {
                        request_id: Some(request_id),
                        error: err,
                    }),
                }
            }
            Command::ListSchemas => match provider.list_schemas() {
                Ok(v) => send(Event::Schemas(v)),
                Err(err) => send(Event::Failed {
                    request_id: None,
                    error: err,
                }),
            },
            Command::ListTables { schema } => match provider.list_tables(schema.as_deref()) {
                Ok(tables) => send(Event::Tables { schema, tables }),
                Err(err) => send(Event::Failed {
                    request_id: None,
                    error: err,
                }),
            },
            Command::ListObjects { schema, kind } => {
                match provider.list_objects(schema.as_deref(), kind) {
                    Ok(objects) => send(Event::Objects {
                        schema,
                        kind,
                        objects,
                    }),
                    Err(err) => send(Event::Failed {
                        request_id: None,
                        error: err,
                    }),
                }
            }
            Command::SetSchema { schema } => match provider.set_schema(&schema) {
                Ok(()) => send(Event::SchemaSet { schema }),
                Err(err) => send(Event::Failed {
                    request_id: None,
                    error: err,
                }),
            },
            Command::ListColumns { request_id, table } => match provider.list_columns(&table) {
                Ok(columns) => send(Event::Columns {
                    request_id,
                    columns,
                }),
                Err(err) => send(Event::Failed {
                    request_id: Some(request_id),
                    error: err,
                }),
            },
            Command::LoadForeignKeys { request_id, table } => {
                match provider.list_foreign_keys(&table) {
                    Ok(foreign_keys) => send(Event::ForeignKeys {
                        request_id,
                        foreign_keys,
                    }),
                    Err(err) => send(Event::Failed {
                        request_id: Some(request_id),
                        error: err,
                    }),
                }
            }
            Command::Apply {
                request_id,
                table,
                changes,
            } => match provider.apply_changes(&table, &changes) {
                Ok(outcome) => send(Event::Applied {
                    request_id,
                    outcome,
                }),
                Err(err) => send(Event::Failed {
                    request_id: Some(request_id),
                    error: err,
                }),
            },
            Command::LoadStructure { request_id, table } => {
                // 列是必需项：取不到就没有可编辑的结构，整批失败。
                // 索引、外键、DDL 是附加信息：单项失败不应让用户看不到字段。
                let columns = match provider.list_columns(&table) {
                    Ok(columns) => columns,
                    Err(err) => {
                        send(Event::Failed {
                            request_id: Some(request_id),
                            error: err,
                        });
                        continue;
                    }
                };
                let mut warnings = Vec::new();
                let indexes = provider.list_indexes(&table).unwrap_or_else(|err| {
                    warnings.push(format!("索引：{}", err.log_summary()));
                    Vec::new()
                });
                let foreign_keys = provider.list_foreign_keys(&table).unwrap_or_else(|err| {
                    warnings.push(format!("外键：{}", err.log_summary()));
                    Vec::new()
                });
                let ddl = match provider.table_ddl(&table) {
                    Ok(ddl) => Ok(ddl),
                    Err(err) => {
                        warnings.push(format!("DDL：{}", err.log_summary()));
                        Err(err.message)
                    }
                };
                for warning in &warnings {
                    tracing::warn!(warning, "表结构附加元数据读取失败");
                }
                send(Event::StructureLoaded {
                    request_id,
                    columns,
                    indexes,
                    foreign_keys,
                    ddl,
                    warnings,
                });
            }
            Command::ApplyStructure {
                request_id,
                table,
                change,
            } => match provider.apply_structure(&table, &change) {
                Ok(()) => send(Event::StructureApplied { request_id }),
                Err(err) => send(Event::Failed {
                    request_id: Some(request_id),
                    error: err,
                }),
            },
            Command::ImportSqlFile { request_id, path } => {
                run_import_sql_file(&mut provider, &cancel, &send, request_id, path);
            }
        }
    }
}

fn run_import_sql_file(
    provider: &mut Box<dyn DatabaseProvider>,
    cancel: &CancelToken,
    send: &impl Fn(Event),
    request_id: RequestId,
    path: PathBuf,
) {
    provider::reset_cancel(cancel);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(err) => {
            send(Event::Failed {
                request_id: Some(request_id),
                error: Error::with_source(
                    ErrorKind::Config,
                    format!("无法打开 SQL 文件：{}", path.display()),
                    err,
                ),
            });
            return;
        }
    };

    let mut reader = StatementReader::new(BufReader::new(file));
    let quote = provider.capabilities().identifier_quote;
    let mut statements_done = 0u64;
    let mut last_progress = Instant::now()
        .checked_sub(IMPORT_PROGRESS_INTERVAL)
        .unwrap_or_else(Instant::now);

    loop {
        if provider::is_cancelled(cancel) {
            send(Event::Cancelled {
                request_id: Some(request_id),
            });
            return;
        }

        let next = match reader.next_statement() {
            Ok(next) => next,
            Err(err) => {
                send(Event::Failed {
                    request_id: Some(request_id),
                    error: Error::with_source(
                        ErrorKind::Config,
                        format!("读取 SQL 文件失败：{}", path.display()),
                        err,
                    ),
                });
                return;
            }
        };
        let Some(sql) = next else {
            send(Event::ImportFinished {
                request_id,
                statements_done,
                bytes_read: reader.bytes_read(),
            });
            return;
        };

        let sql = crate::sql::quote_reserved_relations(&sql, quote);
        match provider.query(&sql, Page::first(), cancel) {
            Ok(_) => {
                statements_done += 1;
                if last_progress.elapsed() >= IMPORT_PROGRESS_INTERVAL {
                    send(Event::ImportProgress {
                        request_id,
                        statements_done,
                        bytes_read: reader.bytes_read(),
                    });
                    last_progress = Instant::now();
                }
            }
            Err(err) if err.kind == ErrorKind::Cancelled => {
                send(Event::Cancelled {
                    request_id: Some(request_id),
                });
                return;
            }
            Err(err) => {
                send(Event::Failed {
                    request_id: Some(request_id),
                    error: err,
                });
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::error::ErrorKind;
    use crate::provider::{Capabilities, EscapeStyle};
    use crate::value::Value;

    /// 不连数据库的假驱动，用来验证会话层的线程与事件流转。
    struct FakeProvider {
        fail_next_query: bool,
        /// 第 N 次 query（从 0 计）失败；None 表示不按次数失败。
        fail_at_query: Option<usize>,
        queries: usize,
        executed: Vec<String>,
        /// query 内检查取消并返回 Cancelled。
        honour_cancel: bool,
    }

    impl FakeProvider {
        fn ok() -> Self {
            Self {
                fail_next_query: false,
                fail_at_query: None,
                queries: 0,
                executed: Vec::new(),
                honour_cancel: false,
            }
        }
    }

    impl DatabaseProvider for FakeProvider {
        fn connect(
            &mut self,
            _cfg: &ConnectionConfig,
            _password: Option<&str>,
        ) -> Result<(), Error> {
            Ok(())
        }
        fn disconnect(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn ping(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                escape: EscapeStyle::Standard,
                identifier_quote: '"',
                supports_multi_statement: false,
                supports_transactions: true,
                has_schema_layer: true,
                object_kinds: &[ObjectKind::Table, ObjectKind::View],
            }
        }
        fn query(
            &mut self,
            sql: &str,
            page: Page,
            cancel: &CancelToken,
        ) -> Result<QueryResult, Error> {
            if self.honour_cancel && provider::is_cancelled(cancel) {
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            if self.fail_next_query {
                self.fail_next_query = false;
                return Err(Error::new(ErrorKind::ServerError, "boom"));
            }
            if self.fail_at_query == Some(self.queries) {
                return Err(Error::new(ErrorKind::ServerError, "boom-at"));
            }
            self.queries += 1;
            self.executed.push(sql.to_string());
            Ok(QueryResult {
                columns: Vec::new(),
                rows: vec![vec![Value::Int(page.offset as i64)]],
                elapsed: Duration::ZERO,
                affected_rows: None,
                has_more: false,
            })
        }
        fn list_schemas(&mut self) -> Result<Vec<SchemaMeta>, Error> {
            Ok(vec![SchemaMeta {
                name: "public".into(),
            }])
        }
        fn list_tables(&mut self, _schema: Option<&str>) -> Result<Vec<TableMeta>, Error> {
            Ok(Vec::new())
        }
        fn list_objects(
            &mut self,
            _schema: Option<&str>,
            _kind: ObjectKind,
        ) -> Result<Vec<ObjectMeta>, Error> {
            Ok(Vec::new())
        }
        fn set_schema(&mut self, _schema: &str) -> Result<(), Error> {
            Ok(())
        }
        fn list_columns(&mut self, _table: &TableRef) -> Result<Vec<ColumnMeta>, Error> {
            Ok(Vec::new())
        }
        fn list_indexes(
            &mut self,
            _table: &TableRef,
        ) -> Result<Vec<crate::model::IndexMeta>, Error> {
            Ok(Vec::new())
        }
        fn list_foreign_keys(
            &mut self,
            _table: &TableRef,
        ) -> Result<Vec<crate::model::ForeignKeyMeta>, Error> {
            Ok(Vec::new())
        }
        fn apply_changes(
            &mut self,
            _table: &TableRef,
            _changes: &[RowChange],
        ) -> Result<ApplyOutcome, Error> {
            Ok(ApplyOutcome { affected: 0 })
        }
    }

    fn wait_event(session: &Session) -> Event {
        for _ in 0..200 {
            if let Some(event) = session.try_recv() {
                return event;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("等待事件超时");
    }

    fn wait_import_done(session: &Session) -> Event {
        loop {
            match wait_event(session) {
                Event::ImportProgress { .. } => continue,
                other => return other,
            }
        }
    }

    #[test]
    fn connect_and_query_round_trip_through_worker_thread() {
        let session = Session::spawn(Box::new(FakeProvider::ok()), "fake-db").expect("spawn");
        session
            .send(Command::Connect {
                cfg: Box::new(ConnectionConfig::new(
                    "c1",
                    "test",
                    crate::model::DriverKind::Postgres,
                )),
                password: None,
                ssh_password: None,
            })
            .unwrap();
        assert!(matches!(wait_event(&session), Event::Connected));

        session
            .send(Command::Query {
                request_id: 7,
                sql: "select 1".into(),
                page: Page::with_limit(10),
            })
            .unwrap();
        match wait_event(&session) {
            Event::Result { request_id, result } => {
                assert_eq!(request_id, 7);
                assert_eq!(result.row_count(), 1);
                assert_eq!(result.rows[0][0], Value::Int(0));
            }
            other => panic!("期望 Result，实际 {other:?}"),
        }
    }

    #[test]
    fn server_error_surfaces_as_failed_event() {
        let session = Session::spawn(
            Box::new(FakeProvider {
                fail_next_query: true,
                fail_at_query: None,
                queries: 0,
                executed: Vec::new(),
                honour_cancel: false,
            }),
            "fake-db-err",
        )
        .expect("spawn");
        session
            .send(Command::Query {
                request_id: 9,
                sql: "boom".into(),
                page: Page::first(),
            })
            .unwrap();
        match wait_event(&session) {
            Event::Failed { request_id, error } => {
                assert_eq!(request_id, Some(9));
                assert_eq!(error.kind, ErrorKind::ServerError);
            }
            other => panic!("期望 Failed，实际 {other:?}"),
        }
    }

    #[test]
    fn session_drop_shuts_worker_down_without_hanging() {
        let session = Session::spawn(Box::new(FakeProvider::ok()), "fake-db-drop").expect("spawn");
        drop(session);
    }

    #[test]
    fn import_sql_file_runs_statements_in_order() {
        let dir = std::env::temp_dir().join(format!("thinsql-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ok.sql");
        std::fs::write(&path, "SELECT 1; SELECT 2; SELECT 3;").unwrap();

        let session = Session::spawn(Box::new(FakeProvider::ok()), "fake-import").expect("spawn");
        session
            .send(Command::ImportSqlFile {
                request_id: 42,
                path: path.clone(),
            })
            .unwrap();
        match wait_import_done(&session) {
            Event::ImportFinished {
                request_id,
                statements_done,
                bytes_read,
            } => {
                assert_eq!(request_id, 42);
                assert_eq!(statements_done, 3);
                assert!(bytes_read > 0);
            }
            other => panic!("期望 ImportFinished，实际 {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_sql_file_stops_on_first_error() {
        let dir = std::env::temp_dir().join(format!("thinsql-import-err-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fail.sql");
        std::fs::write(&path, "SELECT 1; SELECT boom; SELECT 3;").unwrap();

        let session = Session::spawn(
            Box::new(FakeProvider {
                fail_next_query: false,
                fail_at_query: Some(1),
                queries: 0,
                executed: Vec::new(),
                honour_cancel: false,
            }),
            "fake-import-err",
        )
        .expect("spawn");
        session
            .send(Command::ImportSqlFile {
                request_id: 43,
                path: path.clone(),
            })
            .unwrap();
        match wait_import_done(&session) {
            Event::Failed { request_id, error } => {
                assert_eq!(request_id, Some(43));
                assert_eq!(error.kind, ErrorKind::ServerError);
            }
            other => panic!("期望 Failed，实际 {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
