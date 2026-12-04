//! 假 Agent：验证 JSON-RPC 驱动通道。版本可由环境变量 `THINSQL_FAKE_AGENT_VERSION` 覆盖。

use std::io::{self, BufRead, Write};
use std::time::Duration;

use thinsql_core::drivers::agent::protocol::{
    methods, ApplyChangesParams, ConnectParams, HandshakeResult, JsonRpcRequest, JsonRpcResponse,
    ListObjectsParams, QueryParams, SchemaParams, SetSchemaParams, TableParams, WireCapabilities,
    WireEscape, WireQueryResult, PROTOCOL_VERSION,
};
use thinsql_core::model::{
    ApplyOutcome, ObjectKind, ObjectMeta, ResultColumn, SchemaMeta, TableKind, TableMeta,
};
use thinsql_core::value::Value;

fn agent_version() -> String {
    std::env::var("THINSQL_FAKE_AGENT_VERSION").unwrap_or_else(|_| "0.1.0".into())
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut connected = false;

    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(err) => {
                let resp = JsonRpcResponse::err(0, -32700, format!("parse error: {err}"));
                write_resp(&mut stdout, &resp);
                continue;
            }
        };
        let resp = handle(&req, &mut connected);
        write_resp(&mut stdout, &resp);
        if req.method == methods::DISCONNECT {
            break;
        }
    }
}

fn write_resp(stdout: &mut impl Write, resp: &JsonRpcResponse) {
    if let Ok(text) = serde_json::to_string(resp) {
        let _ = writeln!(stdout, "{text}");
        let _ = stdout.flush();
    }
}

fn handle(req: &JsonRpcRequest, connected: &mut bool) -> JsonRpcResponse {
    match req.method.as_str() {
        methods::HANDSHAKE => JsonRpcResponse::ok(
            req.id,
            HandshakeResult {
                protocol_version: PROTOCOL_VERSION,
                agent_id: "fake".into(),
                version: agent_version(),
                capabilities: WireCapabilities {
                    escape: WireEscape::Standard,
                    identifier_quote: '"',
                    supports_multi_statement: false,
                    supports_transactions: true,
                    has_schema_layer: true,
                    object_kinds: vec![ObjectKind::Table, ObjectKind::View],
                },
            },
        ),
        methods::CONNECT => {
            let _: ConnectParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(err) => return JsonRpcResponse::err(req.id, -32602, err.to_string()),
            };
            *connected = true;
            JsonRpcResponse::ok(req.id, serde_json::json!({}))
        }
        methods::DISCONNECT => {
            *connected = false;
            JsonRpcResponse::ok(req.id, serde_json::json!({}))
        }
        methods::PING => {
            if !*connected {
                return JsonRpcResponse::err(req.id, -32000, "not connected");
            }
            JsonRpcResponse::ok(req.id, serde_json::json!({}))
        }
        methods::QUERY => {
            if !*connected {
                return JsonRpcResponse::err(req.id, -32000, "not connected");
            }
            let _: QueryParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(err) => return JsonRpcResponse::err(req.id, -32602, err.to_string()),
            };
            JsonRpcResponse::ok(
                req.id,
                WireQueryResult {
                    columns: vec![ResultColumn {
                        name: "v".into(),
                        type_name: "int".into(),
                    }],
                    rows: vec![vec![Value::Int(1)]],
                    elapsed_ms: Duration::from_millis(1).as_millis() as u64,
                    affected_rows: None,
                    has_more: false,
                },
            )
        }
        methods::LIST_SCHEMAS => JsonRpcResponse::ok(
            req.id,
            vec![SchemaMeta {
                name: "public".into(),
            }],
        ),
        methods::LIST_TABLES => {
            let _: SchemaParams = serde_json::from_value(req.params.clone()).unwrap_or(SchemaParams {
                schema: None,
            });
            JsonRpcResponse::ok(
                req.id,
                vec![TableMeta {
                    schema: Some("public".into()),
                    name: "demo".into(),
                    kind: TableKind::Table,
                    approx_rows: Some(1),
                }],
            )
        }
        methods::LIST_OBJECTS => {
            let params: ListObjectsParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(err) => return JsonRpcResponse::err(req.id, -32602, err.to_string()),
            };
            let items = if params.kind == ObjectKind::Table {
                vec![ObjectMeta {
                    schema: params.schema.or_else(|| Some("public".into())),
                    name: "demo".into(),
                    kind: ObjectKind::Table,
                }]
            } else {
                Vec::new()
            };
            JsonRpcResponse::ok(req.id, items)
        }
        methods::SET_SCHEMA => {
            let _: SetSchemaParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(err) => return JsonRpcResponse::err(req.id, -32602, err.to_string()),
            };
            JsonRpcResponse::ok(req.id, serde_json::json!({}))
        }
        methods::LIST_COLUMNS | methods::LIST_INDEXES | methods::LIST_FOREIGN_KEYS => {
            let _: TableParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(err) => return JsonRpcResponse::err(req.id, -32602, err.to_string()),
            };
            JsonRpcResponse::ok(req.id, serde_json::json!([]))
        }
        methods::APPLY_CHANGES => {
            let params: ApplyChangesParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(err) => return JsonRpcResponse::err(req.id, -32602, err.to_string()),
            };
            JsonRpcResponse::ok(
                req.id,
                ApplyOutcome {
                    affected: params.changes.len() as u64,
                },
            )
        }
        other => JsonRpcResponse::err(req.id, -32601, format!("method not found: {other}")),
    }
}
