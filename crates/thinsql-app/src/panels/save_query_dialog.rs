//! 保存 / 另存为命名查询。

use gpui_kit::base::StyledExt;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;

use crate::i18n::t;
use crate::state::{AppState, TabId};

/// `force_new` 为 true 时始终新建（另存为）；否则优先覆盖已关联的保存条目。
pub fn open_save_query_dialog(
    state: Entity<AppState>,
    tab: TabId,
    sql: String,
    force_new: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (existing_id, default_name) = {
        let app = state.read(cx);
        let tab_state = app.tab(tab);
        let existing = if force_new {
            None
        } else {
            tab_state.and_then(|t| t.saved_query_id.clone())
        };
        let name = existing
            .as_deref()
            .and_then(|id| app.saved_queries.find(id))
            .map(|q| q.name.clone())
            .or_else(|| tab_state.map(|t| t.title.clone()))
            .unwrap_or_else(|| t("未命名查询").into());
        (existing, name)
    };

    let name_input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("查询名称"))
            .default_value(default_name)
    });

    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let name_input = name_input.clone();
        let sql = sql.clone();
        let existing_id = existing_id.clone();
        dialog
            .title(if force_new || existing_id.is_none() {
                t("保存查询")
            } else {
                t("覆盖保存查询")
            })
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .w(px(360.))
                    .child(Input::new(&name_input)),
            )
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("保存"))
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text(t("取消")),
            )
            .on_ok(move |_, window, app| {
                let name = name_input.read(app).value().to_string();
                let result = state.update(app, |state, cx| {
                    let result = state.save_query(tab, name, sql.clone(), existing_id.clone());
                    cx.notify();
                    result
                });
                match result {
                    Ok(_) => true,
                    Err(msg) => {
                        window.push_notification(Notification::error(msg), app);
                        false
                    }
                }
            })
    });
}

/// 把当前 SQL 存为片段。
pub fn open_save_snippet_dialog(
    state: Entity<AppState>,
    sql: String,
    window: &mut Window,
    cx: &mut App,
) {
    if sql.trim().is_empty() {
        window.push_notification(Notification::error(t("SQL 不能为空")), cx);
        return;
    }
    let name_input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("片段名称"))
            .default_value(t("未命名片段"))
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let name_input = name_input.clone();
        let sql = sql.clone();
        dialog
            .title(t("保存为片段"))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .w(px(360.))
                    .child(Input::new(&name_input)),
            )
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("保存"))
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text(t("取消")),
            )
            .on_ok(move |_, window, app| {
                let name = name_input.read(app).value().trim().to_string();
                if name.is_empty() {
                    window.push_notification(Notification::error(t("片段名称不能为空")), app);
                    return false;
                }
                state.update(app, |state, cx| {
                    state.upsert_snippet(name, sql.clone());
                    cx.notify();
                });
                true
            })
    });
}

/// 从已保存片段列表选一条插入当前查询标签。
pub fn open_insert_snippet_dialog(
    state: Entity<AppState>,
    tab: TabId,
    window: &mut Window,
    cx: &mut App,
) {
    let entries: Vec<(String, String)> = state
        .read(cx)
        .snippets
        .entries
        .iter()
        .map(|e| (e.id.clone(), e.name.clone()))
        .collect();
    if entries.is_empty() {
        window.push_notification(Notification::info(t("还没有 SQL 片段")), cx);
        return;
    }
    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let mut list = div().v_flex().gap_1().w(px(360.)).max_h(px(320.));
        for (idx, (id, name)) in entries.iter().cloned().enumerate() {
            let state = state.clone();
            list = list.child(
                Button::new(("insert-snippet", idx))
                    .ghost()
                    .label(name)
                    .on_click(move |_, _, app| {
                        state.update(app, |s, cx| {
                            s.insert_snippet_into_tab(tab, &id);
                            cx.notify();
                        });
                    }),
            );
        }
        dialog
            .title(t("插入片段"))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(div().text_xs().opacity(0.7).child(t("选择要插入的片段")))
                    .child(list),
            )
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("关闭"))
                    .cancel_text(t("取消")),
            )
    });
}

/// 重命名侧栏里已保存的查询。
pub fn open_rename_saved_query_dialog(
    state: Entity<AppState>,
    id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let default_name = state
        .read(cx)
        .saved_queries
        .find(&id)
        .map(|q| q.name.clone())
        .unwrap_or_default();
    if default_name.is_empty() {
        window.push_notification(Notification::error(t("保存的查询不存在")), cx);
        return;
    }

    let name_input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("查询名称"))
            .default_value(default_name)
    });

    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let name_input = name_input.clone();
        let id = id.clone();
        dialog
            .title(t("重命名查询"))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .w(px(360.))
                    .child(Input::new(&name_input)),
            )
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("保存"))
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text(t("取消")),
            )
            .on_ok(move |_, window, app| {
                let name = name_input.read(app).value().to_string();
                let result = state.update(app, |state, cx| {
                    let result = state.rename_saved_query(&id, name);
                    cx.notify();
                    result
                });
                match result {
                    Ok(()) => true,
                    Err(msg) => {
                        window.push_notification(Notification::error(msg), app);
                        false
                    }
                }
            })
    });
}
