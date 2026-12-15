# 混合驱动管理设计（内置 + 可选 Agent）

## 意图

对照别的客户端的可扩展思路：内置数据库驱动保持编译进主程序；可更新的可选驱动以**独立 Agent 进程**安装，替换文件后**重启应用或断开重连**生效。不做 JDBC，不把 MySQL / PostgreSQL / Oracle 拆出进程。

## 目标

- 驱动管理 UI：内置驱动只读版本；Agent 可导入 / 卸载，升级后提示重连或重启
- Agent 落盘为独立可执行文件，主程序经 JSON-RPC（stdin/stdout）调用
- `DatabaseProvider` / `Session` 边界不变；Agent 由适配器实现同一 trait

## 非目标

- 不把现有三种内置库改成 Agent
- 不上 JVM / JDBC；不做进程内 `dlopen` 换 crate
- 本期不接入真实第三种库；真实库另开任务
- 本期不做在线注册中心批量升级与运行时监控（P2）

## Approaches

| 方案 | 取舍 |
|---|---|
| 全量 Agent 化 | 否：冲击大，违背轻量 |
| 仅发版 UI 展示版本 | 否：达不到可更新驱动 |
| **混合：内置保留 + 可选 Agent** | **采用** |

## 架构

- 内置：`Registry::create(DriverKind)` → `drivers::{mysql,postgres,oracle}`
- Agent：`Registry::create_agent(id)` → `AgentProvider` spawn 已安装二进制
- 安装根：`THINSQL_DRIVERS_DIR` 或 `XDG_DATA_HOME/thinsql/drivers`（默认 `~/.local/share/thinsql/drivers`）
- 包布局：`drivers/<id>/manifest.json` + 可执行文件（默认名 `agent`）
- 协议：JSON-RPC 2.0，一行一帧；`protocol_version` 硬性校验（当前为 `1`）
- `ConnectionConfig.kind` 本期不改；连接对话框不暴露 Agent 库

## 生效语义

升级/导入替换磁盘文件后，将该 agent id 标为「待重启」。新 Session 启动的新进程会加载新文件；已有连接需用户断开重连或重启应用。

## 建造者可自行决定

- 假 Agent 放在 `tools/fake-agent`
- 离线导入支持 ZIP 与已解压目录
- 跨进程取消：P0 粗粒度（检查 cancel token；必要时依赖进程生命周期）

## 相关修复

引入 `oracledb` 后与 `mysql` 的 rustls 后端并存（ring + aws-lc-rs），进程必须调用 `ensure_rustls_crypto_provider()`，否则 MySQL `SslMode::Prefer/Required` 连接会在握手失败。
