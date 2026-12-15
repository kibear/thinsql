# Agent 接入连接对话框设计

## 意图

打通混合驱动闭环：驱动管理已可安装 Agent，连接对话框与 `Registry` 创建路径也要能选已安装 Agent，对齐别的客户端「内置 + 可选扩展驱动」体验。不引入 JDBC / JVM。

前置：[混合驱动管理设计](2026-12-03-hybrid-driver-manager-design.md)（安装、协议、待重启语义保持不变）。本期里程碑见 [功能缺口里程碑](2026-12-15-feature-gap-milestone.md)。

## Approaches

| 方案 | 取舍 |
|------|------|
| 给每个 Agent 加 `DriverKind` 变体 | 否：枚举无法表达动态 id，且污染内置三库分支 |
| 连接 UI 仍隐藏，仅环境变量 | 否：达不到产品闭环 |
| **`ConnectionConfig` 增加可选 `agent_id`，kind 保留内置枚举或占位** | **采用**（见下方模型） |

## 目标 / 非目标

**目标**

- 连接对话框「驱动」下拉：内置 MySQL / PostgreSQL / Oracle + 已安装且 `Ready` 的 Agent（来自 `catalog::list_drivers`）
- 选中 Agent 时保存 `agent_id`；连接时走 `Registry::create_agent(id)` 而非 `create(kind)`
- 测试连接、保存、编辑、侧栏展示名称与驱动管理一致
- Agent 处于「待重启」时允许建配置，但连接/测试给出明确提示（重连或重启后再生效）
- 未安装任何 Agent 时 UI 与今日一致，仅显示三内置

**非目标**

- 在线驱动商店、批量升级、运行时监控（仍为 P2）
- 把 MySQL / PG / Oracle 改成 Agent
- 本期接入某个真实第三方言 Agent 二进制（可用 `fake-agent` 做 UI/配置验收）
- 改变 JSON-RPC 协议或安装目录布局

## 数据模型

在 [`ConnectionConfig`](../../../crates/thinsql-core/src/model.rs) 上增加：

```rust
/// 非空表示使用已安装 Agent；此时 `kind` 仅作展示/兼容回退，不走内置 Registry::create。
#[serde(default, skip_serializing_if = "Option::is_none")]
pub agent_id: Option<String>,
```

约束：

- `agent_id.is_some()` → `state.connect` / 测试连接调用 `Registry::create_agent`
- `agent_id.is_none()` → 现有 `Registry::create(cfg.kind)` 路径不变
- 旧 `config.json` 无该字段时反序列化为 `None`（兼容）
- **不**把动态 Agent 写进 `DriverKind` 枚举

`kind` 在选 Agent 时的处理（Ruling）：

- 表单仍要求一个 `DriverKind` 默认值（建议 `Postgres` 或上次内置选择）仅用于少数仍按 kind 分支的 UI（如 EXPLAIN 包装、默认端口）；长期这些应改读 `Capabilities` / Agent 握手结果
- 侧栏/顶栏展示优先用 Agent manifest 的显示名（catalog 已有），避免显示成「PostgreSQL」误导

若实现中发现某条路径硬依赖 `kind` 且 Agent 行为错误，应改为读 Session 侧缓存的 `Capabilities`，而不是扩展 `DriverKind`。

## UI

- 文件：[`connection_dialog.rs`](../../../crates/thinsql-app/src/panels/connection_dialog.rs)
- 驱动选项构建：`builtin_entries()` + `list_drivers()` 中 `source == Agent && status` 可用项
- 主机/端口/用户/库/SSL/SSH：与内置相同字段；Agent 不认识的项由 Agent `connect` 忽略或报错（协议已有 ConnectParams）
- 删除已安装 Agent 后：仍引用该 `agent_id` 的连接在连接时失败，错误信息提示「驱动已卸载」；不自动删连接配置

## 状态与创建路径

- [`state.rs`](../../../crates/thinsql-app/src/state.rs) `connect`：若 `cfg.agent_id` 有值 → `Registry::create_agent`；否则现逻辑
- 测试连接任务同步分支
- 驱动管理卸载：可选地扫描连接列表，对引用该 id 的项给一次 toast（非必须；最小实现可只在连接失败时提示）

## 与旧设计的关系

[2026-12-03 设计](2026-12-03-hybrid-driver-manager-design.md) 写明「本期连接对话框不暴露 Agent」。**本 spec 覆盖该限制**，作为下一期范围；安装/协议/待重启语义不改写旧文，以免混淆已交付部分。

## 测试

- `ConnectionConfig` 序列化：无 `agent_id` 的旧 JSON 可加载；有 `agent_id` 往返保持
- `connect` 分支：假配置带 `agent_id` 时调用 create_agent（可用单测 mock / 目录内 fake manifest，不强制起真进程）
- UI 可测：选项列表包含 catalog 中的 agent id（若现有 dialog 单测风格允许）

## 实现顺序建议

1. 模型字段 + config 兼容 + `state.connect` / 测试连接分支
2. 连接对话框下拉与 `assemble_config`
3. 展示名与待重启提示
4. 文档：`AGENTS.md` 硬性约束第 8 条改为「连接对话框可选用已安装 Agent」
