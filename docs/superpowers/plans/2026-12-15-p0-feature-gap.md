
# P0 功能缺口 Implementation Plan

> **For agentic workers:** Use executing-plans or subagent-driven-development；逐步打勾。未获用户明确要求时**不要 git commit**。

**Goal:** 交付里程碑 P0，使日常写 SQL / 看表改表接近别的客户端常用体验，且不引入 AI/MCP/中间件等刻意不做项。

**Architecture:** 补全与过滤走现有 `AppState` → `Session` → `DatabaseProvider`；列元数据缓存在 `ConnEntry`；Agent 用 `ConnectionConfig.agent_id` 分支 `Registry::create_agent`；片段与标签恢复落盘到配置目录旁 JSON，启动时只恢复状态不自动跑查询。

**Tech Stack:** Rust 2024、`thinsql-core` / `thinsql-app`、gpui-kit、现有 `Command`/`Event`、i18n `t`/`tr`。

**Spec:**
- [docs/superpowers/specs/2026-12-15-feature-gap-milestone.md](docs/superpowers/specs/2026-12-15-feature-gap-milestone.md)
- [docs/superpowers/specs/2026-12-15-metadata-sql-completion-design.md](docs/superpowers/specs/2026-12-15-metadata-sql-completion-design.md)
- [docs/superpowers/specs/2026-12-15-agent-connection-dialog-design.md](docs/superpowers/specs/2026-12-15-agent-connection-dialog-design.md)

执行开始时把本计划正文同步到 `docs/superpowers/plans/2026-12-15-p0-feature-gap.md`（仓库内可追踪副本）。

## Global Constraints

- 方言知识只进 `thinsql-core/src/drivers/`；公共层禁 `if mysql` / `match DriverKind` 做方言分支（工厂与类型表除外）
- UI 不持 DB 句柄；补全禁 UI 线程直连库
- 用户可见文案：`t`/`tr` + [`i18n.rs`](crates/thinsql-app/src/i18n.rs) EN 表
- 不引入 JVM/JDBC；不实现 AI/MCP/中间件/插件商店
- 文档与注释不出现真实第三方客户端品牌名（用「别的客户端」等泛称）

## Review Focus

- 断线后自动重连恰好一次，避免失败风暴
- 旧 `config.json` 无 `agent_id` 仍可加载
- Agent 连接侧栏展示名不得误显示成内置库名
- 列缓存在断开/刷新/结构应用后失效，避免补过期列
- 标签恢复不自动执行 SQL（防误写）

---

### Task 1: ConnEntry 列缓存

**Files:**
- Modify: [`crates/thinsql-app/src/state.rs`](crates/thinsql-app/src/state.rs)（`ConnEntry`、事件处理）
- Test: `crates/thinsql-app` 内现有 state 测试模块或新建同 crate `#[cfg(test)]`

**Produces:** `ConnEntry` 上 `column_cache: HashMap<(Option<String>, String), Vec<String>>`（或等价结构）+ `put_columns` / `get_columns` / `invalidate_columns`；单连接最多 256 表，超出丢最旧。

- [ ] 写失败测试：`put` 后 `get` 命中；`invalidate` 后未命中；断开连接清空
- [ ] 实现缓存 API；在 `Event::Columns` / `StructureLoaded` 成功路径写入；`refresh_connection` / disconnect / `StructureApplied` 时失效
- [ ] `cargo test -p thinsql-app` 相关用例通过

### Task 2: 元数据 SQL 补全

**Files:**
- Modify: [`crates/thinsql-app/src/panels/editor.rs`](crates/thinsql-app/src/panels/editor.rs)
- Create（建议）: `crates/thinsql-app/src/sql_context.rs`（别名/qualifier 纯函数，无 gpui）
- Modify: [`crates/thinsql-core/src/drivers/mod.rs`](crates/thinsql-core/src/drivers/mod.rs)（或旁路文件）导出 `common_sql_functions(kind) -> &'static [&'static str]`；Agent 用通用子集

**Consumes:** Task 1 缓存；缺缓存时 `send(ListColumns)`（已有 Command）

**Produces:** 增强后的 `SqlCompletionProvider`；`parse_table_aliases(sql) -> Vec<(table, alias)>`；`qualifier_columns(...)`

- [ ] 单测：`FROM users u JOIN orders o` 解析出别名；`u.` 映射到 `users`
- [ ] 补全优先级：上下文列 → 对象名 → 关键字/函数；上限 80
- [ ] `table.`/`alias.` 列优先；未缓存则发 `ListColumns`，本次候选可先退化为对象名
- [ ] `cargo test -p thinsql-app`；`cargo test -p thinsql-core`（若函数表有测）

### Task 3: 结果网格列级过滤

**Locked behavior:** 保留现有 WHERE 文本框；表数据标签下，列头/单元格右键增加「筛选包含 / 筛选等于」（把片段追加或替换进 `data_filter` 后调用现有 `apply_table_filter`）；结果工具栏增加「结果内查找」字符串，仅客户端过滤当前已加载行的显示（不改 SQL）。任意 SQL 结果标签只提供结果内查找，不伪造服务端翻页。

**Files:**
- Modify: [`crates/thinsql-app/src/panels/results.rs`](crates/thinsql-app/src/panels/results.rs)、[`state.rs`](crates/thinsql-app/src/state.rs)
- Modify: [`i18n.rs`](crates/thinsql-app/src/i18n.rs)

- [ ] 单测或纯函数：给定列名与值，生成 filter 片段（标识符用连接 `Capabilities`/quote，经已有路径，禁止在 results 里硬编码反引号方言）
- [ ] 右键菜单 + `apply_table_filter` 接线；结果内查找状态挂在 `QueryTab`
- [ ] i18n 中英条目齐全
- [ ] `cargo test -p thinsql-app`

### Task 4: `agent_id` 模型与 connect 分支

**Files:**
- Modify: [`crates/thinsql-core/src/model.rs`](crates/thinsql-core/src/model.rs) `ConnectionConfig`
- Modify: [`crates/thinsql-app/src/state.rs`](crates/thinsql-app/src/state.rs) `connect`
- Modify: [`connection_dialog.rs`](crates/thinsql-app/src/panels/connection_dialog.rs) 测试连接任务
- Test: `crates/thinsql-core/src/config.rs` 或 model 序列化测

**Produces:** `agent_id: Option<String>`；`agent_id.is_some()` → `Registry::create_agent`，否则 `create(kind)`

- [ ] 测试：旧 JSON 无字段 → `None`；有字段往返保持
- [ ] 实现字段与 `connect` / 测试连接分支；缺失驱动时报「驱动已卸载」类 i18n 错误
- [ ] `cargo test -p thinsql-core`；相关 app 测

### Task 5: 连接对话框暴露 Agent

**Files:**
- Modify: [`connection_dialog.rs`](crates/thinsql-app/src/panels/connection_dialog.rs)、[`sidebar.rs`](crates/thinsql-app/src/panels/sidebar.rs) / 顶栏展示名、[`i18n.rs`](crates/thinsql-app/src/i18n.rs)、[`AGENTS.md`](AGENTS.md) 第 8 条

**Consumes:** Task 4；[`catalog::list_drivers`](crates/thinsql-core/src/drivers/catalog.rs)

- [ ] 驱动下拉 = 三内置 + `Ready` Agent；选 Agent 写入 `agent_id`，`kind` 默认 `Postgres`（仅占位）
- [ ] 待重启 Agent 可选但连接/测试提示需重连或重启
- [ ] 侧栏/顶栏优先 catalog 显示名
- [ ] 更新 AGENTS.md：连接对话框可选用已安装 Agent
- [ ] 手工或单测：无 Agent 时 UI 与今日一致

### Task 6: 连接颜色 UI

**Locked behavior:** 对话框提供固定 8 色色板（存 `ConnectionConfig.color` 为 hex 或色板 id）；侧栏连接节点显示色点。模型字段已存在。

**Files:**
- Modify: [`connection_dialog.rs`](crates/thinsql-app/src/panels/connection_dialog.rs)、[`tree_model.rs`](crates/thinsql-app/src/panels/tree_model.rs) 或 [`sidebar.rs`](crates/thinsql-app/src/panels/sidebar.rs)、[`i18n.rs`](crates/thinsql-app/src/i18n.rs)

- [ ] 色板写入 `assemble_config`；树渲染色点
- [ ] i18n（若有「颜色」标签）

### Task 7: 断线自动重连

**Locked behavior:** 查询/元数据返回连接类失败，或 session 不可用且该连接先前为 `Connected` 时，自动 `connect` **至多一次**（`ConnEntry` 上 `reconnect_attempted` 标志；用户手动断开不重连；成功后清标志）。

**Files:**
- Modify: [`state.rs`](crates/thinsql-app/src/state.rs)、[`i18n.rs`](crates/thinsql-app/src/i18n.rs)

- [ ] 单测或逻辑测：失败 → 触发一次 reconnect；第二次失败不再自动连
- [ ] 状态栏/toast 提示「正在重连…」

### Task 8: SQL 片段

**Locked behavior:** 新持久化 `snippets.json`（目录同 config），API 仿 [`saved_queries`](crates/thinsql-core/src/saved_queries.rs)；侧栏增加「片段」模式或在已保存旁列出；编辑器命令「插入片段」打开选择。不做云同步。

**Files:**
- Create: `crates/thinsql-core/src/snippets.rs`
- Modify: core `lib.rs`、[`state.rs`](crates/thinsql-app/src/state.rs)、[`sidebar.rs`](crates/thinsql-app/src/panels/sidebar.rs)、[`workspace.rs`](crates/thinsql-app/src/panels/workspace.rs)、[`i18n.rs`](crates/thinsql-app/src/i18n.rs)

- [ ] core 单测：upsert/remove/load 往返
- [ ] UI：增删改插；文案 i18n

### Task 9: 标签会话恢复

**Locked behavior:** 变更时写 `workspace.json`（打开的查询/表标签：`conn_id`、类型、SQL 文本或表引用；截断单标签 SQL 至与编辑器上限一致）；启动加载连接后恢复标签，**不**自动 `execute`；表标签恢复后可按现有「未连接则 waiting_connect」逻辑，仅在用户已连上时再预览属可接受——默认恢复为未执行的编辑器/表标签状态，需用户点运行或沿用显式打开表行为时再查。选定：**恢复表标签时若连接已连上则走现有 `open_table_tab` 预览；纯 SQL 标签只恢复文本不执行。**

**Files:**
- Create: `crates/thinsql-core/src/workspace_state.rs`（或 app 侧 `workspace_persist.rs`）
- Modify: [`state.rs`](crates/thinsql-app/src/state.rs)、[`workspace.rs`](crates/thinsql-app/src/panels/workspace.rs)

- [ ] 序列化往返单测
- [ ] 启动恢复；关闭应用路径 debounce 保存

### Task 10: 收尾校验

- [ ] `rg 't\(|tr\('` 对照本里程碑改动文件与 `i18n.rs` EN
- [ ] `cargo test -p thinsql-core`；`cargo test -p thinsql-app`；若动 Agent 路径则 `cargo test -p thinsql-fake-agent`
- [ ] 确认无真实第三方客户端品牌名残留于本次改动文档/注释
- [ ] 不自动 commit；需要时由用户要求再提交

## 刻意不做（本计划）

P1/P2 与里程碑「刻意不做」整表：ER、Schema Diff、可视化计划、AI/MCP、中间件等。