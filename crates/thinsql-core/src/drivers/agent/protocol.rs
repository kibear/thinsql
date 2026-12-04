//! Agent JSON-RPC 2.0 线协议（一行一帧）。

use serde::{Deserialize, Serialize};

use crate::model::{
    ObjectKind, Page, QueryResult, ResultColumn, RowChange, SslMode, TableRef,
};
use crate::provider::EscapeStyle;
use crate::value::Value;

pub const PROTOCOL_VERSION: u32 = crate::drivers::catalog::AGENT_PROTOCOL_VERSION;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

impl JsonRpcRequest {
    pub fn new(id: u64, method: impl Into<String>, params: impl Serialize) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params: serde_json::to_value(params).unwrap_or(serde_json::Value::Null),
        }
    }
}

impl JsonRpcResponse {
    pub fn ok(id: u64, result: impl Serialize) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(serde_json::to_value(result).unwrap_or(serde_json::Value::Null)),
            error: None,
        }
    }

    pub fn err(id: u64, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeResult {
    pub protocol_version: u32,
    pub agent_id: String,
    pub version: String,
    pub capabilities: WireCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCapabilities {
    pub escape: WireEscape,
    pub identifier_quote: char,
    pub supports_multi_statement: bool,
    pub supports_transactions: bool,
    pub has_schema_layer: bool,
    pub object_kinds: Vec<ObjectKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireEscape {
    Standard,
    Backslash,
}

impl From<WireEscape> for EscapeStyle {
    fn from(value: WireEscape) -> Self {
        match value {
            WireEscape::Standard => EscapeStyle::Standard,
            WireEscape::Backslash => EscapeStyle::Backslash,
        }
    }
}

impl From<EscapeStyle> for WireEscape {
    fn from(value: EscapeStyle) -> Self {
        match value {
            EscapeStyle::Standard => WireEscape::Standard,
            EscapeStyle::Backslash => WireEscape::Backslash,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectParams {
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(default)]
    pub ssl: WireSsl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WireSsl {
    #[default]
    Prefer,
    Disabled,
    Required,
}

impl From<SslMode> for WireSsl {
    fn from(value: SslMode) -> Self {
        match value {
            SslMode::Prefer => Self::Prefer,
            SslMode::Disabled => Self::Disabled,
            SslMode::Required => Self::Required,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryParams {
    pub sql: String,
    pub page: Page,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireQueryResult {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<Value>>,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affected_rows: Option<u64>,
    pub has_more: bool,
}

impl From<QueryResult> for WireQueryResult {
    fn from(value: QueryResult) -> Self {
        Self {
            columns: value.columns,
            rows: value.rows,
            elapsed_ms: u64::try_from(value.elapsed.as_millis()).unwrap_or(u64::MAX),
            affected_rows: value.affected_rows,
            has_more: value.has_more,
        }
    }
}

impl From<WireQueryResult> for QueryResult {
    fn from(value: WireQueryResult) -> Self {
        Self {
            columns: value.columns,
            rows: value.rows,
            elapsed: std::time::Duration::from_millis(value.elapsed_ms),
            affected_rows: value.affected_rows,
            has_more: value.has_more,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListObjectsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub kind: ObjectKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetSchemaParams {
    pub schema: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableParams {
    pub table: TableRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyChangesParams {
    pub table: TableRef,
    pub changes: Vec<RowChange>,
}

pub mod methods {
    pub const HANDSHAKE: &str = "handshake";
    pub const CONNECT: &str = "connect";
    pub const DISCONNECT: &str = "disconnect";
    pub const PING: &str = "ping";
    pub const QUERY: &str = "query";
    pub const LIST_SCHEMAS: &str = "list_schemas";
    pub const LIST_TABLES: &str = "list_tables";
    pub const LIST_OBJECTS: &str = "list_objects";
    pub const SET_SCHEMA: &str = "set_schema";
    pub const LIST_COLUMNS: &str = "list_columns";
    pub const LIST_INDEXES: &str = "list_indexes";
    pub const LIST_FOREIGN_KEYS: &str = "list_foreign_keys";
    pub const APPLY_CHANGES: &str = "apply_changes";
}
