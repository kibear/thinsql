//! 左侧单栏：搜索框 + 连接树 + 历史切换。
//!
//! 树点击表节点直接在工作区开标签；连接管理全部走右键菜单，
//! 不再占用独立的右侧面板。

use gpui_kit::base::StyledExt;
use gpui_kit::component::Selectable;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::{Icon, IconName, Sizable as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::tree::{Tree, TreeEvent, TreeItem, TreeState};
use gpui_kit::*;
use thinsql_core::{
    create_table_template, drop_table_sql, object_definition_query, truncate_table_sql,
};

use crate::i18n::{t, tr};
use crate::panels::connection_dialog::{open_connection_dialog, open_delete_connection_dialog};
use crate::panels::tree_model::{NodeRef, build_items, object_node_id, parse_node};
use crate::panels::workspace::WorkspacePanel;
use crate::state::{AppState, ConnStatus, QueryTab};
use crate::ui_icons::{driver_brand_icon, named_icon, object_kind_icon, schema_icon};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarMode {
    Schema,
    Saved,
    Snippets,
    History,
}

pub struct SidebarPanel {
    state: Entity<AppState>,
    workspace: Entity<WorkspacePanel>,
    tree: Entity<TreeState>,
    search: Entity<InputState>,
    mode: SidebarMode,
    _subs: Vec<Subscription>,
}

impl SidebarPanel {
    pub fn new(
        state: Entity<AppState>,
        workspace: Entity<WorkspacePanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx).items(Vec::<TreeItem>::new()));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("搜索连接或表")));

        let sub_tree = cx.subscribe(&tree, |this, _tree, event: &TreeEvent, cx| {
            let (id, expanded) = match event {
                TreeEvent::Expanded(id) => (id.to_string(), true),
                TreeEvent::Collapsed(id) => (id.to_string(), false),
            };
            this.state.update(cx, |state, cx| {
                state.toggle_node(&id, expanded);
                cx.notify();
            });
        });

        let sub_state = cx.observe(&state, |this, _state, cx| {
            this.sync(cx);
            cx.notify();
        });

        let sub_search = cx.subscribe(&search, |this, _search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.sync(cx);
                cx.notify();
            }
        });

        let mut this = Self {
            state,
            workspace,
            tree,
            search,
            mode: SidebarMode::Schema,
            _subs: vec![sub_tree, sub_state, sub_search],
        };
        this.sync(cx);
        this
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let (items, select_id) = {
            let state = self.state.read(cx);
            let query = self.search.read(cx).value().to_string();
            let items = build_items(&state.conns, &state.expanded, &query, &state.favorites);
            // 优先树点击选中；否则回退到活动表标签
            let select_id = state
                .tree_selection
                .clone()
                .or_else(|| state.active().and_then(active_table_node_id));
            (items, select_id)
        };
        self.tree.update(cx, |tree, cx| {
            tree.set_items(items, cx);
            // set_items 会清空选中；按 tree_selection / 活动表恢复
            if let Some(id) = select_id {
                let id: SharedString = id.into();
                if let Some(ix) = tree.index_of(&id) {
                    tree.set_selected_index(Some(ix), cx);
                }
            }
        });
    }

    fn conn_status_color(
        status: &ConnStatus,
        theme: &gpui_kit::component::theme::Theme,
    ) -> gpui_kit::Hsla {
        match status {
            ConnStatus::Connected => theme.success,
            ConnStatus::Connecting => theme.warning,
            ConnStatus::Failed(_) => theme.danger,
            ConnStatus::Idle => theme.muted_foreground,
        }
    }

    fn render_tree(&mut self, _cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let workspace = self.workspace.clone();
        let menu_state = self.state.clone();
        let menu_workspace = self.workspace.clone();

        Tree::new(&self.tree, move |_ix, entry, _selected, _window, cx| {
            let id = entry.item().id.to_string();
            let node = parse_node(&id);
            let workspace = workspace.clone();
            let theme = cx.theme();
            let app = state.read(cx);
            let conn_entry = match &node {
                Some(NodeRef::Conn(conn_id)) => app.entry(conn_id),
                _ => None,
            };
            let conn_status = conn_entry.map(|entry| entry.status.clone());
            let (active_conn, active_schema) = active_schema_marker(app.active());

            let favorited = match &node {
                Some(NodeRef::Conn(conn_id)) => app.favorites.contains_connection(conn_id),
                Some(NodeRef::Object {
                    conn,
                    schema,
                    kind,
                    name,
                }) if kind.is_relation() => {
                    let table = thinsql_core::model::TableRef::new(
                        Some(schema.clone()),
                        name.clone(),
                    );
                    app.favorites.contains_table(conn, &table)
                }
                _ => false,
            };

            let mut label = div().text_sm().child(entry.item().label.clone());
            if !matches!(node, Some(NodeRef::Conn(_))) {
                label = label.text_color(theme.muted_foreground);
            }

            // 树只提供扁平行，缩进与展开指示由渲染方负责
            let chevron_el = if entry.is_folder() {
                let name = if entry.is_expanded() {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                Icon::new(name)
                    .small()
                    .text_color(theme.muted_foreground)
                    .into_any_element()
            } else {
                div().w_3().into_any_element()
            };

            let type_icon = match &node {
                Some(NodeRef::Conn(_)) => conn_entry
                    .map(|e| {
                        if e.cfg.agent_id.is_some() {
                            // Agent 不用内置库品牌标，避免误显示成 PostgreSQL 等
                            named_icon(gpui_kit::assets::IconName::Code).into_any_element()
                        } else {
                            driver_brand_icon(e.cfg.kind).into_any_element()
                        }
                    })
                    .unwrap_or_else(|| div().w(px(14.)).into_any_element()),
                Some(NodeRef::Schema { .. }) => {
                    named_icon(schema_icon()).into_any_element()
                }
                Some(NodeRef::Kind { kind, .. }) | Some(NodeRef::Object { kind, .. }) => {
                    named_icon(object_kind_icon(*kind)).into_any_element()
                }
                None => div().w(px(14.)).into_any_element(),
            };

            let conn_color_dot = conn_entry.and_then(|e| e.cfg.color.as_deref()).and_then(
                |hex| {
                    let s = hex.trim().trim_start_matches('#');
                    u32::from_str_radix(s, 16).ok().map(|v| {
                        div()
                            .w_2()
                            .h_2()
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(rgb(v))
                            .into_any_element()
                    })
                },
            );

            let mut row = div()
                .h_flex()
                .items_center()
                .gap_1()
                .pl(px(12. * entry.depth() as f32))
                .child(div().w_3().flex_shrink_0().child(chevron_el))
                .child(
                    div()
                        .w(px(14.))
                        .h(px(14.))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .child(type_icon),
                );
            if let Some(dot) = conn_color_dot {
                row = row.child(dot);
            }
            if favorited {
                row = row.child(
                    Icon::new(IconName::Star)
                        .xsmall()
                        .text_color(theme.warning),
                );
            }
            if let Some(status) = conn_status {
                let color = Self::conn_status_color(&status, theme);
                row = row
                    .child(div().w_2().h_2().rounded_full().flex_shrink_0().bg(color))
                    .child(label);
            } else if matches!(
                &node,
                Some(NodeRef::Schema { conn, schema })
                    if active_conn.as_deref() == Some(conn.as_str())
                        && active_schema.as_deref() == Some(schema.as_str())
            ) {
                // 当前库：与已连接相同的绿色点
                row = row
                    .child(
                        div()
                            .w_2()
                            .h_2()
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(theme.success),
                    )
                    .child(label);
            } else {
                row = row.child(label);
            }

            let mut item = ListItem::new(format!("sidebar-node-{id}"));
            item = item.child(row);

            let state_click = state.clone();
            item.on_click(move |_, window, app| {
                let clicked = id.clone();
                state_click.update(app, |s, cx| {
                    s.set_tree_selection(Some(clicked));
                    cx.notify();
                });
                match node.clone() {
                    Some(NodeRef::Conn(conn_id)) => {
                        // 未连接时单击即连，减少「只能右键连接」的隐蔽感
                        let idle = state_click.read(app).entry(&conn_id).is_some_and(|e| {
                            matches!(e.status, ConnStatus::Idle | ConnStatus::Failed(_))
                        });
                        if idle {
                            state_click.update(app, |s, cx| {
                                s.connect(&conn_id);
                                cx.notify();
                            });
                        }
                    }
                    Some(NodeRef::Object {
                        conn,
                        schema,
                        kind,
                        name,
                    }) if kind.is_relation() => {
                        let table = thinsql_core::model::TableRef::new(Some(schema), name);
                        workspace.update(app, |ws, cx| {
                            ws.open_table_tab(&conn, table, window, cx);
                        });
                    }
                    _ => {}
                }
            })
        })
        .context_menu(move |_ix, entry, menu, window, cx| {
            let id = entry.item().id.to_string();
            let Some(node) = parse_node(&id) else {
                return menu;
            };
            build_context_menu(
                node,
                menu,
                menu_state.clone(),
                menu_workspace.clone(),
                window,
                cx,
            )
        })
    }

    fn render_history(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let history = self
            .state
            .read(cx)
            .history
            .recent(200)
            .cloned()
            .collect::<Vec<_>>();

        let mut list = div().id("history-list").v_flex().gap_0p5().px_2().py_1();

        if history.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t("还没有执行过查询")),
            );
        }

        for (ix, entry) in history.into_iter().enumerate() {
            let one_line = entry.sql.split_whitespace().collect::<Vec<_>>().join(" ");
            let preview = if one_line.chars().count() > 60 {
                format!("{}…", one_line.chars().take(60).collect::<String>())
            } else {
                one_line
            };
            let meta = if entry.failed {
                t("失败").to_string()
            } else {
                tr(
                    "{n} 行 · {ms}ms",
                    &[("n", &entry.row_count.to_string()), ("ms", &entry.elapsed_ms.to_string())],
                )
            };
            let sql = entry.sql.clone();
            let conn_id = entry.connection_id.clone();
            let workspace = self.workspace.clone();
            let sql_copy = sql.clone();

            list = list.child(
                div()
                    .id(("history-entry", ix))
                    .v_flex()
                    .gap_0p5()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(|style| style.bg(theme.muted))
                    .child(div().text_xs().child(preview))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(meta),
                    )
                    .on_click(move |_, window, app| {
                        workspace.update(app, |ws, cx| {
                            ws.open_sql_tab(sql.clone(), conn_id.clone(), None, None, window, cx);
                        });
                    })
                    .on_mouse_down(MouseButton::Right, move |_, _, app| {
                        app.write_to_clipboard(ClipboardItem::new_string(sql_copy.clone()));
                    }),
            );
        }

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t("点击打开；右键复制 SQL")),
            )
            .child(
                div()
                    .id("history-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    fn render_saved(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let query = self.search.read(cx).value().to_ascii_lowercase();
        let entries: Vec<_> = self
            .state
            .read(cx)
            .saved_queries
            .recent()
            .filter(|e| query.is_empty() || e.name.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect();

        let mut list = div().id("saved-list").v_flex().gap_0p5().px_2().py_1();
        if entries.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t("还没有保存的查询")),
            );
        }

        for (ix, entry) in entries.into_iter().enumerate() {
            let id = entry.id.clone();
            let name = entry.name.clone();
            let conn_label = entry
                .connection_id
                .as_deref()
                .and_then(|cid| self.state.read(cx).entry(cid))
                .map(|e| e.cfg.name.clone())
                .unwrap_or_else(|| t("未绑定连接").into());
            let workspace = self.workspace.clone();
            let menu_state = self.state.clone();
            let menu_id = id.clone();
            let menu_name = name.clone();

            list = list.child(
                div()
                    .id(("saved-entry", ix))
                    .v_flex()
                    .gap_0p5()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(|style| style.bg(theme.muted))
                    .child(div().text_sm().child(name))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(conn_label),
                    )
                    .on_click(move |_, window, app| {
                        let id = id.clone();
                        workspace.update(app, |ws, cx| {
                            ws.open_saved_query(&id, window, cx);
                        });
                    })
                    .context_menu(move |menu, _, _| {
                        let rename_state = menu_state.clone();
                        let delete_state = menu_state.clone();
                        let rename_id = menu_id.clone();
                        let delete_id = menu_id.clone();
                        let delete_name = menu_name.clone();
                        menu.item(PopupMenuItem::new(t("重命名")).on_click(
                            move |_, window, app| {
                                crate::panels::save_query_dialog::open_rename_saved_query_dialog(
                                    rename_state.clone(),
                                    rename_id.clone(),
                                    window,
                                    app,
                                );
                            },
                        ))
                        .item(PopupMenuItem::new(t("删除")).on_click(
                            move |_, window, app| {
                                open_delete_saved_query_dialog(
                                    delete_state.clone(),
                                    delete_id.clone(),
                                    delete_name.clone(),
                                    window,
                                    app,
                                );
                            },
                        ))
                    }),
            );
        }

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t("点击打开已保存的查询")),
            )
            .child(
                div()
                    .id("saved-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    fn render_snippets(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let query = self.search.read(cx).value().to_ascii_lowercase();
        let entries: Vec<_> = self
            .state
            .read(cx)
            .snippets
            .entries
            .iter()
            .filter(|e| query.is_empty() || e.name.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect();

        let mut list = div().id("snippet-list").v_flex().gap_0p5().px_2().py_1();
        if entries.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t("还没有 SQL 片段")),
            );
        }
        for (ix, entry) in entries.into_iter().enumerate() {
            let id = entry.id.clone();
            let name = entry.name.clone();
            let menu_state = self.state.clone();
            let menu_id = id.clone();
            list = list.child(
                div()
                    .id(("snippet-entry", ix))
                    .v_flex()
                    .gap_0p5()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(|style| style.bg(theme.muted))
                    .child(div().text_sm().child(name))
                    .on_click({
                        let state = self.state.clone();
                        let id = id.clone();
                        move |_, _, app| {
                            state.update(app, |s, cx| {
                                if let Some(tab) = s.active_tab {
                                    s.insert_snippet_into_tab(tab, &id);
                                }
                                cx.notify();
                            });
                        }
                    })
                    .context_menu(move |menu, _, _| {
                        let delete_state = menu_state.clone();
                        let delete_id = menu_id.clone();
                        menu.item(PopupMenuItem::new(t("删除")).on_click(move |_, _, app| {
                            delete_state.update(app, |s, cx| {
                                s.remove_snippet(&delete_id);
                                cx.notify();
                            });
                        }))
                    }),
            );
        }
        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t("点击插入到当前查询标签")),
            )
            .child(
                div()
                    .id("snippet-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }
}

impl Render for SidebarPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode_switch = div()
            .h_flex()
            .gap_1()
            .child(
                Button::new("mode-schema")
                    .ghost()
                    .selected(self.mode == SidebarMode::Schema)
                    .icon(IconName::Folder)
                    .label(t("结构"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mode = SidebarMode::Schema;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("mode-saved")
                    .ghost()
                    .selected(self.mode == SidebarMode::Saved)
                    .icon(IconName::FileText)
                    .label(t("查询"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mode = SidebarMode::Saved;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("mode-snippets")
                    .ghost()
                    .selected(self.mode == SidebarMode::Snippets)
                    .icon(named_icon(gpui_kit::assets::IconName::Code))
                    .label(t("片段"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mode = SidebarMode::Snippets;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("mode-history")
                    .ghost()
                    .selected(self.mode == SidebarMode::History)
                    .icon(named_icon(gpui_kit::assets::IconName::Clock))
                    .label(t("历史"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mode = SidebarMode::History;
                        cx.notify();
                    })),
            );

        let content = match self.mode {
            SidebarMode::Schema => div()
                .flex_1()
                .min_h_0()
                .child(self.render_tree(cx))
                .into_any_element(),
            SidebarMode::Saved => self.render_saved(cx).into_any_element(),
            SidebarMode::Snippets => self.render_snippets(cx).into_any_element(),
            SidebarMode::History => self.render_history(cx).into_any_element(),
        };
        let (background, foreground, border) = {
            let theme = cx.theme();
            (theme.background, theme.foreground, theme.border)
        };

        div()
            .v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .px_2()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Input::new(&self.search)
                            .prefix(Icon::new(IconName::Search).small()),
                    )
                    .child(mode_switch),
            )
            .child(content)
    }
}


/// 活动标签对应的表节点 id（数据表或结构表）。
fn active_table_node_id(tab: &QueryTab) -> Option<String> {
    let conn = tab.conn_id.as_deref()?;
    let table = tab.table.as_ref().or(tab.structure.as_ref())?;
    let schema = table.schema.as_deref().unwrap_or_default();
    Some(object_node_id(
        conn,
        schema,
        thinsql_core::model::ObjectKind::Table,
        &table.name,
    ))
}

/// 活动标签的当前库：(conn_id, schema)。
fn active_schema_marker(tab: Option<&QueryTab>) -> (Option<String>, Option<String>) {
    let Some(tab) = tab else {
        return (None, None);
    };
    let schema = tab
        .table
        .as_ref()
        .and_then(|t| t.schema.clone())
        .or_else(|| tab.structure.as_ref().and_then(|t| t.schema.clone()))
        .or_else(|| tab.schema.clone());
    (tab.conn_id.clone(), schema)
}

/// 连接树右键菜单：按节点类型给出不同命令。
fn build_context_menu(
    node: NodeRef,
    mut menu: PopupMenu,
    state: Entity<AppState>,
    workspace: Entity<WorkspacePanel>,
    _window: &mut Window,
    cx: &mut Context<TreeState>,
) -> PopupMenu {
    match node {
        NodeRef::Conn(conn_id) => {
            let (connected, read_only) = state
                .read(cx)
                .entry(&conn_id)
                .map(|entry| {
                    (
                        matches!(entry.status, ConnStatus::Connected),
                        entry.cfg.read_only,
                    )
                })
                .unwrap_or((false, false));

            let favorited = state
                .read(cx)
                .favorites
                .contains_connection(&conn_id);
            menu = menu.item(
                PopupMenuItem::new(if connected { t("断开连接") } else { t("连接") }).on_click({
                    let state = state.clone();
                    let id = conn_id.clone();
                    move |_, _, app| {
                        let id = id.clone();
                        state.update(app, |state, cx| {
                            if connected {
                                state.disconnect(&id);
                            } else {
                                state.connect(&id);
                            }
                            cx.notify();
                        });
                    }
                }),
            );
            menu = menu.item(
                PopupMenuItem::new(if favorited {
                    t("取消收藏")
                } else {
                    t("收藏连接")
                })
                .on_click({
                    let state = state.clone();
                    let id = conn_id.clone();
                    move |_, _, app| {
                        let id = id.clone();
                        state.update(app, |state, cx| {
                            state.toggle_favorite_connection(&id);
                            cx.notify();
                        });
                    }
                }),
            );
            menu = menu.item(PopupMenuItem::new(t("新建查询")).on_click({
                let workspace = workspace.clone();
                let id = conn_id.clone();
                move |_, window, app| {
                    let id = id.clone();
                    workspace.update(app, |ws, cx| ws.open_query_tab_on(id, None, window, cx));
                }
            }));
            menu = menu.item(PopupMenuItem::new(t("导入 SQL…")).on_click({
                let workspace = workspace.clone();
                let id = conn_id.clone();
                move |_, window, app| {
                    let id = id.clone();
                    workspace.update(app, |ws, cx| {
                        ws.import_sql(id, None, window, cx);
                    });
                }
            }));
            menu = menu.item(PopupMenuItem::new(t("刷新")).on_click({
                let state = state.clone();
                let id = conn_id.clone();
                move |_, _, app| {
                    let id = id.clone();
                    state.update(app, |state, cx| {
                        state.refresh_connection(&id);
                        cx.notify();
                    });
                }
            }));
            menu = menu.item(PopupMenuItem::separator());
            menu = menu.item(PopupMenuItem::new(t("编辑连接…")).on_click({
                let state = state.clone();
                let id = conn_id.clone();
                move |_, window, app| {
                    open_connection_dialog(state.clone(), Some(id.clone()), window, app);
                }
            }));
            menu = menu.item(PopupMenuItem::new(t("只读模式")).checked(read_only).on_click({
                let state = state.clone();
                let id = conn_id.clone();
                move |_, _, app| {
                    let id = id.clone();
                    state.update(app, |state, cx| {
                        state.toggle_read_only(&id);
                        cx.notify();
                    });
                }
            }));
            menu = menu.item(PopupMenuItem::separator());
            menu = menu.item(PopupMenuItem::new(t("删除连接…")).on_click({
                let state = state.clone();
                let id = conn_id.clone();
                move |_, window, app| {
                    open_delete_connection_dialog(state.clone(), id.clone(), window, app);
                }
            }));
            menu
        }
        NodeRef::Schema { conn, schema } => {
            menu = menu.item(PopupMenuItem::new(t("新建查询")).on_click({
                let workspace = workspace.clone();
                let conn = conn.clone();
                let schema = schema.clone();
                move |_, window, app| {
                    let conn = conn.clone();
                    let schema = schema.clone();
                    workspace.update(app, |ws, cx| {
                        ws.open_query_tab_on(conn, Some(schema), window, cx)
                    });
                }
            }));
            let read_only = state
                .read(cx)
                .entry(&conn)
                .map(|e| e.cfg.read_only)
                .unwrap_or(true);
            if !read_only {
                menu = menu.item(PopupMenuItem::new(t("新建表…")).on_click({
                    let workspace = workspace.clone();
                    let state = state.clone();
                    let conn = conn.clone();
                    let schema = schema.clone();
                    move |_, window, app| {
                        let driver = state
                            .read(app)
                            .entry(&conn)
                            .map(|e| e.cfg.kind)
                            .unwrap_or(thinsql_core::model::DriverKind::MySql);
                        let sql = create_table_template(driver, Some(&schema), "new_table");
                        workspace.update(app, |ws, cx| {
                            ws.open_prepared_sql_tab(
                                conn.clone(),
                                Some(schema.clone()),
                                sql,
                                Some(t("新建表").into()),
                                false,
                                window,
                                cx,
                            );
                        });
                    }
                }));
            }
            menu = menu.item(PopupMenuItem::new(t("导入 SQL…")).on_click({
                let workspace = workspace.clone();
                let conn = conn.clone();
                let schema = schema.clone();
                move |_, window, app| {
                    let conn = conn.clone();
                    let schema = schema.clone();
                    workspace.update(app, |ws, cx| {
                        ws.import_sql(conn, Some(schema), window, cx);
                    });
                }
            }));
            menu = menu.item(PopupMenuItem::new(t("刷新库列表")).on_click({
                let state = state.clone();
                move |_, _, app| {
                    let conn = conn.clone();
                    state.update(app, |state, cx| {
                        state.refresh_connection(&conn);
                        cx.notify();
                    });
                }
            }));
            menu
        }
        NodeRef::Kind {
            conn,
            schema,
            kind,
        } => {
            let read_only = state
                .read(cx)
                .entry(&conn)
                .map(|e| e.cfg.read_only)
                .unwrap_or(true);
            if !read_only && kind == thinsql_core::model::ObjectKind::Table {
                menu = menu.item(PopupMenuItem::new(t("新建表…")).on_click({
                    let workspace = workspace.clone();
                    let state = state.clone();
                    let conn = conn.clone();
                    let schema = schema.clone();
                    move |_, window, app| {
                        let driver = state
                            .read(app)
                            .entry(&conn)
                            .map(|e| e.cfg.kind)
                            .unwrap_or(thinsql_core::model::DriverKind::MySql);
                        let sql = create_table_template(driver, Some(&schema), "new_table");
                        workspace.update(app, |ws, cx| {
                            ws.open_prepared_sql_tab(
                                conn.clone(),
                                Some(schema.clone()),
                                sql,
                                Some(t("新建表").into()),
                                false,
                                window,
                                cx,
                            );
                        });
                    }
                }));
            }
            menu
        }
        NodeRef::Object {
            conn,
            schema,
            kind,
            name,
        } => {
            let display = name.clone();
            let qualified = format!("{schema}.{name}");
            menu = menu.item(PopupMenuItem::new(t("复制名称")).on_click({
                let display = display.clone();
                move |_, _, app| {
                    app.write_to_clipboard(ClipboardItem::new_string(display.clone()));
                }
            }));
            menu = menu.item(PopupMenuItem::new(t("复制限定名")).on_click({
                let qualified = qualified.clone();
                move |_, _, app| {
                    app.write_to_clipboard(ClipboardItem::new_string(qualified.clone()));
                }
            }));
            if kind.is_relation() {
                let table = thinsql_core::model::TableRef::new(Some(schema.clone()), name.clone());
                menu = menu.item(PopupMenuItem::new(t("打开数据")).on_click({
                    let workspace = workspace.clone();
                    let conn = conn.clone();
                    let table = table.clone();
                    move |_, window, app| {
                        let conn = conn.clone();
                        let table = table.clone();
                        workspace.update(app, |ws, cx| {
                            ws.open_table_tab(&conn, table, window, cx)
                        });
                    }
                }));
                if kind == thinsql_core::model::ObjectKind::Table {
                    menu = menu.item(PopupMenuItem::new(t("修改表结构")).on_click({
                        let workspace = workspace.clone();
                        let conn = conn.clone();
                        let table = table.clone();
                        move |_, window, app| {
                            let conn = conn.clone();
                            let table = table.clone();
                            workspace.update(app, |ws, cx| {
                                ws.open_structure_tab(&conn, table, window, cx);
                            });
                        }
                    }));
                    let read_only = state
                        .read(cx)
                        .entry(&conn)
                        .map(|e| e.cfg.read_only)
                        .unwrap_or(true);
                    if !read_only {
                        menu = menu.item(PopupMenuItem::new(t("导入 CSV…")).on_click({
                            let workspace = workspace.clone();
                            let conn = conn.clone();
                            let table = table.clone();
                            move |_, window, app| {
                                let conn = conn.clone();
                                let table = table.clone();
                                workspace.update(app, |ws, cx| {
                                    ws.import_csv_for_table(conn, table, window, cx);
                                });
                            }
                        }));
                        menu = menu.item(PopupMenuItem::separator());
                        menu = menu.item(PopupMenuItem::new(t("清空表…")).on_click({
                            let state = state.clone();
                            let workspace = workspace.clone();
                            let conn = conn.clone();
                            let schema = schema.clone();
                            let table = table.clone();
                            move |_, window, app| {
                                open_confirm_table_sql(
                                    state.clone(),
                                    workspace.clone(),
                                    conn.clone(),
                                    schema.clone(),
                                    table.clone(),
                                    TableSqlAction::Truncate,
                                    window,
                                    app,
                                );
                            }
                        }));
                        menu = menu.item(PopupMenuItem::new(t("删除表…")).on_click({
                            let state = state.clone();
                            let workspace = workspace.clone();
                            let conn = conn.clone();
                            let schema = schema.clone();
                            let table = table.clone();
                            move |_, window, app| {
                                open_confirm_table_sql(
                                    state.clone(),
                                    workspace.clone(),
                                    conn.clone(),
                                    schema.clone(),
                                    table.clone(),
                                    TableSqlAction::Drop,
                                    window,
                                    app,
                                );
                            }
                        }));
                    }
                }
                let favorited = state
                    .read(cx)
                    .favorites
                    .contains_table(&conn, &table);
                menu = menu.item(
                    PopupMenuItem::new(if favorited {
                        t("取消收藏")
                    } else {
                        t("收藏对象")
                    })
                    .on_click({
                        let state = state.clone();
                        let conn = conn.clone();
                        let table = table.clone();
                        move |_, _, app| {
                            let conn = conn.clone();
                            let table = table.clone();
                            state.update(app, |state, cx| {
                                state.toggle_favorite_table(&conn, table);
                                cx.notify();
                            });
                        }
                    }),
                );
            } else if matches!(
                kind,
                thinsql_core::model::ObjectKind::View
                    | thinsql_core::model::ObjectKind::MaterializedView
                    | thinsql_core::model::ObjectKind::Procedure
                    | thinsql_core::model::ObjectKind::Function
            ) {
                menu = menu.item(PopupMenuItem::new(t("查看定义")).on_click({
                    let state = state.clone();
                    let workspace = workspace.clone();
                    let conn = conn.clone();
                    let schema = schema.clone();
                    let kind = kind;
                    let name = name.clone();
                    move |_, window, app| {
                        let driver = state
                            .read(app)
                            .entry(&conn)
                            .map(|e| e.cfg.kind)
                            .unwrap_or(thinsql_core::model::DriverKind::MySql);
                        let Some(sql) =
                            object_definition_query(driver, Some(&schema), kind, &name)
                        else {
                            state.update(app, |state, cx| {
                                state.status = t("当前驱动不支持读取该对象定义").into();
                                cx.notify();
                            });
                            return;
                        };
                        workspace.update(app, |ws, cx| {
                            ws.open_prepared_sql_tab(
                                conn.clone(),
                                Some(schema.clone()),
                                sql,
                                Some(tr("定义：{name}", &[("name", &name)])),
                                true,
                                window,
                                cx,
                            );
                        });
                    }
                }));
            }
            menu
        }
    }
}

fn open_delete_saved_query_dialog(
    state: Entity<AppState>,
    id: String,
    name: String,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let id = id.clone();
        alert
            .title(tr("删除保存的查询「{name}」？", &[("name", &name)]))
            .description(t("删除后无法撤销。"))
            .confirm()
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("删除"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(t("取消")),
            )
            .on_ok(move |_, _, app| {
                let id = id.clone();
                state.update(app, |s, cx| {
                    s.delete_saved_query(&id);
                    cx.notify();
                });
                true
            })
    });
}

#[derive(Clone, Copy)]
enum TableSqlAction {
    Drop,
    Truncate,
}

fn open_confirm_table_sql(
    state: Entity<AppState>,
    workspace: Entity<WorkspacePanel>,
    conn: String,
    schema: String,
    table: thinsql_core::model::TableRef,
    action: TableSqlAction,
    window: &mut Window,
    cx: &mut App,
) {
    let name = table.to_string();
    let (title, ok) = match action {
        TableSqlAction::Drop => (
            tr("确认删除表 {name}？此操作不可恢复。", &[("name", &name)]),
            t("删除表…"),
        ),
        TableSqlAction::Truncate => (
            tr("确认清空表 {name}？此操作不可恢复。", &[("name", &name)]),
            t("清空表…"),
        ),
    };
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let workspace = workspace.clone();
        let conn = conn.clone();
        let schema = schema.clone();
        let table = table.clone();
        alert
            .title(title.clone())
            .confirm()
            .button_props(
                DialogButtonProps::default()
                    .ok_text(ok)
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(t("取消")),
            )
            .on_ok({
                let name = name.clone();
                move |_, window, app| {
                    let driver = state
                        .read(app)
                        .entry(&conn)
                        .map(|e| e.cfg.kind)
                        .unwrap_or(thinsql_core::model::DriverKind::MySql);
                    let sql = match action {
                        TableSqlAction::Drop => drop_table_sql(driver, &table),
                        TableSqlAction::Truncate => truncate_table_sql(driver, &table),
                    };
                    let conn_id = conn.clone();
                    let title = name.clone();
                    workspace.update(app, |ws, cx| {
                        ws.open_prepared_sql_tab(
                            conn_id.clone(),
                            Some(schema.clone()),
                            sql,
                            Some(title),
                            true,
                            window,
                            cx,
                        );
                    });
                    state.update(app, |state, cx| {
                        state.refresh_connection(&conn_id);
                        cx.notify();
                    });
                    true
                }
            })
    });
}
