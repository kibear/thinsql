//! 工作区标签恢复：`workspace.json`。纯 SQL 标签只恢复文本，不自动执行。

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::model::TableRef;

/// 与编辑器打开上限对齐，避免恢复超大缓冲。
pub const WORKSPACE_SQL_MAX_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersistedTab {
    Query {
        conn_id: Option<String>,
        schema: Option<String>,
        title: String,
        sql: String,
    },
    Table {
        conn_id: String,
        table: TableRef,
        title: String,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceState {
    #[serde(default)]
    pub tabs: Vec<PersistedTab>,
    #[serde(default)]
    pub active_index: Option<usize>,
}

impl WorkspaceState {
    pub fn path() -> PathBuf {
        crate::config::AppConfig::dir().join("workspace.json")
    }

    pub fn load() -> Self {
        match fs::read_to_string(Self::path()) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), Error> {
        let dir = crate::config::AppConfig::dir();
        fs::create_dir_all(&dir).map_err(|e| {
            Error::new(
                crate::error::ErrorKind::Config,
                format!("创建配置目录失败: {e}"),
            )
        })?;
        let text = serde_json::to_string_pretty(self).map_err(|e| {
            Error::new(
                crate::error::ErrorKind::Internal,
                format!("序列化工作区失败: {e}"),
            )
        })?;
        fs::write(Self::path(), text).map_err(|e| {
            Error::new(
                crate::error::ErrorKind::Config,
                format!("写入工作区失败: {e}"),
            )
        })
    }

    pub fn save_async(&self) {
        let snapshot = self.clone();
        std::thread::spawn(move || {
            if let Err(err) = snapshot.save() {
                tracing::warn!(error = %err.message, "异步保存工作区失败");
            }
        });
    }

    pub fn truncate_sql(sql: &str) -> String {
        if sql.len() <= WORKSPACE_SQL_MAX_BYTES {
            sql.to_string()
        } else {
            let mut end = WORKSPACE_SQL_MAX_BYTES;
            while end > 0 && !sql.is_char_boundary(end) {
                end -= 1;
            }
            sql[..end].to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_tabs() {
        let state = WorkspaceState {
            tabs: vec![
                PersistedTab::Query {
                    conn_id: Some("c1".into()),
                    schema: None,
                    title: "q".into(),
                    sql: "SELECT 1".into(),
                },
                PersistedTab::Table {
                    conn_id: "c1".into(),
                    table: TableRef::new(Some("s".into()), "t"),
                    title: "t".into(),
                },
            ],
            active_index: Some(0),
        };
        let text = serde_json::to_string(&state).unwrap();
        let back: WorkspaceState = serde_json::from_str(&text).unwrap();
        assert_eq!(back, state);
    }

    #[test]
    fn truncate_sql_respects_char_boundary() {
        let s = "你好".repeat(10);
        let out = WorkspaceState::truncate_sql(&s);
        assert!(out.len() <= WORKSPACE_SQL_MAX_BYTES);
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }
}
