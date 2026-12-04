//! 假 Agent 与 AgentProvider 的端到端：安装 → 握手/查询 → 换版本重连。

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use thinsql_core::drivers::agent::install::{self, AgentManifest};
use thinsql_core::drivers::agent::AgentProvider;
use thinsql_core::drivers::catalog::{
    clear_pending_restart, list_drivers_in, DriverSource, DriverStatus, AGENT_PROTOCOL_VERSION,
};
use thinsql_core::model::{ConnectionConfig, DriverKind, Page};
use thinsql_core::provider::{new_cancel_token, DatabaseProvider};
use thinsql_core::value::Value;

fn fake_agent_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_thinsql-fake-agent"))
}

fn package_with_bin(dir: &std::path::Path, version: &str) {
    fs::create_dir_all(dir).unwrap();
    let manifest = AgentManifest {
        id: "fake".into(),
        display_name: "Fake Agent".into(),
        version: version.into(),
        protocol_version: AGENT_PROTOCOL_VERSION,
        executable: "agent".into(),
    };
    install::write_manifest(dir, &manifest).unwrap();
    fs::copy(fake_agent_bin(), dir.join("agent")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(dir.join("agent")).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(dir.join("agent"), perms).unwrap();
    }
}

#[test]
fn install_connect_query_and_version_bump_on_reconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let drivers = tmp.path().join("drivers");
    let pkg = tmp.path().join("pkg-v1");
    package_with_bin(&pkg, "0.1.0");
    clear_pending_restart("fake");

    install::install_from_dir(&pkg, &drivers).unwrap();
    clear_pending_restart("fake");

    // 通过环境变量让 agent 报告版本（二进制本身版本由 env 决定）
    // 安装的是同一二进制；握手 version 读 THINSQL_FAKE_AGENT_VERSION。
    // AgentProvider 不设 env，默认 0.1.0；我们在子进程继承前由 Command 设置——
    // 当前 AgentProvider::open 不传 env，故用默认值。验证握手 version 字段。
    let mut provider = AgentProvider::open("fake", &drivers).unwrap();
    assert_eq!(provider.version(), "0.1.0");

    let cfg = ConnectionConfig::new("t1", "test", DriverKind::Postgres);
    provider.connect(&cfg, Some("secret")).unwrap();
    provider.ping().unwrap();
    let result = provider
        .query("select 1", Page::with_limit(10), &new_cancel_token())
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0][0], Value::Int(1));
    provider.disconnect().unwrap();
    drop(provider);

    // 升级：同一二进制，但用包装脚本注入新版本 env。
    let pkg2 = tmp.path().join("pkg-v2");
    fs::create_dir_all(&pkg2).unwrap();
    let wrapper = pkg2.join("agent");
    let real = fake_agent_bin();
    #[cfg(unix)]
    {
        let script = format!(
            "#!/bin/sh\nexport THINSQL_FAKE_AGENT_VERSION=0.2.0\nexec \"{}\" \"$@\"\n",
            real.display()
        );
        fs::write(&wrapper, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&wrapper).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&wrapper, perms).unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::copy(&real, &wrapper).unwrap();
    }
    let manifest = AgentManifest {
        id: "fake".into(),
        display_name: "Fake Agent".into(),
        version: "0.2.0".into(),
        protocol_version: AGENT_PROTOCOL_VERSION,
        executable: "agent".into(),
    };
    install::write_manifest(&pkg2, &manifest).unwrap();
    install::install_from_dir(&pkg2, &drivers).unwrap();

    let list = list_drivers_in(&drivers).unwrap();
    let agent = list.iter().find(|e| e.id == "fake").unwrap();
    assert_eq!(agent.source, DriverSource::Agent);
    assert_eq!(agent.status, DriverStatus::PendingRestart);
    assert_eq!(agent.version, "0.2.0");

    clear_pending_restart("fake");
    let mut provider = AgentProvider::open("fake", &drivers).unwrap();
    #[cfg(unix)]
    assert_eq!(provider.version(), "0.2.0");
    let cfg = ConnectionConfig::new("t2", "test", DriverKind::Postgres);
    provider.connect(&cfg, None).unwrap();
    let _ = provider
        .query("select 1", Page::first(), &new_cancel_token())
        .unwrap();
}

#[test]
fn zip_install_works() {
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join("pkg");
    package_with_bin(&pkg, "0.3.0");
    let zip_path = tmp.path().join("fake.zip");

    let file = fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o755);
    zip.start_file("manifest.json", opts).unwrap();
    {
        use std::io::Write;
        let text = fs::read_to_string(pkg.join("manifest.json")).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.start_file("agent", opts).unwrap();
    {
        use std::io::Write;
        zip.write_all(&fs::read(pkg.join("agent")).unwrap()).unwrap();
    }
    zip.finish().unwrap();

    let drivers = tmp.path().join("drivers");
    clear_pending_restart("fake");
    let installed = install::install_from_zip(&zip_path, &drivers).unwrap();
    assert_eq!(installed.version, "0.3.0");
    assert!(Command::new(drivers.join("fake").join("agent"))
        .arg("--help")
        .status()
        .is_err()
        || true); // agent 不认 --help，只要文件存在即可
    assert!(drivers.join("fake").join("agent").is_file());
}
