//! 驱动目录：内置驱动只读条目 + 已安装 Agent 扫描。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorKind};
use crate::model::DriverKind;

use super::agent::install::{self, AgentManifest};

/// 与发版一起维护的内置驱动 crate 版本（不是 thinsql 自身版本）。
pub const BUILTIN_MYSQL_VERSION: &str = "28";
pub const BUILTIN_POSTGRES_VERSION: &str = "0.19";
pub const BUILTIN_ORACLE_VERSION: &str = "26.0.0-beta.6";

/// Agent JSON-RPC 协议版本；握手不匹配则拒绝。
pub const AGENT_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverSource {
    Builtin,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverStatus {
    /// 内置始终可用；Agent 已安装且无待重启标记。
    Ready,
    /// Agent 尚未安装（仅出现在「可安装」列表；P0 默认可安装列表为空）。
    NotInstalled,
    /// 磁盘上已有更新，需重连或重启应用后新进程才加载。
    PendingRestart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverEntry {
    pub id: String,
    pub display_name: String,
    pub source: DriverSource,
    pub version: String,
    pub status: DriverStatus,
    /// Agent 才有；内置为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
}

fn pending_restart() -> &'static Mutex<std::collections::HashSet<String>> {
    static PENDING: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// 标记某 Agent 已替换文件，需重连/重启才生效。
pub fn mark_pending_restart(id: &str) {
    if let Ok(mut set) = pending_restart().lock() {
        set.insert(id.to_string());
    }
}

/// 清除待重启标记（例如用户已重启应用；或测试重置）。
pub fn clear_pending_restart(id: &str) {
    if let Ok(mut set) = pending_restart().lock() {
        set.remove(id);
    }
}

pub fn is_pending_restart(id: &str) -> bool {
    pending_restart()
        .lock()
        .map(|set| set.contains(id))
        .unwrap_or(false)
}

/// 驱动安装根目录。
pub fn drivers_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("THINSQL_DRIVERS_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join("thinsql").join("drivers");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("thinsql")
            .join("drivers");
    }
    PathBuf::from(".thinsql").join("drivers")
}

fn builtin_entries() -> Vec<DriverEntry> {
    vec![
        DriverEntry {
            id: "mysql".into(),
            display_name: DriverKind::MySql.display_name().into(),
            source: DriverSource::Builtin,
            version: BUILTIN_MYSQL_VERSION.into(),
            status: DriverStatus::Ready,
            protocol_version: None,
        },
        DriverEntry {
            id: "postgres".into(),
            display_name: DriverKind::Postgres.display_name().into(),
            source: DriverSource::Builtin,
            version: BUILTIN_POSTGRES_VERSION.into(),
            status: DriverStatus::Ready,
            protocol_version: None,
        },
        DriverEntry {
            id: "oracle".into(),
            display_name: DriverKind::Oracle.display_name().into(),
            source: DriverSource::Builtin,
            version: BUILTIN_ORACLE_VERSION.into(),
            status: DriverStatus::Ready,
            protocol_version: None,
        },
    ]
}

fn agent_entry_from_manifest(manifest: &AgentManifest, dir: &Path) -> Option<DriverEntry> {
    let exe = dir.join(&manifest.executable);
    if !exe.is_file() {
        return None;
    }
    let status = if is_pending_restart(&manifest.id) {
        DriverStatus::PendingRestart
    } else {
        DriverStatus::Ready
    };
    Some(DriverEntry {
        id: manifest.id.clone(),
        display_name: manifest.display_name.clone(),
        source: DriverSource::Agent,
        version: manifest.version.clone(),
        status,
        protocol_version: Some(manifest.protocol_version),
    })
}

/// 列出内置 + 已安装 Agent。
pub fn list_drivers() -> Result<Vec<DriverEntry>, Error> {
    list_drivers_in(&drivers_dir())
}

pub fn list_drivers_in(root: &Path) -> Result<Vec<DriverEntry>, Error> {
    let mut out = builtin_entries();
    if !root.exists() {
        return Ok(out);
    }
    let entries = std::fs::read_dir(root).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("无法读取驱动目录 {}", root.display()),
            err,
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            Error::with_source(ErrorKind::Config, "遍历驱动目录失败", err)
        })?;
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let dir = entry.path();
        match install::read_manifest(&dir) {
            Ok(manifest) => {
                if let Some(item) = agent_entry_from_manifest(&manifest, &dir) {
                    out.push(item);
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %dir.display(),
                    error = %err,
                    "跳过无效的 Agent 安装目录"
                );
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::agent::install::{self, AgentManifest};

    #[test]
    fn builtins_are_always_listed() {
        let dir = tempfile::tempdir().unwrap();
        let list = list_drivers_in(dir.path()).unwrap();
        assert_eq!(list.len(), 3);
        assert!(list.iter().all(|e| e.source == DriverSource::Builtin));
        assert!(list.iter().all(|e| e.status == DriverStatus::Ready));
    }

    #[test]
    fn installed_agent_appears_in_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        // 进程级 pending 集合跨测试共享，用唯一 id 避免互相污染。
        let id = format!("fake-catalog-{}", std::process::id());
        let manifest = AgentManifest {
            id: id.clone(),
            display_name: "Fake".into(),
            version: "0.1.0".into(),
            protocol_version: AGENT_PROTOCOL_VERSION,
            executable: "agent".into(),
        };
        std::fs::write(pkg.join("agent"), b"#!/bin/true\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(pkg.join("agent")).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(pkg.join("agent"), perms).unwrap();
        }
        install::write_manifest(&pkg, &manifest).unwrap();
        let root = dir.path().join("drivers");
        install::install_from_dir(&pkg, &root).unwrap();
        clear_pending_restart(&id);

        let list = list_drivers_in(&root).unwrap();
        let agent = list.iter().find(|e| e.id == id).expect("agent");
        assert_eq!(agent.source, DriverSource::Agent);
        assert_eq!(agent.version, "0.1.0");
        assert_eq!(agent.status, DriverStatus::Ready);
    }
}
