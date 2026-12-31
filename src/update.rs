//! 检查更新与一键更新。
//!
//! 更新检查支持三个来源：智能判断（同时尝试 Gitee / GitHub，取较新且可用的那个）、
//! 只走 Gitee 国内镜像、只走 GitHub。仍然走系统自带的 WinHTTP，不引第三方 HTTP 库。
//!
//! 点击「下载并更新」后会真正下载 release 里的 zip 压缩包，解压出新的 exe 和
//! Everything64.dll，写一个临时 PowerShell 脚本等旧进程退出后原地替换并重启，
//! 不需要用户自己打开网页手动下载解压。

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Mutex;

use crate::settings::UpdateSource;

/// 仓库（改这里就能指向 fork）。
const REPO: &str = "lch319/RunAny_RS";

/// 更新包最大大小（字节）：正常发布包约 7 MB，留足余量。
const MAX_UPDATE_BYTES: usize = 64 * 1024 * 1024;

/// 当前版本（编译时写进 exe）。
pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// 还没查过
    Idle,
    Checking,
    UpToDate,
    Newer {
        version: String,
        /// 发布包 zip 的直接下载地址（不是浏览器网页地址）
        url: String,
        /// `Gitee` / `GitHub`
        source: String,
    },
    Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);

/// 更新包下载 / 替换的进度（设置-关于页显示）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallState {
    Idle,
    Downloading { version: String },
    Applying { version: String },
    Failed(String),
}

static INSTALL: Mutex<InstallState> = Mutex::new(InstallState::Idle);

pub fn state() -> State {
    STATE.lock().map(|state| state.clone()).unwrap_or(State::Idle)
}

pub fn install_state() -> InstallState {
    INSTALL
        .lock()
        .map(|state| state.clone())
        .unwrap_or(InstallState::Idle)
}

fn set(next: State) {
    if let Ok(mut state) = STATE.lock() {
        *state = next;
    }
}

fn set_install(next: InstallState) {
    if let Ok(mut state) = INSTALL.lock() {
        *state = next;
    }
}

/// 清空检查结果（切换更新来源后调用，让关于页重新检查一次）。
pub fn reset() {
    if !matches!(install_state(), InstallState::Downloading { .. } | InstallState::Applying { .. }) {
        set(State::Idle);
    }
}

/// 在后台查一次。`force` = 用户主动点的（正在查的时候再点就不理了）。
pub fn check(cx: &mut gpui::App, force: bool) {
    if !force && !matches!(state(), State::Idle) {
        return;
    }
    if matches!(state(), State::Checking) {
        return;
    }
    set(State::Checking);
    let source = crate::settings::read(|settings| settings.update_source);
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { fetch(source) })
            .await;
        let _ = cx.update(|cx| {
            // 发现新版本：先弹一个确认框问要不要下载（只有用户主动点「检测更新」
            // 时才问，后台静默检查不打扰）
            if let State::Newer { version, url, .. } = &result {
                if force {
                    crate::confirm::ask(
                        crate::confirm::Ask::DownloadUpdate {
                            version: version.clone(),
                            url: url.clone(),
                        },
                        cx,
                    );
                }
            }
            set(result);
            crate::settings_ui::repaint_trees(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

// ---------------------------------------------------------------------------
// 更新来源
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Remote {
    Gitee,
    GitHub,
}

impl Remote {
    fn label(self) -> &'static str {
        match self {
            Remote::Gitee => "Gitee",
            Remote::GitHub => "GitHub",
        }
    }

    fn github_asset_fallback(self, tag: &str, version: &str) -> String {
        let bare = version.trim_start_matches(['v', 'V']);
        match self {
            Remote::GitHub => format!(
                "https://github.com/{REPO}/releases/download/{tag}/RunAny_RS-{bare}.zip"
            ),
            Remote::Gitee => format!(
                "https://gitee.com/{REPO}/releases/download/{tag}/RunAny_RS-{bare}.zip"
            ),
        }
    }
}

#[derive(Clone, Debug)]
struct Release {
    /// 原始 tag，例如 `v0.4.0`
    version: String,
    /// 发布包 zip 的直接下载地址
    url: String,
    remote: Remote,
}

/// 真的去网上问（在后台线程里跑）。
fn fetch(source: UpdateSource) -> State {
    let mut successes: Vec<Release> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    match source {
        UpdateSource::GitHub => match query(Remote::GitHub) {
            Ok(release) => successes.push(release),
            Err(err) => errors.push(format!("GitHub：{err}")),
        },
        UpdateSource::Gitee => match query(Remote::Gitee) {
            Ok(release) => successes.push(release),
            Err(err) => errors.push(format!("Gitee：{err}")),
        },
        UpdateSource::Auto => {
            // 两个源都问一下：国内直连 Gitee 通常更快，但 GitHub 可能已经发了更新的版本；
            // 同时查，哪个能用 / 哪个版本更新就用哪个。
            let github_handle = std::thread::spawn(|| query(Remote::GitHub));
            let gitee_result = query(Remote::Gitee);
            let github_result = github_handle
                .join()
                .unwrap_or_else(|_| Err("后台检查线程异常".to_string()));
            for (remote, result) in [(Remote::Gitee, gitee_result), (Remote::GitHub, github_result)] {
                match result {
                    Ok(release) => successes.push(release),
                    Err(err) => errors.push(format!("{}：{err}", remote.label())),
                }
            }
        }
    }

    if successes.is_empty() {
        return State::Failed(errors.join("；"));
    }

    // 版本号更高的优先；版本相同时优先 Gitee（下载通常更顺畅）。
    let mut best = successes.remove(0);
    for candidate in successes {
        let cmp = version_cmp(&candidate.version, &best.version);
        if cmp == Ordering::Greater
            || (cmp == Ordering::Equal && candidate.remote == Remote::Gitee)
        {
            best = candidate;
        }
    }

    if is_newer(&best.version, current()) {
        State::Newer {
            version: best.version,
            url: best.url,
            source: best.remote.label().to_string(),
        }
    } else {
        State::UpToDate
    }
}

fn query(remote: Remote) -> Result<Release, String> {
    match remote {
        Remote::GitHub => query_github(),
        Remote::Gitee => query_gitee(),
    }
}

fn query_github() -> Result<Release, String> {
    // 不要只押一个源：
    //
    // - `api.github.com` 按 IP 限流（未认证 60 次/小时），走代理时出口 IP 共用，
    //   很容易被别人吃光 → 403；
    // - `releases.atom` / `tags.atom` 是 github.com 的普通页面，不吃那个额度。
    //
    // 先试 atom，失败再退回 API。atom 里拿不到资产列表，下载地址按 release 资产命名规则拼；
    // API 返回里有 assets 时优先用精确的 browser_download_url。
    for url in [
        format!("https://github.com/{REPO}/releases.atom"),
        format!("https://github.com/{REPO}/tags.atom"),
    ] {
        if let Ok((200, body)) = crate::win32::http_get(&url, 8000) {
            if let Ok(release) = parse_github_atom(&body) {
                return Ok(release);
            }
        }
    }

    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    match crate::win32::http_get(&url, 8000) {
        Ok((200, body)) => parse_github_release(&body),
        Ok((404, _)) => Err("拿不到发布信息：仓库还没公开，或者还没建过 Release".to_string()),
        Ok((403, _)) => Err("被 GitHub 限流了，过一会儿再试".to_string()),
        Ok((code, _)) => Err(format!("GitHub 返回 HTTP {code}")),
        Err(err) => Err(err),
    }
}

fn query_gitee() -> Result<Release, String> {
    // `/releases/latest` 才是「最新的正式发行版」；直接用列表接口时 Gitee 的默认顺序
    // 并不一定按创建时间倒序（实测会先返回旧版本），所以优先用 latest，失败再用
    // 带排序参数的列表兜底。
    let urls = [
        format!("https://gitee.com/api/v5/repos/{REPO}/releases/latest"),
        format!("https://gitee.com/api/v5/repos/{REPO}/releases?per_page=3&sort=created_at&direction=desc"),
    ];
    let mut last_err = String::new();
    for url in urls {
        match crate::win32::http_get(&url, 8000) {
            Ok((200, body)) => match parse_gitee_releases(&body) {
                Ok(release) => return Ok(release),
                Err(err) => last_err = err,
            },
            Ok((404, _)) => {
                last_err = "拿不到发布信息：Gitee 仓库还没公开或还没建过 Release".to_string();
            }
            Ok((code, _)) => last_err = format!("Gitee 返回 HTTP {code}"),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

/// 解析 GitHub `releases.atom` / `tags.atom`。
///
/// `releases.atom` 用 `/releases/tag/v0.2.2`，`tags.atom` 用 `/tags/v0.2.2`。
fn parse_github_atom(body: &str) -> Result<Release, String> {
    let mut tag = String::new();
    for needle in ["/releases/tag/", "/tags/"] {
        let Some(index) = body.find(needle) else {
            continue;
        };
        let rest = &body[index + needle.len()..];
        let raw: String = rest
            .chars()
            .take_while(|ch| {
                ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | 'v' | 'V')
            })
            .collect();
        let raw = raw.trim_matches(|ch: char| matches!(ch, '.' | '-' | '_'));
        let bare = raw.trim_start_matches(['v', 'V']);
        if bare.chars().any(|ch| ch.is_ascii_digit()) && bare.contains('.') {
            tag = if raw.starts_with(['v', 'V']) {
                raw.to_string()
            } else {
                format!("v{bare}")
            };
            break;
        }
    }
    if tag.is_empty() {
        return Err("更新信息的格式看不懂".to_string());
    }
    let bare = tag.trim_start_matches(['v', 'V']);
    let url = Remote::GitHub.github_asset_fallback(&tag, bare);
    Ok(Release {
        version: tag,
        url,
        remote: Remote::GitHub,
    })
}

/// 解析 GitHub `releases/latest` 的 JSON。
fn parse_github_release(body: &str) -> Result<Release, String> {
    let json = serde_json::from_str::<serde_json::Value>(body)
        .map_err(|_| "更新信息的格式看不懂".to_string())?;
    let tag = json
        .get("tag_name")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if tag.is_empty() {
        return Err("发布信息里没有版本号".to_string());
    }
    let bare = tag.trim_start_matches(['v', 'V']);
    let url = pick_zip_asset(&json, bare)
        .unwrap_or_else(|| Remote::GitHub.github_asset_fallback(&tag, bare));
    Ok(Release {
        version: tag,
        url,
        remote: Remote::GitHub,
    })
}

/// 解析 Gitee `releases` / `releases/latest` 的 JSON（数组或单个对象都能认）。
fn parse_gitee_releases(body: &str) -> Result<Release, String> {
    let json = serde_json::from_str::<serde_json::Value>(body)
        .map_err(|_| "Gitee 更新信息的格式看不懂".to_string())?;
    let release = if let Some(list) = json.as_array() {
        list.iter()
            .find(|item| !item.get("prerelease").and_then(|value| value.as_bool()).unwrap_or(false))
            .or_else(|| list.first())
            .ok_or_else(|| "Gitee 还没有发行版".to_string())?
    } else if let Some(list) = json.get("releases").and_then(|value| value.as_array()) {
        list.iter()
            .find(|item| !item.get("prerelease").and_then(|value| value.as_bool()).unwrap_or(false))
            .or_else(|| list.first())
            .ok_or_else(|| "Gitee 还没有发行版".to_string())?
    } else if json.get("tag_name").is_some() {
        &json
    } else {
        return Err("Gitee 更新信息的格式看不懂".to_string());
    };
    let tag = release
        .get("tag_name")
        .and_then(|value| value.as_str())
        .or_else(|| release.get("name").and_then(|value| value.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    if tag.is_empty() || !tag.chars().any(|ch| ch.is_ascii_digit()) {
        return Err("Gitee 发布信息里没有版本号".to_string());
    }
    let bare = tag.trim_start_matches(['v', 'V']);
    let url = pick_zip_asset(release, bare).ok_or_else(|| {
        "Gitee 发行版里还没有上传安装包 zip".to_string()
    })?;
    Ok(Release {
        version: if tag.starts_with(['v', 'V']) {
            tag
        } else {
            format!("v{tag}")
        },
        url,
        remote: Remote::Gitee,
    })
}

/// 从 release JSON 里挑出安装包 zip 的下载地址。
///
/// Gitee 的附件下载地址带不稳定的数字 id，不能自己拼，优先读 API 里的
/// `browser_download_url`；GitHub API 的 `assets` 也是同样字段。
fn pick_zip_asset(value: &serde_json::Value, bare_version: &str) -> Option<String> {
    fn walk(value: &serde_json::Value, bare_version: &str, best: &mut Option<(u8, String)>) {
        match value {
            serde_json::Value::Array(list) => {
                for item in list {
                    walk(item, bare_version, best);
                }
            }
            serde_json::Value::Object(map) => {
                if let Some(url) = map
                    .get("browser_download_url")
                    .and_then(|value| value.as_str())
                    .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
                {
                    let name = map
                        .get("name")
                        .and_then(|value| value.as_str())
                        .unwrap_or("");
                    let lower = name.to_ascii_lowercase();
                    // Gitee 的 release 自带源码压缩包（如 v0.4.0.zip / v0.4.0.tar.gz），
                    // 那不是可直接替换的安装包，必须只认我们上传的 RunAny_RS-*.zip。
                    if lower.ends_with(".zip") && lower.contains("runany_rs") {
                        let score = if !bare_version.is_empty() && name.contains(bare_version) {
                            2
                        } else {
                            1
                        };
                        if best.as_ref().map(|(old, _)| score > *old).unwrap_or(true) {
                            *best = Some((score, url.to_string()));
                        }
                    }
                }
                for child in map.values() {
                    walk(child, bare_version, best);
                }
            }
            _ => {}
        }
    }
    let mut best = None;
    walk(value, bare_version, &mut best);
    best.map(|(_, url)| url)
}

fn version_parts(text: &str) -> Vec<u64> {
    text.trim()
        .trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .map(|part| {
            let digits: String = part.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect()
}

fn version_cmp(left: &str, right: &str) -> Ordering {
    let a = version_parts(left);
    let b = version_parts(right);
    for index in 0..a.len().max(b.len()) {
        let x = *a.get(index).unwrap_or(&0);
        let y = *b.get(index).unwrap_or(&0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

/// `latest` 比 `current` 新吗（按 `.` 分段比数字，认 `1.2.10 > 1.2.9`）。
fn is_newer(latest: &str, current: &str) -> bool {
    version_cmp(latest, current) == Ordering::Greater
}

// ---------------------------------------------------------------------------
// 下载并原地替换更新
// ---------------------------------------------------------------------------

/// 后台下载新版本安装包，解压后写替换脚本并退出当前进程，由脚本替换并重启。
pub fn download_and_install(version: String, url: String, cx: &mut gpui::App) {
    if matches!(
        install_state(),
        InstallState::Downloading { .. } | InstallState::Applying { .. }
    ) {
        return;
    }
    set_install(InstallState::Downloading {
        version: version.clone(),
    });
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let version_for_task = version.clone();
        let url_for_task = url.clone();
        let result = cx
            .background_executor()
            .spawn(async move { prepare_update(&version_for_task, &url_for_task) })
            .await;
        let _ = cx.update(|cx| match result {
            Ok(()) => {
                set_install(InstallState::Applying {
                    version: version.clone(),
                });
                cx.refresh_windows();
                // 替换脚本已经在等当前进程退出；这里直接退出，脚本复制完会拉起新版本。
                cx.quit();
            }
            Err(err) => {
                set_install(InstallState::Failed(err));
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

fn prepare_update(version: &str, url: &str) -> Result<(), String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("更新包下载地址必须以 http:// 或 https:// 开头".into());
    }
    let (status, bytes) = crate::win32::http_get_bytes(url, 30_000, MAX_UPDATE_BYTES)?;
    if status != 200 {
        return Err(format!("下载更新包失败：HTTP {status}"));
    }
    if bytes.is_empty() {
        return Err("下载到的更新包是空的".into());
    }

    let current_exe = std::env::current_exe()
        .map_err(|err| format!("找不到当前程序路径：{err}"))?;
    let install_dir = current_exe
        .parent()
        .ok_or_else(|| "找不到当前程序所在目录".to_string())?
        .to_path_buf();

    let temp_root = std::env::temp_dir().join(format!(
        "RunAny_RS-update-{}-{}",
        std::process::id(),
        version.trim_start_matches(['v', 'V'])
    ));
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&temp_root)
        .map_err(|err| format!("创建临时目录失败：{err}"))?;

    let zip_path = temp_root.join("update.zip");
    std::fs::write(&zip_path, &bytes)
        .map_err(|err| format!("写入更新包失败：{err}"))?;
    let extract_dir = temp_root.join("extract");
    crate::ext_sys::zip_extract(&zip_path, &extract_dir)
        .map_err(|err| format!("解压更新包失败：{err}"))?;

    let staged_dir = if extract_dir.join("RunAny_RS").join("RunAny_RS.exe").is_file() {
        extract_dir.join("RunAny_RS")
    } else if extract_dir.join("RunAny_RS.exe").is_file() {
        extract_dir.clone()
    } else {
        return Err("更新包里找不到 RunAny_RS.exe".into());
    };
    let staged_exe = staged_dir.join("RunAny_RS.exe");
    let staged_dll = staged_dir.join("Everything64.dll");
    let dst_dll = install_dir.join("Everything64.dll");

    // 用 PowerShell 脚本等旧进程退出后复制替换，再拉起新 exe。
    // 写成 UTF-8 BOM，避免中文路径在 PowerShell 5.1 下按 ANSI 读乱码。
    let script_path = temp_root.join("apply-update.ps1");
    let q = |path: &Path| path.to_string_lossy().replace('\'', "''");
    let script = format!(
        "\u{feff}$ErrorActionPreference = 'SilentlyContinue'\r\n\
$pidOld = {pid}\r\n\
for ($i = 0; $i -lt 160; $i++) {{\r\n\
    if (-not (Get-Process -Id $pidOld -ErrorAction SilentlyContinue)) {{ break }}\r\n\
    Start-Sleep -Milliseconds 250\r\n\
}}\r\n\
$srcExe = '{src_exe}'\r\n\
$dstExe = '{dst_exe}'\r\n\
$dstDir = '{dst_dir}'\r\n\
$copied = $false\r\n\
for ($i = 0; $i -lt 40; $i++) {{\r\n\
    try {{\r\n\
        Copy-Item -LiteralPath $srcExe -Destination $dstExe -Force -ErrorAction Stop\r\n\
        $copied = $true\r\n\
        break\r\n\
    }} catch {{ Start-Sleep -Milliseconds 500 }}\r\n\
}}\r\n\
if (-not $copied) {{\r\n\
    Start-Process -FilePath $dstExe -WorkingDirectory $dstDir\r\n\
    exit 1\r\n\
}}\r\n\
$srcDll = '{src_dll}'\r\n\
$dstDll = '{dst_dll}'\r\n\
if (Test-Path -LiteralPath $srcDll) {{\r\n\
    for ($i = 0; $i -lt 20; $i++) {{\r\n\
        try {{ Copy-Item -LiteralPath $srcDll -Destination $dstDll -Force -ErrorAction Stop; break }} catch {{ Start-Sleep -Milliseconds 300 }}\r\n\
    }}\r\n\
}}\r\n\
Start-Sleep -Milliseconds 350\r\n\
Start-Process -FilePath $dstExe -WorkingDirectory $dstDir\r\n\
Start-Sleep -Milliseconds 1200\r\n\
Remove-Item -LiteralPath '{temp_root}' -Recurse -Force -ErrorAction SilentlyContinue\r\n",
        pid = std::process::id(),
        src_exe = q(&staged_exe),
        dst_exe = q(&current_exe),
        dst_dir = q(&install_dir),
        src_dll = q(&staged_dll),
        dst_dll = q(&dst_dll),
        temp_root = q(&temp_root),
    );
    std::fs::write(&script_path, script)
        .map_err(|err| format!("写入更新脚本失败：{err}"))?;

    spawn_update_script(&script_path)?;
    Ok(())
}

#[cfg(windows)]
fn spawn_update_script(script: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
    ]);
    cmd.arg(script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()
        .map(|_| ())
        .map_err(|err| format!("启动更新脚本失败：{err}"))
}

#[cfg(not(windows))]
fn spawn_update_script(_script: &Path) -> Result<(), String> {
    Err("当前系统不支持自动替换更新".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number_not_by_text() {
        assert!(is_newer("0.3.0", "0.2.0"));
        assert!(is_newer("v0.2.10", "0.2.9"), "按文本比会错：0.2.10 < 0.2.9");
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("V0.2.0", "0.2.0"));
        assert_eq!(version_cmp("v0.4.0", "0.4.0"), Ordering::Equal);
    }

    #[test]
    fn atom_feed_gives_the_latest_tag() {
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <id>tag:github.com,2008:https://github.com/lch319/RunAny_RS/releases</id>
  <link type="text/html" rel="alternate" href="https://github.com/lch319/RunAny_RS/releases"/>
  <entry>
    <link type="text/html" rel="alternate" href="https://github.com/lch319/RunAny_RS/releases/tag/v0.2.2"/>
    <title>v0.2.2</title>
  </entry>
  <entry>
    <link type="text/html" rel="alternate" href="https://github.com/lch319/RunAny_RS/releases/tag/v0.2.1"/>
  </entry>
</feed>"#;
        let release = parse_github_atom(body).expect("atom 应该能解析出版本");
        assert_eq!(release.version, "v0.2.2");
        assert!(release.url.ends_with("/releases/download/v0.2.2/RunAny_RS-0.2.2.zip"));
    }

    #[test]
    fn atom_feed_without_a_tag_fails() {
        assert!(parse_github_atom("<feed></feed>").is_err());
    }

    #[test]
    fn gitee_release_uses_browser_download_url_from_assets() {
        let body = r#"[{
            "id": 1,
            "tag_name": "v0.4.0",
            "name": "RunAny_RS 0.4.0",
            "assets": [{
                "name": "RunAny_RS-0.4.0.zip",
                "browser_download_url": "https://gitee.com/lch319/RunAny_RS/releases/download/v0.4.0/RunAny_RS-0.4.0.zip?asset_id=123"
            }]
        }]"#;
        let release = parse_gitee_releases(body).expect("Gitee 发行版应该能解析");
        assert_eq!(release.version, "v0.4.0");
        assert_eq!(release.remote, Remote::Gitee);
        assert!(release.url.contains("asset_id=123"));
    }

    #[test]
    fn gitee_release_without_zip_asset_fails() {
        let body = r#"[{"tag_name": "v0.4.0", "assets": []}]"#;
        assert!(parse_gitee_releases(body).is_err());
    }

    #[test]
    fn gitee_source_archive_is_not_treated_as_installer() {
        // Gitee 会自动带一个 v0.4.0.zip 的源码包，不能误当成安装包下载。
        let body = r#"[{"tag_name": "v0.4.0", "assets": [{
            "name": "v0.4.0.zip",
            "browser_download_url": "https://gitee.com/lch319/RunAny_RS/archive/refs/tags/v0.4.0.zip"
        }]}]"#;
        assert!(parse_gitee_releases(body).is_err());
    }

    #[test]
    fn gitee_latest_object_and_release_zip_selection() {
        // `releases/latest` 返回单个对象，且 assets 里同时有源码包和安装包。
        let body = r#"{
            "tag_name": "v0.4.1",
            "prerelease": false,
            "assets": [
                {"name": "v0.4.1.zip", "browser_download_url": "https://gitee.com/lch319/RunAny_RS/archive/refs/tags/v0.4.1.zip"},
                {"name": "RunAny_RS-0.4.1.zip", "browser_download_url": "https://gitee.com/lch319/RunAny_RS/releases/download/v0.4.1/RunAny_RS-0.4.1.zip"}
            ]
        }"#;
        let release = parse_gitee_releases(body).expect("latest 对象应该能解析");
        assert_eq!(release.version, "v0.4.1");
        assert!(release.url.ends_with("/releases/download/v0.4.1/RunAny_RS-0.4.1.zip"));
    }

    #[test]
    fn gitee_list_prefers_stable_release() {
        let body = r#"[
            {"tag_name": "v0.4.2-beta", "prerelease": true, "assets": [{
                "name": "RunAny_RS-0.4.2.zip",
                "browser_download_url": "https://gitee.com/lch319/RunAny_RS/releases/download/v0.4.2-beta/RunAny_RS-0.4.2.zip"
            }]},
            {"tag_name": "v0.4.1", "prerelease": false, "assets": [{
                "name": "RunAny_RS-0.4.1.zip",
                "browser_download_url": "https://gitee.com/lch319/RunAny_RS/releases/download/v0.4.1/RunAny_RS-0.4.1.zip"
            }]}
        ]"#;
        let release = parse_gitee_releases(body).expect("应该跳过预发布");
        assert_eq!(release.version, "v0.4.1");
    }
}
