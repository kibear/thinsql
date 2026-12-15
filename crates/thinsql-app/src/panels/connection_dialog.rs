//! 新建 / 编辑连接弹窗。
//!
//! 弹窗的构建函数可能被重复执行，输入实体必须在 `open_dialog` 之前创建，
//! 这是 gpui 的明确要求。密码只写系统钥匙串；编辑时留空表示不修改。

use gpui_kit::base::StyledExt;
use gpui_kit::component::Disableable;
use gpui_kit::component::Selectable;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::{DialogButtonProps, DialogFooter};
use gpui_kit::component::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;
use std::time::{Duration, Instant};
use thinsql_core::config::secret;
use thinsql_core::list_drivers;
use thinsql_core::model::{ConnectionConfig, DriverKind, SslMode, ssh_secret_ref_for};
use thinsql_core::provider::Registry;
use thinsql_core::ssh_tunnel;
use thinsql_core::{DriverSource, DriverStatus};

use crate::i18n::{t, tr};
use crate::state::AppState;
use crate::ui_icons::{driver_brand_icon, named_icon};

/// 端口必须是 1-65535。非法输入要明确拒绝，不能静默回退到 3306。
fn parse_port(value: &str) -> Result<u16, String> {
    let port: u16 = value.trim().parse().map_err(|_| {
        tr(
            "端口必须是 1-65535 的数字，当前是 {value}",
            &[("value", &format!("{value:?}"))],
        )
    })?;
    if port == 0 {
        return Err(t("端口必须在 1-65535 之间").into());
    }
    Ok(port)
}

/// 纳秒时间戳 + 进程内计数器，避免同一毫秒创建两个连接时 id 碰撞。
fn next_connection_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("c{nanos}-{seq}")
}

/// 连接颜色色板（存 hex）。
pub const CONNECTION_COLORS: &[&str] = &[
    "#6b8fd4", "#5cb85c", "#f0ad4e", "#d9534f", "#5bc0de", "#9b59b6", "#34495e", "#e67e22",
];

/// 弹窗表单的原始值。保存与测试连接共用同一条组装路径，校验只写一处。
struct FormValues {
    name: String,
    host: String,
    port: String,
    user: String,
    database: String,
    group: String,
    kind: DriverKind,
    agent_id: Option<String>,
    color: Option<String>,
    ssl: SslMode,
    ssh_enabled: bool,
    ssh_host: String,
    ssh_port: String,
    ssh_user: String,
    ssh_key_path: String,
}

/// 把表单值组装成配置。错误信息直接用于通知提示，弹窗保持打开。
/// `default_read_only` 只影响新建连接（编辑模式沿用原配置的只读标记）。
fn assemble_config(
    base: Option<ConnectionConfig>,
    values: &FormValues,
    default_read_only: bool,
) -> Result<ConnectionConfig, String> {
    let port = parse_port(&values.port)?;
    if values.name.trim().is_empty() {
        return Err(t("连接名称不能为空").into());
    }
    let ssh_port = if values.ssh_enabled {
        parse_port(&values.ssh_port).unwrap_or(22)
    } else {
        22
    };
    if values.ssh_enabled {
        if values.ssh_host.trim().is_empty() {
            return Err(t("已启用 SSH，请填写跳板主机").into());
        }
        if values.ssh_user.trim().is_empty() {
            return Err(t("已启用 SSH，请填写跳板用户").into());
        }
    }
    let mut cfg = match base {
        Some(existing) => {
            let mut cfg = existing;
            cfg.name = values.name.clone();
            cfg.kind = values.kind;
            cfg
        }
        None => {
            let mut cfg =
                ConnectionConfig::new(next_connection_id(), values.name.clone(), values.kind);
            cfg.read_only = default_read_only;
            cfg
        }
    };
    cfg.kind = values.kind;
    cfg.agent_id = values.agent_id.clone();
    cfg.color = values.color.clone();
    cfg.host = values.host.clone();
    cfg.port = port;
    cfg.user = values.user.clone();
    cfg.database = Some(values.database.clone()).filter(|d| !d.is_empty());
    cfg.group = Some(values.group.trim().to_string()).filter(|g| !g.is_empty());
    cfg.ssl = values.ssl;
    cfg.ssh_enabled = values.ssh_enabled;
    cfg.ssh_host = values
        .ssh_enabled
        .then(|| values.ssh_host.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.ssh_port = ssh_port;
    cfg.ssh_user = values
        .ssh_enabled
        .then(|| values.ssh_user.trim().to_string())
        .filter(|s| !s.is_empty());
    let key = values.ssh_key_path.trim();
    cfg.ssh_key_path = (!key.is_empty()).then(|| key.to_string());
    if cfg.ssh_secret_ref.is_none() {
        cfg.ssh_secret_ref = Some(ssh_secret_ref_for(&cfg.id));
    }
    Ok(cfg)
}

/// 后台执行一次临时连接：成功立即断开，不落配置、不写钥匙串。
fn test_connection_task(
    cfg: ConnectionConfig,
    password: Option<String>,
    ssh_password: Option<String>,
) -> Result<Duration, thinsql_core::Error> {
    let started = Instant::now();
    let (effective, _tunnel) = ssh_tunnel::maybe_open(&cfg, ssh_password.as_deref())?;
    let mut provider = if let Some(agent_id) = cfg.agent_id.as_deref() {
        Registry::create_agent(agent_id)?
    } else {
        Registry::create(cfg.kind)?
    };
    let outcome = provider.connect(&effective, password.as_deref());
    let elapsed = started.elapsed();
    let _ = provider.disconnect();
    outcome.map(|()| elapsed)
}

struct SslPicker {
    mode: SslMode,
}

impl Render for SslPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let modes = [
            (SslMode::Prefer, t("Prefer（优先）")),
            (SslMode::Required, t("Required（必须）")),
            (SslMode::Disabled, t("Disabled（关闭）")),
        ];
        let mut row = div().h_flex().gap_1();
        for (idx, (mode, label)) in modes.into_iter().enumerate() {
            let selected = self.mode == mode;
            row = row.child(
                Button::new(("ssl-mode", idx))
                    .ghost()
                    .selected(selected)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mode = mode;
                        cx.notify();
                    })),
            );
        }
        row.bg(theme.muted).rounded_md().p_1()
    }
}

struct SshToggle {
    enabled: bool,
}

impl Render for SshToggle {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("ssh-toggle")
            .ghost()
            .selected(self.enabled)
            .label(if self.enabled {
                t("SSH 隧道：开")
            } else {
                t("SSH 隧道：关")
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.enabled = !this.enabled;
                cx.notify();
            }))
    }
}

/// 测试连接的进行中标记。用实体承载，按钮禁用态才能随重绘刷新。
struct TestState {
    running: bool,
}

/// 新建连接时按数据库类型预填的默认名称。
fn default_connection_name(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::MySql => t("本地 MySQL"),
        DriverKind::Postgres => t("本地 PostgreSQL"),
        DriverKind::Oracle => t("本地 Oracle"),
    }
}

/// 仍是自动预填名时才随类型切换改名，避免覆盖用户手改。
fn is_auto_default_connection_name(name: &str) -> bool {
    name == t("本地 MySQL") || name == t("本地 PostgreSQL") || name == t("本地 Oracle")
}

/// 数据库类型选择。它自己是一个实体，这样切换时不需要重建成个弹窗。
struct KindPicker {
    kind: DriverKind,
    agent_id: Option<String>,
    /// (id, display_name, pending_restart)
    agents: Vec<(String, String, bool)>,
    name: Entity<InputState>,
    port: Entity<InputState>,
}

impl Render for KindPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div().h_flex().gap_1().flex_wrap();
        for kind in [DriverKind::MySql, DriverKind::Postgres, DriverKind::Oracle] {
            let name = self.name.clone();
            let port = self.port.clone();
            let selected = self.agent_id.is_none() && self.kind == kind;
            row = row.child(
                Button::new(format!("kind-{}", kind.display_name()))
                    .ghost()
                    .selected(selected)
                    .icon(driver_brand_icon(kind))
                    .label(kind.display_name())
                    .text_color(theme.foreground)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.kind = kind;
                        this.agent_id = None;
                        port.update(cx, |input, cx| {
                            input.set_value(kind.default_port().to_string(), window, cx);
                        });
                        name.update(cx, |input, cx| {
                            if is_auto_default_connection_name(input.value().as_ref()) {
                                input.set_value(default_connection_name(kind), window, cx);
                            }
                        });
                        cx.notify();
                    })),
            );
        }
        for (idx, (id, name, pending)) in self.agents.iter().cloned().enumerate() {
            let selected = self.agent_id.as_deref() == Some(id.as_str());
            let label = if pending {
                format!("{name} ({})", t("待重启"))
            } else {
                name.clone()
            };
            row = row.child(
                Button::new(("agent-kind", idx))
                    .ghost()
                    .selected(selected)
                    .label(label)
                    .text_color(theme.foreground)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.agent_id = Some(id.clone());
                        this.kind = DriverKind::Postgres;
                        cx.notify();
                    })),
            );
        }
        row
    }
}

struct ColorPicker {
    color: Option<String>,
}

fn parse_hex_color(hex: &str) -> Option<u32> {
    let s = hex.trim().trim_start_matches('#');
    u32::from_str_radix(s, 16).ok()
}

impl Render for ColorPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div().h_flex().gap_1().items_center();
        row = row.child(
            Button::new("color-none")
                .ghost()
                .selected(self.color.is_none())
                .label(t("无"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.color = None;
                    cx.notify();
                })),
        );
        for (idx, hex) in CONNECTION_COLORS.iter().enumerate() {
            let selected = self.color.as_deref() == Some(*hex);
            let color = (*hex).to_string();
            let fill: Hsla = parse_hex_color(hex)
                .map(|v| rgb(v).into())
                .unwrap_or(theme.primary);
            row = row.child(
                div()
                    .id(("color-swatch", idx))
                    .size_6()
                    .rounded_full()
                    .border_1()
                    .border_color(if selected {
                        theme.foreground
                    } else {
                        theme.border
                    })
                    .bg(fill)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.color = Some(color.clone());
                        cx.notify();
                    })),
            );
        }
        row
    }
}

fn field(label: &str, input: &Entity<InputState>) -> impl IntoElement {
    div()
        .v_flex()
        .gap_1()
        .child(div().text_xs().child(label.to_string()))
        .child(Input::new(input))
}

/// 打开新建或编辑连接弹窗。`existing` 为连接 id 时进入编辑模式。
pub fn open_connection_dialog(
    state: Entity<AppState>,
    existing: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let existing_cfg = existing
        .as_deref()
        .and_then(|id| state.read(cx).entry(id))
        .map(|entry| entry.cfg.clone());
    let is_edit = existing_cfg.is_some();
    let kind = existing_cfg
        .as_ref()
        .map(|cfg| cfg.kind)
        .unwrap_or(DriverKind::MySql);

    let name = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("连接名称"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .map(|cfg| cfg.name.clone())
                    .unwrap_or_else(|| default_connection_name(kind).into()),
            )
    });
    let host = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("主机"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .map(|cfg| cfg.host.clone())
                    .unwrap_or_else(|| "127.0.0.1".into()),
            )
    });
    let port = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("端口"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .map(|cfg| cfg.port.to_string())
                    .unwrap_or_else(|| kind.default_port().to_string()),
            )
    });
    let user = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("用户名"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .map(|cfg| cfg.user.clone())
                    .unwrap_or_else(|| "root".into()),
            )
    });
    let password = cx.new(|cx| {
        InputState::new(window, cx).placeholder(if is_edit {
            t("密码（留空则不修改）")
        } else {
            t("密码")
        })
    });
    let database = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(if kind == DriverKind::Oracle {
                t("服务名（必填）")
            } else {
                t("默认库（可空）")
            })
            .default_value(
                existing_cfg
                    .as_ref()
                    .and_then(|cfg| cfg.database.clone())
                    .unwrap_or_default(),
            )
    });
    let group = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("分组（可选）"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .and_then(|cfg| cfg.group.clone())
                    .unwrap_or_default(),
            )
    });
    let ssh_host = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("跳板主机"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .and_then(|cfg| cfg.ssh_host.clone())
                    .unwrap_or_default(),
            )
    });
    let ssh_port = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("跳板端口"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .map(|cfg| {
                        if cfg.ssh_port == 0 {
                            "22".into()
                        } else {
                            cfg.ssh_port.to_string()
                        }
                    })
                    .unwrap_or_else(|| "22".into()),
            )
    });
    let ssh_user = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("跳板用户"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .and_then(|cfg| cfg.ssh_user.clone())
                    .unwrap_or_default(),
            )
    });
    let ssh_password = cx.new(|cx| {
        InputState::new(window, cx).placeholder(if is_edit {
            t("跳板密码（留空则不修改）")
        } else {
            t("跳板密码（可空，优先密钥）")
        })
    });
    let ssh_key = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t("私钥路径（可空）"))
            .default_value(
                existing_cfg
                    .as_ref()
                    .and_then(|cfg| cfg.ssh_key_path.clone())
                    .unwrap_or_default(),
            )
    });

    let agents: Vec<(String, String, bool)> = list_drivers()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.source == DriverSource::Agent)
        .filter(|e| {
            matches!(
                e.status,
                DriverStatus::Ready | DriverStatus::PendingRestart
            )
        })
        .map(|e| {
            (
                e.id,
                e.display_name,
                e.status == DriverStatus::PendingRestart,
            )
        })
        .collect();
    let initial_agent = existing_cfg.as_ref().and_then(|c| c.agent_id.clone());
    let kind_picker = cx.new(|_| KindPicker {
        kind,
        agent_id: initial_agent,
        agents,
        name: name.clone(),
        port: port.clone(),
    });
    let ssl_picker = cx.new(|_| SslPicker {
        mode: existing_cfg
            .as_ref()
            .map(|cfg| cfg.ssl)
            .unwrap_or_default(),
    });
    let color_picker = cx.new(|_| ColorPicker {
        color: existing_cfg.as_ref().and_then(|c| c.color.clone()),
    });
    let ssh_toggle = cx.new(|_| SshToggle {
        enabled: existing_cfg
            .as_ref()
            .map(|cfg| cfg.ssh_enabled)
            .unwrap_or(false),
    });

    let test_state = cx.new(|_| TestState { running: false });

    let save_name = name.clone();
    let save_host = host.clone();
    let save_port = port.clone();
    let save_user = user.clone();
    let save_password = password.clone();
    let save_database = database.clone();
    let save_group = group.clone();
    let save_kind = kind_picker.clone();
    let save_ssl = ssl_picker.clone();
    let save_color = color_picker.clone();
    let save_ssh_toggle = ssh_toggle.clone();
    let save_ssh_host = ssh_host.clone();
    let save_ssh_port = ssh_port.clone();
    let save_ssh_user = ssh_user.clone();
    let save_ssh_password = ssh_password.clone();
    let save_ssh_key = ssh_key.clone();
    let save_test_state = test_state.clone();

    window.open_dialog(cx, move |dialog, _, app| {
        let state = state.clone();
        let base_cfg = existing_cfg.clone();
        let default_read_only = state.read(app).config.settings.default_read_only;
        let name = save_name.clone();
        let host = save_host.clone();
        let port = save_port.clone();
        let user = save_user.clone();
        let password = save_password.clone();
        let database = save_database.clone();
        let group = save_group.clone();
        let kind_picker = save_kind.clone();
        let ssl_picker = save_ssl.clone();
        let color_picker = save_color.clone();
        let ssh_toggle = save_ssh_toggle.clone();
        let ssh_host = save_ssh_host.clone();
        let ssh_port = save_ssh_port.clone();
        let ssh_user = save_ssh_user.clone();
        let ssh_password = save_ssh_password.clone();
        let ssh_key = save_ssh_key.clone();
        let test_state = save_test_state.clone();
        let ssh_on = ssh_toggle.read(app).enabled;

        let read_form = {
            let name = name.clone();
            let host = host.clone();
            let port = port.clone();
            let user = user.clone();
            let database = database.clone();
            let group = group.clone();
            let kind_picker = kind_picker.clone();
            let ssl_picker = ssl_picker.clone();
            let color_picker = color_picker.clone();
            let ssh_toggle = ssh_toggle.clone();
            let ssh_host = ssh_host.clone();
            let ssh_port = ssh_port.clone();
            let ssh_user = ssh_user.clone();
            let ssh_key = ssh_key.clone();
            move |app: &App| {
                let kp = kind_picker.read(app);
                FormValues {
                    name: name.read(app).value().to_string(),
                    host: host.read(app).value().to_string(),
                    port: port.read(app).value().to_string(),
                    user: user.read(app).value().to_string(),
                    database: database.read(app).value().to_string(),
                    group: group.read(app).value().to_string(),
                    kind: kp.kind,
                    agent_id: kp.agent_id.clone(),
                    color: color_picker.read(app).color.clone(),
                    ssl: ssl_picker.read(app).mode,
                    ssh_enabled: ssh_toggle.read(app).enabled,
                    ssh_host: ssh_host.read(app).value().to_string(),
                    ssh_port: ssh_port.read(app).value().to_string(),
                    ssh_user: ssh_user.read(app).value().to_string(),
                    ssh_key_path: ssh_key.read(app).value().to_string(),
                }
            }
        };

        // 测试连接：用当前表单值做一次临时握手，不保存配置、不写钥匙串。
        let test_button = {
            let read_form = read_form.clone();
            let password = password.clone();
            let ssh_password = ssh_password.clone();
            let base_cfg = base_cfg.clone();
            let test_state = test_state.clone();
            let kind_picker = kind_picker.clone();
            Button::new("test-connection")
                .icon(named_icon(gpui_kit::assets::IconName::Plug))
                .label(t("测试连接"))
                .disabled(test_state.read(app).running)
                .on_click(move |_, window, app| {
                    if test_state.read(app).running {
                        return;
                    }
                    let values = read_form(app);
                    if let Some(aid) = values.agent_id.as_deref()
                        && kind_picker
                            .read(app)
                            .agents
                            .iter()
                            .any(|(id, _, pending)| id == aid && *pending)
                    {
                        window.push_notification(
                            Notification::info(t(
                                "该驱动已更新，请重连或重启应用后再测试",
                            )),
                            app,
                        );
                        return;
                    }
                    let cfg = match assemble_config(base_cfg.clone(), &values, default_read_only) {
                        Ok(cfg) => cfg,
                        Err(message) => {
                            window.push_notification(Notification::error(message), app);
                            return;
                        }
                    };
                    let password = password.read(app).value().to_string();
                    let password = if password.is_empty() {
                        secret::load(&cfg)
                    } else {
                        Some(password)
                    };
                    let ssh_password = ssh_password.read(app).value().to_string();
                    let ssh_password = if ssh_password.is_empty() {
                        secret::load_ssh(&cfg)
                    } else {
                        Some(ssh_password)
                    };

                    test_state.update(app, |state, cx| {
                        state.running = true;
                        cx.notify();
                    });
                    window.push_notification(Notification::info(t("正在测试连接…")), app);

                    let handle = window.window_handle();
                    let task = app.background_executor().spawn(async move {
                        test_connection_task(cfg, password, ssh_password)
                    });
                    let test_state = test_state.clone();
                    app.spawn(async move |cx| {
                        let outcome = task.await;
                        let _ = handle.update(cx, |_, window, cx| match outcome {
                            Ok(elapsed) => window.push_notification(
                                Notification::success(tr(
                                    "连接成功（{ms}ms）",
                                    &[("ms", &elapsed.as_millis().to_string())],
                                )),
                                cx,
                            ),
                            Err(err) => window.push_notification(
                                Notification::error(tr(
                                    "连接失败：{message}（{hint}）",
                                    &[("message", &err.message), ("hint", &err.hint())],
                                )),
                                cx,
                            ),
                        });
                        test_state.update(cx, |state, cx| {
                            state.running = false;
                            cx.notify();
                        });
                    })
                    .detach();
                })
        };

        let save: Rc<dyn Fn(&mut Window, &mut App) -> bool> = {
            let read_form = read_form.clone();
            let password = password.clone();
            let ssh_password = ssh_password.clone();
            let base_cfg = base_cfg.clone();
            let state = state.clone();
            Rc::new(move |window, app| {
                let values = read_form(app);
                let cfg = match assemble_config(base_cfg.clone(), &values, default_read_only) {
                    Ok(cfg) => cfg,
                    Err(message) => {
                        window.push_notification(Notification::error(message), app);
                        return false;
                    }
                };
                let password = password.read(app).value().to_string();
                let ssh_password = ssh_password.read(app).value().to_string();
                state.update(app, |state, cx| {
                    state.save_connection(
                        cfg,
                        Some(&password),
                        Some(&ssh_password),
                    );
                    cx.notify();
                });
                true
            })
        };

        dialog
            .title(if is_edit { t("编辑连接") } else { t("新建连接") })
            .w(px(460.))
            .footer(
                DialogFooter::new()
                    .child(test_button)
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-connection")
                            .icon(IconName::Close)
                            .label(t("取消"))
                            .on_click(|_, window, app| window.close_dialog(app)),
                    )
                    .child(
                        Button::new("save-connection")
                            .primary()
                            .icon(named_icon(gpui_kit::assets::IconName::Save))
                            .label(t("保存"))
                            .on_click({
                                let save = save.clone();
                                move |_, window, app| {
                                    if save(window, app) {
                                        window.close_dialog(app);
                                    }
                                }
                            }),
                    ),
            )
            .on_ok(move |_, window, app| save(window, app))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_xs().child(t("数据库类型")))
                            .child(kind_picker.clone()),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_xs().child(t("颜色")))
                            .child(color_picker.clone()),
                    )
                    .child(field(t("名称"), &name))
                    .child(field(t("主机"), &host))
                    .child(field(t("端口"), &port))
                    .child(field(t("用户名"), &user))
                    .child(field(t("密码"), &password))
                    .child(field(
                        if kind_picker.read(app).kind == DriverKind::Oracle {
                            t("服务名")
                        } else {
                            t("默认库")
                        },
                        &database,
                    ))
                    .child(field(t("分组"), &group))
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_xs().child(t("SSL 模式")))
                            .child(ssl_picker.clone()),
                    )
                    .child(ssh_toggle.clone())
                    .when(ssh_on, |form| {
                        form.child(field(t("跳板主机"), &ssh_host))
                            .child(field(t("跳板端口"), &ssh_port))
                            .child(field(t("跳板用户"), &ssh_user))
                            .child(field(t("跳板密码"), &ssh_password))
                            .child(field(t("私钥路径"), &ssh_key))
                    }),
            )
    });
}

/// 删除连接的二次确认。
pub fn open_delete_connection_dialog(
    state: Entity<AppState>,
    conn_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let name = state
        .read(cx)
        .entry(&conn_id)
        .map(|entry| entry.cfg.name.clone())
        .unwrap_or_else(|| conn_id.clone());
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let conn_id = conn_id.clone();
        alert
            .title(tr("删除连接「{name}」？", &[("name", &name)]))
            .description(t("配置与已保存的密码会一起删除，无法撤销。"))
            .confirm()
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t("删除"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(t("取消")),
            )
            .on_ok(move |_, _, app| {
                let conn_id = conn_id.clone();
                state.update(app, |state, cx| {
                    state.remove_connection(&conn_id);
                    cx.notify();
                });
                true
            })
    });
}

#[cfg(test)]
mod tests {
    use super::{
        FormValues, assemble_config, default_connection_name, is_auto_default_connection_name,
        next_connection_id, parse_port,
    };
    use crate::i18n::t;
    use std::collections::HashSet;
    use thinsql_core::model::{ConnectionConfig, DriverKind};

    #[test]
    fn port_rejects_invalid_and_out_of_range_values() {
        assert_eq!(parse_port("3306"), Ok(3306));
        assert_eq!(parse_port(" 5432 "), Ok(5432));
        assert!(parse_port("abc").is_err());
        assert!(parse_port("0").is_err(), "0 不是合法客户端端口");
        assert!(parse_port("70000").is_err(), "u16 溢出必须被拒绝");
    }

    #[test]
    fn connection_ids_are_unique_even_within_the_same_millisecond() {
        let ids: HashSet<String> = (0..1000).map(|_| next_connection_id()).collect();
        assert_eq!(ids.len(), 1000, "连接 id 不允许碰撞");
    }

    #[test]
    fn default_connection_name_follows_driver_kind() {
        assert_eq!(default_connection_name(DriverKind::MySql), t("本地 MySQL"));
        assert_eq!(
            default_connection_name(DriverKind::Postgres),
            t("本地 PostgreSQL")
        );
        assert_eq!(default_connection_name(DriverKind::Oracle), t("本地 Oracle"));
        assert!(is_auto_default_connection_name(t("本地 MySQL")));
        assert!(is_auto_default_connection_name(t("本地 PostgreSQL")));
        assert!(!is_auto_default_connection_name("我的库"));
    }

    fn form_values(name: &str, port: &str) -> FormValues {
        FormValues {
            agent_id: None,
            color: None,
            name: name.into(),
            host: "127.0.0.1".into(),
            port: port.into(),
            user: "root".into(),
            database: String::new(),
            group: String::new(),
            kind: DriverKind::MySql,
            ssl: thinsql_core::model::SslMode::Prefer,
            ssh_enabled: false,
            ssh_host: String::new(),
            ssh_port: "22".into(),
            ssh_user: String::new(),
            ssh_key_path: String::new(),
        }
    }

    #[test]
    fn assemble_config_rejects_invalid_port_and_blank_name() {
        assert!(assemble_config(None, &form_values("本地", "abc"), true).is_err());
        assert!(assemble_config(None, &form_values("本地", "0"), true).is_err());
        assert!(assemble_config(None, &form_values("   ", "3306"), true).is_err());
    }

    #[test]
    fn assemble_config_builds_new_connection_with_empty_database_cleared() {
        let mut values = form_values("本地 MySQL", "3307");
        values.database = String::new();
        let cfg = assemble_config(None, &values, true).expect("合法表单应能组装出配置");
        assert_eq!(cfg.port, 3307);
        assert_eq!(cfg.kind, DriverKind::MySql);
        assert_eq!(cfg.database, None, "空库名按未填处理");
    }

    #[test]
    fn assemble_config_new_connection_honors_default_read_only() {
        let values = form_values("本地", "3306");
        assert!(
            assemble_config(None, &values, false)
                .expect("合法表单应能组装出配置")
                .read_only
                == false,
            "设置关闭只读时新建连接不应只读"
        );
        assert!(
            assemble_config(None, &values, true)
                .expect("合法表单应能组装出配置")
                .read_only,
            "设置开启只读时新建连接应只读"
        );
    }

    #[test]
    fn assemble_config_keeps_existing_identity_when_editing() {
        let mut base = ConnectionConfig::new("c42", "旧名字", DriverKind::Postgres);
        base.port = 5432;
        base.read_only = true;
        let values = form_values("新名字", "6543");
        let cfg = assemble_config(Some(base), &values, false).expect("编辑模式应沿用原配置");
        assert_eq!(cfg.id, "c42", "编辑不能生成新 id");
        assert_eq!(cfg.name, "新名字");
        assert_eq!(cfg.kind, DriverKind::MySql);
        assert_eq!(cfg.port, 6543);
        assert!(cfg.read_only, "只读标记不能被表单丢失");
    }
}
