//! 按标签的结果视图：数据网格、语句执行摘要、单元格编辑与导出。
//!
//! 每个标签一个实例，持有自己的表格状态与编辑上下文；数据用 Arc 共享，
//! 版本号变化时才把结果交给表格代理，不在每帧克隆行数据。

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui_kit::base::StyledExt;
use gpui_kit::component::IconName;
use gpui_kit::component::Sizable;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::table::{
    Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState,
};
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use thinsql_core::Value;
use thinsql_core::edit::locate_key;
use thinsql_core::model::{QueryResult, ResultColumn};
use thinsql_core::value::value_from_input;

use crate::i18n::{t, tr};
use thinsql_core::model::RowChange;

use crate::state::{
    AppState, CopyFormat, EditTarget, ExportFormat, RowPendingKind, StatementStatus, TabId,
    pending_cell_value, pending_inserts, row_pending_kind,
};
use crate::ui_icons::named_icon;

pub struct ResultDelegate {
    state: Entity<AppState>,
    tab: TabId,
    result: Option<Arc<QueryResult>>,
    summary: String,
    editing_cell: Option<(usize, usize)>,
    cell_input: Option<Entity<InputState>>,
    /// 自管多行选中（gpui-kit Table 仅单选）。
    selected_rows: BTreeSet<usize>,
    /// Shift 区间选中的锚点。
    selection_anchor: Option<usize>,
    /// Ctrl/Shift 点击后忽略紧随的 TableEvent::Select*，避免冲掉多选。
    ignore_next_table_select: bool,
}

impl ResultDelegate {
    fn new(state: Entity<AppState>, tab: TabId) -> Self {
        Self {
            state,
            tab,
            result: None,
            summary: t("尚无结果").into(),
            editing_cell: None,
            cell_input: None,
            selected_rows: BTreeSet::new(),
            selection_anchor: None,
            ignore_next_table_select: false,
        }
    }

    fn load(&mut self, result: Option<Arc<QueryResult>>, can_page: bool, running: bool) {
        self.selected_rows.clear();
        self.selection_anchor = None;
        self.summary = match result.as_ref() {
            None if running => t("正在执行…").into(),
            None => t("尚无结果").into(),
            Some(result) => match result.affected_rows {
                Some(affected) => tr(
                    "影响 {affected} 行 · {ms}ms",
                    &[
                        ("affected", &affected.to_string()),
                        ("ms", &result.elapsed.as_millis().to_string()),
                    ],
                ),
                None => {
                    let more = if !result.has_more {
                        ""
                    } else if can_page {
                        t("（还有更多）")
                    } else {
                        t("（已截断到一页）")
                    };
                    tr(
                        "{n} 行{more} · {ms}ms",
                        &[
                            ("n", &result.row_count().to_string()),
                            ("more", more),
                            ("ms", &result.elapsed.as_millis().to_string()),
                        ],
                    )
                }
            },
        };
        self.result = result;
    }

    fn result(&self) -> Option<&QueryResult> {
        self.result.as_deref()
    }

    /// 结果内查找后的数据行下标（不含待插入草稿行）。
    fn visible_base_indices(&self, cx: &App) -> Vec<usize> {
        let Some(result) = self.result() else {
            return Vec::new();
        };
        let needle = self
            .state
            .read(cx)
            .tab(self.tab)
            .map(|t| t.result_search.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if needle.is_empty() {
            return (0..result.rows.len()).collect();
        }
        result
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.iter()
                    .any(|v| v.display().to_ascii_lowercase().contains(&needle))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// 可视行 → 底层数据行下标（插入草稿仍用 `base + offset` 语义）。
    fn map_visual_row(&self, visual_ix: usize, cx: &App) -> usize {
        let indices = self.visible_base_indices(cx);
        if visual_ix < indices.len() {
            return indices[visual_ix];
        }
        let base = self.result().map(|r| r.rows.len()).unwrap_or(0);
        base + (visual_ix - indices.len())
    }

    fn pending_kind_for_row(&self, row_ix: usize, cx: &App) -> Option<RowPendingKind> {
        let row_ix = self.map_visual_row(row_ix, cx);
        let state = self.state.read(cx);
        let tab = state.tab(self.tab)?;
        if tab.pending_changes.is_empty() {
            return None;
        }
        let result = self.result()?;
        let base = result.rows.len();
        let inserts = pending_inserts(&tab.pending_changes).len();
        if row_ix >= base {
            // stripe filler 的 row_ix 也 ≥ base；只有草稿插入行才标 Inserted
            return is_pending_insert_row(row_ix, base, inserts)
                .then_some(RowPendingKind::Inserted);
        }
        if tab.current_pk.is_empty() {
            return None;
        }
        let row = result.rows.get(row_ix)?;
        let key = locate_key(&tab.current_pk, &result.columns, row).ok()?;
        row_pending_kind(&tab.pending_changes, &key)
    }

    /// 导出/删除用的数据行下标（结果内查找后映射回底层行）。
    fn selected_indices(&self, cx: &App) -> Vec<usize> {
        self.selected_rows
            .iter()
            .copied()
            .map(|ix| self.map_visual_row(ix, cx))
            .collect()
    }

    fn selected_count(&self) -> usize {
        self.selected_rows.len()
    }

    fn select_only(&mut self, row_ix: usize) {
        apply_row_selection(
            &mut self.selected_rows,
            &mut self.selection_anchor,
            row_ix,
            false,
            false,
        );
    }

    /// 返回是否用了 Ctrl/Cmd 或 Shift（需忽略随后的 Table Select*）。
    fn apply_row_click(&mut self, row_ix: usize, secondary: bool, shift: bool) -> bool {
        apply_row_selection(
            &mut self.selected_rows,
            &mut self.selection_anchor,
            row_ix,
            secondary,
            shift,
        )
    }

    fn ensure_row_selected(&mut self, row_ix: usize) {
        if !self.selected_rows.contains(&row_ix) {
            self.select_only(row_ix);
        }
    }
}

/// 普通点击单选；Ctrl/Cmd 切换；Shift 从锚点到当前行闭区间。
/// 返回是否用了修饰键（调用方据此忽略紧随的 Table Select*）。
fn apply_row_selection(
    selected_rows: &mut BTreeSet<usize>,
    selection_anchor: &mut Option<usize>,
    row_ix: usize,
    secondary: bool,
    shift: bool,
) -> bool {
    if shift {
        let anchor = selection_anchor.unwrap_or(row_ix);
        let (lo, hi) = if anchor <= row_ix {
            (anchor, row_ix)
        } else {
            (row_ix, anchor)
        };
        selected_rows.clear();
        selected_rows.extend(lo..=hi);
        true
    } else if secondary {
        if !selected_rows.remove(&row_ix) {
            selected_rows.insert(row_ix);
        }
        *selection_anchor = Some(row_ix);
        true
    } else {
        selected_rows.clear();
        selected_rows.insert(row_ix);
        *selection_anchor = Some(row_ix);
        false
    }
}

/// 行/单元格点击：用 ClickEvent 上的修饰键做多选（比 mouse_down / window.modifiers 可靠）。
/// 始终忽略随后的 Table Select*，避免 kit 单选冲掉；Ctrl/Shift 时 stop，防止父级再点一次。
fn bind_row_select_click(
    row: Stateful<Div>,
    row_ix: usize,
    cx: &mut Context<TableState<ResultDelegate>>,
) -> Stateful<Div> {
    row.on_click(cx.listener(move |table, event: &ClickEvent, _, cx| {
        let modifiers = event.modifiers();
        // Linux 上偶发 secondary 未置位，control 再兜一层
        let secondary = modifiers.secondary(cx) || modifiers.control;
        let shift = modifiers.shift;
        table.delegate_mut().apply_row_click(row_ix, secondary, shift);
        table.delegate_mut().ignore_next_table_select = true;
        table.refresh(cx);
        cx.notify();
        if secondary || shift {
            cx.stop_propagation();
        }
    }))
}


impl TableDelegate for ResultDelegate {
    fn columns_count(&self, _: &App) -> usize {
        // +1：左侧加宽的行手柄列，方便右键（kit 自带 row header 过窄）
        self.result().map(|r| r.columns.len() + 1).unwrap_or(0)
    }

    fn rows_count(&self, cx: &App) -> usize {
        let base = self.visible_base_indices(cx).len();
        let inserts = self
            .state
            .read(cx)
            .tab(self.tab)
            .map(|tab| pending_inserts(&tab.pending_changes).len())
            .unwrap_or(0);
        base + inserts
    }

    fn column(&self, col_ix: usize, cx: &App) -> Column {
        if col_ix == 0 {
            return Column::new("_row", "")
                .width(px(48.))
                .resizable(false)
                .movable(false)
                .selectable(false)
                .fixed_left();
        }
        let data_ix = col_ix - 1;
        let name = self
            .result()
            .and_then(|r| r.columns.get(data_ix))
            .map(|c: &ResultColumn| c.name.clone())
            .unwrap_or_default();
        let (is_table, order) = self
            .state
            .read(cx)
            .tab(self.tab)
            .map(|tab| (tab.is_table_tab(), tab.data_order.clone()))
            .unwrap_or((false, Vec::new()));
        let sort_ix = order.iter().position(|(col, _)| col == &name);
        let label = match sort_ix {
            Some(i) => {
                let arrow = if order[i].1 { "↑" } else { "↓" };
                format!("{name} {arrow}{}", i + 1)
            }
            None => name.clone(),
        };
        let mut col = Column::new(format!("c{data_ix}"), label)
            .width(px(160.))
            .resizable(true);
        if is_table {
            col = match sort_ix {
                Some(i) if order[i].1 => col.ascending(),
                Some(_) => col.descending(),
                None => col.sortable(),
            };
        }
        col
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if col_ix == 0 {
            return;
        }
        let Some(name) = self
            .result()
            .and_then(|r| r.columns.get(col_ix - 1))
            .map(|c| c.name.clone())
        else {
            return;
        };
        let ascending = match sort {
            ColumnSort::Ascending => Some(true),
            ColumnSort::Descending => Some(false),
            ColumnSort::Default => None,
        };
        // epoch 变化 → ResultsView::sync → table.refresh，重建多列排序图标
        // （kit 点列会先清掉其它列的排序态）。
        self.state.update(cx, |state, cx| {
            state.apply_column_sort(self.tab, &name, ascending);
            cx.notify();
        });
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let selected = self.selected_rows.contains(&row_ix);
        let kind = self.pending_kind_for_row(row_ix, cx);
        let mut row = bind_row_select_click(div().id(("row", row_ix)), row_ix, cx);
        // 选中与悬浮必须同色同源：kit 悬停用 tokens.table_hover 画整行，选中也只画整行。
        // 勿在单元格上另铺底，否则和「未选中行悬停」观感两套；勿 .hover()（kit 会再设一次 panic）。
        if selected {
            row = row.bg(cx.theme().tokens.table_hover);
        } else {
            match kind {
                Some(RowPendingKind::Deleted) => {
                    row = row
                        .bg(cx.theme().danger.opacity(0.12))
                        .text_color(cx.theme().muted_foreground);
                }
                Some(RowPendingKind::Modified) => {
                    row = row.bg(cx.theme().warning.opacity(0.12));
                }
                Some(RowPendingKind::Inserted) => {
                    row = row.bg(cx.theme().success.opacity(0.12));
                }
                None => {}
            }
        }
        row
    }

    /// 行头右键：与单元格右键共用同一套菜单。
    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        self.ensure_row_selected(row_ix);
        let indices = self.selected_indices(cx);
        let state = self.state.clone();
        let tab = self.tab;
        cx.notify();
        fill_selection_menu(menu, window, cx, state, tab, indices)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let table = cx.entity();
        let state = self.state.clone();
        let tab = self.tab;
        let cell_id = format!("cell-{row_ix}-{col_ix}");
        let with_menu = |cell: Stateful<Div>| {
            cell.context_menu(move |menu, window, menu_cx| {
                table.update(menu_cx, |table, cx| {
                    table.delegate_mut().ensure_row_selected(row_ix);
                    table.refresh(cx);
                });
                let indices = table.read(menu_cx).delegate().selected_indices(menu_cx);
                let menu = fill_selection_menu(
                    menu,
                    window,
                    menu_cx,
                    state.clone(),
                    tab,
                    indices,
                );
                if col_ix == 0 {
                    return menu;
                }
                let data_ix = col_ix - 1;
                let mapped = table
                    .read(menu_cx)
                    .delegate()
                    .map_visual_row(row_ix, menu_cx);
                fill_cell_menu(menu, window, menu_cx, state.clone(), tab, mapped, data_ix)
            })
        };

        let selected = self.selected_rows.contains(&row_ix);

        if col_ix == 0 {
            // 加宽行手柄：行号 + 待提交标记（选中时仍保留，不单靠颜色）
            let mark = match self.pending_kind_for_row(row_ix, cx) {
                Some(RowPendingKind::Inserted) => "+",
                Some(RowPendingKind::Modified) => "~",
                Some(RowPendingKind::Deleted) => "×",
                None => "",
            };
            let label = if mark.is_empty() {
                (row_ix + 1).to_string()
            } else {
                format!("{mark}{}", row_ix + 1)
            };
            let mark_color = match self.pending_kind_for_row(row_ix, cx) {
                Some(RowPendingKind::Inserted) => cx.theme().success,
                Some(RowPendingKind::Modified) => cx.theme().warning,
                Some(RowPendingKind::Deleted) => cx.theme().danger,
                None if selected => cx.theme().list_highlight_foreground,
                None => cx.theme().muted_foreground,
            };
            let cell = bind_row_select_click(
                div()
                    .px_1()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(mark_color)
                    .child(label)
                    .id(cell_id),
                row_ix,
                cx,
            );
            return with_menu(cell).into_any_element();
        }

        let data_ix = col_ix - 1;
        if self.editing_cell == Some((row_ix, data_ix))
            && let Some(input) = self.cell_input.as_ref()
        {
            return div()
                .px_1()
                .min_w_0()
                .child(Input::new(input).appearance(false))
                .into_any_element();
        }

        let value = self.display_value(row_ix, data_ix, cx);
        let is_null = value.is_null();
        let text = value.display();

        let mut cell = div().px_2().min_w_0().w_full().h_full().child(text);
        if is_null {
            // NULL 用弱化色区分，避免和字面量字符串 "NULL" 混淆
            cell = cell.text_color(cx.theme().muted_foreground);
        }
        let cell = bind_row_select_click(cell.id(cell_id), row_ix, cx);
        with_menu(cell).into_any_element()
    }
}

impl ResultDelegate {
    fn display_value(&self, row_ix: usize, col_ix: usize, cx: &App) -> Value {
        let row_ix = self.map_visual_row(row_ix, cx);
        let result = match self.result() {
            Some(result) => result,
            None => return Value::Null,
        };
        let state = self.state.read(cx);
        let Some(tab) = state.tab(self.tab) else {
            return Value::Null;
        };
        let Some(column) = result.columns.get(col_ix) else {
            return Value::Null;
        };
        let base = result.rows.len();
        if row_ix >= base {
            let inserts = pending_inserts(&tab.pending_changes);
            if let Some(RowChange::Insert { values, .. }) = inserts.get(row_ix - base) {
                return values
                    .iter()
                    .find(|(name, _)| name == &column.name)
                    .map(|(_, v)| v.clone())
                    .unwrap_or(Value::Null);
            }
            return Value::Null;
        }
        let original = result
            .rows
            .get(row_ix)
            .and_then(|row| row.get(col_ix))
            .cloned()
            .unwrap_or(Value::Null);
        if tab.pending_changes.is_empty() || tab.current_pk.is_empty() {
            return original;
        }
        let Some(row) = result.rows.get(row_ix) else {
            return original;
        };
        let Ok(key) = locate_key(&tab.current_pk, &result.columns, row) else {
            return original;
        };
        pending_cell_value(&tab.pending_changes, &key, &column.name).unwrap_or(original)
    }
}

pub struct ResultsView {
    state: Entity<AppState>,
    tab: TabId,
    table: Entity<TableState<ResultDelegate>>,
    loaded_rev: u64,
    loaded_pending: usize,
    loaded_running: bool,
    loaded_order_epoch: u64,
    /// 双击事件里没有 window，先记下请求，等下一次 render 再处理
    edit_request: Option<(usize, usize)>,
    editing: Option<EditTarget>,
    /// 收下编辑后卸掉单元格 Input 会触发 Blur，用它避免二次提交。
    suppress_cell_blur: bool,
    cell_input: Entity<InputState>,
    filter_input: Entity<InputState>,
    search_input: Entity<InputState>,
    show_preview: bool,
    _subs: Vec<Subscription>,
}

impl ResultsView {
    pub fn new(
        state: Entity<AppState>,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let table = cx.new(|cx| {
            TableState::new(ResultDelegate::new(state.clone(), tab), window, cx)
                .cell_selectable(true)
                // 自带窄 row header 会在自定义序号列左侧留空；关掉后序号贴左边
                .row_header(false)
                .row_selectable(true)
                .select_on_modifier_click(false)
        });
        let sub_state = cx.observe(&state, |this, _state, cx| {
            this.sync(cx);
            cx.notify();
        });

        let cell_input = cx.new(|cx| InputState::new(window, cx).placeholder(t("新值")));
        let initial_filter = state
            .read(cx)
            .tab(tab)
            .map(|t| t.data_filter.clone())
            .unwrap_or_default();
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("筛选条件，例如 id > 10"))
                .default_value(initial_filter)
        });
        let initial_search = state
            .read(cx)
            .tab(tab)
            .map(|t| t.result_search.clone())
            .unwrap_or_default();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("结果内查找"))
                .default_value(initial_search)
        });
        let sub_search = cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                let q = input.read(cx).value().to_string();
                this.state.update(cx, |state, cx| {
                    if let Some(tab) = state.tab_mut(this.tab) {
                        tab.result_search = q;
                    }
                    cx.notify();
                });
                this.table.update(cx, |table, cx| table.refresh(cx));
                cx.notify();
            }
        });
        // subscribe_in：on_click 未拦住时，仍可用 window.modifiers 做 Ctrl/Shift
        let sub_table =
            cx.subscribe_in(&table, window, |this, table, event: &TableEvent, window, cx| {
                match event {
                    TableEvent::DoubleClickedCell(row, col) => {
                        // 第 0 列是行手柄，不可编辑
                        if *col == 0 {
                            return;
                        }
                        this.edit_request = Some((*row, *col - 1));
                        cx.notify();
                    }
                    TableEvent::SelectRow(row) | TableEvent::SelectCell(row, _) => {
                        let row = *row;
                        let mods = window.modifiers();
                        let secondary = mods.secondary(cx) || mods.control;
                        let shift = mods.shift;
                        table.update(cx, |table, cx| {
                            let delegate = table.delegate_mut();
                            if delegate.ignore_next_table_select {
                                // 单元格 on_click 已按修饰键更新过 selected_rows
                                delegate.ignore_next_table_select = false;
                                return;
                            }
                            if secondary || shift {
                                delegate.apply_row_click(row, secondary, shift);
                            } else {
                                delegate.select_only(row);
                            }
                            table.refresh(cx);
                        });
                        cx.notify();
                    }
                    _ => {}
                }
            });
        let sub_cell = cx.subscribe(&cell_input, |this, _input, event: &InputEvent, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.accept_edit(cx),
                InputEvent::Blur => {
                    if this.suppress_cell_blur {
                        this.suppress_cell_blur = false;
                        return;
                    }
                    this.accept_edit(cx);
                }
                _ => {}
            }
        });

        Self {
            state,
            tab,
            table,
            loaded_rev: 0,
            loaded_pending: 0,
            loaded_running: false,
            loaded_order_epoch: 0,
            edit_request: None,
            editing: None,
            suppress_cell_blur: false,
            cell_input,
            filter_input,
            search_input,
            show_preview: false,
            _subs: vec![sub_state, sub_table, sub_cell, sub_search],
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let (rev, result, pending, can_page, running, order_epoch) = {
            let state = self.state.read(cx);
            let Some(tab) = state.tab(self.tab) else {
                return;
            };
            (
                tab.result_rev,
                tab.result.clone(),
                tab.pending_changes.len(),
                tab.is_table_tab(),
                tab.is_running(),
                tab.data_order_epoch,
            )
        };
        // 运行态 / 排序变化也要刷新（列头图标、摘要）
        let running_changed = running != self.loaded_running;
        let order_changed = order_epoch != self.loaded_order_epoch;
        if rev == self.loaded_rev
            && pending == self.loaded_pending
            && !running_changed
            && !order_changed
        {
            return;
        }
        let result_changed = rev != self.loaded_rev;
        self.loaded_rev = rev;
        self.loaded_pending = pending;
        self.loaded_running = running;
        self.loaded_order_epoch = order_epoch;
        if result_changed {
            self.editing = None;
        }
        let editing_cell = self.editing.as_ref().map(|t| (t.row, t.col));
        let cell_input = editing_cell.map(|_| self.cell_input.clone());
        self.table.update(cx, |table, cx| {
            if result_changed || running_changed {
                table.delegate_mut().load(result, can_page, running);
            }
            let delegate = table.delegate_mut();
            delegate.editing_cell = editing_cell;
            delegate.cell_input = cell_input;
            table.refresh(cx);
        });
    }

    /// 处理挂起的双击请求：这里才有 window 可以设置输入框内容与焦点。
    fn tick_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((row, col)) = self.edit_request.take() else {
            return;
        };
        // 换格编辑前先收下当前格，避免丢改。
        if self.editing.is_some() {
            self.accept_edit(cx);
        }

        let outcome = self.state.update(cx, |state, cx| {
            let result = state.start_edit(self.tab, row, col);
            cx.notify();
            result
        });

        match outcome {
            Ok(target) => {
                let text = {
                    let state = self.state.read(cx);
                    state
                        .tab(self.tab)
                        .and_then(|tab| {
                            pending_cell_value(
                                &tab.pending_changes,
                                &target.key,
                                &target.column_name,
                            )
                        })
                        .map(|v| v.display())
                        .unwrap_or_else(|| target.original.display())
                };
                self.cell_input.update(cx, |input, cx| {
                    input.set_value(text, window, cx);
                    input.focus(window, cx);
                });
                self.editing = Some(target.clone());
                let cell_input = self.cell_input.clone();
                self.table.update(cx, |table, cx| {
                    let delegate = table.delegate_mut();
                    delegate.editing_cell = Some((target.row, target.col));
                    delegate.cell_input = Some(cell_input);
                    table.refresh(cx);
                });
            }
            Err(message) => {
                self.state.update(cx, |state, cx| {
                    state.set_tab_status(self.tab, message);
                    cx.notify();
                });
            }
        }
    }

    fn accept_edit(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.editing.take() else {
            return;
        };
        self.suppress_cell_blur = true;
        let text = self.cell_input.read(cx).value().to_string();
        let value = value_from_input(&target.type_name, &text);
        self.state.update(cx, |state, cx| {
            state.stage_change(self.tab, &target, value);
            cx.notify();
        });
        self.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.editing_cell = None;
            delegate.cell_input = None;
            table.refresh(cx);
        });
        cx.notify();
    }

    fn export_menu(
        state: Entity<AppState>,
        tab: TabId,
    ) -> impl Fn(
        gpui_kit::component::menu::PopupMenu,
        &mut Window,
        &mut Context<gpui_kit::component::menu::PopupMenu>,
    ) -> gpui_kit::component::menu::PopupMenu {
        move |menu, _, _| {
            let mut menu = menu;
            for (label, format) in [
                ("导出 CSV", ExportFormat::Csv),
                ("导出 JSON", ExportFormat::Json),
            ("导出 SQL", ExportFormat::Insert),
            ("导出 Excel", ExportFormat::Xlsx),
            ("导出 Markdown", ExportFormat::Markdown),
            ("导出 TSV", ExportFormat::Tsv),
        ] {
                let label = t(label);
                let state = state.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, app| {
                    state.update(app, |state, cx| {
                        state.export(tab, format, None, cx);
                        cx.notify();
                    });
                }));
            }
            menu
        }
    }
}

fn open_cell_edit_dialog(
    state: Entity<AppState>,
    tab: TabId,
    row: usize,
    col: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let outcome = state.update(cx, |state, cx| {
        let result = state.start_edit(tab, row, col);
        cx.notify();
        result
    });
    let target = match outcome {
        Ok(target) => target,
        Err(msg) => {
            window.push_notification(Notification::error(msg), cx);
            return;
        }
    };
    let initial = {
        let app = state.read(cx);
        app.tab(tab)
            .and_then(|tab_state| {
                pending_cell_value(
                    &tab_state.pending_changes,
                    &target.key,
                    &target.column_name,
                )
            })
            .map(|v| v.display())
            .unwrap_or_else(|| target.original.display())
    };
    let input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .rows(8)
            .default_value(initial)
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let input = input.clone();
        let target = target.clone();
        dialog
            .title(t("编辑单元格"))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .w(px(480.))
                    .child(Textarea::new(&input).w_full().h(px(220.))),
            )
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("保存"))
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text(t("取消")),
            )
            .on_ok(move |_, _, app| {
                let text = input.read(app).value().to_string();
                let value = value_from_input(&target.type_name, &text);
                state.update(app, |state, cx| {
                    state.stage_change(tab, &target, value);
                    cx.notify();
                });
                true
            })
    });
}

/// 整行查看：只读展示所有列，JSON / 二进制按各自习惯展开成可读文本。
fn open_row_view_dialog(
    state: Entity<AppState>,
    tab: TabId,
    row: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let cells: Vec<(String, String)> = {
        let app = state.read(cx);
        let Some(tab_state) = app.tab(tab) else { return };
        let Some(result) = tab_state.result.as_ref() else { return };
        let base = result.rows.len();
        let (key, inserts) = if row >= base {
            (Vec::new(), pending_inserts(&tab_state.pending_changes))
        } else {
            (
                result
                    .rows
                    .get(row)
                    .and_then(|r| locate_key(&tab_state.current_pk, &result.columns, r).ok())
                    .unwrap_or_default(),
                Vec::new(),
            )
        };
        let draft = if row >= base {
            inserts.get(row - base)
        } else {
            None
        };
        result
            .columns
            .iter()
            .enumerate()
            .map(|(col, column)| {
                let value = if let Some(RowChange::Insert { values, .. }) = draft {
                    values
                        .iter()
                        .find(|(name, _)| name == &column.name)
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Null)
                } else {
                    let original = result
                        .rows
                        .get(row)
                        .and_then(|r| r.get(col))
                        .cloned()
                        .unwrap_or(Value::Null);
                    pending_cell_value(&tab_state.pending_changes, &key, &column.name)
                        .unwrap_or(original)
                };
                (column.name.clone(), value.display())
            })
            .collect()
    };

    window.open_dialog(cx, move |dialog, _, dialog_cx| {
        let muted = dialog_cx.theme().muted_foreground;
        let mut body = div().v_flex().gap_2().w(px(560.)).max_h(px(460.)).overflow_y_scrollbar();
        for (name, value) in cells.clone() {
            body = body.child(
                div()
                    .v_flex()
                    .gap_0()
                    .child(div().text_sm().text_color(muted).child(name))
                    .child(div().whitespace_normal().child(value)),
            );
        }
        dialog
            .title(t("查看整行"))
            .child(body)
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("关闭"))
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text(t("取消")),
            )
            .on_ok(move |_, _, _| true)
    });
}

fn fill_cell_menu(
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut App,
    state: Entity<AppState>,
    tab: TabId,
    row: usize,
    col: usize,
) -> PopupMenu {
    // 数据标签在打开时已异步取外键；右键时补齐兜底（例如刚连上就右键）。
    state.update(cx, |state, _| state.load_data_foreign_keys(tab));

    let jumps = state.read(cx).foreign_key_jumps(tab, row, col);
    let mut menu = menu.item(PopupMenuItem::separator());

    let filter_bits = {
        let app = state.read(cx);
        app.tab(tab).and_then(|t| {
            if !t.is_table_tab() {
                return None;
            }
            let result = t.result.as_ref()?;
            let col_meta = result.columns.get(col)?;
            let value = result.rows.get(row)?.get(col)?.display();
            let kind = t
                .conn_id
                .as_deref()
                .and_then(|id| app.entry(id).map(|e| e.cfg.kind))?;
            Some((col_meta.name.clone(), value, kind))
        })
    };
    if let Some((col_name, value, kind)) = filter_bits {
        use crate::state::QueryTab;
        use thinsql_core::value::EscapeStyle;
        let quote = kind.identifier_quote();
        let escape = match kind {
            thinsql_core::DriverKind::MySql => EscapeStyle::Backslash,
            _ => EscapeStyle::Standard,
        };
        let eq = QueryTab::table_filter_equals(quote, escape, &col_name, &value);
        let like = QueryTab::table_filter_contains(quote, escape, &col_name, &value);
        let s = state.clone();
        menu = menu.item(PopupMenuItem::new(t("筛选等于")).on_click(move |_, _, app| {
            s.update(app, |state, cx| {
                state.apply_table_filter(tab, eq.clone());
                cx.notify();
            });
        }));
        let s = state.clone();
        menu = menu.item(PopupMenuItem::new(t("筛选包含")).on_click(move |_, _, app| {
            s.update(app, |state, cx| {
                state.apply_table_filter(tab, like.clone());
                cx.notify();
            });
        }));
        menu = menu.item(PopupMenuItem::separator());
    }

    if !jumps.is_empty() {
        let state = state.clone();
        let sub = PopupMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu;
            for (label, target, filter) in jumps {
                let state = state.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, app| {
                    state.update(app, |state, cx| {
                        let Some(conn_id) = state.tab(tab).and_then(|t| t.conn_id.clone()) else {
                            state.status = t("请先连接一个数据库").into();
                            cx.notify();
                            return;
                        };
                        let target_tab = state.open_table_tab(&conn_id, target.clone());
                        state.apply_table_filter(target_tab, filter.clone());
                        cx.notify();
                    });
                }));
            }
            menu
        });
        menu = menu.item(PopupMenuItem::submenu(t("跳转到关联表"), sub));
    }

    let s = state.clone();
    let mut menu = menu.item(PopupMenuItem::new(t("查看整行…")).on_click(move |_, window, app| {
        open_row_view_dialog(s.clone(), tab, row, window, app);
    }));
    let s = state.clone();
    menu = menu.item(PopupMenuItem::new(t("设为 NULL")).on_click(move |_, _, app| {
        stage_cell_literal(s.clone(), tab, row, col, Value::Null, app);
    }));
    let s = state.clone();
    menu = menu.item(PopupMenuItem::new(t("使用默认值")).on_click(move |_, _, app| {
        stage_cell_literal(s.clone(), tab, row, col, Value::Default, app);
    }));
    let s = state.clone();
    menu.item(
        PopupMenuItem::new(t("在对话框中编辑…")).on_click(move |_, window, app| {
            open_cell_edit_dialog(s.clone(), tab, row, col, window, app);
        }),
    )
}

/// 右键直接把单元格设为 NULL / DEFAULT，跳过输入框（两者都不是可输入的文本）。
fn stage_cell_literal(
    state: Entity<AppState>,
    tab: TabId,
    row: usize,
    col: usize,
    value: Value,
    cx: &mut App,
) {
    let target = state.update(cx, |state, cx| {
        let result = state.start_edit(tab, row, col);
        cx.notify();
        result
    });
    match target {
        Ok(target) => state.update(cx, |state, cx| {
            state.stage_change(tab, &target, value);
            cx.notify();
        }),
        Err(message) => state.update(cx, |state, _| state.set_tab_status(tab, message)),
    }
}

/// 选中行的右键菜单：复制 / 导出为二级菜单，删除为单项。
fn fill_selection_menu(
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut App,
    state: Entity<AppState>,
    tab: TabId,
    indices: Vec<usize>,
) -> PopupMenu {
    let copy_sub = {
        let state = state.clone();
        let indices = indices.clone();
        PopupMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu;
            for (label, format) in [
                ("复制 INSERT", CopyFormat::Insert),
                ("复制 INSERT（不含主键）", CopyFormat::InsertWithoutPk),
                ("复制 CSV", CopyFormat::Csv),
            ] {
                let state = state.clone();
                let indices = indices.clone();
                menu = menu.item(PopupMenuItem::new(t(label)).on_click(move |_, _, app| {
                    let outcome = state.read(app).format_copy_rows(tab, format, &indices);
                    match outcome {
                        Ok(text) => {
                            app.write_to_clipboard(ClipboardItem::new_string(text));
                            state.update(app, |state, cx| {
                                state.set_tab_status(
                                    tab,
                                    tr("已复制 {n} 行", &[("n", &indices.len().to_string())]),
                                );
                                cx.notify();
                            });
                        }
                        Err(message) => state.update(app, |state, cx| {
                            state.set_tab_status(tab, message);
                            cx.notify();
                        }),
                    }
                }));
            }
            menu
        })
    };

    let export_sub = {
        let state = state.clone();
        let indices = indices.clone();
        PopupMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu;
            for (label, format) in [
                ("导出 SQL", ExportFormat::Insert),
                ("导出 CSV", ExportFormat::Csv),
                ("导出 Excel", ExportFormat::Xlsx),
                ("导出 Markdown", ExportFormat::Markdown),
                ("导出 TSV", ExportFormat::Tsv),
            ] {
                let state = state.clone();
                let indices = indices.clone();
                menu = menu.item(PopupMenuItem::new(t(label)).on_click(move |_, _, app| {
                    state.update(app, |state, cx| {
                        state.export(tab, format, Some(&indices), cx);
                        cx.notify();
                    });
                }));
            }
            menu
        })
    };

    let mut menu = menu
        .item(PopupMenuItem::submenu(t("复制"), copy_sub))
        .item(PopupMenuItem::submenu(t("导出"), export_sub))
        .item(PopupMenuItem::separator());
    {
        let state = state.clone();
        let indices = indices.clone();
        menu = menu.item(PopupMenuItem::new(t("删除选中行")).on_click(move |_, _, app| {
            state.update(app, |state, cx| {
                match state.stage_delete_rows(tab, &indices) {
                    Ok(()) => {}
                    Err(message) => state.set_tab_status(tab, message),
                }
                cx.notify();
            });
        }));
    }
    menu
}

impl Render for ResultsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tick_edit(window, cx);
        let theme = cx.theme();
        let (summary, selected_n, has_more) = {
            let delegate = self.table.read(cx).delegate();
            (
                delegate.summary.clone(),
                delegate.selected_count(),
                delegate.result().map(|r| r.has_more).unwrap_or(false),
            )
        };
        let (is_table_tab, can_close_results, missing_pk) = {
            let state = self.state.read(cx);
            match state.tab(self.tab) {
                Some(tab) => (
                    tab.is_table_tab(),
                    tab.result.is_some()
                        || !tab.statements.is_empty()
                        || !tab.pending_changes.is_empty(),
                    tab.is_table_tab() && tab.result.is_some() && tab.current_pk.is_empty(),
                ),
                None => (false, false, false),
            }
        };

        div()
            .v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .when(missing_pk, |root| {
                root.child(
                    div()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.warning.opacity(0.15))
                        .text_xs()
                        .text_color(theme.warning)
                        .child(t("无主键，结果只读；无法编辑或删除行")),
                )
            })
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .w(px(180.))
                            .min_w_0()
                            .child(Input::new(&self.search_input)),
                    )
                    .when(is_table_tab, |bar| {
                        bar.child(
                            div()
                                .w(px(280.))
                                .min_w_0()
                                .child(Input::new(&self.filter_input)),
                        )
                        .child(
                            Button::new(("filter-apply", self.tab))
                                .icon(IconName::Check)
                                .label(t("应用"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let filter = this.filter_input.read(cx).value().to_string();
                                    this.state.update(cx, |state, cx| {
                                        state.apply_table_filter(this.tab, filter);
                                        cx.notify();
                                    });
                                })),
                        )
                        .child(
                            Button::new(("filter-clear", self.tab))
                                .icon(IconName::Close)
                                .label(t("清除"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let pending = this.state.read(cx).tab(this.tab).is_some_and(
                                        |tab| !tab.pending_changes.is_empty(),
                                    );
                                    this.state.update(cx, |state, cx| {
                                        state.apply_table_filter(this.tab, String::new());
                                        cx.notify();
                                    });
                                    if !pending {
                                        this.filter_input.update(cx, |input, cx| {
                                            input.set_value("", window, cx);
                                        });
                                    }
                                })),
                        )
                        .child(
                            Button::new(("table-refresh", self.tab))
                                .icon(IconName::RefreshCw)
                                .label(t("刷新"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |state, cx| {
                                        state.refresh_table_data(this.tab);
                                        cx.notify();
                                    });
                                })),
                        )
                        .child(
                            Button::new(("table-insert", self.tab))
                                .icon(IconName::Plus)
                                .label(t("新增行"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let result = this.state.update(cx, |state, cx| {
                                        let result = state.stage_insert_row(this.tab);
                                        cx.notify();
                                        result
                                    });
                                    if let Err(msg) = result {
                                        this.state.update(cx, |state, cx| {
                                            state.set_tab_status(this.tab, msg);
                                            cx.notify();
                                        });
                                    }
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(summary),
                    )
                    .when(selected_n > 0, |bar| {
                        bar.child(
                            div()
                                .text_xs()
                                .text_color(theme.list_highlight_foreground)
                                .child(tr(
                                    "已选 {n} 行",
                                    &[("n", &selected_n.to_string())],
                                )),
                        )
                    })
                    .when(has_more && is_table_tab, |bar| {
                        let state = self.state.clone();
                        let tab = self.tab;
                        bar.child(
                            Button::new(("load-more", tab))
                                .icon(named_icon(gpui_kit::assets::IconName::Download))
                                .label(t("加载更多"))
                                .on_click(move |_, _, app| {
                                    state.update(app, |s, cx| {
                                        s.load_more(tab);
                                        cx.notify();
                                    });
                                }),
                        )
                    })
                    .child(
                        Button::new(("export", self.tab))
                            .icon(named_icon(gpui_kit::assets::IconName::Download))
                            .label(t("导出"))
                            .dropdown_menu(Self::export_menu(self.state.clone(), self.tab)),
                    )
                    .when(!is_table_tab && can_close_results, |bar| {
                        bar.child(
                            Button::new(("close-results", self.tab))
                                .ghost()
                                .icon(IconName::Close)
                                .xsmall()
                                .tooltip(t("关闭"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |state, cx| {
                                        state.clear_results(this.tab);
                                        cx.notify();
                                    });
                                })),
                        )
                    }),
            )
            .child(self.render_pending_bar(cx))
            .child(self.render_statements(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(DataTable::new(&self.table).stripe(true)),
            )
    }
}

impl ResultsView {
    fn render_statements(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let logs = {
            let state = self.state.read(cx);
            match state.tab(self.tab) {
                Some(tab) if tab.summary_mode && !tab.statements.is_empty() => {
                    tab.statements.clone()
                }
                _ => Vec::new(),
            }
        };
        if logs.is_empty() {
            return div().into_any_element();
        }

        let mut list = div().v_flex();
        list = list.child(statement_row(
            "#".into(),
            t("状态").into(),
            t("返回行").into(),
            t("影响行").into(),
            t("耗时").into(),
            theme.muted_foreground,
        ));
        for log in logs {
            let color = match log.status {
                StatementStatus::Failed(_) => theme.danger,
                StatementStatus::Running => theme.primary,
                StatementStatus::Succeeded => theme.foreground,
                _ => theme.muted_foreground,
            };
            let rows = match log.affected {
                Some(_) => t("未返回结果集").to_string(),
                None => log.rows.to_string(),
            };
            let affected = log
                .affected
                .map(|n| n.to_string())
                .unwrap_or_else(|| "-".into());
            let elapsed = if matches!(
                log.status,
                StatementStatus::Pending | StatementStatus::Skipped
            ) {
                "-".into()
            } else {
                format!("{}ms", log.elapsed_ms)
            };
            list = list.child(statement_row(
                format!("#{}", log.index + 1),
                log.status.label().to_string(),
                rows,
                affected,
                elapsed,
                color,
            ));
        }

        div()
            .id("statement-list")
            .v_flex()
            .border_b_1()
            .border_color(theme.border)
            .max_h_40()
            .overflow_y_scroll()
            .child(list)
            .into_any_element()
    }

    fn render_pending_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (count, sqls) = {
            let state = self.state.read(cx);
            match state.tab(self.tab) {
                Some(tab) => (tab.pending_changes.len(), state.pending_sql(self.tab)),
                None => (0, Vec::new()),
            }
        };
        if count == 0 {
            return div().into_any_element();
        }

        let commit_state = self.state.clone();
        let discard_state = self.state.clone();
        let tab = self.tab;
        let mut bar = div()
            .v_flex()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .px_2()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .child(tr("待提交 {n} 处改动", &[("n", &count.to_string())])),
                    )
                    .child(
                        Button::new("toggle-preview")
                            .icon(named_icon(gpui_kit::assets::IconName::Code))
                            .label("SQL")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_preview = !this.show_preview;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("commit")
                            .primary()
                            .icon(IconName::Check)
                            .label(t("提交"))
                            .on_click(move |_, _, app| {
                                commit_state.update(app, |state, cx| {
                                    state.commit_changes(tab);
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Button::new("discard")
                            .icon(IconName::Undo)
                            .label(t("回滚"))
                            .on_click(move |_, _, app| {
                                discard_state.update(app, |state, cx| {
                                    state.discard_changes(tab);
                                    cx.notify();
                                });
                            }),
                    ),
            );

        if self.show_preview {
            let text = sqls.join("\n");
            bar = bar.child(
                div()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(text),
            );
        }
        bar.into_any_element()
    }
}

/// 结果网格行下标是否落在待插入草稿区（不含 DataTable stripe filler）。
fn is_pending_insert_row(row_ix: usize, base_rows: usize, insert_count: usize) -> bool {
    row_ix >= base_rows && row_ix < base_rows + insert_count
}

/// 语句摘要的一行：#、状态、返回行、影响行、耗时共用固定列宽，
/// 让多行之间可以纵向对比。
fn statement_row(
    index: String,
    status: String,
    rows: String,
    affected: String,
    elapsed: String,
    color: gpui_kit::Hsla,
) -> impl IntoElement {
    div()
        .h_flex()
        .gap_2()
        .px_2()
        .py_0p5()
        .text_xs()
        .text_color(color)
        .child(div().w_8().child(index))
        .child(div().w_16().child(status))
        .child(div().flex_1().child(rows))
        .child(div().w_16().child(affected))
        .child(div().w_16().text_right().child(elapsed))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{apply_row_selection, is_pending_insert_row};

    #[test]
    fn stripe_filler_rows_are_not_pending_inserts() {
        // 3 行结果 + 0 草稿；row 3+ 是 stripe filler
        assert!(!is_pending_insert_row(3, 3, 0));
        assert!(!is_pending_insert_row(10, 3, 0));
        // 有 1 条草稿时只有 base..base+1 是插入行
        assert!(is_pending_insert_row(3, 3, 1));
        assert!(!is_pending_insert_row(4, 3, 1));
        assert!(!is_pending_insert_row(2, 3, 1));
    }

    #[test]
    fn row_selection_plain_click_selects_only() {
        let mut selected = BTreeSet::from([0, 2]);
        let mut anchor = Some(0);
        assert!(!apply_row_selection(
            &mut selected, &mut anchor, 1, false, false
        ));
        assert_eq!(selected.iter().copied().collect::<Vec<_>>(), vec![1]);
        assert_eq!(anchor, Some(1));
    }

    #[test]
    fn row_selection_secondary_toggles() {
        let mut selected = BTreeSet::from([0]);
        let mut anchor = Some(0);
        assert!(apply_row_selection(
            &mut selected, &mut anchor, 2, true, false
        ));
        assert_eq!(selected.iter().copied().collect::<Vec<_>>(), vec![0, 2]);
        assert_eq!(anchor, Some(2));

        assert!(apply_row_selection(
            &mut selected, &mut anchor, 0, true, false
        ));
        assert_eq!(selected.iter().copied().collect::<Vec<_>>(), vec![2]);
        assert_eq!(anchor, Some(0));
    }

    #[test]
    fn row_selection_shift_selects_range() {
        let mut selected = BTreeSet::from([1]);
        let mut anchor = Some(1);
        assert!(apply_row_selection(
            &mut selected, &mut anchor, 3, false, true
        ));
        assert_eq!(selected.iter().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(anchor, Some(1), "Shift 不移动锚点");
    }
}
