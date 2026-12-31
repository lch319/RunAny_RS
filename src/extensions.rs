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

/// 默认的在线索引地址：GitHub 主源。
pub const GITHUB_INDEX_URL: &str =
    "https://raw.githubusercontent.com/lch319/RunAny_RS/main/extensions/index.json";
/// 国内镜像源：Gitee 仓库里的 `extensions/index.gitee.json`（下载地址也指向 Gitee）。
pub const GITEE_INDEX_URL: &str =
    "https://gitee.com/lch319/RunAny_RS/raw/main/extensions/index.gitee.json";

/// 在线扩展索引地址的一条来源（用户可以自由启用 / 停用 / 添加多条）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSource {
    pub url: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

/// 内置的两条默认索引源：GitHub + Gitee（国内网络访问不了 GitHub 时自动靠 Gitee）。
pub fn default_index_sources() -> Vec<IndexSource> {
    vec![
        IndexSource {
            url: GITHUB_INDEX_URL.to_string(),
            enabled: true,
        },
        IndexSource {
            url: GITEE_INDEX_URL.to_string(),
            enabled: true,
        },
    ]
}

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
pub const KNOWN_PERMISSIONS: [(&str, &str); 9] = [
    ("network", "网络访问"),
    ("files", "读写文件"),
    ("clipboard", "剪贴板"),
    ("run", "启动程序"),
    ("shell", "执行系统命令"),
    ("dialog", "弹出文件对话框"),
    ("audio", "播放音频 / 朗读"),
    ("extensions", "调用其它扩展"),
    ("system", "系统信息与模拟按键"),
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

/// 从多语言映射里按当前界面语言挑一个（`{"en": "...", "zh-CN": "..."}`）。
fn resolve_localized_map(map: &std::collections::BTreeMap<String, String>) -> String {
    let english = crate::i18n::is_english();
    let try_keys: &[&str] = if english {
        &["en", "en-us", "en-gb", "en-US", "en-US"]
    } else {
        &["zh-cn", "zh-hans", "zh", "zh-CN", "zh-Hans", "zh-tw", "zh-hant"]
    };
    for key in try_keys {
        if let Some(value) = map.get(*key) {
            if !value.trim().is_empty() {
                return value.clone();
            }
        }
    }
    map.iter()
        .find(|(_, value)| !value.trim().is_empty())
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

fn value_as_localized(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Object(_) => serde_json::from_value::<std::collections::BTreeMap<String, String>>(
            value.clone(),
        )
        .ok()
        .map(|map| resolve_localized_map(&map)),
        _ => None,
    }
}

/// 多语言字段：`"中文"` 或 `{"zh-CN": "中文", "en": "English"}`。
/// 读盘时按当前界面语言挑好，其余地方照旧当 `String` 用。
fn de_localized<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text,
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => value_as_localized(&other).unwrap_or_default(),
    })
}

/// 作者：`"名字"` 或 `{"name": "名字", "url": "https://..."}`。
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Author {
    pub name: String,
    pub url: String,
}

impl<'de> Deserialize<'de> for Author {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Option::<Value>::deserialize(deserializer)?;
        Ok(match value {
            None | Some(Value::Null) => Author::default(),
            Some(Value::String(name)) => Author {
                name,
                url: String::new(),
            },
            Some(Value::Object(map)) => {
                let name_value = map.get("name").cloned().unwrap_or(Value::Null);
                let url = map
                    .get("url")
                    .or_else(|| map.get("homepage"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let name = value_as_localized(&name_value).unwrap_or_default();
                // 也可能是 `{ "zh-CN": "作者", "en": "Author", "url": "..." }` 这种直接本地化写法
                if name.is_empty() {
                    let mut map_strings = std::collections::BTreeMap::new();
                    for (key, value) in &map {
                        if let Some(text) = value.as_str() {
                            map_strings.insert(key.clone(), text.to_string());
                        }
                    }
                    Author {
                        name: resolve_localized_map(&map_strings),
                        url,
                    }
                } else {
                    Author { name, url }
                }
            }
            Some(other) => Author {
                name: other.to_string(),
                url: String::new(),
            },
        })
    }
}

/// 结果管道：脚本 / JS 返回的 `result` 怎么处理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AfterMode {
    /// 沿用老行为：`message` 弹提示、`clipboard` 写剪贴板；返回字符串时当提示文字
    #[default]
    Auto,
    /// 把 `result` 复制到剪贴板（`message` 仍可作提示）
    CopyResult,
    /// 把 `result` 粘贴到前台窗口（走剪贴板粘贴并还原）
    PasteResult,
    /// 把 `result` 作为提示显示（与 Auto 类似，但明确优先用 result）
    ShowResult,
    /// 多行结果气泡预览（可滚动的卡片，长文本也看得清）
    PreviewResult,
}

/// `path` 类型选项的自动探测规则（环境变量 → 注册表 App Paths → 常见路径 → PATH）。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DetectSpec {
    #[serde(alias = "envs")]
    pub env: Vec<String>,
    #[serde(alias = "app_name")]
    pub app_names: Vec<String>,
    pub executable: String,
    pub candidates: Vec<String>,
}

/// 扩展级选项（全局共享的配置，比如 API Key、程序路径、默认语言）。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OptionSpec {
    #[serde(alias = "identifier")]
    pub key: String,
    #[serde(deserialize_with = "de_localized")]
    pub label: String,
    /// `text` / `secret` / `path` / `number` / `range` / `bool` / `select`
    #[serde(rename = "type", deserialize_with = "string_or_scalar")]
    pub kind: String,
    #[serde(deserialize_with = "string_or_scalar")]
    pub default: String,
    pub placeholder: String,
    pub options: Vec<ParamOption>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    pub unit: String,
    /// `path` 用：文件后缀过滤（`["exe"]`），空 = 不限制
    pub filters: Vec<String>,
    pub detect: Option<DetectSpec>,
}

impl OptionSpec {
    pub fn normalized_kind(&self) -> &'static str {
        match self.kind.trim().to_ascii_lowercase().as_str() {
            "secret" | "password" | "credential" | "apikey" | "api_key" => "secret",
            "path" | "file" | "program" => "path",
            "number" | "int" | "integer" | "float" => "number",
            "range" | "slider" => "range",
            "bool" | "boolean" | "toggle" | "switch" => "bool",
            "select" | "choice" | "enum" | "multiple" => "select",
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

    pub fn is_secret(&self) -> bool {
        self.normalized_kind() == "secret"
    }

    /// 没填时用的默认值（secret 默认为空）。
    pub fn effective_default(&self) -> String {
        let raw = self.default.trim();
        match self.normalized_kind() {
            "secret" => String::new(),
            "bool" => {
                if matches!(raw.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes") {
                    "1".into()
                } else {
                    "0".into()
                }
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
            "number" | "range" => {
                let mut text = if raw.is_empty() {
                    self.min.map(format_number).unwrap_or_else(|| "0".into())
                } else {
                    raw.to_string()
                };
                if let Ok(value) = text.parse::<f64>() {
                    if let Some(min) = self.min {
                        if value < min {
                            text = format_number(min);
                        }
                    }
                    if let Some(max) = self.max {
                        if text.parse::<f64>().map(|v| v > max).unwrap_or(false) {
                            text = format_number(max);
                        }
                    }
                }
                text
            }
            _ => raw.to_string(),
        }
    }
}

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
                label: Option<Value>,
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
                let label = label
                    .and_then(|raw| value_as_localized(&raw))
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| value.clone());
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
    #[serde(deserialize_with = "de_localized")]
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
    /// 运行时：空 / `"external"` = 外部解释器（老行为）；`"js"` = 内嵌 QuickJS。
    #[serde(deserialize_with = "string_or_scalar")]
    pub runtime: String,
    /// 解释器 + 脚本：数组 `["python", "main.py"]` 或字符串 `"python main.py"`（外部运行时用）。
    #[serde(deserialize_with = "de_command")]
    pub command: Vec<String>,
    /// 追加在 `command` 后面的参数。
    pub args: Vec<String>,
    /// 超时毫秒；留空 = 8000。
    pub timeout_ms: Option<u32>,
    /// `runtime: "js"`：直接内联的 JS 代码（推荐，AI 生成最省事）。
    #[serde(deserialize_with = "string_or_scalar")]
    pub code: String,
    /// `runtime: "js"`：扩展目录里的 .js 文件（`code` 为空时读它，保存即生效）。
    #[serde(deserialize_with = "string_or_scalar")]
    pub main: String,
}

impl ScriptSpec {
    pub fn is_js(&self) -> bool {
        matches!(self.runtime.trim().to_ascii_lowercase().as_str(), "js" | "javascript" | "quickjs")
    }
}

/// `manifest.json` 的原样结构。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub id: String,
    #[serde(deserialize_with = "de_localized")]
    pub name: String,
    pub version: String,
    pub api: u32,
    pub author: Author,
    #[serde(deserialize_with = "de_localized")]
    pub description: String,
    pub homepage: String,
    pub icon: String,
    pub tags: Vec<String>,
    pub permissions: Vec<String>,
    pub params: Vec<ParamSpec>,
    /// 扩展级选项（键值对默认值之外，运行时合到脚本 / JS 的 `options` 里）
    pub options: Vec<OptionSpec>,
    /// 显示门禁（与选中内容相关）：`text` / `url` / `isurl` / `email` / `path` / `file` / `folder` /
    /// `paste` / `!url` / `option-键=值`；命中时还会把选中内容「收窄」成交给脚本的那一段
    pub requires: Vec<String>,
    /// 收窄用正则：命中才显示，`selection` 变成第 1 个捕获组（没有捕获组就是整个匹配）
    pub regex: String,
    /// 执行前是否先抓一次当前选中内容交给扩展（脚本扩展默认 `true`）。
    /// 不需要划词的纯工具型扩展写 `false`，可避免按快捷键时白发一次 Ctrl+C。
    #[serde(alias = "grabSelection")]
    pub grab_selection: Option<bool>,
    /// 结果管道：`auto` / `copy-result` / `paste-result` / `show-result` / `preview-result`
    pub after: AfterMode,
    /// 最低软件版本（如 `"0.3.9"`），低于时拒绝加载并提示升级
    pub min_version: String,
    /// 这个扩展对外提供的能力标签（给 `runany.extensions.list()` 和别的扩展看，如 `"translate"`、`"format-json"`）
    pub provides: Vec<String>,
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
            author: Author::default(),
            description: String::new(),
            homepage: String::new(),
            icon: String::new(),
            tags: Vec::new(),
            permissions: Vec::new(),
            params: Vec::new(),
            options: Vec::new(),
            requires: Vec::new(),
            regex: String::new(),
            grab_selection: None,
            after: AfterMode::Auto,
            min_version: String::new(),
            provides: Vec::new(),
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
    manifest.author.name = manifest.author.name.trim().to_string();
    manifest.author.url = manifest.author.url.trim().to_string();
    if let Some(script) = &mut manifest.script {
        script.runtime = script.runtime.trim().to_ascii_lowercase();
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
        script.main = script.main.trim().to_string();
        if script.main.is_empty() {
            // 保持内联代码原样（不 trim 掉换行缩进也无所谓）
        }
    }
    manifest.requires = manifest
        .requires
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();
    manifest.provides = manifest
        .provides
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();
    manifest.provides.sort();
    manifest.provides.dedup();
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
    let mut seen_options = std::collections::HashSet::new();
    for option in &manifest.options {
        let key = option.key.trim();
        if key.is_empty() {
            return Err("options 里有选项没写 key（或 identifier）".into());
        }
        if !key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        {
            return Err(format!("选项 key「{key}」只能用英文、数字、_ - ."));
        }
        if !seen_options.insert(key.to_string()) {
            return Err(format!("选项 key「{key}」重复了"));
        }
        let kind = option.kind.trim().to_ascii_lowercase();
        let known = matches!(
            kind.as_str(),
            "text" | "string" | "textarea" | "secret" | "password" | "credential" | "apikey"
                | "api_key" | "path" | "file" | "program" | "number" | "int" | "integer"
                | "float" | "range" | "slider" | "bool" | "boolean" | "toggle" | "switch"
                | "select" | "choice" | "enum" | "multiple"
        );
        if !known {
            return Err(format!(
                "选项「{key}」的 type「{}」不认识（可用：text / secret / path / number / range / bool / select）",
                option.kind
            ));
        }
        if option.normalized_kind() == "select" && option.options.is_empty() {
            return Err(format!("选项「{key}」是 select，需要给 options"));
        }
        if matches!(option.normalized_kind(), "number" | "range") {
            if let (Some(min), Some(max)) = (option.min, option.max) {
                if min > max {
                    return Err(format!("选项「{key}」的 min 大于 max"));
                }
            }
        }
        if let Some(detect) = &option.detect {
            if option.normalized_kind() != "path" {
                return Err(format!("选项「{key}」写了 detect，但 type 不是 path"));
            }
            let _ = detect;
        }
    }
    for req in &manifest.requires {
        let raw = req.trim().trim_start_matches('!').to_ascii_lowercase();
        if raw.is_empty() {
            return Err("requires 里有空项".into());
        }
        let known = matches!(
            raw.as_str(),
            "text" | "url" | "httpurl" | "isurl" | "email" | "path" | "file" | "folder" | "paste"
        );
        if !known && !raw.starts_with("option-") && !raw.starts_with("option:") {
            return Err(format!(
                "requires 里的「{req}」不认识（可用：text / url / isurl / email / path / file / folder / paste / option-键=值，前面可加 ! 取反）"
            ));
        }
    }
    if !manifest.regex.trim().is_empty() {
        if let Err(err) = regex::Regex::new(manifest.regex.trim()) {
            return Err(format!("regex 不是合法正则：{err}"));
        }
    }
    if !manifest.min_version.trim().is_empty() {
        let current = env!("CARGO_PKG_VERSION");
        if version_newer(manifest.min_version.trim(), current) {
            return Err(format!(
                "此扩展需要 RunAny_RS {} 或更新版本（当前 {}），请先升级软件；若不需要限制版本，删掉 manifest.json 里的 min_version 再重新加载",
                manifest.min_version.trim(),
                current
            ));
        }
    }
    match &manifest.script {
        Some(script) => {
            if !manifest.actions.is_empty() {
                return Err("script 和 actions 只能写一个（脚本扩展写 script，无代码扩展写 actions）".into());
            }
            if script.is_js() {
                if script.code.trim().is_empty() && script.main.trim().is_empty() {
                    return Err("JS 脚本扩展要写 script.code（内联代码）或 script.main（.js 文件路径）".into());
                }
                if !script.main.trim().is_empty()
                    && !resolve_inside(Path::new(""), &script.main.replace('\\', "/"))
                        .is_some()
                {
                    return Err("script.main 不能跳出扩展目录".into());
                }
            } else if script.command.is_empty() {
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
    /// 扩展级选项的用户值（secret 类型的单独存 `extensions-secrets.json`，不在这里）
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct StateFile {
    #[serde(default)]
    extensions: BTreeMap<String, StoredExt>,
    #[serde(default)]
    dev_mode: bool,
    /// 多索引源（新版）；为空时回退到旧版的单 `index_url` 或内置 GitHub + Gitee。
    #[serde(default)]
    index_sources: Vec<IndexSource>,
    /// 旧版单索引地址，仅用于老配置迁移；迁移后保存会清空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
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
            if script.is_js() {
                return if crate::i18n::is_english() {
                    "JS script · built-in".into()
                } else {
                    "JS 脚本 · 内嵌运行时".into()
                };
            }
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

fn normalized_index_sources(raw: &[IndexSource]) -> Vec<IndexSource> {
    let mut out: Vec<IndexSource> = Vec::new();
    for source in raw {
        let url = source.url.trim();
        if url.is_empty() {
            continue;
        }
        if out.iter().any(|known| known.url.eq_ignore_ascii_case(url)) {
            continue;
        }
        out.push(IndexSource {
            url: url.to_string(),
            enabled: source.enabled,
        });
    }
    out
}

/// 当前生效的索引源列表（含启用 / 停用状态）。
///
/// 老配置只有单个 `index_url`：保留它作为额外启用源，同时补上内置 GitHub + Gitee，
/// 这样老用户自定义的地址不会丢，也能立即享受到双源容错。
pub fn index_sources() -> Vec<IndexSource> {
    let state = load_state();
    if !state.index_sources.is_empty() {
        return normalized_index_sources(&state.index_sources);
    }
    let mut out = default_index_sources();
    let legacy = state.index_url.trim();
    if !legacy.is_empty() && legacy != GITHUB_INDEX_URL && legacy != GITEE_INDEX_URL {
        out.push(IndexSource {
            url: legacy.to_string(),
            enabled: true,
        });
    }
    normalized_index_sources(&out)
}

/// 保存多索引源列表（清空旧版单地址字段）。
pub fn set_index_sources(sources: &[IndexSource]) -> Result<(), String> {
    let mut state = load_state();
    state.index_sources = normalized_index_sources(sources);
    state.index_url = String::new();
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

/// 曾经随 exe 内置的一批常用扩展（已下线）：启动时把自动装上的那几份清掉。
/// 只删「还是原样」的（author=RunAny_RS、version=1.0.0、状态来源 builtin/空）；
/// 用户自己改过、或者从 zip / 在线重装过的保留。
const RETIRED_BUILTINS: [&str; 10] = [
    "runany.ask-chatgpt",
    "runany.baidu-search",
    "runany.bilibili-search",
    "runany.bing-search",
    "runany.deepl-translate",
    "runany.github-search",
    "runany.google-search",
    "runany.google-translate",
    "runany.qr-code",
    "runany.zhihu-search",
];

pub fn cleanup_retired_builtins() -> usize {
    let Ok(root) = root_dir() else {
        return 0;
    };
    let state_path = state_path();
    let mut state = read_state_from(state_path.as_deref());
    let mut removed = 0usize;
    let mut changed = false;
    for id in RETIRED_BUILTINS {
        if let Some(stored) = state.extensions.get(id) {
            if !(stored.source.is_empty() || stored.source == "builtin") {
                continue;
            }
        }
        let dir = root.join(id);
        if dir.is_dir() {
            let original = std::fs::read(dir.join("manifest.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Manifest>(strip_bom(&bytes)).ok())
                .map(|manifest| {
                    manifest.id == id
                        && manifest.author.name.trim() == "RunAny_RS"
                        && manifest.version.trim() == "1.0.0"
                })
                .unwrap_or(false);
            if !original {
                continue;
            }
            if std::fs::remove_dir_all(&dir).is_err() {
                continue;
            }
            removed += 1;
        }
        if state.extensions.remove(id).is_some() {
            changed = true;
        }
    }
    if changed || removed > 0 {
        if let Some(path) = state_path {
            let _ = write_state_to(&path, &state);
        }
    }
    removed
}

/// 「让 AI 帮你写扩展」那段提示词（docs/extensions-ai-prompt.md，原样嵌进 exe 方便复制）。
pub fn ai_prompt() -> &'static str {
    include_str!("../docs/extensions-ai-prompt.md")
}

// ---------------------------------------------------------------------------
// 扩展级选项（options）：普通值进 extensions-state.json，密钥单独进 extensions-secrets.json
// ---------------------------------------------------------------------------

fn secrets_path() -> Option<PathBuf> {
    Some(crate::settings::config_path()?.with_file_name("extensions-secrets.json"))
}

fn read_secrets_from(path: Option<&Path>) -> BTreeMap<String, BTreeMap<String, String>> {
    path.and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_secrets_to(
    path: &Path,
    secrets: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建配置目录失败：{err}"))?;
    }
    let text = serde_json::to_string_pretty(secrets).map_err(|err| err.to_string())?;
    std::fs::write(path, text).map_err(|err| format!("写入扩展密钥失败：{err}"))
}

/// 某个扩展某个选项当前生效的值（默认值 / 用户值 / 密钥按类型合并，并展开占位符）。
pub fn option_value(ext: &Extension, key: &str) -> String {
    let Some(spec) = ext.manifest.options.iter().find(|option| option.key == key) else {
        return String::new();
    };
    if spec.is_secret() {
        let secrets = read_secrets_from(secrets_path().as_deref());
        if let Some(value) = secrets
            .get(ext.id())
            .and_then(|map| map.get(key))
            .filter(|value| !value.is_empty())
        {
            return value.clone();
        }
        return String::new();
    }
    let state = load_state();
    let stored = state
        .extensions
        .get(ext.id())
        .and_then(|entry| entry.options.get(key))
        .cloned()
        .unwrap_or_default();
    if stored.is_empty() {
        crate::placeholders::expand(&spec.effective_default())
    } else {
        stored
    }
}

/// 某个扩展自己的数据目录（storage.json 放这里；按需创建）。
pub fn data_dir_of(ext_id: &str) -> PathBuf {
    let base = crate::settings::config_path()
        .and_then(|path| path.parent().map(|parent| parent.to_path_buf()))
        .unwrap_or_else(|| std::env::temp_dir());
    let safe: String = ext_id
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') { ch } else { '_' })
        .collect();
    let dir = base.join("extensions-data").join(safe);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 某个扩展所有选项的生效值（脚本 / JS 的 `options` 上下文）。
pub fn effective_options(ext: &Extension) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for spec in &ext.manifest.options {
        out.insert(spec.key.clone(), option_value(ext, &spec.key));
    }
    out
}

/// 保存一个选项的值（由类型决定进 state 还是 secrets 文件）。
pub fn set_option_value(ext_id: &str, key: &str, value: &str) -> Result<(), String> {
    let Some(ext) = get(ext_id) else {
        return Err(format!("找不到扩展「{ext_id}」"));
    };
    let Some(spec) = ext.manifest.options.iter().find(|option| option.key == key) else {
        return Err(format!("扩展「{ext_id}」没有选项「{key}」"));
    };
    let value = value.to_string();
    if spec.is_secret() {
        let path = secrets_path().ok_or_else(|| "找不到配置目录".to_string())?;
        let mut secrets = read_secrets_from(Some(&path));
        let entry = secrets.entry(ext_id.to_string()).or_default();
        if value.is_empty() {
            entry.remove(key);
        } else {
            entry.insert(key.to_string(), value);
        }
        if entry.is_empty() {
            secrets.remove(ext_id);
        }
        return write_secrets_to(&path, &secrets);
    }
    let mut state = load_state();
    let entry = state.extensions.entry(ext_id.to_string()).or_default();
    if value.is_empty() {
        entry.options.remove(key);
    } else {
        entry.options.insert(key.to_string(), value);
    }
    save_state(&state)
}

/// 按 `detect` 规则猜一个路径选项的值（环境变量 → 常见路径 → 注册表 App Paths → PATH）。
pub fn detect_option_path(spec: &OptionSpec) -> Option<String> {
    let expand = |text: &str| -> String {
        let mut out = text.to_string();
        // %VAR% 和 {env:VAR} 都认
        for (key, value) in std::env::vars() {
            out = out.replace(&format!("%{key}%"), &value);
            out = out.replace(&format!("{{env:{key}}}"), &value);
        }
        crate::placeholders::expand(&out)
    };
    let check = |text: &str| -> Option<String> {
        let expanded = expand(text.trim().trim_matches('"'));
        if !expanded.is_empty() && Path::new(&expanded).is_file() {
            Some(expanded)
        } else {
            None
        }
    };
    if let Some(detect) = &spec.detect {
        for env_key in &detect.env {
            if let Ok(value) = std::env::var(env_key.trim()) {
                if let Some(found) = check(&value) {
                    return Some(found);
                }
            }
        }
        for candidate in &detect.candidates {
            if let Some(found) = check(candidate) {
                return Some(found);
            }
        }
        if !detect.executable.trim().is_empty() {
            let exe = detect.executable.trim();
            // 注册表 App Paths（HKCU 优先）
            if let Some(found) = crate::win32::app_path_from_registry(exe) {
                return Some(found);
            }
            // PATH / 本地程序索引
            let resolved = crate::progindex::resolve_command(exe);
            let first = resolved.split_whitespace().next().unwrap_or("").trim_matches('"');
            if let Some(found) = check(first) {
                return Some(found);
            }
        }
        for name in &detect.app_names {
            let exe = if name.to_ascii_lowercase().ends_with(".exe") {
                name.clone()
            } else {
                format!("{name}.exe")
            };
            if let Some(found) = crate::win32::app_path_from_registry(&exe) {
                return Some(found);
            }
        }
    }
    // 没写 detect 或者都没命中：默认值本身是路径的话也算
    if !spec.default.trim().is_empty() {
        return check(&spec.default);
    }
    None
}

// ---------------------------------------------------------------------------
// 选中内容门禁 / 收窄（requires + regex）
// ---------------------------------------------------------------------------

/// 要求匹配的选中内容上下文（不依赖界面：从 selection 或 Context 都能拼）。
pub struct ReqInput<'a> {
    pub text: &'a str,
    pub files: &'a [String],
    pub is_url: bool,
    pub is_file: bool,
    pub is_folder: bool,
    pub is_image: bool,
    pub kinds: &'a [crate::selection::SelectionKind],
}

fn kind_present(input: &ReqInput<'_>, kind: crate::selection::SelectionKind) -> bool {
    input.kinds.contains(&kind) || input.is_file || input.is_folder || input.is_image
}

fn has_url(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let mut best: Option<(usize, String)> = None;
    for scheme in ["https://", "http://"] {
        if let Some(pos) = lower.find(scheme) {
            if best.as_ref().map(|(at, _)| pos < *at).unwrap_or(true) {
                best = Some((pos, scheme.to_string()));
            }
        }
    }
    if let Some((pos, _)) = &best {
        let rest = &text[*pos..];
        let end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '）' | '，' | '。'))
            .unwrap_or(rest.len());
        let url = rest[..end].trim_end_matches(|ch: char| matches!(ch, '.' | ',' | ';' | ')' | ']' | '!' | '?'));
        if url.contains("://") && url.len() > 8 {
            return Some(url.to_string());
        }
    }
    // 选中的就是一个 `www.xxx.com`：补 http://
    let trimmed = text.trim();
    if trimmed.starts_with("www.") && trimmed.contains('.') {
        return Some(format!("http://{trimmed}"));
    }
    None
}

fn extract_email(text: &str) -> Option<String> {
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '%' | '+' | '-') {
            current.push(ch);
        } else if ch == '@' && !current.is_empty() {
            current.push(ch);
        } else if !current.is_empty() && current.contains('@') && current.contains('.') {
            let candidate = current.trim_matches(|c: char| matches!(c, '.' | '_' | '-' | '+')).to_string();
            if !candidate.starts_with('@') && !candidate.ends_with('@') {
                return Some(candidate);
            }
            current.clear();
        } else {
            current.clear();
        }
    }
    if current.contains('@') && current.contains('.') {
        let candidate = current.trim_matches(|c: char| matches!(c, '.' | '_' | '-' | '+')).to_string();
        if !candidate.starts_with('@') && !candidate.ends_with('@') {
            return Some(candidate);
        }
    }
    None
}

fn existing_path(input: &ReqInput<'_>, want: Option<bool>) -> Option<String> {
    // selection 抓到的文件路径最权威；没有再按文本行试一下
    for file in input.files {
        let path = Path::new(file);
        let matched = match want {
            None => path.exists(),
            Some(true) => path.is_file(),
            Some(false) => path.is_dir(),
        };
        if matched {
            return Some(file.clone());
        }
    }
    for line in input.text.lines() {
        let line = line.trim().trim_matches('"');
        if line.is_empty() {
            continue;
        }
        let path = Path::new(line);
        let matched = match want {
            None => path.exists(),
            Some(true) => path.is_file(),
            Some(false) => path.is_dir(),
        };
        if matched {
            return Some(line.to_string());
        }
    }
    None
}

/// 单条要求对当前输入的判定结果：`None` = 不满足；`Some(Narrowed)` = 满足且把文本收窄成什么样。
/// `Narrowed::Keep` 表示不改文本。
enum Narrowed {
    Keep,
    Text(String),
    Empty,
}

fn check_requirement(
    raw: &str,
    input: &ReqInput<'_>,
    options: &BTreeMap<String, String>,
    current: &mut Option<String>,
) -> Option<Narrowed> {
    let negated = raw.starts_with('!');
    let body = raw.trim_start_matches('!').trim();
    let lower = body.to_ascii_lowercase();
    let outcome: Option<Narrowed> = match lower.as_str() {
        "text" => Some(if input.text.trim().is_empty() {
            None
        } else {
            Some(Narrowed::Keep)
        }?),
        "paste" => Some(Narrowed::Keep),
        "url" | "httpurl" => match has_url(current.as_deref().unwrap_or(input.text)) {
            Some(url) => Some(Narrowed::Text(url)),
            None => None,
        },
        "isurl" => {
            let text = input.text.trim();
            if has_url(text).as_deref() == Some(text) {
                Some(Narrowed::Text(text.to_string()))
            } else {
                None
            }
        }
        "email" => match extract_email(current.as_deref().unwrap_or(input.text)) {
            Some(email) => Some(Narrowed::Text(email)),
            None => None,
        },
        "path" => match existing_path(input, None) {
            Some(path) => Some(Narrowed::Text(path)),
            None => None,
        },
        "file" => match existing_path(input, Some(true)) {
            Some(path) => Some(Narrowed::Text(path)),
            None => None,
        },
        "folder" => match existing_path(input, Some(false)) {
            Some(path) => Some(Narrowed::Text(path)),
            None => None,
        },
        _ => {
            if let Some(rest) = lower.strip_prefix("option-").or_else(|| lower.strip_prefix("option:")) {
                let (key, want) = rest.split_once('=').unwrap_or((rest, ""));
                let actual = options
                    .get(key.trim())
                    .cloned()
                    .or_else(|| {
                        // 大小写不敏感的键
                        options
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(key.trim()))
                            .map(|(_, v)| v.clone())
                    })
                    .unwrap_or_default();
                let matched = if want.is_empty() {
                    matches!(actual.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
                } else {
                    actual.trim().eq_ignore_ascii_case(want.trim())
                };
                Some(if matched { Narrowed::Keep } else { return None; })
            } else {
                // 校验时已经拦过未知项；运行时遇到未知项就当不限制
                Some(Narrowed::Keep)
            }
        }
    };
    let outcome = outcome?;
    if negated {
        // 取反：条件不成立才通过；不改变文本
        return Some(Narrowed::Keep);
    }
    Some(outcome)
}

fn requirement_matches(
    raw: &str,
    input: &ReqInput<'_>,
    options: &BTreeMap<String, String>,
    current: &mut Option<String>,
) -> bool {
    let negated = raw.starts_with('!');
    let body = raw.trim_start_matches('!').trim();
    if negated {
        let mut probe: Option<String> = current.clone();
        let mut probe_text = input.text.to_string();
        let probe_input = ReqInput {
            text: &probe_text,
            files: input.files,
            is_url: input.is_url,
            is_file: input.is_file,
            is_folder: input.is_folder,
            is_image: input.is_image,
            kinds: input.kinds,
        };
        let matched = check_requirement(body, &probe_input, options, &mut probe).is_some();
        let _ = &mut probe_text;
        return !matched;
    }
    match check_requirement(raw, input, options, current) {
        Some(Narrowed::Keep) => true,
        Some(Narrowed::Text(text)) => {
            *current = Some(text);
            true
        }
        Some(Narrowed::Empty) => {
            *current = Some(String::new());
            true
        }
        None => false,
    }
}

/// 按 `requires` + `regex` 判定并收窄：`Ok(Some(选定文本))` = 通过（`None` 表示不收窄、用原文），
/// `Err(说明)` = 不满足（菜单里不该出现 / 执行时报错）。
pub fn match_requirements(
    manifest: &Manifest,
    options: &BTreeMap<String, String>,
    input: &ReqInput<'_>,
) -> Result<Option<String>, String> {
    let mut current: Option<String> = None;
    for req in &manifest.requires {
        if !requirement_matches(req, input, options, &mut current) {
            return Err(describe_requirement(req));
        }
    }
    if !manifest.regex.trim().is_empty() {
        match regex::Regex::new(manifest.regex.trim()) {
            Ok(re) => {
                let source = current.clone().unwrap_or_else(|| input.text.to_string());
                match re.captures(&source) {
                    Some(captures) => {
                        let picked = captures
                            .get(1)
                            .or_else(|| captures.get(0))
                            .map(|m| m.as_str().to_string())
                            .unwrap_or_default();
                        current = Some(picked);
                    }
                    None => return Err("选中内容不符合这个扩展的正则匹配".into()),
                }
            }
            Err(err) => return Err(format!("扩展的 regex 无效：{err}")),
        }
    }
    Ok(current)
}

fn describe_requirement(raw: &str) -> String {
    let negated = raw.starts_with('!');
    let body = raw.trim_start_matches('!').trim();
    let lower = body.to_ascii_lowercase();
    let zh = match lower.as_str() {
        "text" => "这个扩展需要先选中一段文字",
        "url" | "httpurl" => "这个扩展需要选中内容里包含网址",
        "isurl" => "这个扩展需要选中的是一整个网址",
        "email" => "这个扩展需要选中内容里包含邮箱地址",
        "path" => "这个扩展需要选中一个存在的文件或文件夹路径",
        "file" => "这个扩展需要选中一个存在的文件",
        "folder" => "这个扩展需要选中一个存在的文件夹",
        "paste" => "这个扩展需要剪贴板里有内容",
        _ if lower.starts_with("option-") || lower.starts_with("option:") => {
            let rest = lower
                .trim_start_matches("option-")
                .trim_start_matches("option:");
            let key = rest.split('=').next().unwrap_or("");
            if negated {
                return crate::i18n::t("当前选项设置不满足这个扩展的显示条件").to_string();
            }
            return format!("{}：option-{key}=…", crate::i18n::t("当前选项设置不满足这个扩展的显示条件"));
        }
        _ => "选中内容不满足这个扩展的要求",
    };
    let zh = if negated { "当前选中内容不满足这个扩展的显示条件" } else { zh };
    crate::i18n::t_dynamic(zh).to_string()
}

/// 执行前的门禁检查（主线程）：不满足 requires / regex 时返回可直接提示的错误。
pub fn gate_extension(ext: &Extension) -> Result<(), String> {
    if ext.manifest.requires.is_empty() && ext.manifest.regex.trim().is_empty() {
        return Ok(());
    }
    prepared_selection(ext, None).map(|_| ())
}

/// 菜单构建时用：菜单项里只要有一条「扩展动作」指向的扩展不满足 requires / regex / option 条件，
/// 这一项就隐藏（和菜单项自己的「按选中内容筛选」一个效果）。
pub fn item_allows_context(item: &crate::settings::ItemSetting, context: &crate::selection::Context) -> bool {
    let has_ext = item
        .actions
        .iter()
        .any(|step| step.kind == crate::settings::ActionKind::Extension);
    if !has_ext {
        return true;
    }
    let input = ReqInput {
        text: &context.text,
        files: &context.files,
        is_url: has_url(&context.text).is_some(),
        is_file: context.has(crate::selection::SelectionKind::File),
        is_folder: context.has(crate::selection::SelectionKind::Folder),
        is_image: context.has(crate::selection::SelectionKind::Image),
        kinds: &context.kinds,
    };
    for step in &item.actions {
        if step.kind != crate::settings::ActionKind::Extension {
            continue;
        }
        let Some(ext) = enabled_cached(step.value.trim()) else {
            // 扩展没装 / 没启用：别按门禁藏，让用户点下去看到明确报错（或由设置页管）
            continue;
        };
        let manifest = &ext.manifest;
        if manifest.requires.is_empty() && manifest.regex.trim().is_empty() {
            continue;
        }
        let options = effective_options(&ext);
        if match_requirements(manifest, &options, &input).is_err() {
            return false;
        }
    }
    true
}

thread_local! {
    /// 菜单构建会反复问同一个扩展（每一项都要过门禁）：短缓存 300ms，免得每次都读盘。
    static EXT_CACHE: std::cell::RefCell<Option<(std::time::Instant, Vec<Extension>)>> =
        const { std::cell::RefCell::new(None) };
}

/// 带短缓存的「已启用扩展」查询（渲染/菜单构建路径用；设置页操作后不足 300ms 会略旧，可接受）。
pub fn enabled_cached(id: &str) -> Option<Extension> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let now = std::time::Instant::now();
    let hit = EXT_CACHE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some((at, list)) = slot.as_ref() {
            if now.duration_since(*at) < std::time::Duration::from_millis(300) {
                return list
                    .iter()
                    .find(|ext| ext.is_valid() && ext.enabled && ext.id() == id)
                    .cloned();
            }
        }
        let list = list();
        let found = list
            .iter()
            .find(|ext| ext.is_valid() && ext.enabled && ext.id() == id)
            .cloned();
        *slot = Some((now, list));
        found
    });
    hit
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

/// 按路径安装：文件夹走 `install_from_dir`，文件（.zip / .runaext）走 `install_zip_file`。
pub fn install_path(path: &Path) -> Result<String, String> {
    if path.is_dir() {
        install_from_dir(path)
    } else {
        install_zip_file(path)
    }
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
    let (manifest, readme, extra): (String, String, Option<(&str, String)>) = if script {
        (
            format!(
                r#"{{
  "id": "{id}",
  "name": "{name}",
  "version": "0.1.0",
  "api": 1,
  "author": "",
  "description": "我的 JS 脚本扩展（内嵌 QuickJS，无需安装任何解释器）",
  "icon": "text:JS",
  "permissions": [],
  "options": [
    {{ "key": "greeting", "label": "称呼", "type": "text", "default": "RunAny" }}
  ],
  "params": [],
  "script": {{
    "runtime": "js",
    "main": "main.js",
    "timeout_ms": 8000
  }}
}}
"#,
                name = if name.trim().is_empty() { &id } else { name.trim() }
            ),
            SCRIPT_TEMPLATE_README.to_string(),
            Some(("main.js", SCRIPT_TEMPLATE_MAIN_JS.to_string())),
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
  "icon": "text:搜",
  "options": [],
  "params": [
    {{ "key": "query", "label": "搜索内容", "type": "text", "default": "{{selection}}", "placeholder": "要搜索的内容" }}
  ],
  "after": "auto",
  "actions": [
    {{ "kind": "Url", "value": "https://www.bing.com/search?q={{params.query}}" }}
  ]
}}
"#,
                name = if name.trim().is_empty() { &id } else { name.trim() }
            ),
            JSON_TEMPLATE_README.to_string(),
            None,
        )
    };
    std::fs::write(dir.join("manifest.json"), manifest)
        .map_err(|err| format!("写入 manifest.json 失败：{err}"))?;
    std::fs::write(dir.join("README.md"), readme)
        .map_err(|err| format!("写入 README.md 失败：{err}"))?;
    if let Some((file_name, content)) = extra {
        std::fs::write(dir.join(file_name), content)
            .map_err(|err| format!("写入 {file_name} 失败：{err}"))?;
    }
    // 校验一下刚写出来的模板一定是合法的（不然是程序自己的 bug）
    if let Err(err) = read_manifest_validated(&dir) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("模板生成异常：{err}"));
    }
    Ok(dir)
}

const JSON_TEMPLATE_README: &str = "# 无代码扩展模板\n\n- `manifest.json`：`params` 是用户可填的参数，模板文本里用 `{params.键}` 引用（`{params_enc.键}` 会做 URL 编码）；`actions` 是依次执行的动作，`kind` 可用 `Run` / `Url` / `Keys` / `Text` / `Builtin`。\n- 改完保存，在设置 → 扩展中心点启用即可；菜单项编辑器里选「扩展动作」就能看到这个扩展和它的参数。\n";

const SCRIPT_TEMPLATE_README: &str = "# JS 脚本扩展模板\n\n- `manifest.json` 的 `script.runtime` 是 `js`：内嵌 QuickJS，异步执行（支持顶层 await / Promise；没有 setTimeout / setInterval，延时用 await sleep(ms)），不需要用户装 Python / Node。\n- `main.js` 就是脚本本体（也可以改回 `script.code` 内联）。改完保存，在设置 → 扩展中心禁用再启用（或重开菜单）即生效。\n- 最后 `return` 的值：字符串 / 数字当作 `result`，按 `after` 处理；也可以返回 `{ ok, result, message, clipboard, error }`。\n- **好看的结果界面用 `runany.showUI(doc)`**（文档对象：`{ title, subtitle, icon, accent, width, maxHeight, blocks: [...], actions: {...} }`）：块类型有 heading / text / markdown / code / kv / list / buttons / badges / progress / image / table / divider / spacer / row / col / box，控件有 input / toggle / select；按钮可以写原生动作（copy / paste / openUrl / openPath / close / set），也可以不写进 actions 让卡片把事件回传给脚本重跑（读 `runany.ui.event = { action, values }` 再调 `runany.showUI(...)` 刷新）。快捷封装：`runany.showText(markdown, opts)`、`runany.showImage(src, opts)`。\n- 完整 `runany` API：剪贴板（含图片 / 文件）、`dialog.openFile/openFolder/saveFile`、`fs.*`（读写 / base64 / 列表 / stat / 复制 / 移动 / 删除 / mkdir / tempPath）、`archive.list/unzip/zip`、`audio.play/stop/beep/speak`、`crypto.md5/sha1/sha256/sha512/hmac/uuid/randomBytes`、`base64` / `text.pinyinInitial`、`fetch` / `fetchAll`、`run` / `spawn` / `which`、`storage.get/set(ttl)/remove/keys/clear`、`extensions.list/call`、`env` / `pressKey` / `screen`、`openUrl` / `openPath` / `openHtml` / `notify` / `log` / `sleep`。用到哪些能力就在 `permissions` 里声明：network / files / clipboard / run / shell / dialog / audio / extensions / system。\n- `options` 是扩展级选项（在扩展中心「选项」里填一次），支持 text / secret / path / number / range / bool / select；`params` 是每个菜单项单独填的参数。\n- `requires` 可写 `[\"text\"]` / `[\"url\"]` / `[\"email\"]` / `[\"file\"]` / `[\"option-键=值\"]`，只在这些条件满足时出现，并把 `runany.input.text` 收窄成提取出来的那一段。\n- 完整规范和给 AI 的提示词：设置 → 扩展中心 →「让 AI 帮你写扩展」。\n";

const SCRIPT_TEMPLATE_MAIN_JS: &str = r#"// RunAny_RS JS 扩展模板（QuickJS，异步执行，支持顶层 await；没有 setTimeout / setInterval，延时用 await sleep(ms)）
// 说明见同目录 README.md；完整 API 见 设置 → 扩展中心 →「让 AI 帮你写扩展」的提示词。

const name = runany.options.greeting || "RunAny";
const text = runany.input.text || "";
const ev = runany.ui.event; // 首次运行为 null；点卡片按钮后为 { action, values }

// 点了「转大写」按钮：卡片把事件回传，脚本重新跑一遍
if (ev && ev.action === "upper") {
  runany.showText("**大写结果**\n\n" + text.toUpperCase(), {
    title: name + " · 大写结果",
    icon: "🔠",
    subtitle: "点「复制」或按 Esc 关闭"
  });
  return;
}

// 第一次运行：画一张结果卡片
runany.showUI({
  title: "你好，" + name + "！",
  subtitle: text ? "已选中 " + text.length + " 个字符" : "还没有选中文字",
  icon: "👋",
  accent: "blue",
  width: 420,
  blocks: [
    {
      type: "markdown",
      text: text ? "选中内容（最多显示 200 字）：\n\n> " + text.slice(0, 200) : "在任意程序里选中文字后再运行我试试。"
    },
    {
      type: "badges",
      items: [
        { text: "QuickJS 内嵌引擎", tone: "accent" },
        { text: "无需安装解释器", tone: "success" }
      ]
    },
    {
      type: "buttons",
      items: [
        { label: "转大写", action: "upper", variant: "primary", disabled: !text },
        { label: "复制原文", action: "copy" },
        { label: "关闭", action: "close", variant: "default" }
      ]
    }
  ],
  actions: {
    // 原生动作由卡片直接执行（不会重新跑脚本）
    "copy": { kind: "copy", text: text },
    "close": { kind: "close" }
    // "upper" 没写在这里 → 回传给脚本（见上面的 runany.ui.event 分支）
  }
});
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
    /// 在线条目可选声明的 RunAny_RS 最低版本（和扩展包 manifest 的 min_version 保持一致）：
    /// 高于当前程序版本时，扩展中心列表直接显示「需要 vX.Y.Z+」的禁用按钮，避免下载后才失败。
    pub min_version: String,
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

fn source_host_label(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

/// 按启用状态并发/逐个拉取多个索引源并合并结果（同一扩展 id 取版本更新的那条）。
///
/// 只要有一个源成功就返回合并后的列表；全部失败才报错，并列出每个源的失败原因。
pub fn fetch_index_sources(sources: &[IndexSource]) -> Result<Vec<IndexEntry>, String> {
    let enabled: Vec<&IndexSource> = sources
        .iter()
        .filter(|source| source.enabled && !source.url.trim().is_empty())
        .collect();
    if enabled.is_empty() {
        return Err("没有启用任何在线索引地址".into());
    }
    let mut merged: Vec<IndexEntry> = Vec::new();
    let mut ok_count = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for source in enabled {
        let url = source.url.trim();
        match fetch_index(url) {
            Ok(entries) => {
                ok_count += 1;
                for entry in entries {
                    if let Some(existing) = merged.iter_mut().find(|item| item.id == entry.id) {
                        if version_newer(&entry.version, &existing.version) {
                            *existing = entry;
                        }
                    } else {
                        merged.push(entry);
                    }
                }
            }
            Err(err) => errors.push(format!("{}：{err}", source_host_label(url))),
        }
    }
    if ok_count == 0 {
        return Err(errors.join("；"));
    }
    Ok(merged)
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
    /// 老式：直接写剪贴板的内容
    pub clipboard: Option<String>,
    /// 语义化结果：交给 `after` 管道决定是复制 / 粘贴 / 提示 / 预览
    pub result: Option<String>,
    /// 结果管道（来自 manifest.after）
    pub after: AfterMode,
    /// JS 调了 `runany.showUI(doc)` / `showText` / `showImage`：直接弹出的结果卡片文档
    pub ui: Option<serde_json::Value>,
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
/// 正在联网拉的 iconify 图标（防重复拉）
static ICONIFY_PENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());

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
            ..Default::default()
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
        let result = value.get("result").and_then(|raw| match raw {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(flag) => Some(flag.to_string()),
            Value::Array(_) | Value::Object(_) => serde_json::to_string(raw).ok(),
            _ => None,
        });
        if ok {
            return RunOutcome {
                ok: true,
                message: clip_text(&message, 300),
                clipboard,
                result,
                ..Default::default()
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
            ..Default::default()
        };
    }

    if exit_ok {
        return RunOutcome {
            ok: true,
            message: clip_text(trimmed, 300),
            clipboard: None,
            ..Default::default()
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
        ..Default::default()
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
    run_script_with(ext, user_params, None)
}

/// 卡片里的交互（点按钮 / 切换开关）回传给脚本重跑一次的结果。
pub struct UiEventOutcome {
    pub outcome: RunOutcome,
    pub event_snapshot: SelectionSnapshot,
}

/// 带「主线程先抓好的选中内容快照」的执行入口（后台线程执行脚本时用这个）。
pub fn run_script_with(
    ext: &Extension,
    user_params: &BTreeMap<String, String>,
    snapshot: Option<SelectionSnapshot>,
) -> RunOutcome {
    run_script_full(ext, user_params, snapshot, None, None)
}

thread_local! {
    /// `runany.extensions.call` 的嵌套深度（防止 A 调 B 调 A 无限递归）
    static CALL_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// 供 `runany.extensions.call(id, text)`：拿一段文字当输入去跑另一个已启用的脚本扩展。
///
/// 返回 `{ok, result, message}`（失败时 `{ok:false, error}`）；不弹任何界面。
pub fn call_extension_text(id: &str, text: &str) -> Result<serde_json::Value, String> {
    let depth = CALL_DEPTH.with(|cell| cell.get());
    if depth >= 3 {
        return Err("扩展之间调用嵌套过深（最多 3 层）".into());
    }
    let ext = enabled_cached(id).ok_or_else(|| format!("找不到已启用的扩展「{id}」"))?;
    if !ext.is_script() {
        return Err(format!("扩展「{id}」不是脚本扩展"));
    }
    CALL_DEPTH.with(|cell| cell.set(depth + 1));
    let snapshot = SelectionSnapshot::from_text(text);
    let outcome = run_script_with(&ext, &BTreeMap::new(), Some(snapshot));
    CALL_DEPTH.with(|cell| cell.set(depth));
    if outcome.ok {
        let result = outcome
            .result
            .clone()
            .or_else(|| outcome.clipboard.clone())
            .unwrap_or_else(|| outcome.message.clone());
        Ok(serde_json::json!({ "ok": true, "result": result, "message": outcome.message }))
    } else {
        Ok(serde_json::json!({ "ok": false, "result": Value::Null, "error": outcome.message }))
    }
}

/// 带实时 UI 推送的脚本运行入口（卡片里可边跑边 `showUI` / `patchUI` / `toast`）。
pub fn run_script_with_live(
    ext: &Extension,
    user_params: &BTreeMap<String, String>,
    snapshot: Option<SelectionSnapshot>,
    sink: Option<crate::ext_js::UiSink>,
) -> RunOutcome {
    run_script_full(ext, user_params, snapshot, None, sink)
}

/// 卡片里的交互事件：用同一份参数 / 选中内容快照，把 `event` 塞进 `runany.ui.event` 重跑脚本。
pub fn run_script_with_event(
    ext: &Extension,
    user_params: &BTreeMap<String, String>,
    snapshot: Option<SelectionSnapshot>,
    event: serde_json::Value,
) -> UiEventOutcome {
    run_script_with_event_live(ext, user_params, snapshot, event, None)
}

/// 同 [`run_script_with_event`]，额外把运行期 UI 更新推给 `sink`。
pub fn run_script_with_event_live(
    ext: &Extension,
    user_params: &BTreeMap<String, String>,
    snapshot: Option<SelectionSnapshot>,
    event: serde_json::Value,
    sink: Option<crate::ext_js::UiSink>,
) -> UiEventOutcome {
    let event_snapshot = snapshot.clone().unwrap_or_default();
    let outcome = run_script_full(ext, user_params, snapshot, Some(event), sink);
    UiEventOutcome {
        outcome,
        event_snapshot,
    }
}

fn run_script_full(
    ext: &Extension,
    user_params: &BTreeMap<String, String>,
    snapshot: Option<SelectionSnapshot>,
    ui_event: Option<serde_json::Value>,
    sink: Option<crate::ext_js::UiSink>,
) -> RunOutcome {
    let started = Instant::now();
    let outcome = finalize_outcome(
        ext,
        run_script_inner(ext, user_params, snapshot.as_ref(), started, ui_event, sink),
    );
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

/// 把扩展的 `after` 管道填上，并把「旧式纯文本输出」在 copy/paste/preview 模式下当作 result。
fn finalize_outcome(ext: &Extension, mut outcome: RunOutcome) -> RunOutcome {
    outcome.after = ext.manifest.after;
    if outcome.ok && outcome.result.is_none() && outcome.ui.is_none() {
        match outcome.after {
            AfterMode::CopyResult | AfterMode::PasteResult | AfterMode::PreviewResult => {
                if !outcome.message.is_empty() {
                    outcome.result = Some(outcome.message.clone());
                    outcome.message.clear();
                }
            }
            _ => {}
        }
    }
    outcome
}

/// 选中内容的线程无关快照：`selection::current()` 是主线程 thread_local，
/// 而脚本扩展在后台线程跑 —— 必须在主线程先抓一份带过去，否则脚本拿到的选中内容是空的。
#[derive(Clone, Debug, Default)]
pub struct SelectionSnapshot {
    pub text: String,
    pub kinds: Vec<crate::selection::SelectionKind>,
    pub files: Vec<String>,
}

impl SelectionSnapshot {
    pub fn from_current() -> Self {
        let selection = crate::selection::current();
        SelectionSnapshot {
            text: selection
                .as_ref()
                .map(|selection| selection.placeholder_text())
                .unwrap_or_default(),
            kinds: selection
                .as_ref()
                .map(|selection| selection.kinds.clone())
                .unwrap_or_default(),
            files: selection
                .as_ref()
                .map(|selection| selection.files.clone())
                .unwrap_or_default(),
        }
    }

    /// 测试用：把一段文字当成选中文字。
    pub fn from_text(text: &str) -> Self {
        SelectionSnapshot {
            text: text.to_string(),
            kinds: vec![crate::selection::SelectionKind::Text],
            files: Vec::new(),
        }
    }
}

/// 按扩展的 `requires` / `regex` 对选中内容做门禁 + 收窄。
/// 返回 `(收窄后的文本, 完整原文)`；不满足时给出能直接弹提示的错误。
pub(crate) fn prepared_selection(
    ext: &Extension,
    snapshot: Option<&SelectionSnapshot>,
) -> Result<(String, String), String> {
    let owned;
    let snapshot = match snapshot {
        Some(snapshot) => snapshot,
        None => {
            owned = SelectionSnapshot::from_current();
            &owned
        }
    };
    let full = snapshot.text.clone();
    let files = snapshot.files.clone();
    let kinds = snapshot.kinds.clone();
    let input = ReqInput {
        text: &full,
        files: &files,
        is_url: has_url(&full).is_some(),
        is_file: kinds.contains(&crate::selection::SelectionKind::File),
        is_folder: kinds.contains(&crate::selection::SelectionKind::Folder),
        is_image: kinds.contains(&crate::selection::SelectionKind::Image),
        kinds: &kinds,
    };
    let options = effective_options(ext);
    match match_requirements(&ext.manifest, &options, &input)? {
        Some(narrowed) => Ok((narrowed, full)),
        None => Ok((full.clone(), full)),
    }
}

fn run_script_inner(
    ext: &Extension,
    user_params: &BTreeMap<String, String>,
    snapshot: Option<&SelectionSnapshot>,
    _started: Instant,
    ui_event: Option<serde_json::Value>,
    sink: Option<crate::ext_js::UiSink>,
) -> RunOutcome {
    let Some(script) = &ext.manifest.script else {
        return RunOutcome {
            ok: false,
            message: "这不是脚本扩展".into(),
            clipboard: None,
            ..Default::default()
        };
    };
    if !script.is_js() && script.command.is_empty() {
        return RunOutcome {
            ok: false,
            message: "script.command 为空".into(),
            clipboard: None,
            ..Default::default()
        };
    }
    let timeout_ms = script_timeout_ms(ext);
    let params = effective_params(ext, user_params);
    let options = effective_options(ext);
    let (selection_text, selection_full) = match prepared_selection(ext, snapshot) {
        Ok(pair) => pair,
        Err(err) => {
            return RunOutcome {
                ok: false,
                message: err,
                clipboard: None,
                ..Default::default()
            };
        }
    };
    let clipboard_now = crate::win32::read_clipboard_text().unwrap_or_default();
    let fg = crate::win32::foreground_window();
    let data_dir = data_dir_of(ext.id());
    let context = serde_json::json!({
        "api": API_VERSION,
        "extension": ext.id(),
        "version": ext.manifest.version,
        "params": params,
        "options": options,
        "selection": selection_text,
        "selection_full": selection_full,
        "clipboard": clipboard_now,
        "cwd": ext.dir.display().to_string(),
        "data_dir": data_dir.display().to_string(),
        "window": {
            "title": crate::win32::window_title(fg),
            "process": crate::win32::process_path_of_window(fg).unwrap_or_default(),
        },
        "ui_event": ui_event,
    });
    if script.is_js() {
        return crate::ext_js::run_js_with_sink(ext, &context, timeout_ms, sink);
    }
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
            ..Default::default()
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
                ..Default::default()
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

/// 把脚本执行结果落到界面上：写剪贴板 + 鼠标旁提示 / 扩展结果卡片。
///
/// `ext` / `params` / `snapshot` 是这次运行的来源：卡片里的按钮回传事件时要拿它们重跑脚本。
pub fn apply_outcome(
    app: &mut gpui::App,
    ext: &Extension,
    params: &BTreeMap<String, String>,
    snapshot: &SelectionSnapshot,
    outcome: &RunOutcome,
) {
    apply_outcome_for_run(app, ext, params, snapshot, outcome, None);
}

/// 同 [`apply_outcome`]，但会检查 `run_token` 是否已被新的卡片交互取代（旧运行的迟到结果不再覆盖新界面）。
pub fn apply_outcome_for_run(
    app: &mut gpui::App,
    ext: &Extension,
    params: &BTreeMap<String, String>,
    snapshot: &SelectionSnapshot,
    outcome: &RunOutcome,
    run_token: Option<u64>,
) {
    use crate::hint;
    if let Some(token) = run_token {
        if crate::ext_ui::is_stale_run_token(app, token)
            || crate::ext_ui::is_run_closed(token)
        {
            return;
        }
    }
    if !outcome.ok {
        let text = if crate::i18n::is_english() {
            format!("Extension failed: {}", outcome.message)
        } else {
            format!("扩展执行失败：{}", outcome.message)
        };
        hint::show_tip(app, &text);
        hint::hide_soon(app, 5000);
        return;
    }
    // 老字段：显式 clipboard 永远直接写
    if let Some(text) = &outcome.clipboard {
        let _ = crate::win32::write_clipboard_text(text);
    }
    // 扩展自己画了卡片（showUI / showText / showImage）：优先显示它
    if let Some(doc) = &outcome.ui {
        crate::ext_ui::show_doc_for_run(app, ext, params, snapshot, doc.clone(), run_token);
        return;
    }
    let mut message = outcome.message.clone();
    match outcome.after {
        AfterMode::CopyResult => {
            if let Some(result) = &outcome.result {
                let _ = crate::win32::write_clipboard_text(result);
                if message.is_empty() {
                    message = crate::i18n::t("已复制结果").to_string();
                }
            }
        }
        AfterMode::PasteResult => {
            if let Some(result) = &outcome.result {
                if let Err(err) = crate::win32::paste_text(result, 220) {
                    message = format!("{}：{err}", crate::i18n::t("粘贴失败"));
                }
            }
        }
        AfterMode::PreviewResult => {
            if let Some(result) = &outcome.result {
                let title = if message.is_empty() {
                    None
                } else {
                    Some(message.as_str())
                };
                crate::ext_ui::show_result(app, title, result);
                return;
            }
        }
        AfterMode::ShowResult | AfterMode::Auto => {
            if message.is_empty() {
                if let Some(result) = &outcome.result {
                    message = clip_text(result, 300);
                }
            }
        }
    }
    if !message.is_empty() {
        hint::show_tip(app, &message);
        hint::hide_soon(app, 3000);
    }
}

// ---------------------------------------------------------------------------
// 扩展图标：文件 / text:首字 / 内联 svg / iconify（在线拉取缓存）
// ---------------------------------------------------------------------------

fn exe_dir_of_app() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(|parent| parent.to_path_buf())
}

fn iconify_parts(ext: &Extension) -> Option<(String, String)> {
    let raw = ext.manifest.icon.trim();
    let rest = raw.strip_prefix("iconify:")?.trim();
    let (set, name) = rest.split_once(':')?;
    let safe = |text: &str| -> String {
        text.chars()
            .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') { ch } else { '-' })
            .collect()
    };
    let set = safe(set.trim());
    let name = safe(name.trim());
    if set.is_empty() || name.is_empty() {
        return None;
    }
    Some((set, name))
}

fn iconify_cache_rel(set: &str, name: &str) -> String {
    format!("Icon/ext/{set}-{name}.svg")
}

/// 给 `crate::icon::render` 用的图标字符串：内联 svg / 文字 / 相对程序目录的图片路径 / 空（还没缓存好）。
pub fn icon_source(ext: &Extension) -> String {
    let raw = ext.manifest.icon.trim();
    if raw.starts_with("<svg") {
        // 内联 svg 限点大小，免得被塞进一整张图片
        if raw.len() <= 16 * 1024 {
            return raw.to_string();
        }
        return String::new();
    }
    if let Some(rest) = raw.strip_prefix("text:") {
        let text: String = rest.trim().chars().take(2).collect();
        if !text.is_empty() {
            return text;
        }
    }
    if let Some((set, name)) = iconify_parts(ext) {
        let rel = iconify_cache_rel(&set, &name);
        let cached = exe_dir_of_app()
            .map(|dir| dir.join(&rel).is_file())
            .unwrap_or(false);
        if cached {
            return rel;
        }
        return String::new();
    }
    if !raw.is_empty() {
        if let Some(path) = resolve_inside(&ext.dir, raw) {
            if path.is_file() {
                return relative_to_exe(&path);
            }
        }
    }
    if let Some(path) = &ext.icon_path {
        if path.is_file() {
            return relative_to_exe(path);
        }
    }
    String::new()
}

fn relative_to_exe(path: &Path) -> String {
    if let Some(exe_dir) = exe_dir_of_app() {
        let canonical_dir = exe_dir.canonicalize().unwrap_or(exe_dir);
        let canonical_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Ok(rel) = canonical_path.strip_prefix(&canonical_dir) {
            return rel.display().to_string();
        }
    }
    path.display().to_string()
}

/// 这个扩展的 iconify 图标还需要联网拉吗（缓存里没有、也没在拉）。
pub fn iconify_needs_fetch(ext: &Extension) -> bool {
    let Some((set, name)) = iconify_parts(ext) else {
        return false;
    };
    let cached = exe_dir_of_app()
        .map(|dir| dir.join(iconify_cache_rel(&set, &name)).is_file())
        .unwrap_or(false);
    !cached
        && !ICONIFY_PENDING
            .lock()
            .map(|pending| pending.iter().any(|item| item == &format!("{set}-{name}")))
            .unwrap_or(false)
}

/// 后台拉一个 iconify 图标（别的都没有再触发）：拉到了就刷新窗口。
pub fn request_iconify(ext: &Extension, cx: &mut gpui::App) {
    let Some((set, name)) = iconify_parts(ext) else {
        return;
    };
    let key = format!("{set}-{name}");
    let Some(exe_dir) = exe_dir_of_app() else {
        return;
    };
    {
        let Ok(mut pending) = ICONIFY_PENDING.lock() else {
            return;
        };
        if pending.iter().any(|item| item == &key) {
            return;
        }
        pending.push(key.clone());
    }
    let rel = iconify_cache_rel(&set, &name);
    let target = exe_dir.join(&rel);
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                let url = format!("https://api.iconify.design/{set}/{name}.svg?color=currentColor");
                let fetched = crate::win32::http_get_bytes(&url, 6000, 256 * 1024)
                    .ok()
                    .filter(|(status, bytes)| {
                        *status == 200 && String::from_utf8_lossy(bytes).contains("<svg")
                    });
                let ok = match fetched {
                    Some((_, bytes)) => {
                        if let Some(parent) = target.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        std::fs::write(&target, bytes).is_ok()
                    }
                    None => false,
                };
                if let Ok(mut pending) = ICONIFY_PENDING.lock() {
                    pending.retain(|item| item != &key);
                }
                ok
            })
            .await;
        if result {
            let _ = cx.update(|app| {
                app.refresh_windows();
                crate::item_editor::refresh_all(app);
            });
        }
    })
    .detach();
}

/// 已安装扩展的显示用摘要（列表页里一行灰字）。
pub fn extension_summary(ext: &Extension) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(ext.kind_label());
    if !ext.manifest.options.is_empty() {
        if crate::i18n::is_english() {
            parts.push(format!("{} option(s)", ext.manifest.options.len()));
        } else {
            parts.push(format!("{} 个选项", ext.manifest.options.len()));
        }
    }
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
        let script_manifest = std::fs::read_to_string(script_dir.join("manifest.json")).unwrap();
        assert!(script_manifest.contains("\"runtime\": \"js\""));
        assert!(script_dir.join("README.md").is_file());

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
                ..Default::default()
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
        std::fs::write(
            dir.join("main.py"),
            r#"import json, sys
raw = open(sys.argv[-1], "r", encoding="utf-8").read()
ctx = json.loads(raw)
name = (ctx.get("params") or {}).get("name") or "RunAny"
print(json.dumps({"ok": True, "message": "你好，" + str(name)}, ensure_ascii=False))
"#,
        )
        .unwrap();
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
    fn ai_prompt_mentions_manifest_and_script_protocol() {
        let prompt = ai_prompt();
        assert!(prompt.contains("manifest.json"));
        assert!(prompt.contains("params"));
        assert!(prompt.contains("RUNANY_EXT_CONTEXT") || prompt.contains("stdin"));
        assert!(prompt.len() > 1000);
        // 提示词不能再教 AI 往每个扩展里写一个高于当前版本的 min_version
        // （之前示例里写 "min_version": "0.3.9"，而程序版本是 0.3.8 → AI 写出来的扩展全被拒载）
        assert!(!prompt.contains("\"min_version\": \"0.3.9\""));
        assert!(prompt.contains("不要写 `min_version`"));
    }

    #[test]
    fn slugify_makes_safe_directory_names() {
        assert_eq!(slugify("My Search"), "my-search");
        assert_eq!(slugify("网页搜索"), "my-extension");
        assert_eq!(slugify("  "), "my-extension");
        assert_eq!(slugify("a/b\\c"), "abc");
        assert_eq!(slugify("hello_world-2"), "hello_world-2");
    }

    #[test]
    fn manifest_v2_fields_parse_and_validate() {
        let json = r##"{
            "id": "author.rich",
            "name": { "zh-CN": "富扩展", "en": "Rich Ext" },
            "description": { "zh-CN": "说明", "en": "Desc" },
            "version": "1.2.0",
            "api": 1,
            "author": { "name": "张三", "url": "https://example.com" },
            "icon": "iconify:lucide:sparkles",
            "permissions": ["network", "clipboard"],
            "min_version": "0.3.0",
            "after": "copy-result",
            "requires": ["url", "!option-quiet=1"],
            "regex": "https?://(\\S+)",
            "options": [
                { "identifier": "api_key", "label": { "zh-CN": "密钥", "en": "API Key" }, "type": "secret" },
                { "key": "exe", "label": "程序", "type": "path", "detect": { "env": ["MY_EXE"], "executable": "mytool.exe", "candidates": ["%LOCALAPPDATA%\\MyTool\\mytool.exe"] } },
                { "key": "lang", "label": "语言", "type": "multiple", "options": ["zh", { "value": "en", "label": { "zh-CN": "英文", "en": "English" } }], "default": "zh" },
                { "key": "quiet", "label": "安静", "type": "boolean", "default": false }
            ],
            "script": { "runtime": "js", "code": "return 1", "timeout_ms": 2000 }
        }"##;
        let mut manifest: Manifest = serde_json::from_str(json).unwrap();
        normalize_manifest(&mut manifest);
        validate_manifest(&manifest).unwrap();
        assert_eq!(manifest.name, "富扩展");
        assert_eq!(manifest.author.name, "张三");
        assert_eq!(manifest.author.url, "https://example.com");
        assert_eq!(manifest.options.len(), 4);
        assert!(manifest.options[0].is_secret());
        assert_eq!(manifest.options[1].normalized_kind(), "path");
        assert_eq!(manifest.options[1].detect.as_ref().unwrap().executable, "mytool.exe");
        assert_eq!(manifest.options[2].normalized_kind(), "select");
        assert_eq!(manifest.options[2].options[1].label, "英文");
        assert_eq!(manifest.options[3].effective_default(), "0");
        assert_eq!(manifest.after, AfterMode::CopyResult);
        assert!(manifest.script.as_ref().unwrap().is_js());

        // 未知选项类型 / 不认识的要求 / 坏正则 / 未来版本 / JS 没写代码 → 拒绝
        let mut bad: Manifest = serde_json::from_str(json).unwrap();
        bad.options[0].kind = "fancy".into();
        assert!(validate_manifest(&bad).is_err());

        let mut bad: Manifest = serde_json::from_str(json).unwrap();
        bad.requires = vec!["telepathy".into()];
        assert!(validate_manifest(&bad).is_err());

        let mut bad: Manifest = serde_json::from_str(json).unwrap();
        bad.regex = "(".into();
        assert!(validate_manifest(&bad).is_err());

        let mut bad: Manifest = serde_json::from_str(json).unwrap();
        bad.min_version = "99.0.0".into();
        assert!(validate_manifest(&bad).unwrap_err().contains("需要 RunAny_RS"));

        let mut bad: Manifest = serde_json::from_str(json).unwrap();
        if let Some(script) = bad.script.as_mut() {
            script.code.clear();
            script.main.clear();
        }
        assert!(validate_manifest(&bad).is_err());
    }

    fn req_input<'a>(text: &'a str, kinds: &'a [crate::selection::SelectionKind], files: &'a [String]) -> ReqInput<'a> {
        ReqInput {
            text,
            files,
            is_url: false,
            is_file: kinds.contains(&crate::selection::SelectionKind::File),
            is_folder: kinds.contains(&crate::selection::SelectionKind::Folder),
            is_image: kinds.contains(&crate::selection::SelectionKind::Image),
            kinds,
        }
    }

    #[test]
    fn requirements_and_regex_narrow_the_selection() {
        let mut manifest = Manifest {
            id: "author.req".into(),
            requires: vec!["url".into()],
            ..Default::default()
        };
        let empty: Vec<String> = Vec::new();
        let kinds: Vec<crate::selection::SelectionKind> = Vec::new();
        let options = BTreeMap::new();

        // 从一段话里把网址抠出来
        let input = req_input("看这个 https://example.com/a?b=1 不错", &kinds, &empty);
        let narrowed = match_requirements(&manifest, &options, &input).unwrap();
        assert_eq!(narrowed.as_deref(), Some("https://example.com/a?b=1"));
        // 没有网址 → 不满足
        let input = req_input("这里没有链接", &kinds, &empty);
        assert!(match_requirements(&manifest, &options, &input).is_err());

        // 邮箱提取
        manifest.requires = vec!["email".into()];
        let input = req_input("联系 admin@example.com 谢谢", &kinds, &empty);
        assert_eq!(
            match_requirements(&manifest, &options, &input).unwrap().as_deref(),
            Some("admin@example.com")
        );

        // 取反：不含网址才通过（且不改文本）
        manifest.requires = vec!["!url".into()];
        let input = req_input("纯文字", &kinds, &empty);
        assert_eq!(match_requirements(&manifest, &options, &input).unwrap(), None);
        let input = req_input("https://a.com", &kinds, &empty);
        assert!(match_requirements(&manifest, &options, &input).is_err());

        // option-键=值 条件
        manifest.requires = vec!["option-mode=adv".into()];
        let mut options = BTreeMap::new();
        options.insert("mode".to_string(), "adv".to_string());
        let input = req_input("x", &kinds, &empty);
        assert!(match_requirements(&manifest, &options, &input).is_ok());
        options.insert("mode".to_string(), "basic".to_string());
        assert!(match_requirements(&manifest, &options, &input).is_err());

        // regex：优先第 1 个捕获组，其次整个匹配；不命中就拒绝
        manifest.requires.clear();
        manifest.regex = r"ID:(\d+)".into();
        let input = req_input("订单 ID:42 已发货", &kinds, &empty);
        assert_eq!(
            match_requirements(&manifest, &options, &input).unwrap().as_deref(),
            Some("42")
        );
        let input = req_input("没有编号", &kinds, &empty);
        assert!(match_requirements(&manifest, &options, &input).is_err());

        // 文件 / 文件夹要求看 files 里实际存在的路径
        let exe = std::env::current_exe().unwrap().display().to_string();
        let files = vec![exe.clone()];
        manifest.regex.clear();
        manifest.requires = vec!["file".into()];
        let input = req_input("", &kinds, &files);
        assert_eq!(
            match_requirements(&manifest, &options, &input).unwrap().as_deref(),
            Some(exe.as_str())
        );
        manifest.requires = vec!["folder".into()];
        let input = req_input("", &kinds, &files);
        assert!(match_requirements(&manifest, &options, &input).is_err());
    }

    #[test]
    fn after_pipeline_and_result_parsing() {
        let ok = parse_script_output(
            r#"{"ok": true, "result": "hello", "message": ""}"#,
            "",
            true,
            false,
            8000,
        );
        assert!(ok.ok);
        assert_eq!(ok.result.as_deref(), Some("hello"));
        assert!(ok.message.is_empty());

        // 老式纯文本输出：copy-result 模式下当 result 用
        let ext = Extension {
            dir: PathBuf::from("x"),
            dir_name: "x".into(),
            manifest: Manifest {
                id: "x".into(),
                after: AfterMode::CopyResult,
                ..Default::default()
            },
            enabled: true,
            consented: Vec::new(),
            source: String::new(),
            error: None,
            icon_path: None,
        };
        let plain = parse_script_output("plain result", "", true, false, 8000);
        let finalized = finalize_outcome(&ext, plain);
        assert_eq!(finalized.result.as_deref(), Some("plain result"));
        assert!(finalized.message.is_empty());
        assert_eq!(finalized.after, AfterMode::CopyResult);
    }

    #[test]
    fn icon_source_handles_text_svg_and_relative_files() {
        let dir = std::env::temp_dir().join(format!(
            "runany-ext-icon-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("icon.png"), b"not-a-real-png").unwrap();
        let mut manifest: Manifest = serde_json::from_str(
            r#"{"id":"i.t","name":"图标测试","version":"1.0.0","api":1,"icon":"text:译","script":{"runtime":"js","code":"return 1"}}"#,
        )
        .unwrap();
        normalize_manifest(&mut manifest);
        let mut ext = Extension {
            dir: dir.clone(),
            dir_name: "i.t".into(),
            manifest,
            enabled: true,
            consented: Vec::new(),
            source: String::new(),
            error: None,
            icon_path: Some(dir.join("icon.png")),
        };
        assert_eq!(icon_source(&ext), "译");
        ext.manifest.icon = "<svg viewBox='0 0 16 16'></svg>".into();
        assert!(icon_source(&ext).starts_with("<svg"));
        ext.manifest.icon = "icon.png".into();
        let src = icon_source(&ext);
        assert!(src.ends_with("icon.png"), "{src}");
        // 相对路径不许跳出扩展目录
        ext.manifest.icon = "../outside.png".into();
        ext.icon_path = None;
        assert_eq!(icon_source(&ext), String::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
