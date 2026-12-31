//! 扩展中心的内嵌 JS 运行时（QuickJS / rquickjs）。
//!
//! 目标：写文本处理 / 调接口 / 画结果卡片这类扩展不需要用户机器上装 Python / Node，
//! 也方便 AI 直接生成一段 JS 就跑。脚本包在 `(async function(){ ... })()` 里执行：
//! - 同步 API 直接返回结果，老脚本不用改；
//! - 异步 API（`runany.fetch` / `runany.fetchAll` / `runany.dialog.*` / `runany.sleepAsync` /
//!   全局 `sleep` / `runany.runAsync`）返回 Promise，需要 `await`；
//! - 宿主异步任务跑在工作线程，QuickJS 微任务队列由主循环驱动（rquickjs 的 `drain_jobs`）；
//! - 超时按步计算：每次 await 的异步操作完成后重新给一份 `timeout_ms`；等待文件对话框
//!   期间暂停计时（最多 30 分钟）；整次运行上限 180 秒（对话框等待不计入）。
//!
//! 宿主能力全部经过 `runany` 对象并且按 manifest 的 `permissions` 做检查：
//!
//! | 分类 | API | 权限 |
//! | --- | --- | --- |
//! | 上下文 | `input` / `params` / `options` / `context` / `ui` | — |
//! | 结果展示 | `showUI(doc)` / `showText(text, opts)` / `showImage(src, opts)` | — |
//! | 剪贴板 | `copy` / `paste` / `readClipboard` / `clipboard.*` | `clipboard` |
//! | 系统 | `openUrl` / `openPath` / `reveal` / `openHtml` / `notify` / `log` / `sleep` | — |
//! | 网络 | `fetch(url, opts)` / `fetchAll(list)` | `network` |
//! | 进程 | `run`（拿输出） / `spawn`（后台起） / `which` | `shell` / `run` |
//! | 文件 | `fs.*`（读写 / 追加 / base64 / 列出 / 复制 / 移动 / 删除 / stat / mkdir） | `files` |
//! | 对话框 | `dialog.openFile` / `openFolder` / `saveFile` | `dialog` |
//! | 存储 | `storage.*`（get / set(带 TTL) / remove / keys / clear） | — |
//! | 加密 | `crypto.*`（hash / md5 / sha1 / sha256 / sha512 / hmac / uuid / randomBytes） | — |
//! | 编码 | `text.pinyinInitial` / `text.base64` / 全局 `btoa` `atob` `encodeURIComponent` 等 | — |
//! | 压缩包 | `archive.list` / `unzip` / `zip` | `files` |
//! | 音频 | `audio.play` / `stop` / `speak` / `beep` | `audio` |
//! | 扩展互调 | `extensions.list()` / `extensions.call(id, text)` | `extensions` |
//! | 系统信息 | `env` / `pressKey`（`machine` / `screen` 免权限） | `system` |
//!
//! 脚本的最后返回值：
//! - 字符串 / 数字 → 当作 `result`（按 manifest 的 `after` 管道处理：复制 / 粘贴 / 提示 / 预览）
//! - 对象 → `{ ok, result, message, clipboard, error }`（与外部脚本 stdout 的 JSON 同款字段）
//! - undefined / null → 只靠宿主调用产生效果

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rquickjs::{Context, Ctx, Function, Runtime, Value as JsValue};

use crate::extensions::{AfterMode, Extension, RunOutcome};

const MAX_JS_MEMORY: usize = 64 * 1024 * 1024;
const MAX_JS_STACK: usize = 1024 * 1024;
/// `fetch` 最多读进内存的响应字节数（base64 下载图片 / 压缩包要放宽一些）。
const MAX_FETCH_BYTES: usize = 16 * 1024 * 1024;
const MAX_FS_READ: u64 = 4 * 1024 * 1024;
const MAX_FS_BINARY: u64 = 16 * 1024 * 1024;
/// 同时挂起的宿主异步任务上限（防止脚本无限开线程）。
const MAX_ASYNC_TASKS: usize = 64;
/// 一次脚本运行的墙钟总上限（等待文件对话框的时间不计入）。
const MAX_TOTAL_ASYNC_MS: u64 = 180_000;
/// 等待一个文件对话框最久 30 分钟。
const MAX_DIALOG_WAIT_MS: u64 = 30 * 60 * 1000;
/// 等待异步结果时的轮询间隔（兼顾取消 / 超时检查）。
const ASYNC_POLL: Duration = Duration::from_millis(80);

struct AsyncHostResult {
    id: u64,
    /// 与同步宿主函数同款的 JSON：`{"ok":true,"value":...}` / `{"ok":false,"error":"..."}`
    payload: String,
    is_dialog: bool,
}

/// 异步宿主任务的共享状态：工作线程完成后通过 `tx` 把结果送回 JS 主循环。
struct AsyncBridge {
    tx: mpsc::Sender<AsyncHostResult>,
    next_id: AtomicU64,
    pending: AtomicUsize,
    pending_dialogs: Arc<AtomicUsize>,
    cancel: AtomicBool,
    deadline_ms: Arc<AtomicU64>,
    started: Instant,
    timeout_ms: u64,
}

fn is_dialog_op(op: &str) -> bool {
    matches!(op, "dialogOpenFile" | "dialogOpenFolder" | "dialogSaveFile")
}

/// 某个异步/阻塞操作本身允许占用的时间预算：在它开始时把超时线往后推，
/// 避免 `fetch(timeout: 60000)` 被 manifest 的 8 秒超时提前打断。
fn op_budget_ms(op: &str, payload: &serde_json::Value, timeout_ms: u64) -> u64 {
    let num = |key: &str| payload.get(key).and_then(|v| v.as_f64());
    match op {
        "fetch" => num("timeout")
            .map(|v| v.clamp(500.0, 60_000.0) as u64)
            .unwrap_or(15_000)
            .saturating_add(3_000),
        "run" => num("timeout")
            .map(|v| v.clamp(500.0, 30_000.0) as u64)
            .unwrap_or(10_000)
            .saturating_add(3_000),
        "sleepFor" => num("ms")
            .map(|v| v.clamp(0.0, 600_000.0) as u64)
            .unwrap_or(0)
            .saturating_add(3_000),
        _ => timeout_ms.saturating_add(3_000),
    }
}

/// 在主线程里启动一个宿主异步任务，返回给 JS 的任务 id（负数表示失败）。
fn start_async_host(
    host: Arc<HostState>,
    bridge: Arc<AsyncBridge>,
    op: String,
    payload: String,
) -> f64 {
    if bridge.pending.load(Ordering::SeqCst) >= MAX_ASYNC_TASKS {
        return -1.0;
    }
    let parsed: serde_json::Value =
        serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null);
    let is_dialog = is_dialog_op(&op);
    let id = bridge.next_id.fetch_add(1, Ordering::SeqCst);
    bridge.pending.fetch_add(1, Ordering::SeqCst);
    if is_dialog {
        bridge.pending_dialogs.fetch_add(1, Ordering::SeqCst);
    } else {
        let now = bridge.started.elapsed().as_millis() as u64;
        let deadline = now.saturating_add(op_budget_ms(&op, &parsed, bridge.timeout_ms));
        bridge.deadline_ms.fetch_max(deadline, Ordering::SeqCst);
    }

    let tx = bridge.tx.clone();
    let spawn = std::thread::Builder::new()
        .name("runany-js-async".into())
        .spawn(move || {
            let payload = match host_call(&host, &op, &payload) {
                Ok(value) => serde_json::json!({ "ok": true, "value": value }).to_string(),
                Err(err) => serde_json::json!({ "ok": false, "error": err }).to_string(),
            };
            let _ = tx.send(AsyncHostResult {
                id,
                payload,
                is_dialog,
            });
        });
    if spawn.is_err() {
        bridge.pending.fetch_sub(1, Ordering::SeqCst);
        if is_dialog {
            bridge.pending_dialogs.fetch_sub(1, Ordering::SeqCst);
        }
        return -1.0;
    }
    id as f64
}

/// 运行期间实时推给前端的 UI 更新：整张文档、轻提示。
#[derive(Clone, Debug)]
pub enum LiveUiUpdate {
    Doc(serde_json::Value),
    Toast { message: String, tone: String },
}

/// 脚本运行期间向结果卡片推送更新的回调。
pub type UiSink = Arc<dyn Fn(LiveUiUpdate) + Send + Sync>;

struct HostState {
    ext_id: String,
    ext_dir: PathBuf,
    data_dir: PathBuf,
    permissions: Vec<String>,
    notes: Mutex<Vec<String>>,
    /// `showUI` / `showText` / `showImage` 设置的结果卡片文档
    ui: Mutex<Option<serde_json::Value>>,
    /// 异步运行期间实时推送卡片更新（没有打开卡片时为空）
    ui_sink: Option<UiSink>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

impl HostState {
    fn emit_ui(&self, update: LiveUiUpdate) {
        if let Some(sink) = &self.ui_sink {
            sink(update);
        }
    }

    fn has_perm(&self, perm: &str) -> bool {
        self.permissions.iter().any(|item| item == perm)
    }

    fn require(&self, perm: &str, what: &str) -> Result<(), String> {
        if self.has_perm(perm) {
            Ok(())
        } else if crate::i18n::is_english() {
            Err(format!(
                "{what} requires the \"{perm}\" permission (add it to manifest.json → permissions)"
            ))
        } else {
            Err(format!(
                "{what} 需要权限「{perm}」（在 manifest.json 的 permissions 里声明，并在扩展中心重新确认启用）"
            ))
        }
    }

    fn storage_path(&self) -> PathBuf {
        self.data_dir.join("storage.json")
    }

    fn ttl_path(&self) -> PathBuf {
        self.data_dir.join("storage-ttl.json")
    }

    fn read_ttl(&self) -> BTreeMap<String, u64> {
        std::fs::read(self.ttl_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write_ttl(&self, map: &BTreeMap<String, u64>) -> Result<(), String> {
        let _ = std::fs::create_dir_all(&self.data_dir);
        let text = serde_json::to_string_pretty(map).map_err(|err| err.to_string())?;
        std::fs::write(self.ttl_path(), text).map_err(|err| format!("写存储失败：{err}"))
    }

    /// 读出未过期的键值（过期的直接过滤掉）。
    fn read_storage(&self) -> BTreeMap<String, String> {
        let map: BTreeMap<String, String> = std::fs::read(self.storage_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let ttl = self.read_ttl();
        let now = now_ms();
        map.into_iter()
            .filter(|(key, _)| ttl.get(key).map(|expire| *expire > now).unwrap_or(true))
            .collect()
    }

    fn write_storage(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        let _ = std::fs::create_dir_all(&self.data_dir);
        let text = serde_json::to_string_pretty(map).map_err(|err| err.to_string())?;
        std::fs::write(self.storage_path(), text).map_err(|err| format!("写存储失败：{err}"))
    }

    fn cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache")
    }

    /// `fs.remove` / `fs.rename` 这类破坏性操作只允许动扩展自己的目录（data / cache / ext）。
    fn inside_sandbox(&self, path: &Path) -> bool {
        let Ok(target) = std::fs::canonicalize(path) else {
            return false;
        };
        for root in [&self.data_dir, &self.ext_dir] {
            if let Ok(root_canon) = std::fs::canonicalize(root) {
                if target.starts_with(&root_canon) {
                    return true;
                }
            }
        }
        false
    }
}

/// 展开 `%VAR%` / `{env:VAR}` 并把相对路径按扩展目录解析。
fn expand_path(raw: &str, ext_dir: &Path) -> PathBuf {
    let text = crate::placeholders::expand(raw.trim().trim_matches('"'));
    let path = Path::new(&text);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        ext_dir.join(path)
    }
}

fn str_arg<'a>(payload: &'a serde_json::Value, key: &str) -> &'a str {
    payload.get(key).and_then(|value| value.as_str()).unwrap_or("")
}

fn bool_arg(payload: &serde_json::Value, key: &str) -> bool {
    payload.get(key).and_then(|value| value.as_bool()).unwrap_or(false)
}

fn f64_arg(payload: &serde_json::Value, key: &str) -> Option<f64> {
    payload.get(key).and_then(|value| value.as_f64())
}

fn str_list_arg(payload: &serde_json::Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(|value| value.as_array())
        .map(|list| {
            list.iter()
                .map(|item| match item {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn host_call(host: &HostState, op: &str, payload_json: &str) -> Result<serde_json::Value, String> {
    let payload: serde_json::Value =
        serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
    match op {
        // ---------------- 剪贴板 ----------------
        "copy" => {
            host.require("clipboard", "runany.copy")?;
            let text = str_arg(&payload, "text");
            let _ = crate::win32::write_clipboard_text(text);
            Ok(serde_json::Value::Null)
        }
        "paste" => {
            host.require("clipboard", "runany.paste")?;
            let text = str_arg(&payload, "text");
            crate::win32::paste_text(text, 220)?;
            Ok(serde_json::Value::Null)
        }
        "readClipboard" => {
            host.require("clipboard", "runany.readClipboard")?;
            Ok(serde_json::Value::String(
                crate::win32::read_clipboard_text().unwrap_or_default(),
            ))
        }
        "clipboardReadFiles" => {
            host.require("clipboard", "runany.clipboard.readFiles")?;
            Ok(serde_json::json!(crate::win32::read_clipboard_files()))
        }
        "clipboardWriteFiles" => {
            host.require("clipboard", "runany.clipboard.writeFiles")?;
            let paths = str_list_arg(&payload, "paths");
            crate::win32::write_clipboard_files(&paths)?;
            Ok(serde_json::Value::Null)
        }
        "clipboardReadImage" => {
            host.require("clipboard", "runany.clipboard.readImage")?;
            let bytes = crate::ext_sys::clipboard_image_png()?;
            let (width, height) = image::load_from_memory(&bytes)
                .map(|img| (img.width(), img.height()))
                .unwrap_or((0, 0));
            let save_to = str_arg(&payload, "saveTo").trim();
            let target = if save_to.is_empty() {
                let cache = host.cache_dir();
                let _ = std::fs::create_dir_all(&cache);
                let name = format!("clip-{}.png", &crate::ext_sys::uuid_v4()[..8]);
                cache.join(name)
            } else {
                expand_path(save_to, &host.ext_dir)
            };
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&target, &bytes).map_err(|err| format!("保存剪贴板图片失败：{err}"))?;
            Ok(serde_json::json!({
                "path": target.display().to_string(),
                "width": width,
                "height": height,
                "bytes": bytes.len(),
            }))
        }
        "clipboardWriteImage" => {
            host.require("clipboard", "runany.clipboard.writeImage")?;
            let raw = str_arg(&payload, "path");
            if raw.trim().is_empty() {
                return Err("writeImage 需要图片路径".into());
            }
            let path = expand_path(raw, &host.ext_dir);
            let (width, height) = crate::ext_sys::clipboard_write_image(&path)?;
            Ok(serde_json::json!({ "width": width, "height": height }))
        }
        "clipboardClear" => {
            host.require("clipboard", "runany.clipboard.clear")?;
            crate::win32::clear_clipboard()?;
            Ok(serde_json::Value::Null)
        }
        // ---------------- 打开 / 提示 ----------------
        "openUrl" => {
            let url = str_arg(&payload, "url").trim();
            if url.is_empty() {
                return Err("openUrl 需要网址".into());
            }
            crate::win32::open_url(url);
            Ok(serde_json::Value::Null)
        }
        "openPath" => {
            let raw = str_arg(&payload, "path");
            if raw.trim().is_empty() {
                return Err("openPath 需要路径".into());
            }
            let path = expand_path(raw, &host.ext_dir);
            let reveal = bool_arg(&payload, "reveal");
            let text = path.display().to_string();
            if reveal {
                let _ = crate::win32::open_file_location(&text);
            } else if path.is_dir() {
                crate::win32::open_folder(&text);
            } else {
                crate::win32::shell_execute(&text, "")?;
            }
            Ok(serde_json::Value::Null)
        }
        "openHtml" => {
            let html = str_arg(&payload, "html");
            let path = crate::ext_sys::open_html(html)?;
            Ok(serde_json::Value::String(path))
        }
        "notify" => {
            let message = str_arg(&payload, "message").trim().to_string();
            if !message.is_empty() {
                if let Ok(mut notes) = host.notes.lock() {
                    notes.push(message.clone());
                }
                host.emit_ui(LiveUiUpdate::Toast {
                    message,
                    tone: str_arg(&payload, "tone").to_string(),
                });
            }
            Ok(serde_json::Value::Null)
        }
        "log" => {
            crate::runlog::note(&format!("[ext-js] {}", str_arg(&payload, "message")));
            Ok(serde_json::Value::Null)
        }
        "sleep" => {
            let ms = payload.get("ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
            std::thread::sleep(Duration::from_millis(ms.clamp(0.0, 3000.0) as u64));
            Ok(serde_json::Value::Null)
        }
        "sleepFor" => {
            let ms = payload.get("ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
            std::thread::sleep(Duration::from_millis(ms.clamp(0.0, 600_000.0) as u64));
            Ok(serde_json::Value::Null)
        }
        // ---------------- 进程 ----------------
        "run" => {
            host.require("shell", "runany.run")?;
            let cmd = str_arg(&payload, "cmd").to_string();
            if cmd.trim().is_empty() {
                return Err("runany.run 需要命令".into());
            }
            let args = str_list_arg(&payload, "args");
            let stdin = payload
                .get("stdin")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let cwd = payload
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .filter(|text| !text.trim().is_empty())
                .map(|text| expand_path(&text, &host.ext_dir).display().to_string());
            let timeout = payload
                .get("timeout")
                .and_then(|v| v.as_f64())
                .map(|v| v.clamp(500.0, 30_000.0) as u64)
                .unwrap_or(10_000);
            let (code, stdout, stderr) =
                run_command(&cmd, &args, stdin.as_deref(), timeout, cwd.as_deref())?;
            Ok(serde_json::json!({
                "code": code,
                "stdout": stdout,
                "stderr": stderr,
            }))
        }
        "spawn" => {
            host.require("run", "runany.spawn")?;
            let cmd = str_arg(&payload, "cmd").to_string();
            if cmd.trim().is_empty() {
                return Err("runany.spawn 需要命令".into());
            }
            let args = str_list_arg(&payload, "args");
            let mut command = Command::new(&cmd);
            command.args(&args);
            if let Some(cwd) = payload
                .get("cwd")
                .and_then(|v| v.as_str())
                .filter(|text| !text.trim().is_empty())
            {
                command.current_dir(expand_path(cwd, &host.ext_dir));
            }
            if !bool_arg(&payload, "showWindow") {
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    command.creation_flags(0x0800_0000);
                }
            }
            match command.spawn() {
                Ok(child) => Ok(serde_json::json!({
                    "ok": true,
                    "pid": child.id(),
                    "error": "",
                })),
                Err(err) => Ok(serde_json::json!({
                    "ok": false,
                    "pid": 0,
                    "error": err.to_string(),
                })),
            }
        }
        "which" => {
            let name = str_arg(&payload, "name");
            Ok(match crate::ext_sys::which(name) {
                Some(path) => serde_json::Value::String(path),
                None => serde_json::Value::Null,
            })
        }
        // ---------------- 网络 ----------------
        "fetch" => {
            host.require("network", "runany.fetch")?;
            let url = str_arg(&payload, "url").trim().to_string();
            if url.is_empty() {
                return Err("runany.fetch 需要网址".into());
            }
            let method = str_arg(&payload, "method");
            let method = if method.trim().is_empty() {
                "GET"
            } else {
                method.trim()
            };
            let body = payload
                .get("body")
                .and_then(|v| v.as_str())
                .map(|text| text.as_bytes().to_vec());
            let timeout = payload
                .get("timeout")
                .and_then(|v| v.as_f64())
                .map(|v| v.clamp(500.0, 60_000.0) as u32)
                .unwrap_or(15_000);
            let mut header_text = String::new();
            if let Some(headers) = payload.get("headers").and_then(|v| v.as_object()) {
                for (key, value) in headers {
                    let value = match value {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    header_text.push_str(&format!("{key}: {value}\r\n"));
                }
            }
            let (status, bytes, content_type) = crate::win32::http_request(
                &url,
                method,
                &header_text,
                body.as_deref(),
                timeout,
                MAX_FETCH_BYTES,
            )?;
            let data = if str_arg(&payload, "responseType").eq_ignore_ascii_case("base64") {
                crate::ext_sys::base64_encode(&bytes)
            } else {
                String::from_utf8_lossy(&bytes).into_owned()
            };
            Ok(serde_json::json!({
                "status": status,
                "ok": (200..300).contains(&status),
                "data": data,
                "contentType": content_type,
                "bytes": bytes.len(),
            }))
        }
        // ---------------- 文件系统 ----------------
        "fsExists" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            Ok(serde_json::Value::Bool(path.exists()))
        }
        "fsRead" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            let meta = std::fs::metadata(&path).map_err(|err| format!("读取失败：{err}"))?;
            if meta.len() > MAX_FS_READ {
                return Err(format!("文件超过 {} MB，拒绝读取", MAX_FS_READ / 1024 / 1024));
            }
            let bytes = std::fs::read(&path).map_err(|err| format!("读取失败：{err}"))?;
            Ok(serde_json::Value::String(
                String::from_utf8_lossy(&bytes).into_owned(),
            ))
        }
        "fsWrite" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, str_arg(&payload, "text"))
                .map_err(|err| format!("写入失败：{err}"))?;
            Ok(serde_json::Value::Null)
        }
        "fsAppend" => {
            host.require("files", "runany.fs")?;
            use std::io::Write;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|err| format!("写入失败：{err}"))?;
            file.write_all(str_arg(&payload, "text").as_bytes())
                .map_err(|err| format!("写入失败：{err}"))?;
            Ok(serde_json::Value::Null)
        }
        "fsReadBase64" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            let meta = std::fs::metadata(&path).map_err(|err| format!("读取失败：{err}"))?;
            if meta.len() > MAX_FS_BINARY {
                return Err(format!("文件超过 {} MB，拒绝读取", MAX_FS_BINARY / 1024 / 1024));
            }
            let bytes = std::fs::read(&path).map_err(|err| format!("读取失败：{err}"))?;
            Ok(serde_json::Value::String(crate::ext_sys::base64_encode(&bytes)))
        }
        "fsWriteBase64" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            let bytes = crate::ext_sys::base64_decode(str_arg(&payload, "base64"))?;
            if bytes.len() > MAX_FS_BINARY as usize {
                return Err("内容超过 16 MB，拒绝写入".into());
            }
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, &bytes).map_err(|err| format!("写入失败：{err}"))?;
            Ok(serde_json::Value::Null)
        }
        "fsRemove" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            if !path.exists() {
                return Ok(serde_json::Value::Bool(false));
            }
            if !host.inside_sandbox(&path) {
                return Err("runany.fs.remove 只能删除扩展自己目录（dataDir / cacheDir / extDir）里的文件".into());
            }
            let result = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            result.map_err(|err| format!("删除失败：{err}"))?;
            Ok(serde_json::Value::Bool(true))
        }
        "fsStat" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            let Ok(meta) = std::fs::metadata(&path) else {
                return Ok(serde_json::json!({ "exists": false }));
            };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|delta| delta.as_millis() as u64)
                .unwrap_or(0);
            Ok(serde_json::json!({
                "exists": true,
                "isFile": meta.is_file(),
                "isDir": meta.is_dir(),
                "size": meta.len(),
                "mtimeMs": mtime_ms,
                "readonly": meta.permissions().readonly(),
            }))
        }
        "fsReadDir" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            let mut items: Vec<serde_json::Value> = Vec::new();
            let entries = std::fs::read_dir(&path).map_err(|err| format!("读取目录失败：{err}"))?;
            for entry in entries.flatten() {
                let meta = entry.metadata().ok();
                items.push(serde_json::json!({
                    "name": entry.file_name().to_string_lossy(),
                    "path": entry.path().display().to_string(),
                    "isDir": meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                    "isFile": meta.as_ref().map(|m| m.is_file()).unwrap_or(false),
                    "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                }));
            }
            items.sort_by(|a, b| {
                let a_dir = a.get("isDir").and_then(|v| v.as_bool()).unwrap_or(false);
                let b_dir = b.get("isDir").and_then(|v| v.as_bool()).unwrap_or(false);
                b_dir
                    .cmp(&a_dir)
                    .then_with(|| str_arg(a, "name").to_lowercase().cmp(&str_arg(b, "name").to_lowercase()))
            });
            Ok(serde_json::json!(items))
        }
        "fsCopy" => {
            host.require("files", "runany.fs")?;
            let from = expand_path(str_arg(&payload, "from"), &host.ext_dir);
            let to = expand_path(str_arg(&payload, "to"), &host.ext_dir);
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::copy(&from, &to).map_err(|err| format!("复制失败：{err}"))?;
            Ok(serde_json::Value::Null)
        }
        "fsRename" => {
            host.require("files", "runany.fs")?;
            let from = expand_path(str_arg(&payload, "from"), &host.ext_dir);
            let to = expand_path(str_arg(&payload, "to"), &host.ext_dir);
            if !host.inside_sandbox(&from) {
                return Err("runany.fs.rename 只能移动扩展自己目录里的文件".into());
            }
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::rename(&from, &to).map_err(|err| format!("移动失败：{err}"))?;
            Ok(serde_json::Value::Null)
        }
        "fsMkdir" => {
            host.require("files", "runany.fs")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            std::fs::create_dir_all(&path).map_err(|err| format!("创建目录失败：{err}"))?;
            Ok(serde_json::Value::Null)
        }
        "fsTempPath" => {
            let name = str_arg(&payload, "name");
            let _ = std::fs::create_dir_all(host.cache_dir());
            let clean: String = name
                .chars()
                .map(|ch| if matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { ch })
                .collect();
            let clean = if clean.trim().is_empty() { "tmp".to_string() } else { clean };
            let path = host.cache_dir().join(format!("{}-{clean}", &crate::ext_sys::uuid_v4()[..8]));
            Ok(serde_json::Value::String(path.display().to_string()))
        }
        // ---------------- 存储 ----------------
        "storageGet" => {
            let key = str_arg(&payload, "key").to_string();
            let map = host.read_storage();
            Ok(map
                .get(&key)
                .map(|value| serde_json::Value::String(value.clone()))
                .unwrap_or(serde_json::Value::Null))
        }
        "storageSet" => {
            let key = str_arg(&payload, "key").to_string();
            if key.is_empty() {
                return Err("storage key 不能为空".into());
            }
            let mut map = host.read_storage();
            if map.len() >= 256 && !map.contains_key(&key) {
                return Err("storage 最多 256 个键".into());
            }
            let value = str_arg(&payload, "value").to_string();
            if value.len() > 64 * 1024 {
                return Err("单项存储超过 64 KB".into());
            }
            map.insert(key.clone(), value);
            host.write_storage(&map)?;
            let mut ttl = host.read_ttl();
            ttl.retain(|existing, _| map.contains_key(existing));
            match f64_arg(&payload, "ttlMs") {
                Some(ms) if ms > 0.0 => {
                    ttl.insert(key, now_ms().saturating_add(ms as u64));
                }
                _ => {
                    ttl.remove(&key);
                }
            }
            host.write_ttl(&ttl)?;
            Ok(serde_json::Value::Null)
        }
        "storageRemove" => {
            let key = str_arg(&payload, "key");
            let mut map = host.read_storage();
            map.remove(key);
            host.write_storage(&map)?;
            let mut ttl = host.read_ttl();
            ttl.remove(key);
            host.write_ttl(&ttl)?;
            Ok(serde_json::Value::Null)
        }
        "storageKeys" => {
            let keys: Vec<String> = host.read_storage().keys().cloned().collect();
            Ok(serde_json::json!(keys))
        }
        "storageClear" => {
            host.write_storage(&BTreeMap::new())?;
            host.write_ttl(&BTreeMap::new())?;
            Ok(serde_json::Value::Null)
        }
        // ---------------- 编码 / 文本 ----------------
        "base64Encode" => {
            let text = str_arg(&payload, "text");
            Ok(serde_json::Value::String(crate::ext_sys::base64_encode(text.as_bytes())))
        }
        "base64Decode" => {
            let bytes = crate::ext_sys::base64_decode(str_arg(&payload, "text"))?;
            Ok(serde_json::Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        }
        "textPinyin" => {
            let text = str_arg(&payload, "text");
            let initials: String = text
                .chars()
                .map(|ch| crate::win32::pinyin_initial(ch).unwrap_or(ch))
                .collect();
            Ok(serde_json::Value::String(initials))
        }
        // ---------------- 加密 ----------------
        "cryptoHash" => {
            let algo = str_arg(&payload, "algo");
            let text = str_arg(&payload, "text");
            Ok(serde_json::Value::String(crate::ext_sys::hash_hex(algo, text.as_bytes())?))
        }
        "cryptoHmac" => {
            let algo = str_arg(&payload, "algo");
            let key = str_arg(&payload, "key");
            let text = str_arg(&payload, "text");
            Ok(serde_json::Value::String(crate::ext_sys::hmac_hex(
                algo,
                key.as_bytes(),
                text.as_bytes(),
            )?))
        }
        "cryptoUuid" => Ok(serde_json::Value::String(crate::ext_sys::uuid_v4())),
        "cryptoRandom" => {
            let len = f64_arg(&payload, "len").unwrap_or(16.0).max(1.0) as usize;
            let format = str_arg(&payload, "format");
            Ok(serde_json::Value::String(crate::ext_sys::random_bytes(len, format)?))
        }
        // ---------------- 压缩包 ----------------
        "archiveList" => {
            host.require("files", "runany.archive")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            Ok(serde_json::json!(crate::ext_sys::zip_list(&path)?))
        }
        "archiveUnzip" => {
            host.require("files", "runany.archive")?;
            let path = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            let dest = expand_path(str_arg(&payload, "dest"), &host.ext_dir);
            let count = crate::ext_sys::zip_extract(&path, &dest)?;
            Ok(serde_json::json!({ "count": count, "dest": dest.display().to_string() }))
        }
        "archiveZip" => {
            host.require("files", "runany.archive")?;
            let dest = expand_path(str_arg(&payload, "path"), &host.ext_dir);
            let mut entries: Vec<(String, String)> = Vec::new();
            if let Some(list) = payload.get("entries").and_then(|v| v.as_array()) {
                for item in list {
                    let name = str_arg(item, "name").to_string();
                    let source = expand_path(str_arg(item, "path"), &host.ext_dir);
                    if name.is_empty() {
                        return Err("archive.zip 的每个条目都要有 name".into());
                    }
                    entries.push((name, source.display().to_string()));
                }
            }
            let count = crate::ext_sys::zip_create(&dest, &entries)?;
            Ok(serde_json::json!({ "count": count, "path": dest.display().to_string() }))
        }
        // ---------------- 音频 ----------------
        "audioPlay" => {
            host.require("audio", "runany.audio.play")?;
            let raw = str_arg(&payload, "path");
            if raw.trim().is_empty() {
                return Err("audio.play 需要音频文件路径".into());
            }
            let path = expand_path(raw, &host.ext_dir);
            crate::win32::audio_play_file(&path.display().to_string())?;
            Ok(serde_json::Value::Null)
        }
        "audioStop" => {
            host.require("audio", "runany.audio.stop")?;
            crate::win32::audio_stop()?;
            Ok(serde_json::Value::Null)
        }
        "audioBeep" => {
            host.require("audio", "runany.audio.beep")?;
            let kind = str_arg(&payload, "kind");
            Ok(serde_json::Value::Bool(crate::win32::message_beep(kind)))
        }
        "audioSpeak" => {
            host.require("audio", "runany.audio.speak")?;
            let text = str_arg(&payload, "text");
            let rate = f64_arg(&payload, "rate").unwrap_or(0.0) as i32;
            let volume = f64_arg(&payload, "volume").unwrap_or(100.0) as i32;
            crate::ext_sys::speak(text, rate, volume)?;
            Ok(serde_json::Value::Null)
        }
        // ---------------- 对话框 ----------------
        "dialogOpenFile" => {
            host.require("dialog", "runany.dialog.openFile")?;
            let title = str_arg(&payload, "title");
            let title = if title.trim().is_empty() { "选择文件" } else { title };
            let filter = payload.get("filter").and_then(|v| v.as_str());
            let multiple = bool_arg(&payload, "multiple");
            let dir = payload
                .get("dir")
                .and_then(|v| v.as_str())
                .map(|text| expand_path(text, &host.ext_dir).display().to_string());
            let picked = crate::win32::pick_files_dialog_ex(title, filter, multiple, dir.as_deref());
            Ok(serde_json::json!(picked))
        }
        "dialogOpenFolder" => {
            host.require("dialog", "runany.dialog.openFolder")?;
            let title = str_arg(&payload, "title");
            let title = if title.trim().is_empty() { "选择文件夹" } else { title };
            let dir = payload
                .get("dir")
                .and_then(|v| v.as_str())
                .map(|text| expand_path(text, &host.ext_dir).display().to_string())
                .unwrap_or_default();
            Ok(match crate::win32::pick_folder_for(title, &dir) {
                Some(path) => serde_json::Value::String(path),
                None => serde_json::Value::Null,
            })
        }
        "dialogSaveFile" => {
            host.require("dialog", "runany.dialog.saveFile")?;
            let title = str_arg(&payload, "title");
            let title = if title.trim().is_empty() { "保存文件" } else { title };
            let default_name = payload.get("defaultName").and_then(|v| v.as_str());
            let filter = payload.get("filter").and_then(|v| v.as_str());
            let dir = payload
                .get("dir")
                .and_then(|v| v.as_str())
                .map(|text| expand_path(text, &host.ext_dir).display().to_string());
            Ok(match crate::win32::save_file_dialog_ex(title, default_name, filter, dir.as_deref()) {
                Some(path) => serde_json::Value::String(path),
                None => serde_json::Value::Null,
            })
        }
        // ---------------- 扩展互调 ----------------
        "extensionsList" => Ok(serde_json::json!(crate::ext_sys::extensions_list())),
        "extensionsCall" => {
            host.require("extensions", "runany.extensions.call")?;
            let id = str_arg(&payload, "id");
            let text = str_arg(&payload, "text");
            crate::extensions::call_extension_text(id, text)
        }
        // ---------------- 系统信息 / 按键 ----------------
        "appInfo" => {
            let hostname = std::env::var("COMPUTERNAME").unwrap_or_default();
            let username = std::env::var("USERNAME").unwrap_or_default();
            Ok(serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "platform": "windows",
                "arch": std::env::consts::ARCH,
                "hostname": hostname,
                "username": username,
            }))
        }
        "env" => {
            host.require("system", "runany.env")?;
            let name = str_arg(&payload, "name").trim();
            if name.is_empty() {
                return Err("runany.env 需要变量名".into());
            }
            Ok(match std::env::var(name) {
                Ok(value) => serde_json::Value::String(value),
                Err(_) => match payload.get("default") {
                    Some(serde_json::Value::String(text)) => serde_json::Value::String(text.clone()),
                    Some(other) if !other.is_null() => serde_json::Value::String(other.to_string()),
                    _ => serde_json::Value::Null,
                },
            })
        }
        "screenSize" => {
            let (width, height) = crate::win32::screen_size_physical();
            Ok(serde_json::json!({ "width": width, "height": height }))
        }
        "cursorPos" => {
            let pos = crate::win32::cursor_position_physical();
            Ok(match pos {
                Some((x, y)) => serde_json::json!({ "x": x, "y": y }),
                None => serde_json::Value::Null,
            })
        }
        "pressKey" => {
            host.require("system", "runany.pressKey")?;
            let combo = str_arg(&payload, "combo");
            crate::win32::send_keys(combo)?;
            Ok(serde_json::Value::Null)
        }
        // ---------------- 结果卡片 ----------------
        "showUI" => {
            let doc = payload.get("doc").cloned().unwrap_or(serde_json::Value::Null);
            if !doc.is_object() {
                return Err("runany.showUI 需要一个文档对象（如 {title, blocks:[...]}）".into());
            }
            let size = doc.to_string().len();
            if size > 512 * 1024 {
                return Err("UI 文档太大（最多 512 KB；图片请用本地路径或缩小尺寸）".into());
            }
            if let Ok(mut guard) = host.ui.lock() {
                *guard = Some(doc.clone());
            }
            host.emit_ui(LiveUiUpdate::Doc(doc));
            Ok(serde_json::Value::Null)
        }
        "patchUI" => {
            let id = str_arg(&payload, "id").to_string();
            let patch = payload.get("patch").cloned().unwrap_or(serde_json::Value::Null);
            if !patch.is_object() {
                return Err("runany.patchUI 需要补丁对象，如 {status:\"ok\", children:[...]}".into());
            }
            let updated = {
                let mut guard = host
                    .ui
                    .lock()
                    .map_err(|_| "结果卡片状态锁定失败".to_string())?;
                let Some(doc) = guard.as_mut() else {
                    return Err("runany.patchUI 需要先调用 runany.showUI".into());
                };
                if id == "__root" || id.is_empty() {
                    apply_node_patch(doc, &patch);
                } else {
                    if !patch_in_value(doc, &id, &patch) {
                        return Err(format!("runany.patchUI 找不到 id 为「{id}」的块"));
                    }
                    prune_removed_nodes(doc);
                }
                doc.clone()
            };
            if updated.to_string().len() > 512 * 1024 {
                return Err("UI 文档太大（最多 512 KB；图片请用本地路径或缩小尺寸）".into());
            }
            host.emit_ui(LiveUiUpdate::Doc(updated));
            Ok(serde_json::Value::Null)
        }
        other => Err(format!("未知的宿主调用：{other}")),
    }
}

/// 把 `patchUI` 的字段补丁合并到节点上：普通键覆盖；`appendChildren` 追加子块；
/// `replace` 整体替换；`remove: true` 删除（由父数组清理）。
fn apply_node_patch(node: &mut serde_json::Value, patch: &serde_json::Value) {
    let Some(patch_obj) = patch.as_object() else {
        *node = patch.clone();
        return;
    };
    if patch_obj.get("remove").and_then(|v| v.as_bool()) == Some(true) {
        *node = serde_json::Value::Null;
        return;
    }
    if let Some(replacement) = patch_obj.get("replace") {
        *node = replacement.clone();
        return;
    }
    if !node.is_object() {
        *node = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    for (key, value) in patch_obj {
        match key.as_str() {
            "replace" | "remove" => {}
            "appendChildren" => {
                let entry = obj
                    .entry("children".to_string())
                    .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                if !entry.is_array() {
                    *entry = serde_json::Value::Array(Vec::new());
                }
                if let (Some(list), Some(extra)) = (entry.as_array_mut(), value.as_array()) {
                    list.extend(extra.iter().cloned());
                }
            }
            _ => {
                obj.insert(key.clone(), value.clone());
            }
        }
    }
}

fn patch_in_value(node: &mut serde_json::Value, id: &str, patch: &serde_json::Value) -> bool {
    if !id.is_empty() && node.get("id").and_then(|v| v.as_str()) == Some(id) {
        apply_node_patch(node, patch);
        return true;
    }
    match node {
        serde_json::Value::Object(map) => {
            for key in ["header", "blocks", "children"] {
                if let Some(child) = map.get_mut(key) {
                    if patch_in_value(child, id, patch) {
                        return true;
                    }
                }
            }
            false
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                if patch_in_value(item, id, patch) {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// 递归清理被 `remove: true` 标记的节点。
fn prune_removed_nodes(node: &mut serde_json::Value) {
    match node {
        serde_json::Value::Object(map) => {
            for key in ["header", "blocks", "children"] {
                if let Some(child) = map.get_mut(key) {
                    prune_removed_nodes(child);
                }
            }
        }
        serde_json::Value::Array(items) => {
            items.retain(|item| !item.is_null());
            for item in items.iter_mut() {
                prune_removed_nodes(item);
            }
        }
        _ => {}
    }
}

/// 同步跑一条命令（有超时、隐藏窗口、截断输出）。
fn run_command(
    cmd: &str,
    args: &[String],
    stdin: Option<&str>,
    timeout_ms: u64,
    cwd: Option<&str>,
) -> Result<(i32, String, String), String> {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|err| format!("启动「{cmd}」失败：{err}"))?;
    if let Some(stdin) = stdin {
        use std::io::Write;
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(stdin.as_bytes());
        }
    } else {
        drop(child.stdin.take());
    }
    let (tx, rx) = mpsc::channel::<(&'static str, Vec<u8>)>();
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let mut reader = stdout;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < 512 * 1024 {
                            let take = n.min(512 * 1024 - buf.len());
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            }
            let _ = tx.send(("out", buf));
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let mut reader = stderr;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < 256 * 1024 {
                            let take = n.min(256 * 1024 - buf.len());
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            }
            let _ = tx.send(("err", buf));
        }));
    }
    drop(tx);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut code = -1i32;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                code = status.code().unwrap_or(-1);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let pid = child.id().to_string();
                    let mut kill = Command::new("taskkill");
                    kill.args(["/F", "/T", "/PID", &pid])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        kill.creation_flags(0x0800_0000);
                    }
                    let _ = kill.status();
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            Err(_) => break,
        }
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let collect_deadline = Instant::now() + Duration::from_millis(600);
    while stdout.is_empty() || stderr.is_empty() {
        let left = collect_deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(("out", data)) => stdout = data,
            Ok(("err", data)) => stderr = data,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    for reader in readers {
        let _ = reader.join();
    }
    if timed_out {
        return Err(format!("命令执行超时（{timeout_ms} ms），已终止"));
    }
    Ok((
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    ))
}

const BOOTSTRAP_JS: &str = r#"
(function () {
  const ctx = JSON.parse(String(globalThis.__RUNANY_CONTEXT_JSON__ || "{}"));
  delete globalThis.__RUNANY_CONTEXT_JSON__;
  function host(op, payload) {
    const raw = __runany_host(op, JSON.stringify(payload === undefined ? null : payload));
    let r;
    try { r = JSON.parse(raw); } catch (e) { throw new Error("宿主返回异常: " + raw); }
    if (!r || !r.ok) { throw new Error((r && r.error) || "宿主调用失败"); }
    return r.value;
  }
  const __pendingTasks = Object.create(null);
  globalThis.__runany_resolve_task = function (id, raw) {
    const entry = __pendingTasks[id];
    if (!entry) return;
    delete __pendingTasks[id];
    let r;
    try { r = JSON.parse(raw); } catch (e) { entry.reject(new Error("宿主返回异常: " + raw)); return; }
    if (!r || !r.ok) { entry.reject(new Error((r && r.error) || "宿主调用失败")); return; }
    entry.resolve(r.value);
  };
  function hostAsync(op, payload) {
    return new Promise(function (resolve, reject) {
      const id = __runany_host_async(op, JSON.stringify(payload === undefined ? null : payload));
      if (id < 0) { reject(new Error("同时挂起的异步任务过多（上限 64）")); return; }
      __pendingTasks[id] = { resolve: resolve, reject: reject };
    });
  }
  const str = function (v) { return v == null ? "" : String(v); };
  const arr = function (v) { return Array.isArray(v) ? v.map(String) : []; };
  const dataDir = (ctx.paths && ctx.paths.data_dir) || ctx.data_dir || "";
  const extDir = ctx.cwd || "";
  const cacheDir = dataDir + "/cache";
  let info = {};
  try { info = host("appInfo", null) || {}; } catch (e) { info = {}; }

  // ---- 编码工具（全局 btoa / atob / encodeURIComponent 等，下面挂到 globalThis）----
  const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  function b64encode(latin1) {
    const s = String(latin1);
    let out = "";
    for (let i = 0; i < s.length; i += 3) {
      const hasB = i + 1 < s.length, hasC = i + 2 < s.length;
      const a = s.charCodeAt(i) & 0xff;
      const b = hasB ? (s.charCodeAt(i + 1) & 0xff) : 0;
      const c = hasC ? (s.charCodeAt(i + 2) & 0xff) : 0;
      const n = (a << 16) | (b << 8) | c;
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (hasB ? B64[(n >> 6) & 63] : "=") + (hasC ? B64[n & 63] : "=");
    }
    return out;
  }
  function b64decode(input) {
    const s = String(input).replace(/[\s=]/g, "");
    let out = "";
    let buffer = 0, bits = 0;
    for (let i = 0; i < s.length; i++) {
      const v = B64.indexOf(s.charAt(i));
      if (v < 0) continue;
      buffer = (buffer << 6) | v;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out += String.fromCharCode((buffer >> bits) & 0xff);
      }
    }
    return out;
  }
  function utf8Bytes(text) {
    const s = String(text);
    const bytes = [];
    for (let i = 0; i < s.length; i++) {
      let cp = s.charCodeAt(i);
      if (cp >= 0xD800 && cp <= 0xDBFF && i + 1 < s.length) {
        const next = s.charCodeAt(i + 1);
        if (next >= 0xDC00 && next <= 0xDFFF) {
          cp = 0x10000 + ((cp - 0xD800) << 10) + (next - 0xDC00);
          i++;
        }
      }
      if (cp < 0x80) bytes.push(cp);
      else if (cp < 0x800) bytes.push(0xC0 | (cp >> 6), 0x80 | (cp & 63));
      else if (cp < 0x10000) bytes.push(0xE0 | (cp >> 12), 0x80 | ((cp >> 6) & 63), 0x80 | (cp & 63));
      else bytes.push(0xF0 | (cp >> 18), 0x80 | ((cp >> 12) & 63), 0x80 | ((cp >> 6) & 63), 0x80 | (cp & 63));
    }
    return bytes;
  }
  function utf8DecodeBytes(bytes) {
    let out = "";
    let i = 0;
    while (i < bytes.length) {
      const b = bytes[i++];
      if (b < 0x80) { out += String.fromCharCode(b); continue; }
      let cp = 0xEF, need = 0;
      if ((b & 0xE0) === 0xC0) { cp = b & 31; need = 1; }
      else if ((b & 0xF0) === 0xE0) { cp = b & 15; need = 2; }
      else if ((b & 0xF8) === 0xF0) { cp = b & 7; need = 3; }
      else { continue; }
      for (let k = 0; k < need && i < bytes.length; k++) cp = (cp << 6) | (bytes[i++] & 63);
      if (cp >= 0x10000) {
        cp -= 0x10000;
        out += String.fromCharCode(0xD800 + (cp >> 10), 0xDC00 + (cp & 1023));
      } else {
        out += String.fromCharCode(cp);
      }
    }
    return out;
  }
  function encodeURIComponentImpl(s) {
    const bytes = utf8Bytes(String(s));
    let out = "";
    for (let i = 0; i < bytes.length; i++) {
      const b = bytes[i];
      const ch = String.fromCharCode(b);
      if (/[A-Za-z0-9\-_.!~*'()]/.test(ch)) out += ch;
      else out += "%" + (b < 16 ? "0" : "") + b.toString(16).toUpperCase();
    }
    return out;
  }
  function decodeURIComponentImpl(s) {
    const input = String(s);
    const bytes = [];
    for (let i = 0; i < input.length; i++) {
      const ch = input.charAt(i);
      if (ch === "%" && i + 2 < input.length) {
        const hex = input.substring(i + 1, i + 3);
        if (/^[0-9A-Fa-f]{2}$/.test(hex)) {
          bytes.push(parseInt(hex, 16));
          i += 2;
          continue;
        }
      }
      const encoded = utf8Bytes(ch);
      for (let k = 0; k < encoded.length; k++) bytes.push(encoded[k]);
    }
    return utf8DecodeBytes(bytes);
  }

  const base64 = {
    encode: function (text) { return host("base64Encode", { text: str(text) }); },
    decode: function (text) { return host("base64Decode", { text: str(text) }); }
  };

  function makeFetchResponse(r, binary) {
    const data = (r && r.data) || "";
    return {
      status: r.status,
      ok: !!r.ok,
      data: data,
      contentType: r.contentType || "",
      bytes: r.bytes || 0,
      text: function () { return binary ? base64.decode(data) : data; },
      json: function () { return JSON.parse(binary ? base64.decode(data) : (data || "null")); },
      base64: function () { return binary ? data : base64.encode(data); }
    };
  }

  const runany = {
    api: 3,
    input: ctx.input || {},
    params: ctx.params || {},
    options: ctx.options || {},
    context: ctx,
    ui: {
      event: ctx.ui_event || null,
      values: (ctx.ui_event && ctx.ui_event.values) || {}
    },
    platform: "windows",
    appVersion: info.version || "",
    machine: { platform: "windows", arch: info.arch || "", hostname: info.hostname || "", username: info.username || "", appVersion: info.version || "" },
    dataDir: dataDir,
    cacheDir: cacheDir,
    extDir: extDir,
    base64: base64,

    // ---- 剪贴板 ----
    copy: function (t) { host("copy", { text: str(t) }); return true; },
    paste: function (t) { host("paste", { text: t == null ? "" : str(t) }); return true; },
    readClipboard: function () { const v = host("readClipboard", null); return v == null ? "" : String(v); },
    clipboard: {
      readText: function () { const v = host("readClipboard", null); return v == null ? "" : String(v); },
      writeText: function (t) { host("copy", { text: str(t) }); return true; },
      readFiles: function () { return host("clipboardReadFiles", null) || []; },
      writeFiles: function (paths) { host("clipboardWriteFiles", { paths: arr(paths) }); return true; },
      readImage: function (o) { return host("clipboardReadImage", { saveTo: o && o.saveTo ? String(o.saveTo) : "" }); },
      writeImage: function (path) { return host("clipboardWriteImage", { path: str(path) }); },
      clear: function () { host("clipboardClear", null); return true; }
    },

    // ---- 打开 / 提示 ----
    openUrl: function (u) { host("openUrl", { url: str(u) }); },
    openPath: function (p, o) { host("openPath", { path: str(p), reveal: !!(o && o.reveal) }); },
    reveal: function (p) { host("openPath", { path: str(p), reveal: true }); },
    openHtml: function (html) { return host("openHtml", { html: str(html) }); },
    notify: function (m, opts) { host("notify", { message: str(m), tone: (opts && opts.tone) || "" }); return true; },
    toast: function (m, opts) { host("notify", { message: str(m), tone: (opts && opts.tone) || "" }); return true; },
    log: function () { host("log", { message: Array.prototype.map.call(arguments, String).join(" ") }); },
    sleep: function (ms) { host("sleep", { ms: Number(ms) || 0 }); },
    sleepAsync: function (ms) { return hostAsync("sleepFor", { ms: Number(ms) || 0 }); },
    wait: function (ms) { return hostAsync("sleepFor", { ms: Number(ms) || 0 }); },

    // ---- 结果卡片 ----
    showUI: function (doc) { host("showUI", { doc: doc == null ? null : doc }); return true; },
    patchUI: function (id, patch) { host("patchUI", { id: id == null ? "__root" : String(id), patch: patch == null ? null : patch }); return true; },
    showText: function (text, opts) {
      const o = opts || {};
      const body = text == null ? "" : String(text);
      const blocks = [];
      if (o.image) blocks.push({ type: "image", src: String(o.image), caption: o.caption ? String(o.caption) : "" });
      blocks.push({ type: "markdown", text: body });
      blocks.push({ type: "buttons", items: [
        { label: o.copyLabel || "复制", action: "__copy", variant: "primary" },
        { label: o.closeLabel || "关闭", action: "__close" }
      ] });
      const doc = {
        title: o.title == null ? "" : String(o.title),
        subtitle: o.subtitle == null ? "" : String(o.subtitle),
        icon: o.icon == null ? "✨" : String(o.icon),
        accent: o.accent ? String(o.accent) : "",
        width: o.width || 440,
        maxHeight: o.maxHeight || 560,
        position: o.position || "cursor",
        closeOnBlur: o.closeOnBlur !== false,
        blocks: blocks,
        actions: {
          "__copy": { kind: "copy", text: body },
          "__close": { kind: "close" }
        }
      };
      host("showUI", { doc: doc });
      return true;
    },
    showImage: function (src, opts) {
      const o = opts || {};
      const blocks = [{ type: "image", src: String(src), caption: o.caption ? String(o.caption) : "", height: o.height || 0 }];
      blocks.push({ type: "buttons", items: [{ label: o.closeLabel || "关闭", action: "__close", variant: "primary" }] });
      host("showUI", { doc: {
        title: o.title == null ? "" : String(o.title),
        subtitle: o.subtitle == null ? "" : String(o.subtitle),
        icon: o.icon == null ? "🖼" : String(o.icon),
        width: o.width || 480,
        maxHeight: o.maxHeight || 680,
        position: o.position || "cursor",
        closeOnBlur: o.closeOnBlur !== false,
        blocks: blocks,
        actions: { "__close": { kind: "close" } }
      } });
      return true;
    },

    // ---- 进程 ----
    run: function (cmd, args, opts) {
      const o = opts || {};
      return host("run", {
        cmd: String(cmd),
        args: arr(args),
        stdin: o.stdin == null ? null : String(o.stdin),
        timeout: o.timeout,
        cwd: o.cwd == null ? null : String(o.cwd)
      });
    },
    spawn: function (cmd, args, opts) {
      const o = opts || {};
      return host("spawn", {
        cmd: String(cmd),
        args: arr(args),
        cwd: o.cwd == null ? null : String(o.cwd),
        showWindow: !!(o.showWindow || o.visible)
      });
    },
    runAsync: function (cmd, args, opts) {
      const o = opts || {};
      return hostAsync("run", {
        cmd: String(cmd),
        args: arr(args),
        stdin: o.stdin == null ? null : String(o.stdin),
        timeout: o.timeout,
        cwd: o.cwd == null ? null : String(o.cwd)
      });
    },
    which: function (name) { const v = host("which", { name: str(name) }); return v == null ? null : String(v); },

    // ---- 网络 ----
    fetch: function (url, opts) {
      const o = opts || {};
      const binary = o.responseType === "base64" || o.responseType === "arraybuffer";
      return hostAsync("fetch", {
        url: String(url),
        method: o.method || "GET",
        headers: o.headers || {},
        body: o.body == null ? null : String(o.body),
        timeout: o.timeout,
        responseType: binary ? "base64" : "text"
      }).then(function (r) { return makeFetchResponse(r, binary); });
    },
    fetchSync: function (url, opts) {
      const o = opts || {};
      const binary = o.responseType === "base64" || o.responseType === "arraybuffer";
      const r = host("fetch", {
        url: String(url),
        method: o.method || "GET",
        headers: o.headers || {},
        body: o.body == null ? null : String(o.body),
        timeout: o.timeout,
        responseType: binary ? "base64" : "text"
      });
      return makeFetchResponse(r, binary);
    },
    fetchAll: function (list) {
      return Promise.all((list || []).map(function (item) {
        if (typeof item === "string") return runany.fetch(item);
        return runany.fetch(item.url, item);
      }));
    },

    // ---- 文件 ----
    fs: {
      exists: function (p) { return !!host("fsExists", { path: str(p) }); },
      readText: function (p) { const v = host("fsRead", { path: str(p) }); return v == null ? "" : String(v); },
      writeText: function (p, t) { host("fsWrite", { path: str(p), text: str(t) }); return true; },
      appendText: function (p, t) { host("fsAppend", { path: str(p), text: str(t) }); return true; },
      readBase64: function (p) { const v = host("fsReadBase64", { path: str(p) }); return v == null ? "" : String(v); },
      writeBase64: function (p, b64) { host("fsWriteBase64", { path: str(p), base64: str(b64) }); return true; },
      remove: function (p) { return !!host("fsRemove", { path: str(p) }); },
      stat: function (p) { return host("fsStat", { path: str(p) }) || { exists: false }; },
      readDir: function (p) { return host("fsReadDir", { path: str(p) }) || []; },
      list: function (p) { return host("fsReadDir", { path: str(p) }) || []; },
      copy: function (from, to) { host("fsCopy", { from: str(from), to: str(to) }); return true; },
      rename: function (from, to) { host("fsRename", { from: str(from), to: str(to) }); return true; },
      mkdir: function (p) { host("fsMkdir", { path: str(p) }); return true; },
      tempPath: function (name) { return host("fsTempPath", { name: name == null ? "" : String(name) }); }
    },

    // ---- 存储 ----
    storage: {
      get: function (k, d) { const v = host("storageGet", { key: String(k) }); return v == null ? d : String(v); },
      set: function (k, v, ttlMs) { host("storageSet", { key: String(k), value: String(v), ttlMs: ttlMs == null ? null : Number(ttlMs) }); return true; },
      remove: function (k) { host("storageRemove", { key: String(k) }); },
      keys: function () { return host("storageKeys", null) || []; },
      clear: function () { host("storageClear", null); }
    },

    // ---- 加密 ----
    crypto: {
      hash: function (algo, text) { return host("cryptoHash", { algo: str(algo), text: str(text) }); },
      md5: function (t) { return host("cryptoHash", { algo: "md5", text: str(t) }); },
      sha1: function (t) { return host("cryptoHash", { algo: "sha1", text: str(t) }); },
      sha256: function (t) { return host("cryptoHash", { algo: "sha256", text: str(t) }); },
      sha512: function (t) { return host("cryptoHash", { algo: "sha512", text: str(t) }); },
      hmac: function (algo, key, text) { return host("cryptoHmac", { algo: str(algo), key: str(key), text: str(text) }); },
      uuid: function () { return host("cryptoUuid", null); },
      randomBytes: function (n, format) { return host("cryptoRandom", { len: Number(n) || 16, format: format ? String(format) : "hex" }); }
    },

    // ---- 文本 ----
    text: {
      pinyinInitial: function (t) { return host("textPinyin", { text: str(t) }); },
      base64: base64
    },

    // ---- 压缩包 ----
    archive: {
      list: function (p) { return host("archiveList", { path: str(p) }) || []; },
      unzip: function (p, dest) { return host("archiveUnzip", { path: str(p), dest: str(dest) }); },
      zip: function (p, entries) {
        return host("archiveZip", { path: str(p), entries: (entries || []).map(function (e) { return { name: String(e.name), path: String(e.path) }; }) });
      }
    },

    // ---- 音频 ----
    audio: {
      play: function (p) { host("audioPlay", { path: str(p) }); return true; },
      stop: function () { host("audioStop", null); return true; },
      speak: function (text, opts) {
        const o = opts || {};
        host("audioSpeak", { text: str(text), rate: Number(o.rate) || 0, volume: o.volume == null ? 100 : Number(o.volume) });
        return true;
      },
      beep: function (kind) { return !!host("audioBeep", { kind: str(kind || "ok") }); }
    },

    // ---- 对话框（异步，返回 Promise；等待期间不计超时）----
    dialog: {
      openFile: function (opts) {
        const o = opts || {};
        const multiple = !!o.multiple;
        return hostAsync("dialogOpenFile", {
          title: str(o.title),
          filter: o.filter ? String(o.filter) : null,
          multiple: multiple,
          dir: o.dir ? String(o.dir) : null
        }).then(function (list) {
          if (multiple) return list || [];
          return list && list.length ? list[0] : null;
        });
      },
      openFolder: function (opts) {
        const o = opts || {};
        return hostAsync("dialogOpenFolder", {
          title: str(o.title),
          dir: o.dir ? String(o.dir) : null
        }).then(function (v) { return v == null ? null : String(v); });
      },
      saveFile: function (opts) {
        const o = opts || {};
        return hostAsync("dialogSaveFile", {
          title: str(o.title),
          defaultName: o.defaultName ? String(o.defaultName) : null,
          filter: o.filter ? String(o.filter) : null,
          dir: o.dir ? String(o.dir) : null
        }).then(function (v) { return v == null ? null : String(v); });
      },
      // 同步旧版（阻塞当前脚本线程，等待时间也计入 sync 超时预算）
      openFileSync: function (opts) {
        const o = opts || {};
        const list = host("dialogOpenFile", { title: str(o.title), filter: o.filter ? String(o.filter) : null, multiple: !!o.multiple, dir: o.dir ? String(o.dir) : null }) || [];
        if (o.multiple) return list;
        return list.length ? list[0] : null;
      },
      openFolderSync: function (opts) {
        const o = opts || {};
        const v = host("dialogOpenFolder", { title: str(o.title), dir: o.dir ? String(o.dir) : null });
        return v == null ? null : String(v);
      },
      saveFileSync: function (opts) {
        const o = opts || {};
        const v = host("dialogSaveFile", { title: str(o.title), defaultName: o.defaultName ? String(o.defaultName) : null, filter: o.filter ? String(o.filter) : null, dir: o.dir ? String(o.dir) : null });
        return v == null ? null : String(v);
      }
    },

    // ---- 扩展互调 ----
    extensions: {
      list: function () { return host("extensionsList", null) || []; },
      call: function (id, text) { return host("extensionsCall", { id: str(id), text: text == null ? "" : String(text) }); },
      invoke: function (id, text) { return host("extensionsCall", { id: str(id), text: text == null ? "" : String(text) }); }
    },

    // ---- 系统 ----
    env: function (name, def) {
      const v = host("env", { name: str(name), "default": def == null ? null : String(def) });
      return v == null ? null : String(v);
    },
    screen: {
      size: function () { return host("screenSize", null) || { width: 0, height: 0 }; },
      cursor: function () { return host("cursorPos", null); }
    },
    pressKey: function (combo) { host("pressKey", { combo: str(combo) }); return true; }
  };

  globalThis.runany = runany;
  globalThis.popclip = runany;
  globalThis.sleep = function (ms) { return runany.sleepAsync(ms); };
  globalThis.sleepSync = runany.sleep;
  globalThis.console = {
    log: runany.log,
    info: runany.log,
    warn: runany.log,
    error: runany.log,
    debug: runany.log
  };
  globalThis.btoa = b64encode;
  globalThis.atob = b64decode;
  globalThis.encodeURIComponent = encodeURIComponentImpl;
  globalThis.decodeURIComponent = decodeURIComponentImpl;
  globalThis.encodeURI = encodeURIComponentImpl;
  globalThis.decodeURI = decodeURIComponentImpl;
})();
"#;

fn fail(message: impl Into<String>) -> RunOutcome {
    RunOutcome {
        ok: false,
        message: message.into(),
        ..Default::default()
    }
}

fn js_value_to_text<'js>(ctx: &Ctx<'js>, value: &JsValue<'js>) -> Option<String> {
    if value.is_undefined() || value.is_null() {
        return None;
    }
    if let Some(text) = value.as_string() {
        return text.to_string().ok();
    }
    if let Some(flag) = value.as_bool() {
        return Some(flag.to_string());
    }
    if let Some(int) = value.as_int() {
        return Some(int.to_string());
    }
    if let Some(float) = value.as_float() {
        if float.fract() == 0.0 {
            return Some(format!("{}", float as i64));
        }
        return Some(float.to_string());
    }
    if value.is_object() {
        if let Ok(Some(json)) = ctx.json_stringify(value.clone()) {
            return json.to_string().ok();
        }
    }
    None
}

fn js_exception_from_value<'js>(ctx: &Ctx<'js>, caught: &JsValue<'js>) -> String {
    let mut detail = String::new();
    if let Some(exc) = caught.as_exception() {
        if let Some(message) = exc.message() {
            detail = message;
        }
        if let Some(stack) = exc.stack() {
            let first = stack.lines().take(3).collect::<Vec<_>>().join(" | ");
            if !first.trim().is_empty() {
                detail = if detail.is_empty() {
                    first
                } else {
                    format!("{detail}（{first}）")
                };
            }
        }
    } else if let Some(text) = caught.as_string().and_then(|s| s.to_string().ok()) {
        detail = text;
    } else if !caught.is_undefined() && !caught.is_null() {
        if let Ok(Some(text)) = ctx.json_stringify(caught.clone()) {
            detail = text.to_string().unwrap_or_default();
        }
    }
    detail.trim().chars().take(280).collect()
}

fn js_error_detail(ctx: &Ctx<'_>, err: &rquickjs::Error) -> String {
    let caught: JsValue = ctx.catch();
    let mut detail = js_exception_from_value(ctx, &caught);
    if detail.is_empty() {
        detail = err.to_string();
    }
    detail
}

fn outcome_from_js<'js>(
    ctx: &Ctx<'js>,
    value: &JsValue<'js>,
    host: &HostState,
    interrupted: &AtomicBool,
    timeout_ms: u64,
) -> RunOutcome {
    if interrupted.load(Ordering::SeqCst) {
        return fail(format!("执行超时（{timeout_ms} ms），已终止"));
    }
    let mut outcome = RunOutcome {
        ok: true,
        ..Default::default()
    };
    if value.is_undefined() || value.is_null() {
        // 只靠宿主调用产生效果
    } else if let Some(text) = value.as_string() {
        outcome.result = text.to_string().ok();
    } else if let Some(int) = value.as_int() {
        outcome.result = Some(int.to_string());
    } else if let Some(float) = value.as_float() {
        outcome.result = Some(if float.fract() == 0.0 {
            format!("{}", float as i64)
        } else {
            float.to_string()
        });
    } else if let Some(obj) = value.as_object() {
        let get = |key: &str| -> Option<JsValue<'_>> { obj.get::<_, JsValue>(key).ok() };
        if let Some(ok_value) = get("ok") {
            if let Some(flag) = ok_value.as_bool() {
                outcome.ok = flag;
            }
        }
        if let Some(result) = get("result") {
            outcome.result = js_value_to_text(ctx, &result);
        }
        if let Some(message) = get("message").or_else(|| get("notify")) {
            if let Some(text) = message.as_string().and_then(|s| s.to_string().ok()) {
                outcome.message = text.trim().chars().take(300).collect();
            }
        }
        if let Some(clipboard) = get("clipboard") {
            if let Some(text) = clipboard.as_string().and_then(|s| s.to_string().ok()) {
                if !text.is_empty() {
                    outcome.clipboard = Some(text);
                }
            }
        }
        if !outcome.ok {
            let error = get("error")
                .and_then(|v| v.as_string().and_then(|s| s.to_string().ok()))
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| {
                    if outcome.message.is_empty() {
                        "脚本返回 ok: false".to_string()
                    } else {
                        outcome.message.clone()
                    }
                });
            outcome.message = error.trim().chars().take(300).collect();
        }
    } else if value.is_bool() {
        outcome.result = value.as_bool().map(|flag| flag.to_string());
    }
    if outcome.ok {
        // 卡片文档：脚本调了 showUI / showText / showImage
        if let Ok(mut guard) = host.ui.lock() {
            outcome.ui = guard.take();
        }
        if outcome.message.is_empty() {
            if let Ok(notes) = host.notes.lock() {
                if let Some(last) = notes.last() {
                    outcome.message = last.trim().chars().take(300).collect();
                }
            }
        }
    }
    if !outcome.ok {
        outcome.message = outcome.message.trim().chars().take(300).collect();
        outcome.clipboard = None;
        outcome.result = None;
        outcome.ui = None;
    }
    outcome.after = AfterMode::Auto;
    outcome
}

/// 跑一个 `runtime: "js"` 的脚本扩展（阻塞，调用方在后台线程）。
pub fn run_js(ext: &Extension, context: &serde_json::Value, timeout_ms: u64) -> RunOutcome {
    run_js_with_sink(ext, context, timeout_ms, None)
}

/// 同 [`run_js`]，并在运行期间把 `showUI` / `patchUI` / `toast` 实时推给 `sink`。
pub fn run_js_with_sink(
    ext: &Extension,
    context: &serde_json::Value,
    timeout_ms: u64,
    sink: Option<UiSink>,
) -> RunOutcome {
    let Some(script) = &ext.manifest.script else {
        return fail("这不是脚本扩展");
    };
    let code = if !script.code.trim().is_empty() {
        script.code.clone()
    } else if !script.main.trim().is_empty() {
        let rel = script.main.trim().replace('\\', "/");
        let rel = rel.trim_start_matches("./");
        if rel.split('/').any(|part| part == "..") || rel.starts_with('/') {
            return fail("script.main 路径不合法");
        }
        let path = ext.dir.join(rel);
        match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => return fail(format!("读取 {} 失败：{err}", path.display())),
        }
    } else {
        String::new()
    };
    if code.trim().is_empty() {
        return fail("JS 代码为空（script.code 或 script.main 得有一个）");
    }

    let host = Arc::new(HostState {
        ext_id: ext.id().to_string(),
        ext_dir: ext.dir.clone(),
        data_dir: crate::extensions::data_dir_of(ext.id()),
        permissions: ext.manifest.permissions.clone(),
        notes: Mutex::new(Vec::new()),
        ui: Mutex::new(None),
        ui_sink: sink,
    });

    let interrupted = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let deadline_ms = Arc::new(AtomicU64::new(timeout_ms));
    let pending_dialogs = Arc::new(AtomicUsize::new(0));
    let (async_tx, async_rx) = mpsc::channel::<AsyncHostResult>();
    let bridge = Arc::new(AsyncBridge {
        tx: async_tx,
        next_id: AtomicU64::new(1),
        pending: AtomicUsize::new(0),
        pending_dialogs: pending_dialogs.clone(),
        cancel: AtomicBool::new(false),
        deadline_ms: deadline_ms.clone(),
        started,
        timeout_ms,
    });
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    {
        let interrupted = interrupted.clone();
        let done = done.clone();
        let deadline_ms = deadline_ms.clone();
        let pending_dialogs = pending_dialogs.clone();
        std::thread::spawn(move || loop {
            match stop_rx.recv_timeout(Duration::from_millis(25)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if done.load(Ordering::SeqCst) {
                break;
            }
            // 等待文件对话框期间暂停超时
            if pending_dialogs.load(Ordering::Acquire) == 0 {
                let elapsed = started.elapsed().as_millis() as u64;
                if elapsed > deadline_ms.load(Ordering::SeqCst) {
                    interrupted.store(true, Ordering::SeqCst);
                    break;
                }
            }
        });
    }

    // 给 JS 的上下文：input 结构对齐 MioClip / PopClip 的习惯（text / fullText / files / kind）
    let full_text = context
        .get("selection_full")
        .and_then(|v| v.as_str())
        .or_else(|| context.get("selection").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let selected_text = context
        .get("selection")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let files: Vec<String> = context
        .get("files")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let input = serde_json::json!({
        "text": selected_text,
        "matched": selected_text,
        "fullText": full_text,
        "clipboard": context.get("clipboard").and_then(|v| v.as_str()).unwrap_or(""),
        "files": files,
        "kind": if !selected_text.is_empty() { "text" } else if !files.is_empty() { "files" } else { "" },
    });
    let mut js_context = context.clone();
    if let Some(obj) = js_context.as_object_mut() {
        obj.insert("input".into(), input);
        obj.insert(
            "paths".into(),
            serde_json::json!({
                "data_dir": crate::extensions::data_dir_of(ext.id()).display().to_string(),
                "ext_dir": ext.dir.display().to_string(),
            }),
        );
    }
    let context_json = js_context.to_string();

    let outcome = (|| -> RunOutcome {
        let runtime = match Runtime::new() {
            Ok(runtime) => runtime,
            Err(err) => return fail(format!("JS 引擎初始化失败：{err}")),
        };
        runtime.set_memory_limit(MAX_JS_MEMORY);
        runtime.set_max_stack_size(MAX_JS_STACK);
        {
            let flag = interrupted.clone();
            runtime.set_interrupt_handler(Some(Box::new(move || flag.load(Ordering::SeqCst))));
        }
        let js_ctx = match Context::full(&runtime) {
            Ok(ctx) => ctx,
            Err(err) => return fail(format!("JS 上下文创建失败：{err}")),
        };
        js_ctx.with(|ctx| -> RunOutcome {
            // 同步宿主函数
            let host_fn = match Function::new(ctx.clone(), {
                let host = host.clone();
                let bridge = bridge.clone();
                move |op: String, payload: String| -> String {
                    let parsed: serde_json::Value =
                        serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null);
                    let is_dialog = is_dialog_op(&op);
                    if is_dialog {
                        bridge.pending_dialogs.fetch_add(1, Ordering::SeqCst);
                    }
                    let now = bridge.started.elapsed().as_millis() as u64;
                    bridge.deadline_ms.fetch_max(
                        now.saturating_add(op_budget_ms(&op, &parsed, bridge.timeout_ms)),
                        Ordering::SeqCst,
                    );
                    let result = host_call(&host, &op, &payload);
                    if is_dialog {
                        let now = bridge.started.elapsed().as_millis() as u64;
                        bridge.deadline_ms.fetch_max(
                            now.saturating_add(bridge.timeout_ms),
                            Ordering::SeqCst,
                        );
                        bridge.pending_dialogs.fetch_sub(1, Ordering::SeqCst);
                    }
                    match result {
                        Ok(value) => serde_json::json!({ "ok": true, "value": value }).to_string(),
                        Err(err) => serde_json::json!({ "ok": false, "error": err }).to_string(),
                    }
                }
            }) {
                Ok(func) => func,
                Err(err) => return fail(format!("注册宿主函数失败：{err}")),
            };
            if let Err(err) = ctx.globals().set("__runany_host", host_fn) {
                return fail(format!("注册宿主函数失败：{err}"));
            }
            // 异步宿主函数：启动工作线程并返回任务 id
            let async_fn = match Function::new(ctx.clone(), {
                let host = host.clone();
                let bridge = bridge.clone();
                move |op: String, payload: String| -> f64 {
                    start_async_host(host.clone(), bridge.clone(), op, payload)
                }
            }) {
                Ok(func) => func,
                Err(err) => return fail(format!("注册异步宿主函数失败：{err}")),
            };
            if let Err(err) = ctx.globals().set("__runany_host_async", async_fn) {
                return fail(format!("注册异步宿主函数失败：{err}"));
            }
            if let Err(err) = ctx.globals().set("__RUNANY_CONTEXT_JSON__", context_json.clone()) {
                return fail(format!("注入上下文失败：{err}"));
            }
            if let Err(err) = ctx.eval::<(), _>(BOOTSTRAP_JS) {
                return fail(format!("JS 初始化失败：{err}"));
            }

            // 脚本包在 async IIFE 里：老脚本里的同步 return 不变，新脚本可以用 await
            let wrapped = format!("(async function(){{\n\"use strict\";\n{code}\n}})()");
            let value = match ctx.eval::<JsValue, _>(wrapped) {
                Ok(value) => value,
                Err(err) => {
                    if interrupted.load(Ordering::SeqCst) {
                        return fail(format!("执行超时（{timeout_ms} ms），已终止"));
                    }
                    let detail = js_error_detail(&ctx, &err);
                    return fail(format!("JS 执行出错：{detail}"));
                }
            };

            let final_value: JsValue = if let Some(promise) = value.as_promise() {
                let resolve_fn: Option<Function> = ctx.globals().get("__runany_resolve_task").ok();
                // 每次 await 的异步操作完成后重新给一份 timeout_ms；整次运行上限 180 秒
                let max_total_ms = timeout_ms
                    .saturating_mul(10)
                    .clamp(60_000, MAX_TOTAL_ASYNC_MS);
                let mut dialog_wait_started: Option<Instant> = None;
                let mut dialog_paused_ms: u64 = 0;
                let resolved = loop {
                    // 驱动 QuickJS 微任务队列（Promise 回调 / await 续体）
                    if let Err(job_err) = ctx.drain_jobs() {
                        if interrupted.load(Ordering::SeqCst) {
                            return fail(format!("执行超时（{timeout_ms} ms），已终止"));
                        }
                        let detail = match job_err.into_value(&ctx) {
                            Ok(value) => {
                                let text = js_exception_from_value(&ctx, &value);
                                if text.is_empty() {
                                    value.type_of().to_string()
                                } else {
                                    text
                                }
                            }
                            Err(_) => format!("{job_err}"),
                        };
                        return fail(format!("JS 执行出错：{detail}"));
                    }
                    match promise.result::<JsValue>() {
                        Some(Ok(value)) => break value,
                        Some(Err(err)) => {
                            if interrupted.load(Ordering::SeqCst) {
                                return fail(format!("执行超时（{timeout_ms} ms），已终止"));
                            }
                            let detail = js_error_detail(&ctx, &err);
                            return fail(format!("JS 执行出错：{detail}"));
                        }
                        None => {}
                    }
                    if interrupted.load(Ordering::SeqCst) {
                        bridge.cancel.store(true, Ordering::SeqCst);
                        return fail(format!("执行超时（{timeout_ms} ms），已终止"));
                    }
                    let now_ms = started.elapsed().as_millis() as u64;
                    let waiting_dialog = pending_dialogs.load(Ordering::Acquire) > 0;
                    if waiting_dialog {
                        let wait_start = *dialog_wait_started.get_or_insert_with(Instant::now);
                        if wait_start.elapsed().as_millis() as u64 >= MAX_DIALOG_WAIT_MS {
                            bridge.cancel.store(true, Ordering::SeqCst);
                            return fail("等待文件对话框超时（30 分钟），已终止");
                        }
                    } else {
                        if let Some(wait_start) = dialog_wait_started.take() {
                            dialog_paused_ms = dialog_paused_ms
                                .saturating_add(wait_start.elapsed().as_millis() as u64);
                            let deadline = now_ms.saturating_add(timeout_ms);
                            deadline_ms.fetch_max(deadline, Ordering::SeqCst);
                        }
                        let deadline = deadline_ms.load(Ordering::SeqCst);
                        let total_deadline = max_total_ms.saturating_add(dialog_paused_ms);
                        if now_ms > deadline || now_ms > total_deadline {
                            bridge.cancel.store(true, Ordering::SeqCst);
                            return fail(format!("执行超时（{timeout_ms} ms），已终止"));
                        }
                    }
                    if bridge.pending.load(Ordering::SeqCst) == 0 {
                        bridge.cancel.store(true, Ordering::SeqCst);
                        return fail("JS 异步操作未完成：await 的 Promise 一直没有结果");
                    }
                    match async_rx.recv_timeout(ASYNC_POLL) {
                        Ok(task) => {
                            // 先续期再减计数，避免 watchdog 在两者之间抢到超时
                            if task.is_dialog {
                                let now = started.elapsed().as_millis() as u64;
                                deadline_ms.fetch_max(
                                    now.saturating_add(timeout_ms),
                                    Ordering::SeqCst,
                                );
                                pending_dialogs.fetch_sub(1, Ordering::SeqCst);
                            } else {
                                let now = started.elapsed().as_millis() as u64;
                                deadline_ms.fetch_max(
                                    now.saturating_add(timeout_ms),
                                    Ordering::SeqCst,
                                );
                            }
                            bridge.pending.fetch_sub(1, Ordering::SeqCst);
                            if let Some(resolve_fn) = &resolve_fn {
                                if let Err(err) =
                                    resolve_fn.call::<_, JsValue>((task.id as f64, task.payload))
                                {
                                    let detail = js_error_detail(&ctx, &err);
                                    return fail(format!("JS 执行出错：{detail}"));
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            bridge.cancel.store(true, Ordering::SeqCst);
                            return fail("JS 异步任务通道已断开");
                        }
                    }
                };
                bridge.cancel.store(true, Ordering::SeqCst);
                resolved
            } else {
                value.clone()
            };
            outcome_from_js(&ctx, &final_value, &host, &interrupted, timeout_ms)
        })
    })();

    let _ = stop_tx.send(());
    done.store(true, Ordering::SeqCst);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::Manifest;

    fn ext(code: &str, permissions: &[&str]) -> Extension {
        // 用代码的哈希当扩展 id：每个用例的数据目录互不干扰（测试是并行跑的）
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in code.bytes() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let manifest = Manifest {
            id: format!("test.js.{hash:016x}"),
            name: "JS 测试".into(),
            version: "1.0.0".into(),
            api: crate::extensions::API_VERSION,
            permissions: permissions.iter().map(|item| item.to_string()).collect(),
            script: Some(crate::extensions::ScriptSpec {
                runtime: "js".into(),
                code: code.to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        Extension {
            dir: std::env::temp_dir().join("runany-js-test-ext"),
            dir_name: "test-js".into(),
            manifest,
            enabled: true,
            consented: Vec::new(),
            source: String::new(),
            error: None,
            icon_path: None,
        }
    }

    fn ctx_json(text: &str, selection: &str) -> serde_json::Value {
        serde_json::json!({
            "params": {"suffix": "!"},
            "options": {"greeting": "你好"},
            "selection": selection,
            "selection_full": selection,
            "clipboard": "",
        })
    }

    #[test]
    fn js_returns_string_and_reads_context() {
        let e = ext("return runany.options.greeting + '，' + runany.input.text + runany.params.suffix;", &[]);
        let outcome = run_js(&e, &ctx_json("", "世界"), 3000);
        assert!(outcome.ok, "{}", outcome.message);
        assert_eq!(outcome.result.as_deref(), Some("你好，世界!"));
    }

    #[test]
    fn js_can_return_object_result_and_storage_roundtrip() {
        let e = ext(
            r#"
            const n = Number(runany.storage.get("count", "0")) + 1;
            runany.storage.set("count", String(n));
            return { ok: true, message: "ok", result: "第 " + n + " 次" };
            "#,
            &[],
        );
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of(e.id()));
        let first = run_js(&e, &ctx_json("", ""), 3000);
        assert!(first.ok, "{}", first.message);
        assert_eq!(first.message, "ok");
        assert!(first.result.unwrap_or_default().starts_with("第 "));
        let second = run_js(&e, &ctx_json("", ""), 3000);
        assert!(second.ok, "{}", second.message);
        assert!(second.result.unwrap_or_default().contains("2"));
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of(e.id()));
    }

    #[test]
    fn js_throw_and_permission_and_timeout() {
        let e = ext("throw new Error('坏掉了');", &[]);
        let out = run_js(&e, &ctx_json("", "x"), 3000);
        assert!(!out.ok);
        assert!(out.message.contains("坏掉了"), "{}", out.message);

        // 没声明 network → fetch 被拦（异步 API 返回的 Promise 会 reject，需要 await 才能把错误抛出来）
        let e = ext("await runany.fetch('https://example.com');", &[]);
        let out = run_js(&e, &ctx_json("", "x"), 3000);
        assert!(!out.ok);
        assert!(out.message.contains("network"), "{}", out.message);

        // 死循环 → 中断（超时）
        let e = ext("while (true) {}", &[]);
        let started = Instant::now();
        let out = run_js(&e, &ctx_json("", "x"), 300);
        assert!(!out.ok);
        assert!(out.message.contains("超时"), "{}", out.message);
        assert!(started.elapsed().as_secs() < 5, "超时后应及时返回");
    }

    #[test]
    fn js_async_await_sleep_promise_all_and_errors() {
        // 1) 全局 sleep 与 runany.sleepAsync 都是 Promise，可以被 await
        let e = ext(
            r#"
            const t0 = Date.now();
            await sleep(60);
            return (Date.now() - t0 >= 45) ? "slept" : "too-fast";
            "#,
            &[],
        );
        let out = run_js(&e, &ctx_json("", "x"), 2000);
        assert!(out.ok, "{}", out.message);
        assert_eq!(out.result.as_deref(), Some("slept"));

        // 2) Promise.all 并发等待：3 个 120ms 应该约 120ms 完成，而不是 360ms
        let e = ext(
            r#"
            const t0 = Date.now();
            await Promise.all([runany.sleepAsync(120), runany.wait(120), sleep(120)]);
            const dt = Date.now() - t0;
            return dt < 320 ? "parallel" : ("serial:" + dt);
            "#,
            &[],
        );
        let out = run_js(&e, &ctx_json("", "x"), 2000);
        assert!(out.ok, "{}", out.message);
        assert_eq!(out.result.as_deref(), Some("parallel"));

        // 3) 被 catch 的 reject 能正常走 catch
        let e = ext(
            r#"
            try {
              await Promise.reject(new Error("boom"));
              return "no-error";
            } catch (e) {
              return "caught:" + e.message;
            }
            "#,
            &[],
        );
        let out = run_js(&e, &ctx_json("", "x"), 2000);
        assert!(out.ok, "{}", out.message);
        assert_eq!(out.result.as_deref(), Some("caught:boom"));

        // 4) 未 catch 的 reject 会作为脚本错误返回
        let e = ext("await Promise.reject(new Error('async-bad'));", &[]);
        let out = run_js(&e, &ctx_json("", "x"), 2000);
        assert!(!out.ok);
        assert!(out.message.contains("async-bad"), "{}", out.message);

        // 5) await 一个永远不会 resolve 的 Promise：没有挂起的宿主任务时应立即报错
        let e = ext("await new Promise(function () {});", &[]);
        let started = Instant::now();
        let out = run_js(&e, &ctx_json("", "x"), 1500);
        assert!(!out.ok);
        assert!(out.message.contains("异步操作未完成"), "{}", out.message);
        assert!(started.elapsed().as_millis() < 600, "应快速失败");

        // 6) 单个异步任务比脚本 timeout_ms 更长也不应被误杀（任务期间按任务预算续期）
        let e = ext(
            r#"
            const t0 = Date.now();
            await sleep(500);
            return (Date.now() - t0 >= 450) ? "long-ok" : "too-fast";
            "#,
            &[],
        );
        let out = run_js(&e, &ctx_json("", "x"), 300);
        assert!(out.ok, "{}", out.message);
        assert_eq!(out.result.as_deref(), Some("long-ok"));
    }

    #[test]
    fn js_can_read_params_and_narrowed_input() {
        let e = ext("return runany.context.input.text + '|' + runany.params.suffix;", &[]);
        let out = run_js(&e, &ctx_json("", "abc"), 3000);
        assert!(out.ok);
        assert_eq!(out.result.as_deref(), Some("abc|!"));
    }

    #[test]
    fn js_new_offline_apis_work() {
        let e = ext(
            r#"
            const parts = [
              runany.crypto.md5("abc"),
              runany.crypto.sha1("abc"),
              runany.crypto.sha256("abc").slice(0, 8),
              runany.crypto.sha512("abc").slice(0, 8),
              runany.crypto.hmac("sha256", "key", "The quick brown fox jumps over the lazy dog").slice(0, 8),
              runany.base64.encode("你好"),
              runany.base64.decode("5L2g5aW9"),
              btoa("hi"),
              atob("aGk="),
              encodeURIComponent("你好 world"),
              decodeURIComponent("%E4%BD%A0%E5%A5%BD"),
              runany.text.pinyinInitial("你好"),
              runany.platform,
              runany.machine.arch,
              String(runany.crypto.uuid().length),
              String(runany.crypto.randomBytes(4, "hex").length),
              String(runany.which("cmd") != null),
              String(runany.screen.size().width > 0),
            ];
            return parts.join("|");
            "#,
            &[],
        );
        let out = run_js(&e, &ctx_json("", ""), 4000);
        assert!(out.ok, "{}", out.message);
        let text = out.result.unwrap_or_default();
        let parts: Vec<&str> = text.split('|').collect();
        assert_eq!(parts[0], "900150983cd24fb0d6963f7d28e17f72", "{text}");
        assert_eq!(parts[1], "a9993e364706816aba3e25717850c26c9cd0d89d", "{text}");
        assert_eq!(parts[2], "ba7816bf", "{text}");
        assert_eq!(parts[3], "ddaf35a1", "{text}");
        assert_eq!(parts[4], "f7bc83f4", "{text}");
        assert_eq!(parts[5], "5L2g5aW9", "{text}");
        assert_eq!(parts[6], "你好", "{text}");
        assert_eq!(parts[7], "aGk=", "{text}");
        assert_eq!(parts[8], "hi", "{text}");
        assert_eq!(parts[9], "%E4%BD%A0%E5%A5%BD%20world", "{text}");
        assert_eq!(parts[10], "你好", "{text}");
        assert_eq!(parts[11], "NH", "{text}");
        assert_eq!(parts[12], "windows", "{text}");
        assert_eq!(parts[14], "36", "{text}");
        assert_eq!(parts[15], "8", "{text}");
        assert_eq!(parts[16], "true", "{text}");
        assert_eq!(parts[17], "true", "{text}");
    }

    #[test]
    fn js_new_permissions_are_checked() {
        // 没有 dialog 权限 → 不允许弹文件对话框
        let e = ext("await runany.dialog.openFile({});", &[]);
        let out = run_js(&e, &ctx_json("", ""), 3000);
        assert!(!out.ok);
        assert!(out.message.contains("dialog"), "{}", out.message);

        // 没有 audio 权限
        let e = ext("runany.audio.beep('ok');", &[]);
        let out = run_js(&e, &ctx_json("", ""), 3000);
        assert!(!out.ok);
        assert!(out.message.contains("audio"), "{}", out.message);

        // 没有 system 权限 → env 被拦
        let e = ext("runany.env('PATH');", &[]);
        let out = run_js(&e, &ctx_json("", ""), 3000);
        assert!(!out.ok);
        assert!(out.message.contains("system"), "{}", out.message);

        // 有 system 权限 → env 可用
        let e = ext("return runany.env('RUNANY_TEST_NOPE', 'fallback');", &["system"]);
        let out = run_js(&e, &ctx_json("", ""), 3000);
        assert!(out.ok, "{}", out.message);
        assert_eq!(out.result.as_deref(), Some("fallback"));
    }

    #[test]
    fn js_show_ui_returns_document() {
        let e = ext(
            r#"
            runany.showUI({
              title: "测试卡片",
              icon: "🧪",
              blocks: [
                { type: "heading", text: "标题" },
                { type: "input", id: "q", value: "hi", placeholder: "输入" }
              ],
              actions: { ok: { kind: "close" } }
            });
            "#,
            &[],
        );
        let out = run_js(&e, &ctx_json("", ""), 3000);
        assert!(out.ok, "{}", out.message);
        let ui = out.ui.expect("应该有 UI 文档");
        assert_eq!(ui["title"], "测试卡片");
        assert_eq!(ui["blocks"][1]["id"], "q");

        // showText 也走同一套
        let e = ext("runany.showText('**你好**', { title: 'T' });", &[]);
        let out = run_js(&e, &ctx_json("", ""), 3000);
        assert!(out.ok, "{}", out.message);
        let ui = out.ui.expect("showText 应产生 UI 文档");
        assert_eq!(ui["title"], "T");
        let markdown = ui["blocks"].as_array().unwrap().iter().find(|b| b["type"] == "markdown").unwrap().clone();
        assert_eq!(markdown["text"], "**你好**");
    }

    #[test]
    fn js_ui_event_is_passed_to_script() {
        let mut ctx = ctx_json("", "");
        ctx["ui_event"] = serde_json::json!({"action": "go", "values": {"q": "42"}});
        let e = ext("return runany.ui.event.action + ':' + runany.ui.event.values.q;", &[]);
        let out = run_js(&e, &ctx, 3000);
        assert!(out.ok, "{}", out.message);
        assert_eq!(out.result.as_deref(), Some("go:42"));
    }

    #[test]
    fn js_fs_and_archive_roundtrip() {
        let e = ext(
            r#"
            const dir = runany.dataDir;
            const a = dir + "/a.txt";
            const b = dir + "/sub/b.txt";
            runany.fs.writeText(a, "hello");
            runany.fs.appendText(a, " world");
            runany.fs.mkdir(dir + "/sub");
            runany.fs.writeBase64(b, runany.base64.encode("二进制内容"));
            const stat = runany.fs.stat(a);
            const list = runany.fs.readDir(dir);
            const zip = dir + "/pack.zip";
            runany.archive.zip(zip, [{ name: "a.txt", path: a }, { name: "sub/b.txt", path: b }]);
            const entries = runany.archive.list(zip);
            const out = runany.archive.unzip(zip, dir + "/unzipped");
            const back = runany.fs.readText(dir + "/unzipped/sub/b.txt");
            const removed = runany.fs.remove(zip);
            return [runany.fs.readText(a), String(stat.size), String(list.length), String(entries.length), String(out.count), back, String(removed), String(runany.fs.exists(zip))].join("|");
            "#,
            &["files"],
        );
        let out = run_js(&e, &ctx_json("", ""), 5000);
        assert!(out.ok, "{}", out.message);
        assert_eq!(
            out.result.as_deref(),
            Some("hello world|11|2|2|2|二进制内容|true|false")
        );
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of(e.id()));
    }

    #[test]
    fn js_examples_in_repo_run() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("extensions/examples");
        let load = |name: &str| -> Extension {
            let dir = examples.join(name);
            let text = std::fs::read_to_string(dir.join("manifest.json")).unwrap();
            let manifest: Manifest = serde_json::from_str(&text).unwrap();
            Extension {
                dir,
                dir_name: name.to_string(),
                manifest,
                enabled: true,
                consented: Vec::new(),
                source: String::new(),
                error: None,
                icon_path: None,
            }
        };
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of("runany.text-stats"));
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of("runany.text-case"));

        // 1) 文字统计：首次运行直接出卡片
        let stats = load("runany.text-stats");
        let out = run_js(&stats, &ctx_json("", "Hello 世界\n第二行 123"), 3000);
        assert!(out.ok, "{}", out.message);
        let ui = out.ui.expect("text-stats 应该返回 UI 文档");
        assert_eq!(ui["title"], "文字统计");
        assert!(ui["blocks"].to_string().contains("英文单词"));

        // 2) 大小写转换：首次是选择面板，事件回传后变成结果卡片
        let case = load("runany.text-case");
        let out = run_js(&case, &ctx_json("", "hello world"), 3000);
        assert!(out.ok, "{}", out.message);
        let ui = out.ui.expect("text-case 首次应返回选择面板");
        assert!(ui["blocks"].to_string().contains("\"mode\""));
        let mut ctx = ctx_json("", "hello world");
        ctx["ui_event"] = serde_json::json!({"action": "convert", "values": {"mode": "upper", "trim": "false"}});
        let out = run_js(&case, &ctx, 3000);
        assert!(out.ok, "{}", out.message);
        let ui = out.ui.expect("text-case 点了转换应返回结果卡片");
        assert_eq!(ui["title"], "转换结果");
        let blocks = ui["blocks"].to_string();
        assert!(blocks.contains("HELLO WORLD"), "{blocks}");

        // 3) 文字统计的代码块 / kv / 按钮原生动作都在文档里
        let out = run_js(&stats, &ctx_json("", "abc def"), 3000);
        let ui = out.ui.unwrap();
        assert!(ui["actions"]["copy"]["kind"] == "copy");
        assert!(ui["blocks"].to_string().contains("\"kv\""));

        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of("runany.text-stats"));
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of("runany.text-case"));
    }

    #[test]
    fn js_storage_ttl_expires() {
        let e = ext(
            r#"
            runany.storage.set("temp", "yes", 30);
            runany.sleep(60);
            return runany.storage.get("temp", "gone");
            "#,
            &[],
        );
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of(e.id()));
        let out = run_js(&e, &ctx_json("", ""), 3000);
        assert!(out.ok, "{}", out.message);
        assert_eq!(out.result.as_deref(), Some("gone"));
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of(e.id()));
    }
}