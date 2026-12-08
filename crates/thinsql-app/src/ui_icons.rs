//! 侧栏/工具栏图标映射：驱动品牌标与对象类型 Lucide 名。

use gpui_kit::component::{Icon, Sizable as _};
use thinsql_core::model::{DriverKind, ObjectKind};

/// 官方风格小品牌标（嵌入 SVG，固定品牌色）。
pub fn driver_brand_icon(kind: DriverKind) -> Icon {
    let bytes: &[u8] = match kind {
        DriverKind::MySql => include_bytes!("../assets/brands/mysql.svg"),
        DriverKind::Postgres => include_bytes!("../assets/brands/postgresql.svg"),
        DriverKind::Oracle => include_bytes!("../assets/brands/oracle.svg"),
    };
    Icon::default().data(bytes).small()
}

/// 侧栏 Kind / Object 节点图标（完整 catalog 名，需经 AppAssets ExtraIcons 挂载）。
pub fn object_kind_icon(kind: ObjectKind) -> gpui_kit::assets::IconName {
    use gpui_kit::assets::IconName;
    match kind {
        ObjectKind::Table => IconName::Table,
        ObjectKind::View => IconName::Eye,
        ObjectKind::MaterializedView => IconName::Database,
        ObjectKind::Procedure => IconName::Code,
        ObjectKind::Function => IconName::Sigma,
        ObjectKind::Sequence => IconName::ListOrdered,
        ObjectKind::Trigger => IconName::Zap,
        ObjectKind::Event => IconName::Clock,
    }
}

/// Schema / 库节点。
pub fn schema_icon() -> gpui_kit::assets::IconName {
    gpui_kit::assets::IconName::Database
}

/// 把 catalog IconName 收成可放进树行的 Icon。
pub fn named_icon(name: gpui_kit::assets::IconName) -> Icon {
    Icon::new(name).small()
}
