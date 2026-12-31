//! 命令行调用：让 `RunAny_RS.exe` 也能被别的程序 / 快捷方式直接使唤。
//!
//! ```text
//! RunAny_RS.exe --menu              弹出菜单（用当前配置）
//! RunAny_RS.exe --menu 工作          弹出「工作」这套配置的菜单
//! RunAny_RS.exe --run "打开设置"      直接执行某个菜单项（按 id 或名字找）
//! RunAny_RS.exe --run custom-12      同上，按 id
//! RunAny_RS.exe --search            打开极简搜索框
//! RunAny_RS.exe --settings          打开设置窗口
//! RunAny_RS.exe --settings 常规:禁用应用  直接打开某一页的某一个页签
//! ```
//!
//! 已经有实例在跑时**不重启**：把命令写进 `temp/cmd.json`，用命名事件叫醒它执行，
//! 然后自己退出（否则托盘里会多一个图标）。

use std::path::PathBuf;
use std::sync::mpsc::channel;

/// 一条命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// 弹出菜单；带名字就切到那套配置
    Menu(Option<String>),
    /// 执行某个菜单项（id 或名字）；`profile` = 在哪套配置里找（None = 当前）
    Run {
        profile: Option<String>,
        target: String,
    },
    Search,
    /// 打开设置；`page` = 直接落到哪一页（中英文都认，如「常规」/「ahk插件」），
    /// `tab` = 再落到该页的哪个页签（如「禁用应用」；也可直接写在 page 里 `页面:页签`）
    Settings {
        page: Option<String>,
        tab: Option<String>,
    },
    /// 安装一个扩展包（文件夹 / .runaext / .zip）
    InstallExt(PathBuf),
}

const EVENT_NAME: &str = "Local\\RunAnyRS_Command";

fn cmd_file() -> Option<PathBuf> {
    Some(crate::settings::portable_temp_dir()?.join("cmd.json"))
}

/// 把命令行参数解析成一条命令（没有命令就返回 None）。
pub fn parse() -> Option<Cmd> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_args(&args)
}

fn parse_args(args: &[String]) -> Option<Cmd> {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].trim();
        match arg {
            "--menu" | "-m" => {
                let name = args.get(index + 1).filter(|next| !next.starts_with('-'));
                return Some(Cmd::Menu(name.cloned()));
            }
            "--run" | "-r" => {
                let raw = args.get(index + 1)?.trim().to_string();
                if raw.is_empty() {
                    return None;
                }
                // `--run 工作:custom-12`（也支持中文冒号 `：`）= 在「工作」那套里找
                let (profile, target) = match raw.split_once(':').or_else(|| raw.split_once('：')) {
                    Some((profile, rest)) if !rest.trim().is_empty() => {
                        (Some(profile.trim().to_string()), rest.trim().to_string())
                    }
                    _ => (explicit_profile(), raw),
                };
                return Some(Cmd::Run { profile, target });
            }
            "--install-ext" | "--install-extension" => {
                let raw = args.get(index + 1)?.trim().trim_matches('"').to_string();
                if raw.is_empty() {
                    return None;
                }
                return Some(Cmd::InstallExt(PathBuf::from(raw)));
            }
            "--search" => return Some(Cmd::Search),
            "--settings" => {
                let mut page: Option<String> = None;
                let mut tab: Option<String> = None;
                if let Some(raw) = args
                    .get(index + 1)
                    .filter(|next| !next.trim().starts_with('-'))
                    .map(|name| name.trim())
                    .filter(|name| !name.is_empty())
                {
                    // `--settings 常规:禁用应用`（也支持中文冒号）
                    if let Some((p, t)) = raw.split_once(':').or_else(|| raw.split_once('：')) {
                        page = Some(p.trim().to_string()).filter(|s| !s.is_empty());
                        tab = Some(t.trim().to_string()).filter(|s| !s.is_empty());
                    } else {
                        page = Some(raw.to_string());
                        // 也支持分成两个参数：`--settings 常规 禁用应用`
                        tab = args
                            .get(index + 2)
                            .filter(|next| !next.trim().starts_with('-'))
                            .map(|name| name.trim().to_string())
                            .filter(|name| !name.is_empty());
                    }
                }
                return Some(Cmd::Settings { page, tab });
            }
            _ => index += 1,
        }
    }
    None
}

/// 命令行里另外写的 `--menu 工作` 可以给 `--run` 当「在哪套配置里找」。
fn explicit_profile() -> Option<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let index = args.iter().position(|arg| arg == "--menu" || arg == "-m")?;
    args.get(index + 1)
        .filter(|next| !next.starts_with('-'))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// 已经有实例在跑：把命令交给它（成功 = 已投递）。
pub fn relay(cmd: &Cmd) -> bool {
    let Some(path) = cmd_file() else {
        return false;
    };
    let payload = match cmd {
        Cmd::Menu(name) => format!("menu\t{}", name.clone().unwrap_or_default()),
        Cmd::Run { profile, target } => format!(
            "run\t{}\t{target}",
            profile.clone().unwrap_or_default()
        ),
        Cmd::Search => "search\t".to_string(),
        Cmd::Settings { page, tab } => format!(
            "settings\t{}\t{}",
            page.clone().unwrap_or_default(),
            tab.clone().unwrap_or_default()
        ),
        Cmd::InstallExt(path) => format!("installext\t{}", path.display()),
    };
    if std::fs::write(&path, payload).is_err() {
        return false;
    }
    crate::win32::signal_command_event(EVENT_NAME)
}

/// 主实例里：后台等事件，收到就把命令转给界面线程（界面线程用 `Receiver` 取）。
pub fn start_listener(cx: &mut gpui::App) {
    let (sender, receiver) = channel::<Cmd>();
    std::thread::spawn(move || loop {
        if !crate::win32::wait_command_event(EVENT_NAME, 500) {
            continue;
        }
        let Some(path) = cmd_file() else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let _ = std::fs::remove_file(&path);
        let mut parts = text.split('\t');
        let kind = parts.next().unwrap_or("").trim();
        let first = parts.next().unwrap_or("").trim().to_string();
        let second = parts.next().unwrap_or("").trim().to_string();
        let cmd = match kind {
            "menu" => Cmd::Menu((!first.is_empty()).then_some(first)),
            "run" if !second.is_empty() => Cmd::Run {
                profile: (!first.is_empty()).then_some(first),
                target: second,
            },
            "run" if !first.is_empty() => Cmd::Run {
                profile: None,
                target: first,
            },
            "search" => Cmd::Search,
            "settings" => Cmd::Settings {
                page: (!first.is_empty()).then_some(first),
                tab: (!second.is_empty()).then_some(second),
            },
            "installext" if !first.is_empty() => Cmd::InstallExt(PathBuf::from(first)),
            _ => continue,
        };
        if sender.send(cmd).is_err() {
            return;
        }
    });
    // 界面线程每 150ms 看一眼队列（GPUI 没有现成的「外部事件 → 主线程」通道）
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(150))
            .await;
        let _ = cx.update(|app| {
            while let Ok(cmd) = receiver.try_recv() {
                dispatch(app, cmd);
            }
        });
    })
    .detach();
}

/// 执行一条命令（必须在界面线程）。
pub fn dispatch(cx: &mut gpui::App, cmd: Cmd) {
    match cmd {
        Cmd::Menu(profile) => {
            if let Some(name) = profile {
                let _ = crate::settings::switch_profile(cx, &name);
            }
            crate::popup::open(cx);
        }
        Cmd::Run { profile, target } => match profile {
            // 指定了别的配置：**不切换当前配置**，直接在那份文件里找项执行
            // （切配置会重建菜单和热键，副作用太大）
            Some(profile) => run_item_in_profile(cx, &profile, &target),
            None => run_item(cx, &target),
        },
        Cmd::Search => crate::quick_search::toggle(cx),
        Cmd::Settings { page, tab } => {
            crate::settings_ui::open_page_tab(cx, page.as_deref(), tab.as_deref())
        }
        Cmd::InstallExt(path) => {
            let message = match crate::extensions::install_path(&path) {
                Ok(id) => {
                    let name = crate::extensions::get(&id)
                        .map(|ext| ext.name().to_string())
                        .unwrap_or_else(|| id.clone());
                    if crate::i18n::is_english() {
                        format!("Installed extension \"{name}\" ({id}) — enable it in Settings → Extensions")
                    } else {
                        format!("已安装扩展「{name}」（{id}），到设置 → 扩展中心点启用")
                    }
                }
                Err(err) => {
                    if crate::i18n::is_english() {
                        format!("Extension install failed: {err}")
                    } else {
                        format!("扩展安装失败：{err}")
                    }
                }
            };
            crate::hint::show_tip(cx, &message);
            crate::hint::hide_soon(cx, 5000);
            crate::settings_ui::open_page(cx, Some("extensions"));
            cx.refresh_windows();
        }
    }
}

/// 按 id 或名字找到菜单项并执行它（和点菜单项走同一条路）。
fn run_item(cx: &mut gpui::App, target: &str) {
    let found = crate::settings::read(|settings| {
        let by_id = settings.find_path(target).is_some();
        if by_id {
            return Some(target.to_string());
        }
        // 名字：从顶层往下找第一个 label 完全匹配的
        find_by_label(&settings.items, target)
    });
    let Some(id) = found else {
        crate::runlog::note(&format!("[cli] 没找到菜单项：{target}"));
        return;
    };
    crate::popup::run_item_from_cli(cx, &id);
}

/// 在指定的那套配置里找项并执行（不切当前配置）。
fn run_item_in_profile(cx: &mut gpui::App, profile: &str, target: &str) {
    let Some(file) = crate::menu_files::load(profile) else {
        crate::runlog::note(&format!("[cli] 没有这套配置：{profile}"));
        return;
    };
    let id = if crate::settings::find_in(&file.items, target).is_some() {
        target.to_string()
    } else {
        match find_by_label(&file.items, target) {
            Some(id) => id,
            None => {
                crate::runlog::note(&format!("[cli] {profile} 里没有菜单项：{target}"));
                return;
            }
        }
    };
    let Some(item) = crate::settings::find_in(&file.items, &id) else {
        return;
    };
    crate::runlog::note(&format!(
        "[cli] 在配置 {profile} 里执行 {id}（{}）",
        item.label
    ));
    crate::settings::record_recent(cx, &id);
    crate::selection::set_run_policy(crate::selection::RunPolicy::Fresh);
    crate::selection::request_recapture();
    // 用那一条自己的「接上选中 / 是否抓取」设置
    let actions = item.actions.clone();
    let append = item
        .append_selection
        .unwrap_or_else(|| crate::settings::read(|settings| settings.append_selection));
    crate::popup::run_actions_public(cx, actions, append);
}

fn find_by_label(items: &[crate::settings::ItemSetting], label: &str) -> Option<String> {
    for item in items {
        if item.label.trim() == label {
            return Some(item.id.clone());
        }
        if let Some(found) = find_by_label(&item.children, label) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{parse_args, Cmd};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn settings_accepts_page_tab_and_two_args() {
        assert_eq!(
            parse_args(&args(&["--settings", "常规:禁用应用"])),
            Some(Cmd::Settings {
                page: Some("常规".into()),
                tab: Some("禁用应用".into()),
            })
        );
        assert_eq!(
            parse_args(&args(&["--settings", "扩展中心：在线扩展"])),
            Some(Cmd::Settings {
                page: Some("扩展中心".into()),
                tab: Some("在线扩展".into()),
            })
        );
        assert_eq!(
            parse_args(&args(&["--settings", "扩展中心", "在线扩展"])),
            Some(Cmd::Settings {
                page: Some("扩展中心".into()),
                tab: Some("在线扩展".into()),
            })
        );
        assert_eq!(
            parse_args(&args(&["--settings", "常规"])),
            Some(Cmd::Settings {
                page: Some("常规".into()),
                tab: None,
            })
        );
        assert_eq!(
            parse_args(&args(&["--settings"])),
            Some(Cmd::Settings {
                page: None,
                tab: None,
            })
        );
        assert_eq!(parse_args(&args(&["--settings", "动作库"])), Some(Cmd::Settings {
            page: Some("动作库".into()),
            tab: None,
        }));
    }
}
