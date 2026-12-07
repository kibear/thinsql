# 冷 slate 柔和主题设计

## 意图

眼睛更舒服、更「产品」；同一主题内对比克制——选中按钮/列表不要相对周围表面跳得太狠。

## Approaches

- **已选：冷 slate 产品感** — 蓝灰中性色 + 降饱和主色 + 弱对比选中洗底
- 未选：暖墨产品感；现有 VS Code 炭灰微调

## 目标 / 非目标

- **目标**：Dark + Light 成对的蓝灰中性色；主色降饱和；选中靠淡洗底 + 轻明度差
- **非目标**：不改布局/组件；不加多套主题预设；不改语义色（除非明显刺眼）
- **反目标**：为「好看」提高选中对比或把主按钮做成高亮色块

## 约束

- raw hex 只出现在 `crates/thinsql-app/src/theme.rs`
- 面板继续使用 `cx.theme()` semantic tokens
- 流程：`Theme::change` → `apply_brand_primary` → `apply_dark_surfaces` / `apply_light_surfaces`
- 正文保持可读；交互态刻意弱对比

## 色板

### Dark

| 角色 | Hex |
|------|-----|
| BG | `#1a1d23` |
| SURFACE | `#22262e` |
| MUTED | `#2a303a` |
| BORDER | `#343b48` |
| FG | `#c8cdd6` |
| MUTED_FG | `#8b93a7` |
| TABLE_HEAD_FG | `#a8b0c0` |
| PRIMARY | `#6b8fd4` |
| PRIMARY_HOVER | `#5d81c4` |
| PRIMARY_ACTIVE | `#4f73b4` |
| PRIMARY_SOFT_BORDER | `#5a7399` |

选中：`selection` / `list_active` / `table_active` 约 0.14–0.16 opacity；描边用 soft border 半透明。

### Light

| 角色 | Hex |
|------|-----|
| BG | `#f4f6f9` |
| SURFACE | `#eef1f6` |
| MUTED | `#e4e9f0` |
| BORDER | `#d0d7e2` |
| FG | `#2a3140` |
| MUTED_FG | `#5f6779` |
| TABLE_HEAD_FG | `#4a5366` |

主色与 Dark 同色相；accent 两侧均用 muted 作悬停底，不用高饱和蓝。

### 半径

`RADIUS = 6`（产品感靠色相，不靠加大圆角）。

## 留给实现的细节

- Dark/Light 表面覆盖 token 列表应对称（已由 `apply_surfaces` 共享）
- Light 的 hover/active 用 darken，Dark 用 lighten
