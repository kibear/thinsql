//! 应用图标资源：默认组件包 + 白名单 Lucide 扩展。
//!
//! 不引入 `AllAssets`，只嵌入工具栏/侧栏实际用到的额外 SVG。

use std::borrow::Cow;

use gpui_kit::assets::{icon_assets, Assets as ComponentAssets};
use gpui_kit::gpui::{AssetSource, Result, SharedString};

icon_assets!(
    ExtraIcons,
    [
        Database,
        Table,
        Save,
        Download,
        Upload,
        Server,
        Plug,
        Clock,
        ListFilter,
        Wand,
        Zap,
        Code,
        Binary,
        Braces,
        FileDown,
        Pencil,
        Trash,
        ListOrdered,
        Sigma,
    ]
);

/// ExtraIcons 优先，未命中再回退默认 101 个组件图标。
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = ComponentAssets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
