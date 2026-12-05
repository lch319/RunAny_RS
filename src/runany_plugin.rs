//! 调原版 RunAny 的插件函数。
//!
//! ## 原版是怎么做的（读 `RunAny.ahk` + `RunPlugins\RunAny_ObjReg.ahk` 得出的）
//!
//! 插件的形态是**独立的 AutoHotkey v1 脚本**（`RunPlugins\XiaoYao_plus.ahk` 这类），
//! 由原版在启动时用 AHK 解释器拉起来常驻。脚本里定义一个 `class RunAnyObj { … }`，
//! 每个函数就是类里的一个方法；然后在结尾调 `ObjRegisterActive(RunAnyObj, guid)`
//! —— 底层是 `oleaut32\RegisterActiveObject`，把 AHK 对象注册成「活动对象」。
//!
//! GUID 从哪来：第一次运行时 `RunAny_ObjReg.ahk` 生成一个，写进
//! `RunPlugins\RunAny_ObjReg.ini` 的 `[objreg]` 段（`插件名=GUID`）。
//!
//! 调用：菜单项里写成 `插件名[函数](参数1,参数2,…)`，原版拿名字去
//! `ComObjActive(guid)` 取出那个运行中的对象，再 `obj[函数](参数…)`。
//! 也就是说**执行发生在插件脚本自己那个进程里**，我们只负责发起一次 COM 调用。
//!
//! ## 我们这边
//!
//! 同一个思路：读 ini 拿 GUID → `GetActiveObject` → `IDispatch` →
//! `GetIDsOfNames(函数名)` → `Invoke(DISPATCH_METHOD, 参数)（字符串）`。
//! 插件没在跑时给一句能看懂的提示（顺带说怎么让它自启）。

#![cfg(windows)]

use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::path::PathBuf;

use windows::core::{BSTR, GUID, PCWSTR};
use windows::Win32::Foundation::DISP_E_UNKNOWNNAME;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED, DISPPARAMS,
    DISPATCH_METHOD, EXCEPINFO, IDispatch, CLSIDFromString,
};
use windows::Win32::System::Ole::GetActiveObject;
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_BSTR};

/// 解析出来的调用：插件名 / 函数名 / 参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub plugin: String,
    pub function: String,
    pub args: Vec<String>,
}

/// `XiaoYao_plus[RA_plus](%getZz%,,2)` → (插件, 函数, [参数…])
///
/// 参数按逗号切，但**引号里 / 括号里**的逗号不算分隔（原版是拿 `Chr(3)`
/// 先把转义逗号藏起来再切，这里直接扫描一遍更省事）。
pub fn parse(call: &str) -> Option<Call> {
    let text = call.trim();
    let open_bracket = text.find('[')?;
    let close_bracket = text[open_bracket..].find(']')? + open_bracket;
    let plugin = text[..open_bracket].trim().to_string();
    let function = text[open_bracket + 1..close_bracket].trim().to_string();
    if plugin.is_empty() || function.is_empty() {
        return None;
    }
    let rest = text[close_bracket + 1..].trim();
    // 原版允许 `[函数]%(参数)` 这种写法（`%` 是「动态执行」用的），这里都认
    let rest = rest.strip_prefix('%').unwrap_or(rest).trim();
    let args = if let Some(inner) = rest.strip_prefix('(') {
        let inner = inner.strip_suffix(')').unwrap_or(inner);
        split_args(inner)
    } else {
        Vec::new()
    };
    Some(Call {
        plugin,
        function,
        args,
    })
}

fn split_args(text: &str) -> Vec<String> {
    // 括号**只有配平才算分组**：原版根本不认括号，`func]((%getZz%,path)`
    // 这种（多写了一个 `(`）在原版里就是普通逗号切分 —— 第一个参数带着 `(`。
    // 我们之前无条件按括号计数，整串就被并成一个参数，插件拿到的路径成了空，
    // 于是报「执行程序路径不存在」。
    let opens = text.matches('(').count();
    let closes = text.matches(')').count();
    let track_parens = opens == closes;
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    let mut depth = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            // AHK 的转义字符是反引号：`` `, `` 是一个逗号，不是参数分隔符
            '`' => {
                current.push(ch);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '"' => {
                in_quote = !in_quote;
                current.push(ch);
            }
            '(' if !in_quote && track_parens => {
                depth += 1;
                current.push(ch);
            }
            ')' if !in_quote && track_parens => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if !in_quote && depth == 0 => {
                out.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    out.push(current.trim().to_string());
    if out.len() == 1 && out[0].is_empty() {
        return Vec::new();
    }
    // 切完再把 AHK 转义序列还原成真实字符：插件拿到的是「真逗号 / 真换行」，
    // 而不是两个字面字符（原版也是这个意思，见它 ``, 换成 Chr(3) 再还原）。
    out.into_iter().map(|arg| unescape_ahk(&arg)).collect()
}

/// 还原 AHK v1 的转义序列（反引号 + 字符）。
///
/// 规则表见 AHK 文档「转义序列」：
/// ``, → ,`` `` `` ` `` → ` `` `n → 换行 `` `r → 回车 `` `t → Tab
/// `` `% → % `` `; → ; `` `a/`b/`f/`v → 响铃/退格/换页/垂直 Tab
fn unescape_ahk(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '`' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some(next) => match next {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'a' => out.push('\u{7}'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'v' => out.push('\u{b}'),
                // `, `% `; `" 和 `` `` ``：去掉反引号，留下字符本身
                other => out.push(other),
            },
            // 结尾孤零零一个反引号：原样留着
            None => out.push('`'),
        }
    }
    out
}

/// `RunPlugins` 目录（跟 exe 放一起，和原版一样）。
pub fn plugins_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let root = exe.parent()?;
    // 现在插件**直接**放在 `Plugins\ahkv1` 里（和解释器、脚本放一起，
    // 不再套一层 RunPlugins）；老布局继续认，免得已经在用的目录失效。
    for candidate in [
        root.join("Plugins").join("ahkv1"),
        root.join("Plugins").join("RunPlugins"),
        root.join("RunPlugins"),
    ] {
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    Some(root.join("Plugins").join("ahkv1"))
}

/// 插件脚本清单：`(名字, 脚本路径, 描述, 版本)`，按名字排序。
pub struct PluginInfo {
    pub name: String,
    pub path: PathBuf,
    /// 分组：`RunAny插件脚本`（RunPlugins 目录）/ `独立插件脚本`（Plugins\ahkv*）
    pub group: String,
    pub desc: String,
    pub version: String,
    pub registered: bool,
}

pub fn list_plugins() -> Vec<PluginInfo> {
    let Some(dir) = plugins_dir() else {
        return Vec::new();
    };
    // **递归**扫子目录：`RunPlugins\RunAny_SearchBar\RunAny_SearchBar.ahk` 这种
    // 「脚本放在和自己同名的文件夹里」的插件很常见，只看一层会漏掉。
    let mut found: Vec<PathBuf> = Vec::new();
    collect_scripts(&dir, &mut found);
    let ini = std::fs::read(dir.join("RunAny_ObjReg.ini"))
        .ok()
        .map(|bytes| decode_script(&bytes))
        .unwrap_or_default();
    let sections = parse_sections(&ini);
    // 原版 ini 的键大小写不统一（`huizz_System.ahk` vs `huiZz_System.ahk`），
    // 统一转小写再查，否则一半插件的说明是空的
    let lower = |section: &str| -> BTreeMap<String, String> {
        sections
            .get(section)
            .map(|map| {
                map.iter()
                    .map(|(key, value)| (key.to_lowercase(), value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let names = lower("name");
    let versions = lower("version");
    let registered = registry();
    let mut list: Vec<PluginInfo> = Vec::new();
    for path in found {
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| !ext.eq_ignore_ascii_case("ahk"))
            .unwrap_or(true)
        {
            continue;
        }
        let Some(stem) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let file = format!("{stem}.ahk");
        let lookup = file.to_lowercase();
        list.push(PluginInfo {
            group: "插件脚本".to_string(),
            desc: names
                .get(&lookup)
                .cloned()
                .filter(|text| !text.trim().is_empty())
                .or_else(|| description_from_file(&path))
                .unwrap_or_default(),
            version: versions.get(&lookup).cloned().unwrap_or_default(),
            registered: registered.contains_key(&stem),
            name: stem,
            path,
        });
    }
    // 独立插件脚本：`Plugins\ahkv1|ahkv2` 下的 .ahk（原版也分这两组）
    for lang in ["ahkv1", "ahkv2"] {
        let Some(root) = plugins_dir() else { break };
        let Some(base) = root.parent().map(|dir| dir.join(lang)) else {
            break;
        };
        // 主目录本身已经扫过了（现在主目录就是 ahkv1），别再扫一遍
        if Some(base.clone()) == plugins_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_ahk = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("ahk"))
                .unwrap_or(false);
            if !is_ahk {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            list.push(PluginInfo {
                name: stem.to_string(),
                path: path.clone(),
                group: "独立插件脚本（ahkv2）".to_string(),
                desc: description_from_file(&path).unwrap_or_default(),
                version: String::new(),
                registered: false,
            });
        }
    }
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
}

/// 从脚本**开头**的注释里取插件说明（原版的做法）。
///
/// 插件作者会在文件头上写一行这样的注释：
///
/// ```text
/// ; ****************************************************************
/// ;* 【文件分类，解散文件夹，ImageMagick功能, ffmpeg功能等】
/// ; ****************************************************************
/// ```
///
/// 取第一行 `;*` 的内容，去掉注释符和【】。
fn description_from_file(path: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let head: Vec<u8> = bytes.into_iter().take(4096).collect();
    let text = decode_script(&head);
    for line in text.lines().take(40) {
        let trimmed = line.trim_start_matches(['\u{feff}', ' ']);
        if !trimmed.starts_with(';') {
            // 说明一定出现在脚本头部的注释里，遇到第一条代码就停
            if !trimmed.is_empty() && !trimmed.starts_with("/*") {
                continue;
            }
            continue;
        }
        // `;` / `;*` / `;~;` / `;!` 这些都算注释前缀
        let body = trimmed
            .trim_start_matches(';')
            .trim_start_matches(['*', '~', '!', ' ']);
        let body = body.trim();
        if body.is_empty() {
            continue;
        }
        // 去掉首尾的【】[] 和残留的注释符/星号（中间的 {} 这类要保留）
        let cleaned = body
            .trim_matches(|ch: char| matches!(ch, '【' | '】' | '[' | ']' | '*' | ';' | ' ' | '\t'))
            .trim();
        // 跳过 `;*******`/`;|||||||` 这种分隔线：里面没有任何文字或数字
        if cleaned.is_empty() || !cleaned.chars().any(|ch| ch.is_alphanumeric()) {
            continue;
        }
        // 跳过「使用文档:」这种行；说明行一般带【】或比较长
        if cleaned.starts_with("使用文档") {
            continue;
        }
        return Some(cleaned.to_string());
    }
    None
}

/// 按 BOM / 编码猜着解一段脚本内容。
///
/// AHK 脚本可能是 UTF-8（有无 BOM）、UTF-16 LE/BE，或者老式 GBK ——
/// 以前只试 UTF-8 再退回 ANSI，UTF-16 的文件就整段乱码。
fn decode_script(bytes: &[u8]) -> String {
    if bytes.len() >= 2 {
        if bytes[0] == 0xFF && bytes[1] == 0xFE {
            let data: Vec<u16> = bytes[2..]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            return String::from_utf16_lossy(&data);
        }
        if bytes[0] == 0xFE && bytes[1] == 0xFF {
            let data: Vec<u16> = bytes[2..]
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect();
            return String::from_utf16_lossy(&data);
        }
    }
    let trimmed = bytes.strip_prefix(&[0xEFu8, 0xBB, 0xBF]).unwrap_or(bytes);
    match String::from_utf8(trimmed.to_vec()) {
        Ok(text) => text,
        Err(err) => {
            // 只读到 4096 字节，很可能在**多字节字符中间**截断 —— 那也算 UTF-8，
            // 不能整段退回 GBK（否则整段中文变 `銆怬bjReg绯荤粺`）。
            let utf8_len = err.utf8_error().valid_up_to();
            if trimmed.len() - utf8_len <= 3 {
                return String::from_utf8_lossy(trimmed).into_owned();
            }
            crate::win32::decode_ansi(trimmed).unwrap_or_default()
        }
    }
}

/// 收集插件脚本。
///
/// 规则（跟原版一致）：
/// - **根目录**下的 `*.ahk` 全算；
/// - **第一层子目录**里，只认「文件名和目录名完全一样」的那个
///   （`RunAny_SearchBar\RunAny_SearchBar.ahk` ✓，`XiaoYao_局部热键\历史版本\…` ✗）；
/// - 再往下的子目录**不看**（历史版本、备份这类不该出现在插件列表里）。
fn collect_scripts(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let folder = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            // `Lib` 是插件之间的公共函数库（JSON.ahk 之类），不是可调用的插件
            if folder.eq_ignore_ascii_case("Lib") || folder.starts_with('.') {
                continue;
            }
            let want = format!("{folder}.ahk").to_lowercase();
            let Ok(inner) = std::fs::read_dir(&path) else {
                continue;
            };
            for item in inner.flatten() {
                let candidate = item.path();
                if !candidate.is_file() {
                    continue;
                }
                let file = candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_lowercase();
                if file == want {
                    out.push(candidate);
                }
            }
            continue;
        }
        let is_ahk = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("ahk"))
            .unwrap_or(false);
        if is_ahk {
            out.push(path);
        }
    }
}

/// ini 的所有段：段名 → (键 → 值)。
fn parse_sections(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current = line[1..line.len() - 1].trim().to_lowercase();
            out.entry(current.clone()).or_default();
            continue;
        }
        if current.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            out.entry(current.clone())
                .or_default()
                .insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    out
}

/// 读 `RunAny_ObjReg.ini` 的 `[objreg]` 段：插件名 → GUID。
pub fn registry() -> BTreeMap<String, String> {
    let Some(dir) = plugins_dir() else {
        return BTreeMap::new();
    };
    let Ok(bytes) = std::fs::read(dir.join("RunAny_ObjReg.ini")) else {
        return BTreeMap::new();
    };
    // 这个 ini 是**混合编码**的：ASCII 的段 + GBK 的中文说明（AHK 写的）。
    // 直接 read_to_string 会整份读失败 —— 之前就是这里让 registry() 永远空着，
    // 于是每次都报「插件还没注册」。
    let text = match String::from_utf8(bytes.clone()) {
        Ok(text) => text,
        Err(_) => crate::win32::decode_ansi(&bytes).unwrap_or_default(),
    };
    parse_registry(&text)
}

fn parse_registry(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[objreg]");
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((name, guid)) = line.split_once('=') {
            map.insert(name.trim().to_string(), guid.trim().to_string());
        }
    }
    map
}

/// `RunPlugins` 里已注册的插件名（给界面做提示用）。
pub fn plugin_names() -> Vec<String> {
    registry().into_keys().collect()
}

fn guid_of(plugin: &str) -> Option<GUID> {
    let text = registry().get(plugin)?.clone();
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { CLSIDFromString(PCWSTR(wide.as_ptr())).ok() }
}

/// VARIANT 的内存形状（x64：4×u16 + 16 字节联合体 = 24 字节）。
///
/// `windows` 0.61 的 `VARIANT` 是 `ManuallyDrop` 套联合体，字段没法直接写；
/// 这里按 ABI 拼一个同形状的结构再转过去，比手写 vtable 干净。
#[repr(C)]
struct RawVariant {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    value: usize,
    high: usize,
}

const _: () = assert!(std::mem::size_of::<RawVariant>() == std::mem::size_of::<VARIANT>());

fn bstr_variant(text: &str) -> VARIANT {
    let bstr = BSTR::from(text);
    let raw = RawVariant {
        vt: VT_BSTR.0,
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        // BSTR 就是个指针：存进联合体的第一个指针位
        value: bstr.as_ptr() as usize,
        high: 0,
    };
    unsafe { std::mem::transmute_copy::<RawVariant, VARIANT>(&raw) }
}

/// 执行一次插件调用。
///
/// **走 AHK 桥**，不直接在 Rust 里 `IDispatch::Invoke`：
/// - 原版的调用本来就发生在 AHK 进程里（`obj[func](args*)`），桥接脚本和它一模一样；
/// - 实测直接在 Rust 里调，`GetActiveObject` 在插件对象是 STA 时会**卡住**
///   （对方线程没有消息泵），`GetIDsOfNames` 也未必认得方法名。
pub fn execute(call: &str) -> Result<(), String> {
    let Some(parsed) = parse(call) else {
        return Err(crate::i18n::t("看不懂这条插件调用：应该是 插件名[函数](参数)").to_string());
    };
    if parsed.plugin.eq_ignore_ascii_case("runany") {
        return Err(crate::i18n::t(
            "runany[函数] 是原版内置函数，本程序里没有对应实现（用内置动作代替）",
        )
        .to_string());
    }
    let known = registry();
    let Some(guid_text) = known.get(&parsed.plugin).cloned() else {
        return Err(if crate::i18n::is_english() {
            format!(
                "Plugin \"{}\" isn't registered: run it once so it appears in RunPlugins\\RunAny_ObjReg.ini",
                parsed.plugin
            )
        } else {
            format!(
                "插件「{}」还没注册：先跑一次它自己（或用原版跑一次），让 RunPlugins\\RunAny_ObjReg.ini 里出现它",
                parsed.plugin
            )
        });
    };
    execute_via_ahk(&parsed, &guid_text)
}

/// 用 AutoHotkey 当桥去调插件。
///
/// 原版的调用**本来就发生在 AHK 里**（`obj[func](args*)`），跨进程直接
/// `IDispatch::Invoke` 有时拿不到方法（AHK 对象对外的 dispatch 只保证属性，
/// 方法名不一定能被 `GetIDsOfNames` 认出来）。这里生成一个小脚本交给 AHK 跑，
/// 写法跟原版一模一样，成功率高得多；代价是多起一个 AHK 进程（100ms 上下）。
fn execute_via_ahk(parsed: &Call, guid: &str) -> Result<(), String> {
    let Some(ahk) = crate::actions::ahk_path(crate::actions::ScriptLang::V1) else {
        return Err(crate::i18n::t("找不到 AutoHotkey v1，原版插件调不了").to_string());
    };
    let temp = std::env::temp_dir();
    let script = temp.join("runany-plugin-call.ahk");
    let result = temp.join("runany-plugin-call.result");
    let _ = std::fs::remove_file(&result);

    // 参数**直接写进脚本**，不走命令行。
    //
    // 多选文件是 `\r\n` 分隔的一整串，走 `A_Args` 时 Windows/CRT 怎么处理换行
    // 不好保证（很可能被当成参数分隔符吃掉），插件那边就只收到第一行。
    // 内联成字符串字面量最稳：`args.Push("...")`。
    let mut body = String::from(AHK_HEAD);
    if std::env::var_os("GPUI_MENU_DEBUG_PLUGIN").is_some() {
        for (index, arg) in parsed.args.iter().enumerate() {
            eprintln!("[plugin] arg{index} 原文={arg:?} 预处理后={:?}", prepare_arg(arg));
        }
    }
    for arg in &parsed.args {
        body.push_str(&format!("args.Push(\"{}\")\n", ahk_string(&prepare_arg(arg))));
    }
    body.push_str(&bridge_tail(guid, &parsed.function));
    // **必须带 UTF-8 BOM**：AHK v1 默认按系统 ANSI(GBK) 读 .ahk，我们写的是 UTF-8，
    // 中文路径会变成 `D://涓嬭浇//…` 这种乱码（用户实测）。带 BOM 它才按 UTF-8 读。
    let mut bytes = Vec::with_capacity(body.len() + 3);
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(body.as_bytes());
    std::fs::write(&script, bytes).map_err(|err| format!("写不下桥接脚本：{err}"))?;

    let mut command = std::process::Command::new(&ahk);
    command.arg(&script);
    let mut child = command
        .spawn()
        .map_err(|err| format!("起不了 AutoHotkey：{err}"))?;
    // 等**结果文件**而不是等进程退出：插件函数可能弹窗、也可能自己常驻，
    // 等进程就把界面卡住了。脚本会在调用一结束就写 OK / ERR。
    let debug = std::env::var_os("GPUI_MENU_DEBUG_PLUGIN").is_some();
    // **以退出码为准**：0 成功 / 1 失败。让脚本写文件只是为了让失败原因能带回来看，
    // 有些环境（比如被沙箱限制写盘的）写不了文件，退出码照样可靠。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    let mut status = None;
    loop {
        match child.try_wait() {
            Ok(Some(done)) => {
                status = Some(done);
                break;
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    if debug {
        eprintln!("[plugin] 桥接退出状态={status:?}");
    }
    let Some(status) = status else {
        // 进程还活着：插件自己在弹窗 / 常驻，别当成失败
        return Ok(());
    };
    if !status.success() {
        let text = std::fs::read_to_string(&result).unwrap_or_default();
        let text = text.trim();
        if let Some(error) = text.strip_prefix("ERR:") {
            return Err(error.trim().to_string());
        }
        return Err(format!(
            "插件调用失败（AutoHotkey 退出码 {:?}）",
            status.code()
        ));
    }
    Ok(())
}

/// AHK v1 字符串字面量里的转义。
///
/// - `"` → `""`（AHK 用两个引号表示一个引号）
/// - 反引号本身 → `` `` ``（它是 AHK 的转义字符）
/// - 换行 → `` `r`n ``／`` `n ``，这样多选那一串能原样进到插件里
fn ahk_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\"\""),
            '`' => out.push_str("``"),
            '\r' => out.push_str("`r"),
            '\n' => out.push_str("`n"),
            _ => out.push(ch),
        }
    }
    out
}

/// 桥接脚本开头（后面按参数条数拼 `args.Push(...)`）。
const AHK_HEAD: &str = r#"#NoTrayIcon
#SingleInstance, Off
SetBatchLines, -1
result := A_Temp . "\runany-plugin-call.result"
try {
    f := FileOpen(result, "w", "UTF-8")
    if (f) {
        f.Write("")
        f.Close()
    }
} catch {
}
args := []
"#;

/// 桥接脚本结尾：取对象、调函数、用退出码表达成败。
fn bridge_tail(guid: &str, function: &str) -> String {
    format!(
        r#"try {{
    obj := ComObjActive("{guid}")
    if (args.MaxIndex() = "")
        obj["{function}"]()
    else
        obj["{function}"](args*)
    ExitApp, 0
}} catch e {{
    msg := "unknown"
    try msg := e.Message
    try msg .= " @" . e.What
    try {{
        f := FileOpen(result, "w", "UTF-8")
        if (f) {{
            f.Write("ERR: " . msg)
            f.Close()
        }}
    }} catch {{
    }}
    ExitApp, 1
}}
"#
    )
}



/// 把 `%getZz%` / `{selection}` 换成选中内容的**原始文本**（保留换行）。
fn inject_selection(arg: &str) -> String {
    if !arg.contains('%') && !arg.contains('{') {
        return arg.to_string();
    }
    let Some(text) = crate::selection::current().map(|selection| selection.placeholder_text())
    else {
        return arg.to_string();
    };
    if text.is_empty() {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + text.len());
    let mut rest = arg;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        match tail.char_indices().take(40).find(|(_, ch)| *ch == '%') {
            Some((close, _)) if tail[..close].trim().eq_ignore_ascii_case("getZz") => {
                out.push_str(&text);
                rest = &tail[close + 1..];
            }
            _ => {
                out.push('%');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out.replace("{selection}", &text)
}

/// 参数预处理：展开占位符，再处理原版那个 `%"clash.exe"%`「只写名字」的写法。
fn prepare_arg(arg: &str) -> String {
    // 先把「选中内容」**原样**塞进去，再交给通用展开。
    //
    // 通用的 `placeholders::expand` 会走 `flatten()`（把换行压成空格），
    // 那是给「一行命令」用的；插件参数要的是资源管理器复制出来的原样
    // —— 多选文件一行一个，插件靠换行切分（`Loop, parse, getZz, `n`）。
    let injected = inject_selection(arg);
    let expanded = crate::placeholders::expand(&injected);
    if std::env::var_os("GPUI_MENU_DEBUG_PLUGIN").is_some() {
        eprintln!("[prep] in={arg:?} injected={injected:?} expanded={expanded:?}");
    }
    // `%"QQ.exe"%` = 让 RunAny 自己把文件名解析成完整路径
    if let Some(inner) = expanded
        .trim()
        .strip_prefix("%\"")
        .and_then(|rest| rest.strip_suffix("\"%"))
    {
        if let Some(path) = crate::progindex::resolve(inner.trim()) {
            return path;
        }
    }
    // **引号原样保留**：原版 `StrSplit` 之后就把带引号的字符串直接交给插件，
    // 引号本身经常是有意义的 —— 比如
    //   `xy_RegExReplace2](…, ^[\s\S]*$, "$0")`
    // 最后的 `"$0"` 是「用选中内容再包一层双引号」的关键，剥掉就什么都不变了。
    expanded
}

/// 现在有没有 AutoHotkey 在跑（原版 RunAny 会把插件都拉起来）。
///
/// 不用 `GetActiveObject` 逐个查：插件对象是 STA，对方线程没有消息泵时这个调用
/// 会**卡死**（实测过）。退一步看进程，够用且不会卡。
fn any_ahk_running() -> bool {
    ["AutoHotkey.exe", "AutoHotkeyU64.exe", "AutoHotkeyU32.exe", "AutoHotkey64.exe", "AutoHotkey32.exe"]
        .iter()
        .any(|name| !crate::win32::process_ids(name).is_empty())
}

/// 把 `RunPlugins` 里**还没在跑**的插件脚本拉起来（原版启动时做的就是这件事）。
///
/// 判断「在不在跑」用的是 COM 注册表而不是进程名：插件脚本把自己的 GUID 注册进
/// ROT，能 `GetActiveObject` 到就是在跑。这样即使原版 RunAny 已经把这些脚本拉起来了，
/// 我们也不会重复启动一份（重复启动会触发 `#SingleInstance` 把原来那份杀掉，
/// 用户正在用的热键/工具会突然断掉）。
///
/// 返回启动了几个。
pub fn autostart_plugins(auto: &[String]) -> usize {
    // **逐个**判断有没有在跑，而不是「只要有 AHK 进程就整体跳过」——
    // 以前那样写，用户勾了自启也不会生效（机器上总有原版拉起的 AHK 在跑）。
    // 在跑的那些不重复启动（重复启动会触发插件的 #SingleInstance 把原来那份杀掉）。
    if crate::actions::ahk_path(crate::actions::ScriptLang::V1).is_none() {
        eprintln!("[plugin] 找不到 AutoHotkey v1，自启跳过");
        return 0;
    }
    let running = running_names();
    // 注意：**配置要在主线程读好再传进来**。设置是 thread_local 的，
    // 后台线程里 `settings::read` 拿到的是默认值（空表）—— 这就是
    // 「勾了自启但不启动」的另一个原因。
    let mut started = 0usize;
    for plugin in list_plugins() {
        // 没在 ini 里登记的（比如 ObjReg 工具本身）不自启：它不是「可调用的插件」
        // 默认**一个都不自启**；用户勾了才拉。
        // 注意：**不要求已注册** —— 很多插件只是热键脚本（没有 GUID），
        // 以前按「已注册」过滤，用户勾了也不启动，这就是自启没效果的原因。
        if !auto.iter().any(|name| name == &plugin.name) {
            continue;
        }
        // ObjReg 是生成 GUID 的工具，不是常驻插件
        if plugin.name.eq_ignore_ascii_case("RunAny_ObjReg") {
            continue;
        }
        if running.contains(&plugin.name) {
            continue;
        }
        // 走 start_plugin：它会记 pid 文件，「关闭 / 暂停」才认得出这一份
        if start_plugin(&plugin.name).is_ok() {
            started += 1;
        }
    }
    if started > 0 {
        eprintln!("[plugin] 启动了 {started} 个原版插件脚本");
        // 给 AHK 一点时间去注册 COM 对象，免得用户马上点菜单项时「插件没在运行」
        std::thread::sleep(std::time::Duration::from_millis(600));
    }
    started
}

/// 我们自己拉起来的插件进程，pid 记在 `Plugins\.pids\<名字>.pid`。
///
/// 不记的话「关闭」就只能瞎猜（原版用窗口标题找，多开时会误杀）。
fn pid_file(name: &str) -> Option<PathBuf> {
    let dir = plugins_dir()?.parent()?.join(".pids");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join(format!("{name}.pid")))
}

/// 正在运行的插件脚本名（含手动双击启动的）。
///
/// 两条来源取并集：
/// 1. AHK 脚本的隐藏主窗口标题（原版就是这么看的，手动启动的也算）；
/// 2. 我们自己记的 pid 文件（用于「关闭」按钮）。
pub fn running_names() -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    for title in crate::win32::ahk_window_scripts() {
        // AHK v1 的窗口标题形如 `huiZz_Text.ahk - AutoHotkey v1.1.33`，
        // 也可能是纯脚本名（`XiaoYao_plus`）。先把「 - AutoHotkey …」尾巴削掉。
        let head = title
            .split(" - AutoHotkey")
            .next()
            .unwrap_or(&title)
            .trim()
            .to_string();
        let path = std::path::PathBuf::from(&head);
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            names.insert(stem.to_string());
        }
    }
    for plugin in list_plugins() {
        if running_pid(&plugin.name).is_some() {
            names.insert(plugin.name);
        }
    }
    names
}

/// 这个插件现在是不是我们启动的那一份（进程还活着）。
pub fn running_pid(name: &str) -> Option<u32> {
    let path = pid_file(name)?;
    let pid: u32 = std::fs::read_to_string(path).ok()?.trim().parse().ok()?;
    if crate::win32::process_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

/// 把原版 RunAny 的插件目录**原封不动**搬进本程序的插件目录。
///
/// - 递归复制所有文件（含子目录、Lib、ini），`AutoHotkey*.exe` 这种解释器不搬
///   （本程序自己有一份，版本不同反而会互相干扰）
/// - 目标已存在同名文件就**跳过**，不覆盖用户已经在用的
/// - 返回 `(复制了几个, 跳过几个)`
pub fn import_plugins_dir(source: &std::path::Path) -> Result<(usize, usize), String> {
    let Some(target) = plugins_dir() else {
        return Err("找不到本程序的插件目录".to_string());
    };
    if !source.is_dir() {
        return Err("这不是一个文件夹".to_string());
    }
    std::fs::create_dir_all(&target).map_err(|err| format!("建不了目标目录：{err}"))?;
    let mut copied = 0usize;
    let mut skipped = 0usize;
    copy_tree(source, &target, &mut copied, &mut skipped)?;
    Ok((copied, skipped))
}

fn copy_tree(
    from: &std::path::Path,
    to: &std::path::Path,
    copied: &mut usize,
    skipped: &mut usize,
) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(from) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        if name.to_lowercase().starts_with("autohotkey")
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
        {
            continue; // 解释器不搬
        }
        let dest = to.join(name);
        if path.is_dir() {
            std::fs::create_dir_all(&dest).map_err(|err| format!("建不了 {}：{err}", dest.display()))?;
            copy_tree(&path, &dest, copied, skipped)?;
            continue;
        }
        if dest.exists() {
            *skipped += 1;
            continue;
        }
        match std::fs::copy(&path, &dest) {
            Ok(_) => *copied += 1,
            Err(err) => return Err(format!("复制 {} 失败：{err}", path.display())),
        }
    }
    Ok(())
}

/// 启动单个插件脚本（插件管理窗口的「启动」按钮）。
pub fn start_plugin(name: &str) -> Result<(), String> {
    let Some(ahk) = crate::actions::ahk_path(crate::actions::ScriptLang::V1) else {
        return Err("找不到 AutoHotkey v1".to_string());
    };
    let Some(plugin) = list_plugins().into_iter().find(|plugin| plugin.name == name) else {
        return Err(format!("没有 {name}.ahk"));
    };
    let child = std::process::Command::new(ahk)
        .arg(&plugin.path)
        .spawn()
        .map_err(|err| format!("启动失败：{err}"))?;
    if let Some(path) = pid_file(name) {
        let _ = std::fs::write(path, child.id().to_string());
    }
    Ok(())
}

/// 暂停 / 继续（AHK 托盘菜单的「Pause」，命令 id 65306 —— 就是脚本里 `Pause` 的效果）。
///
/// 目标窗口按**脚本名**从 class=`AutoHotkey` 的窗口里找，所以原版拉起的、
/// 手动双击的都能控制（不再依赖 pid 文件）。
pub fn toggle_pause(name: &str) -> Result<bool, String> {
    let needle = format!("{}.ahk", name.to_lowercase());
    let windows = crate::win32::ahk_windows();
    let target = windows.iter().find(|(_, title)| {
        let lower = title.to_lowercase();
        lower.contains(&needle) || lower.trim() == name.to_lowercase()
    });
    let Some((hwnd, _)) = target else {
        return Err(format!("找不到 {name}.ahk 的运行窗口（它没在跑？）"));
    };
    crate::win32::post_wm_command(*hwnd, 65306);
    let now = !PAUSED.with(|set| set.borrow().contains(&name.to_string()));
    PAUSED.with(|set| {
        let mut set = set.borrow_mut();
        if now {
            set.insert(name.to_string());
        } else {
            set.remove(name);
        }
    });
    Ok(now)
}

/// 哪些插件被我们暂停了（本进程内记账，界面显示用）。
thread_local! {
    static PAUSED: std::cell::RefCell<std::collections::HashSet<String>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// 这个插件是不是被我们暂停了。
pub fn is_paused(name: &str) -> bool {
    PAUSED.with(|set| set.borrow().contains(name))
}

/// 退出本程序时，把我们启动的插件进程关掉（按设置区分已注册 / 未注册）。
///
/// 只动 `Plugins\.pids` 里记着的那些（也就是我们拉起来的），原版或用户手动
/// 启动的不碰 —— 杀了它们会连带把别人的热键弄丢。
pub fn kill_started_plugins(registered: bool, unregistered: bool) -> usize {
    let mut killed = 0usize;
    for plugin in list_plugins() {
        let Some(pid) = running_pid(&plugin.name) else {
            continue;
        };
        let allowed = if plugin.registered {
            registered
        } else {
            unregistered
        };
        if !allowed {
            continue;
        }
        if crate::win32::kill_process(pid, true) {
            killed += 1;
        }
        if let Some(path) = pid_file(&plugin.name) {
            let _ = std::fs::remove_file(path);
        }
    }
    killed
}

/// 关掉我们自己启动的那一份。
pub fn stop_plugin(name: &str) -> Result<(), String> {
    let Some(pid) = running_pid(name) else {
        return Err("这个插件不是本程序启动的（可能是原版拉起的），请到它的托盘菜单退出".to_string());
    };
    let ok = crate::win32::kill_process(pid, true);
    if let Some(path) = pid_file(name) {
        let _ = std::fs::remove_file(path);
    }
    if ok {
        Ok(())
    } else {
        Err("结束进程失败（可能已经退出）".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{parse, split_args};

    #[test]
    fn parses_the_original_syntax() {
        let call = parse("XiaoYao_plus[RA_plus](%getZz%,,2)").expect("解析");
        assert_eq!(call.plugin, "XiaoYao_plus");
        assert_eq!(call.function, "RA_plus");
        assert_eq!(call.args, vec!["%getZz%", "", "2"]);

        // 带 `%` 的动态写法
        let call = parse("huiZz_Text[TextUpper]%(abc)").expect("解析");
        assert_eq!(call.function, "TextUpper");
        assert_eq!(call.args, vec!["abc"]);

        // 没有参数
        let call = parse("huiZz_System[ProxyOn]()").expect("解析");
        assert!(call.args.is_empty());
    }

    /// 手拼的 VARIANT 形状对不对：vt 是 VT_BSTR，里面的 BSTR 能原样读回来。
    #[test]
    fn builds_a_bstr_variant() {
        let value = super::bstr_variant("hello 世界");
        unsafe {
            let raw: super::RawVariant = std::mem::transmute_copy(&value);
            assert_eq!(raw.vt, windows::Win32::System::Variant::VT_BSTR.0);
            assert_ne!(raw.value, 0, "BSTR 指针不能是空");
            let bstr = windows::core::BSTR::from_raw(raw.value as *mut u16);
            assert_eq!(bstr.to_string(), "hello 世界");
            std::mem::forget(bstr); // 所有权还给 VARIANT
        }
    }

    /// ini 的解析：只认 `[objreg]` 段，`[version]` / `[name]` 段不能被当成插件。
    #[test]
    fn reads_only_the_objreg_section() {
        let ini = "[objreg]\nXiaoYao_plus={AB6E50B9-6C78-4F0B-9FDF-50EACD4DE977}\nhuiZz_Text = {81AFC7E8-17FF-4760-9E3F-E4736EA38459}\n[version]\nXiaoYao_plus.ahk=1.0\n[name]\nhuiZz_Text.ahk=文本\n";
        let map = super::parse_registry(ini);
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("XiaoYao_plus").map(String::as_str),
            Some("{AB6E50B9-6C78-4F0B-9FDF-50EACD4DE977}")
        );
        assert_eq!(
            map.get("huiZz_Text").map(String::as_str),
            Some("{81AFC7E8-17FF-4760-9E3F-E4736EA38459}")
        );
        assert!(!map.contains_key("XiaoYao_plus.ahk"));
    }

    /// 多选那串（多行）要能原样变成 AHK 字符串字面量。
    #[test]
    fn escapes_multi_line_argument_for_ahk() {
        let q = char::from(34);
        let s = char::from(92);
        let text = format!(
            "{q}C:{s}a b{s}x.txt{q}\r\n{q}C:{s}c y.txt{q}"
        );
        let escaped = super::ahk_string(&text);
        assert!(escaped.contains("`r`n"), "换行要转成 `r`n：{escaped}");
        assert!(!escaped.contains('\r') && !escaped.contains('\n'), "不该留真换行");
        assert!(escaped.matches("``").count() == 0, "没有反引号就不该多出来");
    }

    fn commas_inside_quotes_or_brackets_are_not_separators() {
        assert_eq!(
            split_args(r#""C:/a, b.exe","x","f(a,b)""#),
            vec![r#""C:/a, b.exe""#, "\"x\"", "\"f(a,b)\""]
        );
    }
}

#[cfg(test)]
mod opencc_tests {
    /// 用户实遇到的那种写法：`opencc]((%getZz%,%"opencc.exe"%,,s2t.json)`
    /// 多了一个 `(`，必须按逗号切成 4 个参数，第二个是路径。
    #[test]
    fn extra_opening_paren_does_not_swallow_args() {
        let parsed = super::parse(r#"XiaoYao_plus[opencc]((%getZz%,%"opencc.exe"%,,s2t.json)"#)
            .expect("解析");
        assert_eq!(parsed.function, "opencc");
        assert_eq!(parsed.args.len(), 4, "{:?}", parsed.args);
        assert_eq!(parsed.args[1], "%\"opencc.exe\"%");
        assert_eq!(parsed.args[3], "s2t.json");
    }
}

#[cfg(test)]
mod escape_tests {
    /// AHK 转义：``,`` 不当分隔符、``n`` 变真换行、`` `` 变反引号。
    #[test]
    fn ahk_escapes_are_decoded() {
        let bt = char::from(96);
        let call = format!("p[f](a{bt},b,c{bt}n,{bt}{bt})");
        let parsed = super::parse(&call).expect("解析");
        assert_eq!(parsed.args.len(), 3, "{:?}", parsed.args);
        assert_eq!(parsed.args[0], "a,b");
        assert_eq!(parsed.args[1], "c\n");
        assert_eq!(parsed.args[2], bt.to_string());
    }
}
