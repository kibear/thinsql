//! 表结构编辑视图：Columns / Indexes / DDL 三页签。
//!
//! 所有改动先在 AppState 里暂存成 StructureChange，底部预览由驱动的
//! ALTER 生成器提供；真正执行仍走会话线程，与预览共用同一份 SQL。

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::StyledExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::Disableable;
use gpui_kit::component::IconName;
use gpui_kit::component::input::{Editor, EditorState, Input, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::IndexPath;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use thinsql_core::{
    common_charsets, common_collations, common_column_types, default_column_type,
    default_length_for_type, type_allows_auto_increment, type_uses_charset, type_uses_length,
};
use thinsql_core::model::{
    ColumnOp, ColumnSpec, DriverKind, FkOp, ForeignKeyMeta, IndexColumn, IndexKind, IndexMeta,
    IndexOp, IndexOrder,
};

use crate::actions::{self, StructureCancelForm, StructureDeleteSelected};
use crate::i18n::{t, tr};
use crate::panels::editor::{create_sql_viewer, set_editor_sql};
use crate::state::{AppState, TabId};
use crate::ui_icons::named_icon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Ddl,
    Columns,
    Indexes,
    ForeignKeys,
}

impl Section {
    fn label(self) -> &'static str {
        match self {
            Self::Ddl => "DDL",
            Self::Columns => "Columns",
            Self::Indexes => "Indexes",
            Self::ForeignKeys => "外键",
        }
    }
}

fn column_header(col_ix: usize) -> &'static str {
    match col_ix {
        0 => "#",
        1 => "Column",
        2 => "Type",
        3 => "Length",
        4 => "Nullable",
        5 => "Primary Key",
        6 => "Default",
        7 => "Comment",
        8 => "Charset",
        9 => "Collation",
        _ => "Auto Inc",
    }
}

fn has_duplicate_column(columns: &[String]) -> bool {
    columns
        .iter()
        .enumerate()
        .any(|(ix, column)| columns[..ix].contains(column))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaPending {
    None,
    Added,
    Modified,
}

impl MetaPending {
    fn mark(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Added => "+",
            Self::Modified => "~",
        }
    }

    fn label_suffix(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Added => Some("待添加"),
            Self::Modified => Some("待修改"),
        }
    }
}

/// 将 Drop(已加载名) 当作 replace_slots，依次消耗到 Create 上。
fn assign_create_pendings(replace_slots: usize, create_count: usize) -> Vec<MetaPending> {
    let mut slots = replace_slots;
    (0..create_count)
        .map(|_| {
            if slots > 0 {
                slots -= 1;
                MetaPending::Modified
            } else {
                MetaPending::Added
            }
        })
        .collect()
}

fn merge_index_rows(
    loaded: &[IndexMeta],
    ops: &[IndexOp],
) -> Vec<(IndexMeta, MetaPending)> {
    let loaded_names: Vec<&str> = loaded.iter().map(|i| i.name.as_str()).collect();
    let replace_slots = ops
        .iter()
        .filter(|op| matches!(op, IndexOp::Drop { name } if loaded_names.contains(&name.as_str())))
        .count();
    let creates: Vec<&IndexOp> = ops
        .iter()
        .filter(|op| matches!(op, IndexOp::Create { .. }))
        .collect();
    let pendings = assign_create_pendings(replace_slots, creates.len());

    let mut list: Vec<(IndexMeta, MetaPending)> = loaded
        .iter()
        .filter(|idx| {
            !ops
                .iter()
                .any(|op| matches!(op, IndexOp::Drop { name } if name == &idx.name))
        })
        .cloned()
        .map(|idx| (idx, MetaPending::None))
        .collect();
    for (op, pending) in creates.into_iter().zip(pendings) {
        if let IndexOp::Create {
            name,
            columns,
            kind,
            method,
            comment,
        } = op
        {
            list.push((
                IndexMeta {
                    name: name.clone(),
                    columns: columns.clone(),
                    kind: *kind,
                    method: method.clone(),
                    comment: comment.clone(),
                },
                pending,
            ));
        }
    }
    list
}

fn index_kind_label(kind: IndexKind) -> &'static str {
    match kind {
        IndexKind::Primary => "PRIMARY",
        IndexKind::Unique => "UNIQUE",
        IndexKind::Index => "INDEX",
        IndexKind::Fulltext => "FULLTEXT",
    }
}

fn format_index_columns(columns: &[IndexColumn]) -> String {
    columns
        .iter()
        .map(|c| match c.order {
            IndexOrder::Asc => format!("{} ASC", c.name),
            IndexOrder::Desc => format!("{} DESC", c.name),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn index_kind_options(driver: DriverKind) -> Vec<String> {
    let mut opts = vec!["INDEX".into(), "UNIQUE".into()];
    if driver == DriverKind::MySql {
        opts.push("FULLTEXT".into());
    }
    opts
}

fn index_method_options(driver: DriverKind) -> Vec<String> {
    match driver {
        DriverKind::MySql => vec![String::new(), "BTREE".into(), "HASH".into()],
        DriverKind::Postgres => vec![
            String::new(),
            "btree".into(),
            "hash".into(),
            "gist".into(),
            "gin".into(),
            "brin".into(),
        ],
        DriverKind::Oracle => Vec::new(),
    }
}

fn parse_index_kind(label: &str) -> IndexKind {
    match label {
        "PRIMARY" => IndexKind::Primary,
        "UNIQUE" => IndexKind::Unique,
        "FULLTEXT" => IndexKind::Fulltext,
        _ => IndexKind::Index,
    }
}

fn parse_index_order(label: &str) -> IndexOrder {
    if label.eq_ignore_ascii_case("DESC") {
        IndexOrder::Desc
    } else {
        IndexOrder::Asc
    }
}

fn merge_fk_rows(
    loaded: &[ForeignKeyMeta],
    ops: &[FkOp],
) -> Vec<(ForeignKeyMeta, MetaPending)> {
    let loaded_names: Vec<&str> = loaded.iter().map(|i| i.name.as_str()).collect();
    let replace_slots = ops
        .iter()
        .filter(|op| matches!(op, FkOp::Drop { name } if loaded_names.contains(&name.as_str())))
        .count();
    let creates: Vec<&FkOp> = ops
        .iter()
        .filter(|op| matches!(op, FkOp::Create { .. }))
        .collect();
    let pendings = assign_create_pendings(replace_slots, creates.len());

    let mut list: Vec<(ForeignKeyMeta, MetaPending)> = loaded
        .iter()
        .filter(|fk| {
            !ops
                .iter()
                .any(|op| matches!(op, FkOp::Drop { name } if name == &fk.name))
        })
        .cloned()
        .map(|fk| (fk, MetaPending::None))
        .collect();
    for (op, pending) in creates.into_iter().zip(pendings) {
        if let FkOp::Create {
            name,
            columns,
            ref_table,
            ref_columns,
        } = op
        {
            list.push((
                ForeignKeyMeta {
                    name: name.clone(),
                    columns: columns.clone(),
                    ref_table: ref_table.clone(),
                    ref_columns: ref_columns.clone(),
                },
                pending,
            ));
        }
    }
    list
}

fn column_row_pendings(
    specs: &[ColumnSpec],
    originals: &[Option<String>],
    ops: &[ColumnOp],
) -> Vec<MetaPending> {
    specs
        .iter()
        .enumerate()
        .map(|(ix, spec)| {
            let original = originals.get(ix).and_then(|o| o.as_deref());
            match original {
                None => MetaPending::Added,
                Some(old_name) => {
                    let altered = ops.iter().any(|op| {
                        matches!(
                            op,
                            ColumnOp::Alter { old_name: n, column, .. }
                                if n == old_name || column.name == spec.name
                        )
                    });
                    if altered {
                        MetaPending::Modified
                    } else {
                        MetaPending::None
                    }
                }
            }
        })
        .collect()
}

/// 仅画 pending 底色。选中态由 DataTable 自己处理；
/// 不可在 `render_tr` 里 `read` TableState（会与正在进行的 update 重入 panic）。
fn pending_row_bg(pending: MetaPending, cx: &App) -> Option<Hsla> {
    match pending {
        MetaPending::None => None,
        MetaPending::Added => Some(cx.theme().success.opacity(0.12)),
        MetaPending::Modified => Some(cx.theme().warning.opacity(0.12)),
    }
}

/// 列网格代理：只负责展示工作副本，编辑仍由 StructureView 的输入条完成。
struct StructureDelegate {
    state: Entity<AppState>,
    tab: TabId,
    specs: Vec<ColumnSpec>,
    pendings: Vec<MetaPending>,
    column_edit_from_menu: Rc<Cell<Option<usize>>>,
}

impl TableDelegate for StructureDelegate {
    fn columns_count(&self, _: &App) -> usize {
        11
    }

    fn rows_count(&self, _: &App) -> usize {
        self.specs.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (id, width) = match col_ix {
            0 => ("no", px(44.)),
            1 => ("name", px(160.)),
            2 => ("type", px(110.)),
            3 => ("length", px(80.)),
            4 => ("nullable", px(80.)),
            5 => ("pk", px(96.)),
            6 => ("default", px(120.)),
            7 => ("comment", px(180.)),
            8 => ("charset", px(110.)),
            9 => ("collation", px(150.)),
            _ => ("auto", px(80.)),
        };
        Column::new(id, t(column_header(col_ix)))
            .width(width)
            .resizable(true)
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let state = self.state.clone();
        let tab = self.tab;
        let edit_signal = self.column_edit_from_menu.clone();
        let edit_state = state.clone();
        menu.item(PopupMenuItem::new(t("编辑列")).on_click(move |_, _, app| {
            edit_signal.set(Some(row_ix));
            edit_state.update(app, |_, cx| cx.notify());
        }))
        .item(
            PopupMenuItem::new(t("删除列")).on_click(move |_, _, app| {
                state.update(app, |state, cx| {
                    state.structure_remove_column(tab, row_ix);
                    cx.notify();
                });
            }),
        )
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let pending = self.pendings.get(row_ix).copied().unwrap_or(MetaPending::None);
        let mut row = div().id(("row", row_ix));
        if let Some(bg) = pending_row_bg(pending, cx) {
            row = row.bg(bg);
        }
        row
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let pending = self.pendings.get(row_ix).copied().unwrap_or(MetaPending::None);
        let text = self
            .specs
            .get(row_ix)
            .map(|spec| match col_ix {
                0 => {
                    let mark = pending.mark();
                    if mark.is_empty() {
                        (row_ix + 1).to_string()
                    } else {
                        format!("{mark}{}", row_ix + 1)
                    }
                }
                1 => spec.name.clone(),
                2 => spec.data_type.clone(),
                3 => spec.length.clone().unwrap_or_default(),
                4 => if spec.nullable { "YES".into() } else { "NO".into() },
                5 => if spec.primary_key { "YES".into() } else { "NO".into() },
                6 => spec.default.clone().unwrap_or_default(),
                7 => spec.comment.clone().unwrap_or_default(),
                8 => spec.charset.clone().unwrap_or_default(),
                9 => spec.collation.clone().unwrap_or_default(),
                _ => if spec.auto_increment { "YES".into() } else { "NO".into() },
            })
            .unwrap_or_default();
        let mut cell = div().px_2().min_w_0().child(text);
        if col_ix == 0 && pending != MetaPending::None {
            let color = match pending {
                MetaPending::Added => cx.theme().success,
                MetaPending::Modified => cx.theme().warning,
                MetaPending::None => cx.theme().muted_foreground,
            };
            cell = cell.text_color(color);
        }
        cell
    }
}

struct IndexDelegate {
    state: Entity<AppState>,
    rows: Vec<(IndexMeta, MetaPending)>,
    edit_from_menu: Rc<Cell<Option<usize>>>,
    delete_from_menu: Rc<Cell<Option<String>>>,
}

impl TableDelegate for IndexDelegate {
    fn columns_count(&self, _: &App) -> usize {
        5
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (id, name, width) = match col_ix {
            0 => ("name", t("Name"), px(160.)),
            1 => ("columns", t("Columns"), px(220.)),
            2 => ("type", t("Type"), px(100.)),
            3 => ("method", t("Method"), px(100.)),
            _ => ("comment", t("Comment"), px(160.)),
        };
        Column::new(id, name).width(width).resizable(true)
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some((index, _)) = self.rows.get(row_ix).cloned() else {
            return menu;
        };
        if index.kind == IndexKind::Primary {
            return menu.item(PopupMenuItem::new(t("主键索引不可编辑")));
        }
        let edit = self.edit_from_menu.clone();
        let delete = self.delete_from_menu.clone();
        let notify = self.state.clone();
        let drop_name = index.name.clone();
        let notify_delete = notify.clone();
        menu.item(PopupMenuItem::new(t("编辑索引")).on_click(move |_, _, app| {
            edit.set(Some(row_ix));
            notify.update(app, |_, cx| cx.notify());
        }))
        .item(PopupMenuItem::new(t("删除索引")).on_click(move |_, _, app| {
            delete.set(Some(drop_name.clone()));
            notify_delete.update(app, |_, cx| cx.notify());
        }))
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let pending = self
            .rows
            .get(row_ix)
            .map(|(_, p)| *p)
            .unwrap_or(MetaPending::None);
        let mut row = div().id(("index-row", row_ix));
        if let Some(bg) = pending_row_bg(pending, cx) {
            row = row.bg(bg);
        }
        row
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = self
            .rows
            .get(row_ix)
            .map(|(index, pending)| match col_ix {
                0 => {
                    let mark = pending.mark();
                    let name = if index.name.is_empty() {
                        t("（自动命名）").to_string()
                    } else {
                        index.name.clone()
                    };
                    if mark.is_empty() {
                        name
                    } else {
                        format!("{mark}{name}")
                    }
                }
                1 => format_index_columns(&index.columns),
                2 => {
                    let kind = t(index_kind_label(index.kind)).to_string();
                    match pending.label_suffix() {
                        Some(suffix) => format!("{} · {}", kind, t(suffix)),
                        None => kind,
                    }
                }
                3 => index.method.clone().unwrap_or_default(),
                _ => index.comment.clone().unwrap_or_default(),
            })
            .unwrap_or_default();
        div().px_2().min_w_0().child(text)
    }
}

struct FkDelegate {
    state: Entity<AppState>,
    rows: Vec<(ForeignKeyMeta, MetaPending)>,
    edit_from_menu: Rc<Cell<Option<usize>>>,
    delete_from_menu: Rc<Cell<Option<String>>>,
}

impl TableDelegate for FkDelegate {
    fn columns_count(&self, _: &App) -> usize {
        3
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (id, name, width) = match col_ix {
            0 => ("name", t("Name"), px(180.)),
            1 => ("columns", t("Columns"), px(200.)),
            _ => ("refs", t("References"), px(240.)),
        };
        Column::new(id, name).width(width).resizable(true)
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some((fk, _)) = self.rows.get(row_ix).cloned() else {
            return menu;
        };
        let edit = self.edit_from_menu.clone();
        let delete = self.delete_from_menu.clone();
        let notify = self.state.clone();
        let drop_name = fk.name.clone();
        let notify_delete = notify.clone();
        menu.item(PopupMenuItem::new(t("编辑外键")).on_click(move |_, _, app| {
            edit.set(Some(row_ix));
            notify.update(app, |_, cx| cx.notify());
        }))
        .item(PopupMenuItem::new(t("删除外键")).on_click(move |_, _, app| {
            delete.set(Some(drop_name.clone()));
            notify_delete.update(app, |_, cx| cx.notify());
        }))
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let pending = self
            .rows
            .get(row_ix)
            .map(|(_, p)| *p)
            .unwrap_or(MetaPending::None);
        let mut row = div().id(("fk-row", row_ix));
        if let Some(bg) = pending_row_bg(pending, cx) {
            row = row.bg(bg);
        }
        row
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = self
            .rows
            .get(row_ix)
            .map(|(fk, pending)| match col_ix {
                0 => {
                    let mark = pending.mark();
                    let name = if fk.name.is_empty() {
                        t("（自动命名）").to_string()
                    } else {
                        fk.name.clone()
                    };
                    if mark.is_empty() {
                        name
                    } else {
                        format!("{mark}{name}")
                    }
                }
                1 => fk.columns.join(", "),
                _ => {
                    let refs = format!("{}({})", fk.ref_table, fk.ref_columns.join(", "));
                    match pending.label_suffix() {
                        Some(suffix) => format!("{} · {}", refs, t(suffix)),
                        None => refs,
                    }
                }
            })
            .unwrap_or_default();
        div().px_2().min_w_0().child(text)
    }
}

/// 索引/外键字段选择行。`id` 是稳定身份；索引行额外带排序方向。
struct IndexColumnField {
    id: u64,
    select: Entity<SelectState<Vec<String>>>,
    order: Entity<SelectState<Vec<String>>>,
}

pub struct StructureView {
    state: Entity<AppState>,
    tab: TabId,
    section: Section,
    table: Entity<TableState<StructureDelegate>>,
    index_table: Entity<TableState<IndexDelegate>>,
    fk_table: Entity<TableState<FkDelegate>>,
    /// DDL 只读查看器（SQL 语法高亮）。
    ddl_editor: Entity<EditorState>,
    loaded_rev: u64,
    /// 已写入 ddl_editor 的文本，避免每帧 set_value。
    ddl_synced: String,
    selected: Option<usize>,
    editing: bool,
    edit_row: Option<usize>,
    edit_request: Option<Option<usize>>,
    name_input: Entity<InputState>,
    type_select: Entity<SelectState<Vec<String>>>,
    length_input: Entity<InputState>,
    default_input: Entity<InputState>,
    comment_input: Entity<InputState>,
    charset_select: Entity<SelectState<Vec<String>>>,
    collation_select: Entity<SelectState<Vec<String>>>,
    /// 类型切换后需要在有 window 时写入 Length。
    pending_length: Option<String>,
    pending_clear_charset: bool,
    pending_refresh_collation: bool,
    nullable: bool,
    primary_key: bool,
    auto_increment: bool,
    index_name: Entity<InputState>,
    index_kind_select: Entity<SelectState<Vec<String>>>,
    index_method_select: Entity<SelectState<Vec<String>>>,
    index_comment: Entity<InputState>,
    index_columns: Vec<IndexColumnField>,
    next_index_field_id: u64,
    index_column_options: Vec<String>,
    show_index_form: bool,
    /// None = 新建；Some(name) = 打开已有/未提交索引（真实名，可为空串）
    index_open_name: Option<String>,
    selected_index: Option<usize>,
    /// 双击索引行后，等有 window 再打开表单。
    index_edit_request: bool,
    show_fk_form: bool,
    /// None = 新建；Some(name) = 打开已有/未提交外键
    fk_open_name: Option<String>,
    selected_fk: Option<usize>,
    /// 双击外键行后，等有 window 再打开表单。
    fk_edit_request: bool,
    fk_name: Entity<InputState>,
    fk_local_columns: Vec<IndexColumnField>,
    next_fk_field_id: u64,
    fk_ref_table: Entity<InputState>,
    fk_ref_columns: Entity<InputState>,
    column_edit_from_menu: Rc<Cell<Option<usize>>>,
    index_edit_from_menu: Rc<Cell<Option<usize>>>,
    index_delete_from_menu: Rc<Cell<Option<String>>>,
    fk_edit_from_menu: Rc<Cell<Option<usize>>>,
    fk_delete_from_menu: Rc<Cell<Option<String>>>,
    show_preview: bool,
    _subs: Vec<Subscription>,
}

impl StructureView {
    pub fn new(
        state: Entity<AppState>,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let column_edit_from_menu = Rc::new(Cell::new(None));
        let index_edit_from_menu = Rc::new(Cell::new(None));
        let index_delete_from_menu = Rc::new(Cell::new(None));
        let fk_edit_from_menu = Rc::new(Cell::new(None));
        let fk_delete_from_menu = Rc::new(Cell::new(None));
        let table = cx.new(|cx| {
            TableState::new(
                StructureDelegate {
                    state: state.clone(),
                    tab,
                    specs: Vec::new(),
                    pendings: Vec::new(),
                    column_edit_from_menu: column_edit_from_menu.clone(),
                },
                window,
                cx,
            )
            .cell_selectable(true)
            // 自带窄 row header 会在自定义序号列左侧留空；关掉后序号贴左边
            .row_header(false)
        });
        let index_table = cx.new(|cx| {
            TableState::new(
                IndexDelegate {
                    state: state.clone(),
                    rows: Vec::new(),
                    edit_from_menu: index_edit_from_menu.clone(),
                    delete_from_menu: index_delete_from_menu.clone(),
                },
                window,
                cx,
            )
            .cell_selectable(true)
            // 自带窄 row header 会在首列左侧留空；关掉后贴左边
            .row_header(false)
        });
        let fk_table = cx.new(|cx| {
            TableState::new(
                FkDelegate {
                    state: state.clone(),
                    rows: Vec::new(),
                    edit_from_menu: fk_edit_from_menu.clone(),
                    delete_from_menu: fk_delete_from_menu.clone(),
                },
                window,
                cx,
            )
            .cell_selectable(true)
            // 自带窄 row header 会在首列左侧留空；关掉后贴左边
            .row_header(false)
        });
        let sub_state = cx.observe(&state, |this, _, cx| {
            this.sync(cx);
            cx.notify();
        });
        let sub_table = cx.subscribe(&table, |this, _, event: &TableEvent, cx| match event {
            TableEvent::SelectRow(row) | TableEvent::SelectCell(row, _) => {
                this.selected = Some(*row);
                cx.notify();
            }
            TableEvent::DoubleClickedCell(row, _) => {
                this.edit_request = Some(Some(*row));
                cx.notify();
            }
            _ => {}
        });
        let sub_index_table =
            cx.subscribe(&index_table, |this, _, event: &TableEvent, cx| match event {
                TableEvent::SelectRow(row) | TableEvent::SelectCell(row, _) => {
                    this.selected_index = Some(*row);
                    cx.notify();
                }
                TableEvent::DoubleClickedCell(row, _) => {
                    this.selected_index = Some(*row);
                    this.index_edit_request = true;
                    cx.notify();
                }
                _ => {}
            });
        let sub_fk_table = cx.subscribe(&fk_table, |this, _, event: &TableEvent, cx| match event {
            TableEvent::SelectRow(row) | TableEvent::SelectCell(row, _) => {
                this.selected_fk = Some(*row);
                cx.notify();
            }
            TableEvent::DoubleClickedCell(row, _) => {
                this.selected_fk = Some(*row);
                this.fk_edit_request = true;
                cx.notify();
            }
            _ => {}
        });

        let type_select = cx.new(|cx| {
            SelectState::new(vec!["VARCHAR".into()], Some(IndexPath::new(0)), window, cx)
        });
        let charset_select =
            cx.new(|cx| SelectState::new(vec![String::new()], Some(IndexPath::new(0)), window, cx));
        let collation_select =
            cx.new(|cx| SelectState::new(vec![String::new()], Some(IndexPath::new(0)), window, cx));
        let index_kind_select = cx.new(|cx| {
            SelectState::new(
                vec!["INDEX".into(), "UNIQUE".into()],
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });
        let index_method_select =
            cx.new(|cx| SelectState::new(vec![String::new()], Some(IndexPath::new(0)), window, cx));
        let sub_type = cx.subscribe(
            &type_select,
            |this, _, event: &SelectEvent<Vec<String>>, cx| {
                if matches!(event, SelectEvent::Confirm(_)) {
                    this.on_type_changed(cx);
                }
            },
        );
        let sub_charset = cx.subscribe(
            &charset_select,
            |this, _, event: &SelectEvent<Vec<String>>, cx| {
                if matches!(event, SelectEvent::Confirm(_)) {
                    this.on_charset_changed(cx);
                }
            },
        );

        let mut this = Self {
            state,
            tab,
            section: Section::Columns,
            table,
            index_table,
            fk_table,
            ddl_editor: create_sql_viewer("", window, cx),
            loaded_rev: u64::MAX,
            ddl_synced: String::new(),
            selected: None,
            editing: false,
            edit_row: None,
            edit_request: None,
            name_input: cx.new(|cx| InputState::new(window, cx).placeholder(t("列名"))),
            type_select,
            length_input: cx.new(|cx| InputState::new(window, cx).placeholder(t("长度"))),
            default_input: cx.new(|cx| InputState::new(window, cx).placeholder(t("默认值"))),
            comment_input: cx.new(|cx| InputState::new(window, cx).placeholder(t("注释"))),
            charset_select,
            collation_select,
            pending_length: None,
            pending_clear_charset: false,
            pending_refresh_collation: false,
            nullable: true,
            primary_key: false,
            auto_increment: false,
            index_name: cx.new(|cx| InputState::new(window, cx).placeholder(t("索引名"))),
            index_kind_select,
            index_method_select,
            index_comment: cx.new(|cx| InputState::new(window, cx).placeholder(t("注释"))),
            index_columns: Vec::new(),
            next_index_field_id: 0,
            index_column_options: Vec::new(),
            show_fk_form: false,
            fk_open_name: None,
            selected_fk: None,
            fk_edit_request: false,
            fk_name: cx.new(|cx| InputState::new(window, cx).placeholder(t("外键名"))),
            fk_local_columns: Vec::new(),
            next_fk_field_id: 0,
            fk_ref_table: cx.new(|cx| InputState::new(window, cx).placeholder(t("目标表"))),
            fk_ref_columns: cx
                .new(|cx| InputState::new(window, cx).placeholder(t("目标列，逗号分隔"))),
            column_edit_from_menu,
            index_edit_from_menu,
            index_delete_from_menu,
            fk_edit_from_menu,
            fk_delete_from_menu,
            show_index_form: false,
            index_open_name: None,
            selected_index: None,
            index_edit_request: false,
            show_preview: false,
            _subs: vec![
                sub_state,
                sub_table,
                sub_index_table,
                sub_fk_table,
                sub_type,
                sub_charset,
            ],
        };
        this.reset_index_fields(window, cx);
        this.reset_fk_fields(window, cx);
        this
    }

    fn sync_ddl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ddl = self
            .state
            .read(cx)
            .tab(self.tab)
            .map(|tab| tab.structure_ddl.clone())
            .unwrap_or_default();
        if ddl == self.ddl_synced {
            return;
        }
        self.ddl_synced = ddl.clone();
        set_editor_sql(&self.ddl_editor, &ddl, window, cx);
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let (rev, specs, originals, column_ops, indexes, fks, changes_empty) = {
            let state = self.state.read(cx);
            let Some(tab) = state.tab(self.tab) else { return };
            (
                tab.structure_rev,
                tab.structure_specs.clone(),
                tab.structure_original_names.clone(),
                tab.structure_changes.column_ops.clone(),
                merge_index_rows(&tab.structure_indexes, &tab.structure_changes.index_ops),
                merge_fk_rows(&tab.structure_fks, &tab.structure_changes.fk_ops),
                tab.structure_changes.is_empty(),
            )
        };
        if rev == self.loaded_rev {
            return;
        }
        self.loaded_rev = rev;
        if changes_empty
            && (self.editing || self.show_index_form || self.show_fk_form)
        {
            self.editing = false;
            self.edit_row = None;
            self.show_index_form = false;
            self.index_open_name = None;
            self.show_fk_form = false;
            self.fk_open_name = None;
        }
        if self.selected.is_some_and(|row| row >= specs.len()) {
            self.selected = None;
        }
        if self.selected_index.is_some_and(|row| row >= indexes.len()) {
            self.selected_index = None;
        }
        if self.selected_fk.is_some_and(|row| row >= fks.len()) {
            self.selected_fk = None;
        }
        let pendings = column_row_pendings(&specs, &originals, &column_ops);
        self.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.specs = specs;
            delegate.pendings = pendings;
            table.refresh(cx);
        });
        self.index_table.update(cx, |table, cx| {
            table.delegate_mut().rows = indexes;
            table.refresh(cx);
        });
        self.fk_table.update(cx, |table, cx| {
            table.delegate_mut().rows = fks;
            table.refresh(cx);
        });
    }

    fn driver_kind(&self, cx: &App) -> DriverKind {
        self.state
            .read(cx)
            .tab_driver_kind(self.tab)
            .unwrap_or(DriverKind::MySql)
    }

    fn selected_type(&self, cx: &App) -> String {
        self.type_select
            .read(cx)
            .selected_value()
            .cloned()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| default_column_type(self.driver_kind(cx)).to_string())
    }

    fn selected_optional(select: &Entity<SelectState<Vec<String>>>, cx: &App) -> Option<String> {
        select
            .read(cx)
            .selected_value()
            .cloned()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn fill_select(
        select: &Entity<SelectState<Vec<String>>>,
        options: Vec<String>,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut options = options;
        if !current.is_empty()
            && !options
                .iter()
                .any(|item| item.eq_ignore_ascii_case(current))
        {
            options.insert(1.min(options.len()), current.to_string());
        }
        let selected = options
            .iter()
            .position(|item| item.eq_ignore_ascii_case(current))
            .unwrap_or(0);
        select.update(cx, |select, cx| {
            select.set_items(options, window, cx);
            select.set_selected_index(Some(IndexPath::new(selected)), window, cx);
        });
    }

    fn charset_options(kind: DriverKind) -> Vec<String> {
        std::iter::once(String::new())
            .chain(common_charsets(kind).iter().map(|s| (*s).to_string()))
            .collect()
    }

    fn collation_options(kind: DriverKind, charset: &str) -> Vec<String> {
        std::iter::once(String::new())
            .chain(
                common_collations(kind, charset)
                    .iter()
                    .map(|s| (*s).to_string()),
            )
            .collect()
    }

    fn refresh_charset_collation(
        &mut self,
        charset: &str,
        collation: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = self.driver_kind(cx);
        Self::fill_select(
            &self.charset_select,
            Self::charset_options(kind),
            charset,
            window,
            cx,
        );
        Self::fill_select(
            &self.collation_select,
            Self::collation_options(kind, charset),
            collation,
            window,
            cx,
        );
    }

    fn on_type_changed(&mut self, cx: &mut Context<Self>) {
        let kind = self.driver_kind(cx);
        let data_type = self.selected_type(cx);
        let length_now = self.length_input.read(cx).value().to_string();
        let known_defaults = ["64", "1", "10,2", "16"];
        let should_autofill = length_now.trim().is_empty()
            || known_defaults
                .iter()
                .any(|d| length_now.trim() == *d);
        if should_autofill {
            let next = if type_uses_length(kind, &data_type) {
                default_length_for_type(kind, &data_type).unwrap_or("")
            } else {
                ""
            };
            // set_value needs Window; defer via edit_request-like path is awkward.
            // Store desired length in a side channel by reading through spawn...
            // Instead: use cx to get window from listener — SelectEvent handler has no window.
            // Keep length sync in render via pending flag.
            self.pending_length = Some(next.to_string());
        }
        if !type_allows_auto_increment(kind, &data_type) {
            self.auto_increment = false;
        }
        if !type_uses_charset(kind, &data_type) {
            self.pending_clear_charset = true;
        }
        cx.notify();
    }

    fn on_charset_changed(&mut self, cx: &mut Context<Self>) {
        self.pending_refresh_collation = true;
        cx.notify();
    }

    /// 双击行/点新增后才有 window，可以在这里填输入框并聚焦。
    fn tick_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.edit_request.take() else { return };
        let spec = request.and_then(|row| {
            self.state
                .read(cx)
                .tab(self.tab)
                .and_then(|tab| tab.structure_specs.get(row).cloned())
        });
        let kind = self.driver_kind(cx);
        let default_type = default_column_type(kind);
        let default_charset = if common_charsets(kind).contains(&"utf8mb4") {
            "utf8mb4"
        } else {
            ""
        };
        let (name, data_type, length, default, comment, charset, collation) = match &spec {
            Some(spec) => (
                spec.name.as_str(),
                spec.data_type.as_str(),
                spec.length.as_deref().unwrap_or(""),
                spec.default.as_deref().unwrap_or(""),
                spec.comment.as_deref().unwrap_or(""),
                spec.charset.as_deref().unwrap_or(""),
                spec.collation.as_deref().unwrap_or(""),
            ),
            None => (
                "",
                default_type,
                default_length_for_type(kind, default_type).unwrap_or(""),
                "",
                "",
                default_charset,
                "",
            ),
        };
        for (input, value) in [
            (&self.name_input, name),
            (&self.length_input, length),
            (&self.default_input, default),
            (&self.comment_input, comment),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        let mut options: Vec<String> = common_column_types(kind)
            .iter()
            .map(|ty| (*ty).to_string())
            .collect();
        if !options.iter().any(|ty| ty.eq_ignore_ascii_case(data_type)) {
            options.insert(0, data_type.to_string());
        }
        let selected = options
            .iter()
            .position(|ty| ty.eq_ignore_ascii_case(data_type))
            .unwrap_or(0);
        self.type_select.update(cx, |select, cx| {
            select.set_items(options, window, cx);
            select.set_selected_index(Some(IndexPath::new(selected)), window, cx);
        });
        self.refresh_charset_collation(charset, collation, window, cx);
        self.nullable = spec.as_ref().is_none_or(|s| s.nullable);
        self.primary_key = spec.as_ref().is_some_and(|s| s.primary_key);
        self.auto_increment = spec.as_ref().is_some_and(|s| s.auto_increment)
            && type_allows_auto_increment(kind, data_type);
        self.pending_length = None;
        self.pending_clear_charset = false;
        self.pending_refresh_collation = false;
        self.editing = true;
        self.edit_row = request;
        cx.notify();
    }

    fn apply_pending_select_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(length) = self.pending_length.take() {
            self.length_input
                .update(cx, |input, cx| input.set_value(length, window, cx));
        }
        if self.pending_clear_charset {
            self.pending_clear_charset = false;
            self.refresh_charset_collation("", "", window, cx);
        }
        if self.pending_refresh_collation {
            self.pending_refresh_collation = false;
            let kind = self.driver_kind(cx);
            let charset = Self::selected_optional(&self.charset_select, cx).unwrap_or_default();
            let current = Self::selected_optional(&self.collation_select, cx).unwrap_or_default();
            let options = Self::collation_options(kind, &charset);
            let keep = if options.iter().any(|o| o.eq_ignore_ascii_case(&current)) {
                current
            } else {
                String::new()
            };
            Self::fill_select(&self.collation_select, options, &keep, window, cx);
        }
    }

    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let optional = |text: String| (!text.trim().is_empty()).then_some(text.trim().to_string());
        let kind = self.driver_kind(cx);
        let data_type = self.selected_type(cx);
        let uses_charset = type_uses_charset(kind, &data_type);
        let allows_auto = type_allows_auto_increment(kind, &data_type);
        let uses_length = type_uses_length(kind, &data_type);
        let mut length = optional(read(&self.length_input));
        if !uses_length {
            length = None;
        }
        let (charset, collation) = if uses_charset {
            (
                Self::selected_optional(&self.charset_select, cx),
                Self::selected_optional(&self.collation_select, cx),
            )
        } else {
            (None, None)
        };
        let spec = ColumnSpec {
            name: read(&self.name_input).trim().to_string(),
            data_type,
            length,
            nullable: self.nullable,
            primary_key: self.primary_key,
            default: optional(read(&self.default_input)),
            comment: optional(read(&self.comment_input)),
            charset,
            collation,
            auto_increment: self.auto_increment && allows_auto,
        };
        if spec.name.is_empty() {
            self.state.update(cx, |state, cx| {
                state.set_tab_status(self.tab, t("列名不能为空").into());
                cx.notify();
            });
            return;
        }
        let row = self.edit_row;
        let tab = self.tab;
        self.state.update(cx, |state, cx| {
            match row {
                Some(row) => state.structure_edit_column(tab, row, spec),
                None => state.structure_add_column(tab, spec),
            }
            cx.notify();
        });
        self.editing = false;
        self.edit_row = None;
    }

    fn index_column_names(&self, cx: &App) -> Vec<String> {
        self.state
            .read(cx)
            .tab(self.tab)
            .map(|tab| {
                tab.structure_specs
                    .iter()
                    .map(|spec| spec.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn new_index_column_field(
        &mut self,
        options: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> IndexColumnField {
        let id = self.next_index_field_id;
        self.next_index_field_id += 1;
        let select = cx.new(|cx| SelectState::new(options, None, window, cx));
        let order = cx.new(|cx| {
            SelectState::new(
                vec!["ASC".into(), "DESC".into()],
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });
        IndexColumnField { id, select, order }
    }

    fn sync_index_form_options(
        &mut self,
        kind: IndexKind,
        method: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let driver = self.driver_kind(cx);
        let kinds = index_kind_options(driver);
        let kind_label = index_kind_label(kind);
        // 新建不允许 PRIMARY；已有 PRIMARY 不会进表单
        let kind_keep = if kind == IndexKind::Primary {
            "INDEX"
        } else {
            kind_label
        };
        Self::fill_select(&self.index_kind_select, kinds, kind_keep, window, cx);
        let methods = index_method_options(driver);
        if methods.is_empty() {
            Self::fill_select(
                &self.index_method_select,
                vec![String::new()],
                "",
                window,
                cx,
            );
        } else {
            Self::fill_select(
                &self.index_method_select,
                methods,
                method.unwrap_or(""),
                window,
                cx,
            );
        }
    }

    fn reset_index_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.index_column_names(cx);
        let field = self.new_index_column_field(options.clone(), window, cx);
        self.index_columns = vec![field];
        self.index_column_options = options;
    }

    fn refresh_index_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.index_column_names(cx);
        if options == self.index_column_options {
            return;
        }
        self.index_column_options = options.clone();
        for field in &self.index_columns {
            field
                .select
                .update(cx, |select, cx| select.set_items(options.clone(), window, cx));
        }
    }

    fn add_index_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.index_column_names(cx);
        let field = self.new_index_column_field(options, window, cx);
        self.index_columns.push(field);
        cx.notify();
    }

    fn remove_index_column(&mut self, id: u64) {
        self.index_columns.retain(|field| field.id != id);
    }

    fn open_index(
        &mut self,
        index: &IndexMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index.kind == IndexKind::Primary {
            self.state.update(cx, |state, cx| {
                state.set_tab_status(self.tab, t("主键索引不可编辑").into());
                cx.notify();
            });
            return;
        }
        let options = self.index_column_names(cx);
        self.index_column_options = options.clone();
        self.index_name
            .update(cx, |input, cx| input.set_value(index.name.as_str(), window, cx));
        self.index_comment.update(cx, |input, cx| {
            input.set_value(index.comment.as_deref().unwrap_or(""), window, cx);
        });
        self.sync_index_form_options(index.kind, index.method.as_deref(), window, cx);
        let cols = if index.columns.is_empty() {
            vec![IndexColumn::new("")]
        } else {
            index.columns.clone()
        };
        self.index_columns.clear();
        for col in cols {
            let field = self.new_index_column_field(options.clone(), window, cx);
            let selected = options.iter().position(|item| item == &col.name);
            field.select.update(cx, |select, cx| {
                if let Some(ix) = selected {
                    select.set_selected_index(Some(IndexPath::new(ix)), window, cx);
                }
            });
            let order_ix = match col.order {
                IndexOrder::Asc => 0,
                IndexOrder::Desc => 1,
            };
            field.order.update(cx, |select, cx| {
                select.set_selected_index(Some(IndexPath::new(order_ix)), window, cx);
            });
            self.index_columns.push(field);
        }
        self.index_open_name = Some(index.name.clone());
        self.show_index_form = true;
        cx.notify();
    }

    fn save_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.index_name.read(cx).value().to_string();
        let columns: Vec<IndexColumn> = self
            .index_columns
            .iter()
            .filter_map(|field| {
                let name = field.select.read(cx).selected_value()?.clone();
                if name.trim().is_empty() {
                    return None;
                }
                let order = field
                    .order
                    .read(cx)
                    .selected_value()
                    .map(|v| parse_index_order(v))
                    .unwrap_or(IndexOrder::Asc);
                Some(IndexColumn::with_order(name, order))
            })
            .collect();
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        if columns.is_empty() {
            self.state.update(cx, |state, cx| {
                state.set_tab_status(self.tab, t("索引至少需要一个字段").into());
                cx.notify();
            });
            return;
        }
        if has_duplicate_column(&names) {
            self.state.update(cx, |state, cx| {
                state.set_tab_status(self.tab, t("索引字段不能重复").into());
                cx.notify();
            });
            return;
        }
        let kind = self
            .index_kind_select
            .read(cx)
            .selected_value()
            .map(|v| parse_index_kind(v))
            .unwrap_or(IndexKind::Index);
        let method = Self::selected_optional(&self.index_method_select, cx);
        let comment = {
            let raw = self.index_comment.read(cx).value().to_string();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let tab = self.tab;
        let open = self.index_open_name.clone();
        self.state.update(cx, |state, cx| {
            match open.as_deref() {
                Some(old_name) => {
                    state.structure_update_index(
                        tab, old_name, name, columns, kind, method, comment,
                    );
                }
                None => {
                    state.structure_add_index(tab, name, columns, kind, method, comment);
                }
            }
            cx.notify();
        });
        self.close_index_form(window, cx);
    }

    fn delete_opened_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.index_open_name.clone() else {
            return;
        };
        let tab = self.tab;
        self.state.update(cx, |state, cx| {
            state.structure_remove_index(tab, &name);
            cx.notify();
        });
        self.close_index_form(window, cx);
    }

    fn close_index_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.index_name
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.index_comment
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.reset_index_fields(window, cx);
        self.sync_index_form_options(IndexKind::Index, None, window, cx);
        self.show_index_form = false;
        self.index_open_name = None;
        cx.notify();
    }

    fn cancel_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_index_form(window, cx);
    }

    fn merged_indexes(&self, cx: &App) -> Vec<(IndexMeta, MetaPending)> {
        let Some(tab) = self.state.read(cx).tab(self.tab) else {
            return Vec::new();
        };
        merge_index_rows(&tab.structure_indexes, &tab.structure_changes.index_ops)
    }

    fn edit_selected_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let indexes = self.merged_indexes(cx);
        let Some(ix) = self.selected_index else {
            return;
        };
        let Some((index, _)) = indexes.get(ix) else {
            return;
        };
        self.open_index(index, window, cx);
    }

    fn delete_selected_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let indexes = self.merged_indexes(cx);
        let Some(ix) = self.selected_index else {
            return;
        };
        let Some((index, _)) = indexes.get(ix).cloned() else {
            return;
        };
        if index.kind == IndexKind::Primary {
            self.state.update(cx, |state, cx| {
                state.set_tab_status(self.tab, t("主键索引不可编辑").into());
                cx.notify();
            });
            return;
        }
        let tab = self.tab;
        self.state.update(cx, |state, cx| {
            state.structure_remove_index(tab, &index.name);
            cx.notify();
        });
        if self.index_open_name.as_deref() == Some(index.name.as_str()) {
            self.close_index_form(window, cx);
        }
        self.selected_index = None;
        cx.notify();
    }

    fn new_fk_column_field(
        &mut self,
        options: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> IndexColumnField {
        let id = self.next_fk_field_id;
        self.next_fk_field_id += 1;
        let select = cx.new(|cx| SelectState::new(options, None, window, cx));
        let order = cx.new(|cx| {
            SelectState::new(
                vec!["ASC".into(), "DESC".into()],
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });
        IndexColumnField { id, select, order }
    }

    fn reset_fk_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.index_column_names(cx);
        let field = self.new_fk_column_field(options, window, cx);
        self.fk_local_columns = vec![field];
    }

    fn refresh_fk_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.index_column_names(cx);
        for field in &self.fk_local_columns {
            field
                .select
                .update(cx, |select, cx| select.set_items(options.clone(), window, cx));
        }
    }

    fn add_fk_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.index_column_names(cx);
        let field = self.new_fk_column_field(options, window, cx);
        self.fk_local_columns.push(field);
        cx.notify();
    }

    fn remove_fk_column(&mut self, id: u64) {
        self.fk_local_columns.retain(|field| field.id != id);
    }

    fn merged_fks(&self, cx: &App) -> Vec<(ForeignKeyMeta, MetaPending)> {
        let Some(tab) = self.state.read(cx).tab(self.tab) else {
            return Vec::new();
        };
        merge_fk_rows(&tab.structure_fks, &tab.structure_changes.fk_ops)
    }

    fn reset_local_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = false;
        self.edit_row = None;
        self.close_index_form(window, cx);
        self.close_fk_form(window, cx);
    }

    fn open_fk(
        &mut self,
        fk: &ForeignKeyMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = self.index_column_names(cx);
        self.fk_name
            .update(cx, |input, cx| input.set_value(fk.name.as_str(), window, cx));
        self.fk_ref_table
            .update(cx, |input, cx| input.set_value(fk.ref_table.as_str(), window, cx));
        self.fk_ref_columns.update(cx, |input, cx| {
            input.set_value(fk.ref_columns.join(", "), window, cx);
        });
        let cols = if fk.columns.is_empty() {
            vec![String::new()]
        } else {
            fk.columns.clone()
        };
        self.fk_local_columns.clear();
        for col in cols {
            let field = self.new_fk_column_field(options.clone(), window, cx);
            let selected = options.iter().position(|item| item == &col);
            field.select.update(cx, |select, cx| {
                if let Some(ix) = selected {
                    select.set_selected_index(Some(IndexPath::new(ix)), window, cx);
                }
            });
            self.fk_local_columns.push(field);
        }
        self.fk_open_name = Some(fk.name.clone());
        self.show_fk_form = true;
        cx.notify();
    }

    fn save_fk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.fk_name.read(cx).value().to_string();
        let columns: Vec<String> = self
            .fk_local_columns
            .iter()
            .filter_map(|field| field.select.read(cx).selected_value().cloned())
            .collect();
        let ref_table = self.fk_ref_table.read(cx).value().trim().to_string();
        let ref_columns = Self::split_csv(&self.fk_ref_columns.read(cx).value());
        if columns.is_empty() || ref_columns.is_empty() {
            self.state.update(cx, |state, cx| {
                state.set_tab_status(self.tab, t("外键至少需要本表列与目标列").into());
                cx.notify();
            });
            return;
        }
        if has_duplicate_column(&columns) {
            self.state.update(cx, |state, cx| {
                state.set_tab_status(self.tab, t("外键本表列不能重复").into());
                cx.notify();
            });
            return;
        }
        let tab = self.tab;
        let open = self.fk_open_name.clone();
        self.state.update(cx, |state, cx| {
            match open.as_deref() {
                Some(old_name) => {
                    state.structure_update_fk(
                        tab,
                        old_name,
                        name,
                        columns,
                        ref_table,
                        ref_columns,
                    );
                }
                None => {
                    state.structure_add_fk(tab, name, columns, ref_table, ref_columns);
                }
            }
            cx.notify();
        });
        self.close_fk_form(window, cx);
    }

    fn delete_opened_fk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.fk_open_name.clone() else {
            return;
        };
        let tab = self.tab;
        self.state.update(cx, |state, cx| {
            state.structure_remove_fk(tab, &name);
            cx.notify();
        });
        self.close_fk_form(window, cx);
    }

    fn delete_selected_fk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fks = self.merged_fks(cx);
        let Some(ix) = self.selected_fk else {
            return;
        };
        let Some((fk, _)) = fks.get(ix).cloned() else {
            return;
        };
        let tab = self.tab;
        self.state.update(cx, |state, cx| {
            state.structure_remove_fk(tab, &fk.name);
            cx.notify();
        });
        if self.fk_open_name.as_deref() == Some(fk.name.as_str()) {
            self.close_fk_form(window, cx);
        }
        self.selected_fk = None;
        cx.notify();
    }

    fn edit_selected_fk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fks = self.merged_fks(cx);
        let Some(ix) = self.selected_fk else {
            return;
        };
        let Some((fk, _)) = fks.get(ix) else {
            return;
        };
        self.open_fk(fk, window, cx);
    }

    fn close_fk_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fk_name
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.fk_ref_table
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.fk_ref_columns
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.reset_fk_fields(window, cx);
        self.show_fk_form = false;
        self.fk_open_name = None;
        cx.notify();
    }

    fn section_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut bar = div().h_flex().items_center().gap_1().px_2().py_1();
        for section in [
            Section::Ddl,
            Section::Columns,
            Section::Indexes,
            Section::ForeignKeys,
        ] {
            let id = ("structure-section", section as usize);
            let active = self.section == section;
            let mut button = Button::new(id).label(t(section.label())).ghost();
            if active {
                button = button.primary();
            }
            let target = section;
            bar = bar.child(button.on_click(cx.listener(move |this, _, _, cx| {
                this.section = target;
                cx.notify();
            })));
        }
        bar.child(
            div()
                .flex_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .truncate(),
        )
    }

    fn render_columns(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (read_only, loading, row_count) = {
            let state = self.state.read(cx);
            let tab = state.tab(self.tab);
            (
                state.is_structure_read_only(self.tab),
                tab.is_some_and(|tab| tab.structure_loading),
                tab.map(|tab| tab.structure_specs.len()).unwrap_or(0),
            )
        };
        let has_selection = self.selected.is_some();
        let mut bar = div().h_flex().items_center().gap_2().px_2().py_1();
        if !read_only {
            bar = bar
                .child(
                    Button::new("column-add")
                        .primary()
                        .icon(IconName::Plus)
                        .label(t("添加列"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.edit_request = Some(None);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("column-edit")
                        .icon(named_icon(gpui_kit::assets::IconName::Pencil))
                        .label(t("编辑选中列"))
                        .disabled(!has_selection)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let row = this.selected;
                            this.edit_request = row.map(Some);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("column-remove")
                        .icon(named_icon(gpui_kit::assets::IconName::Trash))
                        .label(t("删除选中列"))
                        .disabled(!has_selection)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(row) = this.selected {
                                let tab = this.tab;
                                this.state.update(cx, |state, cx| {
                                    state.structure_remove_column(tab, row);
                                    cx.notify();
                                });
                            }
                        })),
                );
        }

        let message = if loading {
            t("加载表结构…")
        } else if row_count == 0 {
            t("无字段")
        } else {
            ""
        };
        let mut grid = div()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(cx.theme().border);
        if message.is_empty() {
            grid = grid.child(DataTable::new(&self.table).stripe(true));
        } else {
            grid = grid.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            );
        }
        let body = div().v_flex().flex_1().min_h_0().child(bar).child(grid);
        if self.editing {
            body.child(self.render_column_editor(cx))
        } else {
            body
        }
    }

    fn render_column_editor(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let kind = self.driver_kind(cx);
        let data_type = self.selected_type(cx);
        let uses_length = type_uses_length(kind, &data_type);
        let uses_charset = type_uses_charset(kind, &data_type) && !common_charsets(kind).is_empty();
        let allows_auto = type_allows_auto_increment(kind, &data_type);
        let title: String = match self.edit_row {
            Some(row) => tr("编辑第 {row} 列", &[("row", &(row + 1).to_string())]),
            None => t("新增列").into(),
        };
        let style_input = |input: &Entity<InputState>, label: &str, disabled: bool| {
            div()
                .v_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(label.to_string()),
                )
                .child(Input::new(input).flex_1().min_w_0().disabled(disabled))
        };
        let style_select = |select: &Entity<SelectState<Vec<String>>>, label: &str, placeholder: &str| {
            div()
                .v_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(label.to_string()),
                )
                .child(
                    Select::new(select)
                        .flex_1()
                        .min_w_0()
                        .placeholder(placeholder.to_string())
                        .accessibility_label(placeholder.to_string()),
                )
        };
        let name = self.name_input.clone();
        let type_select = self.type_select.clone();
        let length = self.length_input.clone();
        let default = self.default_input.clone();
        let comment = self.comment_input.clone();
        let charset = self.charset_select.clone();
        let collation = self.collation_select.clone();

        let mut form = div()
            .v_flex()
            .gap_2()
            .border_t_1()
            .border_color(theme.border)
            .px_2()
            .py_2()
            .child(div().text_sm().child(title))
            .child(
                div().h_flex().gap_2().items_start().children([
                    style_input(&name, t("Column"), false).into_any_element(),
                    style_select(&type_select, t("Type"), t("类型")).into_any_element(),
                    style_input(&length, t("Length"), !uses_length).into_any_element(),
                ]),
            )
            .child(
                div().h_flex().gap_2().items_start().children([
                    style_input(&default, t("Default"), false).into_any_element(),
                    style_input(&comment, t("Comment"), false).into_any_element(),
                ]),
            );
        if uses_charset {
            form = form.child(
                div().h_flex().gap_2().items_start().children([
                    style_select(&charset, t("Charset"), t("Charset")).into_any_element(),
                    style_select(&collation, t("Collation"), t("Collation")).into_any_element(),
                ]),
            );
        }
        form.child(
            div().h_flex().gap_3().items_center().children([
                Checkbox::new("column-nullable")
                    .label(t("可空"))
                    .checked(self.nullable)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.nullable = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
                Checkbox::new("column-primary")
                    .label(t("主键"))
                    .checked(self.primary_key)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.primary_key = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
                Checkbox::new("column-auto")
                    .label(t("自增"))
                    .checked(self.auto_increment && allows_auto)
                    .disabled(!allows_auto)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.auto_increment = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
            ]),
        )
        .child(
            div().h_flex().gap_2().child(
                Button::new("column-save")
                    .primary()
                    .icon(named_icon(gpui_kit::assets::IconName::Save))
                    .label(t("保存"))
                    .on_click(cx.listener(|this, _, _, cx| this.save_edit(cx))),
            )
            .child(
                Button::new("column-cancel")
                    .icon(IconName::Close)
                    .label(t("取消"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.editing = false;
                        this.edit_row = None;
                        cx.notify();
                    })),
            ),
        )
    }

    fn render_indexes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let read_only = self.state.read(cx).is_structure_read_only(self.tab);
        let row_count = self.index_table.read(cx).delegate().rows.len();
        let selected_editable = self.selected_index.and_then(|ix| {
            self.index_table
                .read(cx)
                .delegate()
                .rows
                .get(ix)
                .map(|(idx, _)| idx.kind != IndexKind::Primary)
        });
        let can_edit_selected = selected_editable == Some(true);
        let theme_border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let show_method = self.driver_kind(cx) != DriverKind::Oracle;

        let mut body = div().v_flex().flex_1().min_h_0();
        if !read_only {
            body = body.child(
                div()
                    .h_flex()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .child(
                        Button::new("index-add")
                            .primary()
                            .icon(IconName::Plus)
                            .label(t("新建索引"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.index_open_name = None;
                                this.show_index_form = true;
                                this.index_name
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                this.index_comment
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                this.reset_index_fields(window, cx);
                                this.sync_index_form_options(IndexKind::Index, None, window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("index-edit")
                            .icon(named_icon(gpui_kit::assets::IconName::Pencil))
                            .label(t("编辑选中"))
                            .disabled(!can_edit_selected)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit_selected_index(window, cx);
                            })),
                    )
                    .child(
                        Button::new("index-remove")
                            .icon(named_icon(gpui_kit::assets::IconName::Trash))
                            .label(t("删除选中"))
                            .disabled(!can_edit_selected)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delete_selected_index(window, cx);
                            })),
                    ),
            );
        }

        let mut grid = div().flex_1().min_h_0().border_t_1().border_color(theme_border);
        if row_count == 0 {
            grid = grid.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(muted)
                    .child(t("无索引")),
            );
        } else {
            grid = grid.child(DataTable::new(&self.index_table).stripe(true));
        }
        body = body.child(grid);

        if self.show_index_form && !read_only {
            self.refresh_index_options(window, cx);
            let options_empty = self.index_column_options.is_empty();
            let placeholder = if options_empty {
                t("无可用字段")
            } else {
                t("选择列")
            };
            let editing_existing = self.index_open_name.is_some();
            let title = if editing_existing {
                t("编辑索引")
            } else {
                t("新建索引")
            };
            let muted_foreground = muted;
            let border = theme_border;
            let mut fields = div().v_flex().gap_1().min_w_0().flex_1();
            for field in &self.index_columns {
                let id = field.id;
                let removable = self.index_columns.len() > 1;
                fields = fields.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Select::new(&field.select)
                                .flex_1()
                                .min_w_0()
                                .placeholder(placeholder)
                                .disabled(options_empty)
                                .accessibility_label(t("索引字段")),
                        )
                        .child(
                            Select::new(&field.order)
                                .w(px(88.))
                                .accessibility_label(t("索引列排序")),
                        )
                        .child(
                            Button::new(("index-field-remove", id))
                                .ghost()
                                .label(t("删除字段"))
                                .disabled(!removable)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_index_column(id);
                                    cx.notify();
                                })),
                        ),
                );
            }
            fields = fields.child(
                div().child(
                    Button::new("index-field-add")
                        .ghost()
                        .label(t("添加字段"))
                        .disabled(options_empty)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_index_column(window, cx);
                        })),
                ),
            );
            let mut actions = div().h_flex().gap_2().child(
                Button::new("index-save")
                    .primary()
                    .label(t("保存"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_index(window, cx);
                    })),
            );
            if editing_existing {
                actions = actions.child(
                    Button::new("index-delete")
                        .label(t("删除"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.delete_opened_index(window, cx);
                        })),
                );
            }
            actions = actions.child(
                Button::new("index-cancel")
                    .label(t("取消"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_index(window, cx);
                    })),
            );
            let mut form = div()
                .v_flex()
                .gap_2()
                .border_t_1()
                .border_color(border)
                .px_2()
                .py_2()
                .child(div().text_sm().child(title))
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted_foreground).child(t("Name")))
                        .child(Input::new(&self.index_name)),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_foreground)
                                .child(t("索引类型")),
                        )
                        .child(
                            Select::new(&self.index_kind_select)
                                .accessibility_label(t("索引类型")),
                        ),
                );
            if show_method {
                form = form.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_foreground)
                                .child(t("索引方法")),
                        )
                        .child(
                            Select::new(&self.index_method_select)
                                .accessibility_label(t("索引方法")),
                        ),
                );
            }
            form = form
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_foreground)
                                .child(t("Comment")),
                        )
                        .child(Input::new(&self.index_comment)),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_foreground)
                                .child(t("Columns")),
                        )
                        .child(fields),
                )
                .child(actions);
            body = body.child(form);
        }

        body.into_any_element()
    }

    fn split_csv(raw: &str) -> Vec<String> {
        raw.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn render_foreign_keys(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let read_only = self.state.read(cx).is_structure_read_only(self.tab);
        let row_count = self.fk_table.read(cx).delegate().rows.len();
        let has_selection = self.selected_fk.is_some();
        let theme_border = cx.theme().border;
        let muted = cx.theme().muted_foreground;

        let mut body = div().v_flex().flex_1().min_h_0();
        if !read_only {
            body = body.child(
                div()
                    .h_flex()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .child(
                        Button::new(("fk-new", self.tab))
                            .primary()
                            .icon(IconName::Plus)
                            .label(t("添加外键"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.fk_open_name = None;
                                this.show_fk_form = true;
                                this.fk_name
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                this.fk_ref_table
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                this.fk_ref_columns
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                this.reset_fk_fields(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("fk-edit", self.tab))
                            .icon(named_icon(gpui_kit::assets::IconName::Pencil))
                            .label(t("编辑选中"))
                            .disabled(!has_selection)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit_selected_fk(window, cx);
                            })),
                    )
                    .child(
                        Button::new(("fk-remove", self.tab))
                            .icon(named_icon(gpui_kit::assets::IconName::Trash))
                            .label(t("删除选中"))
                            .disabled(!has_selection)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delete_selected_fk(window, cx);
                            })),
                    ),
            );
        }

        let mut grid = div().flex_1().min_h_0().border_t_1().border_color(theme_border);
        if row_count == 0 {
            grid = grid.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(muted)
                    .child(t("暂无外键")),
            );
        } else {
            grid = grid.child(DataTable::new(&self.fk_table).stripe(true));
        }
        body = body.child(grid);

        if self.show_fk_form && !read_only {
            self.refresh_fk_options(window, cx);
            let options = self.index_column_names(cx);
            let options_empty = options.is_empty();
            let placeholder = if options_empty {
                t("无可用字段")
            } else {
                t("选择列")
            };
            let editing_existing = self.fk_open_name.is_some();
            let title = if editing_existing {
                t("编辑外键")
            } else {
                t("添加外键")
            };
            let muted_foreground = muted;
            let border = theme_border;
            let mut fields = div().v_flex().gap_1().min_w_0().flex_1();
            for field in &self.fk_local_columns {
                let id = field.id;
                let removable = self.fk_local_columns.len() > 1;
                fields = fields.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Select::new(&field.select)
                                .flex_1()
                                .min_w_0()
                                .placeholder(placeholder)
                                .disabled(options_empty)
                                .accessibility_label(t("外键本表列")),
                        )
                        .child(
                            Button::new(("fk-field-remove", id))
                                .ghost()
                                .label(t("删除字段"))
                                .disabled(!removable)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_fk_column(id);
                                    cx.notify();
                                })),
                        ),
                );
            }
            fields = fields.child(
                div().child(
                    Button::new(("fk-field-add", self.tab))
                        .ghost()
                        .label(t("添加字段"))
                        .disabled(options_empty)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_fk_column(window, cx);
                        })),
                ),
            );
            let mut actions = div().h_flex().gap_2().child(
                Button::new(("fk-save", self.tab))
                    .primary()
                    .label(t("保存"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_fk(window, cx);
                    })),
            );
            if editing_existing {
                actions = actions.child(
                    Button::new(("fk-delete", self.tab))
                        .label(t("删除"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.delete_opened_fk(window, cx);
                        })),
                );
            }
            actions = actions.child(
                Button::new(("fk-cancel", self.tab))
                    .label(t("取消"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_fk_form(window, cx);
                    })),
            );
            body = body.child(
                div()
                    .v_flex()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .px_2()
                    .py_2()
                    .child(div().text_sm().child(title))
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_xs().text_color(muted_foreground).child(t("Name")))
                            .child(Input::new(&self.fk_name)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_xs().text_color(muted_foreground).child(t("Columns")))
                            .child(fields),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_foreground)
                                    .child(t("目标表")),
                            )
                            .child(Input::new(&self.fk_ref_table)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_foreground)
                                    .child(t("目标列，逗号分隔")),
                            )
                            .child(Input::new(&self.fk_ref_columns)),
                    )
                    .child(actions),
            );
        }

        body.into_any_element()
    }

    fn render_ddl(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.ddl_synced.trim().is_empty();
        let muted = cx.theme().muted_foreground;
        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .when(empty, |el| {
                el.p_3().child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(t("暂无 DDL")),
                )
            })
            .when(!empty, |el| {
                el.child(
                    Editor::new(&self.ddl_editor)
                        .readonly(true)
                        .bordered(false)
                        .h(relative(1.)),
                )
            })
    }

    fn render_pending(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let Some(tab) = state.tab(self.tab) else { return div().into_any_element() };
        if tab.structure_changes.is_empty() {
            return div().into_any_element();
        }
        let count = tab.structure_changes.column_ops.len()
            + tab.structure_changes.index_ops.len()
            + tab.structure_changes.fk_ops.len();
        let sqls = state.structure_preview_sql(self.tab);
        let unsupported = sqls.is_empty();
        let theme = cx.theme();
        let read_only = state.is_structure_read_only(self.tab);
        let mut bar = div()
            .v_flex()
            .border_t_1()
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
                            .child(tr("待提交 {n} 项结构变更", &[("n", &count.to_string())])),
                    )
                    .child(
                        Button::new("structure-preview")
                            .icon(named_icon(gpui_kit::assets::IconName::Code))
                            .label(t("SQL"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_preview = !this.show_preview;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("structure-apply")
                            .primary()
                            .icon(IconName::Check)
                            .label(t("应用"))
                            .disabled(read_only || unsupported)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let tab = this.tab;
                                this.state.update(cx, |state, cx| {
                                    state.apply_structure(tab);
                                    cx.notify();
                                });
                            })),
                    )
                    .child(
                        Button::new("structure-discard")
                            .icon(IconName::Undo)
                            .label(t("放弃"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let tab = this.tab;
                                this.state.update(cx, |state, cx| {
                                    state.structure_discard(tab);
                                    cx.notify();
                                });
                                this.reset_local_editors(window, cx);
                            })),
                    ),
            );
        if self.show_preview {
            if unsupported {
                bar = bar.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(t("当前驱动不支持修改表结构")),
                );
            }
            for sql in sqls {
                bar = bar.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(sql),
                );
            }
        }
        bar.into_any_element()
    }
}

impl StructureView {
    fn on_cancel_form(
        &mut self,
        _: &StructureCancelForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing || self.show_index_form || self.show_fk_form {
            self.reset_local_editors(window, cx);
        }
    }

    fn on_delete_selected(
        &mut self,
        _: &StructureDeleteSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.read(cx).is_structure_read_only(self.tab) {
            return;
        }
        if self.editing || self.show_index_form || self.show_fk_form {
            return;
        }
        match self.section {
            Section::Columns => {
                if let Some(row) = self.selected {
                    let tab = self.tab;
                    self.state.update(cx, |state, cx| {
                        state.structure_remove_column(tab, row);
                        cx.notify();
                    });
                    self.selected = None;
                    cx.notify();
                }
            }
            Section::Indexes => self.delete_selected_index(window, cx),
            Section::ForeignKeys => self.delete_selected_fk(window, cx),
            Section::Ddl => {}
        }
    }

    fn drain_menu_signals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.column_edit_from_menu.take() {
            self.selected = Some(row);
            self.edit_request = Some(Some(row));
        }
        if let Some(row) = self.index_edit_from_menu.take() {
            self.selected_index = Some(row);
            self.index_edit_request = true;
        }
        if let Some(name) = self.index_delete_from_menu.take() {
            let tab = self.tab;
            self.state.update(cx, |state, cx| {
                state.structure_remove_index(tab, &name);
                cx.notify();
            });
            if self.index_open_name.as_deref() == Some(name.as_str()) {
                self.close_index_form(window, cx);
            }
            self.selected_index = None;
        }
        if let Some(row) = self.fk_edit_from_menu.take() {
            self.selected_fk = Some(row);
            self.fk_edit_request = true;
        }
        if let Some(name) = self.fk_delete_from_menu.take() {
            let tab = self.tab;
            self.state.update(cx, |state, cx| {
                state.structure_remove_fk(tab, &name);
                cx.notify();
            });
            if self.fk_open_name.as_deref() == Some(name.as_str()) {
                self.close_fk_form(window, cx);
            }
            self.selected_fk = None;
        }
        if self.index_edit_request {
            self.index_edit_request = false;
            self.edit_selected_index(window, cx);
        }
        if self.fk_edit_request {
            self.fk_edit_request = false;
            self.edit_selected_fk(window, cx);
        }
    }
}

impl Render for StructureView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drain_menu_signals(window, cx);
        self.tick_edit(window, cx);
        self.apply_pending_select_sync(window, cx);
        self.sync(cx);
        self.sync_ddl(window, cx);
        // 先拷贝主题 token，后续渲染函数还要可变借用 cx
        let (background, muted_foreground) = {
            let theme = cx.theme();
            (theme.background, theme.muted_foreground)
        };
        let status = self
            .state
            .read(cx)
            .tab(self.tab)
            .map(|tab| tab.status.clone())
            .unwrap_or_default();
        let section = self.section_bar(cx).into_any_element();
        let content = match self.section {
            Section::Ddl => self.render_ddl(cx).into_any_element(),
            Section::Columns => self.render_columns(cx).into_any_element(),
            Section::Indexes => self.render_indexes(window, cx).into_any_element(),
            Section::ForeignKeys => self.render_foreign_keys(window, cx).into_any_element(),
        };
        div()
            .v_flex()
            .size_full()
            .bg(background)
            .key_context(actions::STRUCTURE_CONTEXT)
            .on_action(cx.listener(Self::on_cancel_form))
            .on_action(cx.listener(Self::on_delete_selected))
            .child(section)
            .child(content)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(muted_foreground)
                    .truncate()
                    .child(status),
            )
            .child(self.render_pending(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MetaPending, assign_create_pendings, has_duplicate_column, merge_fk_rows, merge_index_rows,
    };
    use thinsql_core::model::{FkOp, ForeignKeyMeta, IndexColumn, IndexKind, IndexMeta, IndexOp};

    #[test]
    fn index_columns_allow_empty_and_distinct_selection() {
        assert!(!has_duplicate_column(&[]));
        assert!(!has_duplicate_column(&["id".into(), "status".into()]));
    }

    #[test]
    fn index_columns_reject_repeated_selection() {
        assert!(!has_duplicate_column(&["id".into()]));
        assert!(has_duplicate_column(&["id".into(), "id".into()]));
        assert!(has_duplicate_column(&[
            "id".into(),
            "status".into(),
            "id".into()
        ]));
    }

    #[test]
    fn assign_create_pendings_consumes_replace_slots() {
        assert_eq!(
            assign_create_pendings(1, 2),
            vec![MetaPending::Modified, MetaPending::Added]
        );
        assert_eq!(
            assign_create_pendings(0, 1),
            vec![MetaPending::Added]
        );
    }

    #[test]
    fn merge_index_rows_marks_update_as_modified() {
        let loaded = vec![IndexMeta {
            name: "idx_a".into(),
            columns: vec![IndexColumn::new("id")],
            kind: IndexKind::Index,
            method: None,
            comment: None,
        }];
        let ops = vec![
            IndexOp::Drop {
                name: "idx_a".into(),
            },
            IndexOp::Create {
                name: "idx_b".into(),
                columns: vec![IndexColumn::new("id")],
                kind: IndexKind::Unique,
                method: Some("BTREE".into()),
                comment: Some("note".into()),
            },
        ];
        let rows = merge_index_rows(&loaded, &ops);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.name, "idx_b");
        assert_eq!(rows[0].0.kind, IndexKind::Unique);
        assert_eq!(rows[0].0.method.as_deref(), Some("BTREE"));
        assert_eq!(rows[0].1, MetaPending::Modified);
    }

    #[test]
    fn merge_fk_rows_marks_pure_create_as_added() {
        let loaded = vec![ForeignKeyMeta {
            name: "fk_old".into(),
            columns: vec!["a".into()],
            ref_table: "t".into(),
            ref_columns: vec!["id".into()],
        }];
        let ops = vec![FkOp::Create {
            name: "fk_new".into(),
            columns: vec!["a".into()],
            ref_table: "t".into(),
            ref_columns: vec!["id".into()],
        }];
        let rows = merge_fk_rows(&loaded, &ops);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].1, MetaPending::Added);
    }
}
