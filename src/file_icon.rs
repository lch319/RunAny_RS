//! 给「本地文件」的搜索结果取真图标（Windows shell 图标）。
//!
//! 走 `win32::icon_pixels`（`ExtractIconExW` / `SHGetFileInfoW`），拿到 RGBA 后
//! 直接包成 gpui 的 `RenderImage` 画出来，**不落盘**。
//!
//! 为什么要缓存：列表一次几十上百行、滚动时每帧都会问一次；不缓存就是每帧
//! 几十次 ExtractIcon 调用，滚起来必然卡。
//! 键的取法决定命中率：
//! - `.exe` / `.lnk` / `.ico`：按**路径**缓存（每个程序一个图标）
//! - 其它：按**后缀**缓存（`.pdf` 全用一个图标就够）

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{ImageSource, RenderImage};

thread_local! {
    /// `None` = 试过了但拿不到（别再重复试）
    static CACHE: RefCell<HashMap<String, Option<Arc<RenderImage>>>> =
        RefCell::new(HashMap::new());
}

/// 缓存上限：图标很小（32×32×4B），几百个也就几十 KB
const MAX_ENTRIES: usize = 400;

fn cache_key(path: &str) -> String {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "exe" | "lnk" | "ico" | "url" => format!("path:{path}"),
        "" => format!("path:{path}"),
        other => format!("ext:{other}"),
    }
}

/// 拿这个路径的图标（`size` 是逻辑边长，内部按 32px 取）。
pub fn image_for(path: &str) -> Option<Arc<RenderImage>> {
    let key = cache_key(path);
    if let Some(hit) = CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return hit;
    }
    let built = build(path);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MAX_ENTRIES {
            cache.clear();
        }
        cache.insert(key, built.clone());
    });
    built
}

fn build(path: &str) -> Option<Arc<RenderImage>> {
    let (width, height, rgba) = crate::win32::icon_pixels(path, 32)?;
    if width == 0 || height == 0 {
        return None;
    }
    // gpui 的 RenderImage 要的是 **BGRA**，而 icon_pixels 给的是 RGBA：
    // 不换通道的话图标颜色会整体偏（红蓝对调），看着像「图标不对」
    let mut rgba = rgba;
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, rgba)?;
    let frame = image::Frame::new(buffer);
    Some(Arc::new(RenderImage::new([frame])))
}

/// 直接给出可以塞进 `gpui::img(...)` 的源。
pub fn source_for(path: &str) -> Option<ImageSource> {
    image_for(path).map(ImageSource::Render)
}


