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
pub fn fetch_title(url: &str) -> Option<String> {
    let (status, body) = crate::win32::http_get(url, 5000).ok()?;
    if !(200..400).contains(&status) {
        return None;
    }
    extract_title(&body)
}

/// 从 HTML 里取标题：优先 `<title>`，没有再找 `og:title` / `twitter:title`。
pub fn extract_title(html: &str) -> Option<String> {
    // 只把 ASCII 小写，字节长度不变，找到的下标可以直接切原始 html
    let lower = html.to_ascii_lowercase();
    if let Some(pos) = lower.find("<title") {
        if let Some(gt_rel) = lower[pos..].find('>') {
            let start = pos + gt_rel + 1;
            if let Some(end_rel) = lower[start..].find("</title") {
                let title = clean_title(&html[start..start + end_rel]);
                if !title.is_empty() {
                    return Some(title);
                }
            }
        }
    }
    for key in ["og:title", "twitter:title"] {
        if let Some(content) = meta_content(html, &lower, key) {
            let title = clean_title(&content);
            if !title.is_empty() {
                return Some(title);
            }
        }
    }
    None
}

fn meta_content(html: &str, lower: &str, key: &str) -> Option<String> {
    let pos = lower.find(key)?;
    let search_from = pos.saturating_sub(400);
    let start = lower[search_from..pos]
        .rfind("<meta")
        .map(|rel| search_from + rel)?;
    let end = lower[pos..]
        .find('>')
        .map(|rel| pos + rel + 1)
        .unwrap_or_else(|| (pos + 400).min(html.len()));
    let tag = &html[start..end.min(html.len())];
    let tag_lower = tag.to_ascii_lowercase();
    let cpos = tag_lower.find("content=")?;
    let rest = &tag[cpos + "content=".len()..];
    let quote = rest.chars().next()?;
    if quote == '"' || quote == '\'' {
        let inner = &rest[1..];
        let endq = inner.find(quote)?;
        Some(inner[..endq].to_string())
    } else {
        let endq = rest
            .find(|ch: char| ch.is_whitespace() || ch == '>')
            .unwrap_or(rest.len());
        Some(rest[..endq].to_string())
    }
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

/// 一次拖进来的东西拆成「存在的本地文件」和「网址」两类。
pub fn split_dropped(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<String>) {
    let mut files = Vec::new();
    let mut urls = Vec::new();
    for path in paths {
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
}
