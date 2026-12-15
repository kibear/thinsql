//! 冷 slate 柔和配色：产品感、低视觉噪音、交互态弱对比。
//!
//! 主题模式/字体/字号来自应用设置，品牌色不随用户设置变化。
//! Dark/Light 共用蓝灰色相；选中与主按钮用淡洗底，避免高饱和跳色。

use gpui_kit::component::theme::{Colorize as _, Theme, ThemeColor, ThemeMode};
use gpui_kit::*;

use thinsql_core::config::{AppSettings, ThemeModePref};

/// 品牌色：降饱和冷蓝，暗底上不刺眼。
const PRIMARY: u32 = 0x6b8fd4;
const PRIMARY_HOVER: u32 = 0x5d81c4;
const PRIMARY_ACTIVE: u32 = 0x4f73b4;
const PRIMARY_FOREGROUND: u32 = 0x0b1220;
/// 选中描边：比主色更灰，避免亮蓝边跳色。
const PRIMARY_SOFT_BORDER: u32 = 0x5a7399;

/// Dark 冷 slate 表面。
const DARK_BG: u32 = 0x1a1d23;
const DARK_SURFACE: u32 = 0x22262e;
const DARK_MUTED: u32 = 0x2a303a;
const DARK_BORDER: u32 = 0x343b48;
const DARK_FG: u32 = 0xc8cdd6;
const DARK_MUTED_FG: u32 = 0x8b93a7;
const DARK_TABLE_HEAD_FG: u32 = 0xa8b0c0;

/// Light 同色相浅表面（避免 Default Light 皮）。
const LIGHT_BG: u32 = 0xf4f6f9;
const LIGHT_SURFACE: u32 = 0xeef1f6;
const LIGHT_MUTED: u32 = 0xe4e9f0;
const LIGHT_BORDER: u32 = 0xd0d7e2;
const LIGHT_FG: u32 = 0x2a3140;
const LIGHT_MUTED_FG: u32 = 0x5f6779;
const LIGHT_TABLE_HEAD_FG: u32 = 0x4a5366;

/// 界面圆角半径。
const RADIUS: f32 = 6.;

pub fn init(cx: &mut App) {
    apply(&AppSettings::default(), cx);
}

/// 按设置应用主题：Dark/Light 切换、字体家族与字号。
/// 品牌色与圆角保持应用自己的定义，不开放给用户配置。
pub fn apply(settings: &AppSettings, cx: &mut App) {
    let mode = match settings.theme_mode {
        ThemeModePref::Dark => ThemeMode::Dark,
        ThemeModePref::Light => ThemeMode::Light,
    };
    // Theme::change 会按模式重置整套配色，之后必须重新叠加品牌色 / 表面层
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        apply_brand_primary(&mut theme.colors);
        if matches!(settings.theme_mode, ThemeModePref::Dark) {
            apply_dark_surfaces(&mut theme.colors);
        } else {
            apply_light_surfaces(&mut theme.colors);
        }
        theme.radius = px(RADIUS);
        theme.font_size = px(settings.font_size);
        theme.mono_font_size = px(settings.mono_font_size);
        if let Some(family) = settings.font_family_override() {
            theme.font_family = family.into();
        }
        if let Some(family) = settings.mono_font_family_override() {
            theme.mono_font_family = family.into();
        }
    });
}

/// 主色与 button_primary 族必须一起写：只改 primary 不会带动按钮。
fn apply_brand_primary(colors: &mut ThemeColor) {
    let primary: Hsla = rgb(PRIMARY).into();
    let hover: Hsla = rgb(PRIMARY_HOVER).into();
    let active: Hsla = rgb(PRIMARY_ACTIVE).into();
    let on_primary: Hsla = rgb(PRIMARY_FOREGROUND).into();
    let soft_border: Hsla = rgb(PRIMARY_SOFT_BORDER).into();

    colors.primary = primary;
    colors.primary_hover = hover;
    colors.primary_active = active;
    colors.primary_foreground = on_primary;

    colors.button_primary = primary;
    colors.button_primary_hover = hover;
    colors.button_primary_active = active;
    colors.button_primary_foreground = on_primary;

    colors.sidebar_primary = primary;
    colors.sidebar_primary_foreground = on_primary;

    // table_active 跟 table_hover 走同一色；真正悬停观感以 tokens.table_hover 为准
    // （results 选中行也画这个 token，避免和未选中悬停两套效果）
    let hover_fill = primary.opacity(0.14);
    colors.selection = primary.opacity(0.16);
    colors.list_hover = hover_fill;
    colors.list_active = hover_fill;
    colors.list_active_border = soft_border.opacity(0.55);
    colors.table_hover = hover_fill;
    colors.table_active = hover_fill;
    colors.table_active_border = soft_border.opacity(0.55);
    colors.list_highlight_foreground = primary;
}

/// 冷 slate：主底 → 抬高层 → 凹陷 → 边框。
fn apply_dark_surfaces(colors: &mut ThemeColor) {
    apply_surfaces(
        colors,
        Surfaces {
            bg: DARK_BG,
            surface: DARK_SURFACE,
            muted: DARK_MUTED,
            border: DARK_BORDER,
            fg: DARK_FG,
            muted_fg: DARK_MUTED_FG,
            head_fg: DARK_TABLE_HEAD_FG,
            dark: true,
        },
    );
}

/// Light 镜像同一色相，避免默认浅色皮。
fn apply_light_surfaces(colors: &mut ThemeColor) {
    apply_surfaces(
        colors,
        Surfaces {
            bg: LIGHT_BG,
            surface: LIGHT_SURFACE,
            muted: LIGHT_MUTED,
            border: LIGHT_BORDER,
            fg: LIGHT_FG,
            muted_fg: LIGHT_MUTED_FG,
            head_fg: LIGHT_TABLE_HEAD_FG,
            dark: false,
        },
    );
}

struct Surfaces {
    bg: u32,
    surface: u32,
    muted: u32,
    border: u32,
    fg: u32,
    muted_fg: u32,
    head_fg: u32,
    dark: bool,
}

fn apply_surfaces(colors: &mut ThemeColor, s: Surfaces) {
    let bg: Hsla = rgb(s.bg).into();
    let surface: Hsla = rgb(s.surface).into();
    let muted: Hsla = rgb(s.muted).into();
    let border: Hsla = rgb(s.border).into();
    let fg: Hsla = rgb(s.fg).into();
    let muted_fg: Hsla = rgb(s.muted_fg).into();
    let head_fg: Hsla = rgb(s.head_fg).into();

    colors.background = bg;
    colors.table = bg;
    colors.accordion = bg;
    colors.list = bg;

    colors.sidebar = surface;
    colors.tab_bar = surface;
    colors.tab_bar_segmented = surface;
    colors.tab_active = bg;
    colors.title_bar = surface;
    colors.status_bar = surface;
    colors.popover = surface;
    colors.group_box = surface;
    colors.list_head = muted.opacity(0.4);
    colors.table_head = muted.opacity(0.4);
    colors.list_even = muted.opacity(0.35);
    colors.table_even = muted.opacity(0.35);

    colors.border = border;
    colors.sidebar_border = border;
    colors.title_bar_border = border;
    colors.status_bar_border = border;
    colors.window_border = border;
    colors.table_row_border = border.opacity(0.7);
    colors.input = border;

    colors.muted = muted;
    colors.secondary = muted;
    if s.dark {
        colors.secondary_hover = muted.lighten(0.04);
        colors.secondary_active = muted.darken(0.06);
        colors.button_hover = muted.lighten(0.05);
        colors.button_active = muted.darken(0.05);
        colors.button_secondary_hover = muted.lighten(0.05);
        colors.button_secondary_active = muted.darken(0.05);
    } else {
        colors.secondary_hover = muted.darken(0.03);
        colors.secondary_active = muted.darken(0.06);
        colors.button_hover = muted.darken(0.03);
        colors.button_active = muted.darken(0.06);
        colors.button_secondary_hover = muted.darken(0.03);
        colors.button_secondary_active = muted.darken(0.06);
    }
    // accent 作悬停底（muted 族），不用高饱和蓝
    colors.accent = muted;
    colors.accent_foreground = fg;
    colors.sidebar_accent = muted;
    colors.sidebar_accent_foreground = fg;

    colors.foreground = fg;
    colors.popover_foreground = fg;
    colors.group_box_foreground = fg;
    colors.sidebar_foreground = fg;
    colors.secondary_foreground = fg;
    colors.tab_active_foreground = fg;
    colors.caret = fg;

    colors.muted_foreground = muted_fg;
    colors.tab_foreground = muted_fg;
    colors.table_head_foreground = head_fg;
    colors.table_foot_foreground = muted_fg;

    colors.button = muted;
    colors.button_foreground = fg;
    colors.button_secondary = muted;
    colors.button_secondary_foreground = fg;

    colors.ring = muted_fg;
}
