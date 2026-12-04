//! rustls CryptoProvider 初始化。
//!
//! `mysql`（ring）与 `oracledb`（默认 aws-lc-rs）同时进依赖树后，rustls 无法自动选后端，
//! TLS 握手会直接失败。进程内尽早安装 ring（与 mysql 的 `rustls-tls-ring` 一致）。

use std::sync::Once;

static INSTALL: Once = Once::new();

/// 幂等：安装 rustls ring 默认 CryptoProvider。已安装则忽略。
pub fn ensure_rustls_crypto_provider() {
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}
