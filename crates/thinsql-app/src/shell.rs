//! 应用主视图：标题栏（工具条 + 窗口控件）+ 左侧连接树 + 多标签工作区 + 底部状态栏。
//!
//! 单独抽出来是为了让测试能构造真实的窗口，而不必复制一份布局代码。

use gpui_kit::base::StyledExt;
use gpui_kit::component::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::IconName;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::actions::{self, NewQuery};
use crate::i18n::{t, tr};
use crate::ui_icons::named_icon;
use crate::panels::connection_dialog::open_connection_dialog;
use crate::panels::driver_manager::open_driver_manager;
use crate::panels::settings_dialog::open_settings_dialog;
use crate::panels::sidebar::SidebarPanel;
use crate::panels::workspace::WorkspacePanel;
use crate::state::AppState;

pub struct Shell {
    state: Entity<AppState>,
    workspace: Entity<WorkspacePanel>,
    sidebar: Entity<SidebarPanel>,
    _sub: Subscription,
    _bounds_sub: Subscription,
}

impl Shell {
    pub fn build(window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let state = cx.new(AppState::new);
            let workspace = cx.new(|cx| WorkspacePanel::new(state.clone(), window, cx));
            let sidebar =
                cx.new(|cx| SidebarPanel::new(state.clone(), workspace.clone(), window, cx));
            let sub = cx.observe(&state, |_: &mut Self, _, cx| cx.notify());
            let bounds_sub =
                cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
                    this.persist_window_geometry(window, cx);
                });

            Self {
                state,
                workspace,
                sidebar,
                _sub: sub,
                _bounds_sub: bounds_sub,
            }
        })
    }

    /// 窗口缩放/移动/最大化后写入配置，下次启动恢复。
    fn persist_window_geometry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (bounds, maximized) = match window.window_bounds() {
            WindowBounds::Windowed(bounds) => (bounds, false),
            WindowBounds::Maximized(bounds) => (bounds, true),
            // 全屏只记还原尺寸，下次不抢全屏
            WindowBounds::Fullscreen(bounds) => (bounds, false),
        };
        self.state.update(cx, |state, _| {
            let mut settings = state.config.settings.clone();
            settings.window_x = f32::from(bounds.origin.x);
            settings.window_y = f32::from(bounds.origin.y);
            settings.window_width = f32::from(bounds.size.width);
            settings.window_height = f32::from(bounds.size.height);
            settings.window_maximized = maximized;
            state.config.settings = settings.clamped();
            state.config.save_async();
        });
    }

    /// 单行 TitleBar：工具按钮在左，连接名/设置在右；窗口控件由 TitleBar 自绘。
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted_foreground = cx.theme().muted_foreground;
        let (conn_name, can_refresh, active_conn) = {
            let state = self.state.read(cx);
            let active = state.active_connection_id();
            let name = active
                .as_deref()
                .and_then(|id| state.entry(id))
                .map(|entry| entry.cfg.name.clone())
                .unwrap_or_else(|| t("未连接").into());
            (name, active.is_some(), active)
        };
        let dialog_state = self.state.clone();
        let settings_state = self.state.clone();
        let drivers_state = self.state.clone();

        TitleBar::new().child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .w_full()
                .child(
                    Button::new("new-connection")
                        .icon(named_icon(gpui_kit::assets::IconName::Plug))
                        .label(t("新建连接"))
                        .on_click(move |_, window, app| {
                            open_connection_dialog(dialog_state.clone(), None, window, app);
                        }),
                )
                .child(
                    Button::new("new-query")
                        .icon(IconName::SquareTerminal)
                        .label(t("新建查询"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.workspace.update(cx, |workspace, cx| {
                                workspace.open_query_tab(window, cx);
                            });
                        })),
                )
                .child(
                    Button::new("refresh-connection")
                        .ghost()
                        .icon(IconName::RefreshCw)
                        .tooltip(t("刷新"))
                        .disabled(!can_refresh)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let Some(id) = active_conn.clone() else {
                                return;
                            };
                            this.state.update(cx, |state, cx| {
                                state.refresh_connection(&id);
                                cx.notify();
                            });
                        })),
                )
                .child(div().flex_1())
                .child(
                    Button::new("open-drivers")
                        .ghost()
                        .icon(IconName::HardDrive)
                        .tooltip(t("驱动管理"))
                        .on_click(move |_, window, app| {
                            open_driver_manager(drivers_state.clone(), window, app);
                        }),
                )
                .child(
                    Button::new("open-settings")
                        .ghost()
                        .icon(IconName::Settings)
                        .tooltip(t("设置"))
                        .on_click(move |_, window, app| {
                            open_settings_dialog(settings_state.clone(), window, app);
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_foreground)
                        .child(conn_name),
                ),
        )
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (message, meta) = {
            let state = self.state.read(cx);
            match state.active() {
                Some(tab) => {
                    let conn = tab
                        .conn_id
                        .as_deref()
                        .and_then(|id| state.entry(id))
                        .map(|entry| entry.cfg.name.clone())
                        .unwrap_or_else(|| "-".into());
                    let rows = tab
                        .result
                        .as_ref()
                        .map(|result| match result.affected_rows {
                            Some(affected) => tr("影响 {affected} 行", &[("affected", &affected.to_string())]),
                            None => tr("{n} 行", &[("n", &result.row_count().to_string())]),
                        })
                        .unwrap_or_else(|| "-".into());
                    let elapsed = tab
                        .result
                        .as_ref()
                        .map(|result| format!("{}ms", result.elapsed.as_millis()))
                        .unwrap_or_else(|| "-".into());
                    (
                        state.status.clone(),
                        format!(
                            "{} · {} · {} · {}",
                            conn,
                            tab.schema
                                .as_deref()
                                .or_else(|| {
                                    tab.conn_id
                                        .as_deref()
                                        .and_then(|id| state.entry(id))
                                        .and_then(|e| e.cfg.database.as_deref())
                                })
                                .unwrap_or_else(|| t("未选择库")),
                            rows,
                            elapsed
                        ),
                    )
                }
                None => (state.status.clone(), String::new()),
            }
        };

        div()
            .h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .h_6()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex_1().min_w_0().child(message))
            .child(meta)
    }
}

impl Shell {
    fn on_new_query(&mut self, _: &NewQuery, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.open_query_tab(window, cx);
        });
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::perf::log_first_frame();
        let (background, foreground) = {
            let theme = cx.theme();
            (theme.background, theme.foreground)
        };
        div()
            .v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .key_context(actions::SHELL_CONTEXT)
            .track_focus(&cx.focus_handle())
            .on_action(cx.listener(Self::on_new_query))
            .child(self.render_title_bar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("main-layout")
                        // 分栏宽度是窗口几何约束，随窗口宽度调整
                        .child(
                            resizable_panel()
                                .size(px(280.))
                                .size_range(px(220.)..px(420.))
                                .child(self.sidebar.clone()),
                        )
                        .child(resizable_panel().child(self.workspace.clone())),
                ),
            )
            .child(self.render_status_bar(cx))
    }
}
