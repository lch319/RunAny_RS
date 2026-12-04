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
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '"' => {
                in_quote = !in_quote;
                current.push(ch);
            }
            '(' if !in_quote => {
                depth += 1;
                current.push(ch);
            }
            ')' if !in_quote => {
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
    // 结尾那个（可能是空串）也要留着：`f(a,)` 是「两个参数，第二个是空」
    out.push(current.trim().to_string());
    if out.len() == 1 && out[0].is_empty() {
        return Vec::new();
    }
    out
}

/// `RunPlugins` 目录（跟 exe 放一起，和原版一样）。
pub fn plugins_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("RunPlugins"))
}

/// 读 `RunAny_ObjReg.ini` 的 `[objreg]` 段：插件名 → GUID。
pub fn registry() -> BTreeMap<String, String> {
    let Some(dir) = plugins_dir() else {
        return BTreeMap::new();
    };
    let Ok(text) = std::fs::read_to_string(dir.join("RunAny_ObjReg.ini")) else {
        return BTreeMap::new();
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
    let Some(guid) = guid_of(&parsed.plugin) else {
        return Err(if crate::i18n::is_english() {
            format!(
                "Plugin \"{}\" isn't registered yet: run it once so it writes RunPlugins\\RunAny_ObjReg.ini",
                parsed.plugin
            )
        } else {
            format!(
                "插件「{}」还没注册：先跑一次它自己（或用原版跑一次），让 RunPlugins\\RunAny_ObjReg.ini 里出现它",
                parsed.plugin
            )
        });
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut unknown = None;
        if GetActiveObject(&guid, None, &mut unknown).is_err() {
            let _ = CoCreateInstance(&guid, None, CLSCTX_ALL).map(|_: windows::core::IUnknown| ());
            return Err(if crate::i18n::is_english() {
                format!(
                    "Plugin \"{}\" isn't running: set it to auto-start in plugin management, then restart",
                    parsed.plugin
                )
            } else {
                format!(
                    "插件「{}」没在运行：在「插件管理」里把它设成自动启动，然后重启本程序",
                    parsed.plugin
                )
            });
        }
        let Some(unknown) = unknown else {
            return Err("取不到插件对象".to_string());
        };
        use windows::core::Interface;
        let dispatch: IDispatch = unknown
            .cast()
            .map_err(|_| "插件对象不支持 IDispatch（不是 AHK 对象？）".to_string())?;

        // 函数名 → dispid
        let wide_name: Vec<u16> = parsed
            .function
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut dispid = 0i32;
        let names = [PCWSTR(wide_name.as_ptr())];
        if let Err(err) = dispatch.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, 0, &mut dispid)
        {
            let hint = if err.code() == DISP_E_UNKNOWNNAME {
                if crate::i18n::is_english() {
                    format!(": the plugin has no function \"{}\"", parsed.function)
                } else {
                    format!("：插件里没有「{}」这个函数", parsed.function)
                }
            } else {
                String::new()
            };
            return Err(format!("找不到插件函数{hint}"));
        }

        // COM 的参数是**倒着**放的
        let args: Vec<String> = parsed.args.iter().map(|arg| prepare_arg(arg)).collect();
        let mut values: Vec<VARIANT> = args.iter().map(|arg| bstr_variant(arg)).collect();
        values.reverse();
        let mut params = DISPPARAMS {
            rgvarg: if values.is_empty() {
                std::ptr::null_mut()
            } else {
                values.as_mut_ptr()
            },
            rgdispidNamedArgs: std::ptr::null_mut(),
            cArgs: values.len() as u32,
            cNamedArgs: 0,
        };
        let mut result = VARIANT::default();
        let mut except = EXCEPINFO::default();
        let mut arg_error = 0u32;
        let outcome = dispatch.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_METHOD,
            &mut params,
            Some(&mut result),
            Some(&mut except),
            Some(&mut arg_error),
        );
        let _ = VariantClear(&mut result);
        for value in values.iter_mut() {
            let _ = VariantClear(value);
        }
        outcome.map_err(|err| {
            if crate::i18n::is_english() {
                format!("Plugin call failed: {err}")
            } else {
                format!("插件调用失败：{err}")
            }
        })
    }
}

/// 参数预处理：展开占位符，再处理原版那个 `%"clash.exe"%`「只写名字」的写法。
fn prepare_arg(arg: &str) -> String {
    let expanded = crate::placeholders::expand(arg);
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
    // 引号包着的原样去掉引号（AHK 那边按字符串收，不要带壳）
    let trimmed = expanded.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        return trimmed[1..trimmed.len() - 1].to_string();
    }
    expanded
}

/// 插件脚本是不是已经在跑：注册表里有它的 GUID，且 `GetActiveObject` 能拿到。
fn is_running(plugin: &str) -> bool {
    let Some(guid) = guid_of(plugin) else {
        return false;
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut unknown = None;
        GetActiveObject(&guid, None, &mut unknown).is_ok() && unknown.is_some()
    }
}

/// 把 `RunPlugins` 里**还没在跑**的插件脚本拉起来（原版启动时做的就是这件事）。
///
/// 判断「在不在跑」用的是 COM 注册表而不是进程名：插件脚本把自己的 GUID 注册进
/// ROT，能 `GetActiveObject` 到就是在跑。这样即使原版 RunAny 已经把这些脚本拉起来了，
/// 我们也不会重复启动一份（重复启动会触发 `#SingleInstance` 把原来那份杀掉，
/// 用户正在用的热键/工具会突然断掉）。
///
/// 返回启动了几个。
pub fn autostart_plugins() -> usize {
    let Some(dir) = plugins_dir() else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let known = registry();
    let Some(ahk) = crate::actions::ahk_path(crate::actions::ScriptLang::V1) else {
        return 0;
    };
    let mut started = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()).map(|ext| ext.eq_ignore_ascii_case("ahk")) != Some(true) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        // 没在 ini 里登记的（比如 ObjReg 工具本身）不自启：它不是「可调用的插件」
        if !known.contains_key(stem) {
            continue;
        }
        if is_running(stem) {
            continue;
        }
        let spawned = std::process::Command::new(&ahk).arg(&path).spawn();
        if spawned.is_ok() {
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

    #[test]
    fn commas_inside_quotes_or_brackets_are_not_separators() {
        assert_eq!(
            split_args(r#""C:/a, b.exe","x","f(a,b)""#),
            vec![r#""C:/a, b.exe""#, "\"x\"", "\"f(a,b)\""]
        );
    }
}
