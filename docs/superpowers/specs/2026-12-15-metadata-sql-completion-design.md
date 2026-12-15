# 元数据感知 SQL 补全设计

## 意图

把编辑器补全从「关键字 + 侧栏已加载对象名 + 当前结果列」提升到别的客户端日常可用的元数据级：表别名后补列、`schema.table` / `table.column`、常用方言函数。不引入语言服务器进程。

## Approaches

| 方案 | 取舍 |
|------|------|
| 外挂 SQL LSP | 否：多进程与依赖，违背轻量 |
| 仅加强关键字表 | 否：达不到列级补全 |
| **UI 侧缓存 + 复用 `list_columns`** | **采用**：不改 `DatabaseProvider` 契约，补全仍同步读缓存 |

## 目标 / 非目标

**目标**

- 触发字符：字母、数字、`_`、`.`（保持现有 `is_completion_trigger`）
- 候选优先级（高 → 低）：上下文列 → 当前 schema 对象 → 关键字 / 方言函数
- `table.` / `alias.` 后优先出该表列；`schema.` 后出该 schema 下已缓存对象
- 列数据来自缓存；未命中时经 Session 异步 `ListColumns`，写回缓存后再刷新候选（首次可暂时只有对象名）
- 条数上限仍约 80，去重排序；文案走 i18n 仅当出现用户可见状态提示

**非目标**

- 完整 SQL 语义分析 / 子查询作用域
- JOIN 条件智能推断、跨库联邦补全
- 把方言函数表散落到公共层 `if mysql`（函数表放 `drivers/` 或按 `DriverKind` 的只读静态表，经工厂导出）

## 缓存策略

- **键**：`(conn_id, schema?, table_name)` → `Vec<ColumnMeta>`（或仅列名 + 类型短名）
- **存放**：`AppState` / `ConnEntry` 上，与侧栏 `objects` 同级；断开连接时清空该连接缓存
- **填充**：
  1. 打开表数据 / 结构标签、`ListColumns` / `LoadStructure` 成功时写入
  2. 补全路径发现缺缓存时：`Session::send(Command::ListColumns { … })`，在对应 `Event` 里写入后不强制打断用户输入
- **失效**：侧栏「刷新」、`ApplyStructure` 成功、显式刷新连接 → 丢弃该 schema 或整连接的列缓存
- **上限**：单连接缓存表数可封顶（建议 256）；超出按 LRU 丢最旧，避免大库拖垮内存

## 与现有代码的关系

- 改动主入口：[`crates/thinsql-app/src/panels/editor.rs`](../../../crates/thinsql-app/src/panels/editor.rs) 的 `SqlCompletionProvider`
- 元数据拉取：已有 `Command::ListColumns` / `Event::Columns`（及结构加载路径）；补全**禁止**在 UI 线程直连 DB
- 对象名：继续读 `ConnEntry.objects`（侧栏懒加载结果）；未展开的分组补全不到属可接受
- 方言函数：新增 `drivers` 侧只读列表（或 `navigator` 旁的静态表），由 `DriverKind` / 能力查询导出；Agent 连接可用通用子集

## 上下文解析（最小）

一期只做启发式，不写完整 parser：

1. 取光标前前缀；若含 `.`，左段视为 qualifier（可能是 schema、表或别名）
2. 在当前 SQL 文本（或选区所在语句）里用简单正则/扫描找 `FROM`/`JOIN` 后的 `name [AS] alias`
3. qualifier 命中别名或表名 → 列候选；否则当 schema 或裸表名查缓存

误判时可退化为「全局已缓存列 + 对象名」，不得崩溃或阻塞渲染。

## 测试

- 单元：qualifier / 别名扫描纯函数（无 gpui）
- 状态：写入/失效列缓存的 `AppState` 单测
- 不要求端到端键盘录制

## 实现顺序建议

1. `ConnEntry` 列缓存 + ListColumns / Structure 路径写入与失效
2. `SqlCompletionProvider` 接缓存与 `table.` 列优先
3. 别名启发式
4. 方言函数静态表
