//! 可选 Agent 驱动：独立进程 + JSON-RPC，安装后重连/重启生效。

pub mod install;
pub mod protocol;
pub mod provider;

pub use install::{install_from_dir, install_from_zip, uninstall, AgentManifest};
pub use provider::AgentProvider;
