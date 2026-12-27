//! 往编辑模式的菜单里拖入文件 / 网址时用到的解析小工具。
//!
//! - 文件：生成「菜单项文案 + 运行程序参数」（和设置页 / 右键「把选中内容加到这一项后面」同一套口径）。
//! - 网址：拖进来先给一个兜底文案（域名 + 路径），后台取一次网页标题再补上。
//! - 这里只做纯解析（可以单测），真正插进菜单 / 刷新界面在 `popup.rs` / `column.rs`。

use std::path::{Path, PathBuf};

/// 拖进来的「路径」如果是 http(s) 网址就返回它（浏览器拖链接时 gpui 把它放在
/// `ExternalPaths` 里当一条字符串传进来）。
pub fn url_from_path(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let text = raw.trim();
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(text.to_string())
    } else {
        None
    }
}

/// 拖进来的文件 → `(菜单项名称, 运行程序那一栏的值)`。
///
/// 文案取文件名去后缀（文件夹取文件夹名），程序一律填完整路径并套双引号
/// （路径里有空格时不会被 shell 拆开；文件夹也直接交给系统打开）。
pub fn file_spec(path: &Path) -> (String, String) {
    file_spec_with(path, true)
}

/// 同 [`file_spec`]，但可以选「运行程序」那一栏填完整路径还是只填裸文件名。
///
/// 文件夹没有「裸名字」这回事（PATH 里只有可执行文件），无论怎么选都给完整路径。
pub fn file_spec_with(path: &Path, full_path: bool) -> (String, String) {
    let label = crate::tree_view::drop_label(path);
    let program = if full_path || path.is_dir() {
        crate::settings::MenuSettings::quote_path(&path.display().to_string())
    } else {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        crate::settings::MenuSettings::quote_path(&name)
    };
    (label, program)
}

/// 网址的兜底文案：去掉协议和 `www.`，太长就截断。
pub fn fallback_url_label(url: &str) -> String {
    let rest = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .trim();
    let host_end = rest
        .find(|ch| ch == '/' || ch == '?' || ch == '#')
        .unwrap_or(rest.len());
    let host = &rest[..host_end];
    let host = host.strip_prefix("www.").unwrap_or(host);
    let tail = rest[host_end..]
        .trim_start_matches('/')
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let raw = if host.is_empty() {
        url.to_string()
    } else if tail.is_empty() {
        host.to_string()
    } else {
        format!("{host}/{tail}")
    };
    let mut chars = raw.chars();
    let head: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

/// 抓网页标题（后台线程里调；失败返回 `None`，调用方保留兜底文案）。
///
/// 先按字节拿回来，再按 HTTP 头的 `Content-Type` / 页面 `<meta charset>` 解码：
/// GBK / GB2312 页面直接按 UTF-8 转会把中文标题全变成乱码；而像 B 站那样回 gzip
/// 压缩体的站点不解压根本找不到 `<title>`。这两步都在 `http_get_with_type` +
/// [`decode_html`] 里处理。
pub fn fetch_title(url: &str) -> Option<String> {
    let (status, bytes, content_type) =
        crate::win32::http_get_with_type(url, 6000, 2 * 1024 * 1024).ok()?;
    if !(200..400).contains(&status) {
        return None;
    }
    let html = decode_html(&bytes, &content_type);
    let title = extract_title(&html)?;
    // 没登录时很多站（比如 NexusPHP 论坛）会 302 到登录页，<title> 就变成
    // 「XX :: 登录 - Powered by ...」；这不是用户要的页面标题，宁可判成没取到，
    // 让上层保留浏览器拖拽带来的标题提示或网址兜底文案。
    if looks_like_login_title(&title)
        && !url_is_login_page(url)
        && html_has_password_field(&html)
    {
        return None;
    }
    Some(title)
}

fn url_is_login_page(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    [
        "login", "signin", "sign-in", "sign_in", "signon", "/auth", "passport",
    ]
    .iter()
    .any(|key| lower.contains(key))
}

fn html_has_password_field(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    [
        "type=\"password\"",
        "type='password'",
        "type=password",
        "name=\"password\"",
        "name='password'",
        "name=password",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// 标题是不是典型的「登录页 / 请登录」标题。
fn looks_like_login_title(title: &str) -> bool {
    let text = title
        .to_lowercase()
        .replace('：', ":")
        .replace('｜', "|")
        .replace('－', "-");
    ["登录", "登入", "登陆", "login", "log in", "sign in", "signin", "sign on"]
        .iter()
        .any(|word| {
            text == *word
                || text.starts_with(&format!("{word} "))
                || text.starts_with(&format!("{word}:"))
                || text.starts_with(&format!("{word}-"))
                || text.starts_with(&format!("{word}|"))
                || text.ends_with(&format!(" {word}"))
                || text.ends_with(&format!("- {word}"))
                || text.ends_with(&format!("-{word}"))
                || text.ends_with(&format!("| {word}"))
                || text.contains(&format!(":: {word}"))
                || text.contains(&format!(" - {word} -"))
                || text.contains(&format!(" - {word} |"))
                || text.contains(&format!(" - {word} ("))
                || text.contains(&format!("| {word} -"))
                || text.contains(&format!("· {word}"))
        })
}

/// 把响应字节解成文本：BOM / 合法 UTF-8 直接用，否则按声明的字符集（GBK、GB18030、
/// Big5、Shift_JIS、EUC-KR、Latin1…）转，再兜底 GB18030。
pub fn decode_html(bytes: &[u8], content_type: &str) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    if let Some(label) = sniff_charset(bytes, content_type) {
        let lower = label.to_ascii_lowercase();
        if lower == "utf-8" || lower == "utf8" {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let cp = codepage_for_charset(&lower);
        if cp != 0 {
            if let Some(text) = crate::win32::decode_codepage(bytes, cp) {
                return text;
            }
        }
    }
    // 没声明 / 解不动：中文网页里 GB18030 最常见，再退 GBK，最后才 lossy
    if let Some(text) = crate::win32::decode_codepage(bytes, 54936) {
        return text;
    }
    if let Some(text) = crate::win32::decode_codepage(bytes, 936) {
        return text;
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// 找页面声明的字符集：先看 HTTP `Content-Type`，再看前 8KB 的 `<meta charset>` /
/// `http-equiv` 里的 `charset=...`。
pub fn sniff_charset(bytes: &[u8], content_type: &str) -> Option<String> {
    fn find(text: &str) -> Option<String> {
        let lower = text.to_ascii_lowercase();
        let mut search = 0usize;
        while let Some(pos) = lower[search..].find("charset") {
            let at = search + pos + "charset".len();
            let rest = lower[at..].trim_start();
            let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
            let rest = rest
                .strip_prefix('"')
                .or_else(|| rest.strip_prefix('\''))
                .unwrap_or(rest);
            let end = rest
                .find(|ch: char| {
                    !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.')
                })
                .unwrap_or(rest.len());
            let label = &rest[..end];
            if !label.is_empty() {
                return Some(label.to_string());
            }
            search = at;
            if search >= lower.len() {
                break;
            }
        }
        None
    }
    if let Some(found) = find(content_type) {
        return Some(found);
    }
    let head = &bytes[..bytes.len().min(8192)];
    let text = String::from_utf8_lossy(head);
    find(&text)
}

fn codepage_for_charset(label: &str) -> u32 {
    match label.trim().to_ascii_lowercase().as_str() {
        "gb2312" | "gbk" | "x-gbk" | "gb_2312-80" | "gb_2312" | "chinese" | "csgb2312"
        | "cp936" | "ms936" | "windows-936" => 936,
        "gb18030" | "gb-18030" => 54936,
        "big5" | "big5-hkscs" | "x-x-big5" | "csbig5" => 950,
        "shift_jis" | "shift-jis" | "sjis" | "x-sjis" | "windows-31j" | "csshiftjis"
        | "ms_kanji" => 932,
        "euc-kr" | "ks_c_5601-1987" | "windows-949" | "cp949" => 949,
        "windows-1252" | "iso-8859-1" | "latin1" | "iso8859-1" => 1252,
        _ => 0,
    }
}

/// 从 HTML 里取标题。
///
/// 优先用社交卡片声明的 `og:title` / `twitter:title`：它们通常就是文章 / 视频本身的
/// 标题，不带「_哔哩哔哩_bilibili」「 - YouTube」「 (豆瓣)」这类站点后缀或重复站名；
/// 没有再退回 `<title>`、`<meta name="title">` 等。
/// 反爬验证页（豆瓣电影、百度百科、微博访客系统这类 JS 挑战页）会返回一个
/// 只有站点名的假标题，宁可判成「没取到」也不写个错标题上去。
pub fn extract_title(html: &str) -> Option<String> {
    // 只把 ASCII 小写，字节长度不变，找到的下标可以直接切原始 html
    let lower = html.to_ascii_lowercase();
    if looks_like_challenge(html, &lower) {
        return None;
    }
    let title_tag = {
        let mut found: Option<String> = None;
        let mut search = 0usize;
        while let Some(rel) = lower[search..].find("<title") {
            let pos = search + rel;
            let boundary = matches!(
                lower.as_bytes().get(pos + 6).copied(),
                Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')
            );
            if boundary {
                if let Some(gt_rel) = lower[pos..].find('>') {
                    let start = pos + gt_rel + 1;
                    if let Some(end_rel) = lower[start..].find("</title") {
                        let title = clean_title(&html[start..start + end_rel]);
                        if !title.is_empty() {
                            found = Some(title);
                            break;
                        }
                    }
                }
            }
            search = pos + 6;
            if search >= lower.len() {
                break;
            }
        }
        found
    };
    let meta_title = ["og:title", "twitter:title", "title"]
        .iter()
        .find_map(|key| {
            meta_value(html, &lower, key)
                .map(|value| clean_title(&value))
                .filter(|value| !value.is_empty())
        });
    let site = meta_value(html, &lower, "og:site_name")
        .map(|value| clean_title(&value))
        .filter(|value| !value.is_empty());
    let mut best = meta_title.or_else(|| title_tag.clone());
    // og:title 有的站只是重复站点名（比 <title> 还空），这时用 <title>
    if let (Some(og), Some(site)) = (best.clone(), site.as_deref()) {
        if og == site {
            if let Some(tag) = title_tag.as_deref() {
                if tag != site {
                    best = Some(tag.to_string());
                }
            }
        }
    }
    // 兜底：<meta itemprop="headline"> 之类（上面 meta_value 的第三个参数就是 itemprop）
    if best.is_none() {
        best = meta_value(html, &lower, "headline")
            .map(|value| clean_title(&value))
            .filter(|value| !value.is_empty());
    }
    best
}

/// 明显是反爬 / 人机校验页：返回 `true`，别把它的站点名当标题。
fn looks_like_challenge(html: &str, lower: &str) -> bool {
    if html.len() > 20000 {
        return false;
    }
    const MARKERS: [&str; 10] = [
        "__challenge_config__",
        "paris.challenge",
        "安全校验中",
        "百度安全验证",
        "sina visitor system",
        "just a moment...",
        "cf-challenge",
        "cdn-cgi/challenge-platform",
        "zh-zse-ck",
        "<form name=\"sec\"",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// 读一个 `<meta property/name/itemprop="name" content="...">` 的 content。
fn meta_value(html: &str, lower: &str, name: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("<meta") {
        let start = from + rel;
        let boundary = matches!(
            lower.as_bytes().get(start + 5).copied(),
            Some(b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'>')
        );
        if !boundary {
            from = start + 5;
            continue;
        }
        let end = lower[start..]
            .find('>')
            .map(|offset| start + offset)
            .unwrap_or(html.len());
        let tag = &html[start..end];
        let tag_lower = &lower[start..end];
        let key = attr_in_tag(tag, tag_lower, "property")
            .or_else(|| attr_in_tag(tag, tag_lower, "name"))
            .or_else(|| attr_in_tag(tag, tag_lower, "itemprop"));
        if let Some(key) = key {
            if key.eq_ignore_ascii_case(name) {
                if let Some(content) = attr_in_tag(tag, tag_lower, "content") {
                    return Some(content);
                }
            }
        }
        from = if end < html.len() { end + 1 } else { break };
        if from >= lower.len() {
            break;
        }
    }
    None
}

/// 从一段标签里取属性值（大小写不敏感，带不带引号都认）。
fn attr_in_tag(tag: &str, tag_lower: &str, name: &str) -> Option<String> {
    let bytes = tag_lower.as_bytes();
    let mut from = 0usize;
    while let Some(pos) = tag_lower[from..].find(name) {
        let at = from + pos;
        from = at + name.len();
        let prev_ok = at == 0
            || matches!(
                bytes[at - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'<' | b'/'
            );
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
            return Some(tag[start..end].trim().to_string());
        }
        let end = tag[i..]
            .find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
            .map(|x| i + x)
            .unwrap_or(tag.len());
        if end <= i {
            return None;
        }
        return Some(tag[i..end].trim().to_string());
    }
    None
}

/// 把常见的 HTML 实体还原成字符，压缩空白，过长截断。
pub fn clean_title(raw: &str) -> String {
    let decoded = decode_entities(raw);
    let mut out = String::new();
    let mut last_space = false;
    for ch in decoded.chars() {
        let is_space = ch.is_whitespace() || ch == '\u{200b}' || ch == '\u{feff}';
        if is_space {
            if !out.is_empty() && !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    let trimmed = out.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

/// 还原 `&amp;` / `&lt;` / `&#39;` / `&#x4e2d;` 这类常见实体；不认识的保持原样。
pub fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let Some(semi) = tail.find(';').filter(|end| *end > 0 && *end <= 12) else {
            out.push('&');
            rest = tail;
            continue;
        };
        let name = &tail[..semi];
        let replacement = match name.to_ascii_lowercase().as_str() {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            _ => {
                if let Some(num) = name.strip_prefix('#') {
                    let code = if let Some(hex) = num
                        .strip_prefix('x')
                        .or_else(|| num.strip_prefix('X'))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                    code.and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match replacement {
            Some(ch) => {
                out.push(ch);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// 浏览器拖网址时附带的「候选标题」伪路径前缀（和 gpui_windows 的常量一致）。
/// 网页链接取锚文本；地址栏拖 URL 时取当前标签页标题。
const TITLE_HINT_PREFIX: &str = "\u{1}runany-title-hint\u{1}";

/// 这条路径是不是标题提示（不是真的文件）。
pub fn is_title_hint_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with(TITLE_HINT_PREFIX)
}

/// 从拖拽载荷里取标题提示（没有就是 `None`）。
pub fn title_hint_of(paths: &[PathBuf]) -> Option<String> {
    paths.iter().find_map(|path| {
        path.to_string_lossy()
            .strip_prefix(TITLE_HINT_PREFIX)
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    })
}

/// 一次拖进来的东西拆成「存在的本地文件」和「网址」两类。
pub fn split_dropped(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<String>) {
    let mut files = Vec::new();
    let mut urls = Vec::new();
    for path in paths {
        if is_title_hint_path(path) {
            continue;
        }
        if let Some(url) = url_from_path(path) {
            if !urls.iter().any(|seen| seen == &url) {
                urls.push(url);
            }
            continue;
        }
        if path.is_file() || path.is_dir() {
            if !files.iter().any(|seen: &PathBuf| seen == path) {
                files.push(path.clone());
            }
        }
    }
    (files, urls)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_comes_from_title_tag_with_entities_and_whitespace() {
        let html = "<html><head><title>\n  Bilibili &amp; 测试 &#x4e2d;\n</title></head></html>";
        assert_eq!(extract_title(html).as_deref(), Some("Bilibili & 测试 中"));
    }

    #[test]
    fn title_falls_back_to_og_title() {
        let html = r#"<head><meta content="Open Graph 标题" property="og:title"></head>"#;
        assert_eq!(extract_title(html).as_deref(), Some("Open Graph 标题"));
        let single = "<meta property='og:title' content='单引号标题'>";
        assert_eq!(extract_title(single).as_deref(), Some("单引号标题"));
    }

    #[test]
    fn missing_title_is_none_and_long_titles_are_trimmed() {
        assert_eq!(extract_title("<html><body>no title</body></html>"), None);
        let long = format!("<title>{}</title>", "长".repeat(100));
        let got = extract_title(&long).unwrap();
        assert_eq!(got.chars().count(), 81);
        assert!(got.ends_with('…'));
    }

    #[test]
    fn fallback_label_strips_scheme_www_and_query() {
        assert_eq!(
            fallback_url_label("https://www.bilibili.com/video/BV1abc?p=2"),
            "bilibili.com/video/BV1abc"
        );
        assert_eq!(fallback_url_label("http://example.com/"), "example.com");
        assert_eq!(fallback_url_label("https://github.com/lch319/RunAny_RS"), "github.com/lch319/RunAny_RS");
    }

    #[test]
    fn dropped_paths_split_into_urls_and_files() {
        let exe = std::env::current_exe().unwrap();
        let (files, urls) = split_dropped(&[
            exe.clone(),
            PathBuf::from("https://example.com/a"),
            PathBuf::from("HTTPS://EXAMPLE.COM/B"),
            PathBuf::from(r"C:\definitely\not\here.txt"),
        ]);
        assert_eq!(files, vec![exe]);
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn file_spec_quotes_program_path() {
        let path = Path::new(r"D:\my tools\测试 程序.exe");
        let (label, program) = file_spec(path);
        assert_eq!(label, "测试 程序");
        assert_eq!(program, "\"D:\\my tools\\测试 程序.exe\"");
        assert_eq!(url_from_path(Path::new("https://a.b/c")), Some("https://a.b/c".to_string()));
        assert_eq!(url_from_path(Path::new(r"D:\a.exe")), None);
    }

    #[test]
    fn file_spec_can_write_only_the_bare_file_name() {
        let path = Path::new(r"D:\my tools\测试 程序.exe");
        let (label, program) = file_spec_with(path, false);
        assert_eq!(label, "测试 程序");
        assert_eq!(program, "\"测试 程序.exe\"");
        // 文件夹没有裸名字一说：一律完整路径
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (_, program) = file_spec_with(dir, false);
        assert_eq!(program, format!("\"{}\"", dir.display()));
    }

    #[test]
    fn og_title_is_preferred_over_the_title_tag() {
        let html = r#"<html><head><title>小王子 (豆瓣)</title>
            <meta content="小王子" property="og:title"></head></html>"#;
        assert_eq!(extract_title(html).as_deref(), Some("小王子"));
        // 视频站后缀也靠 og:title 去掉
        let yt = r#"<head><meta property="og:title" content="Rick Astley - Never Gonna Give You Up (Official Video)">
            <title>Rick Astley - Never Gonna Give You Up (Official Video) - YouTube</title></head>"#;
        assert_eq!(
            extract_title(yt).as_deref(),
            Some("Rick Astley - Never Gonna Give You Up (Official Video)")
        );
    }

    #[test]
    fn generic_og_site_name_falls_back_to_the_real_title() {
        let html = r#"<head><title>具体页面 - 某站</title>
            <meta property="og:title" content="某站">
            <meta property="og:site_name" content="某站"></head>"#;
        assert_eq!(extract_title(html).as_deref(), Some("具体页面 - 某站"));
    }

    #[test]
    fn anti_bot_challenge_pages_do_not_produce_a_site_name_title() {
        // 豆瓣电影那类 JS 挑战页（短页面 + 只有站点名 <title>）
        let douban = r#"<html><head><title>豆瓣</title></head><body>
            <form name="sec" id="sec" method="POST" action="/c"></form>
            <p class="loading">载入中 ...</p></body></html>"#;
        assert_eq!(extract_title(douban), None);
        // 百度百科挑战页
        let baike = r#"<html><head><title>百度百科</title>
            <script>window.__CHALLENGE_CONFIG__ = {};</script>
            <script>var cfg = window.__CHALLENGE_CONFIG__;</script></head><body>安全校验中…</body></html>"#;
        assert_eq!(extract_title(baike), None);
        // 正常长文章里出现一下相关字样不算
        let normal = format!(
            "<head><title>正常文章</title></head><body>{}</body>",
            "正文".repeat(3000)
        );
        assert_eq!(extract_title(&normal).as_deref(), Some("正常文章"));
    }

    #[test]
    fn meta_with_content_before_property_is_still_read() {
        let html = r#"<head><meta content="标题内容" property="og:title"><title>别的</title></head>"#;
        assert_eq!(extract_title(html).as_deref(), Some("标题内容"));
    }

    #[test]
    fn gbk_pages_decode_to_the_right_chinese_title() {
        // 「测试」的 GBK 字节
        let gbk = [0xB2, 0xE2, 0xCA, 0xD4];
        assert_eq!(sniff_charset(&gbk, "text/html; charset=gbk").as_deref(), Some("gbk"));
        assert_eq!(
            sniff_charset(
                b"<html><head><meta charset=\"gb2312\"></head></html>",
                "text/html"
            )
            .as_deref(),
            Some("gb2312")
        );
        #[cfg(windows)]
        assert_eq!(decode_html(&gbk, "text/html; charset=gbk"), "测试");
    }

    #[test]
    fn title_hint_paths_are_not_treated_as_files_and_can_be_read_back() {
        let hint = PathBuf::from(format!("{TITLE_HINT_PREFIX}正确标题"));
        assert!(is_title_hint_path(&hint));
        assert_eq!(title_hint_of(&[hint.clone()]).as_deref(), Some("正确标题"));
        let url = PathBuf::from("https://example.com/a");
        let (files, urls) = split_dropped(&[url.clone(), hint]);
        assert!(files.is_empty());
        assert_eq!(urls, vec!["https://example.com/a".to_string()]);
    }

    #[test]
    fn login_redirect_titles_are_detected_but_normal_titles_are_not() {
        // 未登录时 hhanclub 会跳到登录页，标题变成这个
        assert!(looks_like_login_title("HHCLUB :: 登录 - Powered by NexusPHP"));
        assert!(looks_like_login_title("登录 - GitHub"));
        assert!(looks_like_login_title("Sign in · GitLab"));
        // 正常文章标题里带「登录」两个字的不算
        assert!(!looks_like_login_title("如何登录微信 - 知乎"));
        assert!(!looks_like_login_title("微信网页版登录教程"));
        let login_html = r#"<form><input type="password" name="password"></form>"#;
        assert!(html_has_password_field(login_html));
        assert!(!html_has_password_field("<article>正文</article>"));
        assert!(url_is_login_page("https://example.com/login.php?returnto=1"));
        assert!(!url_is_login_page(
            "https://hhanclub.net/torrents.php?search=%E6%96%97%E7%BD%97%E5%A4%A7%E9%99%86"
        ));
    }
}
