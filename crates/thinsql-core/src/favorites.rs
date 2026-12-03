//! 侧栏对象收藏：连接或表置顶，本地 JSON。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::model::TableRef;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Favorite {
    Connection { connection_id: String },
    Table {
        connection_id: String,
        table: TableRef,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Favorites {
    #[serde(default)]
    pub entries: Vec<Favorite>,
}

impl Favorites {
    pub fn path() -> PathBuf {
        crate::config::AppConfig::dir().join("favorites.json")
    }

    pub fn load() -> Self {
        Self::load_with_warning().value
    }

    pub fn load_with_warning() -> crate::config::LoadOutcome<Self> {
        Self::load_from_with_warning(&Self::path())
    }

    pub fn load_from_with_warning(path: &Path) -> crate::config::LoadOutcome<Self> {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Favorites>(&text) {
                Ok(fav) => crate::config::LoadOutcome {
                    value: fav,
                    warning: None,
                },
                Err(err) => {
                    tracing::warn!(error = %err, "收藏文件解析失败，按空列表处理");
                    crate::config::LoadOutcome {
                        value: Self::default(),
                        warning: Some(crate::config::corrupt_warning(path, "收藏文件解析失败")),
                    }
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => crate::config::LoadOutcome {
                value: Self::default(),
                warning: None,
            },
            Err(err) => {
                tracing::warn!(error = %err, "收藏文件读取失败，按空列表处理");
                crate::config::LoadOutcome {
                    value: Self::default(),
                    warning: Some(crate::config::corrupt_warning(
                        path,
                        &format!("收藏文件读取失败: {err}"),
                    )),
                }
            }
        }
    }

    pub fn save(&self) -> Result<(), Error> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), Error> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn save_async(&self) {
        let snapshot = self.clone();
        let _ = std::thread::Builder::new()
            .name("favorites-writer".into())
            .spawn(move || {
                if let Err(err) = snapshot.save() {
                    tracing::warn!(error = %err, "收藏写入失败");
                }
            });
    }

    pub fn contains_connection(&self, connection_id: &str) -> bool {
        self.entries.iter().any(|e| {
            matches!(e, Favorite::Connection { connection_id: id } if id == connection_id)
        })
    }

    pub fn contains_table(&self, connection_id: &str, table: &TableRef) -> bool {
        self.entries.iter().any(|e| {
            matches!(
                e,
                Favorite::Table {
                    connection_id: id,
                    table: t,
                } if id == connection_id && t == table
            )
        })
    }

    pub fn toggle_connection(&mut self, connection_id: &str) {
        if self.contains_connection(connection_id) {
            self.entries.retain(|e| {
                !matches!(e, Favorite::Connection { connection_id: id } if id == connection_id)
            });
        } else {
            self.entries.push(Favorite::Connection {
                connection_id: connection_id.to_string(),
            });
        }
    }

    pub fn toggle_table(&mut self, connection_id: &str, table: TableRef) {
        if self.contains_table(connection_id, &table) {
            self.entries.retain(|e| {
                !matches!(
                    e,
                    Favorite::Table {
                        connection_id: id,
                        table: t,
                    } if id == connection_id && t == &table
                )
            });
        } else {
            self.entries.push(Favorite::Table {
                connection_id: connection_id.to_string(),
                table,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("favorites.json");
        let mut fav = Favorites::default();
        fav.toggle_connection("c1");
        assert!(fav.contains_connection("c1"));
        fav.toggle_connection("c1");
        assert!(!fav.contains_connection("c1"));
        let table = TableRef::new(Some("public".into()), "users");
        fav.toggle_table("c1", table.clone());
        assert!(fav.contains_table("c1", &table));
        fav.save_to(&path).unwrap();
        let loaded = Favorites::load_from_with_warning(&path).value;
        assert!(loaded.contains_table("c1", &table));
    }
}
