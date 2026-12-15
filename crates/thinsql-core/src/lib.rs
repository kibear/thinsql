//! ThinSQL 核心层：与 UI 完全解耦的连接、元数据、查询与配置能力。
//!
//! 设计约束（来自 Phase 0 结论）：
//! - 所有驱动相关语法差异收敛在 `drivers` 目录，公共层不得出现 `if mysql` 这类分支。
//! - 全部接口同步、由专用工作线程调用，不引入 async 运行时。
//! - 对外只暴露统一的 [`Value`] 值模型，UI 不需要认识任何数据库原生类型。

pub mod config;
pub mod crypto_provider;
pub mod drivers;
pub mod edit;
pub mod error;
pub mod export;
pub mod favorites;
pub mod history;
pub mod model;
pub mod provider;
pub mod saved_queries;
pub mod session;
pub mod snippets;
pub mod sql;
pub mod sql_format;
pub mod ssh_tunnel;
pub mod value;
pub mod workspace_state;

pub use crypto_provider::ensure_rustls_crypto_provider;
pub use drivers::catalog::{
    clear_pending_restart, drivers_dir, is_pending_restart, list_drivers, list_drivers_in,
    mark_pending_restart, DriverEntry, DriverSource, DriverStatus, AGENT_PROTOCOL_VERSION,
    BUILTIN_MYSQL_VERSION, BUILTIN_ORACLE_VERSION, BUILTIN_POSTGRES_VERSION,
};
pub use drivers::{
    common_charsets, common_collations, common_column_types, common_sql_functions,
    common_sql_functions_generic, create_table_template, default_column_type,
    default_length_for_type, drop_table_sql, navigator_object_kinds, object_definition_query,
    truncate_table_sql, type_allows_auto_increment, type_uses_charset, type_uses_length,
};
pub use drivers::agent::{
    install_from_dir, install_from_zip, uninstall, AgentManifest, AgentProvider,
};
pub use edit::{build_delete, build_sql, build_sqls, build_structure_sql};
pub use error::{Error, ErrorKind, ServerError};
pub use favorites::{Favorite, Favorites};
pub use history::{History, HistoryEntry};
pub use saved_queries::{SavedQueries, SavedQuery, new_saved_query_id};
pub use sql_format::format_sql;
pub use model::{
    ApplyOutcome, ColumnMeta, ColumnOp, ColumnSpec, ConnectionConfig, DriverKind, FkOp,
    ForeignKeyMeta, IndexColumn, IndexKind, IndexMeta, IndexOp, IndexOrder, ObjectKind,
    ObjectMeta, Page, QueryResult, ResultColumn, RowChange, SchemaMeta, SslMode, StructureChange,
    TableKind, TableMeta, TableRef, table_order_clause, table_orders_clause, table_preview_sql,
};
pub use provider::{Capabilities, DatabaseProvider, EscapeStyle, Registry};
pub use value::Value;
