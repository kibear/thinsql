use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use thinsql_app::app_assets::AppAssets;
use thinsql_app::shell::Shell;
use thinsql_app::{perf, single_instance, theme};
#[cfg(target_os = "linux")]
use thinsql_app::platform_x11;

/// 打包元数据里的 icons/ 不会自动进运行时窗口；X11 任务栏读的是 WindowOptions.icon。
fn window_icon() -> Option<Arc<image::RgbaImage>> {
    let bytes = include_bytes!("../icons/256x256.png");
    match image::load_from_memory(bytes) {
        Ok(img) => Some(Arc::new(img.into_rgba8())),
        Err(err) => {
            tracing::warn!(error = %err, "加载窗口图标失败");
            None
        }
    }
}

fn window_options(settings: &thinsql_core::config::AppSettings) -> WindowOptions {
    use thinsql_core::config::{WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH};

    let s = settings.clone().clamped();
    let bounds = Bounds {
        origin: point(px(s.window_x), px(s.window_y)),
        size: size(px(s.window_width), px(s.window_height)),
    };
    let window_bounds = if s.window_maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };

    WindowOptions {
        window_bounds: Some(window_bounds),
        window_min_size: Some(size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT))),
        // Linux/X11 默认 Server SSD，不请求 Client 时系统仍画浅色标题栏，
        // TitleBar 只能画在下面，看起来顶栏还是白的。
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some("thinsql".into()),
        icon: window_icon(),
        ..TitleBar::window_options()
    }
}

fn main() {
    perf::mark_start();

    // mysql(ring) + oracledb(aws-lc-rs) 并存时 rustls 不会自动选后端，TLS 握手会失败。
    thinsql_core::ensure_rustls_crypto_provider();

    // 必须在读写配置之前抢锁：两个实例同时跑会互相覆盖配置文件
    let _instance = match single_instance::InstanceGuard::acquire(
        single_instance::InstanceGuard::default_path(),
    ) {
        Ok(guard) => guard,
        Err(err) => {
            // 第二个实例只输出错误信息：语言按配置（或系统 locale）解析，
            // 这里的配置读取是只读的，不影响主实例对配置文件的写入
            let language = thinsql_core::config::AppConfig::load().settings.language;
            thinsql_app::i18n::init(language.resolve());
            eprintln!("{err}");
            return;
        }
    };

    // 日志级别来自设置（对话框中改动在下次启动时生效）；环境变量优先，便于临时调试
    let config = thinsql_core::config::AppConfig::load();
    // 界面语言：按配置解析一次（跟随系统则探测 locale），重启后生效
    thinsql_app::i18n::init(config.settings.language.resolve());
    let level = config.settings.log_level.as_str();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| format!("thinsql_app={level},thinsql_core={level}").into()),
        )
        .init();

    // 图标是 SVG 资源，必须注册 AssetSource，否则 IconName 全部画不出来
    // （弹窗右上角的关闭按钮就是因此“看不见”）。
    // AppAssets = 默认 101 + 白名单 ExtraIcons（Database/Table/Save 等）。
    let settings = config.settings.clone();
    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            thinsql_app::actions::init(cx);
            theme::apply(&settings, cx);

            gpui_kit::open_window(window_options(&settings), cx, |window, cx| {
                #[cfg(target_os = "linux")]
                platform_x11::install_window_properties();

                Shell::build(window, cx)
            })
            .expect("failed to open window");
        });
}
