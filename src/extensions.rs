//! 扩展中心：动作扩展的加载、安装、启用与执行。
//!
//! 一个扩展 = 一个文件夹：`<exe 目录>/extensions/<目录>/manifest.json`（+ 可选 README.md / icon.png / 脚本）。
//!
//! - **无代码扩展**：`manifest.json` 里用 `actions` 组合现有动作（运行程序 / 打开网址 / 发送按键 /
//!   发送文本 / 内置动作），`params` 暴露用户可填的参数，模板里用 `{params.键}` 引用。
//! - **脚本扩展**：`manifest.json` 里写 `script.command`（AHK / PowerShell / Python / Node … 任意解释器）。
//!   调用时上下文 JSON 从 stdin 传入（同时写到临时文件，路径放在环境变量 `RUNANY_EXT_CONTEXT`，
//!   并作为最后一个命令行参数追加），stdout 输出一行 JSON：
//!   `{"ok": true, "message": "提示", "clipboard": "要写进剪贴板的内容"}`。
//!
//! 状态（启用 / 已确认的权限 / 在线索引地址 / 开发者模式）存在 exe 同目录的 `extensions-state.json`，
//! 不混进 `settings.json`。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::settings::ActionStep;
use crate::settings::{ActionKind, BuiltinAction};

/// 当前支持的 manifest API 版本。
pub const API_VERSION: u32 = 1;

/// 默认的在线索引地址（GitHub 仓库里的 `extensions/index.json`）。
pub const DEFAULT_INDEX_URL: &str =
    "https://raw.githubusercontent.com/lch319/RunAny_RS/main/extensions/index.json";

// 内置扩展清单：由 build.rs 扫描 `extensions/builtin/` 生成
include!(concat!(env!("OUT_DIR"), "/builtin_extensions.rs"));

/// 压缩包最大大小（字节）。
const MAX_ZIP_BYTES: usize = 16 * 1024 * 1024;
/// 脚本 stdout / stderr 最多读进内存的大小（字节）。
const MAX_OUTPUT_BYTES: u64 = 2 * 1024 * 1024;
/// 脚本默认超时。
pub const DEFAULT_TIMEOUT_MS: u32 = 8_000;
/// 脚本超时上下限。
const MIN_TIMEOUT_MS: u32 = 500;
const MAX_TIMEOUT_MS: u32 = 60_000;
/// 运行日志最多留多少条。
const MAX_LOGS: usize = 40;

/// 已知权限：`(key, 中文说明)`。
pub const KNOWN_PERMISSIONS: [(&str, &str); 5] = [
    ("network", "网络访问"),
    ("files", "读写文件"),
    ("clipboard", "剪贴板"),
    ("run", "启动程序"),
    ("shell", "执行系统命令"),
];

pub fn permission_label(key: &str) -> String {
    let label = KNOWN_PERMISSIONS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, label)| *label)
        .unwrap_or("未知权限");
    crate::i18n::t_dynamic(label).to_string()
}

// ---------------------------------------------------------------------------
// manifest 结构
// ---------------------------------------------------------------------------

/// 下拉选项：`"bing"` 或 `{"value": "bing", "label": "必应"}` 都认。
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ParamOption {
    pub value: String,
    pub label: String,
}

impl<'de> Deserialize<'de> for ParamOption {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Number(f64),
            Bool(bool),
            Obj {
                value: Option<Value>,
                label: Option<String>,
            },
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(match raw {
            Raw::Text(text) => ParamOption {
                value: text.clone(),
                label: text,
            },
            Raw::Number(number) => ParamOption {
                value: number.to_string(),
                label: number.to_string(),
            },
            Raw::Bool(flag) => ParamOption {
                value: if flag { "1".into() } else { "0".into() },
                label: if flag { "开".into() } else { "关".into() },
            },
            Raw::Obj { value, label } => {
                let value = match value {
                    Some(Value::String(text)) => text,
                    Some(Value::Number(number)) => number.to_string(),
                    Some(Value::Bool(flag)) => flag.to_string(),
                    _ => String::new(),
                };
                let label = label.unwrap_or_else(|| value.clone());
                ParamOption { value, label }
            }
        })
    }
}

fn string_or_scalar<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text,
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => {
            if flag {
                "1".into()
            } else {
                "0".into()
            }
        }
        Some(other) => other.to_string(),
    })
}

fn string_map<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<BTreeMap<String, Value>>::deserialize(deserializer)?;
    let mut out = BTreeMap::new();
    for (key, value) in raw.unwrap_or_default() {
        let text = match value {
            Value::String(text) => text,
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => {
                if flag {
                    "1".into()
                } else {
                    "0".into()
                }
            }
            Value::Null => String::new(),
            other => other.to_string(),
        };
        out.insert(key, text);
    }
    Ok(out)
}

fn de_command<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Text(String),
        List(Vec<String>),
    }
    let raw = Option::<Raw>::deserialize(deserializer)?;
    Ok(match raw {
        None => Vec::new(),
        Some(Raw::List(list)) => list,
        Some(Raw::Text(text)) => {
            // 字符串：带引号的按引号拆，否则按空白拆
            let mut out = Vec::new();
            let mut current = String::new();
            let mut quote: Option<char> = None;
            for ch in text.chars() {
                match quote {
                    Some(q) => {
                        if ch == q {
                            quote = None;
                        } else {
                            current.push(ch);
                        }
                    }
                    None => {
                        if ch == '"' || ch == '\'' {
                            quote = Some(ch);
                        } else if ch.is_whitespace() {
                            if !current.is_empty() {
                                out.push(std::mem::take(&mut current));
                            }
                        } else {
                            current.push(ch);
                        }
                    }
                }
            }
            if !current.is_empty() {
                out.push(current);
            }
            out
        }
    })
}

/// 扩展参数定义。
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct ParamSpec {
    pub key: String,
    pub label: String,
    /// `text` / `number` / `select` / `bool`
    #[serde(rename = "type", deserialize_with = "string_or_scalar")]
    pub kind: String,
    #[serde(deserialize_with = "string_or_scalar")]
    pub default: String,
    pub placeholder: String,
    pub options: Vec<ParamOption>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
}

impl ParamSpec {
    /// 归一化后的类型：`text` / `number` / `select` / `bool`。
    pub fn normalized_kind(&self) -> &'static str {
        match self.kind.trim().to_ascii_lowercase().as_str() {
            "number" | "int" | "integer" | "float" => "number",
            "select" | "choice" | "enum" | "dropdown" => "select",
            "bool" | "boolean" | "toggle" | "switch" | "checkbox" => "bool",
            _ => "text",
        }
    }

    pub fn display_label(&self) -> String {
        if self.label.trim().is_empty() {
            self.key.clone()
        } else {
            self.label.clone()
        }
    }

    /// 这个参数「空着」时该填什么（下拉 / 开关 / 数字都有默认）。
    pub fn effective_default(&self) -> String {
        let raw = if self.default.is_empty() {
            match self.normalized_kind() {
                "bool" => "0",
                "select" => self
                    .options
                    .first()
                    .map(|option| option.value.as_str())
                    .unwrap_or(""),
                _ => "",
            }
        } else {
            self.default.as_str()
        };
        match self.normalized_kind() {
            "bool" => {
                if matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes") {
                    "1".into()
                } else {
                    "0".into()
                }
            }
            "number" => {
                let mut text = raw.trim().to_string();
                if let Some(min) = self.min {
                    if let Ok(value) = text.parse::<f64>() {
                        if value < min {
                            text = format_number(min);
                        }
                    }
                }
                if let Some(max) = self.max {
                    if let Ok(value) = text.parse::<f64>() {
                        if value > max {
                            text = format_number(max);
                        }
                    }
                }
                text
            }
            "select" => {
                if self.options.iter().any(|option| option.value == raw) {
                    raw.to_string()
                } else {
                    self.options
                        .first()
                        .map(|option| option.value.clone())
                        .unwrap_or_default()
                }
            }
            _ => raw.to_string(),
        }
    }
}

fn format_number(value: f64) -> String {
    if (value.fract()).abs() < f64::EPSILON {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// 无代码扩展里的一步（对应现有 `ActionStep`）。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ManifestStep {
    #[serde(deserialize_with = "string_or_scalar")]
    pub kind: String,
    #[serde(deserialize_with = "string_or_scalar")]
    pub value: String,
    pub delay_ms: u32,
    #[serde(deserialize_with = "string_map")]
    pub params: BTreeMap<String, String>,
    pub text_escapes: Option<bool>,
    pub text_paste: Option<bool>,
    pub paste_wait_ms: Option<u32>,
}

/// 脚本扩展的进程配置。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ScriptSpec {
    /// 解释器 + 脚本：数组 `["python", "main.py"]` 或字符串 `"python main.py"`。
    #[serde(deserialize_with = "de_command")]
    pub command: Vec<String>,
    /// 追加在 `command` 后面的参数。
    pub args: Vec<String>,
    /// 超时毫秒；留空 = 8000。
    pub timeout_ms: Option<u32>,
}

/// `manifest.json` 的原样结构。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api: u32,
    pub author: String,
    pub description: String,
    pub homepage: String,
    pub icon: String,
    pub tags: Vec<String>,
    pub permissions: Vec<String>,
    pub params: Vec<ParamSpec>,
    pub actions: Vec<ManifestStep>,
    pub script: Option<ScriptSpec>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            version: String::new(),
            api: API_VERSION,
            author: String::new(),
            description: String::new(),
            homepage: String::new(),
            icon: String::new(),
            tags: Vec::new(),
            permissions: Vec::new(),
            params: Vec::new(),
            actions: Vec::new(),
            script: None,
        }
    }
}

/// 一次 `api` 缺省时 serde 会填 0（因为 `#[serde(default)]` 用 `Default::default()`），
/// 读到 0 当 1 处理。
fn normalize_manifest(manifest: &mut Manifest) {
    if manifest.api == 0 {
        manifest.api = API_VERSION;
    }
    if manifest.version.trim().is_empty() {
        manifest.version = "0.0.0".into();
    }
    if manifest.name.trim().is_empty() {
        manifest.name = manifest.id.clone();
    }
    manifest.permissions = manifest
        .permissions
        .iter()
        .map(|item| item.trim().to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect();
    manifest.permissions.sort();
    manifest.permissions.dedup();
    if let Some(script) = &mut manifest.script {
        script.command = script
            .command
            .iter()
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect();
        script.args = script
            .args
            .iter()
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect();
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        && !id.starts_with('.')
}

/// 校验 manifest（就地归一化之后调用）。
pub fn validate_manifest(manifest: &Manifest) -> Result<(), String> {
    if !valid_id(&manifest.id) {
        return Err(format!(
            "扩展 ID「{}」不合法：只能用英文、数字、- _ .，且不超过 64 个字符",
            manifest.id
        ));
    }
    if manifest.api != API_VERSION {
        return Err(format!(
            "扩展需要 API 版本 {}，当前程序只支持 {}（可能需要更新 RunAny_RS）",
            manifest.api, API_VERSION
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for param in &manifest.params {
        let key = param.key.trim();
        if key.is_empty() {
            return Err("params 里有参数没写 key".into());
        }
        if !key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        {
            return Err(format!("参数 key「{key}」只能用英文、数字、_ - ."));
        }
        if !seen.insert(key.to_string()) {
            return Err(format!("参数 key「{key}」重复了"));
        }
        let kind = param.normalized_kind();
        if kind == "select" && param.options.is_empty() {
            return Err(format!("下拉参数「{key}」缺少 options"));
        }
        if kind == "number" {
            if let Some(min) = param.min {
                if let Some(max) = param.max {
                    if min > max {
                        return Err(format!("数字参数「{key}」的 min 大于 max"));
                    }
                }
            }
        }
    }
    for perm in &manifest.permissions {
        if !KNOWN_PERMISSIONS.iter().any(|(key, _)| key == perm) {
            return Err(format!(
                "未知权限「{perm}」（可用：{}）",
                KNOWN_PERMISSIONS
                    .iter()
                    .map(|(key, _)| *key)
                    .collect::<Vec<_>>()
                    .join(" / ")
            ));
        }
    }
    match &manifest.script {
        Some(script) => {
            if !manifest.actions.is_empty() {
                return Err("script 和 actions 只能写一个（脚本扩展写 script，无代码扩展写 actions）".into());
            }
            if script.command.is_empty() {
                return Err("script.command 不能为空（例如 [\"python\", \"main.py\"]）".into());
            }
            if let Some(timeout) = script.timeout_ms {
                if timeout < 100 || timeout > MAX_TIMEOUT_MS {
                    return Err(format!("script.timeout_ms 应在 100..{MAX_TIMEOUT_MS} 之间"));
                }
            }
        }
        None => {
            if manifest.actions.is_empty() {
                return Err("没有定义任何动作：请写 actions（无代码扩展）或 script（脚本扩展）".into());
            }
            for (index, step) in manifest.actions.iter().enumerate() {
                let kind = step.kind.trim().to_ascii_lowercase();
                if manifest_kind(&kind).is_none() {
                    return Err(format!(
                        "actions[{index}].kind「{}」不认识（可用：run / url / keys / text / builtin）",
                        step.kind
                    ));
                }
                if step.value.trim().is_empty() {
                    return Err(format!("actions[{index}].value 不能为空"));
                }
            }
        }
    }
    Ok(())
}

fn manifest_kind(kind: &str) -> Option<ActionKind> {
    match kind {
        "run" | "command" | "cmd" | "program" => Some(ActionKind::Run),
        "url" | "open" | "openurl" => Some(ActionKind::Url),
        "keys" | "sendkeys" | "key" => Some(ActionKind::Keys),
        "text" | "type" | "sendtext" => Some(ActionKind::Text),
        "builtin" | "built-in" | "action" => Some(ActionKind::Builtin),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 已安装的扩展
// ---------------------------------------------------------------------------

/// 某个扩展在 `extensions-state.json` 里的状态。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredExt {
    pub enabled: bool,
    #[serde(default)]
    pub consented: Vec<String>,
    #[serde(default)]
    pub source: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct StateFile {
    #[serde(default)]
    extensions: BTreeMap<String, StoredExt>,
    #[serde(default)]
    dev_mode: bool,
    #[serde(default)]
    index_url: String,
}

/// 磁盘上一个扩展 + 运行状态。
#[derive(Clone, Debug)]
pub struct Extension {
    pub dir: PathBuf,
    pub dir_name: String,
    pub manifest: Manifest,
    pub enabled: bool,
    pub consented: Vec<String>,
    pub source: String,
    /// `Some` = 这个扩展加载失败（页面照常列出来，可以卸载 / 看错误）。
    pub error: Option<String>,
    pub icon_path: Option<PathBuf>,
}

impl Extension {
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    pub fn name(&self) -> &str {
        if self.manifest.name.trim().is_empty() {
            &self.manifest.id
        } else {
            &self.manifest.name
        }
    }

    pub fn is_script(&self) -> bool {
        self.manifest.script.is_some()
    }

    pub fn is_valid(&self) -> bool {
        self.error.is_none()
    }

    /// 还没被用户确认过的权限。
    pub fn pending_permissions(&self) -> Vec<String> {
        self.manifest
            .permissions
            .iter()
            .filter(|perm| !self.consented.iter().any(|done| done == *perm))
            .cloned()
            .collect()
    }

    pub fn has_pending_permissions(&self) -> bool {
        !self.pending_permissions().is_empty()
    }

    pub fn permissions_text(&self) -> String {
        self.manifest
            .permissions
            .iter()
            .map(|perm| permission_label(perm))
            .collect::<Vec<_>>()
            .join("、")
    }

    /// 这个扩展的类型标签。
    pub fn kind_label(&self) -> String {
        if let Some(script) = &self.manifest.script {
            let program = script
                .command
                .first()
                .map(|path| {
                    Path::new(path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.clone())
                })
                .unwrap_or_else(|| "脚本".into());
            if crate::i18n::is_english() {
                format!("Script · {program}")
            } else {
                format!("脚本 · {program}")
            }
        } else {
            crate::i18n::t("无代码 JSON 动作").to_string()
        }
    }
}

/// 扩展根目录：`<exe 目录>/extensions`。
pub fn root_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|err| format!("找不到程序路径：{err}"))?;
    let parent = exe
        .parent()
        .ok_or_else(|| "程序路径没有上级目录".to_string())?;
    Ok(parent.join("extensions"))
}

fn ensure_root() -> Result<PathBuf, String> {
    let root = root_dir()?;
    std::fs::create_dir_all(&root).map_err(|err| format!("创建扩展目录失败：{err}"))?;
    Ok(root)
}

fn state_path() -> Option<PathBuf> {
    Some(crate::settings::config_path()?.with_file_name("extensions-state.json"))
}

fn read_state_from(path: Option<&Path>) -> StateFile {
    path.and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<StateFile>(&bytes).ok())
        .unwrap_or_default()
}

fn write_state_to(path: &Path, state: &StateFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建配置目录失败：{err}"))?;
    }
    let text = serde_json::to_string_pretty(state).map_err(|err| err.to_string())?;
    std::fs::write(path, text).map_err(|err| format!("写入扩展状态失败：{err}"))
}

fn load_state() -> StateFile {
    read_state_from(state_path().as_deref())
}

fn save_state(state: &StateFile) -> Result<(), String> {
    let path = state_path().ok_or_else(|| "找不到配置目录".to_string())?;
    write_state_to(&path, state)
}

/// 扫一个扩展根目录（测试也走它：传入临时目录和状态）。
fn scan_root(root: &Path, state: &StateFile) -> Vec<Extension> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        dirs.push((name, path));
    }
    dirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    let mut out: Vec<Extension> = Vec::new();
    let mut seen_ids: HashMap<String, String> = HashMap::new();
    for (dir_name, dir) in dirs {
        let manifest_path = dir.join("manifest.json");
        if !manifest_path.is_file() {
            continue;
        }
        let bytes = match std::fs::read(&manifest_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                out.push(invalid_extension(
                    &dir_name,
                    &dir,
                    format!("读取 manifest.json 失败：{err}"),
                ));
                continue;
            }
        };
        let mut manifest: Manifest = match serde_json::from_slice(strip_bom(&bytes)) {
            Ok(manifest) => manifest,
            Err(err) => {
                out.push(invalid_extension(
                    &dir_name,
                    &dir,
                    format!("manifest.json 格式错误：{err}"),
                ));
                continue;
            }
        };
        normalize_manifest(&mut manifest);
        if let Err(err) = validate_manifest(&manifest) {
            let mut ext = invalid_extension(&dir_name, &dir, err);
            ext.manifest = manifest;
            out.push(ext);
            continue;
        }
        if let Some(first) = seen_ids.get(&manifest.id) {
            out.push(invalid_extension(
                &dir_name,
                &dir,
                format!("扩展 ID「{}」与 {} 重复，已忽略这一份", manifest.id, first),
            ));
            continue;
        }
        seen_ids.insert(manifest.id.clone(), dir_name.clone());
        let stored = state.extensions.get(&manifest.id).cloned().unwrap_or_default();
        let icon_path = {
            let raw = manifest.icon.trim();
            let candidate = if raw.is_empty() {
                Some(dir.join("icon.png"))
            } else {
                resolve_inside(&dir, raw)
            };
            candidate.filter(|path| path.is_file())
        };
        out.push(Extension {
            dir,
            dir_name,
            enabled: stored.enabled,
            consented: stored.consented,
            source: stored.source,
            manifest,
            error: None,
            icon_path,
        });
    }
    // 固定按名字排序（不要按启用状态排：点一下启用/停用就让整行跳走，
    // 用户连点两下会点到别的扩展上）
    out.sort_by(|a, b| {
        a.name()
            .to_lowercase()
            .cmp(&b.name().to_lowercase())
            .then_with(|| a.dir_name.cmp(&b.dir_name))
    });
    out
}

fn invalid_extension(dir_name: &str, dir: &Path, error: String) -> Extension {
    Extension {
        dir: dir.to_path_buf(),
        dir_name: dir_name.to_string(),
        manifest: Manifest {
            id: dir_name.to_string(),
            name: dir_name.to_string(),
            ..Default::default()
        },
        enabled: false,
        consented: Vec::new(),
        source: String::new(),
        error: Some(error),
        icon_path: None,
    }
}

fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

/// 把 manifest 里的相对路径限制在扩展目录内（不许 `..` 跳出去）。
fn resolve_inside(dir: &Path, relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    if path.is_absolute() || path.components().any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(dir.join(path))
}

/// 列出所有已安装扩展（含加载失败的）。
pub fn list() -> Vec<Extension> {
    let Some(root) = root_dir().ok() else {
        return Vec::new();
    };
    scan_root(&root, &load_state())
}

/// 按 ID 找一个有效扩展（不管启用与否）。
pub fn get(id: &str) -> Option<Extension> {
    let id = id.trim();
    list().into_iter().find(|ext| ext.is_valid() && ext.id() == id)
}

/// 按 ID 找一个**已启用**的有效扩展。
pub fn enabled(id: &str) -> Option<Extension> {
    get(id).filter(|ext| ext.enabled)
}

/// 启用 / 禁用（有未确认权限时拒绝启用，让 UI 先走确认框）。
pub fn set_enabled(id: &str, on: bool) -> Result<(), String> {
    let Some(ext) = get(id) else {
        return Err(format!("找不到扩展「{id}」"));
    };
    if on && ext.has_pending_permissions() {
        return Err("这个扩展申请了权限，需要先确认".into());
    }
    let mut state = load_state();
    let entry = state.extensions.entry(ext.id().to_string()).or_default();
    entry.enabled = on;
    save_state(&state)
}

/// 确认权限并启用。
pub fn set_enabled_confirming(id: &str, on: bool) -> Result<(), String> {
    let Some(ext) = get(id) else {
        return Err(format!("找不到扩展「{id}」"));
    };
    let mut state = load_state();
    let entry = state.extensions.entry(ext.id().to_string()).or_default();
    entry.enabled = on;
    if on {
        for perm in &ext.manifest.permissions {
            if !entry.consented.iter().any(|done| done == perm) {
                entry.consented.push(perm.clone());
            }
        }
    }
    save_state(&state)
}

/// 卸载：删掉扩展目录（只有 `extensions/<目录>` 里的才删）。
pub fn uninstall(id: &str) -> Result<(), String> {
    let root = root_dir()?;
    let state_path = state_path();
    uninstall_at(&root, state_path.as_deref(), id)
}

fn uninstall_at(root: &Path, state_path: Option<&Path>, id: &str) -> Result<(), String> {
    let mut state = read_state_from(state_path);
    let ext = scan_root(root, &state)
        .into_iter()
        .find(|ext| ext.id() == id)
        .ok_or_else(|| format!("找不到扩展「{id}」"))?;
    let dir = ext.dir.clone();
    // 确认这个目录确实在扩展根目录下，避免状态文件被改成乱删别处
    if dir.parent().map(|parent| parent != root).unwrap_or(true) {
        return Err("扩展目录不在扩展根目录下，拒绝删除".into());
    }
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|err| format!("删除扩展目录失败：{err}"))?;
    }
    state.extensions.remove(id);
    if let Some(path) = state_path {
        write_state_to(path, &state)?;
    }
    Ok(())
}

pub fn dev_mode() -> bool {
    load_state().dev_mode
}

pub fn set_dev_mode(on: bool) -> Result<(), String> {
    let mut state = load_state();
    state.dev_mode = on;
    save_state(&state)
}

/// 在线扩展索引地址（空 = 用默认 GitHub 地址）。
pub fn index_url() -> String {
    let custom = load_state().index_url;
    if custom.trim().is_empty() {
        DEFAULT_INDEX_URL.to_string()
    } else {
        custom.trim().to_string()
    }
}

pub fn set_index_url(url: &str) -> Result<(), String> {
    let mut state = load_state();
    state.index_url = url.trim().to_string();
    save_state(&state)
}

// ---------------------------------------------------------------------------
// 安装（zip / 文件夹 / 在线）与模板
// ---------------------------------------------------------------------------

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_name(tag: &str) -> String {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
    format!(".tmp-{tag}-{}-{seq}", std::process::id())
}

#[cfg(windows)]
fn hidden_command(program: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(not(windows))]
fn hidden_command(program: &str) -> Command {
    Command::new(program)
}

#[cfg(test)]
fn tar_program() -> String {
    #[cfg(windows)]
    {
        if let Ok(system_root) = std::env::var("SystemRoot") {
            let candidate = Path::new(&system_root).join("System32").join("tar.exe");
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    "tar".to_string()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes
        .get(at..at + 2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..at + 4)
        .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
}

/// 纯 Rust 解压 zip（stored / deflate）：不依赖外部 tar.exe —— 系统 tar 在
/// 含中文的路径（程序放在「软件」这类中文目录）下会解压失败。
fn extract_zip(bytes: &[u8], dest: &Path) -> Result<(), String> {
    use std::io::Read as _;

    let bad = || "不是有效的 zip 文件".to_string();
    let len = bytes.len();
    if len < 22 {
        return Err(bad());
    }
    // 找目录结尾记录（EOCD）：从末尾往前最多找 64KB（注释区）
    let mut eocd_at: Option<usize> = None;
    let lower = len.saturating_sub(65_535 + 22);
    let mut pos = len - 22;
    loop {
        if bytes[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06] {
            eocd_at = Some(pos);
            break;
        }
        if pos <= lower {
            break;
        }
        pos -= 1;
    }
    let eocd = eocd_at.ok_or_else(bad)?;
    let total = u16_at(bytes, eocd + 10).ok_or_else(bad)? as usize;
    let cd_size = u32_at(bytes, eocd + 12).ok_or_else(bad)? as usize;
    let cd_offset = u32_at(bytes, eocd + 16).ok_or_else(bad)? as usize;
    if total == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        return Err("不支持 ZIP64 压缩包".into());
    }
    if cd_offset
        .checked_add(cd_size)
        .map(|end| end > len)
        .unwrap_or(true)
    {
        return Err("zip 目录越界".into());
    }
    std::fs::create_dir_all(dest).map_err(|err| format!("创建解压目录失败：{err}"))?;

    let mut cursor = cd_offset;
    let mut files = 0usize;
    let mut total_out = 0usize;
    for _ in 0..total {
        if u32_at(bytes, cursor) != Some(0x0201_4b50) {
            return Err("zip 目录损坏".into());
        }
        let flags = u16_at(bytes, cursor + 8).ok_or_else(bad)?;
        let method = u16_at(bytes, cursor + 10).ok_or_else(bad)?;
        let crc = u32_at(bytes, cursor + 16).ok_or_else(bad)?;
        let comp_size = u32_at(bytes, cursor + 20).ok_or_else(bad)? as usize;
        let uncomp_size = u32_at(bytes, cursor + 24).ok_or_else(bad)? as usize;
        let name_len = u16_at(bytes, cursor + 28).ok_or_else(bad)? as usize;
        let extra_len = u16_at(bytes, cursor + 30).ok_or_else(bad)? as usize;
        let comment_len = u16_at(bytes, cursor + 32).ok_or_else(bad)? as usize;
        let local_offset = u32_at(bytes, cursor + 42).ok_or_else(bad)? as usize;
        let name_bytes = bytes
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or_else(bad)?;
        // 文件名：带 UTF-8 标志或本身就是合法 UTF-8 就直接用，否则按 GBK 解（Windows 压缩工具常见）
        let name = if flags & 0x800 != 0 || std::str::from_utf8(name_bytes).is_ok() {
            String::from_utf8_lossy(name_bytes).into_owned()
        } else {
            crate::win32::decode_codepage(name_bytes, 936)
                .unwrap_or_else(|| String::from_utf8_lossy(name_bytes).into_owned())
        };
        let name = name.replace('\\', "/");
        cursor += 46 + name_len + extra_len + comment_len;

        if name.ends_with('/') {
            continue;
        }
        if name.starts_with("__MACOSX/") || name.ends_with("/.DS_Store") || name == ".DS_Store" {
            continue;
        }
        if flags & 1 != 0 {
            return Err(format!("不支持加密的 zip 条目：{name}"));
        }
        if name.starts_with('/') || name.contains(':') {
            return Err(format!("压缩包里的路径不合法：{name}"));
        }
        let parts: Vec<&str> = name.split('/').filter(|part| !part.is_empty()).collect();
        if parts.is_empty() || parts.iter().any(|part| *part == "." || *part == "..") {
            return Err(format!("压缩包里的路径不合法：{name}"));
        }
        files += 1;
        if files > 1000 {
            return Err("扩展包里的文件太多（上限 1000 个）".into());
        }
        if uncomp_size > 64 * 1024 * 1024 {
            return Err(format!("扩展包里的文件超过 64 MB：{name}"));
        }
        total_out = total_out.saturating_add(uncomp_size);
        if total_out > 128 * 1024 * 1024 {
            return Err("扩展包解压后太大（上限 128 MB）".into());
        }
        if u32_at(bytes, local_offset) != Some(0x0403_4b50) {
            return Err(format!("zip 文件头损坏：{name}"));
        }
        let local_name = u16_at(bytes, local_offset + 26).ok_or_else(bad)? as usize;
        let local_extra = u16_at(bytes, local_offset + 28).ok_or_else(bad)? as usize;
        let data_start = local_offset + 30 + local_name + local_extra;
        let data = bytes
            .get(data_start..data_start + comp_size)
            .ok_or_else(|| format!("zip 数据越界：{name}"))?;
        let out: Vec<u8> = match method {
            0 => data.to_vec(),
            8 => {
                let mut decoder = flate2::read::DeflateDecoder::new(data);
                let mut out = Vec::with_capacity(uncomp_size.min(1024 * 1024));
                let mut chunk = [0u8; 16 * 1024];
                loop {
                    let read = decoder
                        .read(&mut chunk)
                        .map_err(|err| format!("解压 {name} 失败：{err}"))?;
                    if read == 0 {
                        break;
                    }
                    out.extend_from_slice(&chunk[..read]);
                    if out.len() > uncomp_size + 1024 * 1024 {
                        return Err(format!("解压 {name} 失败：内容大小与目录不符"));
                    }
                }
                out
            }
            other => return Err(format!("不支持的 zip 压缩方式 {other}：{name}")),
        };
        if out.len() != uncomp_size {
            return Err(format!("解压 {name} 失败：大小不符"));
        }
        if crc32fast::hash(&out) != crc {
            return Err(format!("CRC 校验失败：{name}"));
        }
        let mut target = dest.to_path_buf();
        for part in &parts {
            target.push(part);
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
        }
        std::fs::write(&target, &out).map_err(|err| format!("写入 {name} 失败：{err}"))?;
    }
    Ok(())
}

/// 在解压目录里找到扩展根（`manifest.json` 所在的那一层）。
fn locate_manifest_dir(dir: &Path) -> Result<PathBuf, String> {
    if dir.join("manifest.json").is_file() {
        return Ok(dir.to_path_buf());
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir()
                && !name.starts_with('.')
                && !name.starts_with('_')
                && path.join("manifest.json").is_file()
            {
                candidates.push(path);
            }
        }
    }
    match candidates.len() {
        1 => Ok(candidates.remove(0)),
        0 => Err("没找到 manifest.json（应位于压缩包根目录，或唯一的子文件夹里）".into()),
        _ => Err("压缩包里有多个包含 manifest.json 的文件夹，不知道该安装哪一个".into()),
    }
}

fn read_manifest_validated(dir: &Path) -> Result<Manifest, String> {
    let bytes = std::fs::read(dir.join("manifest.json"))
        .map_err(|err| format!("读取 manifest.json 失败：{err}"))?;
    let mut manifest: Manifest = serde_json::from_slice(strip_bom(&bytes))
        .map_err(|err| format!("manifest.json 格式错误：{err}"))?;
    normalize_manifest(&mut manifest);
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|err| format!("创建目录失败：{err}"))?;
    let entries = std::fs::read_dir(src).map_err(|err| format!("读取目录失败：{err}"))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text == ".git" || name_text == "__pycache__" || name_text == "node_modules" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let file_type = match entry.file_type() {
            Ok(kind) => kind,
            Err(_) => continue,
        };
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to).map_err(|err| format!("复制 {name_text} 失败：{err}"))?;
        }
        // 符号链接一律跳过，不跟出去
    }
    Ok(())
}

/// 把 `source_dir`（已确认含 manifest）装到扩展根下，返回扩展 ID。
fn install_prepared(
    root: &Path,
    state_path: Option<&Path>,
    source_dir: &Path,
    source: &str,
) -> Result<String, String> {
    let manifest = read_manifest_validated(source_dir)?;
    let id = manifest.id.clone();
    let target = root.join(&id);
    let staged = root.join(temp_name("new"));
    copy_dir_recursive(source_dir, &staged)?;
    let backup = root.join(temp_name("old"));
    if target.exists() {
        if std::fs::rename(&target, &backup).is_err() {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(format!("无法替换正在使用的扩展目录 {}（文件被占用？）", target.display()));
        }
    }
    if let Err(err) = std::fs::rename(&staged, &target) {
        // 换不进去就把旧的还原
        if backup.exists() {
            let _ = std::fs::rename(&backup, &target);
        }
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("写入扩展目录失败：{err}"));
    }
    if backup.exists() {
        let _ = std::fs::remove_dir_all(&backup);
    }
    let mut state = read_state_from(state_path);
    let entry = state.extensions.entry(id.clone()).or_default();
    entry.source = source.to_string();
    if let Some(path) = state_path {
        let _ = write_state_to(path, &state);
    }
    Ok(id)
}

/// 把内置扩展（随 exe 打包的常用扩展）落到扩展目录里：
/// 只补缺——目录或 manifest.json 不在了才重写文件，已存在的不动（用户改过的保留）；
/// 第一次装上的内置扩展默认启用（无权限要求的），用户自己停用过的不会被重新打开。
/// 返回这次新落盘了几个。
pub fn ensure_builtins() -> usize {
    let Ok(root) = ensure_root() else {
        return 0;
    };
    let state_path = state_path();
    ensure_builtins_at(&root, state_path.as_deref())
}

fn ensure_builtins_at(root: &Path, state_path: Option<&Path>) -> usize {
    let mut state = read_state_from(state_path);
    let mut installed = 0usize;
    let mut changed = false;
    for builtin in BUILTIN_EXTENSIONS {
        let Some((_, manifest_text)) = builtin
            .files
            .iter()
            .find(|(name, _)| *name == "manifest.json")
        else {
            continue;
        };
        let Ok(mut manifest) = serde_json::from_str::<Manifest>(manifest_text) else {
            continue;
        };
        normalize_manifest(&mut manifest);
        if validate_manifest(&manifest).is_err() {
            continue;
        }
        let dir = root.join(&manifest.id);
        if !dir.join("manifest.json").is_file() {
            let _ = std::fs::remove_dir_all(&dir);
            if write_builtin_files(&dir, builtin).is_err() {
                continue;
            }
            installed += 1;
            changed = true;
        }
        match state.extensions.get_mut(&manifest.id) {
            Some(entry) => {
                if entry.source.is_empty() {
                    entry.source = "builtin".into();
                    changed = true;
                }
            }
            None => {
                let enabled = manifest.permissions.is_empty();
                state.extensions.insert(
                    manifest.id.clone(),
                    StoredExt {
                        enabled,
                        consented: Vec::new(),
                        source: "builtin".into(),
                    },
                );
                changed = true;
            }
        }
    }
    if changed {
        if let Some(path) = state_path {
            let _ = write_state_to(path, &state);
        }
    }
    installed
}

fn write_builtin_files(dir: &Path, builtin: &BuiltinExtension) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("创建扩展目录失败：{err}"))?;
    for (name, content) in builtin.files {
        if name.starts_with('/') || name.split('/').any(|part| part == "..") {
            continue;
        }
        let target = dir.join(name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
        }
        std::fs::write(&target, content).map_err(|err| format!("写入 {name} 失败：{err}"))?;
    }
    Ok(())
}

/// 「让 AI 帮你写扩展」那段提示词（docs/extensions-ai-prompt.md，原样嵌进 exe 方便复制）。
pub fn ai_prompt() -> &'static str {
    include_str!("../docs/extensions-ai-prompt.md")
}

/// 内置扩展数量（设置页提示用）。
pub fn builtin_count() -> usize {
    BUILTIN_EXTENSIONS.len()
}

/// 从 zip 字节安装或更新（在线安装也走这里）。
pub fn install_zip_bytes(bytes: &[u8], source: &str) -> Result<String, String> {
    let root = ensure_root()?;
    let state_path = state_path();
    install_zip_bytes_at(&root, state_path.as_deref(), bytes, source)
}

fn install_zip_bytes_at(
    root: &Path,
    state_path: Option<&Path>,
    bytes: &[u8],
    source: &str,
) -> Result<String, String> {
    if bytes.len() > MAX_ZIP_BYTES {
        return Err(format!(
            "压缩包太大（{} MB），上限 {} MB",
            bytes.len() / 1024 / 1024,
            MAX_ZIP_BYTES / 1024 / 1024
        ));
    }
    if bytes.len() < 4 || &bytes[..2] != b"PK" {
        return Err("这不是一个 zip 压缩包".into());
    }
    if !root.exists() {
        std::fs::create_dir_all(root).map_err(|err| format!("创建扩展目录失败：{err}"))?;
    }
    let temp = root.join(temp_name("unzip"));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).map_err(|err| format!("创建临时目录失败：{err}"))?;
    let result = (|| -> Result<String, String> {
        let zip_path = temp.join("package.zip");
        std::fs::write(&zip_path, bytes).map_err(|err| format!("写入临时压缩包失败：{err}"))?;
        let extract = temp.join("x");
        std::fs::create_dir_all(&extract).map_err(|err| format!("创建解压目录失败：{err}"))?;
        extract_zip(bytes, &extract)?;
        let manifest_dir = locate_manifest_dir(&extract)?;
        // 解压出来的东西必须还在临时目录里（防目录穿越）
        let canonical_temp = temp
            .canonicalize()
            .map_err(|err| format!("临时目录异常：{err}"))?;
        let canonical_dir = manifest_dir
            .canonicalize()
            .map_err(|err| format!("解压目录异常：{err}"))?;
        if !canonical_dir.starts_with(&canonical_temp) {
            return Err("压缩包内容路径不合法".into());
        }
        install_prepared(root, state_path, &manifest_dir, source)
    })();
    let _ = std::fs::remove_dir_all(&temp);
    result
}

/// 从磁盘上的 zip 文件安装。
pub fn install_zip_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读取压缩包失败：{err}"))?;
    let source = format!("zip:{}", path.display());
    install_zip_bytes(&bytes, &source)
}

/// 从文件夹安装（文件夹本身是扩展根，或里面只有一个扩展文件夹）。
pub fn install_from_dir(src: &Path) -> Result<String, String> {
    let manifest_dir = locate_manifest_dir(src)?;
    let root = ensure_root()?;
    let state_path = state_path();
    let source = format!("dir:{}", src.display());
    install_prepared(&root, state_path.as_deref(), &manifest_dir, &source)
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '.' || ch == ' ' || !ch.is_ascii())
            && !out.is_empty()
            && !out.ends_with('-')
        {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').trim_matches('.');
    if trimmed.is_empty() {
        "my-extension".into()
    } else if trimmed.len() > 48 {
        trimmed[..48].trim_matches('-').to_string()
    } else {
        trimmed.to_string()
    }
}

/// 新建一个扩展模板文件夹（`script = false`：无代码 JSON 动作；`true`：Python 脚本扩展）。
pub fn create_template(name: &str, script: bool) -> Result<PathBuf, String> {
    let root = ensure_root()?;
    create_template_at(&root, name, script)
}

fn create_template_at(root: &Path, name: &str, script: bool) -> Result<PathBuf, String> {
    std::fs::create_dir_all(root).map_err(|err| format!("创建扩展目录失败：{err}"))?;
    let base = slugify(name);
    let mut id = base.clone();
    let mut seq = 2;
    while root.join(&id).exists() {
        id = format!("{base}-{seq}");
        seq += 1;
    }
    let dir = root.join(&id);
    std::fs::create_dir_all(&dir).map_err(|err| format!("创建扩展目录失败：{err}"))?;
    let (manifest, readme, main_py) = if script {
        (
            format!(
                r#"{{
  "id": "{id}",
  "name": "{name}",
  "version": "0.1.0",
  "api": 1,
  "author": "",
  "description": "我的脚本扩展（Python 示例）",
  "permissions": [],
  "params": [
    {{ "key": "name", "label": "称呼", "type": "text", "default": "RunAny", "placeholder": "输入称呼" }}
  ],
  "script": {{
    "command": ["python", "main.py"],
    "timeout_ms": 8000
  }}
}}
"#,
                name = if name.trim().is_empty() { &id } else { name.trim() }
            ),
            SCRIPT_TEMPLATE_README.to_string(),
            SCRIPT_TEMPLATE_PY.to_string(),
        )
    } else {
        (
            format!(
                r#"{{
  "id": "{id}",
  "name": "{name}",
  "version": "0.1.0",
  "api": 1,
  "author": "",
  "description": "用参数拼一个网址（无代码 JSON 动作示例）",
  "params": [
    {{ "key": "query", "label": "搜索内容", "type": "text", "default": "{{selection}}", "placeholder": "要搜索的内容" }}
  ],
  "actions": [
    {{ "kind": "Url", "value": "https://www.bing.com/search?q={{params.query}}" }}
  ]
}}
"#,
                name = if name.trim().is_empty() { &id } else { name.trim() }
            ),
            JSON_TEMPLATE_README.to_string(),
            String::new(),
        )
    };
    std::fs::write(dir.join("manifest.json"), manifest)
        .map_err(|err| format!("写入 manifest.json 失败：{err}"))?;
    std::fs::write(dir.join("README.md"), readme)
        .map_err(|err| format!("写入 README.md 失败：{err}"))?;
    if !main_py.is_empty() {
        std::fs::write(dir.join("main.py"), main_py)
            .map_err(|err| format!("写入 main.py 失败：{err}"))?;
    }
    // 校验一下刚写出来的模板一定是合法的（不然是程序自己的 bug）
    if let Err(err) = read_manifest_validated(&dir) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("模板生成异常：{err}"));
    }
    Ok(dir)
}

const JSON_TEMPLATE_README: &str = "# 无代码扩展模板\n\n- `manifest.json`：`params` 是用户可填的参数，模板文本里用 `{params.键}` 引用（`{params_enc.键}` 会做 URL 编码）；`actions` 是依次执行的动作，`kind` 可用 `Run` / `Url` / `Keys` / `Text` / `Builtin`。\n- 改完保存，在设置 → 扩展中心点启用即可；菜单项编辑器里选「扩展动作」就能看到这个扩展和它的参数。\n";

const SCRIPT_TEMPLATE_README: &str = "# 脚本扩展模板\n\n- 运行时上下文 JSON 从 stdin 传入，同时也写到临时文件：路径在环境变量 `RUNANY_EXT_CONTEXT`，并作为最后一个命令行参数追加。\n- 上下文里有 `params`（参数，已合并默认值并展开 `{selection}` 等占位符）、`selection`、`clipboard`、`cwd`、`window`（前台窗口标题 / 程序）。\n- 脚本在 stdout 输出一行 JSON：`{\"ok\": true, \"message\": \"提示\", \"clipboard\": \"写入剪贴板的内容\"}`。\n- `script.command` 可以换成任意解释器（AutoHotkey / PowerShell / Node …）；需要用到某些能力时在 `permissions` 里声明（network / files / clipboard / run / shell），用户启用前会看到确认。\n- 工作目录是扩展自己的文件夹。\n";

const SCRIPT_TEMPLATE_PY: &str = r#"# -*- coding: utf-8 -*-
# RunAny_RS 脚本扩展示例：读上下文 -> 输出一行 JSON
import json
import os
import sys

raw = ""
if len(sys.argv) > 1 and os.path.isfile(sys.argv[-1]):
    with open(sys.argv[-1], "r", encoding="utf-8") as handle:
        raw = handle.read()
elif not sys.stdin.isatty():
    raw = sys.stdin.read()

try:
    context = json.loads(raw) if raw.strip() else {}
except Exception:
    context = {}

params = context.get("params") or {}
name = params.get("name") or "RunAny"
selection = context.get("selection") or ""

message = "你好，" + str(name) + ("！选中了：" + selection if selection else "")
print(json.dumps({"ok": True, "message": message[:200]}, ensure_ascii=False))
"#;

// ---------------------------------------------------------------------------
// 在线索引
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct IndexEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub tags: Vec<String>,
    pub categories: Vec<String>,
    pub homepage: String,
    #[serde(alias = "download_url", alias = "url")]
    pub download: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
struct IndexFile {
    #[serde(default)]
    api: u32,
    #[serde(default)]
    extensions: Vec<IndexEntry>,
}

fn parse_index(bytes: &[u8]) -> Result<Vec<IndexEntry>, String> {
    let bytes = strip_bom(bytes);
    let bytes = if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        // UTF-16 LE（有些 Windows 工具默认写这种）：按 UTF-8 前先转一下
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units).into_bytes()
    } else {
        bytes.to_vec()
    };
    let mut entries: Vec<IndexEntry> = if let Ok(file) = serde_json::from_slice::<IndexFile>(&bytes) {
        file.extensions
    } else if let Ok(list) = serde_json::from_slice::<Vec<IndexEntry>>(&bytes) {
        list
    } else {
        let text = String::from_utf8_lossy(&bytes);
        return Err(format!(
            "在线索引格式错误（应为 JSON 数组或 {{\"extensions\": [...]}}）：{}",
            text.chars().take(80).collect::<String>()
        ));
    };
    entries.retain(|entry| {
        !entry.id.trim().is_empty() && !entry.download.trim().is_empty()
    });
    for entry in &mut entries {
        entry.id = entry.id.trim().to_string();
        entry.version = if entry.version.trim().is_empty() {
            "0.0.0".into()
        } else {
            entry.version.trim().to_string()
        };
        if entry.name.trim().is_empty() {
            entry.name = entry.id.clone();
        }
    }
    Ok(entries)
}

/// 拉取在线索引（阻塞；调用方放到后台线程）。
pub fn fetch_index(url: &str) -> Result<Vec<IndexEntry>, String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("在线索引地址必须以 http:// 或 https:// 开头".into());
    }
    let (status, bytes, _) = crate::win32::http_get_with_type(url, 8000, 2 * 1024 * 1024)?;
    if status != 200 {
        return Err(format!("在线索引返回 HTTP {status}"));
    }
    parse_index(&bytes)
}

/// 在线安装 / 更新一个条目（阻塞；校验 sha256）。
pub fn install_online(entry: &IndexEntry) -> Result<String, String> {
    let url = entry.download.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("下载地址必须以 http:// 或 https:// 开头".into());
    }
    let (status, bytes) = crate::win32::http_get_bytes(url, 30_000, MAX_ZIP_BYTES)?;
    if status != 200 {
        return Err(format!("下载失败：HTTP {status}"));
    }
    let expected = entry.sha256.trim().to_ascii_lowercase();
    if !expected.is_empty() {
        let actual = sha256_hex(&bytes);
        if actual != expected {
            return Err(format!(
                "sha256 校验失败（期望 {}…，实际 {}…），已放弃安装",
                &expected[..expected.len().min(12)],
                &actual[..12]
            ));
        }
    }
    install_zip_bytes(&bytes, &format!("online:{}", entry.id))
}

/// `remote` 比 `local` 新吗？（按 `.` 分段的数字比较，非数字尾巴忽略）
pub fn version_newer(remote: &str, local: &str) -> bool {
    fn parts(text: &str) -> Vec<u64> {
        text.trim()
            .trim_start_matches(['v', 'V'])
            .split(['.', '-', '+', ' '])
            .map(|part| {
                let digits: String = part.chars().take_while(|ch| ch.is_ascii_digit()).collect();
                digits.parse::<u64>().unwrap_or(0)
            })
            .collect()
    }
    let remote = parts(remote);
    let local = parts(local);
    let len = remote.len().max(local.len());
    for index in 0..len {
        let a = remote.get(index).copied().unwrap_or(0);
        let b = local.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// SHA-256（校验在线扩展包；不引第三方依赖）
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

// ---------------------------------------------------------------------------
// 参数展开与无代码动作
// ---------------------------------------------------------------------------

/// 合并用户参数与 manifest 默认值，并展开 `{selection}` / `{clipboard}` 这类占位符。
pub fn effective_params(ext: &Extension, user: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    effective_params_of(&ext.manifest, user)
}

fn effective_params_of(
    manifest: &Manifest,
    user: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for param in &manifest.params {
        let key = param.key.trim();
        if key.is_empty() {
            continue;
        }
        let raw = match user.get(key) {
            Some(value) if !value.is_empty() => value.clone(),
            _ => param.effective_default(),
        };
        out.insert(key.to_string(), crate::placeholders::expand(&raw));
    }
    for (key, value) in user {
        if !out.contains_key(key) {
            out.insert(key.clone(), crate::placeholders::expand(value));
        }
    }
    out
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 把模板里的 `{params.键}` / `{params_enc.键}` 换成参数值（其余占位符留给 `placeholders::expand`）。
pub fn render_template(text: &str, params: &BTreeMap<String, String>) -> String {
    if !text.contains("{params") {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '{' {
            let close = chars[index + 1..]
                .iter()
                .take(80)
                .position(|ch| *ch == '}')
                .map(|offset| index + 1 + offset);
            if let Some(close) = close {
                let name: String = chars[index + 1..close].iter().collect();
                if let Some(key) = name.strip_prefix("params.") {
                    let value = params.get(key.trim()).map(String::as_str).unwrap_or("");
                    out.push_str(value);
                    index = close + 1;
                    continue;
                }
                if let Some(key) = name.strip_prefix("params_enc.") {
                    let value = params.get(key.trim()).map(String::as_str).unwrap_or("");
                    out.push_str(&percent_encode(value));
                    index = close + 1;
                    continue;
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// 把无代码扩展的 `manifest.actions` 按参数展开成普通动作序列（纯函数，方便单测）。
/// 脚本扩展 / 没有动作返回 `None`。
pub fn expand_manifest_actions(
    manifest: &Manifest,
    user_params: &BTreeMap<String, String>,
    delay_ms: u32,
) -> Option<Vec<ActionStep>> {
    if manifest.script.is_some() || manifest.actions.is_empty() {
        return None;
    }
    let params = effective_params_of(manifest, user_params);
    let mut steps: Vec<ActionStep> = Vec::new();
    for ms in &manifest.actions {
        let kind = manifest_kind(&ms.kind.trim().to_ascii_lowercase())?;
        let value = render_template(&ms.value, &params);
        let mut sub = ActionStep::new(kind, value);
        sub.delay_ms = ms.delay_ms;
        for (key, val) in &ms.params {
            sub.params
                .insert(key.clone(), render_template(val, &params));
        }
        sub.text_escapes = ms.text_escapes;
        sub.text_paste = ms.text_paste;
        sub.paste_wait_ms = ms.paste_wait_ms;
        steps.push(sub);
    }
    if let Some(last) = steps.last_mut() {
        last.delay_ms = last.delay_ms.saturating_add(delay_ms);
    }
    Some(steps)
}

/// 把一条「扩展动作」展开成现有动作序列（无代码扩展）；脚本扩展 / 不可用返回 `None`。
pub fn resolve_steps(step: &ActionStep) -> Option<Vec<ActionStep>> {
    if step.kind != ActionKind::Extension {
        return None;
    }
    let ext = enabled(&step.value)?;
    expand_manifest_actions(&ext.manifest, &step.params, step.delay_ms)
}

// ---------------------------------------------------------------------------
// 脚本扩展执行
// ---------------------------------------------------------------------------

/// 一次脚本扩展的执行结果。
#[derive(Clone, Debug, Default)]
pub struct RunOutcome {
    pub ok: bool,
    pub message: String,
    pub clipboard: Option<String>,
}

/// 运行日志（设置页「扩展中心」里展示）。
#[derive(Clone, Debug)]
pub struct LogEntry {
    pub time: String,
    pub ext: String,
    pub ok: bool,
    pub ms: u64,
    pub detail: String,
}

static LOGS: Mutex<VecDeque<LogEntry>> = Mutex::new(VecDeque::new());

/// 最近几次脚本扩展的执行记录（新的在前）。
pub fn logs() -> Vec<LogEntry> {
    LOGS.lock()
        .map(|guard| guard.iter().rev().cloned().collect())
        .unwrap_or_default()
}

fn push_log(entry: LogEntry) {
    if let Ok(mut guard) = LOGS.lock() {
        guard.push_back(entry);
        while guard.len() > MAX_LOGS {
            guard.pop_front();
        }
    }
}

fn clip_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn now_clock() -> String {
    let time = crate::win32::local_time();
    format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second)
}

/// 脚本扩展的超时（毫秒）。
pub fn script_timeout_ms(ext: &Extension) -> u64 {
    let raw = ext
        .manifest
        .script
        .as_ref()
        .and_then(|script| script.timeout_ms)
        .unwrap_or(DEFAULT_TIMEOUT_MS);
    raw.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS) as u64
}

fn replace_ext_tokens(text: &str, ext_dir: &Path, context_path: &Path) -> String {
    text.replace("{ext_dir}", &ext_dir.display().to_string())
        .replace("{context}", &context_path.display().to_string())
}

/// 解析脚本 stdout / stderr / 退出码，得到统一结果。纯函数，方便单测。
pub fn parse_script_output(
    stdout: &str,
    stderr: &str,
    exit_ok: bool,
    timed_out: bool,
    timeout_ms: u64,
) -> RunOutcome {
    if timed_out {
        return RunOutcome {
            ok: false,
            message: format!("执行超时（{timeout_ms} ms），已终止"),
            clipboard: None,
        };
    }
    let trimmed = stdout.trim();
    let json_line = trimmed
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with('{') && line.ends_with('}'))
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .or_else(|| serde_json::from_str::<Value>(trimmed).ok())
        .filter(|value| value.is_object());

    if let Some(value) = json_line {
        let explicit_ok = value.get("ok").and_then(Value::as_bool);
        let ok = explicit_ok.unwrap_or(exit_ok);
        let message = value
            .get("message")
            .or_else(|| value.get("notify"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let error = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let clipboard = value
            .get("clipboard")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|text| !text.is_empty());
        if ok {
            return RunOutcome {
                ok: true,
                message: clip_text(&message, 300),
                clipboard,
            };
        }
        let detail = if !error.is_empty() {
            error
        } else if !message.is_empty() {
            message
        } else if !stderr.trim().is_empty() {
            clip_text(stderr, 200)
        } else {
            "脚本返回失败".into()
        };
        return RunOutcome {
            ok: false,
            message: clip_text(&detail, 300),
            clipboard: None,
        };
    }

    if exit_ok {
        return RunOutcome {
            ok: true,
            message: clip_text(trimmed, 300),
            clipboard: None,
        };
    }
    let detail = if !stderr.trim().is_empty() {
        clip_text(stderr, 200)
    } else if !trimmed.is_empty() {
        clip_text(trimmed, 200)
    } else {
        "脚本异常退出".into()
    };
    RunOutcome {
        ok: false,
        message: detail,
        clipboard: None,
    }
}

fn read_capped<R: Read>(mut reader: R) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if out.len() < MAX_OUTPUT_BYTES as usize {
                    let take = count.min(MAX_OUTPUT_BYTES as usize - out.len());
                    out.extend_from_slice(&buffer[..take]);
                }
            }
        }
    }
    out
}

fn kill_tree(child: &mut std::process::Child) {
    let pid = child.id().to_string();
    let _ = hidden_command("taskkill")
        .args(["/F", "/T", "/PID", &pid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

/// 运行一个脚本扩展（阻塞直到结束或超时；调用方放到后台线程）。
pub fn run_script(ext: &Extension, user_params: &BTreeMap<String, String>) -> RunOutcome {
    let started = Instant::now();
    let outcome = run_script_inner(ext, user_params, started);
    let ms = started.elapsed().as_millis() as u64;
    let name = if ext.name() == ext.id() {
        ext.id().to_string()
    } else {
        format!("{} ({})", ext.name(), ext.id())
    };
    let detail = if outcome.ok {
        if outcome.message.is_empty() {
            if outcome.clipboard.is_some() {
                crate::i18n::t("已写入剪贴板").to_string()
            } else {
                String::new()
            }
        } else {
            outcome.message.clone()
        }
    } else {
        outcome.message.clone()
    };
    push_log(LogEntry {
        time: now_clock(),
        ext: name.clone(),
        ok: outcome.ok,
        ms,
        detail: clip_text(&detail, 120),
    });
    crate::runlog::note(&format!(
        "[ext] {name} {} {ms}ms {}",
        if outcome.ok { "ok" } else { "fail" },
        clip_text(&detail, 160)
    ));
    outcome
}

fn run_script_inner(
    ext: &Extension,
    user_params: &BTreeMap<String, String>,
    _started: Instant,
) -> RunOutcome {
    let Some(script) = &ext.manifest.script else {
        return RunOutcome {
            ok: false,
            message: "这不是脚本扩展".into(),
            clipboard: None,
        };
    };
    if script.command.is_empty() {
        return RunOutcome {
            ok: false,
            message: "script.command 为空".into(),
            clipboard: None,
        };
    }
    let timeout_ms = script_timeout_ms(ext);
    let params = effective_params(ext, user_params);
    let selection_text = crate::selection::current()
        .map(|selection| selection.placeholder_text())
        .unwrap_or_default();
    let clipboard_now = crate::win32::read_clipboard_text().unwrap_or_default();
    let fg = crate::win32::foreground_window();
    let context = serde_json::json!({
        "api": API_VERSION,
        "extension": ext.id(),
        "version": ext.manifest.version,
        "params": params,
        "selection": selection_text,
        "clipboard": clipboard_now,
        "cwd": ext.dir.display().to_string(),
        "window": {
            "title": crate::win32::window_title(fg),
            "process": crate::win32::process_path_of_window(fg).unwrap_or_default(),
        },
    });
    let context_text = serde_json::to_string_pretty(&context).unwrap_or_else(|_| "{}".into());

    let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let context_path = std::env::temp_dir().join(format!(
        "runany-ext-{}-{seq}.json",
        std::process::id()
    ));
    if let Err(err) = std::fs::write(&context_path, &context_text) {
        return RunOutcome {
            ok: false,
            message: format!("写入上下文文件失败：{err}"),
            clipboard: None,
        };
    }

    // 解析解释器：相对路径（带目录分隔符）相对扩展目录
    let raw_program = script.command[0].clone();
    let mut program = replace_ext_tokens(&raw_program, &ext.dir, &context_path);
    let program_path = Path::new(&program);
    if !program_path.is_absolute()
        && (program.contains('/') || program.contains('\\'))
        && !program.contains("://")
    {
        let candidate = ext.dir.join(program_path);
        if candidate.exists() {
            program = candidate.display().to_string();
        }
    }
    let mut cmd = hidden_command(&program);
    cmd.current_dir(&ext.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("RUNANY_EXT_CONTEXT", &context_path)
        .env("RUNANY_EXT_DIR", ext.dir.display().to_string());
    for arg in script.command.iter().skip(1).chain(script.args.iter()) {
        cmd.arg(replace_ext_tokens(arg, &ext.dir, &context_path));
    }
    // 上下文文件路径也作为最后一个参数（AHK 这类不方便读 stdin 的脚本直接读它）
    cmd.arg(&context_path);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = std::fs::remove_file(&context_path);
            return RunOutcome {
                ok: false,
                message: format!(
                    "无法启动「{program}」：{err}（请确认已安装解释器并加入 PATH，或在 script.command 里写完整路径）"
                ),
                clipboard: None,
            };
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(context_text.as_bytes());
        // stdin 关掉（drop）
    }

    let (tx, rx) = mpsc::channel::<(&'static str, Vec<u8>)>();
    let mut handles = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        handles.push(std::thread::spawn(move || {
            let data = read_capped(stdout);
            let _ = tx.send(("stdout", data));
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let tx = tx.clone();
        handles.push(std::thread::spawn(move || {
            let data = read_capped(stderr);
            let _ = tx.send(("stderr", data));
        }));
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut exit_ok = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_ok = status.success();
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    kill_tree(&mut child);
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            Err(_) => {
                exit_ok = false;
                break;
            }
        }
    }

    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let collect_deadline = Instant::now() + Duration::from_millis(500);
    while stdout_bytes.is_empty() || stderr_bytes.is_empty() {
        let left = collect_deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(("stdout", data)) => stdout_bytes = data,
            Ok(("stderr", data)) => stderr_bytes = data,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    drop(rx);
    // 不无限等读线程：进程树已经杀掉的话它们马上会退出
    let _ = handles;
    let _ = std::fs::remove_file(&context_path);

    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    parse_script_output(&stdout, &stderr, exit_ok, timed_out, timeout_ms)
}

/// 把脚本执行结果落到界面上：写剪贴板 + 鼠标旁提示。
pub fn apply_outcome(app: &mut gpui::App, outcome: &RunOutcome) {
    use crate::hint;
    if outcome.ok {
        if let Some(text) = &outcome.clipboard {
            let _ = crate::win32::write_clipboard_text(text);
        }
        if !outcome.message.is_empty() {
            hint::show_tip(app, &outcome.message);
            hint::hide_soon(app, 3000);
        }
    } else {
        let text = if crate::i18n::is_english() {
            format!("Extension failed: {}", outcome.message)
        } else {
            format!("扩展执行失败：{}", outcome.message)
        };
        hint::show_tip(app, &text);
        hint::hide_soon(app, 5000);
    }
}

/// 已安装扩展的显示用摘要（列表页里一行灰字）。
pub fn extension_summary(ext: &Extension) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(ext.kind_label());
    if !ext.manifest.params.is_empty() {
        if crate::i18n::is_english() {
            parts.push(format!("{} param(s)", ext.manifest.params.len()));
        } else {
            parts.push(format!("{} 个参数", ext.manifest.params.len()));
        }
    }
    if ext.is_script() {
        if crate::i18n::is_english() {
            parts.push(format!("timeout {} ms", script_timeout_ms(ext)));
        } else {
            parts.push(format!("超时 {} ms", script_timeout_ms(ext)));
        }
    } else if crate::i18n::is_english() {
        parts.push(format!("{} step(s)", ext.manifest.actions.len()));
    } else {
        parts.push(format!("{} 步动作", ext.manifest.actions.len()));
    }
    if !ext.manifest.permissions.is_empty() {
        if crate::i18n::is_english() {
            parts.push(format!("permissions: {}", ext.permissions_text()));
        } else {
            parts.push(format!("权限：{}", ext.permissions_text()));
        }
    }
    parts.join(" · ")
}

/// 供其它模块判断：一个 `ActionStep` 的内置动作 value 是否认识（校验用）。
#[allow(dead_code)]
pub fn builtin_known(value: &str) -> bool {
    crate::actions::is_known(value) || BuiltinAction::from_key(value).is_some()
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(id: &str) -> Manifest {
        let mut manifest: Manifest = serde_json::from_str(&format!(
            r#"{{
                "id": "{id}",
                "name": "网页搜索",
                "version": "1.2.0",
                "params": [
                    {{ "key": "engine", "label": "引擎", "type": "select", "options": ["bing", {{"value": "baidu", "label": "百度"}}], "default": "bing" }},
                    {{ "key": "query", "label": "词", "type": "text", "default": "{{selection}}" }},
                    {{ "key": "copy", "type": "bool", "default": true }},
                    {{ "key": "count", "type": "number", "default": 5, "min": 1, "max": 10 }}
                ],
                "actions": [
                    {{ "kind": "Url", "value": "https://www.bing.com/search?q={{params.query}}&n={{params.count}}" }}
                ]
            }}"#
        ))
        .unwrap();
        normalize_manifest(&mut manifest);
        manifest
    }

    #[test]
    fn manifest_parses_loose_scalars_and_options() {
        let manifest = sample_manifest("author.search");
        assert_eq!(manifest.api, API_VERSION);
        assert_eq!(manifest.params.len(), 4);
        assert_eq!(manifest.params[0].options[1].label, "百度");
        assert_eq!(manifest.params[1].default, "{selection}");
        assert_eq!(manifest.params[2].effective_default(), "1");
        assert_eq!(manifest.params[3].effective_default(), "5");
        assert!(validate_manifest(&manifest).is_ok());
    }

    #[test]
    fn manifest_validation_rejects_bad_inputs() {
        let mut manifest = sample_manifest("author.search");
        manifest.params[0].options.clear();
        assert!(validate_manifest(&manifest).unwrap_err().contains("options"));

        let mut manifest = sample_manifest("author.search");
        manifest.permissions = vec!["root".into()];
        assert!(validate_manifest(&manifest).unwrap_err().contains("未知权限"));

        let mut manifest = sample_manifest("author.search");
        manifest.api = 9;
        assert!(validate_manifest(&manifest).unwrap_err().contains("API"));

        let mut manifest = sample_manifest("bad id!");
        manifest.id = "bad id!".into();
        assert!(validate_manifest(&manifest).is_err());

        let mut manifest = sample_manifest("x");
        manifest.actions.clear();
        assert!(validate_manifest(&manifest).unwrap_err().contains("actions"));

        let mut manifest = sample_manifest("x");
        manifest.actions[0].kind = "rm -rf".into();
        assert!(validate_manifest(&manifest).unwrap_err().contains("不认识"));
    }

    #[test]
    fn template_replaces_params_and_url_encodes() {
        let mut params = BTreeMap::new();
        params.insert("q".to_string(), "斗罗 大陆&x".to_string());
        assert_eq!(
            render_template("https://e.com/?q={params.q}", &params),
            "https://e.com/?q=斗罗 大陆&x"
        );
        assert_eq!(
            render_template("https://e.com/?q={params_enc.q}", &params),
            "https://e.com/?q=%E6%96%97%E7%BD%97%20%E5%A4%A7%E9%99%86%26x"
        );
        // 不认识的占位符原样保留，交给 placeholders::expand
        assert_eq!(
            render_template("{clipboard} {params.none}", &params),
            "{clipboard} "
        );
    }

    #[test]
    fn manifest_actions_expand_params_and_kinds() {
        let mut manifest = sample_manifest("author.search");
        manifest.actions.push(ManifestStep {
            kind: "Keys".into(),
            value: "Ctrl+L".into(),
            delay_ms: 40,
            params: BTreeMap::from([("x".to_string(), "{params.query}".to_string())]),
            ..Default::default()
        });
        let mut user = BTreeMap::new();
        user.insert("query".to_string(), "hello world".to_string());
        let steps = expand_manifest_actions(&manifest, &user, 250).unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].kind, ActionKind::Url);
        assert_eq!(
            steps[0].value,
            "https://www.bing.com/search?q=hello world&n=5"
        );
        assert_eq!(steps[0].delay_ms, 0);
        assert_eq!(steps[1].kind, ActionKind::Keys);
        assert_eq!(steps[1].value, "Ctrl+L");
        assert_eq!(steps[1].delay_ms, 290, "最后一步带上扩展动作自己的 delay");
        assert_eq!(steps[1].params.get("x").map(String::as_str), Some("hello world"));

        // 脚本扩展不展开成普通动作
        let mut script_manifest = sample_manifest("author.script");
        script_manifest.actions.clear();
        script_manifest.script = Some(ScriptSpec {
            command: vec!["python".into(), "main.py".into()],
            ..Default::default()
        });
        assert!(expand_manifest_actions(&script_manifest, &user, 0).is_none());
    }

    #[test]
    fn version_comparison() {
        assert!(version_newer("1.2.0", "1.1.9"));
        assert!(version_newer("1.10", "1.9"));
        assert!(version_newer("2", "1.9.9"));
        assert!(!version_newer("1.2.0", "1.2.0"));
        assert!(!version_newer("1.2", "1.2.1"));
        assert!(version_newer("v1.2.1-beta", "1.2.0"));
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn parse_script_output_handles_json_and_plain_text() {
        let ok = parse_script_output(
            "log line\n{\"ok\": true, \"message\": \"hi\", \"clipboard\": \"abc\"}",
            "",
            true,
            false,
            8000,
        );
        assert!(ok.ok);
        assert_eq!(ok.message, "hi");
        assert_eq!(ok.clipboard.as_deref(), Some("abc"));

        let fail = parse_script_output(
            "{\"ok\": false, \"error\": \"boom\"}",
            "",
            true,
            false,
            8000,
        );
        assert!(!fail.ok);
        assert_eq!(fail.message, "boom");

        let plain = parse_script_output("hello", "", true, false, 8000);
        assert!(plain.ok);
        assert_eq!(plain.message, "hello");

        let bad = parse_script_output("", "Traceback: nope", false, false, 8000);
        assert!(!bad.ok);
        assert!(bad.message.contains("Traceback"));

        let timeout = parse_script_output("", "", false, true, 500);
        assert!(!timeout.ok);
        assert!(timeout.message.contains("超时"));
    }

    #[test]
    fn index_parses_object_and_array_forms() {
        let object = br#"{"api":1,"extensions":[{"id":"a.b","name":"A","version":"1.0","download_url":"https://e.com/a.zip","sha256":"ab"}]}"#;
        let entries = parse_index(object).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].download, "https://e.com/a.zip");
        assert_eq!(entries[0].version, "1.0");

        let array = br#"[{"id":"x","download":"https://e.com/x.zip"}]"#;
        let entries = parse_index(array).unwrap();
        assert_eq!(entries[0].name, "x");
        assert_eq!(entries[0].version, "0.0.0");

        // 缺 download 的丢掉了
        assert!(parse_index(br#"[{"id":"x"}]"#).unwrap().is_empty());
        assert!(parse_index(b"not json").is_err());
    }

    #[test]
    fn scan_root_reports_invalid_and_dedupes() {
        let dir = std::env::temp_dir().join(format!(
            "runany-ext-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("extensions");
        // 有效扩展
        let good = root.join("good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(
            good.join("manifest.json"),
            r#"{"id":"good.ext","name":"Good","version":"1.0","actions":[{"kind":"Url","value":"https://e.com"}]}"#,
        )
        .unwrap();
        // 同 ID 的重复项（按目录名排序在后，所以会被当成重复项忽略）
        let dup = root.join("zdup");
        std::fs::create_dir_all(&dup).unwrap();
        std::fs::write(
            dup.join("manifest.json"),
            r#"{"id":"good.ext","actions":[{"kind":"Url","value":"https://e.com"}]}"#,
        )
        .unwrap();
        // 坏 JSON
        let broken = root.join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("manifest.json"), "{ not json").unwrap();
        // 临时目录应被忽略
        let hidden = root.join(".tmp-unzip");
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::write(hidden.join("manifest.json"), "{}").unwrap();

        let mut state = StateFile::default();
        state.extensions.insert(
            "good.ext".into(),
            StoredExt {
                enabled: true,
                ..Default::default()
            },
        );
        let list = scan_root(&root, &state);
        assert_eq!(list.len(), 3, "临时目录不参与扫描：{:?}", list.iter().map(|e| &e.dir_name).collect::<Vec<_>>());
        let good = list.iter().find(|e| e.dir_name == "good").unwrap();
        assert!(good.is_valid());
        assert!(good.enabled);
        let dup = list.iter().find(|e| e.dir_name == "zdup").unwrap();
        assert!(dup.error.as_deref().unwrap_or("").contains("重复"));
        let broken = list.iter().find(|e| e.dir_name == "broken").unwrap();
        assert!(broken.error.as_deref().unwrap_or("").contains("格式错误"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_permissions_are_reported() {
        let ext = Extension {
            dir: PathBuf::from("x"),
            dir_name: "x".into(),
            manifest: {
                let mut m = sample_manifest("p");
                m.permissions = vec!["network".into(), "clipboard".into()];
                m
            },
            enabled: false,
            consented: vec!["network".into()],
            source: String::new(),
            error: None,
            icon_path: None,
        };
        assert_eq!(ext.pending_permissions(), vec!["clipboard".to_string()]);
        assert!(ext.has_pending_permissions());
    }

    #[test]
    fn template_creates_valid_extension_and_uninstalls() {
        let dir = std::env::temp_dir().join(format!(
            "runany-ext-tpl-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("extensions");
        let state_path = dir.join("extensions-state.json");

        let json_dir = create_template_at(&root, "My Search", false).unwrap();
        assert_eq!(json_dir.file_name().unwrap().to_string_lossy(), "my-search");
        assert!(json_dir.join("manifest.json").is_file());
        assert!(json_dir.join("README.md").is_file());
        // 同名再建一次自动加序号
        let again = create_template_at(&root, "My Search", false).unwrap();
        assert_eq!(again.file_name().unwrap().to_string_lossy(), "my-search-2");

        let script_dir = create_template_at(&root, "demo-script", true).unwrap();
        assert!(script_dir.join("main.py").is_file());

        let state = StateFile::default();
        let list = scan_root(&root, &state);
        assert_eq!(list.len(), 3);
        assert!(list.iter().all(|ext| ext.is_valid()), "{:?}", list.iter().map(|e| &e.error).collect::<Vec<_>>());

        // 启用 → 状态落盘 → 重新扫描能看到 enabled
        let mut state = read_state_from(Some(&state_path));
        state.extensions.insert(
            "my-search".into(),
            StoredExt {
                enabled: true,
                ..Default::default()
            },
        );
        write_state_to(&state_path, &state).unwrap();
        let list = scan_root(&root, &read_state_from(Some(&state_path)));
        assert!(list.iter().find(|e| e.id() == "my-search").unwrap().enabled);

        // 卸载：目录和状态都没了
        state.extensions.insert(
            "demo-script".into(),
            StoredExt::default(),
        );
        write_state_to(&state_path, &state).unwrap();
        uninstall_at(&root, Some(&state_path), "demo-script").unwrap();
        assert!(!script_dir.exists());
        assert!(!read_state_from(Some(&state_path)).extensions.contains_key("demo-script"));
        assert!(uninstall_at(&root, Some(&state_path), "demo-script").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_install_and_update_roundtrip() {
        // 先建一个模板，再交给系统 tar 打成 zip，再用扩展自己的安装流程装进另一个根目录
        let dir = std::env::temp_dir().join(format!(
            "runany-ext-zip-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let src_root = dir.join("src");
        let created = create_template_at(&src_root, "zip-demo", false).unwrap();
        let zip_path = dir.join("zip-demo.zip");
        let status = hidden_command(&tar_program())
            .arg("-a")
            .arg("-cf")
            .arg(&zip_path)
            .arg("-C")
            .arg(&src_root)
            .arg("zip-demo")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !status.map(|s| s.success()).unwrap_or(false) || !zip_path.is_file() {
            eprintln!("跳过 zip 安装测试：系统 tar 不支持打 zip");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let bytes = std::fs::read(&zip_path).unwrap();
        let dest_root = dir.join("dest");
        let state_path = dir.join("state.json");
        let id = install_zip_bytes_at(&dest_root, Some(&state_path), &bytes, "test").unwrap();
        assert_eq!(id, "zip-demo");
        assert!(dest_root.join("zip-demo").join("manifest.json").is_file());
        let state = read_state_from(Some(&state_path));
        assert_eq!(state.extensions.get("zip-demo").unwrap().source, "test");

        // 改一下版本再装一次（更新），旧目录被替换
        let manifest_path = created.join("manifest.json");
        let mut manifest: Manifest =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest.version = "2.0.0".into();
        std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
        let status = hidden_command(&tar_program())
            .arg("-a")
            .arg("-cf")
            .arg(&zip_path)
            .arg("-C")
            .arg(&src_root)
            .arg("zip-demo")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        assert!(status.map(|s| s.success()).unwrap_or(false));
        let bytes = std::fs::read(&zip_path).unwrap();
        assert_eq!(
            install_zip_bytes_at(&dest_root, Some(&state_path), &bytes, "test").unwrap(),
            "zip-demo"
        );
        let list = scan_root(&dest_root, &read_state_from(Some(&state_path)));
        let updated = list.iter().find(|ext| ext.id() == "zip-demo").unwrap();
        assert_eq!(updated.manifest.version, "2.0.0");

        // 不是 zip 的直接拒绝
        assert!(install_zip_bytes_at(&dest_root, Some(&state_path), b"not a zip", "test").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn find_python() -> Option<PathBuf> {
        let paths = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("python.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn script_ext(dir: &Path, command: Vec<String>, timeout_ms: Option<u32>) -> Extension {
        let manifest = Manifest {
            id: "test.script".into(),
            name: "测试脚本".into(),
            version: "1.0.0".into(),
            api: API_VERSION,
            params: vec![ParamSpec {
                key: "name".into(),
                label: "名字".into(),
                kind: "text".into(),
                default: "世界".into(),
                ..Default::default()
            }],
            script: Some(ScriptSpec {
                command,
                args: Vec::new(),
                timeout_ms,
            }),
            ..Default::default()
        };
        Extension {
            dir: dir.to_path_buf(),
            dir_name: "test-script".into(),
            manifest,
            enabled: true,
            consented: Vec::new(),
            source: String::new(),
            error: None,
            icon_path: None,
        }
    }

    #[test]
    fn script_extension_reads_context_and_reports_json() {
        let Some(python) = find_python() else {
            eprintln!("跳过脚本执行测试：PATH 里没有 python.exe");
            return;
        };
        let dir = std::env::temp_dir().join(format!(
            "runany-ext-run-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.py"), SCRIPT_TEMPLATE_PY).unwrap();
        let ext = script_ext(
            &dir,
            vec![python.display().to_string(), "main.py".into()],
            Some(8000),
        );
        let mut user = BTreeMap::new();
        user.insert("name".to_string(), "阿软".to_string());
        let outcome = run_script(&ext, &user);
        assert!(outcome.ok, "脚本应执行成功：{}", outcome.message);
        assert!(outcome.message.contains("阿软"), "message = {}", outcome.message);
        assert!(!logs().is_empty());

        // 超时：进程树被杀掉，返回超时说明
        let slow = script_ext(
            &dir,
            vec![
                python.display().to_string(),
                "-c".into(),
                "import time; time.sleep(30)".into(),
            ],
            Some(600),
        );
        let started = Instant::now();
        let outcome = run_script(&slow, &BTreeMap::new());
        assert!(!outcome.ok);
        assert!(outcome.message.contains("超时"), "message = {}", outcome.message);
        assert!(started.elapsed().as_secs() < 10, "超时后应及时返回");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtins_are_valid_and_ensure_only_fills_missing() {
        assert!(!BUILTIN_EXTENSIONS.is_empty());
        for builtin in BUILTIN_EXTENSIONS {
            let (_, manifest_text) = builtin
                .files
                .iter()
                .find(|(name, _)| *name == "manifest.json")
                .expect("内置扩展必须有 manifest.json");
            let mut manifest: Manifest = serde_json::from_str(manifest_text)
                .unwrap_or_else(|err| panic!("{} 的 manifest 解析失败：{err}", builtin.id));
            normalize_manifest(&mut manifest);
            validate_manifest(&manifest)
                .unwrap_or_else(|err| panic!("{} 的 manifest 不合法：{err}", builtin.id));
            assert_eq!(manifest.id, builtin.id, "目录名必须和 manifest.id 一致");
        }

        let dir = std::env::temp_dir().join(format!(
            "runany-ext-builtin-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("extensions");
        let state_path = dir.join("state.json");

        // 第一次：全部落盘 + 状态里默认启用
        let total = BUILTIN_EXTENSIONS.len();
        assert_eq!(ensure_builtins_at(&root, Some(&state_path)), total);
        let state = read_state_from(Some(&state_path));
        assert_eq!(state.extensions.len(), total);
        for builtin in BUILTIN_EXTENSIONS {
            let entry = state.extensions.get(builtin.id).unwrap();
            assert!(entry.enabled);
            assert_eq!(entry.source, "builtin");
        }
        let list = scan_root(&root, &state);
        assert_eq!(list.len(), total);
        assert!(list.iter().all(|ext| ext.is_valid()), "{:?}", list.iter().map(|e| &e.error).collect::<Vec<_>>());

        // 第二次：什么都不干
        assert_eq!(ensure_builtins_at(&root, Some(&state_path)), 0);

        // 用户停用一个 → 删掉它的目录 → 再 ensure：目录补回来，但仍保持停用
        let mut state = read_state_from(Some(&state_path));
        state.extensions.get_mut("runany.bing-search").unwrap().enabled = false;
        write_state_to(&state_path, &state).unwrap();
        std::fs::remove_dir_all(root.join("runany.bing-search")).unwrap();
        assert_eq!(ensure_builtins_at(&root, Some(&state_path)), 1);
        let state = read_state_from(Some(&state_path));
        assert!(!state.extensions.get("runany.bing-search").unwrap().enabled);
        assert!(root.join("runany.bing-search").join("manifest.json").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ai_prompt_mentions_manifest_and_script_protocol() {
        let prompt = ai_prompt();
        assert!(prompt.contains("manifest.json"));
        assert!(prompt.contains("params"));
        assert!(prompt.contains("RUNANY_EXT_CONTEXT") || prompt.contains("stdin"));
        assert!(prompt.len() > 1000);
    }

    #[test]
    fn slugify_makes_safe_directory_names() {
        assert_eq!(slugify("My Search"), "my-search");
        assert_eq!(slugify("网页搜索"), "my-extension");
        assert_eq!(slugify("  "), "my-extension");
        assert_eq!(slugify("a/b\\c"), "abc");
        assert_eq!(slugify("hello_world-2"), "hello_world-2");
    }
}
