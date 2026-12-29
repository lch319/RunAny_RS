//! 扩展中心的内嵌 JS 运行时（QuickJS / rquickjs）。
//!
//! 目标：写文本处理 / 调接口这类扩展不需要用户机器上装 Python / Node，
//! 也方便 AI 直接生成一段 JS 就跑。同步执行（不支持 await；`runany.fetch` 是阻塞的），
//! 宿主能力全部经过 `runany` 对象并且按 manifest 的 `permissions` 做检查：
//!
//! - `runany.input`   `{ text, fullText, clipboard, kind, files }`（`text` 已按 `requires` / `regex` 收窄）
//! - `runany.params`  菜单项上填的参数；`runany.options` 扩展级选项
//! - `runany.copy / paste / readClipboard`（需要 `clipboard`）
//! - `runany.fetch(url, {method, headers, body, timeout})`（需要 `network`）
//! - `runany.run(cmd, args, opts)`（需要 `shell`）；`runany.spawn(cmd, args)`（需要 `run`）
//! - `runany.fs.readText / writeText / exists`（需要 `files`）
//! - `runany.storage.get / set / remove / keys / clear`（每个扩展自己的 data 目录）
//! - `runany.openUrl / openPath / notify / log / sleep`
//!
//! 脚本的最后返回值：
//! - 字符串 / 数字 → 当作 `result`（按 manifest 的 `after` 管道处理：复制 / 粘贴 / 提示 / 预览）
//! - 对象 → `{ ok, result, message, clipboard, error }`（与外部脚本 stdout 的 JSON 同款字段）
//! - undefined / null → 只靠宿主调用（`runany.copy(...)` / `notify(...)`）产生效果

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Function, Runtime, Value as JsValue};

use crate::extensions::{AfterMode, Extension, RunOutcome};

const MAX_JS_MEMORY: usize = 64 * 1024 * 1024;
const MAX_JS_STACK: usize = 1024 * 1024;
const MAX_FETCH_BYTES: usize = 2 * 1024 * 1024;
const MAX_FS_READ: u64 = 4 * 1024 * 1024;

struct HostState {
    ext_id: String,
    ext_dir: PathBuf,
    data_dir: PathBuf,
    permissions: Vec<String>,
    notes: Mutex<Vec<String>>,
}

impl HostState {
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

    fn read_storage(&self) -> BTreeMap<String, String> {
        std::fs::read(self.storage_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write_storage(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        let _ = std::fs::create_dir_all(&self.data_dir);
        let text = serde_json::to_string_pretty(map).map_err(|err| err.to_string())?;
        std::fs::write(self.storage_path(), text).map_err(|err| format!("写存储失败：{err}"))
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

fn host_call(host: &HostState, op: &str, payload_json: &str) -> Result<serde_json::Value, String> {
    let payload: serde_json::Value =
        serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
    match op {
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
            let reveal = payload.get("reveal").and_then(|v| v.as_bool()).unwrap_or(false);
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
        "notify" => {
            let message = str_arg(&payload, "message").trim().to_string();
            if !message.is_empty() {
                if let Ok(mut notes) = host.notes.lock() {
                    notes.push(message);
                }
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
        "run" => {
            host.require("shell", "runany.run")?;
            let cmd = str_arg(&payload, "cmd").to_string();
            if cmd.trim().is_empty() {
                return Err("runany.run 需要命令".into());
            }
            let args: Vec<String> = payload
                .get("args")
                .and_then(|v| v.as_array())
                .map(|list| {
                    list.iter()
                        .map(|item| match item {
                            serde_json::Value::String(text) => text.clone(),
                            other => other.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let stdin = payload
                .get("stdin")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let timeout = payload
                .get("timeout")
                .and_then(|v| v.as_f64())
                .map(|v| v.clamp(500.0, 30_000.0) as u64)
                .unwrap_or(10_000);
            let (code, stdout, stderr) = run_command(&cmd, &args, stdin.as_deref(), timeout)?;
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
            let args: Vec<String> = payload
                .get("args")
                .and_then(|v| v.as_array())
                .map(|list| {
                    list.iter()
                        .map(|item| match item {
                            serde_json::Value::String(text) => text.clone(),
                            other => other.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut command = Command::new(&cmd);
            command.args(&args);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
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
            Ok(serde_json::json!({
                "status": status,
                "ok": (200..300).contains(&status),
                "data": String::from_utf8_lossy(&bytes).into_owned(),
                "contentType": content_type,
            }))
        }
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
            map.insert(key, value);
            host.write_storage(&map)?;
            Ok(serde_json::Value::Null)
        }
        "storageRemove" => {
            let key = str_arg(&payload, "key");
            let mut map = host.read_storage();
            map.remove(key);
            host.write_storage(&map)?;
            Ok(serde_json::Value::Null)
        }
        "storageKeys" => {
            let keys: Vec<String> = host.read_storage().keys().cloned().collect();
            Ok(serde_json::json!(keys))
        }
        "storageClear" => {
            host.write_storage(&BTreeMap::new())?;
            Ok(serde_json::Value::Null)
        }
        other => Err(format!("未知的宿主调用：{other}")),
    }
}

/// 同步跑一条命令（有超时、隐藏窗口、截断输出）。
fn run_command(
    cmd: &str,
    args: &[String],
    stdin: Option<&str>,
    timeout_ms: u64,
) -> Result<(i32, String, String), String> {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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
    drop(rx);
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
  const runany = {
    input: ctx.input || {},
    params: ctx.params || {},
    options: ctx.options || {},
    context: ctx,
    copy: function (t) { host("copy", { text: String(t) }); return true; },
    paste: function (t) { host("paste", { text: String(t == null ? "" : t) }); return true; },
    readClipboard: function () { const v = host("readClipboard", null); return v == null ? "" : String(v); },
    openUrl: function (u) { host("openUrl", { url: String(u) }); },
    openPath: function (p, o) { host("openPath", { path: String(p), reveal: !!(o && o.reveal) }); },
    notify: function (m) { host("notify", { message: String(m) }); },
    log: function () { host("log", { message: Array.prototype.map.call(arguments, String).join(" ") }); },
    sleep: function (ms) { host("sleep", { ms: Number(ms) || 0 }); },
    run: function (cmd, args, opts) {
      const o = opts || {};
      return host("run", {
        cmd: String(cmd),
        args: (args || []).map(String),
        stdin: o.stdin == null ? null : String(o.stdin),
        timeout: o.timeout
      });
    },
    spawn: function (cmd, args) {
      return host("spawn", { cmd: String(cmd), args: (args || []).map(String) });
    },
    fetch: function (url, opts) {
      const o = opts || {};
      const r = host("fetch", {
        url: String(url),
        method: o.method || "GET",
        headers: o.headers || {},
        body: o.body == null ? null : String(o.body),
        timeout: o.timeout
      });
      return {
        status: r.status,
        ok: !!r.ok,
        data: r.data || "",
        contentType: r.contentType || "",
        text: function () { return r.data || ""; },
        json: function () { return JSON.parse(r.data || "null"); }
      };
    },
    fs: {
      exists: function (p) { return !!host("fsExists", { path: String(p) }); },
      readText: function (p) { const v = host("fsRead", { path: String(p) }); return v == null ? "" : String(v); },
      writeText: function (p, t) { host("fsWrite", { path: String(p), text: String(t) }); return true; }
    },
    storage: {
      get: function (k, d) { const v = host("storageGet", { key: String(k) }); return v == null ? d : String(v); },
      set: function (k, v) { host("storageSet", { key: String(k), value: String(v) }); return true; },
      remove: function (k) { host("storageRemove", { key: String(k) }); },
      keys: function () { return host("storageKeys", null) || []; },
      clear: function () { host("storageClear", null); }
    },
    dataDir: (ctx.paths && ctx.paths.data_dir) || ctx.data_dir || "",
    cacheDir: ((ctx.paths && ctx.paths.data_dir) || ctx.data_dir || "") + "/cache",
    extDir: ctx.cwd || ""
  };
  globalThis.runany = runany;
  globalThis.popclip = runany;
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
    if outcome.ok && outcome.message.is_empty() {
        if let Ok(notes) = host.notes.lock() {
            if let Some(last) = notes.last() {
                outcome.message = last.trim().chars().take(300).collect();
            }
        }
    }
    if !outcome.ok {
        outcome.message = outcome.message.trim().chars().take(300).collect();
        outcome.clipboard = None;
        outcome.result = None;
    }
    outcome.after = AfterMode::Auto;
    outcome
}

/// 跑一个 `runtime: "js"` 的脚本扩展（阻塞，调用方在后台线程）。
pub fn run_js(ext: &Extension, context: &serde_json::Value, timeout_ms: u64) -> RunOutcome {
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
    });

    let interrupted = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    {
        let interrupted = interrupted.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            if stop_rx.recv_timeout(Duration::from_millis(timeout_ms)).is_err()
                && !done.load(Ordering::SeqCst)
            {
                interrupted.store(true, Ordering::SeqCst);
            }
        });
    }

    // 给 JS 的上下文：input 结构对齐 MioClip 的习惯（text / fullText / files / kind）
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
    let input = serde_json::json!({
        "text": selected_text,
        "matched": selected_text,
        "fullText": full_text,
        "clipboard": context.get("clipboard").and_then(|v| v.as_str()).unwrap_or(""),
        "files": context.get("files").cloned().unwrap_or_else(|| serde_json::json!([])),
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
            let host_fn = match Function::new(ctx.clone(), {
                let host = host.clone();
                move |op: String, payload: String| -> String {
                    match host_call(&host, &op, &payload) {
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
            if let Err(err) = ctx.globals().set("__RUNANY_CONTEXT_JSON__", context_json.clone()) {
                return fail(format!("注入上下文失败：{err}"));
            }
            if let Err(err) = ctx.eval::<(), _>(BOOTSTRAP_JS) {
                return fail(format!("JS 初始化失败：{err}"));
            }
            let wrapped = format!("(function(){{\n\"use strict\";\n{code}\n}})()");
            match ctx.eval::<JsValue, _>(wrapped) {
                Ok(value) => outcome_from_js(&ctx, &value, &host, &interrupted, timeout_ms),
                Err(err) => {
                    if interrupted.load(Ordering::SeqCst) {
                        return fail(format!("执行超时（{timeout_ms} ms），已终止"));
                    }
                    let caught: JsValue = ctx.catch();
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
                    }
                    if detail.trim().is_empty() {
                        detail = err.to_string();
                    }
                    fail(format!("JS 执行出错：{}", detail.trim().chars().take(280).collect::<String>()))
                }
            }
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
        let manifest = Manifest {
            id: "test.js".into(),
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
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of("test.js"));
        let first = run_js(&e, &ctx_json("", ""), 3000);
        assert!(first.ok, "{}", first.message);
        assert_eq!(first.message, "ok");
        assert!(first.result.unwrap_or_default().starts_with("第 "));
        let second = run_js(&e, &ctx_json("", ""), 3000);
        assert!(second.result.unwrap_or_default().contains("2"));
        let _ = std::fs::remove_dir_all(crate::extensions::data_dir_of("test.js"));
    }

    #[test]
    fn js_throw_and_permission_and_timeout() {
        let e = ext("throw new Error('坏掉了');", &[]);
        let out = run_js(&e, &ctx_json("", "x"), 3000);
        assert!(!out.ok);
        assert!(out.message.contains("坏掉了"), "{}", out.message);

        // 没声明 network → fetch 被拦
        let e = ext("runany.fetch('https://example.com');", &[]);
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
    fn js_can_read_params_and_narrowed_input() {
        let e = ext("return runany.context.input.text + '|' + runany.params.suffix;", &[]);
        let out = run_js(&e, &ctx_json("", "abc"), 3000);
        assert!(out.ok);
        assert_eq!(out.result.as_deref(), Some("abc|!"));
    }
}
