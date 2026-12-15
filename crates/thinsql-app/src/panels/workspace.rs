//! 主工作区：标签条 + 每个标签独立的编辑器与结果视图。
//!
//! 编辑器与结果视图依赖 `Window`，只能由这一层持有；`AppState` 只保存
//! 标签元数据与数据。标签的创建与关闭都必须经过本面板，保证 UI 实体与
//! 状态层的标签一一对应，关闭时订阅随之释放。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui_kit::base::StyledExt;
use gpui_kit::component::Selectable;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::{Icon, IconName, Sizable as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::base::Disableable;
use gpui_kit::*;
use thinsql_core::model::TableRef;

use crate::actions::{
    self, CancelQuery, ExplainAnalyze, FormatSql, RunAllQueries, RunQuery, SaveQuery,
};
use crate::i18n::{t, tr};
use crate::ui_icons::{named_icon, schema_icon};
use crate::panels::editor::{create_editor, create_sql_viewer, full_sql, set_editor_sql, sql_to_run};
use crate::panels::results::ResultsView;
use crate::panels::save_query_dialog::{
    open_insert_snippet_dialog, open_save_query_dialog, open_save_snippet_dialog,
};
use crate::panels::structure::StructureView;
use crate::state::{
    AppState, ConnStatus, EditorLayout, ObjectPane, SQL_OPEN_MAX_BYTES, TabId,
};

struct TabView {
    /// 表数据标签不显示 SQL 编辑器，编辑器实体一并省去；
    /// 查询标签持有编辑器，Ctrl+Enter 执行依赖它。
    editor: Option<Entity<EditorState>>,
    results: Entity<ResultsView>,
    /// 结构编辑标签专用的面板，与编辑器/结果视图互斥
    structure: Option<Entity<StructureView>>,
    /// 对象标签顶层 DDL 页的只读高亮查看器。
    ddl_editor: Option<Entity<EditorState>>,
    /// 已写入 ddl_editor 的文本，避免每帧 set_value。
    ddl_synced: String,
    /// Ctrl+Enter 的订阅必须随标签一起释放，否则关掉的标签仍会响应回车。
    /// 仅查询标签存在（订阅挂在编辑器事件上）。
    _enter: Option<Subscription>,
}

pub struct WorkspacePanel {
    state: Entity<AppState>,
    views: HashMap<TabId, TabView>,
    _sub: Subscription,
}

impl WorkspacePanel {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // observe 同时覆盖 cx.emit(StateEvent) 与 UI 侧 cx.notify()，
        // 否则本地操作（增删标签、切换连接）不会触发视图对账。
        let sub = cx.observe(&state, |this, _state, cx| {
            this.prune_views(cx);
            cx.notify();
        });

        let mut this = Self {
            state,
            views: HashMap::new(),
            _sub: sub,
        };
        let existing: Vec<(TabId, String)> = this
            .state
            .read(cx)
            .tabs
            .iter()
            .map(|tab| (tab.id, tab.initial_sql.clone()))
            .collect();
        for (id, sql) in existing {
            this.ensure_view(id, &sql, window, cx);
        }
        if let Some(active) = this.state.read(cx).active_tab_id() {
            this.focus_tab(active, window, cx);
        }
        this
    }

    fn apply_pending_editor_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tab_id, sql)) = self.state.update(cx, |s, _| s.take_pending_editor_sql()) else {
            return;
        };
        let Some(editor) = self.views.get(&tab_id).and_then(|v| v.editor.clone()) else {
            return;
        };
        set_editor_sql(&editor, &sql, window, cx);
    }

    fn ensure_view(&mut self, id: TabId, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.views.contains_key(&id) {
            self.ensure_object_structure(id, window, cx);
            return;
        }
        let state = self.state.clone();
        let results = cx.new(|cx| ResultsView::new(state.clone(), id, window, cx));
        let is_object = self
            .state
            .read(cx)
            .tab(id)
            .is_some_and(|tab| tab.is_object_tab());
        let structure = is_object
            .then(|| cx.new(|cx| StructureView::new(state.clone(), id, window, cx)));
        let ddl_editor = is_object.then(|| create_sql_viewer("", window, cx));

        // 对象标签整区专属面板；编辑器只在查询标签创建
        let (editor, enter) = if is_object {
            (None, None)
        } else {
            let editor = create_editor(sql, &state, id, window, cx);
            let enter = cx.subscribe(&editor, move |this, editor, event: &InputEvent, cx| {
                if let InputEvent::PressEnter {
                    secondary: true, ..
                } = event
                {
                    let sql = sql_to_run(&editor, cx);
                    this.state.update(cx, |state, cx| {
                        state.execute(id, sql);
                        cx.notify();
                    });
                }
            });
            (Some(editor), Some(enter))
        };

        self.views.insert(
            id,
            TabView {
                editor,
                results,
                structure,
                ddl_editor,
                ddl_synced: String::new(),
                _enter: enter,
            },
        );
    }

    fn ensure_object_structure(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_object = self
            .state
            .read(cx)
            .tab(id)
            .is_some_and(|tab| tab.is_object_tab());
        if !is_object {
            return;
        }
        let Some(view) = self.views.get_mut(&id) else {
            return;
        };
        if view.structure.is_none() {
            let state = self.state.clone();
            view.structure = Some(cx.new(|cx| StructureView::new(state, id, window, cx)));
        }
        if view.ddl_editor.is_none() {
            view.ddl_editor = Some(create_sql_viewer("", window, cx));
            view.ddl_synced.clear();
        }
    }

    fn sync_ddl_editor(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let ddl = self
            .state
            .read(cx)
            .tab(id)
            .map(|tab| tab.structure_ddl.clone())
            .unwrap_or_default();
        let Some(view) = self.views.get_mut(&id) else {
            return;
        };
        let Some(editor) = view.ddl_editor.as_ref() else {
            return;
        };
        if ddl == view.ddl_synced {
            return;
        }
        view.ddl_synced = ddl.clone();
        set_editor_sql(editor, &ddl, window, cx);
    }

    /// 状态层删除标签后（例如删除连接），把对应的 UI 实体一并释放。
    fn prune_views(&mut self, cx: &mut Context<Self>) {
        let ids: HashSet<TabId> = self.state.read(cx).tabs.iter().map(|t| t.id).collect();
        self.views.retain(|id, _| ids.contains(id));
    }

    fn focus_tab(&self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.views.get(&id)
            && let Some(editor) = &view.editor
        {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    pub fn open_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.state.update(cx, |state, cx| {
            let id = state.new_query_tab();
            cx.notify();
            id
        });
        let sql = self
            .state
            .read(cx)
            .tab(id)
            .map(|tab| tab.initial_sql.clone())
            .unwrap_or_default();
        self.ensure_view(id, &sql, window, cx);
        self.focus_tab(id, window, cx);
    }

    pub fn open_query_tab_on(
        &mut self,
        conn_id: String,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.state.update(cx, |state, cx| {
            let id = state.new_query_tab_on(Some(conn_id), schema, String::new());
            cx.notify();
            id
        });
        self.ensure_view(id, "", window, cx);
        self.focus_tab(id, window, cx);
    }

    /// 打开带预填 SQL 的查询标签；`execute` 为 true 时立即执行。
    pub fn open_prepared_sql_tab(
        &mut self,
        conn_id: String,
        schema: Option<String>,
        sql: String,
        title: Option<String>,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql_for_view = sql.clone();
        let id = self.state.update(cx, |state, cx| {
            let id = if let Some(title) = title {
                state.new_query_tab_on_titled(Some(conn_id), schema, sql.clone(), Some(title))
            } else {
                state.new_query_tab_on(Some(conn_id), schema, sql.clone())
            };
            if execute && !sql.trim().is_empty() {
                state.execute(id, sql);
            }
            cx.notify();
            id
        });
        self.ensure_view(id, &sql_for_view, window, cx);
        self.focus_tab(id, window, cx);
    }

    /// 点结构树里的表：开标签、填预览 SQL、立即执行。
    pub fn open_table_tab(
        &mut self,
        conn_id: &str,
        table: TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.state.update(cx, |state, cx| {
            let id = state.open_table_tab(conn_id, table);
            cx.notify();
            id
        });
        let sql = self
            .state
            .read(cx)
            .tab(id)
            .map(|tab| tab.initial_sql.clone())
            .unwrap_or_default();
        self.ensure_view(id, &sql, window, cx);
        self.focus_tab(id, window, cx);
    }

    /// 表数据标签：选 CSV → 生成 INSERT 预览标签（不自动执行）。
    pub fn import_csv_for_table(
        &mut self,
        conn_id: String,
        table: TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (read_only, driver, schema) = {
            let state = self.state.read(cx);
            let entry = state.entry(&conn_id);
            (
                entry.map(|e| e.cfg.read_only).unwrap_or(true),
                entry
                    .map(|e| e.cfg.kind)
                    .unwrap_or(thinsql_core::model::DriverKind::MySql),
                table
                    .schema
                    .clone()
                    .or_else(|| entry.and_then(|e| e.cfg.database.clone())),
            )
        };
        if read_only {
            self.state.update(cx, |state, cx| {
                state.status = t("当前连接是只读模式，请先关闭只读再编辑").into();
                cx.notify();
            });
            return;
        }
        let path_rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t("选择 CSV 文件…").into()),
        });
        let state = self.state.clone();
        let workspace = cx.entity().clone();
        let handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            let path = match path_rx.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Ok(None)) => None,
                Ok(Err(err)) => {
                    let _ = state.update(cx, |state, cx| {
                        state.status =
                            tr("选择文件失败：{error}", &[("error", &err.to_string())]);
                        cx.notify();
                    });
                    None
                }
                Err(_) => None,
            };
            let Some(path) = path else {
                return;
            };
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) => {
                    let _ = state.update(cx, |state, cx| {
                        state.status =
                            tr("读取 CSV 失败：{error}", &[("error", &err.to_string())]);
                        cx.notify();
                    });
                    return;
                }
            };
            let (headers, rows) = match thinsql_core::export::parse_csv(&text) {
                Ok(v) => v,
                Err(err) => {
                    let _ = state.update(cx, |state, cx| {
                        state.status = err;
                        cx.notify();
                    });
                    return;
                }
            };
            let q = driver.identifier_quote();
            let quote = |name: &str| format!("{q}{}{q}", name.replace(q, &format!("{q}{q}")));
            let target = match &table.schema {
                Some(s) => format!("{}.{}", quote(s), quote(&table.name)),
                None => quote(&table.name),
            };
            let quoted_headers: Vec<String> = headers.iter().map(|h| quote(h.trim())).collect();
            let escape = match driver {
                thinsql_core::model::DriverKind::MySql => {
                    thinsql_core::provider::EscapeStyle::Backslash
                }
                _ => thinsql_core::provider::EscapeStyle::Standard,
            };
            let sql = thinsql_core::export::csv_to_insert(
                &target,
                &quoted_headers,
                &rows,
                escape,
                5_000,
            );
            if sql.trim().is_empty() {
                let _ = state.update(cx, |state, cx| {
                    state.status = t("CSV 为空或无法解析").into();
                    cx.notify();
                });
                return;
            }
            let title = tr("CSV 导入：{name}", &[("name", &table.name)]);
            let _ = handle.update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.open_prepared_sql_tab(
                        conn_id.clone(),
                        schema,
                        sql,
                        Some(title),
                        false,
                        window,
                        cx,
                    );
                });
            });
            let _ = state.update(cx, |state, cx| {
                state.status = t("已生成 CSV 导入 SQL（请审阅后执行）").into();
                cx.notify();
            });
        })
        .detach();
    }

    /// 历史 / 任意 SQL：开查询标签并填入正文。
    pub fn open_sql_tab(
        &mut self,
        sql: String,
        conn_id: Option<String>,
        schema: Option<String>,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.state.update(cx, |state, cx| {
            let id = state.open_sql_in_query_tab(sql.clone(), conn_id, schema, title);
            cx.notify();
            id
        });
        self.ensure_view(id, &sql, window, cx);
        self.focus_tab(id, window, cx);
    }

    pub fn open_saved_query(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.state.update(cx, |state, cx| {
            let result = state.open_saved_query(id);
            cx.notify();
            result
        });
        match result {
            Ok(tab_id) => {
                let sql = self
                    .state
                    .read(cx)
                    .tab(tab_id)
                    .map(|t| t.initial_sql.clone())
                    .unwrap_or_default();
                self.ensure_view(tab_id, &sql, window, cx);
                self.focus_tab(tab_id, window, cx);
            }
            Err(msg) => {
                self.state.update(cx, |state, cx| {
                    state.status = msg;
                    cx.notify();
                });
            }
        }
    }

    /// 表数据 → 查询标签：重建带编辑器的视图。
    pub fn convert_table_to_query(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = self.state.update(cx, |state, cx| {
            let sql = state.convert_table_tab_to_query(tab_id);
            cx.notify();
            sql
        });
        let Some(sql) = sql else {
            return;
        };
        self.views.remove(&tab_id);
        self.ensure_view(tab_id, &sql, window, cx);
        self.focus_tab(tab_id, window, cx);
    }

    /// 表节点右键"修改表结构"：复用已有结构标签或新建，并置为焦点。
    pub fn open_structure_tab(
        &mut self,
        conn_id: &str,
        table: TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.state.update(cx, |state, cx| {
            let id = state.open_structure_tab(conn_id, table);
            cx.notify();
            id
        });
        self.ensure_view(id, "", window, cx);
        self.focus_tab(id, window, cx);
    }

    /// 导入 SQL：≤20MB 打开到编辑器；更大则确认后后台流式执行。
    /// 拖入 `.sql`：小文件开新标签；超过上限直接拒绝（不后台执行）。
    pub fn open_dropped_sql_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = paths.first() else {
            return;
        };
        let is_sql = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("sql"));
        if !is_sql {
            self.state.update(cx, |state, cx| {
                state.status = t("仅支持拖入 .sql 文件").into();
                cx.notify();
            });
            return;
        }

        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                self.state.update(cx, |state, cx| {
                    state.status =
                        tr("无法读取文件：{error}", &[("error", &err.to_string())]);
                    cx.notify();
                });
                return;
            }
        };
        if let Err(msg) = AppState::reject_oversized_sql_for_editor(meta.len()) {
            self.state.update(cx, |state, cx| {
                state.status = msg.clone();
                cx.notify();
            });
            window.push_notification(Notification::error(msg), cx);
            return;
        }

        let sql = match std::fs::read_to_string(path) {
            Ok(sql) => sql,
            Err(err) => {
                self.state.update(cx, |state, cx| {
                    state.status =
                        tr("读取 SQL 失败：{error}", &[("error", &err.to_string())]);
                    cx.notify();
                });
                return;
            }
        };

        let (conn_id, schema) = {
            let state = self.state.read(cx);
            let tab = state.active_tab_id().and_then(|id| state.tab(id));
            (
                tab.and_then(|t| t.conn_id.clone())
                    .or_else(|| state.current.clone()),
                tab.and_then(|t| t.schema.clone()),
            )
        };

        let id = self.state.update(cx, |state, cx| {
            let id = state.open_sql_file_in_new_tab(path, sql.clone(), conn_id, schema);
            cx.notify();
            id
        });
        self.ensure_view(id, &sql, window, cx);
        self.focus_tab(id, window, cx);
    }

    pub fn import_sql(
        &mut self,
        conn_id: String,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (read_only, connected) = self.state.read(cx).entry(&conn_id).map_or(
            (false, false),
            |entry| {
                (
                    entry.cfg.read_only,
                    matches!(entry.status, ConnStatus::Connected) && entry.session.is_some(),
                )
            },
        );
        if read_only {
            self.state.update(cx, |state, cx| {
                state.status = t("当前连接是只读模式，无法导入 SQL").into();
                cx.notify();
            });
            return;
        }
        if !connected {
            self.state.update(cx, |state, cx| {
                state.status = t("请先连接后再导入 SQL").into();
                cx.notify();
            });
            return;
        }

        let path_rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t("导入 SQL").into()),
        });
        let state = self.state.clone();
        let workspace = cx.entity().clone();
        let handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            let path = match path_rx.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Ok(None)) => None,
                Ok(Err(err)) => {
                    let _ = state.update(cx, |state, cx| {
                        state.status =
                            tr("选择文件失败：{error}", &[("error", &err.to_string())]);
                        cx.notify();
                    });
                    None
                }
                Err(_) => None,
            };
            let Some(path) = path else {
                return;
            };

            let meta = match std::fs::metadata(&path) {
                Ok(meta) => meta,
                Err(err) => {
                    let _ = state.update(cx, |state, cx| {
                        state.status =
                            tr("无法读取文件：{error}", &[("error", &err.to_string())]);
                        cx.notify();
                    });
                    return;
                }
            };
            let size = meta.len();
            if size <= SQL_OPEN_MAX_BYTES {
                let sql = match std::fs::read_to_string(&path) {
                    Ok(sql) => sql,
                    Err(err) => {
                        let _ = state.update(cx, |state, cx| {
                            state.status = tr(
                                "读取 SQL 失败：{error}",
                                &[("error", &err.to_string())],
                            );
                            cx.notify();
                        });
                        return;
                    }
                };
                let _ = handle.update(cx, |_, window, cx| {
                    let id = state.update(cx, |state, cx| {
                        let outcome =
                            state.open_sql_script_tab(&conn_id, schema.clone(), &path, sql.clone());
                        cx.notify();
                        outcome
                    });
                    match id {
                        Ok(id) => {
                            workspace.update(cx, |ws, cx| {
                                ws.ensure_view(id, &sql, window, cx);
                                ws.focus_tab(id, window, cx);
                            });
                        }
                        Err(err) => {
                            state.update(cx, |state, cx| {
                                state.status = err;
                                cx.notify();
                            });
                        }
                    }
                });
                return;
            }

            let size_label = format!("{:.1} MB", size as f64 / (1024.0 * 1024.0));
            let path_for_dialog = path.clone();
            let _ = handle.update(cx, |_, window, cx| {
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let state = state.clone();
                    let workspace = workspace.clone();
                    let conn_id = conn_id.clone();
                    let schema = schema.clone();
                    let path = path_for_dialog.clone();
                    alert
                        .title(t("文件过大，改为后台导入？"))
                        .description(tr(
                            "文件约 {size}，超过编辑器打开上限（20 MB）。确认后将在后台流式执行，不会打开文件内容。",
                            &[("size", &size_label)],
                        ))
                        .confirm()
                        .button_props(
                            DialogButtonProps::default()
                                .ok_text(t("后台导入"))
                                .cancel_text(t("取消")),
                        )
                        .on_ok(move |_, window, app| {
                            let conn_id = conn_id.clone();
                            let schema = schema.clone();
                            let path = path.clone();
                            let state = state.clone();
                            let workspace = workspace.clone();
                            let id = state.update(app, |state, cx| {
                                let outcome =
                                    state.begin_sql_file_import(&conn_id, schema, path);
                                cx.notify();
                                outcome
                            });
                            match id {
                                Ok(id) => {
                                    workspace.update(app, |ws, cx| {
                                        ws.ensure_view(id, "", window, cx);
                                        ws.focus_tab(id, window, cx);
                                    });
                                }
                                Err(err) => {
                                    state.update(app, |state, cx| {
                                        state.status = err;
                                        cx.notify();
                                    });
                                }
                            }
                            true
                        })
                });
            });
        })
        .detach();
    }

    fn activate(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.activate_tab(id);
            cx.notify();
        });
        self.focus_tab(id, window, cx);
    }

    fn close_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.close_tab(id);
            cx.notify();
        });
        self.views.remove(&id);
        if let Some(active) = self.state.read(cx).active_tab_id() {
            self.focus_tab(active, window, cx);
        }
    }

    fn execute_tab(&mut self, id: TabId, all: bool, cx: &mut Context<Self>) {
        if self
            .state
            .read(cx)
            .tab(id)
            .is_some_and(|tab| tab.is_running())
        {
            return;
        }
        let Some(view) = self.views.get(&id) else {
            return;
        };
        let Some(editor) = view.editor.as_ref() else {
            // 表数据标签没有编辑器，执行按钮也不会渲染
            return;
        };
        let sql = if all {
            full_sql(editor, cx)
        } else {
            sql_to_run(editor, cx)
        };
        if sql.trim().is_empty() {
            return;
        }
        self.state.update(cx, |state, cx| {
            if all {
                state.execute_all(id, sql);
            } else {
                state.execute(id, sql);
            }
            cx.notify();
        });
    }

    fn cancel_tab(&mut self, id: TabId, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.cancel(id);
            cx.notify();
        });
    }

    fn active_query_tab(&self, cx: &App) -> Option<TabId> {
        let id = self.state.read(cx).active_tab_id()?;
        let tab = self.state.read(cx).tab(id)?;
        if tab.is_object_tab() {
            None
        } else {
            Some(id)
        }
    }

    fn on_run_query(
        &mut self,
        _: &RunQuery,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.active_query_tab(cx) {
            self.execute_tab(id, false, cx);
        }
    }

    fn on_run_all(
        &mut self,
        _: &RunAllQueries,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.active_query_tab(cx) {
            self.execute_tab(id, true, cx);
        }
    }

    fn on_cancel_query(
        &mut self,
        _: &CancelQuery,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.state.read(cx).active_tab_id() {
            self.cancel_tab(id, cx);
        }
    }

    fn on_save_query(
        &mut self,
        _: &SaveQuery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.active_query_tab(cx) else {
            return;
        };
        let (sql, force_new) = {
            let view = self.views.get(&id);
            let sql = view
                .and_then(|v| v.editor.as_ref())
                .map(|e| full_sql(e, cx))
                .unwrap_or_default();
            let linked = self
                .state
                .read(cx)
                .tab(id)
                .and_then(|t| t.saved_query_id.clone())
                .is_some();
            (sql, !linked)
        };
        open_save_query_dialog(self.state.clone(), id, sql, force_new, window, cx);
    }

    fn on_format_sql(
        &mut self,
        _: &FormatSql,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.active_query_tab(cx) else {
            return;
        };
        let Some(editor) = self.views.get(&id).and_then(|v| v.editor.clone()) else {
            return;
        };
        let raw = full_sql(&editor, cx);
        let formatted = thinsql_core::format_sql(&raw);
        crate::panels::editor::set_editor_sql(&editor, &formatted, window, cx);
    }

    fn on_explain_analyze(
        &mut self,
        _: &ExplainAnalyze,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.active_query_tab(cx) else {
            return;
        };
        self.run_explain(id, true, cx);
    }

    fn run_explain(&mut self, id: TabId, analyze: bool, cx: &mut Context<Self>) {
        let sql = self
            .views
            .get(&id)
            .and_then(|v| v.editor.as_ref())
            .map(|e| sql_to_run(e, cx))
            .unwrap_or_default();
        let driver_kind = self
            .state
            .read(cx)
            .tab(id)
            .and_then(|tab| tab.conn_id.as_deref())
            .and_then(|cid| self.state.read(cx).entry(cid))
            .map(|e| e.cfg.kind)
            .unwrap_or(thinsql_core::model::DriverKind::MySql);
        let explained = AppState::explain_sql(&sql, analyze, driver_kind);
        if explained.is_empty() {
            return;
        }
        self.state.update(cx, |s, cx| {
            s.execute(id, explained);
            cx.notify();
        });
    }

    fn render_tab_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (border, danger, foreground, muted_foreground, muted, primary) = {
            let theme = cx.theme();
            (
                theme.border,
                theme.danger,
                theme.foreground,
                theme.muted_foreground,
                theme.muted,
                theme.primary,
            )
        };
        let chips: Vec<(TabId, String, bool, bool)> = self
            .state
            .read(cx)
            .tabs
            .iter()
            .map(|tab| {
                (
                    tab.id,
                    tab.title.clone(),
                    tab.is_running(),
                    tab.has_failed_statement(),
                )
            })
            .collect();
        let active = self.state.read(cx).active_tab_id();

        let mut strip = div()
            .h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border);

        for (id, title, running, failed) in chips {
            let is_active = Some(id) == active;
            let mut label = div().text_xs().child(title);
            label = if failed {
                label.text_color(danger)
            } else if is_active {
                label.text_color(foreground)
            } else {
                label.text_color(muted_foreground)
            };

            let mut chip = div()
                .id(("tab", id))
                .h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_md()
                .child(label);
            if is_active {
                chip = chip.bg(muted);
            }
            if running {
                chip = chip.child(div().w_1().h_1().rounded_full().bg(primary));
            }
            chip = chip.child(
                div()
                    .id(("close-tab", id))
                    .px_1()
                    .child(
                        Icon::new(IconName::Close)
                            .xsmall()
                            .text_color(muted_foreground),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_tab(id, window, cx);
                    })),
            );
            chip = chip.on_click(cx.listener(move |this, _, window, cx| {
                this.activate(id, window, cx);
            }));
            strip = strip.child(chip);
        }

        strip.child(
            Button::new("new-query-tab")
                .ghost()
                .icon(IconName::Plus)
                .tooltip(t("新建查询"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_query_tab(window, cx);
                })),
        )
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted_foreground = cx.theme().muted_foreground;
        div()
            .v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(muted_foreground)
                    .child(t("还没有打开的标签")),
            )
            .child(
                Button::new("empty-new-query")
                    .icon(IconName::Plus)
                    .label(t("新建查询"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_query_tab(window, cx);
                    })),
            )
    }

    fn render_tab_body(
        &self,
        id: TabId,
        view: &TabView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (border, muted_foreground, warning) = {
            let theme = cx.theme();
            (theme.border, theme.muted_foreground, theme.warning)
        };
        let (
            conn_name,
            schema_label,
            current_schema,
            schemas,
            has_conn,
            read_only,
            status,
            show_results,
            is_running,
            is_object_tab,
            object_pane,
            editor_layout,
            in_transaction,
            ddl_text,
        ) = {
            let state = self.state.read(cx);
            let tab = state.tab(id);
            let conn = tab
                .and_then(|t| t.conn_id.as_deref())
                .and_then(|c| state.entry(c));
            let is_running = tab.is_some_and(|t| t.is_running());
            let show_results = tab.is_some_and(|t| {
                t.result.is_some()
                    || t.is_running()
                    || !t.statements.is_empty()
                    || !t.pending_changes.is_empty()
            });
            let schemas = conn.map(|c| c.schemas.clone()).unwrap_or_default();
            let current_schema = tab
                .and_then(|t| t.schema.clone())
                .or_else(|| conn.and_then(|c| c.cfg.database.clone()));
            (
                conn.map(|c| c.cfg.name.clone())
                    .unwrap_or_else(|| t("未选择连接").into()),
                current_schema
                    .clone()
                    .unwrap_or_else(|| t("未选择库").into()),
                current_schema,
                schemas,
                conn.is_some(),
                conn.map(|c| c.cfg.read_only).unwrap_or(false),
                tab.map(|t| t.status.clone()).unwrap_or_default(),
                show_results,
                is_running,
                tab.is_some_and(|t| t.is_object_tab()),
                tab.map(|t| t.object_pane).unwrap_or_default(),
                tab.map(|t| t.editor_layout).unwrap_or_default(),
                conn.map(|c| c.in_transaction).unwrap_or(false),
                tab.map(|t| t.structure_ddl.clone()).unwrap_or_default(),
            )
        };

        let context_row = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(
                Button::new(("tab-conn", id))
                    .label(conn_name)
                    .dropdown_menu({
                        let state = self.state.clone();
                        move |menu, _, cx| {
                            let conns: Vec<(String, String)> = state
                                .read(cx)
                                .conns
                                .iter()
                                .map(|c| (c.cfg.id.clone(), c.cfg.name.clone()))
                                .collect();
                            let mut menu = menu;
                            if conns.is_empty() {
                                menu = menu.item(PopupMenuItem::new(t("暂无连接")).disabled(true));
                            }
                            for (conn_id, name) in conns {
                                let state = state.clone();
                                menu = menu.item(PopupMenuItem::new(name).on_click(
                                    move |_, _, app| {
                                        let conn_id = conn_id.clone();
                                        state.update(app, |s, cx| {
                                            s.set_tab_connection(id, conn_id);
                                            cx.notify();
                                        });
                                    },
                                ));
                            }
                            menu
                        }
                    }),
            )
            .child(
                Button::new(("tab-schema", id))
                    .icon(named_icon(schema_icon()))
                    .label(schema_label)
                    .tooltip(t("切换数据库"))
                    .disabled(!has_conn || schemas.is_empty())
                    .dropdown_menu({
                        let state = self.state.clone();
                        let schemas = schemas.clone();
                        let current_schema = current_schema.clone();
                        move |menu, _, _cx| {
                            let mut menu = menu;
                            if schemas.is_empty() {
                                menu = menu.item(
                                    PopupMenuItem::new(t("暂无库列表")).disabled(true),
                                );
                            }
                            for schema in schemas.clone() {
                                let state = state.clone();
                                let selected =
                                    current_schema.as_deref() == Some(schema.as_str());
                                menu = menu.item(
                                    PopupMenuItem::new(schema.clone())
                                        .checked(selected)
                                        .on_click(move |_, _, app| {
                                            let schema = schema.clone();
                                            state.update(app, |s, cx| {
                                                s.set_tab_schema(id, schema);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            menu
                        }
                    }),
            )
            .when(read_only, |row| {
                row.child(div().text_xs().text_color(warning).child(t("只读")))
            });

        // 对象工作区：数据 | 结构 | DDL
        if is_object_tab {
            let preview_sql = {
                let state = self.state.read(cx);
                state
                    .tab(id)
                    .and_then(|tab| {
                        tab.last_query
                            .as_ref()
                            .map(|q| q.sql.clone())
                            .or_else(|| Some(tab.initial_sql.clone()))
                    })
                    .unwrap_or_default()
            };
            let preview_one_line = preview_sql.split_whitespace().collect::<Vec<_>>().join(" ");
            let preview_short = if preview_one_line.chars().count() > 80 {
                format!("{}…", preview_one_line.chars().take(80).collect::<String>())
            } else {
                preview_one_line
            };
            let pane_bar = div()
                .h_flex()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(border)
                .child(
                    Button::new(("obj-data", id))
                        .ghost()
                        .selected(object_pane == ObjectPane::Data)
                        .icon(named_icon(gpui_kit::assets::IconName::Table))
                        .label(t("数据"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.set_object_pane(id, ObjectPane::Data);
                                cx.notify();
                            });
                        })),
                )
                .child(
                    Button::new(("obj-struct", id))
                        .ghost()
                        .selected(object_pane == ObjectPane::Structure)
                        .icon(named_icon(gpui_kit::assets::IconName::Braces))
                        .label(t("结构"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.state.update(cx, |s, cx| {
                                s.set_object_pane(id, ObjectPane::Structure);
                                cx.notify();
                            });
                            this.ensure_object_structure(id, window, cx);
                        })),
                )
                .child(
                    Button::new(("obj-ddl", id))
                        .ghost()
                        .selected(object_pane == ObjectPane::Ddl)
                        .icon(named_icon(gpui_kit::assets::IconName::Code))
                        .label("DDL")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.state.update(cx, |s, cx| {
                                s.set_object_pane(id, ObjectPane::Ddl);
                                cx.notify();
                            });
                            this.ensure_object_structure(id, window, cx);
                        })),
                )
                .child(div().flex_1())
                .child(
                    Button::new(("to-query", id))
                        .ghost()
                        .icon(IconName::SquareTerminal)
                        .label(t("转为查询"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.convert_table_to_query(id, window, cx);
                        })),
                );

            let body: AnyElement = match object_pane {
                ObjectPane::Data => div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(border)
                            .text_xs()
                            .text_color(muted_foreground)
                            .truncate()
                            .child(preview_short),
                    )
                    .child(div().flex_1().min_h_0().child(view.results.clone()))
                    .into_any_element(),
                ObjectPane::Structure => div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        view.structure
                            .clone()
                            .map(|structure| structure.into_any_element())
                            .unwrap_or_else(|| div().into_any_element()),
                    )
                    .into_any_element(),
                ObjectPane::Ddl => {
                    let empty = ddl_text.trim().is_empty();
                    div()
                        .v_flex()
                        .flex_1()
                        .min_h_0()
                        .when(empty, |el| {
                            el.p_3().child(
                                div()
                                    .text_xs()
                                    .text_color(muted_foreground)
                                    .child(t("暂无 DDL")),
                            )
                        })
                        .when(!empty, |el| {
                            el.child(match view.ddl_editor.as_ref() {
                                Some(editor) => Editor::new(editor)
                                    .readonly(true)
                                    .bordered(false)
                                    .h(relative(1.))
                                    .into_any_element(),
                                None => div().into_any_element(),
                            })
                        })
                        .into_any_element()
                }
            };

            return div()
                .v_flex()
                .flex_1()
                .min_h_0()
                .child(
                    context_row.child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(muted_foreground)
                            .truncate()
                            .child(status),
                    ),
                )
                .child(pane_bar)
                .child(body);
        }

        let action_bar = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(
                Button::new(("run", id))
                    .primary()
                    .icon(IconName::Play)
                    .label(t("执行"))
                    .loading(is_running)
                    .disabled(is_running)
                    .on_click(cx.listener(move |this, _, _, cx| this.execute_tab(id, false, cx))),
            )
            .child(
                Button::new(("run-all", id))
                    .icon(IconName::Play)
                    .label(t("执行所有"))
                    .disabled(is_running)
                    .on_click(cx.listener(move |this, _, _, cx| this.execute_tab(id, true, cx))),
            )
            .child(
                Button::new(("cancel", id))
                    .icon(IconName::CircleX)
                    .label(t("取消"))
                    .disabled(!is_running)
                    .on_click(cx.listener(move |this, _, _, cx| this.cancel_tab(id, cx))),
            )
            .child(
                Button::new(("save-query", id))
                    .icon(named_icon(gpui_kit::assets::IconName::Save))
                    .label(t("保存"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let (sql, force_new) = {
                            let view = this.views.get(&id);
                            let sql = view
                                .and_then(|v| v.editor.as_ref())
                                .map(|e| full_sql(e, cx))
                                .unwrap_or_default();
                            let linked = this
                                .state
                                .read(cx)
                                .tab(id)
                                .and_then(|t| t.saved_query_id.clone())
                                .is_some();
                            (sql, !linked)
                        };
                        open_save_query_dialog(
                            this.state.clone(),
                            id,
                            sql,
                            force_new,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(("save-query-as", id))
                    .ghost()
                    .icon(named_icon(gpui_kit::assets::IconName::FileDown))
                    .tooltip(t("另存为"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let sql = this
                            .views
                            .get(&id)
                            .and_then(|v| v.editor.as_ref())
                            .map(|e| full_sql(e, cx))
                            .unwrap_or_default();
                        open_save_query_dialog(this.state.clone(), id, sql, true, window, cx);
                    })),
            )
            .child(
                Button::new(("save-snippet", id))
                    .ghost()
                    .icon(named_icon(gpui_kit::assets::IconName::Code))
                    .tooltip(t("保存为片段"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let sql = this
                            .views
                            .get(&id)
                            .and_then(|v| v.editor.as_ref())
                            .map(|e| full_sql(e, cx))
                            .unwrap_or_default();
                        open_save_snippet_dialog(this.state.clone(), sql, window, cx);
                    })),
            )
            .child(
                Button::new(("insert-snippet", id))
                    .ghost()
                    .icon(named_icon(gpui_kit::assets::IconName::ListFilter))
                    .tooltip(t("插入片段"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        open_insert_snippet_dialog(this.state.clone(), id, window, cx);
                    })),
            )
            .child(
                Button::new(("export-sql-file", id))
                    .ghost()
                    .icon(named_icon(gpui_kit::assets::IconName::Download))
                    .tooltip(t("导出到文件…"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let sql = this
                            .views
                            .get(&id)
                            .and_then(|v| v.editor.as_ref())
                            .map(|e| full_sql(e, cx))
                            .unwrap_or_default();
                        this.state.update(cx, |state, cx| {
                            state.export_sql_file(id, sql, cx);
                            cx.notify();
                        });
                    })),
            )
            .child(
                Button::new(("format-sql", id))
                    .ghost()
                    .icon(named_icon(gpui_kit::assets::IconName::Wand))
                    .tooltip(t("格式化"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let Some(editor) = this.views.get(&id).and_then(|v| v.editor.clone()) else {
                            return;
                        };
                        let raw = full_sql(&editor, cx);
                        let formatted = thinsql_core::format_sql(&raw);
                        crate::panels::editor::set_editor_sql(&editor, &formatted, window, cx);
                    })),
            )
            .child(
                Button::new(("layout-toggle", id))
                    .ghost()
                    .icon(if editor_layout == EditorLayout::Horizontal {
                        IconName::PanelBottom
                    } else {
                        IconName::PanelRight
                    })
                    .tooltip(if editor_layout == EditorLayout::Horizontal {
                        t("上下布局")
                    } else {
                        t("左右布局")
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.toggle_editor_layout(id);
                            cx.notify();
                        });
                    })),
            )
            .child(
                Button::new(("explain", id))
                    .ghost()
                    .icon(IconName::Info)
                    .label("EXPLAIN")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_explain(id, false, cx);
                    })),
            )
            .child(
                Button::new(("explain-analyze", id))
                    .ghost()
                    .icon(IconName::Search)
                    .label(t("分析"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_explain(id, true, cx);
                    })),
            )
            .child(
                Button::new(("txn-begin", id))
                    .ghost()
                    .icon(IconName::Play)
                    .label(if in_transaction {
                        t("事务中")
                    } else {
                        "BEGIN"
                    })
                    .disabled(in_transaction || read_only)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.run_transaction_sql(id, "BEGIN");
                            cx.notify();
                        });
                    })),
            )
            .child(
                Button::new(("txn-commit", id))
                    .ghost()
                    .icon(IconName::Check)
                    .label("COMMIT")
                    .disabled(!in_transaction || read_only)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.run_transaction_sql(id, "COMMIT");
                            cx.notify();
                        });
                    })),
            )
            .child(
                Button::new(("txn-rollback", id))
                    .ghost()
                    .icon(IconName::Undo)
                    .label("ROLLBACK")
                    .disabled(!in_transaction || read_only)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.run_transaction_sql(id, "ROLLBACK");
                            cx.notify();
                        });
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(muted_foreground)
                    .child(status),
            );

        // 编辑器填满所在面板；多行 Input 默认 h_auto，必须显式给高度才有内部滚动。
        let editor = match view.editor.as_ref() {
            Some(editor) => div().size_full().child(Editor::new(editor).h(relative(1.))),
            None => div(),
        };

        let body: AnyElement = if show_results {
            // 执行过查询后才出现结果区；可上下/左右切换。
            match editor_layout {
                EditorLayout::Horizontal => h_resizable(("editor-results-h", id))
                    .child(resizable_panel().size(px(480.)).child(editor))
                    .child(resizable_panel().child(view.results.clone()))
                    .into_any_element(),
                EditorLayout::Vertical => v_resizable(("editor-results", id))
                    .child(resizable_panel().size(px(420.)).child(editor))
                    .child(resizable_panel().child(view.results.clone()))
                    .into_any_element(),
            }
        } else {
            div().flex_1().min_h_0().child(editor).into_any_element()
        };

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(context_row)
            .child(action_bar)
            .child(body)
    }
}

impl Render for WorkspacePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending_editor_sql(window, cx);
        let strip = self.render_tab_strip(cx).into_any_element();
        let active = self.state.read(cx).active_tab_id();
        let accept_sql_drop = active
            .and_then(|id| self.state.read(cx).tab(id))
            .is_none_or(|tab| !tab.is_object_tab());
        if let Some(id) = active {
            self.ensure_object_structure(id, window, cx);
            self.sync_ddl_editor(id, window, cx);
        }
        let body = match active.and_then(|id| self.views.get(&id).map(|view| (id, view))) {
            Some((id, view)) => self.render_tab_body(id, view, cx).into_any_element(),
            None => self.render_empty(cx).into_any_element(),
        };
        let (background, foreground) = {
            let theme = cx.theme();
            (theme.background, theme.foreground)
        };

        div()
            .v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .key_context(actions::WORKSPACE_CONTEXT)
            .track_focus(&cx.focus_handle())
            .on_action(cx.listener(Self::on_run_query))
            .on_action(cx.listener(Self::on_run_all))
            .on_action(cx.listener(Self::on_cancel_query))
            .on_action(cx.listener(Self::on_save_query))
            .on_action(cx.listener(Self::on_format_sql))
            .on_action(cx.listener(Self::on_explain_analyze))
            .child(strip)
            .child(
                div()
                    .id("workspace-drop-target")
                    .flex_1()
                    .min_h_0()
                    .v_flex()
                    .when(accept_sql_drop, |el| {
                        el.can_drop(|drag, _, _| drag.is::<ExternalPaths>()).on_drop(
                            cx.listener(|this, paths: &ExternalPaths, window, cx| {
                                this.open_dropped_sql_paths(paths.paths(), window, cx);
                            }),
                        )
                    })
                    .child(body),
            )
    }
}
