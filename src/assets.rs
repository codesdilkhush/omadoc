use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "icons/arrow-down.svg" => Some(include_bytes!("icons/arrow-down.svg")),
            "icons/arrow-up.svg" => Some(include_bytes!("icons/arrow-up.svg")),
            "icons/chevron-left.svg" => Some(include_bytes!("icons/chevron-left.svg")),
            "icons/chevron-right.svg" => Some(include_bytes!("icons/chevron-right.svg")),
            "icons/close.svg" => Some(include_bytes!("icons/close.svg")),
            "icons/document.svg" => Some(include_bytes!("icons/document.svg")),
            "icons/dots-vertical.svg" => Some(include_bytes!("icons/dots-vertical.svg")),
            "icons/fit-page.svg" => Some(include_bytes!("icons/fit-page.svg")),
            "icons/fit-width.svg" => Some(include_bytes!("icons/fit-width.svg")),
            "icons/folder.svg" => Some(include_bytes!("icons/folder.svg")),
            "icons/highlighter.svg" => Some(include_bytes!("icons/highlighter.svg")),
            "icons/moon.svg" => Some(include_bytes!("icons/moon.svg")),
            "icons/pointer.svg" => Some(include_bytes!("icons/pointer.svg")),
            "icons/rotate-left.svg" => Some(include_bytes!("icons/rotate-left.svg")),
            "icons/rotate.svg" => Some(include_bytes!("icons/rotate.svg")),
            "icons/search.svg" => Some(include_bytes!("icons/search.svg")),
            "icons/sidebar.svg" => Some(include_bytes!("icons/sidebar.svg")),
            "icons/sun.svg" => Some(include_bytes!("icons/sun.svg")),
            "icons/trash.svg" => Some(include_bytes!("icons/trash.svg")),
            "icons/zoom-in.svg" => Some(include_bytes!("icons/zoom-in.svg")),
            "icons/zoom-out.svg" => Some(include_bytes!("icons/zoom-out.svg")),
            _ => None,
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path == "icons" || path.is_empty() {
            Ok(vec![
                "icons/arrow-down.svg".into(),
                "icons/arrow-up.svg".into(),
                "icons/chevron-left.svg".into(),
                "icons/chevron-right.svg".into(),
                "icons/close.svg".into(),
                "icons/document.svg".into(),
                "icons/dots-vertical.svg".into(),
                "icons/fit-page.svg".into(),
                "icons/fit-width.svg".into(),
                "icons/folder.svg".into(),
                "icons/highlighter.svg".into(),
                "icons/moon.svg".into(),
                "icons/pointer.svg".into(),
                "icons/rotate-left.svg".into(),
                "icons/rotate.svg".into(),
                "icons/search.svg".into(),
                "icons/sidebar.svg".into(),
                "icons/sun.svg".into(),
                "icons/trash.svg".into(),
                "icons/zoom-in.svg".into(),
                "icons/zoom-out.svg".into(),
            ])
        } else {
            Ok(Vec::new())
        }
    }
}
