//! 用户命名保存的查询：索引 JSON + 每条独立 `.sql`，与执行历史分离。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::history::now_ms;

/// 索引条目：不含 SQL 正文（正文在 `saved_queries/<id>.sql`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub updated_at_ms: u64,
}

/// 旧版单文件格式（`saved_queries.json` 内联 sql），仅用于迁移解析。
#[derive(Debug, Clone, Deserialize)]
struct LegacySavedQuery {
    id: String,
    name: String,
    #[serde(default)]
    sql: String,
    #[serde(default)]
    connection_id: Option<String>,
    #[serde(default)]
    schema: Option<String>,
    updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LegacySavedQueries {
    #[serde(default)]
    entries: Vec<LegacySavedQuery>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedQueries {
    #[serde(default)]
    pub entries: Vec<SavedQuery>,
}

impl SavedQueries {
    /// 新布局根目录：`…/saved_queries/`。
    pub fn dir() -> PathBuf {
        crate::config::AppConfig::dir().join("saved_queries")
    }

    pub fn index_path() -> PathBuf {
        Self::dir().join("index.json")
    }

    /// 旧版单文件路径（迁移源）。
    pub fn legacy_path() -> PathBuf {
        crate::config::AppConfig::dir().join("saved_queries.json")
    }

    pub fn sql_path(id: &str) -> PathBuf {
        Self::dir().join(format!("{id}.sql"))
    }

    pub fn sql_path_in(dir: &Path, id: &str) -> PathBuf {
        dir.join(format!("{id}.sql"))
    }

    pub fn load() -> Self {
        Self::load_with_warning().value
    }

    pub fn load_with_warning() -> crate::config::LoadOutcome<Self> {
        Self::load_from_dir_with_warning(&Self::dir(), &Self::legacy_path())
    }

    /// 测试与迁移共用：从指定目录读索引；若无索引但有旧文件则迁移。
    pub fn load_from_dir_with_warning(
        dir: &Path,
        legacy: &Path,
    ) -> crate::config::LoadOutcome<Self> {
        let index = dir.join("index.json");
        match fs::read_to_string(&index) {
            Ok(text) => match serde_json::from_str::<SavedQueries>(&text) {
                Ok(queries) => crate::config::LoadOutcome {
                    value: queries,
                    warning: None,
                },
                Err(err) => {
                    tracing::warn!(error = %err, "保存的查询索引解析失败，按空列表处理");
                    crate::config::LoadOutcome {
                        value: Self::default(),
                        warning: Some(crate::config::corrupt_warning(
                            &index,
                            "保存的查询索引解析失败",
                        )),
                    }
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Self::migrate_legacy_if_present(dir, legacy)
            }
            Err(err) => {
                tracing::warn!(error = %err, "保存的查询索引读取失败，按空列表处理");
                crate::config::LoadOutcome {
                    value: Self::default(),
                    warning: Some(crate::config::corrupt_warning(
                        &index,
                        &format!("保存的查询索引读取失败: {err}"),
                    )),
                }
            }
        }
    }

    fn migrate_legacy_if_present(dir: &Path, legacy: &Path) -> crate::config::LoadOutcome<Self> {
        match fs::read_to_string(legacy) {
            Ok(text) => match serde_json::from_str::<LegacySavedQueries>(&text) {
                Ok(legacy_store) => match Self::migrate_from_legacy(dir, legacy, legacy_store) {
                    Ok(queries) => crate::config::LoadOutcome {
                        value: queries,
                        warning: None,
                    },
                    Err(err) => {
                        tracing::warn!(error = %err.message, "迁移旧版保存查询失败");
                        crate::config::LoadOutcome {
                            value: Self::default(),
                            warning: Some(format!(
                                "迁移旧版保存查询失败：{}；请检查 {}",
                                err.message,
                                legacy.display()
                            )),
                        }
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "旧版保存查询解析失败");
                    crate::config::LoadOutcome {
                        value: Self::default(),
                        warning: Some(crate::config::corrupt_warning(
                            legacy,
                            "旧版保存查询解析失败",
                        )),
                    }
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => crate::config::LoadOutcome {
                value: Self::default(),
                warning: None,
            },
            Err(err) => {
                tracing::warn!(error = %err, "旧版保存查询读取失败");
                crate::config::LoadOutcome {
                    value: Self::default(),
                    warning: Some(crate::config::corrupt_warning(
                        legacy,
                        &format!("旧版保存查询读取失败: {err}"),
                    )),
                }
            }
        }
    }

    fn migrate_from_legacy(
        dir: &Path,
        legacy: &Path,
        legacy_store: LegacySavedQueries,
    ) -> Result<Self, Error> {
        fs::create_dir_all(dir)?;
        let mut queries = SavedQueries::default();
        for entry in legacy_store.entries {
            let meta = SavedQuery {
                id: entry.id.clone(),
                name: entry.name,
                connection_id: entry.connection_id,
                schema: entry.schema,
                updated_at_ms: entry.updated_at_ms,
            };
            write_sql_file(&Self::sql_path_in(dir, &entry.id), &entry.sql)?;
            queries.entries.push(meta);
        }
        queries.save_index_to(&dir.join("index.json"))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let backup = legacy.with_file_name(format!("saved_queries.json.migrated-{stamp}"));
        if let Err(err) = fs::rename(legacy, &backup) {
            tracing::warn!(error = %err, "旧版保存查询备份重命名失败");
        }
        Ok(queries)
    }

    pub fn save(&self) -> Result<(), Error> {
        self.save_index_to(&Self::index_path())
    }

    pub fn save_index_to(&self, path: &Path) -> Result<(), Error> {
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
        if saved_queries_writer().send(self.clone()).is_err() {
            tracing::warn!("保存的查询写入通道已关闭，跳过本次保存");
        }
    }

    pub fn find(&self, id: &str) -> Option<&SavedQuery> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut SavedQuery> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    /// 写入 SQL 文件并更新索引条目。`dir` 为 `None` 时用默认目录。
    pub fn upsert(&mut self, query: SavedQuery, sql: &str) -> Result<(), Error> {
        self.upsert_in(&Self::dir(), query, sql)
    }

    pub fn upsert_in(&mut self, dir: &Path, query: SavedQuery, sql: &str) -> Result<(), Error> {
        fs::create_dir_all(dir)?;
        write_sql_file(&Self::sql_path_in(dir, &query.id), sql)?;
        if let Some(existing) = self.find_mut(&query.id) {
            *existing = query;
        } else {
            self.entries.push(query);
        }
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.remove_in(&Self::dir(), id)
    }

    pub fn remove_in(&mut self, dir: &Path, id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        if before != self.entries.len() {
            let path = Self::sql_path_in(dir, id);
            if let Err(err) = fs::remove_file(&path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(error = %err, path = %path.display(), "删除保存查询 SQL 文件失败");
            }
            true
        } else {
            false
        }
    }

    pub fn read_sql(&self, id: &str) -> Result<String, Error> {
        self.read_sql_in(&Self::dir(), id)
    }

    pub fn read_sql_in(&self, dir: &Path, id: &str) -> Result<String, Error> {
        if self.find(id).is_none() {
            return Err(Error::new(
                crate::ErrorKind::Config,
                "保存的查询不存在",
            ));
        }
        let path = Self::sql_path_in(dir, id);
        fs::read_to_string(&path).map_err(|err| {
            Error::new(
                crate::ErrorKind::Config,
                format!("读取保存的查询失败：{err}"),
            )
        })
    }

    /// 最近更新的在前。
    pub fn recent(&self) -> impl Iterator<Item = &SavedQuery> {
        let mut indexed: Vec<_> = self.entries.iter().collect();
        indexed.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        indexed.into_iter()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn write_sql_file(path: &Path, sql: &str) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("sql.tmp");
    fs::write(&tmp, sql)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn new_saved_query_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = now_ms();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("sq{nanos}-{seq}")
}

fn saved_queries_writer() -> &'static std::sync::mpsc::Sender<SavedQueries> {
    use std::sync::{OnceLock, mpsc};
    static TX: OnceLock<mpsc::Sender<SavedQueries>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SavedQueries>();
        std::thread::Builder::new()
            .name("saved-queries-writer".into())
            .spawn(move || {
                while let Ok(mut queries) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        queries = newer;
                    }
                    if let Err(err) = queries.save() {
                        tracing::warn!(error = %err.message, "后台保存查询失败");
                    }
                }
            })
            .ok();
        tx
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, name: &str, at: u64) -> SavedQuery {
        SavedQuery {
            id: id.into(),
            name: name.into(),
            connection_id: Some("c1".into()),
            schema: None,
            updated_at_ms: at,
        }
    }

    #[test]
    fn upsert_updates_existing_and_writes_sql_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SavedQueries::default();
        store
            .upsert_in(dir.path(), sample("a", "one", 1), "select 1")
            .unwrap();
        store
            .upsert_in(dir.path(), sample("a", "two", 2), "select 2")
            .unwrap();
        assert_eq!(store.entries.len(), 1);
        assert_eq!(store.entries[0].name, "two");
        assert_eq!(store.read_sql_in(dir.path(), "a").unwrap(), "select 2");
        store
            .save_index_to(&dir.path().join("index.json"))
            .unwrap();
        let loaded = SavedQueries::load_from_dir_with_warning(
            dir.path(),
            &dir.path().join("missing.json"),
        )
        .value;
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].name, "two");
        assert_eq!(loaded.read_sql_in(dir.path(), "a").unwrap(), "select 2");
    }

    #[test]
    fn recent_is_newest_first() {
        let mut store = SavedQueries::default();
        store.entries.push(sample("a", "old", 1));
        store.entries.push(sample("b", "new", 9));
        let names: Vec<_> = store.recent().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["new", "old"]);
    }

    #[test]
    fn remove_deletes_sql_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SavedQueries::default();
        store
            .upsert_in(dir.path(), sample("a", "q", 1), "select 1")
            .unwrap();
        assert!(SavedQueries::sql_path_in(dir.path(), "a").exists());
        assert!(store.remove_in(dir.path(), "a"));
        assert!(!SavedQueries::sql_path_in(dir.path(), "a").exists());
        assert!(store.is_empty());
    }

    #[test]
    fn migrates_legacy_single_json() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("saved_queries");
        let legacy = root.path().join("saved_queries.json");
        fs::write(
            &legacy,
            r#"{
  "entries": [
    {
      "id": "a",
      "name": "q",
      "sql": "select 42",
      "connection_id": "c1",
      "updated_at_ms": 9
    }
  ]
}"#,
        )
        .unwrap();

        let loaded = SavedQueries::load_from_dir_with_warning(&dir, &legacy).value;
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].name, "q");
        assert_eq!(loaded.read_sql_in(&dir, "a").unwrap(), "select 42");
        assert!(dir.join("index.json").exists());
        assert!(!legacy.exists(), "旧文件应被重命名备份");
        let backups: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("saved_queries.json.migrated-"))
            .collect();
        assert_eq!(backups.len(), 1);
    }
}
