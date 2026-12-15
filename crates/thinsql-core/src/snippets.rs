//! 可复用 SQL 片段：单文件 `snippets.json`。

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::history::now_ms;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snippet {
    pub id: String,
    pub name: String,
    pub sql: String,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snippets {
    #[serde(default)]
    pub entries: Vec<Snippet>,
}

impl Snippets {
    pub fn path() -> PathBuf {
        crate::config::AppConfig::dir().join("snippets.json")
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
                format!("序列化片段失败: {e}"),
            )
        })?;
        fs::write(Self::path(), text).map_err(|e| {
            Error::new(
                crate::error::ErrorKind::Config,
                format!("写入片段失败: {e}"),
            )
        })
    }

    pub fn save_async(&self) {
        let snapshot = self.clone();
        std::thread::spawn(move || {
            if let Err(err) = snapshot.save() {
                tracing::warn!(error = %err.message, "异步保存片段失败");
            }
        });
    }

    pub fn upsert(&mut self, snippet: Snippet) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == snippet.id) {
            *existing = snippet;
        } else {
            self.entries.push(snippet);
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.entries.len() != before
    }

    pub fn find(&self, id: &str) -> Option<&Snippet> {
        self.entries.iter().find(|e| e.id == id)
    }
}

pub fn new_snippet_id() -> String {
    format!("snip-{}", now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn upsert_remove_roundtrip_in_memory() {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = format!("t{}", N.fetch_add(1, Ordering::Relaxed));
        let mut s = Snippets::default();
        s.upsert(Snippet {
            id: id.clone(),
            name: "hello".into(),
            sql: "SELECT 1".into(),
            updated_at_ms: 1,
        });
        assert_eq!(s.find(&id).map(|e| e.sql.as_str()), Some("SELECT 1"));
        assert!(s.remove(&id));
        assert!(s.find(&id).is_none());
    }
}
