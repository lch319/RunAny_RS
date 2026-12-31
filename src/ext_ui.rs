//! 扩展的「结果卡片 / 自绘面板」窗口（`runany.showUI` / `runany.showText` / `runany.showImage`）。
//!
//! 以前扩展只能弹一个纯文本小气泡（`hint::show_result`），行数、字数都被截断、不能点也不能输入。
//! 这里用 GPUI 画一张真正的结果卡片：
//!
//! - 文档就是一个 JSON 对象（`{ title, icon, subtitle, accent, width, maxHeight, position,
//!   closeOnBlur, blocks: [...], actions: {...} }`），`blocks` 里放块（heading / text / markdown /
//!   code / kv / list / buttons / input / toggle / select / progress / badges / image /
//!   table / divider / spacer / row / col / box）。
//! - `actions` 里的动作分两类：**原生动作**（copy / paste / openUrl / openPath / close）由卡片直接做；
//!   其余（或 `{kind:"event"}`）会把 `{action, values}` 回传给扩展脚本重新跑一遍（脚本里读
//!   `runany.ui.event`），脚本再调 `runany.showUI(新文档)` 就能刷新卡片 —— 无状态、简单、
//!   不会因为脚本结束而失效。
//! - 不抢系统焦点时也能关闭：`closeOnBlur`（默认 true）失焦就收起；Esc 也收起。
//! - 旧的结果气泡（`after: "preview-result"`）现在也走这张卡片（`show_result`），
//!   自动识别 Markdown / JSON，并附带「复制 / 关闭」按钮。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, img, point, px, relative, AnyElement, AnyWindowHandle, App, AppContext, Bounds,
    ClickEvent, Context, CursorStyle, ElementId, Entity, FontStyle, FontWeight, HighlightStyle, ImageSource, IntoElement, MouseButton, ObjectFit, Render, RenderImage, Rgba,
    ScrollHandle, SharedString, StyledText, Window, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowKind, WindowOptions,
};

use crate::theme;
use crate::win32;

const DEFAULT_WIDTH: f32 = 400.0;
const MAX_WIDTH: f32 = 900.0;
const MIN_WIDTH: f32 = 260.0;
const DEFAULT_MAX_HEIGHT: f32 = 600.0;
const MAX_HEIGHT_LIMIT: f32 = 1000.0;
const HEADER_H: f32 = 52.0;
/// 没有副标题的单行标题栏高度，比双行标题栏更紧凑。
const HEADER_H_COMPACT: f32 = 40.0;
const BODY_PAD: f32 = 16.0;
const BODY_GAP: f32 = 10.0;
const MIN_WINDOW_W: f32 = 300.0;
const MIN_WINDOW_H: f32 = 180.0;
const BAR_THICK: f32 = 6.0;
const BAR_HIT: f32 = 12.0;
const BAR_MIN_THUMB: f32 = 22.0;
/// 卡片根元素的圆角（也是窗口区域裁剪半径，保证两者对齐）。
const CARD_RADIUS: f32 = 14.0;

#[derive(Clone, Copy)]
struct ScrollBarMetrics {
    inset: f32,
    v_track_h: f32,
    v_thumb_h: f32,
    v_top: f32,
    h_track_w: f32,
    h_thumb_w: f32,
    h_left: f32,
    max_x: f32,
    max_y: f32,
    show_x: bool,
    show_y: bool,
}

// ---------------------------------------------------------------------------
// 颜色：主题令牌 + 语义色
// ---------------------------------------------------------------------------

fn rgba(hex: u32) -> Rgba {
    gpui::rgba(hex)
}

fn tone_rgba(tone: &str) -> Rgba {
    match tone.trim().to_ascii_lowercase().as_str() {
        "muted" | "secondary" | "dim" => theme::text_secondary(),
        "faint" | "tertiary" => theme::ui_text_tertiary(),
        "accent" | "primary" | "blue" | "info" => theme::accent(),
        "success" | "ok" | "green" => rgba(0x12b886f0),
        "warn" | "warning" | "amber" | "yellow" => rgba(0xe8a33df5),
        "danger" | "error" | "red" => theme::danger(),
        "purple" | "violet" => rgba(0x7c5cd6f5),
        _ => theme::text_primary(),
    }
}

fn tint(color: Rgba, alpha: f32) -> Rgba {
    let mut tinted = color;
    tinted.alpha = alpha.clamp(0.0, 1.0);
    tinted
}

/// 把 MioClip 风格的图标名映射到内置线性 SVG；不认识的仍按文本/emoji 渲染。
fn icon_svg_path(name: &str) -> Option<&'static str> {
    let key = name.trim().to_ascii_lowercase().replace('_', "-");
    match key.as_str() {
        "volume" | "volume2" | "volume-2" | "speaker" | "speak" | "sound" => Some("icons/volume2.svg"),
        "copy" | "clipboard" | "content-copy" => Some("icons/copy.svg"),
        "x" | "close" | "clear" => Some("icons/x.svg"),
        "trash" | "trash-2" | "delete" => Some("icons/trash.svg"),
        "settings" | "gear" | "cog" => Some("icons/gear.svg"),
        "chevron-down" | "chevron" | "down" => Some("icons/chevron-down.svg"),
        "chevron-right" | "right" => Some("icons/chevron-right.svg"),
        "plus" | "add" => Some("icons/plus.svg"),
        "grip" | "grip-vertical" | "drag" => Some("icons/grip.svg"),
        "refresh" | "retry" | "reload" => Some("icons/refresh.svg"),
        "play" => Some("icons/play.svg"),
        "pin" => Some("icons/pin.svg"),
        "check" => Some("icons/check.svg"),
        _ => None,
    }
}

fn icon_glyph(name: &str, color: Rgba, size: f32) -> AnyElement {
    if let Some(path) = icon_svg_path(name) {
        return gpui::svg()
            .path(path)
            .size(px(size))
            .flex_none()
            .text_color(color)
            .into_any_element();
    }
    let glyph = name.trim();
    let fallback = if glyph.is_empty() { "•" } else { glyph };
    div()
        .flex_none()
        .text_size(px(size))
        .line_height(px(size + 2.0))
        .text_color(color)
        .child(fallback.to_string())
        .into_any_element()
}

/// 读窗口/文档级布尔选项：优先 `window.<key>`，兼容顶层 `<key>`。
fn window_flag(doc: &serde_json::Value, key: &str, default: bool) -> bool {
    doc.get("window")
        .and_then(|w| w.get(key))
        .and_then(|v| v.as_bool())
        .or_else(|| doc.get(key).and_then(|v| v.as_bool()))
        .unwrap_or(default)
}

fn window_num(doc: &serde_json::Value, key: &str, default: f32) -> f32 {
    doc.get("window")
        .and_then(|w| w.get(key))
        .and_then(|v| v.as_f64())
        .or_else(|| doc.get(key).and_then(|v| v.as_f64()))
        .map(|v| v as f32)
        .unwrap_or(default)
}

fn window_value<'a>(doc: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    doc.get("window")
        .and_then(|w| w.get(key))
        .or_else(|| doc.get(key))
}

fn window_str<'a>(doc: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    window_value(doc, key).and_then(|v| v.as_str())
}

/// 窗口是否允许拖拽调整大小。
/// `window.resize: "fixed" | "resizable"` 为主，兼容 `window.resizable: bool`
/// 与 `window.fixedSize: true`。
fn window_resizable(doc: &serde_json::Value) -> bool {
    if let Some(value) = window_value(doc, "resize") {
        match value {
            serde_json::Value::Bool(flag) => return *flag,
            serde_json::Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "fixed" | "none" | "locked" | "no" | "false" | "off" => return false,
                "resizable" | "free" | "both" | "yes" | "true" | "on" => return true,
                _ => {}
            },
            _ => {}
        }
    }
    if window_flag(doc, "fixedSize", false) || window_flag(doc, "fixed", false) {
        return false;
    }
    window_flag(doc, "resizable", true)
}

/// 窗口缩放时内容是否跟随宽度自适应重排（默认 true）。
/// 设为 false / `window.contentMode: "fixed"` 时内容保持 `window.contentWidth` 固定宽度，
/// 放不下就出水平滚动条。
fn window_responsive(doc: &serde_json::Value) -> bool {
    for key in ["responsive", "reflow", "fitWidth"] {
        if let Some(value) = window_value(doc, key).and_then(|v| v.as_bool()) {
            return value;
        }
    }
    if let Some(mode) = window_str(doc, "contentMode") {
        match mode.trim().to_ascii_lowercase().as_str() {
            "fixed" | "scroll" | "static" | "locked" => return false,
            _ => {}
        }
    }
    true
}

/// 固定内容宽度（responsive=false 时生效），默认取文档 width。
fn window_content_width(doc: &serde_json::Value) -> f32 {
    window_num(doc, "contentWidth", doc_width(doc)).clamp(160.0, 2000.0)
}

/// 返回 (水平滚动, 垂直滚动)。默认两个方向都开启，内容没溢出时滚动条会自动隐藏。
fn window_scroll_axes(doc: &serde_json::Value) -> (bool, bool) {
    let mut horizontal = true;
    let mut vertical = true;
    if let Some(value) = window_value(doc, "scrollbars").or_else(|| window_value(doc, "scroll")) {
        match value {
            serde_json::Value::Bool(flag) => {
                horizontal = *flag;
                vertical = *flag;
            }
            serde_json::Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "none" | "off" | "hidden" | "false" | "no" => {
                    horizontal = false;
                    vertical = false;
                }
                "x" | "horizontal" | "h" => {
                    horizontal = true;
                    vertical = false;
                }
                "y" | "vertical" | "v" => {
                    horizontal = false;
                    vertical = true;
                }
                _ => {}
            },
            _ => {}
        }
    }
    if let Some(flag) = window_value(doc, "scrollX")
        .or_else(|| window_value(doc, "horizontalScroll"))
        .and_then(|v| v.as_bool())
    {
        horizontal = flag;
    }
    if let Some(flag) = window_value(doc, "scrollY")
        .or_else(|| window_value(doc, "verticalScroll"))
        .and_then(|v| v.as_bool())
    {
        vertical = flag;
    }
    (horizontal, vertical)
}

fn collect_doc_text(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => {
            if !text.trim().is_empty() {
                out.push(text.clone());
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_doc_text(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for key in ["title", "subtitle", "text", "label", "description"] {
                if let Some(text) = map.get(key).and_then(|v| v.as_str()) {
                    if !text.trim().is_empty() {
                        out.push(text.to_string());
                    }
                }
            }
            if let Some(value) = map.get("value") {
                if !value.is_object() && !value.is_array() {
                    let text = value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string());
                    if !text.trim().is_empty() {
                        out.push(text);
                    }
                }
            }
            for key in ["blocks", "items", "rows", "children", "content"] {
                if let Some(child) = map.get(key) {
                    collect_doc_text(child, out);
                }
            }
        }
        _ => {}
    }
}

fn doc_plain_text(doc: &serde_json::Value) -> String {
    let mut lines = Vec::new();
    if let Some(title) = doc.get("title").and_then(|v| v.as_str()) {
        if !title.trim().is_empty() {
            lines.push(title.trim().to_string());
        }
    }
    if let Some(blocks) = doc.get("blocks") {
        collect_doc_text(blocks, &mut lines);
    }
    if let Some(footer) = doc.get("footer").and_then(|v| v.as_str()) {
        if !footer.trim().is_empty() {
            lines.push(footer.trim().to_string());
        }
    }
    lines.join("\n")
}

fn window_state_file(ext_id: &str) -> Option<std::path::PathBuf> {
    if ext_id.trim().is_empty() {
        return None;
    }
    Some(crate::extensions::data_dir_of(ext_id).join("window-state.json"))
}

fn load_window_state(ext_id: &str) -> Option<((i32, i32, i32, i32), bool)> {
    let path = window_state_file(ext_id)?;
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let x = value.get("x")?.as_i64()? as i32;
    let y = value.get("y")?.as_i64()? as i32;
    let w = value.get("w")?.as_i64()? as i32;
    let h = value.get("h")?.as_i64()? as i32;
    let pinned = value.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
    if w < 80 || h < 60 {
        return None;
    }
    Some(((x, y, w, h), pinned))
}

fn save_window_state(ext_id: &str, rect: (i32, i32, i32, i32), pinned: bool, remember: bool) {
    if !remember {
        return;
    }
    let Some(path) = window_state_file(ext_id) else {
        return;
    };
    let payload = serde_json::json!({
        "x": rect.0,
        "y": rect.1,
        "w": rect.2,
        "h": rect.3,
        "pinned": pinned,
    });
    if let Ok(text) = serde_json::to_string_pretty(&payload) {
        let _ = std::fs::write(path, text);
    }
}

fn accent_by_name(name: &str) -> Rgba {
    match name.trim().to_ascii_lowercase().as_str() {
        "green" | "success" => rgba(0x12b886f0),
        "amber" | "warn" | "orange" => rgba(0xe8a33df5),
        "red" | "danger" => rgba(0xe5484df0),
        "purple" => rgba(0x7c5cd6f5),
        "pink" => rgba(0xe0628ff0),
        "gray" | "grey" => theme::text_secondary(),
        _ => theme::accent(),
    }
}

fn mono_family() -> SharedString {
    "Consolas".into()
}

fn short_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}


// ---------------------------------------------------------------------------
// 文档测量（GPUI 窗口大小要提前算好，渲染里按 SIZE 排版）
// ---------------------------------------------------------------------------

fn text_units(text: &str) -> f32 {
    // 粗估宽度：CJK 字符记 2，其余记 1
    text.chars()
        .map(|ch| if (ch as u32) > 0x2E80 { 2.0 } else { 1.0 })
        .sum()
}

fn wrap_lines(text: &str, width: f32, font_size: f32) -> usize {
    let per_line = (width / (font_size * 0.52)).max(8.0);
    let mut lines = 0usize;
    for line in text.split('\n') {
        let units = text_units(line);
        lines += ((units / per_line).ceil() as usize).max(1);
    }
    lines.max(1)
}

fn doc_width(doc: &serde_json::Value) -> f32 {
    doc.get("width")
        .or_else(|| doc.get("window").and_then(|w| w.get("width")))
        .and_then(|v| v.as_f64())
        .map(|v| v as f32)
        .unwrap_or(DEFAULT_WIDTH)
        .clamp(MIN_WIDTH, MAX_WIDTH)
}

fn doc_max_height(doc: &serde_json::Value) -> f32 {
    doc.get("maxHeight")
        .or_else(|| doc.get("window").and_then(|w| w.get("maxHeight")))
        .and_then(|v| v.as_f64())
        .map(|v| v as f32)
        .unwrap_or(DEFAULT_MAX_HEIGHT)
        .clamp(120.0, MAX_HEIGHT_LIMIT)
}

fn est_block_height(block: &serde_json::Value, width: f32) -> f32 {
    let inner = (width - BODY_PAD * 2.0).max(120.0);
    let kind = block.get("type").and_then(|v| v.as_str()).unwrap_or("text");
    match kind {
        "heading" => match block.get("level").and_then(|v| v.as_u64()).unwrap_or(2) {
            1 => 28.0,
            3 => 20.0,
            _ => 24.0,
        },
        "text" => {
            let text = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let size = block
                .get("size")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(12.5);
            wrap_lines(text, inner, size) as f32 * (size * 1.6) + 2.0
        }
        "markdown" => {
            let text = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
            est_markdown_height(text, inner)
        }
        "code" => {
            let text = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
            (text.lines().count().max(1) as f32) * 17.5 + 46.0
        }
        "kv" => {
            let count = block
                .get("items")
                .and_then(|v| v.as_array())
                .map(|list| list.len())
                .or_else(|| {
                    block
                        .get("pairs")
                        .and_then(|v| v.as_object())
                        .map(|map| map.len())
                })
                .unwrap_or(1);
            count as f32 * 25.0
        }
        "list" => block
            .get("items")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let has_sub = item
                            .get("subtitle")
                            .and_then(|v| v.as_str())
                            .map(|text| !text.is_empty())
                            .unwrap_or(false);
                        if has_sub { 50.0 } else { 38.0 }
                    })
                    .sum()
            })
            .unwrap_or(38.0),
        "buttons" => {
            let count = block
                .get("items")
                .and_then(|v| v.as_array())
                .map(|items| items.len())
                .unwrap_or(1)
                .max(1);
            let per_row = ((inner + 8.0) / 104.0).floor().max(1.0) as usize;
            let rows = count.div_ceil(per_row);
            rows as f32 * 42.0
        }
        "button" => 36.0,
        "input" => {
            if block.get("label").and_then(|v| v.as_str()).map(|t| !t.is_empty()).unwrap_or(false) {
                52.0
            } else {
                36.0
            }
        }
        "toggle" => {
            let has_desc = block
                .get("description")
                .and_then(|v| v.as_str())
                .map(|t| !t.is_empty())
                .unwrap_or(false);
            if has_desc { 50.0 } else { 40.0 }
        }
        "select" | "tabs" => {
            if block.get("label").and_then(|v| v.as_str()).map(|t| !t.is_empty()).unwrap_or(false) {
                56.0
            } else {
                38.0
            }
        }
        "progress" => {
            if block.get("label").and_then(|v| v.as_str()).map(|t| !t.is_empty()).unwrap_or(false) {
                42.0
            } else {
                26.0
            }
        }
        "alert" | "callout" => {
            let text = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let has_title = block
                .get("title")
                .and_then(|v| v.as_str())
                .map(|t| !t.is_empty())
                .unwrap_or(false);
            wrap_lines(text, inner - 42.0, 11.5) as f32 * 18.0
                + if has_title { 20.0 } else { 0.0 }
                + 22.0
        }
        "stats" | "stat" => {
            let count = block
                .get("items")
                .and_then(|v| v.as_array())
                .map(|items| items.len())
                .unwrap_or(1)
                .max(1);
            let per_row = ((inner + 8.0) / 116.0).floor().max(1.0) as usize;
            let rows = count.div_ceil(per_row);
            rows as f32 * 76.0 + (rows.saturating_sub(1)) as f32 * 8.0
        }
        "grid" | "cards" => {
            let count = block
                .get("items")
                .and_then(|v| v.as_array())
                .map(|items| items.len())
                .unwrap_or(0)
                .max(1);
            let cols = block
                .get("columns")
                .or_else(|| block.get("cols"))
                .and_then(|v| v.as_u64())
                .unwrap_or(2)
                .clamp(1, 6) as usize;
            let rows = count.div_ceil(cols.max(1));
            rows as f32 * 74.0 + (rows.saturating_sub(1)) as f32 * 8.0
        }
        "badges" => 26.0,
        "image" => {
            let fixed = block.get("height").and_then(|v| v.as_f64()).map(|v| v as f32);
            let caption = block
                .get("caption")
                .and_then(|v| v.as_str())
                .map(|t| !t.is_empty())
                .unwrap_or(false) as i32 as f32
                * 18.0;
            fixed.unwrap_or(180.0) + caption + 4.0
        }
        "table" => {
            let rows = block
                .get("rows")
                .and_then(|v| v.as_array())
                .map(|list| list.len())
                .unwrap_or(1);
            // 实测：表头约 28，每行约 29（py 6 + 11.5px 文字行高），再加边框 2。
            (rows as f32 + 1.0) * 29.0 + 2.0
        }
        "divider" => {
            if block.get("label").and_then(|v| v.as_str()).map(|t| !t.trim().is_empty()).unwrap_or(false) {
                18.0
            } else {
                9.0
            }
        }
        "spacer" => block.get("height").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32,
        "group" => {
            let collapsed = block.get("collapsed").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut height = 42.0;
            if !collapsed {
                let children = block
                    .get("children")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let gap = block.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32;
                height += children
                    .iter()
                    .map(|child| est_block_height(child, inner - 24.0))
                    .sum::<f32>()
                    + gap * children.len().saturating_sub(1) as f32
                    + 14.0;
            }
            height
        }
        "row" => block
            .get("children")
            .and_then(|v| v.as_array())
            .map(|children| {
                children
                    .iter()
                    .map(|child| est_block_height(child, inner / children.len().max(1) as f32))
                    .fold(0.0f32, f32::max)
            })
            .unwrap_or(20.0),
        "col" | "box" => {
            let children = block
                .get("children")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let gap = block.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32;
            let pad = if kind == "box" {
                block
                    .get("padding")
                    .or_else(|| block.get("pad"))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(10.0) as f32
                    * 2.0
                    + if block.get("title").and_then(|v| v.as_str()).map(|t| !t.is_empty()).unwrap_or(false) {
                        20.0
                    } else {
                        0.0
                    }
            } else {
                block
                    .get("padding")
                    .or_else(|| block.get("pad"))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32
                    * 2.0
            };
            children
                .iter()
                .map(|child| est_block_height(child, inner - pad))
                .sum::<f32>()
                + gap * children.len().saturating_sub(1) as f32
                + pad
        }
        _ => 24.0,
    }
}

fn est_markdown_height(text: &str, width: f32) -> f32 {
    let mut height = 0.0f32;
    let mut in_code = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            height += 8.0;
            continue;
        }
        if in_code {
            height += 17.5;
            continue;
        }
        if trimmed.is_empty() {
            height += 6.0;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("### ") {
            height += 22.0 + wrap_lines(rest, width, 13.0) as f32 * 4.0;
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            height += 26.0 + wrap_lines(rest, width, 14.5) as f32 * 4.0;
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            height += 30.0 + wrap_lines(rest, width, 16.5) as f32 * 4.0;
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("> ") {
            height += wrap_lines(trimmed, width, 12.5) as f32 * 19.5 + 1.0;
        } else {
            height += wrap_lines(trimmed, width, 12.5) as f32 * 19.5 + 4.0;
        }
    }
    height.max(19.5)
}

/// 卡片整体逻辑尺寸 `(宽, 高)`。
fn measure_doc(doc: &serde_json::Value) -> (f32, f32) {
    let width = doc_width(doc);
    let max_h = doc_max_height(doc);
    let header = if window_flag(doc, "showHeader", true) {
        if str_at(doc, "subtitle").trim().is_empty() {
            HEADER_H_COMPACT
        } else {
            HEADER_H
        }
    } else if window_flag(doc, "movable", true) || window_flag(doc, "showPin", true) {
        22.0
    } else {
        8.0
    };
    let blocks = doc
        .get("blocks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut content = 0.0f32;
    for (index, block) in blocks.iter().enumerate() {
        if index > 0 {
            content += BODY_GAP;
        }
        content += est_block_height(block, width);
    }
    let header_block_h = doc
        .get("header")
        .filter(|value| value.is_object())
        .map(|header| est_block_height(header, (width - 28.0).max(120.0)) + 18.0)
        .unwrap_or(0.0);
    let footer = doc
        .get("footer")
        .and_then(|v| v.as_str())
        .map(|t| !t.trim().is_empty())
        .unwrap_or(false) as i32 as f32
        * 22.0;
    let min_h = window_num(doc, "minHeight", 0.0).max(72.0);
    let max_h = max_h.max(min_h);
    let height = (header + 12.0 + header_block_h + content + BODY_PAD + footer).max(min_h).min(max_h);
    (width, height)
}

// ---------------------------------------------------------------------------
// 宿主窗口状态
// ---------------------------------------------------------------------------

struct Host {
    handle: AnyWindowHandle,
    /// 强类型实体句柄：拿它才能在异步任务里读写 `ExtUiView` 的字段
    entity: Entity<ExtUiView>,
    hwnd: Option<isize>,
    scale: f32,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = RefCell::new(None);
    static SIZE: RefCell<(f32, f32)> = const { RefCell::new((DEFAULT_WIDTH, 300.0)) };
    /// 用户手动关闭卡片（失焦 / Esc / 关闭按钮）时正在运行的那一轮 token：
    /// 之后迟到的实时刷新和最终结果不能再把窗口重新弹出来。
    static CLOSED_RUN_TOKEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 卡片被用户关掉后，丢弃这一轮运行后续的界面更新（脚本仍在后台自然结束）。
pub(crate) fn mark_run_closed(token: u64) {
    if token != 0 {
        CLOSED_RUN_TOKEN.with(|slot| slot.set(token));
    }
}

pub(crate) fn is_run_closed(token: u64) -> bool {
    token != 0 && CLOSED_RUN_TOKEN.with(|slot| slot.get()) == token
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_run_token() -> u64 {
    RUN_SEQ.fetch_add(1, Ordering::SeqCst)
}

fn speak_async(text: String) {
    let text = text.trim().to_string();
    if text.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let _ = crate::ext_sys::speak(&text, 0, 100);
    });
}

fn play_audio_url_async(url: String) {
    let url = url.trim().to_string();
    if url.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        use std::hash::{Hash, Hasher};
        let Ok((status, bytes, _)) =
            win32::http_request(&url, "GET", "", None, 10000, 8 * 1024 * 1024)
        else {
            return;
        };
        if !(200..300).contains(&status) || bytes.is_empty() {
            return;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        url.hash(&mut hasher);
        let path = std::env::temp_dir().join(format!(
            "runany_ext_tts_{:x}.mp3",
            hasher.finish()
        ));
        if std::fs::write(&path, &bytes).is_err() {
            return;
        }
        let _ = win32::audio_play_file(&path.display().to_string());
    });
}

fn flash_active(app: &mut App, message: &str, tone: &str) {
    let label = match tone.trim().to_ascii_lowercase().as_str() {
        "danger" | "error" | "red" => format!("⚠ {message}"),
        _ => message.to_string(),
    };
    let entity = HOST.with(|host| host.borrow().as_ref().map(|host| host.entity.clone()));
    if let Some(entity) = entity {
        let _ = entity.update(app, |view, cx| view.flash(&label, cx));
    }
}

pub(crate) fn apply_live_update(
    app: &mut App,
    ext: &crate::extensions::Extension,
    params: &BTreeMap<String, String>,
    snapshot: &crate::extensions::SelectionSnapshot,
    run_token: u64,
    update: crate::ext_js::LiveUiUpdate,
) {
    match update {
        crate::ext_js::LiveUiUpdate::Doc(doc) => {
            show_doc_for_run(app, ext, params, snapshot, doc, Some(run_token));
        }
        crate::ext_js::LiveUiUpdate::Toast { message, tone } => {
            flash_active(app, &message, &tone);
        }
    }
}

/// 新一轮顶层运行开始时占用当前卡片窗口：让旧运行的实时刷新和收尾结果自动失效。
pub fn claim_live_run(cx: &mut App, run_token: u64) {
    let entity = HOST.with(|host| host.borrow().as_ref().map(|host| host.entity.clone()));
    if let Some(entity) = entity {
        let _ = entity.update(cx, |view, cx| {
            view.live_token = run_token;
            view.busy = false;
            cx.notify();
        });
    }
}

/// 旧的脚本运行是否已经被用户的新交互取代。
pub fn is_stale_run_token(cx: &mut App, run_token: u64) -> bool {
    let entity = HOST.with(|host| {
        host.borrow()
            .as_ref()
            .map(|host| host.entity.clone())
    });
    match entity {
        Some(entity) => {
            let current = entity.read(cx).live_token;
            current != 0 && current != run_token
        }
        None => false,
    }
}

/// 是否已有扩展卡片窗口开着。
pub fn is_open() -> bool {
    HOST.with(|host| host.borrow().is_some())
}

/// 关掉扩展卡片窗口（如果有）。
pub fn close(cx: &mut App) {
    let handle = HOST.with(|host| host.borrow_mut().take().map(|host| host.handle));
    if let Some(handle) = handle {
        let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
    }
}

struct Anchor {
    cursor: (f32, f32),
    screen: (f32, f32, f32, f32),
}

fn current_anchor(cx: &mut App) -> Anchor {
    let (cursor_pos, screen, _scale) = crate::cursor::anchor(cx);
    Anchor {
        cursor: (f32::from(cursor_pos.x), f32::from(cursor_pos.y)),
        screen: (
            f32::from(screen.origin.x),
            f32::from(screen.origin.y),
            f32::from(screen.size.width),
            f32::from(screen.size.height),
        ),
    }
}

fn place_window(hwnd: isize, width: f32, height: f32, scale: f32, position: &str, anchor: &Anchor) {
    let (base_x, base_y) = anchor.cursor;
    let (screen_x, screen_y, screen_w, screen_h) = anchor.screen;
    let (mut x, mut y) = if position.eq_ignore_ascii_case("center") {
        (screen_x + (screen_w - width) / 2.0, screen_y + (screen_h - height) / 2.0)
    } else {
        // 贴在鼠标右下；靠右/靠下放不下就翻到左边/上边
        let mut x = base_x + 12.0;
        let mut y = base_y + 16.0;
        if x + width > screen_x + screen_w - 8.0 {
            x = base_x - width - 12.0;
        }
        if y + height > screen_y + screen_h - 8.0 {
            y = base_y - height - 12.0;
        }
        (x, y)
    };
    let left = screen_x + 6.0;
    let top = screen_y + 6.0;
    let right = (screen_x + screen_w - width - 6.0).max(left);
    let bottom = (screen_y + screen_h - height - 6.0).max(top);
    x = x.clamp(left, right);
    y = y.clamp(top, bottom);
    win32::move_window(
        hwnd,
        win32::px_to_physical(x - crate::layout::FRAME_INSET, scale),
        win32::px_to_physical(y, scale),
    );
}

// ---------------------------------------------------------------------------
// 视图
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeEdge {
    fn cursor(self) -> CursorStyle {
        match self {
            ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
            ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
            ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
            ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
        }
    }

    fn affects_left(self) -> bool {
        matches!(
            self,
            ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft
        )
    }

    fn affects_right(self) -> bool {
        matches!(
            self,
            ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight
        )
    }

    fn affects_top(self) -> bool {
        matches!(
            self,
            ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight
        )
    }

    fn affects_bottom(self) -> bool {
        matches!(
            self,
            ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight
        )
    }
}

/// 按拖拽方向、起始窗口矩形和当前光标算出新的窗口矩形（物理像素），
/// 同时按最小尺寸与所在显示器工作区夹紧。缩放过程中反复调用，纯计算无系统调用。
fn resize_rect_for_cursor(
    edge: ResizeEdge,
    start_cursor: (i32, i32),
    start_rect: (i32, i32, i32, i32),
    cursor: (i32, i32),
    min_w: i32,
    min_h: i32,
    work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let dx = cursor.0 - start_cursor.0;
    let dy = cursor.1 - start_cursor.1;
    let (l, t, w, h) = start_rect;
    let mut nl = l;
    let mut nt = t;
    let mut nw = w;
    let mut nh = h;
    if edge.affects_left() {
        nl = l + dx;
        nw = w - dx;
    }
    if edge.affects_right() {
        nw = w + dx;
    }
    if edge.affects_top() {
        nt = t + dy;
        nh = h - dy;
    }
    if edge.affects_bottom() {
        nh = h + dy;
    }
    let max_w = (work.2 - 16).max(min_w);
    let max_h = (work.3 - 16).max(min_h);
    nw = nw.clamp(min_w, max_w);
    nh = nh.clamp(min_h, max_h);
    if edge.affects_left() {
        nl = l + w - nw;
    }
    if edge.affects_top() {
        nt = t + h - nh;
    }
    let (wx, wy, ww, wh) = work;
    nl = nl.max(wx + 4);
    nt = nt.max(wy + 4);
    if nl + nw > wx + ww - 4 {
        nw = (wx + ww - 4 - nl).max(min_w).min(max_w);
    }
    if nt + nh > wy + wh - 4 {
        nh = (wy + wh - 4 - nt).max(min_h).min(max_h);
    }
    (nl, nt, nw, nh)
}

#[derive(Clone, Copy, Debug)]
enum WindowGesture {
    Move {
        start_cursor: (i32, i32),
        start_rect: (i32, i32, i32, i32),
        hwnd: isize,
    },
    Resize {
        edge: ResizeEdge,
        start_cursor: (i32, i32),
        start_rect: (i32, i32, i32, i32),
        hwnd: isize,
    },
}

struct ExtUiView {
    ext_id: String,
    ext_name: String,
    params: BTreeMap<String, String>,
    snapshot: crate::extensions::SelectionSnapshot,
    doc: serde_json::Value,
    values: HashMap<String, String>,
    inputs: HashMap<String, Entity<crate::text_input::TextInput>>,
    images: HashMap<String, Option<Arc<RenderImage>>>,
    scroll: ScrollHandle,
    focus_handle: gpui::FocusHandle,
    busy: bool,
    /// 当前卡片界面属于哪一次运行；旧运行的实时推送 / 迟到结果会被忽略。
    live_token: u64,
    /// 分组折叠状态（原生交互，不回传脚本）。
    group_collapsed: HashMap<String, bool>,
    /// 当前展开的 compact select 下拉。
    open_select: Option<String>,
    /// 展开中的 compact select 触发器的窗口坐标（x, y, w, h），用于把下拉菜单
    /// 以绝对定位浮层画在根节点末尾（覆盖内容而不撑高布局）。
    select_anchor: Rc<Cell<Option<(f32, f32, f32, f32)>>>,
    /// 当前展开的下拉浮层（元素 + 预估高度），由 render 统一叠加到最上层。
    pending_dropdown: Option<(AnyElement, f32)>,
    /// 渲染嵌套分组时给按钮 id 加盐，避免不同分组里同名图标按钮 id 冲突。
    render_salt: String,
    status: Option<(String, Instant)>,
    close_on_blur: bool,
    /// 文档窗口配置 `alwaysOnTop`：卡片显示期间始终置顶（失焦也不会沉到别的窗口下面）。
    /// 与 `pinned` 区分开：`pinned` 只表示「用户点了钉子，失焦也不关闭」。
    always_on_top: bool,
    watched_blur: bool,
    // 窗口行为与手动拖拽/缩放
    gesture: Option<WindowGesture>,
    resize_work: Option<(i32, i32, i32, i32)>,
    resize_last_apply: Option<Instant>,
    resize_last_rect: Option<(i32, i32, i32, i32)>,
    pinned: bool,
    movable: bool,
    resizable: bool,
    show_pin: bool,
    show_copy: bool,
    remember_position: bool,
    min_width: f32,
    min_height: f32,
    user_resized: bool,
    responsive: bool,
    content_width: f32,
    content_align: String,
    min_content_width: f32,
    scroll_x: bool,
    scroll_y: bool,
    vbar_drag: Option<(f32, f32)>,
    hbar_drag: Option<(f32, f32)>,
    /// 已按哪个视口尺寸/缩放裁剪过 Win10 圆角区域（避免每帧重复 SetWindowRgn）
    applied_round: Option<(u32, u32, u32)>,
}

fn str_at<'a>(value: &'a serde_json::Value, key: &str) -> &'a str {
    value.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

impl ExtUiView {
    fn new(
        ext_id: String,
        ext_name: String,
        params: BTreeMap<String, String>,
        snapshot: crate::extensions::SelectionSnapshot,
        doc: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_remember = window_flag(&doc, "rememberPosition", false);
        let mut view = Self {
            ext_id,
            ext_name,
            params,
            snapshot,
            doc: serde_json::Value::Null,
            values: HashMap::new(),
            inputs: HashMap::new(),
            images: HashMap::new(),
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            busy: false,
            live_token: 0,
            group_collapsed: HashMap::new(),
            open_select: None,
            select_anchor: Rc::new(Cell::new(None)),
            pending_dropdown: None,
            render_salt: String::new(),
            status: None,
            close_on_blur: true,
            always_on_top: false,
            watched_blur: false,
            gesture: None,
            resize_work: None,
            resize_last_apply: None,
            resize_last_rect: None,
            pinned: false,
            movable: true,
            resizable: true,
            show_pin: true,
            show_copy: false,
            remember_position: false,
            min_width: MIN_WINDOW_W,
            min_height: MIN_WINDOW_H,
            user_resized: false,
            responsive: true,
            content_width: DEFAULT_WIDTH,
            content_align: String::new(),
            min_content_width: MIN_WIDTH,
            scroll_x: true,
            scroll_y: true,
            vbar_drag: None,
            hbar_drag: None,
            applied_round: None,
        };
        view.apply_doc(doc, cx);
        // 钉子状态是每次打开时的临时手势：只恢复记忆的位置/尺寸，不恢复上一次的置顶状态
        // （否则之前点过钉子，之后每次打开都会莫名其妙「失焦不关闭」）。
        if initial_remember && view.resizable {
            if load_window_state(&view.ext_id).is_some() {
                view.user_resized = true;
            }
        }
        view
    }

    fn start_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.movable {
            return;
        }
        let Some(hwnd) = win32::hwnd_of(window) else {
            return;
        };
        let Some(start_rect) = win32::window_rect_exact(hwnd) else {
            return;
        };
        let start_cursor = win32::cursor_position();
        self.gesture = Some(WindowGesture::Move {
            start_cursor,
            start_rect,
            hwnd,
        });
        cx.notify();
    }

    fn start_resize(&mut self, edge: ResizeEdge, window: &mut Window, cx: &mut Context<Self>) {
        if !self.resizable {
            return;
        }
        let Some(hwnd) = win32::hwnd_of(window) else {
            return;
        };
        let Some(start_rect) = win32::window_rect_exact(hwnd) else {
            return;
        };
        let start_cursor = win32::cursor_position();
        // 拖拽期间先去掉 Win10 的圆角裁剪区域：SetWindowRgn 每帧重算会让缩放
        // 非常卡（还会闪烁）；松手后再按最终尺寸裁一次。
        win32::clear_window_region(hwnd);
        self.applied_round = None;
        self.resize_work = win32::window_work_area(hwnd);
        self.resize_last_apply = None;
        self.resize_last_rect = None;
        self.gesture = Some(WindowGesture::Resize {
            edge,
            start_cursor,
            start_rect,
            hwnd,
        });
        cx.notify();
    }

    fn update_gesture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gesture) = self.gesture else {
            return;
        };
        if !win32::left_button_down() {
            self.finish_gesture(window, cx);
            return;
        }
        let (cursor_x, cursor_y) = win32::cursor_position();
        match gesture {
            WindowGesture::Move {
                start_cursor,
                start_rect,
                hwnd,
            } => {
                let dx = cursor_x - start_cursor.0;
                let dy = cursor_y - start_cursor.1;
                let _ = start_rect;
                win32::move_window_only(hwnd, start_rect.0 + dx, start_rect.1 + dy);
            }
            WindowGesture::Resize {
                edge,
                start_cursor,
                start_rect,
                hwnd,
            } => {
                // 合并过密的鼠标移动：最多约 60 帧/秒，避免每条 WM_MOUSEMOVE 都
                // 触发一次 SetWindowPos + 全量重排。
                let now = Instant::now();
                if let Some(last) = self.resize_last_apply {
                    if now.duration_since(last) < Duration::from_millis(10) {
                        return;
                    }
                }
                let scale = window.scale_factor();
                let min_w = ((self.min_width * scale).round() as i32).max(180);
                let min_h = ((self.min_height * scale).round() as i32).max(120);
                let work = self.resize_work.unwrap_or_else(|| {
                    win32::window_work_area(hwnd).unwrap_or((
                        i32::MIN / 4,
                        i32::MIN / 4,
                        i32::MAX / 2,
                        i32::MAX / 2,
                    ))
                });
                let rect = resize_rect_for_cursor(
                    edge,
                    start_cursor,
                    start_rect,
                    (cursor_x, cursor_y),
                    min_w,
                    min_h,
                    work,
                );
                if self.resize_last_rect == Some(rect) {
                    return;
                }
                self.resize_last_apply = Some(now);
                self.resize_last_rect = Some(rect);
                win32::move_resize_window(hwnd, rect.0, rect.1, rect.2, rect.3);
                self.user_resized = true;
                // SetWindowPos 只改 Win32 窗口尺寸；立即把新手客户区尺寸同步进 GPUI
                // 的 viewport 并 refresh，否则拖拽期间仍按旧宽度排版（表现为右侧被裁掉，
                // 要点一下别处才更新）。10ms 节流已把帧率控制在约 60fps。
                let scale = window.scale_factor();
                window.sync_scale_factor(scale);
                cx.notify();
            }
        }
    }

    fn finish_gesture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gesture) = self.gesture.take() else {
            return;
        };
        let hwnd = match gesture {
            WindowGesture::Move { hwnd, .. } | WindowGesture::Resize { hwnd, .. } => hwnd,
        };
        let mut final_rect: Option<(i32, i32, i32, i32)> = None;
        if let WindowGesture::Resize {
            edge,
            start_cursor,
            start_rect,
            hwnd: resize_hwnd,
        } = gesture
        {
            // 鼠标抬起前最后一点位移可能因为节流没应用，这里补上最终位置
            let (cursor_x, cursor_y) = win32::cursor_position();
            let scale = window.scale_factor();
            let min_w = ((self.min_width * scale).round() as i32).max(180);
            let min_h = ((self.min_height * scale).round() as i32).max(120);
            let work = self.resize_work.unwrap_or_else(|| {
                win32::window_work_area(resize_hwnd).unwrap_or((
                    i32::MIN / 4,
                    i32::MIN / 4,
                    i32::MAX / 2,
                    i32::MAX / 2,
                ))
            });
            let rect = resize_rect_for_cursor(
                edge,
                start_cursor,
                start_rect,
                (cursor_x, cursor_y),
                min_w,
                min_h,
                work,
            );
            if self.resize_last_rect != Some(rect) {
                win32::move_resize_window(resize_hwnd, rect.0, rect.1, rect.2, rect.3);
            }
            window.sync_scale_factor(scale);
            final_rect = Some(rect);
            self.user_resized = true;
        }
        self.resize_work = None;
        self.resize_last_apply = None;
        self.resize_last_rect = None;
        // 松手后按最终尺寸重新裁一次圆角（Win11 由 DWM 自动跟随，这里是空操作）
        self.applied_round = None;
        let rect = final_rect.or_else(|| win32::window_rect_exact(hwnd));
        if let Some(rect) = rect {
            save_window_state(&self.ext_id, rect, self.pinned, self.remember_position);
        }
        cx.notify();
    }

    fn toggle_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 钉子只控制「失焦也不关闭」；是否置顶由文档的 alwaysOnTop 决定
        // （老卡片没有 alwaysOnTop 时，点钉子仍保持以前「钉住同时置顶」的手感）。
        self.pinned = !self.pinned;
        if let Some(hwnd) = win32::hwnd_of(window) {
            let keep_topmost = self.always_on_top || self.pinned;
            let mode = if keep_topmost { "on" } else { "off" };
            let _ = win32::set_topmost(hwnd, mode);
            if keep_topmost {
                win32::raise_window(hwnd);
            }
            if let Some(rect) = win32::window_rect_exact(hwnd) {
                save_window_state(&self.ext_id, rect, self.pinned, self.remember_position);
            }
        }
        cx.notify();
    }

    /// 换成新文档（保留还在的输入值 / 已创建的输入框实体）。
    fn apply_doc(&mut self, doc: serde_json::Value, cx: &mut Context<Self>) {
        if !doc.is_object() {
            return;
        }
        // 记录上一版文档里输入框的初始值：新文档若给了不同的 value（如清空 / 返回重译），
        // 说明是脚本显式改了内容，需要覆盖输入框实体里的旧文本；否则保留用户正在输入的内容。
        let mut old_inputs: Vec<(String, String, String)> = Vec::new();
        let mut old_values: HashMap<String, String> = HashMap::new();
        collect_input_defaults(&self.doc, &mut old_inputs, &mut old_values);
        let old_initial: HashMap<String, String> = old_inputs
            .into_iter()
            .map(|(id, value, _)| (id, value))
            .collect();
        self.doc = doc.clone();
        self.close_on_blur = window_flag(&doc, "closeOnBlur", true);
        self.always_on_top = window_flag(&doc, "alwaysOnTop", false);
        self.movable = window_flag(&doc, "movable", true);
        self.resizable = window_resizable(&doc);
        self.responsive = window_responsive(&doc);
        self.content_width = window_content_width(&doc);
        self.content_align = window_str(&doc, "contentAlign")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        self.min_content_width = window_num(&doc, "minContentWidth", MIN_WIDTH).clamp(160.0, 2000.0);
        let (scroll_x, scroll_y) = window_scroll_axes(&doc);
        self.scroll_x = scroll_x;
        self.scroll_y = scroll_y;
        if !self.resizable {
            self.user_resized = false;
        }
        self.show_pin = window_flag(&doc, "showPin", true);
        self.show_copy = window_flag(&doc, "showCopy", false);
        self.remember_position = window_flag(&doc, "rememberPosition", false);
        self.min_width = window_num(&doc, "minWidth", MIN_WINDOW_W).max(180.0);
        self.min_height = window_num(&doc, "minHeight", MIN_WINDOW_H).max(120.0);
        let mut defaults: Vec<(String, String, String)> = Vec::new();
        let mut fresh_values: HashMap<String, String> = HashMap::new();
        collect_input_defaults(&doc, &mut defaults, &mut fresh_values);
        let mut reset_entities: Vec<(Entity<crate::text_input::TextInput>, String)> = Vec::new();
        for (id, initial, _placeholder) in &defaults {
            let changed_by_doc = old_initial
                .get(id)
                .map(|old| old != initial)
                .unwrap_or(false);
            if changed_by_doc {
                if let Some(entity) = self.inputs.get(id).cloned() {
                    reset_entities.push((entity, initial.clone()));
                }
                self.values.insert(id.clone(), initial.clone());
            }
            let value = if changed_by_doc {
                initial.clone()
            } else {
                self.values
                    .get(id)
                    .cloned()
                    .or_else(|| fresh_values.get(id).cloned())
                    .unwrap_or_else(|| initial.clone())
            };
            self.values.insert(id.clone(), value);
            if !self.inputs.contains_key(id) {
                let initial_text = self.values.get(id).cloned().unwrap_or_default();
                let placeholder = doc_placeholder(&doc, id);
                let font_size = doc_input_font_size(&doc, id);
                let entity = self.make_input_entity(id, initial_text, placeholder, font_size, cx);
                self.inputs.insert(id.clone(), entity);
            }
        }
        for (entity, text) in reset_entities {
            entity.update(cx, |input, cx| input.set_text(text, cx));
        }
        for (key, value) in fresh_values {
            self.values.entry(key).or_insert(value);
        }
        // 没在文档里出现过的 id 清掉（输入框实体也一起移除，切页/重进表单时按新文档重新填值）
        let alive: Vec<String> = defaults.iter().map(|(id, _, _)| id.clone()).collect();
        self.inputs.retain(|key, _| alive.contains(key));
        self.values.retain(|key, _| alive.contains(key) || doc_has_control(&doc, key));
        // 下拉框 / 分组折叠状态只保留仍存在于新文档里的
        if let Some(open) = &self.open_select {
            if !doc_has_control(&doc, open) {
                self.open_select = None;
            }
        }
        let mut group_ids: Vec<String> = Vec::new();
        walk_blocks(&doc, &mut |block| {
            if str_at(block, "type") == "group" {
                let gid = str_at(block, "id").trim();
                if !gid.is_empty() {
                    group_ids.push(gid.to_string());
                }
            }
        });
        self.group_collapsed.retain(|id, _| group_ids.iter().any(|g| g == id));
        cx.notify();
        // 首帧布局完成后 ScrollHandle 才拿到视口尺寸/最大偏移；稍后补一帧让自定义滚动条出现。
        let _ = cx
            .spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
                let _ = this.update(cx, |_view, cx| cx.notify());
            })
            .detach();
    }

    fn make_input_entity(
        &self,
        id: &str,
        initial: String,
        placeholder: String,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> Entity<crate::text_input::TextInput> {
        let entity = cx.new(|cx| {
            crate::text_input::TextInput::new(initial, placeholder, font_size, cx)
        });
        let weak = cx.entity().downgrade();
        let input_id = id.to_string();
        let submit_id = id.to_string();
        entity.update(cx, |input, _| {
            input.set_key_hooks(
                Box::new(move |window, cx, text| {
                    // 注意：这个回调是在 `TextInput` 自身正在更新的过程中触发的，
                    // 不能再 `read()` 当前这个输入框实体，否则会触发 GPUI 重入 panic 直接崩溃。
                    // 用回调参数里的最新文本（`text`）代替读取，并跳过当前 id 的 sync。
                    let _ = weak.update(cx, |view, cx| {
                        view.sync_values_from_inputs_except(cx, &input_id);
                        view.values.insert(input_id.clone(), text);
                        if let Some(action) = view.input_submit_action(&submit_id) {
                            view.dispatch_action_synced(action, window, cx);
                        }
                    });
                }),
                Box::new(|_, _, _| {}),
            );
        });
        entity
    }

    /// 输入框对应的块上若写了 `onSubmit`，回车时触发这个动作。
    fn input_submit_action(&self, id: &str) -> Option<String> {
        let mut action: Option<String> = None;
        walk_blocks(&self.doc, &mut |block| {
            if action.is_none()
                && str_at(block, "type") == "input"
                && str_at(block, "id") == id
            {
                let value = str_at(block, "onSubmit").trim();
                if !value.is_empty() {
                    action = Some(value.to_string());
                }
            }
        });
        action
    }

    fn sync_values_from_inputs(&mut self, cx: &App) {
        self.sync_values_from_inputs_except(cx, "");
    }

    /// 同步所有输入框的当前文本，但跳过 `skip_id`（它正在被 `TextInput` 自身更新，不能重入读取）。
    fn sync_values_from_inputs_except(&mut self, cx: &App, skip_id: &str) {
        let pairs: Vec<(String, String)> = self
            .inputs
            .iter()
            .filter(|(id, _)| id.as_str() != skip_id)
            .map(|(id, entity)| (id.clone(), entity.read(cx).text()))
            .collect();
        for (id, text) in pairs {
            self.values.insert(id, text);
        }
    }

    fn flash(&mut self, message: &str, cx: &mut Context<Self>) {
        self.status = Some((message.to_string(), Instant::now()));
        cx.notify();
        cx.spawn(async move |_weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = cx.update(|app| {
                let entity = HOST.with(|host| host.borrow().as_ref().map(|host| host.entity.clone()));
                if let Some(entity) = entity {
                    let _ = entity.update(app, |view, cx| {
                        view.status = None;
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn set_value_and_maybe_dispatch(
        &mut self,
        id: String,
        value: String,
        action: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.values.insert(id, value);
        cx.notify();
        if let Some(action) = action.filter(|a| !a.trim().is_empty()) {
            self.dispatch_action(action, window, cx);
        }
    }

    /// 点击按钮 / 列表项 / 切换等：先看 `actions` 里有没有原生动作，没有就回传给脚本。
    fn dispatch_action(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_values_from_inputs(cx);
        self.dispatch_action_synced(id, window, cx);
    }

    /// 走动作分发，但默认调用方已经同步好输入框值（输入框回车回调里用，避免重入读取）。
    fn dispatch_action_synced(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let spec = self
            .doc
            .get("actions")
            .and_then(|actions| actions.get(&id))
            .cloned();
        if let Some(spec) = spec {
            let kind = str_at(&spec, "kind");
            match kind {
                "close" => {
                    close_window_and_host(window, cx);
                    return;
                }
                "copy" => {
                    let text = interpolate(str_at(&spec, "text"), &self.values);
                    let _ = win32::write_clipboard_text(&text);
                    self.flash(crate::i18n::t("已复制"), cx);
                    return;
                }
                "paste" => {
                    let text = interpolate(str_at(&spec, "text"), &self.values);
                    close_window_and_host(window, cx);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(140));
                        let _ = win32::paste_text(&text, 220);
                    });
                    return;
                }
                "openUrl" => {
                    let url = interpolate(str_at(&spec, "url"), &self.values);
                    if !url.trim().is_empty() {
                        win32::open_url(url.trim());
                    }
                    return;
                }
                "openPath" => {
                    let raw = interpolate(str_at(&spec, "path"), &self.values);
                    if raw.trim().is_empty() {
                        return;
                    }
                    let reveal = spec.get("reveal").and_then(|v| v.as_bool()).unwrap_or(false);
                    let path = std::path::PathBuf::from(&raw);
                    let text = path.display().to_string();
                    if reveal {
                        let _ = win32::open_file_location(&text);
                    } else if path.is_dir() {
                        win32::open_folder(&text);
                    } else if let Err(err) = win32::shell_execute(&text, "") {
                        self.flash(&err, cx);
                    }
                    return;
                }
                "set" => {
                    let target = str_at(&spec, "id").to_string();
                    let value = interpolate(str_at(&spec, "value"), &self.values);
                    if !target.is_empty() {
                        if let Some(entity) = self.inputs.get(&target).cloned() {
                            entity.update(cx, |input, cx| input.set_text(value.clone(), cx));
                        }
                        self.values.insert(target, value);
                    }
                    cx.notify();
                    return;
                }
                "pin" => {
                    self.toggle_pin(window, cx);
                    return;
                }
                "speak" => {
                    let text = interpolate(str_at(&spec, "text"), &self.values);
                    speak_async(text);
                    return;
                }
                "audioUrl" => {
                    let url = interpolate(str_at(&spec, "url"), &self.values);
                    play_audio_url_async(url);
                    return;
                }
                _ => {}
            }
        }
        // 事件回传：重新跑扩展脚本
        if self.ext_id.is_empty() {
            return;
        }
        let Some(ext) = crate::extensions::enabled_cached(&self.ext_id) else {
            self.flash("扩展已不可用", cx);
            return;
        };
        let state = self.doc.get("state").cloned().unwrap_or(serde_json::Value::Null);
        let event = serde_json::json!({
            "action": id,
            "values": self.values,
            "state": state,
        });
        let params = self.params.clone();
        let snapshot = self.snapshot.clone();
        let run_token = next_run_token();
        self.busy = true;
        self.live_token = run_token;
        self.status = None;
        self.open_select = None;
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel::<crate::ext_js::LiveUiUpdate>();
        let sink: crate::ext_js::UiSink = Arc::new(move |update| {
            let _ = tx.send(update);
        });
        let rx = Arc::new(Mutex::new(rx));
        let done = Arc::new(AtomicBool::new(false));

        let ext_poll = ext.clone();
        let params_poll = params.clone();
        let snapshot_poll = snapshot.clone();
        let rx_poll = rx.clone();
        let done_poll = done.clone();
        cx.spawn(async move |_weak, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            let mut updates: Vec<crate::ext_js::LiveUiUpdate> = Vec::new();
            if let Ok(guard) = rx_poll.lock() {
                updates.extend(guard.try_iter());
            }
            let finished = done_poll.load(Ordering::SeqCst);
            if finished {
                if let Ok(guard) = rx_poll.lock() {
                    updates.extend(guard.try_iter());
                }
            }
            if !updates.is_empty() {
                let _ = cx.update(|app| {
                    for update in updates {
                        apply_live_update(app, &ext_poll, &params_poll, &snapshot_poll, run_token, update);
                    }
                });
            }
            if finished {
                break;
            }
        })
        .detach();

        let ext_run = ext.clone();
        let params_run = params.clone();
        let snapshot_run = snapshot.clone();
        cx.spawn(async move |_weak, cx| {
            let ext_bg = ext_run.clone();
            let params_bg = params_run.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    crate::extensions::run_script_with_event_live(
                        &ext_bg,
                        &params_bg,
                        Some(snapshot_run),
                        event,
                        Some(sink),
                    )
                })
                .await;
            let _ = cx.update(|app| {
                crate::extensions::apply_outcome_for_run(
                    app,
                    &ext_run,
                    &params_run,
                    &outcome.event_snapshot,
                    &outcome.outcome,
                    Some(run_token),
                );
                let entity = HOST.with(|host| host.borrow().as_ref().map(|host| host.entity.clone()));
                if let Some(entity) = entity {
                    let _ = entity.update(app, |view, cx| {
                        if view.live_token == run_token {
                            view.busy = false;
                            cx.notify();
                        }
                    });
                }
            });
            done.store(true, Ordering::SeqCst);
        })
        .detach();
        let _ = self.status.take();
    }

    fn watch_blur(&mut self, cx: &mut Context<Self>) {
        if self.watched_blur {
            return;
        }
        self.watched_blur = true;
        cx.spawn(async move |_weak, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(140))
                .await;
            let alive = cx.update(|app| {
                let info = HOST.with(|host| {
                    host.borrow()
                        .as_ref()
                        .map(|host| (host.entity.clone(), host.handle))
                });
                let Some((entity, handle)) = info else {
                    return false;
                };
                let (candidate, token) = entity.update(app, |view, _cx| {
                    (view.close_on_blur && !view.pinned, view.live_token)
                });
                if !candidate {
                    return true;
                }
                let active = handle
                    .update(app, |_view, window, _cx| window.is_window_active())
                    .unwrap_or(false);
                if !active {
                    mark_run_closed(token);
                    let _ = handle.update(app, |_view, window, _cx| window.remove_window());
                    HOST.with(|host| *host.borrow_mut() = None);
                }
                true
            });
            if !alive {
                break;
            }
        })
        .detach();
    }

    fn scroll_bars(&self) -> Option<ScrollBarMetrics> {
        let bounds = self.scroll.bounds();
        let vw = f32::from(bounds.size.width);
        let vh = f32::from(bounds.size.height);
        if vw < 2.0 || vh < 2.0 {
            return None;
        }
        let offset = self.scroll.offset();
        let max = self.scroll.max_offset();
        let max_x = f32::from(max.x).max(0.0);
        let max_y = f32::from(max.y).max(0.0);
        let ox = (-f32::from(offset.x)).clamp(0.0, max_x);
        let oy = (-f32::from(offset.y)).clamp(0.0, max_y);
        let inset = if self.resizable { 8.0 } else { 3.0 };
        let show_y = self.scroll_y && max_y > 0.5;
        let show_x = self.scroll_x && max_x > 0.5;
        if !show_x && !show_y {
            return None;
        }
        let v_track_h = (vh - inset * 2.0 - if show_x { BAR_HIT } else { 0.0 }).max(20.0);
        let h_track_w = (vw - inset * 2.0 - if show_y { BAR_HIT } else { 0.0 }).max(20.0);
        let v_thumb_h = (v_track_h * (vh / (vh + max_y)).clamp(0.0, 1.0))
            .max(BAR_MIN_THUMB)
            .min(v_track_h);
        let h_thumb_w = (h_track_w * (vw / (vw + max_x)).clamp(0.0, 1.0))
            .max(BAR_MIN_THUMB)
            .min(h_track_w);
        let v_span = (v_track_h - v_thumb_h).max(1.0);
        let h_span = (h_track_w - h_thumb_w).max(1.0);
        let v_top = if max_y > 0.0 {
            oy / max_y * v_span
        } else {
            0.0
        };
        let h_left = if max_x > 0.0 {
            ox / max_x * h_span
        } else {
            0.0
        };
        Some(ScrollBarMetrics {
            inset,
            v_track_h,
            v_thumb_h,
            v_top,
            h_track_w,
            h_thumb_w,
            h_left,
            max_x,
            max_y,
            show_x,
            show_y,
        })
    }

    fn update_scroll_drags(&mut self, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        if self.vbar_drag.is_none() && self.hbar_drag.is_none() {
            return;
        }
        let Some(metrics) = self.scroll_bars() else {
            return;
        };
        let origin = self.scroll.bounds().origin;
        let cur_x = (-f32::from(self.scroll.offset().x)).clamp(0.0, metrics.max_x);
        let cur_y = (-f32::from(self.scroll.offset().y)).clamp(0.0, metrics.max_y);
        let mut next_x = cur_x;
        let mut next_y = cur_y;
        if let Some((grab_y, start)) = self.vbar_drag {
            let y = f32::from(position.y) - (f32::from(origin.y) + metrics.inset);
            let span = (metrics.v_track_h - metrics.v_thumb_h).max(1.0);
            next_y = (start + (y - grab_y) / span * metrics.max_y).clamp(0.0, metrics.max_y);
        }
        if let Some((grab_x, start)) = self.hbar_drag {
            let x = f32::from(position.x) - (f32::from(origin.x) + metrics.inset);
            let span = (metrics.h_track_w - metrics.h_thumb_w).max(1.0);
            next_x = (start + (x - grab_x) / span * metrics.max_x).clamp(0.0, metrics.max_x);
        }
        if (next_x - cur_x).abs() > 0.01 || (next_y - cur_y).abs() > 0.01 {
            self.scroll
                .set_offset(point(px(-next_x), px(-next_y)));
            cx.notify();
        }
    }

    fn vertical_scrollbar(
        &self,
        metrics: ScrollBarMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dragging = self.vbar_drag.is_some();
        div()
            .id("ext-ui-vscroll")
            .occlude()
            .absolute()
            .right(px(metrics.inset))
            .top(px(metrics.inset))
            .w(px(BAR_HIT))
            .h(px(metrics.v_track_h))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .right(px((BAR_HIT - BAR_THICK) / 2.0))
                    .top(px(metrics.v_top))
                    .w(px(BAR_THICK))
                    .h(px(metrics.v_thumb_h))
                    .rounded(px(BAR_THICK / 2.0))
                    .bg(if dragging {
                        theme::accent()
                    } else {
                        theme::scrollbar()
                    })
                    .hover(|style| style.bg(theme::accent())),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                    let origin_y = f32::from(this.scroll.bounds().origin.y) + metrics.inset;
                    let y = f32::from(event.position.y) - origin_y;
                    let offset_y = (-f32::from(this.scroll.offset().y)).clamp(0.0, metrics.max_y);
                    let offset_x = (-f32::from(this.scroll.offset().x)).clamp(0.0, metrics.max_x);
                    let span = (metrics.v_track_h - metrics.v_thumb_h).max(1.0);
                    let thumb_top = if metrics.max_y > 0.0 {
                        offset_y / metrics.max_y * span
                    } else {
                        0.0
                    };
                    let inside =
                        y >= thumb_top && y <= thumb_top + metrics.v_thumb_h;
                    let target = if inside {
                        offset_y
                    } else {
                        ((y - metrics.v_thumb_h / 2.0) / span).clamp(0.0, 1.0) * metrics.max_y
                    };
                    if (target - offset_y).abs() > 0.01 {
                        this.scroll.set_offset(point(px(-offset_x), px(-target)));
                    }
                    this.vbar_drag = Some((y, target));
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn horizontal_scrollbar(
        &self,
        metrics: ScrollBarMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dragging = self.hbar_drag.is_some();
        div()
            .id("ext-ui-hscroll")
            .occlude()
            .absolute()
            .left(px(metrics.inset))
            .bottom(px(metrics.inset))
            .h(px(BAR_HIT))
            .w(px(metrics.h_track_w))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .bottom(px((BAR_HIT - BAR_THICK) / 2.0))
                    .left(px(metrics.h_left))
                    .h(px(BAR_THICK))
                    .w(px(metrics.h_thumb_w))
                    .rounded(px(BAR_THICK / 2.0))
                    .bg(if dragging {
                        theme::accent()
                    } else {
                        theme::scrollbar()
                    })
                    .hover(|style| style.bg(theme::accent())),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                    let origin_x = f32::from(this.scroll.bounds().origin.x) + metrics.inset;
                    let x = f32::from(event.position.x) - origin_x;
                    let offset_x = (-f32::from(this.scroll.offset().x)).clamp(0.0, metrics.max_x);
                    let offset_y = (-f32::from(this.scroll.offset().y)).clamp(0.0, metrics.max_y);
                    let span = (metrics.h_track_w - metrics.h_thumb_w).max(1.0);
                    let thumb_left = if metrics.max_x > 0.0 {
                        offset_x / metrics.max_x * span
                    } else {
                        0.0
                    };
                    let inside =
                        x >= thumb_left && x <= thumb_left + metrics.h_thumb_w;
                    let target = if inside {
                        offset_x
                    } else {
                        ((x - metrics.h_thumb_w / 2.0) / span).clamp(0.0, 1.0) * metrics.max_x
                    };
                    if (target - offset_x).abs() > 0.01 {
                        this.scroll.set_offset(point(px(-target), px(-offset_y)));
                    }
                    this.hbar_drag = Some((x, target));
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    // ---------------- 渲染 ----------------

    fn render_block(
        &mut self,
        block: &serde_json::Value,
        cx: &mut Context<Self>,
        avail_w: f32,
    ) -> AnyElement {
        let kind = str_at(block, "type");
        match kind {
            "heading" => {
                let text = str_at(block, "text").to_string();
                let size = match block.get("level").and_then(|v| v.as_u64()).unwrap_or(2) {
                    1 => 18.0,
                    3 => 13.5,
                    _ => 15.0,
                };
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(size))
                    .line_height(px(size * 1.45))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_primary())
                    .child(text)
                    .into_any_element()
            }
            "text" => {
                let text = str_at(block, "text").to_string();
                let tone = str_at(block, "tone");
                let mono = block.get("mono").and_then(|v| v.as_bool()).unwrap_or(false);
                let size = block
                    .get("size")
                    .and_then(|v| v.as_f64())
                    .map(|v| v as f32)
                    .unwrap_or(12.5);
                let mut el = div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(size))
                    .line_height(px(size * 1.6))
                    .text_color(tone_rgba(tone))
                    .child(text);
                if mono {
                    el = el.font_family(mono_family());
                }
                if matches!(
                    str_at(block, "weight").trim().to_ascii_lowercase().as_str(),
                    "bold" | "semibold" | "medium"
                ) {
                    el = el.font_weight(FontWeight::SEMIBOLD);
                }
                el.into_any_element()
            }
            "markdown" => self.render_markdown(str_at(block, "text")),
            "code" => {
                let text = str_at(block, "text").to_string();
                let lang = {
                    let value = str_at(block, "lang");
                    if value.is_empty() {
                        str_at(block, "language")
                    } else {
                        value
                    }
                };
                let lang_label = if lang.trim().is_empty() {
                    "CODE".to_string()
                } else {
                    lang.trim().to_uppercase()
                };
                let copy_id = ElementId::Name(
                    format!("ext-ui-code-copy-{:x}", short_hash(&text)).into(),
                );
                let box_id = ElementId::Name(
                    format!("ext-ui-code-{:x}", short_hash(&text)).into(),
                );
                let copy_text = text.clone();
                let mut boxed = div()
                    .id(box_id)
                    .w_full()
                    .min_w_0()
                    .rounded(px(10.))
                    .bg(theme::surface_sunken())
                    .border_1()
                    .border_color(theme::border())
                    .overflow_hidden();
                let bar = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(11.))
                    .py(px(5.))
                    .bg(tint(theme::surface_elevated(), 0.55))
                    .border_b_1()
                    .border_color(theme::separator())
                    .child(
                        div()
                            .text_size(px(9.5))
                            .font_family(mono_family())
                            .text_color(theme::ui_text_tertiary())
                            .child(lang_label),
                    )
                    .child(
                        div()
                            .id(copy_id)
                            .occlude()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .text_size(px(10.))
                            .text_color(theme::ui_text_tertiary())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::surface_hover()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                let _ = win32::write_clipboard_text(&copy_text);
                                this.flash(crate::i18n::t("已复制"), cx);
                            }))
                            .child("复制"),
                    );
                let mut lines = div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .font_family(mono_family())
                    .text_size(px(11.5))
                    .line_height(px(17.5))
                    .text_color(theme::text_primary());
                for line in text.lines() {
                    lines = lines.child(div().w_full().min_w_0().child(line.to_string()));
                }
                boxed = boxed.child(bar).child(lines);
                boxed.into_any_element()
            }
            "kv" => {
                let mut items: Vec<(String, String)> = Vec::new();
                if let Some(list) = block.get("items").and_then(|v| v.as_array()) {
                    for item in list {
                        let label = str_at(item, "label").to_string();
                        let value = match item.get("value") {
                            Some(serde_json::Value::String(text)) => text.clone(),
                            Some(other) if !other.is_null() => other.to_string(),
                            _ => String::new(),
                        };
                        items.push((label, value));
                    }
                } else if let Some(map) = block.get("pairs").and_then(|v| v.as_object()) {
                    for (key, value) in map {
                        let value = match value {
                            serde_json::Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        items.push((key.clone(), value));
                    }
                }
                let mut col = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(10.))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border());
                for (index, (label, value)) in items.into_iter().enumerate() {
                    let mut line = div()
                        .w_full()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(12.))
                        .py(px(6.));
                    if index > 0 {
                        line = line.border_t_1().border_color(theme::separator());
                    }
                    line = line
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(190.))
                                .text_size(px(11.5))
                                .line_height(px(17.))
                                .text_color(theme::text_secondary())
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .justify_end()
                                .text_right()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_primary())
                                .child(value),
                        );
                    col = col.child(line);
                }
                col.into_any_element()
            }
            "list" => {
                let items = block
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut col = div().w_full().flex().flex_col().gap(px(5.));
                for (index, item) in items.iter().enumerate() {
                    let title = str_at(item, "title").to_string();
                    let mut subtitle = str_at(item, "subtitle").to_string();
                    if subtitle.is_empty() {
                        subtitle = str_at(item, "description").to_string();
                    }
                    let icon = str_at(item, "icon").to_string();
                    let trailing = str_at(item, "trailing").to_string();
                    let badge = str_at(item, "badge").to_string();
                    let tone = str_at(item, "tone").to_string();
                    let action = str_at(item, "action").to_string();
                    let selected = item.get("selected").and_then(|v| v.as_bool()).unwrap_or(false);
                    let disabled = item.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false);
                    let clickable = !action.is_empty() && !disabled;
                    let mut row = div()
                        .id(ElementId::Name(format!("ext-ui-list-{index}-{}", short_hash(&title)).into()))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(if selected { tint(theme::accent(), 0.10) } else { theme::surface() })
                        .border_1()
                        .border_color(if selected { tint(theme::accent(), 0.45) } else { theme::border() });
                    if !icon.is_empty() {
                        row = row.child(
                            div()
                                .flex_none()
                                .w(px(28.))
                                .h(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(8.))
                                .bg(tint(theme::accent(), 0.12))
                                .border_1()
                                .border_color(tint(theme::accent(), 0.18))
                                .text_size(px(14.))
                                .text_color(theme::accent())
                                .child(icon),
                        );
                    }
                    let mut texts = div().flex_1().min_w_0().flex().flex_col().gap(px(2.));
                    texts = texts.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if !tone.is_empty() {
                                tone_rgba(&tone)
                            } else if selected {
                                theme::accent()
                            } else {
                                theme::text_primary()
                            })
                            .child(title),
                    );
                    if !subtitle.is_empty() {
                        texts = texts.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .text_color(theme::text_secondary())
                                .child(subtitle),
                        );
                    }
                    row = row.child(texts);
                    if !badge.is_empty() {
                        row = row.child(
                            div()
                                .flex_none()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(999.))
                                .bg(theme::accent_soft())
                                .text_size(px(10.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::accent())
                                .child(badge),
                        );
                    }
                    if !trailing.is_empty() {
                        row = row.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(theme::ui_text_tertiary())
                                .child(trailing),
                        );
                    } else if clickable {
                        row = row.child(
                            div()
                                .flex_none()
                                .text_size(px(14.))
                                .text_color(if selected {
                                    theme::accent()
                                } else {
                                    theme::ui_text_tertiary()
                                })
                                .child("›"),
                        );
                    }
                    if disabled {
                        row = row.opacity(0.5);
                    } else if clickable {
                        row = row.cursor_pointer().hover(|style| {
                            style
                                .bg(theme::surface_hover())
                                .border_color(tint(theme::accent(), 0.55))
                        });
                        let action = action.clone();
                        row = row.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.dispatch_action(action.clone(), window, cx);
                        }));
                    }
                    col = col.child(row);
                }
                col.into_any_element()
            }
            "buttons" => {
                let items = block
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let gap = block.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32;
                let align = str_at(block, "align");
                let mut row = div().w_full().flex().flex_wrap().items_center().gap(px(gap));
                row = match align {
                    "center" => row.justify_center(),
                    "end" | "right" => row.justify_end(),
                    "between" => row.justify_between(),
                    _ => row,
                };
                for (index, item) in items.iter().enumerate() {
                    row = row.child(self.render_button(item, format!("ext-ui-btn-{index}"), cx));
                }
                row.into_any_element()
            }
            "button" => self.render_button(block, "ext-ui-btn".into(), cx),
            "input" => {
                let id = str_at(block, "id").to_string();
                let label = str_at(block, "label").to_string();
                let ghost = str_at(block, "variant").eq_ignore_ascii_case("ghost")
                    || block.get("borderless").and_then(|v| v.as_bool()).unwrap_or(false);
                let entity = self.inputs.get(&id).cloned();
                let mut col = div().w_full().flex().flex_col().gap(px(if ghost { 2. } else { 5. }));
                if !label.is_empty() && !ghost {
                    col = col.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::text_secondary())
                            .child(label),
                    );
                }
                let field = match entity {
                    Some(entity) => {
                        let mut wrap = div().w_full().min_w_0().rounded(px(8.));
                        if ghost {
                            wrap = wrap
                                .px(px(8.))
                                .py(px(6.))
                                .bg(tint(theme::surface_sunken(), 0.62))
                                .border_1()
                                .border_color(tint(theme::border(), 0.72));
                        } else {
                            wrap = wrap
                                .px(px(10.))
                                .py(px(6.))
                                .bg(theme::surface_sunken())
                                .border_1()
                                .border_color(theme::border());
                        }
                        wrap.child(entity).into_any_element()
                    }
                    None => div()
                        .text_size(px(11.5))
                        .text_color(theme::ui_text_tertiary())
                        .child(format!("（输入框 {id} 未初始化）"))
                        .into_any_element(),
                };
                col.child(field).into_any_element()
            }
            "toggle" => {
                let id = str_at(block, "id").to_string();
                let label = str_at(block, "label").to_string();
                let mut description = str_at(block, "description").to_string();
                if description.is_empty() {
                    description = str_at(block, "hint").to_string();
                }
                let disabled = block.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false);
                let on = self
                    .values
                    .get(&id)
                    .map(|value| value == "true" || value == "1")
                    .unwrap_or_else(|| block.get("value").and_then(|v| v.as_bool()).unwrap_or(false));
                let action = block.get("onChange").and_then(|v| v.as_str()).map(|s| s.to_string());
                let next = if on { "false" } else { "true" };
                let switch = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .w(px(38.))
                    .h(px(22.))
                    .px(px(3.))
                    .rounded(px(999.))
                    .bg(if on { theme::accent() } else { theme::track() })
                    .when(!on, |el| el.justify_start())
                    .when(on, |el| el.justify_end())
                    .child(
                        div()
                            .w(px(16.))
                            .h(px(16.))
                            .rounded(px(999.))
                            .bg(rgba(0xffffffff)),
                    );
                let mut texts = div().flex_1().min_w_0().flex().flex_col().gap(px(2.));
                texts = texts.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_primary())
                        .child(label),
                );
                if !description.is_empty() {
                    texts = texts.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(11.))
                            .line_height(px(16.))
                            .text_color(theme::text_secondary())
                            .child(description),
                    );
                }
                let mut row = div()
                    .id(ElementId::Name(format!("ext-ui-toggle-{id}").into()))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .px(px(6.))
                    .py(px(7.))
                    .rounded(px(9.))
                    .hover(|style| style.bg(theme::surface_hover()))
                    .child(texts)
                    .child(switch);
                if disabled {
                    row = row.opacity(0.5);
                } else {
                    row = row.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.set_value_and_maybe_dispatch(
                                id.clone(),
                                next.to_string(),
                                action.clone(),
                                window,
                                cx,
                            );
                        },
                    ));
                }
                row.into_any_element()
            }
            "select" | "tabs" => {
                let id = str_at(block, "id").to_string();
                let label = str_at(block, "label").to_string();
                let action = block.get("onChange").and_then(|v| v.as_str()).map(|s| s.to_string());
                let is_tabs = kind == "tabs";
                let underline = is_tabs && str_at(block, "variant").eq_ignore_ascii_case("underline");
                let current = self.values.get(&id).cloned().unwrap_or_else(|| {
                    block
                        .get("value")
                        .map(|v| match v {
                            serde_json::Value::String(text) => text.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default()
                });
                let options: Vec<(String, String, String)> = block
                    .get("options")
                    .and_then(|v| v.as_array())
                    .map(|list| {
                        list.iter()
                            .map(|item| match item {
                                serde_json::Value::String(text) => {
                                    (text.clone(), text.clone(), String::new())
                                }
                                other => {
                                    let value = other
                                        .get("value")
                                        .map(|v| match v {
                                            serde_json::Value::String(text) => text.clone(),
                                            other => other.to_string(),
                                        })
                                        .unwrap_or_default();
                                    let mut label = str_at(other, "label").to_string();
                                    if label.is_empty() {
                                        label = value.clone();
                                    }
                                    let icon = str_at(other, "icon").to_string();
                                    (label, value, icon)
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let compact = !is_tabs
                    && (block.get("compact").and_then(|v| v.as_bool()).unwrap_or(false)
                        || str_at(block, "variant").eq_ignore_ascii_case("compact"));
                if compact {
                    let open = self.open_select.as_deref() == Some(id.as_str());
                    let current_label = options
                        .iter()
                        .find(|(_, value, _)| value == &current)
                        .map(|(label, _, _)| label.clone())
                        .unwrap_or_else(|| {
                            if current.is_empty() {
                                "选择…".to_string()
                            } else {
                                current.clone()
                            }
                        });
                    let mut stack = div().w_full().min_w_0().flex().flex_col().gap(px(4.));
                    let id_open = id.clone();
                    let anchor_slot = self.select_anchor.clone();
                    let trigger = div()
                        .id(ElementId::Name(
                            format!("ext-ui-compact-{}-{}", short_hash(&id), open as u8).into(),
                        ))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if open {
                            tint(theme::accent(), 0.45)
                        } else {
                            tint(theme::border(), 0.0)
                        })
                        .bg(if open {
                            theme::surface_hover()
                        } else {
                            tint(theme::surface_sunken(), 0.25)
                        })
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::surface_hover()))
                        .text_size(px(12.))
                        .text_color(if current.is_empty() {
                            theme::text_secondary()
                        } else {
                            theme::text_primary()
                        })
                        .child(div().min_w_0().truncate().child(current_label))
                        .child(icon_glyph("chevron-down", theme::text_secondary(), 12.0))
                        .on_prepaint(move |prepaint, _window, _cx| {
                            let bounds = prepaint.bounds;
                            anchor_slot.set(Some((
                                f32::from(bounds.origin.x),
                                f32::from(bounds.origin.y),
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            )));
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.open_select = if this.open_select.as_deref() == Some(id_open.as_str()) {
                                None
                            } else {
                                Some(id_open.clone())
                            };
                            cx.notify();
                        }));
                    stack = stack.child(trigger);
                    if open {
                        let mut panel = div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .p(px(4.))
                            .rounded(px(10.))
                            .bg(theme::surface_elevated())
                            .border_1()
                            .border_color(theme::border());
                        for (index, (option_label, option_value, option_icon)) in
                            options.iter().enumerate()
                        {
                            let selected = option_value == &current;
                            let text = if option_icon.is_empty() {
                                option_label.clone()
                            } else {
                                format!("{option_icon} {option_label}")
                            };
                            let mut opt = div()
                                .id(ElementId::Name(
                                    format!(
                                        "ext-ui-compact-opt-{}-{index}",
                                        short_hash(&id)
                                    )
                                    .into(),
                                ))
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(px(7.))
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(if selected {
                                    theme::accent()
                                } else {
                                    theme::text_primary()
                                })
                                .when(selected, |el| {
                                    el.bg(theme::accent_soft())
                                        .font_weight(FontWeight::MEDIUM)
                                })
                                .hover(|style| style.bg(theme::surface_hover()))
                                .child(div().min_w_0().child(text));
                            if selected {
                                opt = opt.child(icon_glyph("check", theme::accent(), 12.0));
                            }
                            let id_pick = id.clone();
                            let action_pick = action.clone();
                            let value_pick = option_value.clone();
                            opt = opt.on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.open_select = None;
                                    this.set_value_and_maybe_dispatch(
                                        id_pick.clone(),
                                        value_pick.clone(),
                                        action_pick.clone(),
                                        window,
                                        cx,
                                    );
                                },
                            ));
                            panel = panel.child(opt);
                        }
                        // 不放进 stack（否则下拉会撑高文档流，把下面内容整块顶下去）；
                        // 暂存到 render 末尾按触发器坐标叠加为覆盖浮层。
                        let est_h = options.len() as f32 * 30.0 + 16.0;
                        self.pending_dropdown = Some((panel.into_any_element(), est_h));
                    }
                    return stack.into_any_element();
                }
                let mut col = div().w_full().flex().flex_col().gap(px(5.));
                if !label.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_secondary())
                            .child(label),
                    );
                }
                let mut group = if is_tabs {
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(if underline { 14.0 } else { 2.0 }))
                        .when(!underline, |el| {
                            el.p(px(3.))
                                .rounded(px(10.))
                                .bg(theme::surface_sunken())
                                .border_1()
                                .border_color(theme::border())
                        })
                } else {
                    div().w_full().flex().flex_wrap().gap(px(6.))
                };
                for (index, (option_label, option_value, option_icon)) in
                    options.into_iter().enumerate()
                {
                    let selected = option_value == current;
                    let text = if option_icon.is_empty() {
                        option_label
                    } else {
                        format!("{option_icon} {option_label}")
                    };
                    let mut pill = div()
                        .id(ElementId::Name(
                            format!("ext-ui-select-{}-{index}", short_hash(&id)).into(),
                        ))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .flex_none()
                        .text_size(px(12.))
                        .cursor_pointer()
                        .child(text);
                    if is_tabs {
                        if underline {
                            pill = pill
                                .px(px(4.))
                                .py(px(5.))
                                .border_b_2()
                                .border_color(if selected {
                                    theme::accent()
                                } else {
                                    tint(theme::border(), 0.0)
                                })
                                .text_color(if selected {
                                    theme::accent()
                                } else {
                                    theme::text_secondary()
                                })
                                .when(selected, |el| el.font_weight(FontWeight::SEMIBOLD))
                                .hover(|style| style.text_color(theme::accent()));
                        } else {
                            pill = pill.px(px(10.)).py(px(5.)).rounded(px(8.));
                            if selected {
                                pill = pill
                                    .bg(theme::surface_elevated())
                                    .border_1()
                                    .border_color(tint(theme::accent(), 0.28))
                                    .text_color(theme::accent())
                                    .font_weight(FontWeight::SEMIBOLD);
                            } else {
                                pill = pill
                                    .text_color(theme::text_secondary())
                                    .hover(|style| style.bg(theme::surface_hover()));
                            }
                        }
                    } else {
                        pill = pill.px(px(10.)).py(px(5.)).rounded(px(8.)).border_1();
                        if selected {
                            pill = pill
                                .bg(theme::accent())
                                .border_color(theme::accent())
                                .text_color(theme::text_on_accent())
                                .font_weight(FontWeight::MEDIUM);
                        } else {
                            pill = pill
                                .bg(theme::surface_sunken())
                                .border_color(theme::border())
                                .text_color(theme::text_primary())
                                .hover(|style| style.bg(theme::surface_hover()));
                        }
                    }
                    let id = id.clone();
                    let action = action.clone();
                    let option_value = option_value.clone();
                    pill = pill.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_value_and_maybe_dispatch(
                            id.clone(),
                            option_value.clone(),
                            action.clone(),
                            window,
                            cx,
                        );
                    }));
                    group = group.child(pill);
                }
                col.child(group).into_any_element()
            }
            "progress" => {
                let raw = block.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let frac = if raw > 1.0 { (raw / 100.0) as f32 } else { raw as f32 }.clamp(0.0, 1.0);
                let label = str_at(block, "label").to_string();
                let tone = str_at(block, "tone");
                let color = if tone.is_empty() {
                    theme::accent()
                } else {
                    tone_rgba(tone)
                };
                let show_percent = block.get("showValue").and_then(|v| v.as_bool()).unwrap_or(true);
                let mut col = div().w_full().flex().flex_col().gap(px(5.));
                if !label.is_empty() || show_percent {
                    let mut head = div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.5))
                        .text_color(theme::text_secondary());
                    if !label.is_empty() {
                        head = head.child(div().font_weight(FontWeight::MEDIUM).child(label));
                    }
                    if show_percent {
                        head = head.child(
                            div()
                                .text_color(color)
                                .font_family(mono_family())
                                .child(format!("{:.0}%", frac * 100.0)),
                        );
                    }
                    col = col.child(head);
                }
                col.child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded(px(999.))
                        .bg(theme::track())
                        .overflow_hidden()
                        .child(
                            div()
                                .w(relative(frac))
                                .h_full()
                                .rounded(px(999.))
                                .bg(color),
                        ),
                )
                .into_any_element()
            }
            "badges" => {
                let items = block
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut row = div().flex().flex_wrap().gap(px(6.));
                for item in items {
                    let (text, tone) = match &item {
                        serde_json::Value::String(text) => (text.clone(), String::new()),
                        other => (str_at(other, "text").to_string(), str_at(other, "tone").to_string()),
                    };
                    let color = tone_rgba(if tone.is_empty() { "accent" } else { &tone });
                    row = row.child(
                        div()
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(999.))
                            .bg(tint(color, 0.13))
                            .border_1()
                            .border_color(tint(color, 0.26))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .child(text),
                    );
                }
                row.into_any_element()
            }
            "image" => {
                let src = str_at(block, "src").to_string();
                let caption = str_at(block, "caption").to_string();
                let height = block.get("height").and_then(|v| v.as_f64()).map(|v| v as f32);
                let fit = match str_at(block, "fit") {
                    "cover" => ObjectFit::Cover,
                    _ => ObjectFit::Contain,
                };
                let loaded = self.load_image(&src);
                let mut col = div().w_full().flex().flex_col().gap(px(5.));
                match loaded {
                    Some((image, dims)) => {
                        let max_w = avail_w.max(80.0);
                        let h = height.unwrap_or_else(|| {
                            let (iw, ih) = dims;
                            if iw > 0 && ih > 0 {
                                (max_w * ih as f32 / iw as f32).clamp(60.0, 420.0)
                            } else {
                                180.0
                            }
                        });
                        let h = h.min(doc_max_height(&self.doc) - 120.0).max(40.0);
                        col = col.child(
                            div()
                                .w_full()
                                .h(px(h))
                                .rounded(px(9.))
                                .overflow_hidden()
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::surface_sunken())
                                .child(
                                    img(ImageSource::Render(image))
                                        .w_full()
                                        .h_full()
                                        .object_fit(fit),
                                ),
                        );
                    }
                    None => {
                        col = col.child(
                            div()
                                .w_full()
                                .px(px(10.))
                                .py(px(12.))
                                .rounded(px(8.))
                                .bg(theme::surface_sunken())
                                .text_size(px(11.5))
                                .text_color(theme::ui_text_tertiary())
                                .child(crate::i18n::t("图片无法加载（支持 data:image/...;base64 或本地路径）")),
                        );
                    }
                }
                if !caption.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::text_secondary())
                            .child(caption),
                    );
                }
                col.into_any_element()
            }
            "table" => {
                let headers: Vec<String> = block
                    .get("headers")
                    .and_then(|v| v.as_array())
                    .map(|list| {
                        list.iter()
                            .map(|item| item.as_str().map(str::to_string).unwrap_or_else(|| item.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let rows: Vec<Vec<String>> = block
                    .get("rows")
                    .and_then(|v| v.as_array())
                    .map(|list| {
                        list.iter()
                            .map(|row| {
                                row.as_array()
                                    .map(|cells| {
                                        cells
                                            .iter()
                                            .map(|cell| {
                                                cell.as_str()
                                                    .map(str::to_string)
                                                    .unwrap_or_else(|| cell.to_string())
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut tbl = div().w_full().flex().flex_col().rounded(px(8.)).border_1().border_color(theme::border()).overflow_hidden();
                if !headers.is_empty() {
                    let mut head = div().w_full().flex().bg(theme::surface_sunken()).px(px(10.)).py(px(6.));
                    for cell in headers {
                        head = head.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text_secondary())
                                .child(cell),
                        );
                    }
                    tbl = tbl.child(head);
                }
                for (index, row) in rows.into_iter().enumerate() {
                    let mut line = div()
                        .w_full()
                        .flex()
                        .px(px(10.))
                        .py(px(6.))
                        .when(index > 0, |el| el.border_t_1().border_color(theme::border()));
                    for cell in row {
                        line = line.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(11.5))
                                .text_color(theme::text_primary())
                                .child(cell),
                        );
                    }
                    tbl = tbl.child(line);
                }
                tbl.into_any_element()
            }
            "divider" => {
                let label = str_at(block, "label").trim().to_string();
                if label.is_empty() {
                    div()
                        .w_full()
                        .h(px(1.))
                        .my(px(3.))
                        .bg(theme::separator())
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .my(px(2.))
                        .child(div().flex_1().h(px(1.)).bg(theme::separator()))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(10.5))
                                .text_color(theme::ui_text_tertiary())
                                .child(label),
                        )
                        .child(div().flex_1().h(px(1.)).bg(theme::separator()))
                        .into_any_element()
                }
            }
            "spacer" => {
                let flex_space = block.get("flex").and_then(|v| v.as_bool()).unwrap_or(false);
                if flex_space {
                    div().flex_1().min_h(px(4.)).into_any_element()
                } else {
                    div()
                        .w_full()
                        .h(px(block
                            .get("height")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(8.0) as f32))
                        .into_any_element()
                }
            }
            "alert" | "callout" => {
                let tone = str_at(block, "tone");
                let tone_key = if tone.is_empty() { "info" } else { tone };
                let color = tone_rgba(tone_key);
                let icon = str_at(block, "icon");
                let icon_glyph = if !icon.is_empty() {
                    icon.to_string()
                } else {
                    match tone_key.to_ascii_lowercase().as_str() {
                        "danger" | "error" | "red" => "!".to_string(),
                        "warn" | "warning" | "amber" | "yellow" => "▲".to_string(),
                        "success" | "ok" | "green" => "✓".to_string(),
                        _ => "i".to_string(),
                    }
                };
                let title = str_at(block, "title").to_string();
                let mut text = str_at(block, "text").to_string();
                if text.is_empty() {
                    text = str_at(block, "message").to_string();
                }
                let mut col = div().flex_1().min_w_0().flex().flex_col().gap(px(2.));
                if !title.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(title),
                    );
                }
                if !text.is_empty() {
                    col = col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(11.5))
                            .line_height(px(18.))
                            .text_color(theme::text_primary())
                            .child(text),
                    );
                }
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(9.))
                    .px(px(11.))
                    .py(px(9.))
                    .rounded(px(10.))
                    .bg(tint(color, 0.10))
                    .border_1()
                    .border_color(tint(color, 0.28))
                    .child(
                        div()
                            .flex_none()
                            .mt(px(1.))
                            .w(px(18.))
                            .h(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(999.))
                            .bg(tint(color, 0.20))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(icon_glyph),
                    )
                    .child(col)
                    .into_any_element()
            }
            "stats" | "stat" => {
                let items: Vec<serde_json::Value> = if let Some(list) =
                    block.get("items").and_then(|v| v.as_array())
                {
                    list.clone()
                } else {
                    vec![block.clone()]
                };
                let mut row = div().w_full().flex().flex_wrap().gap(px(8.));
                for item in &items {
                    let label = str_at(item, "label").to_string();
                    let mut value = str_at(item, "value").to_string();
                    if value.is_empty() {
                        if let Some(v) = item.get("value") {
                            if !v.is_null() {
                                value = match v {
                                    serde_json::Value::String(text) => text.clone(),
                                    other => other.to_string(),
                                };
                            }
                        }
                    }
                    let hint = str_at(item, "hint").to_string();
                    let icon = str_at(item, "icon").to_string();
                    let tone = str_at(item, "tone");
                    let color = if tone.is_empty() {
                        theme::text_primary()
                    } else {
                        tone_rgba(tone)
                    };
                    let mut card = div()
                        .flex_1()
                        .min_w(px(112.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .px(px(11.))
                        .py(px(9.))
                        .rounded(px(10.))
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::border());
                    let mut top = div().w_full().flex().items_center().gap(px(5.));
                    if !icon.is_empty() {
                        top = top.child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(color)
                                .child(icon),
                        );
                    }
                    top = top.child(
                        div()
                            .min_w_0()
                            .text_size(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(value),
                    );
                    card = card.child(top);
                    if !label.is_empty() {
                        card = card.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme::text_secondary())
                                .child(label),
                        );
                    }
                    if !hint.is_empty() {
                        card = card.child(
                            div()
                                .text_size(px(10.))
                                .text_color(theme::ui_text_tertiary())
                                .child(hint),
                        );
                    }
                    row = row.child(card);
                }
                row.into_any_element()
            }
            "grid" | "cards" => {
                let items = block
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let desired_cols = block
                    .get("columns")
                    .or_else(|| block.get("cols"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(2)
                    .clamp(1, 6) as usize;
                let gap = block.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32;
                let inner = avail_w.max(80.0);
                let cols = if self.responsive {
                    let min_card = block
                        .get("minCardWidth")
                        .and_then(|v| v.as_f64())
                        .map(|v| v as f32)
                        .unwrap_or(120.0)
                        .clamp(72.0, 320.0);
                    let fit_cols =
                        ((inner + gap + 1.0) / (min_card + gap)).floor().max(1.0) as usize;
                    desired_cols.min(fit_cols).max(1)
                } else {
                    desired_cols
                };
                let card_w = ((inner - gap * cols.saturating_sub(1) as f32 - 1.0) / cols as f32)
                    .max(80.0);
                let mut grid = div().w_full().flex().flex_wrap().gap(px(gap));
                for (index, item) in items.into_iter().enumerate() {
                    let title = str_at(&item, "title").to_string();
                    let mut text = str_at(&item, "text").to_string();
                    if text.is_empty() {
                        text = str_at(&item, "description").to_string();
                    }
                    if text.is_empty() {
                        text = str_at(&item, "subtitle").to_string();
                    }
                    let label = str_at(&item, "label").to_string();
                    let icon = str_at(&item, "icon").to_string();
                    let badge = str_at(&item, "badge").to_string();
                    let tone = str_at(&item, "tone");
                    let color = if tone.is_empty() {
                        theme::accent()
                    } else {
                        tone_rgba(tone)
                    };
                    let action = str_at(&item, "action").to_string();
                    let mut card = div()
                        .id(ElementId::Name(format!("ext-ui-card-{index}").into()))
                        .w(px(card_w))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(9.))
                        .rounded(px(10.))
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::border());
                    if !icon.is_empty() || !title.is_empty() || !label.is_empty() {
                        let mut head = div().w_full().flex().items_center().gap(px(6.));
                        if !icon.is_empty() {
                            head = head.child(
                                div()
                                    .flex_none()
                                    .w(px(24.))
                                    .h(px(24.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(7.))
                                    .bg(tint(color, 0.13))
                                    .text_size(px(13.))
                                    .text_color(color)
                                    .child(icon),
                            );
                        }
                        let display_title = if !title.is_empty() { title } else { label };
                        if !display_title.is_empty() {
                            head = head.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_primary())
                                    .child(display_title),
                            );
                        }
                        if !badge.is_empty() {
                            head = head.child(
                                div()
                                    .flex_none()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(tint(color, 0.13))
                                    .text_size(px(9.5))
                                    .text_color(color)
                                    .child(badge),
                            );
                        }
                        card = card.child(head);
                    }
                    if !text.is_empty() {
                        card = card.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.))
                                .line_height(px(16.5))
                                .text_color(theme::text_secondary())
                                .child(text),
                        );
                    }
                    if !action.is_empty() {
                        card = card
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .bg(theme::surface_hover())
                                    .border_color(tint(theme::accent(), 0.5))
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.dispatch_action(action.clone(), window, cx);
                            }));
                    }
                    grid = grid.child(card);
                }
                grid.into_any_element()
            }
            "group" => {
                let gid = str_at(block, "id").to_string();
                let title = str_at(block, "title").to_string();
                let status = str_at(block, "status").trim().to_ascii_lowercase();
                let collapsible = block
                    .get("collapsible")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let doc_collapsed = block
                    .get("collapsed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let collapsed = self
                    .group_collapsed
                    .get(&gid)
                    .copied()
                    .unwrap_or(doc_collapsed);
                let children = block
                    .get("children")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let gap = block.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32;
                let mut outer = div()
                    .w_full()
                    .min_w_0()
                    .rounded(px(10.))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .overflow_hidden();
                let mut head = div()
                    .id(ElementId::Name(
                        format!("ext-ui-group-head-{}", short_hash(&gid)).into(),
                    ))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(11.))
                    .py(px(8.));
                if collapsible {
                    let gid_click = gid.clone();
                    head = head
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::surface_hover()))
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _window, cx| {
                                let now = this
                                    .group_collapsed
                                    .get(&gid_click)
                                    .copied()
                                    .unwrap_or(doc_collapsed);
                                this.group_collapsed.insert(gid_click.clone(), !now);
                                cx.notify();
                            },
                        ));
                }
                let dot_color = match status.as_str() {
                    "loading" | "pending" | "running" => Some(theme::accent()),
                    "error" | "err" | "failed" | "fail" => Some(theme::danger()),
                    "ok" | "done" | "success" => Some(tone_rgba("success")),
                    _ => None,
                };
                if let Some(color) = dot_color {
                    head = head.child(
                        div()
                            .flex_none()
                            .w(px(6.))
                            .h(px(6.))
                            .rounded(px(999.))
                            .bg(color),
                    );
                }
                head = head.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child(title),
                );
                if collapsible {
                    head = head.child(icon_glyph(
                        if collapsed { "chevron-right" } else { "chevron-down" },
                        theme::ui_text_tertiary(),
                        14.0,
                    ));
                }
                outer = outer.child(head);
                if !collapsed {
                    let prev_salt = std::mem::replace(&mut self.render_salt, gid.clone());
                    let mut body = div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(gap))
                        .px(px(11.))
                        .pb(px(10.))
                        .pt(px(2.));
                    let inner_avail = (avail_w - 22.0).max(60.0);
                    for child in &children {
                        body = body.child(self.render_block(child, cx, inner_avail));
                    }
                    self.render_salt = prev_salt;
                    outer = outer.child(body);
                }
                outer.into_any_element()
            }
            "row" => {
                let children = block
                    .get("children")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let gap = block.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32;
                let align = str_at(block, "align");
                let justify = str_at(block, "justify");
                let wrap = block.get("wrap").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut row = div().w_full().flex().items_center().gap(px(gap));
                if wrap {
                    row = row.flex_wrap();
                }
                row = match align {
                    "start" => row.items_start(),
                    "end" => row.items_end(),
                    "stretch" => row.items_stretch(),
                    _ => row,
                };
                row = match justify {
                    "center" => row.justify_center(),
                    "end" | "right" => row.justify_end(),
                    "between" => row.justify_between(),
                    "around" => row.justify_around(),
                    _ => row,
                };
                let cell_avail = if wrap {
                    avail_w.max(60.0)
                } else {
                    let count = children.len().max(1) as f32;
                    ((avail_w - gap * (count - 1.0)) / count).max(60.0)
                };
                for child in &children {
                    let width = child.get("width").and_then(|v| v.as_f64());
                    let child_avail = width
                        .map(|w| w as f32)
                        .unwrap_or(cell_avail)
                        .clamp(60.0, 2000.0);
                    let rendered = self.render_block(child, cx, child_avail);
                    let flex_val = child.get("flex");
                    let flex_none = match flex_val {
                        Some(v) if v.is_boolean() => v.as_bool() == Some(false),
                        Some(v) => v.as_f64().map(|n| n <= 0.0).unwrap_or(false),
                        None => false,
                    };
                    let mut cell = div().min_w_0();
                    if let Some(width) = width {
                        cell = cell.flex_none().w(px(width as f32));
                    } else if flex_none {
                        cell = cell.flex_none();
                    } else {
                        cell = cell.flex_1();
                    }
                    row = row.child(cell.child(rendered));
                }
                row.into_any_element()
            }
            "col" | "box" => {
                let children = block
                    .get("children")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let gap = block.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0) as f32;
                let pad = block
                    .get("padding")
                    .or_else(|| block.get("pad"))
                    .and_then(|v| v.as_f64())
                    .map(|v| v as f32)
                    .unwrap_or(if kind == "box" { 10.0 } else { 0.0 });
                let radius = block
                    .get("radius")
                    .and_then(|v| v.as_f64())
                    .map(|v| v as f32)
                    .unwrap_or(if kind == "box" { 10.0 } else { 0.0 });
                let tone = str_at(block, "tone");
                let mut col = div().w_full().flex().flex_col().gap(px(gap));
                if pad > 0.0 {
                    col = col.px(px(pad)).py(px(pad));
                }
                if kind == "box" || !tone.is_empty() {
                    col = col
                        .rounded(px(radius.max(6.)))
                        .bg(if tone.is_empty() {
                            theme::surface_sunken()
                        } else {
                            tint(tone_rgba(tone), 0.09)
                        })
                        .border_1()
                        .border_color(if tone.is_empty() {
                            theme::border()
                        } else {
                            tint(tone_rgba(tone), 0.25)
                        });
                }
                let title = str_at(block, "title").to_string();
                let subtitle = str_at(block, "subtitle").to_string();
                if !title.is_empty() || !subtitle.is_empty() {
                    let mut head = div().w_full().flex().flex_col().gap(px(1.));
                    if !title.is_empty() {
                        head = head.child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text_secondary())
                                .child(title),
                        );
                    }
                    if !subtitle.is_empty() {
                        head = head.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme::ui_text_tertiary())
                                .child(subtitle),
                        );
                    }
                    col = col.child(head);
                }
                if kind == "box" && block.get("divider").and_then(|v| v.as_bool()).unwrap_or(false)
                {
                    col = col.child(div().w_full().h(px(1.)).bg(theme::separator()));
                }
                let inner_avail = (avail_w - pad * 2.0).max(60.0);
                for child in &children {
                    col = col.child(self.render_block(child, cx, inner_avail));
                }
                col.into_any_element()
            }
            _ => {
                let text = str_at(block, "text").to_string();
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.5))
                    .line_height(px(20.))
                    .text_color(theme::text_primary())
                    .child(text)
                    .into_any_element()
            }
        }
    }

    fn render_button(
        &self,
        spec: &serde_json::Value,
        id: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = str_at(spec, "label").to_string();
        let action = str_at(spec, "action").to_string();
        let variant = str_at(spec, "variant").trim().to_ascii_lowercase();
        let icon = str_at(spec, "icon").to_string();
        let full = spec.get("full").and_then(|v| v.as_bool()).unwrap_or(false);
        let direct = spec
            .get("copy")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
            || spec
                .get("speak")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false)
            || spec
                .get("audioUrl")
                .or_else(|| spec.get("audio_url"))
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
        let disabled = spec.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false)
            || (action.is_empty() && !direct);
        let icon_only = !icon.is_empty() && label.trim().is_empty();
        let (pad_x, pad_y, font_size) = if icon_only {
            (0.0, 0.0, 12.0)
        } else {
            match str_at(spec, "size").to_ascii_lowercase().as_str() {
                "sm" | "small" => (10.0, 4.0, 11.5),
                "lg" | "large" => (17.0, 8.0, 13.5),
                _ => (13.0, 6.0, 12.5),
            }
        };
        let effective_variant = if variant.is_empty() && icon_only {
            "ghost".to_string()
        } else {
            variant.clone()
        };
        let fg = match effective_variant.as_str() {
            "primary" | "accent" => theme::text_on_accent(),
            "ghost" | "link" => theme::text_secondary(),
            "danger" | "destructive" => theme::danger(),
            "soft" | "outline" => theme::accent(),
            "success" => tone_rgba("success"),
            "warning" | "warn" => tone_rgba("warning"),
            _ => theme::text_primary(),
        };
        let seed = format!(
            "{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
            self.render_salt,
            label,
            icon,
            action,
            str_at(spec, "tooltip"),
            str_at(spec, "copy")
        );
        let mut button = div()
            .id(ElementId::Name(format!("{id}-{:x}", short_hash(&seed)).into()))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .font_weight(FontWeight::MEDIUM);
        if icon_only {
            button = button.w(px(28.)).h(px(28.)).rounded(px(8.));
        } else {
            button = button
                .px(px(pad_x))
                .py(px(pad_y))
                .rounded(px(9.))
                .border_1()
                .text_size(px(font_size));
        }
        if icon_only {
            button = button.child(icon_glyph(&icon, fg, 15.0));
        } else if icon.is_empty() {
            button = button.child(label.clone());
        } else {
            button = button.child(icon_glyph(&icon, fg, 14.0)).child(label.clone());
        }
        if full {
            button = button.w_full();
        }
        button = match effective_variant.as_str() {
            "primary" | "accent" => button
                .bg(theme::accent())
                .border_color(theme::accent())
                .text_color(theme::text_on_accent())
                .when(!disabled, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(theme::accent_glow()))
                }),
            "soft" => button
                .bg(tint(theme::accent(), 0.14))
                .border_color(tint(theme::accent(), 0.28))
                .text_color(theme::accent())
                .when(!disabled, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(tint(theme::accent(), 0.22)))
                }),
            "outline" => button
                .bg(theme::surface())
                .border_color(tint(theme::accent(), 0.75))
                .text_color(theme::accent())
                .when(!disabled, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(tint(theme::accent(), 0.10)))
                }),
            "ghost" | "link" => button
                .bg(tint(theme::surface(), 0.0))
                .border_color(tint(theme::border(), 0.0))
                .text_color(if icon_only {
                    theme::text_secondary()
                } else {
                    theme::accent()
                })
                .when(!disabled, |el| {
                    el.cursor_pointer().hover(|style| {
                        if icon_only {
                            style.bg(theme::surface_hover())
                        } else {
                            style.bg(tint(theme::accent(), 0.10))
                        }
                    })
                }),
            "danger" | "destructive" => button
                .bg(tint(theme::danger(), 0.13))
                .border_color(tint(theme::danger(), 0.55))
                .text_color(theme::danger())
                .when(!disabled, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(tint(theme::danger(), 0.22)))
                }),
            "success" => {
                let color = tone_rgba("success");
                button
                    .bg(tint(color, 0.14))
                    .border_color(tint(color, 0.45))
                    .text_color(color)
                    .when(!disabled, |el| {
                        el.cursor_pointer()
                            .hover(|style| style.bg(tint(color, 0.22)))
                    })
            }
            "warning" | "warn" => {
                let color = tone_rgba("warning");
                button
                    .bg(tint(color, 0.14))
                    .border_color(tint(color, 0.45))
                    .text_color(color)
                    .when(!disabled, |el| {
                        el.cursor_pointer()
                            .hover(|style| style.bg(tint(color, 0.22)))
                    })
            }
            _ => button
                .bg(theme::surface_sunken())
                .border_color(theme::border())
                .text_color(theme::text_primary())
                .when(!disabled, |el| {
                    el.cursor_pointer().hover(|style| style.bg(theme::surface_hover()))
                }),
        };
        let tip = {
            let raw = str_at(spec, "tooltip").trim();
            if raw.is_empty() {
                str_at(spec, "title").trim().to_string()
            } else {
                raw.to_string()
            }
        };
        if !tip.is_empty() {
            button = button.tooltip(crate::settings_ui::hover_tip(tip));
        }
        if disabled {
            button = button.opacity(0.45);
        } else {
            let click_spec = spec.clone();
            let click_action = action.clone();
            button = button.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if let Some(copy_text) = click_spec.get("copy").and_then(|v| v.as_str()) {
                    if !copy_text.is_empty() {
                        let text = interpolate(copy_text, &this.values);
                        let _ = win32::write_clipboard_text(&text);
                        this.flash(crate::i18n::t("已复制"), cx);
                        return;
                    }
                }
                if let Some(speak_text) = click_spec.get("speak").and_then(|v| v.as_str()) {
                    if !speak_text.is_empty() {
                        speak_async(interpolate(speak_text, &this.values));
                        return;
                    }
                }
                if let Some(audio_url) = click_spec
                    .get("audioUrl")
                    .or_else(|| click_spec.get("audio_url"))
                    .and_then(|v| v.as_str())
                {
                    if !audio_url.is_empty() {
                        play_audio_url_async(interpolate(audio_url, &this.values));
                        return;
                    }
                }
                this.dispatch_action(click_action.clone(), window, cx);
            }));
        }
        button.into_any_element()
    }

    /// 小型 Markdown：标题 / 列表 / 引用 / 代码块 / 分隔线 / 段落，行内支持 **粗体**、*斜体*、`代码`。
    fn render_markdown(&mut self, text: &str) -> AnyElement {
        let mut col = div().w_full().flex().flex_col().gap(px(5.));
        let lines: Vec<&str> = text.lines().collect();
        let mut index = 0usize;
        while index < lines.len() {
            let line = lines[index];
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") {
                // 收集到下一个 ``` 为止
                let mut code_lines: Vec<&str> = Vec::new();
                index += 1;
                while index < lines.len() && !lines[index].trim_start().starts_with("```") {
                    code_lines.push(lines[index]);
                    index += 1;
                }
                index += 1; // 跳过结束围栏
                let mut boxed = div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(8.))
                    .bg(theme::surface_sunken())
                    .border_1()
                    .border_color(theme::border())
                    .font_family(mono_family())
                    .text_size(px(11.5))
                    .line_height(px(17.5))
                    .text_color(theme::text_primary());
                for code in &code_lines {
                    boxed = boxed.child(div().w_full().min_w_0().child(code.to_string()));
                }
                col = col.child(boxed);
                continue;
            }
            index += 1;
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "---" || trimmed == "***" {
                col = col.child(div().w_full().h(px(1.)).my(px(2.)).bg(theme::separator()));
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("# ") {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(16.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child(rest.to_string()),
                );
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("## ") {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child(rest.to_string()),
                );
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("### ") {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child(rest.to_string()),
                );
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
                col = col.child(
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_none()
                                .mt(px(7.))
                                .w(px(4.))
                                .h(px(4.))
                                .rounded(px(999.))
                                .bg(theme::accent()),
                        )
                        .child(div().flex_1().min_w_0().child(self.inline_text(rest))),
                );
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("> ") {
                col = col.child(
                    div()
                        .w_full()
                        .border_l_2()
                        .border_color(theme::accent())
                        .pl(px(9.))
                        .py(px(1.))
                        .text_color(theme::text_secondary())
                        .child(self.inline_text(rest)),
                );
                continue;
            }
            col = col.child(div().w_full().min_w_0().child(self.inline_text(line)));
        }
        col.into_any_element()
    }

    /// 行内样式：用 `StyledText::with_highlights` 做粗体 / 斜体 / 行内代码。
    fn inline_text(&self, text: &str) -> AnyElement {
        let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        let mut out = String::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == '`' {
                if let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '`') {
                    let start = out.len();
                    for ch in &chars[i + 1..end] {
                        out.push(*ch);
                    }
                    let style = HighlightStyle {
                        color: Some(gpui::rgb_to_hsla(theme::accent())),
                        background_color: Some(gpui::rgb_to_hsla(theme::accent_soft())),
                        ..Default::default()
                    };
                    highlights.push((start..out.len(), style));
                    i = end + 1;
                    continue;
                }
            }
            if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
                if let Some(end) = (i + 2..chars.len().saturating_sub(1))
                    .find(|&j| chars[j] == '*' && chars[j + 1] == '*')
                {
                    let start = out.len();
                    for ch in &chars[i + 2..end] {
                        out.push(*ch);
                    }
                    let style = HighlightStyle {
                        font_weight: Some(FontWeight::SEMIBOLD),
                        ..Default::default()
                    };
                    highlights.push((start..out.len(), style));
                    i = end + 2;
                    continue;
                }
            }
            if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] != ' ' {
                if let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '*' && chars[j - 1] != ' ') {
                    let start = out.len();
                    for ch in &chars[i + 1..end] {
                        out.push(*ch);
                    }
                    let style = HighlightStyle {
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    };
                    highlights.push((start..out.len(), style));
                    i = end + 1;
                    continue;
                }
            }
            // 链接语法 [文字](地址) → 只显示文字（强调色）；可点击的交互请用 list / buttons
            if chars[i] == '[' {
                let mut j = i + 1;
                let mut label = String::new();
                while j < chars.len() && chars[j] != ']' {
                    label.push(chars[j]);
                    j += 1;
                }
                if j + 1 < chars.len() && chars[j] == ']' && chars[j + 1] == '(' {
                    let mut k = j + 2;
                    let mut url = String::new();
                    while k < chars.len() && chars[k] != ')' {
                        url.push(chars[k]);
                        k += 1;
                    }
                    if k < chars.len() && chars[k] == ')' {
                        let start = out.len();
                        let shown = if url.is_empty() { label.clone() } else { label.clone() };
                        out.push_str(&shown);
                        let style = HighlightStyle {
                            color: Some(gpui::rgb_to_hsla(theme::accent())),
                            ..Default::default()
                        };
                        highlights.push((start..out.len(), style));
                        i = k + 1;
                        continue;
                    }
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        if highlights.is_empty() {
            return div()
                .w_full()
                .min_w_0()
                .text_size(px(12.5))
                .line_height(px(19.5))
                .text_color(theme::text_primary())
                .child(out)
                .into_any_element();
        }
        // 合并相邻 / 重叠区间，保证 run 覆盖整段文字
        highlights.sort_by_key(|(range, _)| range.start);
        let mut merged: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        for (range, style) in highlights {
            if range.is_empty() || range.end > out.len() {
                continue;
            }
            if let Some((last_range, last_style)) = merged.last_mut() {
                if range.start < last_range.end {
                    let overlap_end = range.end.max(last_range.end);
                    last_range.end = overlap_end;
                    if last_style.color.is_none() {
                        last_style.color = style.color;
                    }
                    continue;
                }
            }
            merged.push((range, style));
        }
        div()
            .w_full()
            .min_w_0()
            .text_size(px(12.5))
            .line_height(px(19.5))
            .text_color(theme::text_primary())
            .child(StyledText::new(out).with_highlights(merged))
            .into_any_element()
    }

    fn load_image(&mut self, src: &str) -> Option<(Arc<RenderImage>, (u32, u32))> {
        if let Some(cached) = self.images.get(src) {
            return cached.clone().map(|image| (image, (0, 0)));
        }
        let bytes: Option<Vec<u8>> = if let Some(rest) = src.strip_prefix("data:") {
            rest.split_once(",")
                .and_then(|(_, data)| crate::ext_sys::base64_decode(data).ok())
        } else if !src.trim().is_empty() {
            let path = std::path::Path::new(src.trim());
            if path.is_file() && path.metadata().map(|m| m.len() <= 24 * 1024 * 1024).unwrap_or(false) {
                std::fs::read(path).ok()
            } else {
                None
            }
        } else {
            None
        };
        let decoded = bytes.and_then(|bytes| {
            let image = image::load_from_memory(&bytes).ok()?;
            let (w, h) = (image.width(), image.height());
            let mut rgba = image.to_rgba8();
            for pixel in rgba.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            let render = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
            Some((render, (w, h)))
        });
        self.images.insert(src.to_string(), decoded.as_ref().map(|(img, _)| img.clone()));
        decoded
    }
}

/// 递归遍历文档里所有块（包括 `header`、`blocks` 与嵌套 `children`）。
fn walk_blocks<'a>(
    node: &'a serde_json::Value,
    visit: &mut impl FnMut(&'a serde_json::Value),
) {
    match node {
        serde_json::Value::Array(items) => {
            for item in items {
                walk_blocks(item, visit);
            }
        }
        serde_json::Value::Object(map) => {
            if map.get("type").is_some() {
                visit(node);
            }
            for key in ["header", "blocks", "children"] {
                if let Some(child) = map.get(key) {
                    walk_blocks(child, visit);
                }
            }
        }
        _ => {}
    }
}

fn doc_placeholder(doc: &serde_json::Value, id: &str) -> String {
    let mut placeholder = String::new();
    walk_blocks(doc, &mut |block| {
        if placeholder.is_empty()
            && str_at(block, "type") == "input"
            && str_at(block, "id") == id
        {
            placeholder = str_at(block, "placeholder").to_string();
        }
    });
    placeholder
}

fn doc_input_font_size(doc: &serde_json::Value, id: &str) -> f32 {
    let mut size = 12.5f32;
    walk_blocks(doc, &mut |block| {
        if str_at(block, "type") == "input" && str_at(block, "id") == id {
            if let Some(value) = block.get("fontSize").and_then(|v| v.as_f64()) {
                size = (value as f32).clamp(10.0, 24.0);
            } else if str_at(block, "variant").eq_ignore_ascii_case("ghost")
                || block.get("size").and_then(|v| v.as_str()) == Some("lg")
            {
                size = 14.5;
            }
        }
    });
    size
}

fn doc_has_control(doc: &serde_json::Value, id: &str) -> bool {
    let mut found = false;
    walk_blocks(doc, &mut |block| {
        let kind = str_at(block, "type");
        if matches!(kind, "input" | "toggle" | "select" | "tabs") && str_at(block, "id") == id {
            found = true;
        }
    });
    found
}

/// 收集 `input` 控件的 `(id, 初始值, 占位符)` 以及 toggle/select 的初始值。
fn collect_input_defaults(
    doc: &serde_json::Value,
    inputs: &mut Vec<(String, String, String)>,
    values: &mut HashMap<String, String>,
) {
    walk_blocks(doc, &mut |block| {
        let kind = str_at(block, "type");
        match kind {
            "input" => {
                let id = str_at(block, "id").to_string();
                if !id.is_empty() {
                    let initial = str_at(block, "value").to_string();
                    let placeholder = str_at(block, "placeholder").to_string();
                    if !inputs.iter().any(|(existing, _, _)| existing == &id) {
                        inputs.push((id.clone(), initial.clone(), placeholder));
                    }
                    values.entry(id).or_insert(initial);
                }
            }
            "toggle" => {
                let id = str_at(block, "id").to_string();
                if !id.is_empty() {
                    let value = block.get("value").and_then(|v| v.as_bool()).unwrap_or(false);
                    values.entry(id).or_insert_with(|| value.to_string());
                }
            }
            "select" | "tabs" => {
                let id = str_at(block, "id").to_string();
                if !id.is_empty() {
                    let value = match block.get("value") {
                        Some(serde_json::Value::String(text)) => text.clone(),
                        Some(other) if !other.is_null() => other.to_string(),
                        _ => String::new(),
                    };
                    values.entry(id).or_insert(value);
                }
            }
            _ => {}
        }
    });
}

/// 把 `{{id}}` / `{{values.id}}` 替换成控件当前值（支持在 copy/paste/openUrl 的文本里用）。
fn interpolate(text: &str, values: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let key = after[..end].trim();
        let key = key.strip_prefix("values.").unwrap_or(key);
        match values.get(key) {
            Some(value) => out.push_str(value),
            None => {
                out.push_str("{{");
                out.push_str(&after[..end]);
                out.push_str("}}");
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

impl ExtUiView {
    /// Win10 下窗口区域裁剪必须跟着客户区尺寸走：尺寸变了（手动缩放、fit_client_size、
    /// 换文档重排）就按当前客户区重裁一次，再设置圆角半径与根元素一致，避免右侧/底部露白。
    fn sync_round_region(&mut self, window: &Window) {
        let Some(hwnd) = win32::hwnd_of(window) else {
            return;
        };
        let viewport = window.viewport_size();
        let scale = window.scale_factor().max(0.01);
        let key = (
            f32::from(viewport.width).round().max(0.0) as u32,
            f32::from(viewport.height).round().max(0.0) as u32,
            (scale * 100.0).round() as u32,
        );
        if key.0 == 0 || key.1 == 0 || self.applied_round == Some(key) {
            return;
        }
        win32::refresh_round_region_with(hwnd, scale, CARD_RADIUS);
        self.applied_round = Some(key);
    }
}

impl Render for ExtUiView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.pending_dropdown = None;
        // 拖拽缩放期间不重算圆角 Region（Win10 的 SetWindowRgn 每帧调用很卡），
        // 松手后在 finish_gesture 里统一裁一次。
        if self.gesture.is_none() {
            self.sync_round_region(window);
        }
        if self.close_on_blur {
            self.watch_blur(cx);
        }
        let doc = self.doc.clone();
        let title = str_at(&doc, "title").trim().to_string();
        let subtitle = str_at(&doc, "subtitle").trim().to_string();
        let icon = str_at(&doc, "icon").trim().to_string();
        let accent = accent_by_name(str_at(&doc, "accent"));
        let title_text = if title.is_empty() {
            self.ext_name.clone()
        } else {
            title
        };
        let show_header_pref = window_flag(&doc, "showHeader", true);
        let has_header = show_header_pref;
        let gesture_view = cx.entity().downgrade();
        let move_view = gesture_view.clone();
        let up_view = gesture_view;
        let mut root = div()
            .id("ext-ui-root")
            .relative()
            .w(relative(1.))
            .h(relative(1.))
            .flex()
            .flex_col()
            .rounded(px(CARD_RADIUS))
            .bg(theme::surface_elevated())
            .border_1()
            .border_color(tint(theme::border(), 0.9))
            .overflow_hidden()
            .font_family(theme::font_family())
            .text_color(theme::text_primary())
            .track_focus(&self.focus_handle)
            .on_mouse_move_all(move |event, phase, _hitbox, window, cx| {
                if phase != gpui::DispatchPhase::Bubble {
                    return;
                }
                let position = event.position;
                move_view
                    .update(cx, |this, cx| {
                        if this.gesture.is_some() {
                            this.update_gesture(window, cx);
                        }
                        if this.vbar_drag.is_some() || this.hbar_drag.is_some() {
                            this.update_scroll_drags(position, cx);
                        }
                    })
                    .ok();
            })
            .on_mouse_up_all(move |_event, phase, _hitbox, window, cx| {
                if phase != gpui::DispatchPhase::Bubble {
                    return;
                }
                up_view
                    .update(cx, |this, cx| {
                        if this.gesture.is_some() {
                            this.finish_gesture(window, cx);
                        }
                        let mut changed = false;
                        if this.vbar_drag.take().is_some() {
                            changed = true;
                        }
                        if this.hbar_drag.take().is_some() {
                            changed = true;
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .ok();
            })
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                let key = event.keystroke.key.as_str();
                if key.eq_ignore_ascii_case("escape") {
                    this.close_on_escape(cx);
                }
            }));

        let pin_color = if self.pinned {
            accent
        } else {
            theme::ui_text_tertiary()
        };

        if has_header {
            let mut header = div()
                .id("ext-ui-header")
                .w_full()
                .h(px(if subtitle.is_empty() {
                    HEADER_H_COMPACT
                } else {
                    HEADER_H
                }))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(10.))
                .pl(px(BODY_PAD))
                .pr(px(10.))
                .bg(tint(accent, 0.055))
                .border_b_1()
                .border_color(theme::separator());
            if self.movable {
                header = header.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                        this.start_move(window, cx);
                    }),
                );
            }
            let header_icon_glyph = if icon.is_empty() {
                "✦".to_string()
            } else {
                icon
            };
            header = header.child(
                div()
                    .flex_none()
                    .w(px(32.))
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(9.))
                    .bg(tint(accent, 0.13))
                    .border_1()
                    .border_color(tint(accent, 0.22))
                    .text_size(px(16.))
                    .text_color(accent)
                    .child(header_icon_glyph),
            );
            let mut titles = div().flex_1().min_w_0().flex().flex_col().gap(px(1.));
            titles = titles.child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_primary())
                    .child(title_text),
            );
            if !subtitle.is_empty() {
                titles = titles.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(theme::ui_text_tertiary())
                        .child(subtitle),
                );
            }
            header = header.child(titles);
            if self.busy {
                header = header.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(theme::ui_text_tertiary())
                        .child("…"),
                );
            }
            if self.show_copy {
                header = header.child(
                    div()
                        .id("ext-ui-copy")
                        .occlude()
                        .flex_none()
                        .w(px(26.))
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .text_size(px(13.))
                        .text_color(theme::ui_text_tertiary())
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::surface_hover()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                            let text = doc_plain_text(&this.doc);
                            let _ = win32::write_clipboard_text(&text);
                            this.flash(crate::i18n::t("已复制"), cx);
                        }))
                        .child("⧉"),
                );
            }
            if self.show_pin {
                let mut pin_btn = div()
                    .id("ext-ui-pin")
                    .occlude()
                    .flex_none()
                    .w(px(26.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .text_color(pin_color);
                if self.pinned {
                    pin_btn = pin_btn
                        .bg(tint(accent, 0.16))
                        .border_1()
                        .border_color(tint(accent, 0.35));
                } else {
                    pin_btn = pin_btn.hover(|style| style.bg(theme::surface_hover()));
                }
                header = header.child(
                    pin_btn
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.toggle_pin(window, cx);
                        }))
                        .child(icon_glyph("pin", pin_color, 15.0)),
                );
            }
            header = header.child(
                div()
                    .id("ext-ui-close")
                    .occlude()
                    .flex_none()
                    .w(px(26.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .text_color(theme::ui_text_tertiary())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::surface_hover()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(icon_glyph("x", theme::ui_text_tertiary(), 13.0))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_window(window, cx);
                    })),
            );
            root = root.child(header);
        } else if self.movable || self.show_pin {
            let mut strip = div()
                .id("ext-ui-drag-strip")
                .w_full()
                .h(px(22.))
                .flex_none()
                .flex()
                .items_center()
                .justify_end()
                .px(px(8.))
                .gap(px(2.));
            if self.movable {
                strip = strip.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                        this.start_move(window, cx);
                    }),
                );
            }
            if self.show_pin {
                let mut pin_btn = div()
                    .id("ext-ui-pin-strip")
                    .occlude()
                    .w(px(24.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .text_color(pin_color);
                if self.pinned {
                    pin_btn = pin_btn
                        .bg(tint(accent, 0.16))
                        .border_1()
                        .border_color(tint(accent, 0.35));
                } else {
                    pin_btn = pin_btn.hover(|style| style.bg(theme::surface_hover()));
                }
                strip = strip.child(
                    pin_btn
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.toggle_pin(window, cx);
                        }))
                        .child(icon_glyph("pin", pin_color, 14.0)),
                );
            }
            strip = strip.child(
                div()
                    .id("ext-ui-close-strip")
                    .occlude()
                    .w(px(24.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .text_color(theme::ui_text_tertiary())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::surface_hover()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_window(window, cx);
                    }))
                    .child(icon_glyph("x", theme::ui_text_tertiary(), 12.0)),
            );
            root = root.child(strip);
        } else {
            root = root.child(div().h(px(8.)).flex_none());
        }

        // toast 不放正文流里（否则会把内容顶下去、挤掉底部按钮），在 render 末尾以浮层叠加显示

        let blocks = doc
            .get("blocks")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let viewport_w = f32::from(window.viewport_size().width).max(1.0);
        let content_w = if self.responsive {
            viewport_w.max(self.min_content_width)
        } else {
            self.content_width
        };
        let inner_w = (content_w - BODY_PAD * 2.0).max(80.0);
        // 固定头部：放在滚动区上方，不随引擎结果滚动（MioClip 风格：顶部原文 + 语言栏）
        if let Some(header_block) = doc.get("header").filter(|value| value.is_object()).cloned() {
            let rendered = self.render_block(&header_block, cx, inner_w);
            let mut head_wrap = div()
                .flex_none()
                .flex()
                .flex_col()
                .px(px(BODY_PAD))
                .pt(px(8.))
                .pb(px(8.))
                .border_b_1()
                .border_color(theme::separator());
            if self.responsive {
                head_wrap = head_wrap.w_full();
            } else {
                head_wrap = head_wrap.w(px(content_w));
            }
            root = root.child(head_wrap.child(div().w_full().min_w_0().child(rendered)));
        }
        let mut content = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(BODY_GAP))
            .px(px(BODY_PAD))
            .pt(px(12.))
            .pb(px(BODY_PAD));
        if self.responsive {
            content = content.w_full().min_w(px(self.min_content_width));
        } else {
            content = content.w(px(content_w));
        }
        for block in &blocks {
            let rendered = self.render_block(block, cx, inner_w);
            content = content.child(div().flex_none().w_full().child(rendered));
        }
        let mut body = div()
            .id("ext-ui-body")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .when(self.scroll_x, |el| el.overflow_x_scroll())
            .when(self.scroll_y, |el| el.overflow_y_scroll())
            .track_scroll(&self.scroll)
            .flex()
            .flex_col();
        if !self.responsive && content_w < viewport_w - 1.0 {
            match self.content_align.as_str() {
                "center" => body = body.items_center(),
                "end" | "right" => body = body.items_end(),
                _ => {}
            }
        }
        let mut scroll_area = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(body.child(content));
        if let Some(metrics) = self.scroll_bars() {
            if metrics.show_y {
                scroll_area = scroll_area.child(self.vertical_scrollbar(metrics, cx));
            }
            if metrics.show_x {
                scroll_area = scroll_area.child(self.horizontal_scrollbar(metrics, cx));
            }
        }
        root = root.child(scroll_area);

        let footer = str_at(&doc, "footer").trim().to_string();
        if !footer.is_empty() {
            root = root.child(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(BODY_PAD))
                    .pb(px(10.))
                    .text_size(px(10.5))
                    .text_color(theme::ui_text_tertiary())
                    .child(footer),
            );
        }

        if self.resizable {
            let edges: [(&'static str, ResizeEdge); 8] = [
                ("ext-ui-resize-l", ResizeEdge::Left),
                ("ext-ui-resize-r", ResizeEdge::Right),
                ("ext-ui-resize-t", ResizeEdge::Top),
                ("ext-ui-resize-b", ResizeEdge::Bottom),
                ("ext-ui-resize-tl", ResizeEdge::TopLeft),
                ("ext-ui-resize-tr", ResizeEdge::TopRight),
                ("ext-ui-resize-bl", ResizeEdge::BottomLeft),
                ("ext-ui-resize-br", ResizeEdge::BottomRight),
            ];
            for (id, edge) in edges {
                let mut handle = div().id(id).occlude().absolute().cursor(edge.cursor());
                handle = match edge {
                    ResizeEdge::Left => handle.left(px(0.)).top(px(10.)).bottom(px(10.)).w(px(6.)),
                    ResizeEdge::Right => {
                        handle.right(px(0.)).top(px(10.)).bottom(px(10.)).w(px(6.))
                    }
                    ResizeEdge::Top => handle.top(px(0.)).left(px(10.)).right(px(10.)).h(px(6.)),
                    ResizeEdge::Bottom => {
                        handle.bottom(px(0.)).left(px(10.)).right(px(10.)).h(px(6.))
                    }
                    ResizeEdge::TopLeft => handle.top(px(0.)).left(px(0.)).w(px(12.)).h(px(12.)),
                    ResizeEdge::TopRight => {
                        handle.top(px(0.)).right(px(0.)).w(px(12.)).h(px(12.))
                    }
                    ResizeEdge::BottomLeft => {
                        handle.bottom(px(0.)).left(px(0.)).w(px(12.)).h(px(12.))
                    }
                    ResizeEdge::BottomRight => {
                        handle.bottom(px(0.)).right(px(0.)).w(px(12.)).h(px(12.))
                    }
                };
                root = root.child(handle.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.start_resize(edge, window, cx);
                    }),
                ));
            }
        }

        if let Some((panel, est_h)) = self.pending_dropdown.take() {
            let (ax, ay, aw, ah) = self
                .select_anchor
                .get()
                .unwrap_or((BODY_PAD, 60.0, 120.0, 26.0));
            let vw = f32::from(window.viewport_size().width).max(1.0);
            let vh = f32::from(window.viewport_size().height).max(1.0);
            let panel_w = aw.max(96.0).min((vw - 8.0).max(80.0));
            let left = ax.clamp(4.0, (vw - panel_w - 4.0).max(4.0));
            let mut top = ay + ah + 4.0;
            if top + est_h > vh - 4.0 && ay - est_h - 4.0 >= 4.0 {
                top = ay - est_h - 4.0;
            }
            let top = top.clamp(4.0, (vh - 24.0).max(4.0));
            root = root.child(
                div()
                    .id("ext-ui-compact-popover")
                    .occlude()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(panel_w))
                    .child(panel),
            );
        }

        if let Some((message, _)) = &self.status {
            root = root.child(
                div()
                    .id("ext-ui-toast")
                    .occlude()
                    .absolute()
                    .top(px(34.))
                    .right(px(12.))
                    .max_w(px(280.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .bg(theme::surface_elevated())
                    .border_1()
                    .border_color(tint(accent, 0.4))
                    .text_size(px(11.5))
                    .text_color(accent)
                    .child(message.clone()),
            );
        }

        root
    }
}

fn close_window_and_host(window: &mut Window, _cx: &mut Context<ExtUiView>) {
    window.remove_window();
    HOST.with(|host| *host.borrow_mut() = None);
}

impl ExtUiView {
    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        mark_run_closed(self.live_token);
        close_window_and_host(window, cx);
    }

    fn close_on_escape(&mut self, cx: &mut Context<Self>) {
        let info = HOST.with(|host| {
            host.borrow()
                .as_ref()
                .map(|host| (host.handle, host.entity.clone()))
        });
        if let Some((handle, entity)) = info {
            let token = entity.read(cx).live_token;
            mark_run_closed(token);
            let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        }
        HOST.with(|host| *host.borrow_mut() = None);
    }
}

// ---------------------------------------------------------------------------
// 对外入口
// ---------------------------------------------------------------------------

/// 显示（或刷新）一张扩展 UI 卡片。已有卡片开着就复用它（换文档 / 保留输入值）。
pub fn show_doc(
    cx: &mut App,
    ext: &crate::extensions::Extension,
    params: &BTreeMap<String, String>,
    snapshot: &crate::extensions::SelectionSnapshot,
    doc: serde_json::Value,
) {
    show_doc_for_run(cx, ext, params, snapshot, doc, None);
}

/// 同 [`show_doc`]，并带一个运行令牌：旧运行的迟到推送 / 结果不会覆盖用户已经切换到的界面。
pub fn show_doc_for_run(
    cx: &mut App,
    ext: &crate::extensions::Extension,
    params: &BTreeMap<String, String>,
    snapshot: &crate::extensions::SelectionSnapshot,
    doc: serde_json::Value,
    run_token: Option<u64>,
) {
    if !doc.is_object() {
        return;
    }
    if let Some(token) = run_token {
        if is_run_closed(token) {
            return;
        }
    }
    let (width, height) = measure_doc(&doc);
    SIZE.with(|size| *size.borrow_mut() = (width, height));
    let anchor = current_anchor(cx);

    // 已有窗口：复用
    let existing = HOST.with(|host| {
        host.borrow()
            .as_ref()
            .map(|host| (host.entity.clone(), host.handle, host.hwnd, host.scale))
    });
    if let Some((entity, handle, hwnd, scale)) = existing {
        if let Some(token) = run_token {
            let current = entity.read(cx).live_token;
            if current != 0 && current != token {
                return;
            }
        }
        let doc_for_view = doc.clone();
        let (user_resized, keep_topmost) = entity.update(cx, |view, cx| {
            if let Some(token) = run_token {
                view.live_token = token;
            }
            view.apply_doc(doc_for_view, cx);
            (view.user_resized, view.always_on_top || view.pinned)
        });
        let updated = handle.update(cx, |_view, window, _cx| window.refresh());
        if updated.is_ok() {
            if let Some(hwnd) = hwnd {
                if !user_resized {
                    win32::fit_client_size(hwnd, width, height, scale);
                }
                // 运行期增量刷新：只改卡片内容，不抢焦点、不把窗口拽到前台；
                // 置顶状态始终按 alwaysOnTop（或用户点了钉子）保持。
                if run_token.is_none() {
                    win32::show_window(hwnd);
                    win32::raise_window(hwnd);
                    if keep_topmost {
                        let _ = win32::set_topmost(hwnd, "on");
                    } else {
                        let _ = win32::set_topmost(hwnd, "off");
                    }
                    win32::set_foreground(hwnd);
                } else if keep_topmost {
                    // 卡片开着且要求始终置顶：实时刷新时顺带确保没被别的窗口压下去
                    let _ = win32::set_topmost(hwnd, "on");
                }
            }
            return;
        }
        HOST.with(|host| *host.borrow_mut() = None);
    }

    let scale = crate::cursor::scale_factor(cx);
    let bounds = Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(width), px(height)));
    let before = win32::zed_window_handles();
    let ext_id = ext.id().to_string();
    let ext_key = ext_id.clone();
    let ext_name = ext.name().to_string();
    let params = params.clone();
    let snapshot = snapshot.clone();
    let doc_for_view = doc.clone();
    let remember_position = window_flag(&doc, "rememberPosition", false) && window_resizable(&doc);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            window_decorations: Some(WindowDecorations::Client),
            kind: WindowKind::PopUp,
            focus: true,
            show: false,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |_window, cx| {
            cx.new(|cx| ExtUiView::new(ext_id, ext_name, params, snapshot, doc_for_view, cx))
        },
    );
    let Ok(handle) = opened else {
        return;
    };
    let Ok(entity) = handle.entity(cx) else {
        return;
    };
    if let Some(token) = run_token {
        entity.update(cx, |view, _cx| {
            view.live_token = token;
        });
    }
    let any: AnyWindowHandle = handle.into();
    let hwnd = win32::zed_window_handles()
        .into_iter()
        .find(|candidate| !before.contains(candidate));
    if let Some(hwnd) = hwnd {
        let keep_topmost = {
            let view = entity.read(cx);
            view.always_on_top || view.pinned
        };
        win32::set_rounded_corners_with(hwnd, scale, CARD_RADIUS);
        win32::set_window_border(hwnd, None, 0);
        let mut restored = false;
        if remember_position {
            if let Some((rect, _)) = load_window_state(&ext_key) {
                let min_w = (MIN_WINDOW_W * scale).round() as i32;
                let min_h = (MIN_WINDOW_H * scale).round() as i32;
                let work = win32::window_work_area(hwnd)
                    .unwrap_or((0, 0, 1920, 1080));
                let visible = rect.0 < work.0 + work.2
                    && rect.0 + rect.2 > work.0
                    && rect.1 < work.1 + work.3
                    && rect.1 + rect.3 > work.1;
                if rect.2 >= min_w && rect.3 >= min_h && visible {
                    win32::move_resize_window(hwnd, rect.0, rect.1, rect.2, rect.3);
                    restored = true;
                }
            }
        }
        entity.update(cx, |view, _cx| {
            view.user_resized = restored;
        });
        if !restored {
            win32::fit_client_size(hwnd, width, height, scale);
            place_window(hwnd, width, height, scale, str_at(&doc, "position"), &anchor);
        }
        // 先透明着画一帧把渲染器点着，再亮出来（避免第一帧白闪）
        win32::set_window_opacity(hwnd, 0.0);
        win32::show_window(hwnd);
        let focus_handle = entity.read(cx).focus_handle.clone();
        let _ = any.update(cx, |_view, window, cx| {
            window.focus(&focus_handle, cx);
            window.refresh();
        });
        win32::set_window_opacity(hwnd, 1.0);
        win32::raise_window(hwnd);
        if keep_topmost {
            let _ = win32::set_topmost(hwnd, "on");
            win32::raise_window(hwnd);
        } else {
            let _ = win32::set_topmost(hwnd, "off");
        }
        win32::set_foreground(hwnd);
        win32::show_window(hwnd);
    }
    HOST.with(|host| {
        *host.borrow_mut() = Some(Host {
            handle: any,
            entity,
            hwnd,
            scale,
        })
    });
}

/// 旧结果气泡的替代：纯文本 / Markdown / JSON 都用这张卡片显示（带「复制」「关闭」按钮）。
pub fn show_result(cx: &mut App, title: Option<&str>, body: &str) {
    let trimmed = body.trim();
    let looks_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    let json_pretty: Option<String> = if looks_json {
        serde_json::from_str::<serde_json::Value>(trimmed)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok())
    } else {
        None
    };
    let (content_block, copy_text) = match &json_pretty {
        Some(pretty) => (
            serde_json::json!({"type": "code", "text": pretty}),
            pretty.clone(),
        ),
        None => (
            serde_json::json!({"type": "markdown", "text": body}),
            body.to_string(),
        ),
    };
    let title_text = title
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::i18n::t("结果").to_string());
    let doc = serde_json::json!({
        "title": title_text,
        "icon": "✨",
        "width": 440,
        "maxHeight": 560,
        "position": "cursor",
        "closeOnBlur": true,
        "blocks": [
            content_block,
            {"type": "buttons", "items": [
                {"label": crate::i18n::t("复制"), "action": "copy", "variant": "primary"},
                {"label": crate::i18n::t("关闭"), "action": "close", "variant": "default"}
            ]}
        ],
        "actions": {
            "copy": {"kind": "copy", "text": copy_text},
            "close": {"kind": "close"}
        }
    });
    let host_pseudo = crate::extensions::Extension {
        dir: std::path::PathBuf::new(),
        dir_name: String::new(),
        manifest: crate::extensions::Manifest::default(),
        enabled: true,
        consented: Vec::new(),
        source: String::new(),
        error: None,
        icon_path: None,
    };
    show_doc(
        cx,
        &host_pseudo,
        &BTreeMap::new(),
        &crate::extensions::SelectionSnapshot::default(),
        doc,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupt_placeholder_test() {
        let _ = interpolate("{{x}}-{{values.y}}", &HashMap::new());
    }

    #[test]
    fn measure_and_interpolate() {
        let doc = serde_json::json!({
            "title": "测试",
            "blocks": [
                {"type": "text", "text": "你好\n世界"},
                {"type": "list", "items": [{"title": "a"}, {"title": "b", "subtitle": "c"}]}
            ]
        });
        let (w, h) = measure_doc(&doc);
        assert!((w - DEFAULT_WIDTH).abs() < 0.01);
        assert!(h > 120.0 && h < 600.0, "h={h}");

        let mut values = HashMap::new();
        values.insert("name".to_string(), "世界".to_string());
        assert_eq!(interpolate("你好，{{name}}！{{values.name}}", &values), "你好，世界！世界");
        assert_eq!(interpolate("{{missing}}", &values), "{{missing}}");
    }

    #[test]
    fn input_defaults_collect_nested() {
        let doc = serde_json::json!({
            "blocks": [
                {"type": "input", "id": "q", "value": "abc", "placeholder": "搜"},
                {"type": "row", "children": [
                    {"type": "toggle", "id": "t", "value": true},
                    {"type": "select", "id": "s", "value": "b"}
                ]}
            ]
        });
        let mut inputs = Vec::new();
        let mut values = HashMap::new();
        collect_input_defaults(&doc, &mut inputs, &mut values);
        assert_eq!(inputs, vec![("q".to_string(), "abc".to_string(), "搜".to_string())]);
        assert_eq!(values.get("t").map(String::as_str), Some("true"));
        assert_eq!(values.get("s").map(String::as_str), Some("b"));
    }

    #[test]
    fn window_resize_and_scroll_options() {
        let fixed = serde_json::json!({"window": {"resize": "fixed"}});
        assert!(!window_resizable(&fixed));
        let legacy_fixed = serde_json::json!({"window": {"resizable": false}});
        assert!(!window_resizable(&legacy_fixed));
        let fixed_alias = serde_json::json!({"window": {"fixedSize": true}});
        assert!(!window_resizable(&fixed_alias));
        assert!(window_resizable(&serde_json::json!({"window": {"resize": "resizable"}})));
        assert!(window_resizable(&serde_json::json!({})));

        assert!(!window_responsive(&serde_json::json!({"window": {"responsive": false}})));
        assert!(!window_responsive(&serde_json::json!({"window": {"contentMode": "fixed"}})));
        assert!(window_responsive(&serde_json::json!({"window": {"contentWidth": 520}})));
        assert!((window_content_width(&serde_json::json!({"width": 480})) - 480.0).abs() < 0.01);

        assert_eq!(window_scroll_axes(&serde_json::json!({})), (true, true));
        assert_eq!(
            window_scroll_axes(&serde_json::json!({"window": {"scrollbars": "x"}})),
            (true, false)
        );
        assert_eq!(
            window_scroll_axes(&serde_json::json!({"window": {"scrollbars": false}})),
            (false, false)
        );
        assert_eq!(
            window_scroll_axes(&serde_json::json!({"window": {"scrollbars": "none", "scrollX": true}})),
            (true, false)
        );
    }
}