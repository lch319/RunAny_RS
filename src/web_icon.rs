//! 「打开网址」菜单项的网站图标（favicon）缓存。
//!
//! 和程序图标（`icon_cache.rs`）一个思路：抓到就存进 `exe 同目录/Icon/web/`，
//! 索引 `Icon/web/index.tsv` 记 `站点源(origin)\t文件名`；菜单里每次只用查表，
//! 不会在呼出菜单的时候卡在网络上。
//!
//! - 自动模式：改了菜单 / 启动时后台把缺的补齐（去重、限并发、失败短时间不重试）。
//! - 手动模式：设置里点「获取全部网址图标」强制重抓所有网址项。
//!
//! 抓取顺序：先拉站点首页 HTML，找 `<link rel="...icon...">` 里的候选；
//! 再兜底 `/favicon.ico`、`/apple-touch-icon.png`。只认真正的图片字节
//! （PNG / ICO / JPEG / GIF / WebP / BMP / SVG），对网页报错页说「不」。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::settings::{ActionKind, ItemSetting};

/// 图标子目录（`Icon/web/`）。
const FOLDER: &str = "web";
/// 索引文件名（在 `Icon/web/` 里）。
const INDEX: &str = "index.tsv";
/// 自动模式下，一个站点抓失败后多久不再重试。
const FAIL_BACKOFF: Duration = Duration::from_secs(600);
/// 最多同时发几个请求。
const WORKERS: usize = 6;

thread_local! {
    /// 这次进程里对某个站点的查表结果（按代数失效）
    static SEEN: std::cell::RefCell<HashMap<String, (u64, Option<String>)>> =
        std::cell::RefCell::new(HashMap::new());
}

static SEEN_GEN: AtomicU64 = AtomicU64::new(1);

fn dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("Icon").join(FOLDER);
    if !dir.exists() {
        std::fs::create_dir_all(&dir).ok()?;
    }
    Some(dir)
}

fn index() -> &'static Mutex<HashMap<String, String>> {
    static INDEX_MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    INDEX_MAP.get_or_init(|| Mutex::new(read_index()))
}

fn read_index() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(path) = dir().map(|dir| dir.join(INDEX)) else {
        return map;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return map;
    };
    for line in text.lines() {
        let Some((key, file)) = line.split_once('\t') else {
            continue;
        };
        if key.is_empty() || file.is_empty() {
            continue;
        }
        map.insert(key.to_string(), file.to_string());
    }
    map
}

/// 记下「站点源 → 文件名」并追加进索引（多线程安全；后写的覆盖先写的）。
fn remember(origin: &str, file: &str) {
    let mut map = index().lock().unwrap();
    map.insert(origin.to_string(), file.to_string());
    if let Some(path) = dir().map(|dir| dir.join(INDEX)) {
        use std::io::Write;
        if let Ok(mut handle) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(handle, "{origin}\t{file}");
        }
    }
    drop(map);
    SEEN_GEN.fetch_add(1, Ordering::SeqCst);
}

fn lookup(origin: &str) -> Option<String> {
    let file = index().lock().ok()?.get(origin)?.clone();
    let path = dir()?.join(&file);
    if path.exists() {
        Some(path.to_string_lossy().into_owned())
    } else {
        // 文件被删了：把死记录去掉，下次会重抓
        if let Ok(mut map) = index().lock() {
            map.remove(origin);
        }
        None
    }
}

/// 从一条「打开网址」动作里取出可用的网址（去掉首尾空白）。
pub fn url_of_value(value: &str) -> Option<&str> {
    let text = value.trim().trim_matches('"');
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(text)
    } else {
        None
    }
}

/// 一个菜单项里第一条「打开网址」动作的网址。
pub fn url_action_of(item: &ItemSetting) -> Option<&str> {
    item.actions
        .iter()
        .find(|step| step.kind == ActionKind::Url)
        .and_then(|step| url_of_value(&step.value))
}

/// 网址 → 站点源（`https://example.com`，小写主机名）。
///
/// 含占位符 / 变量的主机名（`https://{selection}`）不猜，返回 `None`。
pub fn origin_of(url: &str) -> Option<String> {
    let text = url.trim().trim_matches('"');
    let (scheme, rest) = if text
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case("https://"))
    {
        ("https", &text[8..])
    } else if text
        .get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case("http://"))
    {
        ("http", &text[7..])
    } else {
        return None;
    };
    let end = rest
        .find(|ch| ch == '/' || ch == '?' || ch == '#')
        .unwrap_or(rest.len());
    let host = rest[..end].trim();
    if host.is_empty()
        || host.contains('{')
        || host.contains('}')
        || host.contains('%')
        || host.contains('$')
        || host.contains(' ')
        || host.contains('\t')
    {
        return None;
    }
    Some(format!("{scheme}://{}", host.to_ascii_lowercase()))
}

/// 菜单构建 / 设置页渲染时用：只查磁盘缓存，**不发网络请求**。
pub fn badge_for_url(url: &str) -> Option<String> {
    let origin = origin_of(url)?;
    let generation = SEEN_GEN.load(Ordering::SeqCst);
    if let Some(hit) = SEEN.with(|seen| {
        seen.borrow()
            .get(&origin)
            .filter(|(gen, _)| *gen == generation)
            .map(|(_, value)| value.clone())
    }) {
        return hit;
    }
    let found = lookup(&origin);
    SEEN.with(|seen| {
        seen.borrow_mut()
            .insert(origin, (generation, found.clone()))
    });
    found
}

/// 后台把当前菜单里「打开网址」且没图标的项补齐（自动模式）。
pub fn warm(items: &[ItemSetting], auto_web: bool) {
    let mut origins: Vec<String> = Vec::new();
    let mut push = |origin: String, out: &mut Vec<String>| {
        if !out.iter().any(|seen| seen == &origin) {
            out.push(origin);
        }
    };
    fn walk(
        items: &[ItemSetting],
        auto_web: bool,
        origins: &mut Vec<String>,
        push: &mut impl FnMut(String, &mut Vec<String>),
    ) {
        for item in items {
            if item.badge.trim().is_empty()
                && item.auto_icon.unwrap_or(auto_web)
                && !item.actions.iter().any(|step| step.kind == ActionKind::Run)
            {
                if let Some(url) = url_action_of(item) {
                    if let Some(origin) = origin_of(url) {
                        push(origin, origins);
                    }
                }
            }
            walk(&item.children, auto_web, origins, push);
        }
    }
    walk(items, auto_web, &mut origins, &mut push);
    origins.retain(|origin| lookup(origin).is_none() && !recently_failed(origin));
    if origins.is_empty() {
        return;
    }
    let (ok, failed) = run_parallel(&origins, |origin| fetch_icon(origin).is_ok());
    if std::env::var_os("GPUI_MENU_DEBUG_ICONLOG").is_some() {
        println!("[web-icon] 自动补齐：成功 {ok}，失败 {failed}");
    }
}

/// 手动「获取全部」：把所有「打开网址」菜单项涉及的站点重新抓一遍（忽略已有缓存）。
/// 返回 `(成功数, 失败数)`（按去重后的站点数算）。
pub fn fetch_all(items: &[ItemSetting]) -> (usize, usize) {
    fn walk(items: &[ItemSetting], origins: &mut Vec<String>) {
        for item in items {
            if let Some(url) = url_action_of(item) {
                if let Some(origin) = origin_of(url) {
                    if !origins.iter().any(|seen| seen == &origin) {
                        origins.push(origin);
                    }
                }
            }
            walk(&item.children, origins);
        }
    }
    let mut origins = Vec::new();
    walk(items, &mut origins);
    if origins.is_empty() {
        return (0, 0);
    }
    run_parallel(&origins, |origin| {
        let ok = fetch_icon(origin).is_ok();
        if ok {
            clear_failed(origin);
        } else {
            mark_failed(origin);
        }
        ok
    })
}

fn run_parallel<F>(origins: &[String], work: F) -> (usize, usize)
where
    F: Fn(&str) -> bool + Sync,
{
    if origins.is_empty() {
        return (0, 0);
    }
    let queue = Mutex::new(VecDeque::from(origins.to_vec()));
    let ok = AtomicUsize::new(0);
    let fail = AtomicUsize::new(0);
    let workers = WORKERS.min(origins.len()).max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some(origin) = next else {
                    break;
                };
                if work(&origin) {
                    ok.fetch_add(1, Ordering::Relaxed);
                } else {
                    fail.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    (ok.load(Ordering::Relaxed), fail.load(Ordering::Relaxed))
}

fn failed_map() -> &'static Mutex<HashMap<String, Instant>> {
    static FAILED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    FAILED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn recently_failed(origin: &str) -> bool {
    failed_map()
        .lock()
        .ok()
        .and_then(|map| map.get(origin).copied())
        .is_some_and(|at| at.elapsed() < FAIL_BACKOFF)
}

fn mark_failed(origin: &str) {
    if let Ok(mut map) = failed_map().lock() {
        map.insert(origin.to_string(), Instant::now());
    }
}

fn clear_failed(origin: &str) {
    if let Ok(mut map) = failed_map().lock() {
        map.remove(origin);
    }
}

/// 抓一个站点源的图标并落盘。返回存下来的完整路径。
pub fn fetch_icon(origin: &str) -> Result<String, String> {
    let mut candidates: Vec<String> = Vec::new();
    // 1) 首页 HTML 里的 <link rel="icon" ...>
    if let Ok((status, body)) = crate::win32::http_get_bytes(&format!("{origin}/"), 4000, 400 * 1024)
    {
        if (200..400).contains(&status) {
            let html = String::from_utf8_lossy(&body);
            for href in icon_links(&html, origin) {
                if !candidates.iter().any(|seen| seen == &href) {
                    candidates.push(href);
                }
            }
        }
    }
    // 2) 兜底：站点根目录那两个最常见的
    for tail in ["/favicon.ico", "/apple-touch-icon.png"] {
        let url = format!("{origin}{tail}");
        if !candidates.iter().any(|seen| seen == &url) {
            candidates.push(url);
        }
    }
    // 位图优先，SVG 排最后（SVG 在本程序里按单色矢量画，彩色会丢）
    let (svg, raster): (Vec<String>, Vec<String>) = candidates
        .into_iter()
        .partition(|url| url.to_ascii_lowercase().contains(".svg"));
    let mut last_error = "没找到网站图标".to_string();
    for url in raster.into_iter().chain(svg) {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let Ok((status, bytes)) = crate::win32::http_get_bytes(&url, 3500, 512 * 1024) else {
            last_error = "下载失败".to_string();
            continue;
        };
        if !(200..300).contains(&status) || bytes.is_empty() {
            last_error = format!("HTTP {status}");
            continue;
        }
        let Some((ext, is_svg)) = sniff_image(&bytes) else {
            last_error = "不是图片".to_string();
            continue;
        };
        if !is_svg && image::load_from_memory(&bytes).is_err() {
            // 解不开的位图（比如半截 / 非标准 ico）不要
            last_error = "图片解不开".to_string();
            continue;
        }
        let dir = dir().ok_or_else(|| "建不了 Icon/web 目录".to_string())?;
        let file = format!("{:016x}.{ext}", fnv1a(origin));
        let path = dir.join(&file);
        std::fs::write(&path, &bytes).map_err(|err| err.to_string())?;
        remember(origin, &file);
        return Ok(path.to_string_lossy().into_owned());
    }
    Err(last_error)
}

/// 按文件头判断图片类型；不是图片返回 `None`。
/// 返回 `(扩展名, 是否是 SVG)`。
pub fn sniff_image(bytes: &[u8]) -> Option<(&'static str, bool)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(("png", false));
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some(("ico", false));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("jpg", false));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("gif", false));
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("webp", false));
    }
    if bytes.starts_with(b"BM") {
        return Some(("bmp", false));
    }
    // SVG：文本，去掉 BOM / 空白后以 <svg 或 <?xml 开头，且前 2KB 里出现 <svg
    let text = &bytes[..bytes.len().min(2048)];
    let head = String::from_utf8_lossy(text);
    let trimmed = head.trim_start_matches('\u{feff}').trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
        return Some(("svg", true));
    }
    None
}

fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// HTML 里的 `<link rel="...icon..." href="...">`，按出现顺序返回绝对网址。
pub fn icon_links(html: &str, origin: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("<link") {
        let start = search + rel;
        let end = lower[start..]
            .find('>')
            .map(|offset| start + offset)
            .unwrap_or(html.len());
        let tag = &html[start..end];
        let tag_lower = &lower[start..end];
        if let Some(rel_value) = attr_value(tag, tag_lower, "rel") {
            let rel_value = rel_value.to_ascii_lowercase();
            // mask-icon 是单色蒙版图标，不要
            if rel_value.contains("icon") && !rel_value.contains("mask") {
                if let Some(href) = attr_value(tag, tag_lower, "href") {
                    if let Some(abs) = resolve_url(origin, &href) {
                        out.push(abs);
                    }
                }
            }
        }
        search = if end < html.len() { end + 1 } else { html.len() };
        if search >= html.len() {
            break;
        }
    }
    out
}

/// 从一段标签里取属性值（`tag_lower` 是和 `tag` 同长度的小写副本）。
fn attr_value(tag: &str, tag_lower: &str, name: &str) -> Option<String> {
    let bytes = tag_lower.as_bytes();
    let mut from = 0usize;
    while let Some(pos) = tag_lower[from..].find(name) {
        let at = from + pos;
        from = at + name.len();
        // 前面必须是空白或 '<'，后面必须是空白或 '='（避免匹配到别的属性的一部分）
        let prev_ok = at == 0
            || matches!(bytes[at - 1], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'<' | b'/');
        if !prev_ok {
            continue;
        }
        let mut i = at + name.len();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let quote = bytes[i];
        if quote == b'"' || quote == b'\'' {
            let start = i + 1;
            let end = tag[start..].find(quote as char).map(|x| start + x)?;
            return Some(crate::drop_add::decode_entities(tag[start..end].trim()).to_string());
        }
        let end = tag[i..]
            .find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
            .map(|x| i + x)
            .unwrap_or(tag.len());
        if end <= i {
            return None;
        }
        return Some(crate::drop_add::decode_entities(tag[i..end].trim()).to_string());
    }
    None
}

/// 把 HTML 里的相对 href 补成绝对网址（只认 http/https，`data:` 之类丢掉）。
pub fn resolve_url(origin: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(href.to_string());
    }
    if lower.starts_with("data:")
        || lower.starts_with("javascript:")
        || lower.starts_with("blob:")
        || lower.starts_with("about:")
    {
        return None;
    }
    let scheme = origin.split_once("://").map(|(s, _)| s).unwrap_or("https");
    if let Some(rest) = href.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    if href.starts_with('/') {
        return Some(format!("{origin}{href}"));
    }
    let path = href.trim_start_matches("./");
    Some(format!("{origin}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_normalizes_scheme_and_host() {
        assert_eq!(
            origin_of("HTTPS://Example.COM/some/page?x=1#top").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            origin_of("http://bilibili.com:8080/video").as_deref(),
            Some("http://bilibili.com:8080")
        );
        assert_eq!(origin_of("https://{selection}/s"), None);
        assert_eq!(origin_of("not a url"), None);
    }

    #[test]
    fn icon_links_finds_relative_and_skips_mask() {
        let html = r#"<html><head>
            <link rel="mask-icon" href="/mask.svg">
            <link rel="shortcut icon" href="/static/favicon.png">
            <link rel="apple-touch-icon" href="//cdn.example.net/touch.png">
            <link rel="stylesheet" href="/style.css">
            </head></html>"#;
        let links = icon_links(html, "https://example.com");
        assert_eq!(
            links,
            vec![
                "https://example.com/static/favicon.png".to_string(),
                "https://cdn.example.net/touch.png".to_string(),
            ]
        );
    }

    #[test]
    fn resolve_url_handles_variants() {
        let origin = "https://a.com";
        assert_eq!(resolve_url(origin, "favicon.ico").as_deref(), Some("https://a.com/favicon.ico"));
        assert_eq!(resolve_url(origin, "./x.png").as_deref(), Some("https://a.com/x.png"));
        assert_eq!(resolve_url(origin, "//cdn.b/c.png").as_deref(), Some("https://cdn.b/c.png"));
        assert_eq!(resolve_url(origin, "http://d/e.png").as_deref(), Some("http://d/e.png"));
        assert_eq!(resolve_url(origin, "data:image/png;base64,AAAA"), None);
    }

    #[test]
    fn sniff_recognizes_png_ico_and_svg() {
        assert_eq!(sniff_image(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]), Some(("png", false)));
        assert_eq!(sniff_image(&[0, 0, 1, 0, 1, 0]), Some(("ico", false)));
        assert_eq!(sniff_image(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>"), Some(("svg", true)));
        assert_eq!(sniff_image(b"<?xml version='1.0'?><svg></svg>"), Some(("svg", true)));
        assert_eq!(sniff_image(b"<html><body>404</body></html>"), None);
    }

    #[test]
    fn attribute_parsing_is_case_insensitive_and_handles_entities() {
        let tag = "<LINK REL='icon' HREF='/a.png?x=1&amp;y=2'>";
        let lower = tag.to_ascii_lowercase();
        assert_eq!(attr_value(tag, &lower, "rel").as_deref(), Some("icon"));
        assert_eq!(attr_value(tag, &lower, "href").as_deref(), Some("/a.png?x=1&y=2"));
    }
}
