//! Agent 包安装 / 卸载：目录或 ZIP → `drivers/<id>/`。

use std::fs::{self, File};
use std::io::{copy, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::drivers::catalog::{self, AGENT_PROTOCOL_VERSION};
use crate::error::{Error, ErrorKind};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentManifest {
    pub id: String,
    pub display_name: String,
    pub version: String,
    pub protocol_version: u32,
    /// 相对安装目录的可执行文件名，默认 `agent`。
    #[serde(default = "default_executable")]
    pub executable: String,
}

fn default_executable() -> String {
    "agent".into()
}

pub fn read_manifest(dir: &Path) -> Result<AgentManifest, Error> {
    let path = dir.join("manifest.json");
    let text = fs::read_to_string(&path).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("无法读取 {}", path.display()),
            err,
        )
    })?;
    let manifest: AgentManifest = serde_json::from_str(&text).map_err(|err| {
        Error::with_source(ErrorKind::Config, "manifest.json 解析失败", err)
    })?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

pub fn write_manifest(dir: &Path, manifest: &AgentManifest) -> Result<(), Error> {
    validate_manifest(manifest)?;
    fs::create_dir_all(dir).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("无法创建目录 {}", dir.display()),
            err,
        )
    })?;
    let path = dir.join("manifest.json");
    let text = serde_json::to_string_pretty(manifest).map_err(|err| {
        Error::with_source(ErrorKind::Internal, "序列化 manifest 失败", err)
    })?;
    fs::write(&path, text).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("无法写入 {}", path.display()),
            err,
        )
    })
}

/// id 必须是单个路径段，且首字符为字母或数字。
/// 等价于 `^[A-Za-z0-9][A-Za-z0-9._-]*$`，天然排除 "." 与 ".."。
fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn validate_manifest(manifest: &AgentManifest) -> Result<(), Error> {
    if !valid_id(&manifest.id) {
        return Err(Error::new(ErrorKind::Config, "无效的 Agent id"));
    }
    if manifest.protocol_version != AGENT_PROTOCOL_VERSION {
        return Err(Error::new(
            ErrorKind::Protocol,
            format!(
                "Agent 协议版本不匹配：包为 {}，主程序需要 {}",
                manifest.protocol_version, AGENT_PROTOCOL_VERSION
            ),
        ));
    }
    if manifest.executable.trim().is_empty()
        || Path::new(&manifest.executable).components().count() != 1
    {
        return Err(Error::new(
            ErrorKind::Config,
            "executable 必须是安装目录下的单个文件名",
        ));
    }
    Ok(())
}

fn install_target(root: &Path, id: &str) -> Result<PathBuf, Error> {
    if !valid_id(id) {
        return Err(Error::new(ErrorKind::Config, "无效的 Agent id"));
    }
    let dest = root.join(id);
    // 纵深防御：解析后必须仍是 root 的直接子项，杜绝符号链接等导致的越界删除。
    if let (Ok(canon_root), Ok(canon_dest)) = (root.canonicalize(), dest.canonicalize())
        && canon_dest.parent() != Some(canon_root.as_path())
    {
        return Err(Error::new(ErrorKind::Config, "Agent 安装路径越界"));
    }
    Ok(dest)
}

/// 从已解压的包目录安装（需含 manifest.json 与可执行文件）。
pub fn install_from_dir(package_dir: &Path, drivers_root: &Path) -> Result<AgentManifest, Error> {
    let manifest = read_manifest(package_dir)?;
    let exe_src = package_dir.join(&manifest.executable);
    if !exe_src.is_file() {
        return Err(Error::new(
            ErrorKind::Config,
            format!("包内缺少可执行文件 {}", manifest.executable),
        ));
    }

    let dest = install_target(drivers_root, &manifest.id)?;
    if dest.exists() {
        fs::remove_dir_all(&dest).map_err(|err| {
            Error::with_source(
                ErrorKind::Config,
                format!("无法清理旧安装 {}", dest.display()),
                err,
            )
        })?;
    }
    fs::create_dir_all(&dest).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("无法创建 {}", dest.display()),
            err,
        )
    })?;

    let exe_dest = dest.join(&manifest.executable);
    fs::copy(&exe_src, &exe_dest).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("复制可执行文件失败：{}", exe_src.display()),
            err,
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&exe_dest)
            .map_err(|err| Error::with_source(ErrorKind::Config, "读取权限失败", err))?
            .permissions();
        perms.set_mode(perms.mode() | 0o755);
        fs::set_permissions(&exe_dest, perms)
            .map_err(|err| Error::with_source(ErrorKind::Config, "设置可执行权限失败", err))?;
    }
    write_manifest(&dest, &manifest)?;
    catalog::mark_pending_restart(&manifest.id);
    Ok(manifest)
}

/// 从 ZIP 安装。ZIP 根或唯一顶层目录内需有 manifest.json。
pub fn install_from_zip(zip_path: &Path, drivers_root: &Path) -> Result<AgentManifest, Error> {
    let file = File::open(zip_path).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("无法打开 {}", zip_path.display()),
            err,
        )
    })?;
    let mut archive = ZipArchive::new(file).map_err(|err| {
        Error::with_source(ErrorKind::Config, "ZIP 打开失败", err)
    })?;

    let tmp = tempfile::tempdir().map_err(|err| {
        Error::with_source(ErrorKind::Internal, "无法创建临时目录", err)
    })?;
    extract_zip(&mut archive, tmp.path())?;

    let package = find_package_root(tmp.path())?;
    install_from_dir(&package, drivers_root)
}

fn extract_zip<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    dest: &Path,
) -> Result<(), Error> {
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|err| {
            Error::with_source(ErrorKind::Config, "读取 ZIP 条目失败", err)
        })?;
        let name = file
            .enclosed_name()
            .ok_or_else(|| Error::new(ErrorKind::Config, "ZIP 含非法路径"))?
            .to_owned();
        let out_path = dest.join(&name);
        if file.is_dir() {
            fs::create_dir_all(&out_path).map_err(|err| {
                Error::with_source(ErrorKind::Config, "解压创建目录失败", err)
            })?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                Error::with_source(ErrorKind::Config, "解压创建父目录失败", err)
            })?;
        }
        let mut outfile = File::create(&out_path).map_err(|err| {
            Error::with_source(ErrorKind::Config, "解压写文件失败", err)
        })?;
        copy(&mut file, &mut outfile).map_err(|err| {
            Error::with_source(ErrorKind::Config, "解压复制失败", err)
        })?;
    }
    Ok(())
}

fn find_package_root(extracted: &Path) -> Result<PathBuf, Error> {
    if extracted.join("manifest.json").is_file() {
        return Ok(extracted.to_path_buf());
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(extracted).map_err(|err| {
        Error::with_source(ErrorKind::Config, "扫描解压目录失败", err)
    })? {
        let entry = entry.map_err(|err| {
            Error::with_source(ErrorKind::Config, "扫描解压目录失败", err)
        })?;
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            dirs.push(entry.path());
        }
    }
    if dirs.len() == 1 && dirs[0].join("manifest.json").is_file() {
        return Ok(dirs[0].clone());
    }
    Err(Error::new(
        ErrorKind::Config,
        "ZIP 中找不到 manifest.json（应在根目录或唯一子目录内）",
    ))
}

pub fn uninstall(id: &str, drivers_root: &Path) -> Result<(), Error> {
    let dest = install_target(drivers_root, id)?;
    if !dest.exists() {
        return Err(Error::new(
            ErrorKind::Config,
            format!("未安装驱动：{id}"),
        ));
    }
    fs::remove_dir_all(&dest).map_err(|err| {
        Error::with_source(
            ErrorKind::Config,
            format!("卸载失败：{}", dest.display()),
            err,
        )
    })?;
    catalog::clear_pending_restart(id);
    Ok(())
}

pub fn agent_executable_path(drivers_root: &Path, id: &str) -> Result<(AgentManifest, PathBuf), Error> {
    let dir = install_target(drivers_root, id)?;
    let manifest = read_manifest(&dir)?;
    let exe = dir.join(&manifest.executable);
    if !exe.is_file() {
        return Err(Error::new(
            ErrorKind::Config,
            format!("Agent 可执行文件缺失：{}", exe.display()),
        ));
    }
    Ok((manifest, exe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::catalog::{clear_pending_restart, is_pending_restart, AGENT_PROTOCOL_VERSION};

    fn sample_pkg(dir: &Path, version: &str) {
        fs::create_dir_all(dir).unwrap();
        let manifest = AgentManifest {
            id: "fake".into(),
            display_name: "Fake".into(),
            version: version.into(),
            protocol_version: AGENT_PROTOCOL_VERSION,
            executable: "agent".into(),
        };
        write_manifest(dir, &manifest).unwrap();
        fs::write(dir.join("agent"), b"#!/bin/true\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(dir.join("agent")).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(dir.join("agent"), perms).unwrap();
        }
    }

    #[test]
    fn install_and_uninstall_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("pkg");
        sample_pkg(&pkg, "0.1.0");
        let root = tmp.path().join("drivers");
        clear_pending_restart("fake");

        let installed = install_from_dir(&pkg, &root).unwrap();
        assert_eq!(installed.version, "0.1.0");
        assert!(is_pending_restart("fake"));
        assert!(root.join("fake").join("agent").is_file());

        uninstall("fake", &root).unwrap();
        assert!(!root.join("fake").exists());
        assert!(!is_pending_restart("fake"));
    }

    #[test]
    fn reject_dot_ids_without_touching_drivers_root() {
        assert!(!valid_id("."));
        assert!(!valid_id(".."));
        assert!(!valid_id(""));
        assert!(!valid_id("a/b"));
        assert!(valid_id("fake-1.2"));

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("drivers");
        fs::create_dir_all(&root).unwrap();
        let sentinel = root.join("keep-me");
        fs::write(&sentinel, b"precious").unwrap();

        for bad in [".", ".."] {
            let err = uninstall(bad, &root).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Config);
        }
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "precious");
    }

    #[test]
    fn reject_bad_protocol_version() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("pkg");
        fs::create_dir_all(&pkg).unwrap();
        let bad = AgentManifest {
            id: "fake".into(),
            display_name: "Fake".into(),
            version: "0.1.0".into(),
            protocol_version: 999,
            executable: "agent".into(),
        };
        let text = serde_json::to_string(&bad).unwrap();
        fs::write(pkg.join("manifest.json"), text).unwrap();
        fs::write(pkg.join("agent"), b"x").unwrap();
        let err = install_from_dir(&pkg, &tmp.path().join("drivers")).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Protocol);
    }
}
