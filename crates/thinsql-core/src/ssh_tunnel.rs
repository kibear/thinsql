//! 通过系统 OpenSSH 建立本地端口转发。
//!
//! 不链接 libssh2：本机构建环境通常无 `-dev` 包；桌面机几乎都有 `ssh`。

use std::io::Write;
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::{Error, ErrorKind};
use crate::model::ConnectionConfig;

/// 存活中的本地转发；Drop 时杀进程。
pub struct SshTunnel {
    child: Child,
    pub local_port: u16,
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 创建 askpass 脚本：临时文件以随机名 + 0600 + O_EXCL 创建（仅 owner 可读，
/// 杜绝符号链接抢注与密码泄露），写入完成后才补执行位。
/// 返回 `NamedTempFile`，作用域结束自动删除，覆盖所有早退路径。
fn create_askpass_file(password: &str) -> Result<tempfile::NamedTempFile, Error> {
    let mut file = tempfile::Builder::new()
        .prefix("thinsql-askpass-")
        .suffix(".sh")
        .tempfile()
        .map_err(|err| Error::new(ErrorKind::Internal, format!("创建 askpass 失败: {err}")))?;
    writeln!(file, "#!/bin/sh\necho '{}'", password.replace('\'', "'\\''"))
        .map_err(|err| Error::new(ErrorKind::Internal, format!("写入 askpass 失败: {err}")))?;
    file.flush()
        .map_err(|err| Error::new(ErrorKind::Internal, format!("刷新 askpass 失败: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = file
            .as_file()
            .metadata()
            .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
            .permissions();
        perms.set_mode(0o700);
        file.as_file()
            .set_permissions(perms)
            .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?;
    }
    Ok(file)
}

fn pick_local_port() -> Result<u16, Error> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|err| {
        Error::new(
            ErrorKind::Internal,
            format!("无法分配本地转发端口: {err}"),
        )
    })?;
    let port = listener
        .local_addr()
        .map_err(|err| Error::new(ErrorKind::Internal, format!("读取本地端口失败: {err}")))?
        .port();
    drop(listener);
    Ok(port)
}

/// 若配置启用 SSH，则建立转发并返回改写后的连接目标（连 127.0.0.1:local）。
pub fn maybe_open(
    cfg: &ConnectionConfig,
    ssh_password: Option<&str>,
) -> Result<(ConnectionConfig, Option<SshTunnel>), Error> {
    if !cfg.ssh_enabled {
        return Ok((cfg.clone(), None));
    }
    let ssh_host = cfg
        .ssh_host
        .as_deref()
        .filter(|h| !h.trim().is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Config, "已启用 SSH，但未填写跳板主机"))?;
    let ssh_user = cfg
        .ssh_user
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Config, "已启用 SSH，但未填写跳板用户"))?;
    let ssh_port = if cfg.ssh_port == 0 { 22 } else { cfg.ssh_port };

    let local_port = pick_local_port()?;
    let forward = format!("{local_port}:{}:{}", cfg.host, cfg.port);
    let target = format!("{ssh_user}@{ssh_host}");

    let mut cmd = Command::new("ssh");
    cmd.arg("-N")
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new")
        .arg("-o")
        .arg("BatchMode=no")
        .arg("-L")
        .arg(&forward)
        .arg("-p")
        .arg(ssh_port.to_string())
        .arg(&target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    if let Some(key) = cfg.ssh_key_path.as_deref().filter(|p| !p.trim().is_empty()) {
        cmd.arg("-i").arg(key);
    }

    // 密码：写临时 askpass（随机名 + 严格权限 + 自动清理）；
    // 无密码且无密钥时让 ssh 自行失败并带回错误信息。
    let askpass = if let Some(pw) = ssh_password.filter(|p| !p.is_empty()) {
        let file = create_askpass_file(pw)?;
        cmd.env("SSH_ASKPASS", file.path());
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "thinsql:0");
        Some(file)
    } else {
        None
    };

    let mut child = cmd.spawn().map_err(|err| {
        Error::new(
            ErrorKind::Internal,
            format!("启动 ssh 失败（请确认已安装 OpenSSH 客户端）: {err}"),
        )
    })?;

    // 等本地端口可连，或 ssh 提前退出。
    let deadline = Instant::now() + Duration::from_secs(15);
    let addr: std::net::SocketAddr = format!("127.0.0.1:{local_port}")
        .parse()
        .map_err(|err| Error::new(ErrorKind::Internal, format!("解析本地地址失败: {err}")))?;
    loop {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new(
                ErrorKind::Timeout,
                "SSH 隧道建立超时：请检查跳板机地址、端口、密钥或密码",
            ));
        }
        if let Ok(Some(status)) = child.try_wait() {
            let stderr = child
                .stderr
                .as_mut()
                .and_then(|s| {
                    let mut buf = String::new();
                    let _ = std::io::Read::read_to_string(s, &mut buf);
                    Some(buf)
                })
                .unwrap_or_default();
            return Err(Error::new(
                ErrorKind::Network,
                format!(
                    "SSH 隧道退出（{status}）{}",
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", stderr.trim())
                    }
                ),
            ));
        }
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // 端口可连后释放 askpass；早退路径（spawn 失败/超时/ssh 退出）由 NamedTempFile 的 Drop 兜底清理。
    drop(askpass);

    let mut rewritten = cfg.clone();
    rewritten.host = "127.0.0.1".into();
    rewritten.port = local_port;
    // 经隧道后对端已是数据库本机，SSL 仍按原配置；不改 ssl。
    Ok((
        rewritten,
        Some(SshTunnel { child, local_port }),
    ))
}
