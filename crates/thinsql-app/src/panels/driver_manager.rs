//! 驱动管理：内置版本只读；Agent 可导入 ZIP / 卸载，升级后提示重连或重启。

use std::path::PathBuf;

use gpui_kit::base::StyledExt;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::{DialogButtonProps, DialogFooter};
use gpui_kit::component::IconName;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use thinsql_core::{
    drivers_dir, install_from_zip, list_drivers, uninstall, DriverEntry, DriverSource, DriverStatus,
};

use crate::i18n::{t, tr};
use crate::state::AppState;
use crate::ui_icons::named_icon;

struct DriverManagerForm {
    entries: Vec<DriverEntry>,
    message: Option<String>,
}

impl DriverManagerForm {
    fn new() -> Self {
        Self {
            entries: list_drivers().unwrap_or_default(),
            message: None,
        }
    }

    fn reload(&mut self) {
        match list_drivers() {
            Ok(entries) => {
                self.entries = entries;
            }
            Err(err) => {
                self.message = Some(tr(
                    "加载驱动列表失败：{message}",
                    &[("message", &err.to_string())],
                ));
            }
        }
    }

    fn status_label(status: DriverStatus) -> &'static str {
        match status {
            DriverStatus::Ready => t("就绪"),
            DriverStatus::NotInstalled => t("未安装"),
            DriverStatus::PendingRestart => t("待重启"),
        }
    }

    fn source_label(source: DriverSource) -> &'static str {
        match source {
            DriverSource::Builtin => t("内置"),
            DriverSource::Agent => t("Agent"),
        }
    }
}

impl Render for DriverManagerForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;

        let rows = self.entries.iter().map(|entry| {
            let id = entry.id.clone();
            let is_agent = entry.source == DriverSource::Agent;
            let pending = entry.status == DriverStatus::PendingRestart;

            div()
                .id(SharedString::from(format!("driver-row-{}", entry.id)))
                .h_flex()
                .items_center()
                .gap_3()
                .py_2()
                .px_2()
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .flex_1()
                        .v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .h_flex()
                                .gap_2()
                                .items_baseline()
                                .child(div().child(entry.display_name.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(Self::source_label(entry.source).to_string()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr(
                                    "版本 {version} · {status}",
                                    &[
                                        ("version", &entry.version),
                                        ("status", Self::status_label(entry.status)),
                                    ],
                                )),
                        )
                        .when(pending, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(t("驱动已更新，重新连接或重启后生效").to_string()),
                            )
                        }),
                )
                .when(is_agent, |el| {
                    let display_name = entry.display_name.clone();
                    el.child(
                        Button::new(SharedString::from(format!("uninstall-{id}")))
                            .ghost()
                            .icon(named_icon(gpui_kit::assets::IconName::Trash))
                            .label(t("卸载"))
                            .on_click(cx.listener(move |_this, _, window, cx| {
                                let form = cx.entity();
                                let id = id.clone();
                                let display_name = display_name.clone();
                                window.open_alert_dialog(cx, move |alert, _, _| {
                                    let form = form.clone();
                                    let id = id.clone();
                                    alert
                                        .title(tr(
                                            "卸载驱动「{name}」？",
                                            &[("name", &display_name)],
                                        ))
                                        .description(t(
                                            "将删除本地 Agent 驱动文件；使用该驱动的连接需重连或重启后生效。",
                                        ))
                                        .confirm()
                                        .button_props(
                                            DialogButtonProps::default()
                                                .ok_text(t("卸载"))
                                                .ok_variant(ButtonVariant::Danger)
                                                .cancel_text(t("取消")),
                                        )
                                        .on_ok(move |_, window, app| {
                                            let id = id.clone();
                                            form.update(app, |this, cx| {
                                                match uninstall(&id, &drivers_dir()) {
                                                    Ok(()) => {
                                                        this.message = Some(tr(
                                                            "已卸载驱动 {id}",
                                                            &[("id", &id)],
                                                        ));
                                                        this.reload();
                                                        window.push_notification(
                                                            Notification::success(t("已卸载驱动")),
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    }
                                                    Err(err) => {
                                                        window.push_notification(
                                                            Notification::error(tr(
                                                                "卸载失败：{message}",
                                                                &[("message", &err.to_string())],
                                                            )),
                                                            cx,
                                                        );
                                                    }
                                                }
                                            });
                                            true
                                        })
                                });
                            })),
                    )
                })
        });

        div()
            .v_flex()
            .gap_3()
            .w_full()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(t("内置驱动随应用发版；可选 Agent 可导入离线 ZIP，更新后重连或重启生效。").to_string()),
            )
            .child(
                div()
                    .v_flex()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .children(rows),
            )
            .when_some(self.message.clone(), |el, msg| {
                el.child(div().text_xs().text_color(muted).child(msg))
            })
    }
}

fn import_zip_async(form: Entity<DriverManagerForm>, window: &mut Window, cx: &mut App) {
    let path_rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(t("导入驱动 ZIP").into()),
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let path: Option<PathBuf> = match path_rx.await {
            Ok(Ok(Some(mut paths))) => paths.pop(),
            Ok(Ok(None)) => None,
            Ok(Err(err)) => {
                let _ = handle.update(cx, |_, window, app| {
                    window.push_notification(
                        Notification::error(tr(
                            "选择文件失败：{error}",
                            &[("error", &err.to_string())],
                        )),
                        app,
                    );
                });
                None
            }
            Err(_) => None,
        };
        let Some(path) = path else {
            return;
        };
        let result = install_from_zip(&path, &drivers_dir());
        let _ = handle.update(cx, |_, window, app| {
            match result {
                Ok(manifest) => {
                    form.update(app, |form, cx| {
                        form.message = Some(tr(
                            "已导入 {name} {version}",
                            &[("name", &manifest.display_name), ("version", &manifest.version)],
                        ));
                        form.reload();
                        cx.notify();
                    });
                    window.push_notification(
                        Notification::success(t("驱动已更新，重新连接或重启后生效")),
                        app,
                    );
                }
                Err(err) => {
                    window.push_notification(
                        Notification::error(tr(
                            "导入失败：{message}",
                            &[("message", &err.to_string())],
                        )),
                        app,
                    );
                }
            }
        });
    })
    .detach();
}

/// 打开驱动管理弹窗。
pub fn open_driver_manager(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let _ = state;
    let form = cx.new(|_| DriverManagerForm::new());

    window.open_dialog(cx, move |dialog, _, _app| {
        let form = form.clone();
        dialog
            .title(t("驱动管理"))
            .w(px(560.))
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("import-driver-zip")
                            .icon(named_icon(gpui_kit::assets::IconName::Upload))
                            .label(t("导入 ZIP…"))
                            .on_click({
                                let form = form.clone();
                                move |_, window, app| {
                                    import_zip_async(form.clone(), window, app);
                                }
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("refresh-drivers")
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .tooltip(t("刷新"))
                            .on_click({
                                let form = form.clone();
                                move |_, _, app| {
                                    form.update(app, |form, cx| {
                                        form.reload();
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("close-driver-manager")
                            .primary()
                            .icon(IconName::Close)
                            .label(t("关闭"))
                            .on_click(|_, window, app| window.close_dialog(app)),
                    ),
            )
            .child(form)
    });
}
