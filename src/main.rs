//! 程序入口：安装设置、注册全局快捷键、装托盘、打开主窗口。
//!
//! 平时是「后台常驻 + 托盘」：启动不显示主窗口、也不弹控制台黑框
//! （release 用 `windows_subsystem = "windows"`），
//! 要唤出菜单就按全局快捷键、点托盘图标，或者在托盘菜单里打开设置。

// release 不要控制台窗口；debug 保留，方便看 `println!` 的日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audiovol;
mod autofill_runtime;
mod autostart;
mod backup;
mod calc;
mod label_ui;
mod runlog;
mod chrome;
mod column;
mod click_ui;
mod confirm;
mod quick_menu;
mod quick_search;
mod cursor;
mod drop_add;
mod everything;
mod extensions;
mod ext_js;
mod ext_sys;
mod ext_ui;
mod web_icon;
mod file_icon;
mod floating;
mod hint;
mod host;
mod hotkey;
mod hotkey_overview;
mod hotstring;
mod i18n;
mod actions;
mod autorule;
mod icon;
mod icon_cache;
mod runany_plugin;
mod item_editor;
mod keypad;
mod layout;
mod magic;
mod magic_ui;
mod mediakeys;
mod menu;
mod menu_edit;
mod menu_files;
mod osd;
mod placeholders;
mod popup;
mod progindex;
mod runany_import;
mod rule_editor;
mod runopts;
mod selection;
mod shell_menu;
mod settings;
mod settings_ui;
mod state;
mod text_area;
mod text_input;
mod text_menu;
mod theme;
mod tip_template;
mod tooltip;
mod cli;
mod suspend;
mod tray;
#[cfg(windows)]
mod window_border;
mod tree_view;
mod update;
mod undo;
mod when;
mod when_ui;
mod win32;

use std::borrow::Cow;
use std::time::Duration;

use gpui::{
    px, size, App, AppContext, AssetSource, Bounds, KeyBinding, Result, SharedString,
    TitlebarOptions, WindowBounds, WindowOptions,
};

/// 内嵌的线性图标（不依赖外部资源文件，换主题时跟着文字色走）。
const EDIT_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#ffffff" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M10.6 2.2l3.2 3.2-8 8-4.2 1 1-4.2 8-8z"/><path d="M9.2 3.6l3.2 3.2"/><path d="M2 14.3h12"/></svg>"##;

/// 复制（两份叠起来的纸）。
const COPY_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5"/><path d="M10.5 5.5V3.5A1.5 1.5 0 0 0 9 2H3.5A1.5 1.5 0 0 0 2 3.5V9a1.5 1.5 0 0 0 1.5 1.5h2"/></svg>"##;
/// 删除（垃圾桶）。
const TRASH_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 4.5h11"/><path d="M6 4.5V3a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1v1.5"/><path d="M3.8 4.5l.7 8.2a1.2 1.2 0 0 0 1.2 1.1h4.6a1.2 1.2 0 0 0 1.2-1.1l.7-8.2"/><path d="M6.5 7v4.5M9.5 7v4.5"/></svg>"##;
/// 启用 / 禁用（眼睛 / 划掉的眼睛）。
const EYE_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M1.5 8S4 3.5 8 3.5 14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8z"/><circle cx="8" cy="8" r="2"/></svg>"##;
const EYE_OFF_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M6.4 3.8A6.4 6.4 0 0 1 8 3.5c4 0 6.5 4.5 6.5 4.5a12 12 0 0 1-2.2 2.7"/><path d="M11 11.2A6.6 6.6 0 0 1 8 12.5C4 12.5 1.5 8 1.5 8a12 12 0 0 1 3-3.5"/><path d="M2 2l12 12"/></svg>"##;

/// 置顶（图钉）。
const PIN_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M5.4 1.8h5.2"/><path d="M6.6 1.8v3.4L4.6 7.6h6.8L9.4 5.2V1.8"/><path d="M8 7.6V14.2"/></svg>"##;
/// 明暗切换（半月）。
const THEME_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M13.4 9.6A5.8 5.8 0 0 1 6.4 2.6a5.8 5.8 0 1 0 7 7z"/></svg>"##;
/// 设置（齿轮）。
const GEAR_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M6.9 1.8h2.2l.3 1.7 1.5.9 1.6-.7 1.1 1.9-1.3 1.2v1.6l1.3 1.2-1.1 1.9-1.6-.7-1.5.9-.3 1.7H6.9l-.3-1.7-1.5-.9-1.6.7-1.1-1.9 1.3-1.2V7.3L2.4 6.1l1.1-1.9 1.6.7 1.5-.9.3-1.7z"/><circle cx="8" cy="8" r="2.1"/></svg>"##;
/// 收藏（星）。
const STAR_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M8 1.9l1.9 3.9 4.3.6-3.1 3 .8 4.3L8 11.6l-3.9 2.1.8-4.3-3.1-3 4.3-.6z"/></svg>"##;
const STAR_FILLED_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="currentColor" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"><path d="M8 1.9l1.9 3.9 4.3.6-3.1 3 .8 4.3L8 11.6l-3.9 2.1.8-4.3-3.1-3 4.3-.6z"/></svg>"##;

/// 菜单顶部 / 底部「还有更多」的箭头（线性 chevron，用 currentColor 跟着文字色走）。
const ARROW_DOWN_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 4.5L6 8l3.5-3.5"/></svg>"##;
const ARROW_UP_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 7.5L6 4l3.5 3.5"/></svg>"##;

/// 音量 OSD 的喇叭图标（有声音）。
const OSD_VOLUME_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z" fill="currentColor" stroke="none"/><path d="M15.3 8.8a4.4 4.4 0 0 1 0 6.4"/><path d="M18.1 6.2a8.2 8.2 0 0 1 0 11.6"/></svg>"##;
/// 音量 OSD 的喇叭图标（静音）。
const OSD_VOLUME_MUTE_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z" fill="currentColor" stroke="none"/><path d="M15.5 9.5l5 5"/><path d="M20.5 9.5l-5 5"/></svg>"##;
/// 亮度 OSD 的太阳图标。
const OSD_BRIGHTNESS_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3.6" fill="currentColor" stroke="none"/><path d="M12 2.8v2.4M12 18.8v2.4M2.8 12h2.4M18.8 12h2.4M5.5 5.5l1.7 1.7M16.8 16.8l1.7 1.7M18.5 5.5l-1.7 1.7M7.2 16.8l-1.7 1.7"/></svg>"##;

/// 扩展中心用的小图标：试运行（播放三角）、添加到菜单（列表 + 加号）、文件夹、地球、刷新。
const PLAY_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4.8 2.8l8.2 5.2-8.2 5.2z"/></svg>"##;
const PAUSE_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"><path d="M5.3 3.2v9.6"/><path d="M10.7 3.2v9.6"/></svg>"##;
/// 扩展卡片：简介（圆圈 i）/ 导出 zip（归档盒）。
const INFO_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="6"/><path d="M8 7.2v4"/><circle cx="8" cy="4.9" r=".6" fill="currentColor" stroke="none"/></svg>"##;
const ARCHIVE_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2 3.2h12v2.8H2z"/><path d="M3 6v6.2c0 .4.3.7.7.7h8.6c.4 0 .7-.3.7-.7V6"/><path d="M6.2 8.6h3.6"/></svg>"##;
const LIST_PLUS_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2.2 4h8.4"/><path d="M2.2 8h6.4"/><path d="M2.2 12h5.4"/><path d="M11.8 9.2v5"/><path d="M9.3 11.7h5"/></svg>"##;
const FOLDER_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M1.8 4.1c0-.6.5-1.1 1.1-1.1h3.2l1.5 1.6h6.5c.6 0 1.1.5 1.1 1.1v6.2c0 .6-.5 1.1-1.1 1.1H2.9c-.6 0-1.1-.5-1.1-1.1z"/></svg>"##;
const GLOBE_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="6"/><path d="M2 8h12"/><path d="M8 2c2.1 2.2 2.1 9.8 0 12M8 2c-2.1 2.2-2.1 9.8 0 12"/></svg>"##;
const REFRESH_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M13.3 8a5.3 5.3 0 1 1-1.55-3.75"/><path d="M13.4 2.4v3.5H9.9"/></svg>"##;

/// 扩展 / 结果卡片用的线性图标：关闭、朗读、折叠箭头、加号、拖拽手柄、对勾。
const CLOSE_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 3.5l9 9"/><path d="M12.5 3.5l-9 9"/></svg>"##;
const VOLUME2_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2.2 6.1h2.5l3.5-2.8v9.4L4.7 9.9H2.2z"/><path d="M10.6 5.4a3.7 3.7 0 0 1 0 5.2"/><path d="M12.7 3.5a6.2 6.2 0 0 1 0 9"/></svg>"##;
const CHEVRON_DOWN_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 5.8L8 10.3l4.5-4.5"/></svg>"##;
const CHEVRON_RIGHT_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M5.8 3.5L10.3 8l-4.5 4.5"/></svg>"##;
const PLUS_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3v10"/><path d="M3 8h10"/></svg>"##;
const GRIP_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="currentColor" stroke="none"><circle cx="5.5" cy="3.8" r="1"/><circle cx="10.5" cy="3.8" r="1"/><circle cx="5.5" cy="8" r="1"/><circle cx="10.5" cy="8" r="1"/><circle cx="5.5" cy="12.2" r="1"/><circle cx="10.5" cy="12.2" r="1"/></svg>"##;
const CHECK_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8.4l3.2 3.2L13 4.8"/></svg>"##;

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "icons/edit.svg" => Some(Cow::Borrowed(EDIT_ICON.as_bytes())),
            "icons/copy.svg" => Some(Cow::Borrowed(COPY_ICON.as_bytes())),
            "icons/trash.svg" => Some(Cow::Borrowed(TRASH_ICON.as_bytes())),
            "icons/eye.svg" => Some(Cow::Borrowed(EYE_ICON.as_bytes())),
            "icons/eye-off.svg" => Some(Cow::Borrowed(EYE_OFF_ICON.as_bytes())),
            "icons/pin.svg" => Some(Cow::Borrowed(PIN_ICON.as_bytes())),
            "icons/theme.svg" => Some(Cow::Borrowed(THEME_ICON.as_bytes())),
            "icons/gear.svg" => Some(Cow::Borrowed(GEAR_ICON.as_bytes())),
            "icons/star.svg" => Some(Cow::Borrowed(STAR_ICON.as_bytes())),
            "icons/star-filled.svg" => Some(Cow::Borrowed(STAR_FILLED_ICON.as_bytes())),
            "icons/arrow-down.svg" => Some(Cow::Borrowed(ARROW_DOWN_ICON.as_bytes())),
            "icons/arrow-up.svg" => Some(Cow::Borrowed(ARROW_UP_ICON.as_bytes())),
            "icons/osd-volume.svg" => Some(Cow::Borrowed(OSD_VOLUME_ICON.as_bytes())),
            "icons/osd-volume-mute.svg" => Some(Cow::Borrowed(OSD_VOLUME_MUTE_ICON.as_bytes())),
            "icons/osd-brightness.svg" => Some(Cow::Borrowed(OSD_BRIGHTNESS_ICON.as_bytes())),
            "icons/play.svg" => Some(Cow::Borrowed(PLAY_ICON.as_bytes())),
            "icons/pause.svg" => Some(Cow::Borrowed(PAUSE_ICON.as_bytes())),
            "icons/info.svg" => Some(Cow::Borrowed(INFO_ICON.as_bytes())),
            "icons/archive.svg" => Some(Cow::Borrowed(ARCHIVE_ICON.as_bytes())),
            "icons/list-plus.svg" => Some(Cow::Borrowed(LIST_PLUS_ICON.as_bytes())),
            "icons/folder.svg" => Some(Cow::Borrowed(FOLDER_ICON.as_bytes())),
            "icons/globe.svg" => Some(Cow::Borrowed(GLOBE_ICON.as_bytes())),
            "icons/refresh.svg" => Some(Cow::Borrowed(REFRESH_ICON.as_bytes())),
            "icons/x.svg" => Some(Cow::Borrowed(CLOSE_ICON.as_bytes())),
            "icons/volume2.svg" => Some(Cow::Borrowed(VOLUME2_ICON.as_bytes())),
            "icons/chevron-down.svg" => Some(Cow::Borrowed(CHEVRON_DOWN_ICON.as_bytes())),
            "icons/chevron-right.svg" => Some(Cow::Borrowed(CHEVRON_RIGHT_ICON.as_bytes())),
            "icons/plus.svg" => Some(Cow::Borrowed(PLUS_ICON.as_bytes())),
            "icons/grip.svg" => Some(Cow::Borrowed(GRIP_ICON.as_bytes())),
            "icons/check.svg" => Some(Cow::Borrowed(CHECK_ICON.as_bytes())),
            // 菜单项的图标可以是用户自己的 svg 文件：内置资源里没有就按路径读盘。
            // 这样 `svg().path(r"C:\icons\a.svg")` 也能画出来。
            other => std::fs::read(other).ok().map(Cow::Owned),
        })
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// 启动计时：`GPUI_MENU_DEBUG_STARTUP=1` 时打印每一段花了多久。
/// 给「从文件夹自动生成」的菜单项补图标（后台抠，回来再写回运行时缓存）。
///
/// 抠图标一条要 100~200ms，只能在后台做；做完让菜单 / 设置页重画一次。
fn warm_generated_icons(cx: &mut gpui::AsyncApp) {
    let jobs = crate::autofill_runtime::warm_jobs();
    if jobs.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let found = cx
            .background_executor()
            .spawn(async move {
                let mut out: Vec<(String, String, String)> = Vec::new();
                for (sub_id, item_id, value) in jobs {
                    if let Some(icon) = crate::icon_cache::badge_for_warm(&value) {
                        out.push((sub_id, item_id, icon));
                    }
                }
                out
            })
            .await;
        if found.is_empty() {
            return;
        }
        for (sub_id, item_id, icon) in found {
            crate::autofill_runtime::set_badge(&sub_id, &item_id, &icon);
        }
        let _ = cx.update(|app: &mut gpui::App| {
            crate::settings_ui::repaint_trees(app);
            app.refresh_windows();
        });
    })
    .detach();
}

/// 把所有裸文件名解析一遍写成 `EvFullPath.json`（后台、分批，别卡界面）。
fn spawn_ev_cache(cx: &mut gpui::App, names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let total = names.len();
    cx.spawn(async move |cx| {
        let mut pairs: Vec<(String, String)> = Vec::new();
        // 分批解析、每批之间让出一下：解析要读线程本地设置，只能主线程做，
        // 一次几十条会在启动时卡住界面
        for chunk in names.chunks(6) {
            let batch = cx.update(|_app| {
                chunk
                    .iter()
                    .filter_map(|name| {
                        crate::progindex::resolve(name).map(|path| (name.clone(), path))
                    })
                    .collect::<Vec<_>>()
            });
            pairs.extend(batch);
            cx.background_executor()
                .timer(std::time::Duration::from_millis(30))
                .await;
        }
        let written = cx.update(|_app| crate::progindex::write_cache(&pairs));
        println!("[progindex] EvFullPath.json 写了 {written} 条（共 {total} 个裸文件名）");
    })
    .detach();
}

/// 正在生成缓存的标记：别让 8 秒的循环连着派几次活
static EV_CACHE_BUILDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 盯着 Everything：它中途起来、而目录里还没有 `EvFullPath.json` 时补生成一次。
///
/// 场景：先开本程序（Everything 没跑，缓存也还没生成过），之后用户才启动 Everything。
fn spawn_ev_cache_watch(cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        // 每 8 秒看一眼：进程扫描很便宜，不值得上钩子
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(8))
                .await;
            let need = crate::progindex::cache_missing()
                && crate::everything::is_running()
                && !EV_CACHE_BUILDING.load(std::sync::atomic::Ordering::Relaxed);
            if !need {
                continue;
            }
            let names = cx.update(|_app| crate::settings::all_bare_names());
            if names.is_empty() {
                continue;
            }
            println!("[progindex] 检测到 Everything 起来了，补生成 EvFullPath.json");
            EV_CACHE_BUILDING.store(true, std::sync::atomic::Ordering::Relaxed);
            spawn_ev_cache_from(cx, names);
        }
    })
    .detach();
}

/// `AsyncApp` 版本的生成器（循环里拿到的是异步上下文）。
fn spawn_ev_cache_from(cx: &mut gpui::AsyncApp, names: Vec<String>) {
    let total = names.len();
    cx.spawn(async move |cx| {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for chunk in names.chunks(6) {
            let batch = cx.update(|_app| {
                chunk
                    .iter()
                    .filter_map(|name| {
                        crate::progindex::resolve(name).map(|path| (name.clone(), path))
                    })
                    .collect::<Vec<_>>()
            });
            pairs.extend(batch);
            cx.background_executor()
                .timer(std::time::Duration::from_millis(30))
                .await;
        }
        let written = cx.update(|_app| crate::progindex::write_cache(&pairs));
        EV_CACHE_BUILDING.store(false, std::sync::atomic::Ordering::Relaxed);
        println!("[progindex] EvFullPath.json 补写了 {written} 条（共 {total} 个裸文件名）");
    })
    .detach();
}

fn boot_mark(label: &str) {
    use std::sync::OnceLock;
    static BOOT: OnceLock<std::time::Instant> = OnceLock::new();
    static ON: OnceLock<bool> = OnceLock::new();
    let boot = BOOT.get_or_init(std::time::Instant::now);
    let on = *ON.get_or_init(|| std::env::var_os("GPUI_MENU_DEBUG_STARTUP").is_some());
    if on {
        eprintln!(
            "[startup] {:>7.1} ms  {label}",
            boot.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// 调试：把自己收到的参数原样写进文件（验证 `run_command` 的引号保真度）。
///
/// `RunAny_RS.exe --echo-args <输出文件> 任意 参数 串`
fn echo_args_to_file(path: &str) {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let _ = std::fs::write(path, args.join("\n"));
}

fn main() {
    if std::env::var_os("GPUI_MENU_DEBUG_PLUGINS").is_some() {
        let dir = runany_plugin::plugins_dir();
        eprintln!("[plugins] dir={dir:?}");
        for plugin in runany_plugin::list_plugins() {
            eprintln!(
                "[plugins] {} | {} | {} | desc={:?}",
                plugin.group,
                plugin.path.display(),
                plugin.name,
                plugin.desc
            );
        }
        eprintln!("[plugins] running={:?}", runany_plugin::running_names());
        return;
    }
    // 调试：`GPUI_MENU_DEBUG_PLUGIN="TestPlugin[Ping](a,b,c)"` 直接调一次插件并退出
    if let Ok(call) = std::env::var("GPUI_MENU_DEBUG_PLUGIN") {
        let auto = settings::read(|settings| settings.plugin_autostart.clone());
        let started = runany_plugin::autostart_plugins(&auto);
        eprintln!("[plugin] autostart={started}");
        match runany_plugin::execute(&call) {
            Ok(()) => eprintln!("[plugin] ok: {call}"),
            Err(err) => eprintln!("[plugin] err: {err}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--echo-args") {
        if let Some(path) = std::env::args().nth(2) {
            echo_args_to_file(&path);
        }
        return;
    }
    // 命令行调用：已经有实例在跑就**不重启**，把命令交过去再自己退出
    let cli_command = cli::parse();
    if let Some(cmd) = &cli_command {
        let exe_name = std::env::current_exe()
            .ok()
            .and_then(|path| path.file_name().map(|name| name.to_string_lossy().to_string()))
            .unwrap_or_else(|| "RunAny_RS.exe".to_string());
        if win32::other_instance_count(&exe_name) > 0 && cli::relay(cmd) {
            return;
        }
    }

    // 单实例：再开一次 exe = **重启**（把老的关掉再接管）。
    // 不做这个的话托盘里会挂两个图标、热键互相抢，用户以为「没生效」。
    {
        let killed = win32::kill_other_instances();
        if killed > 0 {
            println!("[popup-menu] 已在运行的 {killed} 个实例已退出（单实例启动）");
            // 稍等一下：让旧实例把托盘图标 / 钩子撤干净，否则新实例可能抢不到
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }

    boot_mark("进程入口");

    let cli_at_launch = cli_command.clone();
    gpui_platform::application().with_assets(Assets).run(move |cx: &mut App| {
        boot_mark("app 起来了");
        // 主窗口要显示的「最近执行」
        let state = cx.new(|_| host::AppState::default());
        cx.set_global(host::AppStateHandle(state.clone()));

        // 设置要在菜单之前装好：窗口池预热时就要按菜单项算层数
        settings::install(cx);
        // 下线过的内置扩展（改动前自动装上的那批）：启动时清掉，用户自己改过 / 重装过的保留
        let _ = extensions::cleanup_retired_builtins();
        boot_mark("设置解析完");

        // 命令行：主实例负责接待后续的 `--menu` / `--run` 等
        cli::start_listener(cx);
        if let Some(cmd) = cli_at_launch.clone() {
            // 刚启动就带命令：等菜单预热完再执行，免得撞上半初始化的状态
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(800))
                    .await;
                let _ = cx.update(|app| cli::dispatch(app, cmd));
            })
            .detach();
        }

        // 每次启动自动备一份（设置里开着才做），顺带按保留份数清理旧的那几份。
        // 放到后台线程：备份是几 MB 的复制，别挡着菜单预热。
        {
            // 设置在**主线程**读好再交给后台线程：`settings::read` 是 thread_local，
            // 后台线程读到的会是默认值（开关看着开了却不备份，就是这么来的）。
            let (auto, keep, dir) = settings::read(|settings| {
                (
                    settings.backup.auto,
                    settings.backup.keep.max(1) as usize,
                    settings.backup.dir.clone(),
                )
            });
            if auto {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(1200))
                        .await;
                    cx.background_spawn(async move {
                        match crate::backup::auto_backup_at(
                            crate::backup::dir_of(&dir).unwrap_or_default(),
                            keep,
                        ) {
                            Ok(Some(name)) => {
                                crate::runlog::note(&format!("[backup] 自动备份 {name}"))
                            }
                            Ok(None) => {}
                            Err(err) => {
                                crate::runlog::note(&format!("[backup] 自动备份失败：{err}"))
                            }
                        }
                    })
                    .detach();
                })
                .detach();
            }
        }

        // 「运行程序只填文件名」怎么变成完整路径：**全交给 Everything**。
        //
        // 这一层现在只做三件事：问 Everything、按设置里的规则挑一份、把结果缓存一会儿。
        // 自己扫盘的索引（不管是全盘那份还是「几百个 exe 的小索引」）都删了 ——
        // 找不到装在 D 盘的程序、文件挪了位置它也不知道，还得维护缓存过期与上限。
        // Everything 本来就在读 NTFS 的 MFT + USN 日志给整台机器建索引，
        // 我们只是借结果，自己这边零开销（见 `progindex` / `everything` 模块）。
        progindex::start();
        boot_mark("progindex 启动");

        // 菜单图标的磁盘缓存（`Icon/`）：启动后在后台把当前这套菜单里
        // 「运行程序」的图标都抠一遍存成 png。
        //
        // 为什么不在呼出菜单的时候现抠：菜单项只写了程序名（`WeChat.exe`）时，
        // 得先走 PATH → 本地索引 → Everything 查路径，一条几十毫秒，一千多项
        // 就是好几秒 —— 用户体感就是「呼出要等半天」。这里趁启动的空档做完，
        // 之后每次呼出只是「查表 + 量一下文件在不在」。
        {
            let (items, auto_icons, auto_web) = settings::read(|settings| {
                (
                    settings.items.clone(),
                    settings.auto_icons,
                    settings.auto_web_icons,
                )
            });
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .spawn(async move {
                        icon_cache::warm(&items, auto_icons);
                        web_icon::warm(&items, auto_web);
                    })
                    .await;
                // 补齐之后让设置页 / 编辑窗口重画一次（菜单每次呼出都会重建，不用管）
                let _ = cx.update(|app| {
                    settings_ui::repaint_trees(app);
                    item_editor::refresh_all(app);
                });
            })
            .detach();
        }

        // 清掉老版本留下的全盘索引缓存（可能几十 MB），不再使用
        everything::cleanup_legacy_index();
        boot_mark("清理老索引缓存");

        // Everything 没在运行时随本程序一起启动（设置里勾了才动）。
        // 放在启动这一段做：等第一次查文件名时它已经在建索引了。
        let spawned = everything::autostart_if_needed();
        boot_mark("Everything 拉起判断");
        if spawned {
            println!("[everything] 已随本程序启动 Everything");
        }

        // 裸文件名的「路况缓存」`EvFullPath.json`：Everything 要是在跑，就把**所有菜单配置**
        // 里用到的裸文件名都解析一遍存到 exe 同目录。这样 Everything 中途退出后，
        // 运行这些菜单项还能靠缓存补出完整路径（用户提的兜底需求）。
        //
        // 顺序反过来也管：先开本程序、Everything 后起来、目录里又没有缓存文件时，
        // 下面那个盯着的循环会补一次（用户明确要的）。
        if crate::everything::is_running() {
            spawn_ev_cache(cx, settings::all_bare_names());
        }
        spawn_ev_cache_watch(cx);

        // 子菜单的「自动生成」：启动后跑一遍**开了「仅开启软件时」的那些**。
        //
        // 手动模式等用户点「立即生成」；实时模式在每次呼出菜单那一刻重建
        // （见 `popup::open_with`），启动时不必碰。
        //
        // Everything 是刚拉起来的（上面那一步），索引可能还在建，第一次查多半是空的；
        // 所以查不到就隔几秒再试，最多三轮。查询本身走后台线程（`autofill_plan`
        // 不碰 App/线程本地状态），启动那一下不会被卡住。
        {
            let jobs = settings::autofill_jobs_where(&|spec| {
                spec.mode == settings::AutoFillMode::OnStart
            });
            if !jobs.is_empty() {
                cx.spawn(async move |cx| {
                    for attempt in 0..3 {
                        if attempt > 0 {
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(5))
                                .await;
                        }
                        let todo = jobs.clone();
                        let plan = cx
                            .background_executor()
                            .spawn(async move { settings::autofill_plan(&todo) })
                            .await;
                        if plan.entries.is_empty() {
                            continue;
                        }
                        // 启动时模式 = 重建，但**不写配置**：结果只挂在运行时缓存里
                        // （写配置会让 settings.json 每次启动都变一遍，见 autofill_runtime）
                        let n = settings::install_runtime_plan(&plan);
                        if n == 0 {
                            continue;
                        }
                        println!("[autofill] 启动时生成了 {n} 项（仅开启软件时的那几支，不写配置）");
                        let _ = cx.update(settings_ui::repaint_trees);
                        // 生成项的图标：后台抠一遍再写回（生成项不在配置里，
                        // 启动那轮 icon_cache::warm 扫不到，图标位一直空着）
                        warm_generated_icons(cx);
                        return;
                    }
                })
                .detach();
            }
        }

        // 调试：`GPUI_MENU_TEST_FOREIGN=久华|custom-1` —— 走「外来编辑」的完整开合
        if let Ok(spec) = std::env::var("GPUI_MENU_TEST_FOREIGN") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let _ = cx.update(move |app| {
                    let (profile, id) = spec.split_once('|').unwrap_or(("", ""));
                    let (profile, id) = (profile.trim().to_string(), id.trim().to_string());
                    let before = settings::read(|s| (s.effective_profile(), s.pending_profile.clone()));
                    crate::popup::debug_external_ctx(&profile, &id, app);
                    eprintln!(
                        "[foreign-test] 打开后 target={:?} 当前配置={:?}",
                        settings::foreign_edit_target(),
                        settings::read(|s| s.effective_profile())
                    );
                    // 模拟「确定」：flush + 还原
                    if settings::foreign_edit_target().is_some() {
                        crate::settings::end_foreign_edit(app, true);
                    }
                    eprintln!(
                        "[foreign-test] 关闭后 target={:?} 当前配置={:?} pending={:?}（之前 {:?}）",
                        settings::foreign_edit_target(),
                        settings::read(|s| s.effective_profile()),
                        settings::read(|s| s.pending_profile.clone()),
                        before
                    );
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_TEST_DELETE=测试F|custom-1` —— 跨配置右键「删除这一项」
        if let Ok(spec) = std::env::var("GPUI_MENU_TEST_DELETE") {
            let (profile, id) = spec.split_once('|').unwrap_or(("", ""));
            let (profile, id) = (profile.trim().to_string(), id.trim().to_string());
            crate::popup::debug_foreign_action(&profile, "delete", &id, cx);
            eprintln!("[del-test] 做完，当前配置={:?}", settings::read(|s| s.effective_profile()));
        }

        // 调试：`GPUI_MENU_TEST_MULTI=1` —— 呼出一张 → 置顶 → 切配置再呼一张
        if std::env::var_os("GPUI_MENU_TEST_MULTI").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    crate::popup::open(app);
                    crate::popup::set_pinned(true, app);
                    eprintln!("[multi] 第一张：{}", crate::popup::debug_menu_stats(app));
                    let profiles = crate::menu_files::list();
                    if let Some(second) = profiles.iter().find(|p| **p != settings::read(|s| s.shown_profile())) {
                        let original = settings::read(|s| s.effective_profile());
                        if settings::switch_profile(app, second).is_ok() {
                            crate::popup::note_restore(app, original);
                        }
                        crate::popup::open(app);
                        eprintln!("[multi] 第二张：{}", crate::popup::debug_menu_stats(app));
                    }
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_TEST_FLOAT=久华|custom-3` —— 跨配置悬浮按钮
        if let Ok(spec) = std::env::var("GPUI_MENU_TEST_FLOAT") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let (profile, id) = spec.split_once('|').unwrap_or(("", ""));
                let (profile, id) = (profile.trim().to_string(), id.trim().to_string());
                let qualified = crate::floating::qualified_id(&profile, &id);
                let _ = cx.update(move |app: &mut gpui::App| {
                    crate::floating::add(&qualified, app);
                    let list = settings::read(|s| {
                        s.floating
                            .iter()
                            .map(|b| (b.id.clone(), b.x, b.y))
                            .collect::<Vec<_>>()
                    });
                    eprintln!("[float-test] 按钮 = {list:?} 开着={}", crate::floating::count());
                });
            })
            .detach();
        }

        // 调试：`RUNANY_TEST_MENUCTX=<id>` —— 打开设置页 → 模拟右键那一项（截图用）
        if let Ok(id) = std::env::var("RUNANY_TEST_MENUCTX") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let id2 = id.clone();
                let _ = cx.update(move |app: &mut gpui::App| {
                    crate::settings_ui::open_page(app, Some("menu"));
                    let _ = id2;
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1500))
                    .await;
                let _ = cx.update(move |app: &mut gpui::App| {
                    crate::popup::open_item_context_ex(app, &id, true);
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(900))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    let _ = app;
                    let path = std::env::var("RUNANY_TEST_SHOT")
                        .unwrap_or_else(|_| "D:////v////shot_menu.png".to_string());
                    let ok = crate::win32::capture_screen(&path);
                    crate::runlog::note(&format!("[shot] 截图 {path} ok={ok}"));
                    eprintln!("[shot] {path} ok={ok}");
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_TEST_RCLICK=1` —— 模拟右键点悬浮按钮，看前台有没有被抢走
        if std::env::var_os("GPUI_MENU_TEST_RCLICK").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    crate::floating::add("久华::custom-3", app);
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1200))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    let hwnd = crate::floating::debug_first_hwnd();
                    let before = crate::win32::foreground_window();
                    eprintln!("[rc] 按钮={hwnd} 点之前前台={before:#x}");
                    crate::win32::send_right_click(hwnd);
                    let _ = app;
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(600))
                    .await;
                let _ = cx.update(|_app: &mut gpui::App| {
                    let hwnd = crate::floating::debug_first_hwnd();
                    eprintln!(
                        "[rc] 点之后前台={:#x} 菜单开着={} 按钮={hwnd}",
                        crate::win32::foreground_window(),
                        crate::quick_menu::is_open()
                    );
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_TEST_FLOAT_CTX=久华|custom-3` —— 走真实右键命令路径生成悬浮按钮
        if let Ok(spec) = std::env::var("GPUI_MENU_TEST_FLOAT_CTX") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let (profile, id) = spec.split_once('|').unwrap_or(("", ""));
                let (profile, id) = (profile.trim().to_string(), id.trim().to_string());
                let _ = cx.update(move |app: &mut gpui::App| {
                    // 模拟：别的配置的菜单开着，右键这一项 → 悬浮为桌面按钮
                    let original = settings::read(|s| s.effective_profile());
                    if settings::switch_profile(app, &profile).is_ok() {
                        crate::popup::note_restore(app, original);
                    }
                    crate::popup::open(app);
                    crate::popup::open_item_context(app, &id);
                    crate::popup::finish(
                        format!("__ctx:float:{id}").into(),
                        "".into(),
                        Vec::new(),
                        app,
                    );
                    let list = settings::read(|s| {
                        s.floating.iter().map(|b| b.id.clone()).collect::<Vec<_>>()
                    });
                    eprintln!("[float-ctx] 按钮 = {list:?}");
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_TEST_FAV=1` —— 收藏是否按配置各存一份
        if std::env::var_os("GPUI_MENU_TEST_FAV").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    let current = settings::read(|s| s.effective_profile());
                    // 给当前配置收藏第一项
                    let first = settings::read(|s| s.items.first().map(|i| i.id.clone()));
                    if let Some(id) = first {
                        settings::toggle_favorite(app, &id);
                    }
                    eprintln!(
                        "[fav] {current} 收藏 = {:?}",
                        settings::read(|s| s.favorites.clone())
                    );
                    // 切到另一套
                    let other = crate::menu_files::list()
                        .into_iter()
                        .find(|p| *p != current)
                        .unwrap_or_default();
                    if settings::switch_profile(app, &other).is_ok() {
                        eprintln!(
                            "[fav] 切到 {other} 后收藏 = {:?}（应为空）",
                            settings::read(|s| s.favorites.clone())
                        );
                    }
                    // 收藏子菜单里：别的配置的项也应该在
                    let _in_fav = settings::read(|s| {
                        s.items
                            .iter()
                            .find(|i| i.id == settings::FAV_ID)
                            .map(|i| i.children.iter().map(|c| c.label.clone()).collect::<Vec<_>>())
                            .unwrap_or_default()
                    });
                    let other_item = crate::settings::foreign_item(&other, "custom-1");
                    if let Some(node) = other_item {
                        let qualified = format!("{other}::{}", node.id);
                        crate::settings::toggle_favorite_qualified(app, &qualified);
                    }
                    let favs = settings::read(|s| s.favorites.clone());
                    let in_fav = settings::read(|s| {
                        s.items
                            .iter()
                            .find(|i| i.id == settings::FAV_ID)
                            .map(|i| i.children.iter().map(|c| c.label.clone()).collect::<Vec<_>>())
                            .unwrap_or_default()
                    });
                    let _ = in_fav;
                    eprintln!("[fav] 收藏两项后 favorites = {favs:?}");
                    eprintln!("[fav] 收藏子菜单 = {in_fav:?}");
                    eprintln!(
                        "[fav] 快速搜索「收藏」页行数 = {}",
                        crate::quick_search::debug_favorite_rows()
                    );
                    if settings::switch_profile(app, &current).is_ok() {
                        eprintln!(
                            "[fav] 菜单「只看收藏」行数 = {}",
                            crate::state::debug_favorites_only_rows()
                        );
                        eprintln!(
                            "[fav] 切回 {current} 后收藏 = {:?}（应恢复）",
                            settings::read(|s| s.favorites.clone())
                        );
                    }
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_TEST_FOREIGN_EDIT=默认|custom-1`
        // 走真实链路：换到某配置呼出菜单 → 右键这一项 → 点「编辑这一项」
        if let Ok(spec) = std::env::var("GPUI_MENU_TEST_FOREIGN_EDIT") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let (profile, id) = spec.split_once('|').unwrap_or(("", ""));
                let (profile, id) = (profile.trim().to_string(), id.trim().to_string());
                let _ = cx.update(move |app: &mut gpui::App| {
                    let original = settings::read(|s| s.effective_profile());
                    if settings::switch_profile(app, &profile).is_ok() {
                        crate::popup::note_restore(app, original);
                    }
                    crate::popup::open(app);
                    eprintln!("[fe] 呼出 {profile}：{}", crate::popup::debug_menu_stats(app));
                    // 真实的右键入口
                    crate::popup::open_item_context(app, &id);
                    // 模拟点「编辑这一项…」
                    crate::popup::finish(
                        format!("__ctx:edit:{id}").into(),
                        "".into(),
                        Vec::new(),
                        app,
                    );
                    let label = settings::read(|s| {
                        s.find_path(&id).and_then(|p| s.node(&p).map(|n| n.label.clone()))
                    });
                    eprintln!(
                        "[fe] 编辑器看到 label={label:?} 外来={:?} 当前={:?}",
                        settings::foreign_edit_target(),
                        settings::read(|s| s.effective_profile())
                    );
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(900))
                    .await;
                let _ = cx.update(move |app: &mut gpui::App| {
                    let _ = app;
                    eprintln!(
                        "[fe] 900ms 后（菜单已关）label={:?} 外来={:?}",
                        settings::read(|s| s.find_path("custom-3").and_then(|p| s.node(&p).map(|n| n.label.clone()))),
                        settings::foreign_edit_target()
                    );
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_TEST_PINNED_POPUP=1` —— 置顶一张 + 用别的配置呼一张 → 再按弹出键
        if std::env::var_os("GPUI_MENU_TEST_PINNED_POPUP").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    crate::popup::open(app);
                    crate::popup::set_pinned(true, app);
                    eprintln!("[pp] 当前配置菜单已置顶：{}", crate::popup::debug_menu_stats(app));
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(600))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    // 用「别的配置」的键呼一张（模拟菜单2）：临时切过去
                    let original = settings::read(|s| s.effective_profile());
                    let other = crate::menu_files::list()
                        .into_iter()
                        .find(|p| *p != original);
                    if let Some(other) = other {
                        if settings::switch_profile(app, &other).is_ok() {
                            crate::popup::note_restore(app, original.clone());
                        }
                    }
                    // 模拟「按配置专用键」：换树后直接弹（不走 Target::Popup）
                    crate::popup::open(app);
                    eprintln!("[pp] 菜单2 呼出后：{}", crate::popup::debug_menu_stats(app));
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(900))
                    .await;
                let _ = cx.update(|app: &mut gpui::App| {
                    crate::hotkey::debug_popup_hotkey(app);
                    eprintln!("[pp] 再按弹出键后：{}", crate::popup::debug_menu_stats(app));
                });
            })
            .detach();
        }

        // 调试：`GPUI_MENU_DEBUG_RESOLVE=notepad.exe` 看裸文件名最终解析到哪儿
        // （Everything 没在跑时应该走 EvFullPath 缓存）
        if let Ok(name) = std::env::var("GPUI_MENU_DEBUG_RESOLVE") {
            let ev = crate::everything::is_running();
            eprintln!(
                "[resolve] {name} -> {:?}（Everything {}）",
                crate::progindex::resolve(&name),
                if ev { "在跑" } else { "没在跑，走缓存" }
            );
        }

        // 调试：`GPUI_MENU_DEBUG_EVERYTHING=notepad.exe` 直接打一次 Everything 查询结果
        if let Ok(name) = std::env::var("GPUI_MENU_DEBUG_EVERYTHING") {
            let name = name.trim().to_string();
            if !name.is_empty() {
                let hits = everything::lookup(&name, 10);
                let status = everything::status();
                println!(
                    "[everything] query={name:?} backend={:?} source={} last_ms={} err={:?}",
                    status.backend, status.source, status.last_ms, status.last_error
                );
                for hit in &hits {
                    println!("[everything]   {} (mtime={})", hit.path, hit.mtime);
                }
                println!("[everything] 共 {} 条", hits.len());
            }
        }

        // 输入框右键菜单的状态（设置窗口和编辑窗口的根层都会观察它）
        text_menu::install(cx);
        boot_mark("install: text_menu");
        // 「键盘」面板：点着键往快捷键 / 发送按键里填，Win 键和左右修饰键都认
        keypad::install(cx);
        boot_mark("install: keypad");
        // 「生效条件」窗口（AHK 的 #If）：这条快捷键只在哪些窗口里生效
        when_ui::install(cx);
        boot_mark("install: when_ui");
        // 「一键直达」的规则窗口：类型下拉、多行表达式、直接新建直达项
        magic_ui::install(cx);
        boot_mark("install: magic_ui");

        // 设置窗口里那些输入框的按键（gpui 的自带示例也是这么绑的）
        bind_text_input_keys(cx);
        boot_mark("bind_text_input_keys");

        // 「没点确定就关窗 = 不保存」的兜底。
        //
        // 两个窗口右上角的 ✕ 是我们自己的按钮，点击回调里直接回滚；
        // 但 Alt+F4、任务栏右键「关闭窗口」走系统 WM_CLOSE，gpui 的 Windows 后端
        // 没有「即将关闭」的钩子，只能在窗口真的没了之后检查一遍：
        // 哪个窗口不在了、而配置还停在没应用的状态，就退回打开时的快照。
        // 启动时指针没动之前不弹悬停提示（否则悬浮按钮恰好出现在指针下面时，
        // 程序一启动就冒出一张菜单项提示卡）
        crate::tooltip::suppress_until_move();
        // 把设置里存着的悬浮按钮摆出来（放在设置装好之后）
        crate::floating::restore_all(cx);
        // 常驻巡检：副屏掉线后把悬浮按钮自动搬回主屏（否则看不见也拖不动）
        crate::floating::start_monitor(cx);
        // 调试：`GPUI_MENU_TEST_OVERVIEW=1` —— 3 秒后打开设置页的「总览全部配置」页签
        if std::env::var_os("GPUI_MENU_TEST_OVERVIEW").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let _ = cx.update(|cx| {
                    std::env::set_var("GPUI_MENU_DEBUG_KEYS_TAB", "overview");
                    crate::settings_ui::open_page(cx, Some("hotkeys"));
                });
            })
            .detach();
        }

        let sub = cx.on_window_closed(|cx, _id| {
            if !settings_ui::window_alive(cx) {
                settings_ui::revert_if_dirty(cx);
            }
            if !item_editor::window_alive(cx) {
                // 编辑窗口没了，「生效条件」和「按住键点击功能」那两扇也别自己飘着
                when_ui::close(cx);
                crate::click_ui::close_all(cx);
                item_editor::revert_if_dirty(cx);
            } else if !crate::click_ui::window_alive(cx) {
                // 按住键点击窗口被系统关掉（Alt+F4 等）：清掉这次新建还没确认的隐藏功能项
                crate::click_ui::forget_window(cx);
            }
        });
        // 这个订阅要活到进程结束（掉了就等于没注册）
        std::mem::forget(sub);

        // 预热弹出菜单的窗口池（后台逐帧建，避免启动卡顿）
        boot_mark("订阅 on_window_closed 之前");
        popup::init(cx);
        boot_mark("popup 窗口池预热开始");
        // 悬停提示的窗口也提前建好（藏起来），第一次悬停才不用等建窗口
        tooltip::install(cx);
        // 音量 / 亮度的 OSD 提示条（懒建窗口）+ 全局滚轮转发
        osd::install(cx);

        // 主窗口（演示面板）
        //
        // 平时**不显示**：有了托盘之后，程序该安安静静待在后台。
        // 它还是要建出来 —— GPUI 在最后一个窗口关掉时会退出应用，而弹出菜单的窗口池
        // 是异步逐个建的，靠它先把进程撑住。`show: false` 就是「建好但藏起来」。
        let show_main = std::env::var_os("GPUI_MENU_DEBUG_MAIN").is_some();
        let bounds = Bounds::centered(None, size(px(480.0), px(340.0)), cx);
        let before = win32::zed_window_handles();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("RunAny_RS".into()),
                    ..Default::default()
                }),
                show: show_main,
                ..Default::default()
            },
            |_window, cx| cx.new(|cx| host::HostView::new(state, cx)),
        )
        .expect("创建主窗口失败");
        // 这个窗口平时**一直藏着**，只是为了把进程撑住。GPUI 建窗时用的是
        // `CW_USEDEFAULT`，真实窗口是「整块屏幕」那么大 —— 一张 1424×744 的交换链
        // 光缓冲就 8 MB 上下，白白常驻着。藏着的窗口没人看，直接收成 480×340。
        if !show_main {
            if let Some(hwnd) = win32::zed_window_handles()
                .into_iter()
                .find(|candidate| !before.contains(candidate))
            {
                win32::resize_window(hwnd, 480.0, 340.0, cursor::scale_factor(cx));
            }
        }

        // 托盘图标：左键弹菜单、右键弹托盘菜单
        tray::install(cx);
        boot_mark("托盘图标装上");

        if show_main {
            cx.activate(true);
        }

        // 调试用：`GPUI_MENU_DEBUG_VOL=50` 直接设系统音量并回读（验 WASAPI 通不通）
        if let Ok(value) = std::env::var("GPUI_MENU_DEBUG_VOL") {
            if let Some(step) = crate::audiovol::parse_volume_step(&value) {
                let before = crate::audiovol::read_volume(0);
                let after = crate::audiovol::apply_volume(0, &step);
                eprintln!("[vol] {value} before={before:?} after={after:?}");
            }
        }

        // 调试用：`GPUI_MENU_DEBUG_BRIGHT=+5` 直接改亮度并回读
        if let Ok(value) = std::env::var("GPUI_MENU_DEBUG_BRIGHT") {
            if let Some((relative, amount)) = crate::audiovol::parse_brightness_step(&value) {
                for monitor in crate::audiovol::monitors() {
                    let before = crate::audiovol::brightness_of(monitor.handle);
                    let next = match before {
                        Some(current) if relative => (current as i32 + amount).clamp(0, 100) as u32,
                        Some(_) => amount.clamp(0, 100) as u32,
                        None => 50,
                    };
                    let ok = crate::audiovol::set_brightness(monitor.handle, next);
                    eprintln!(
                        "[bright] {} before={before:?} set={next} ok={ok} after={:?}",
                        monitor.name,
                        crate::audiovol::brightness_of(monitor.handle)
                    );
                }
            }
        }

        // 调试用：`GPUI_MENU_DEBUG_OSD=volume|brightness` 直接弹一次 OSD（截图 / 交互自测）
        if let Ok(kind) = std::env::var("GPUI_MENU_DEBUG_OSD") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = cx.update(move |app: &mut gpui::App| {
                    if kind.trim() == "brightness" {
                        let percent = crate::audiovol::monitors()
                            .into_iter()
                            .find_map(|m| crate::audiovol::brightness_of(m.handle))
                            .unwrap_or(70) as f32;
                        crate::osd::show_brightness(app, percent, Vec::new());
                    } else {
                        let percent = crate::audiovol::volume().unwrap_or(0.5) * 100.0;
                        let muted = crate::audiovol::muted().unwrap_or(false);
                        crate::osd::show_volume(app, 0, percent, muted);
                    }
                });
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_PROG_BG=Everything` 模拟设置页的做法：
        // 后台线程先装设置快照，再解析（验证线程间设置可见性）
        if let Ok(name) = std::env::var("GPUI_MENU_DEBUG_PROG_BG") {
            let snapshot = settings::snapshot();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = cx
                    .background_executor()
                    .spawn(async move {
                        settings::install_snapshot(snapshot);
                        let probe = crate::progindex::probe(&name);
                        eprintln!("[prog-bg] 解析 {name} -> {:?}", probe.resolved);
                    })
                    .await;
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_PROG=Everything` 打印同名候选的版本与排序结果
        if let Ok(name) = std::env::var("GPUI_MENU_DEBUG_PROG") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(900))
                    .await;
                let _ = cx.update(|_app| {
                    let probe = crate::progindex::probe(&name);
                    eprintln!("[prog] 解析 {name} -> {:?}", probe.resolved);
                    for cand in &probe.candidates {
                        eprintln!(
                            "[prog]   v={:>14} mtime={:>10} {}",
                            cand.version, cand.mtime, cand.path
                        );
                    }
                });
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_SHELLMENU_PATH=<路径>` 直接弹系统右键菜单
        if let Ok(path) = std::env::var("GPUI_MENU_DEBUG_SHELLMENU_PATH") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                let _ = cx.update(|app| {
                    let hwnd = app
                        .windows()
                        .first()
                        .and_then(|handle| {
                            handle
                                .update(app, |_, window, _| crate::win32::hwnd_of(window))
                                .ok()
                                .flatten()
                        })
                        .unwrap_or(0);
                    let (x, y) = crate::shell_menu::cursor_point();
                    crate::shell_menu::show(hwnd, path, x, y);
                });
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_QS=1` 直接把极简搜索框摆出来
        if std::env::var_os("GPUI_MENU_DEBUG_QS").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let _ = cx.update(|app| {
                    crate::quick_search::open(app);
                    if std::env::var("GPUI_MENU_DEBUG_QS_MODE").as_deref() == Ok("files") {
                        crate::quick_search::set_mode(app, crate::settings::QuickSearchMode::Files);
                    }
                    if let Ok(query) = std::env::var("GPUI_MENU_DEBUG_QS") {
                        if query != "1" {
                            crate::quick_search::set_query(app, &query);
                        }
                    }
                });
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_SETTINGS=1` 直接把设置窗口摆出来
        // （这台机器上模拟点击不可靠，看版式时省得手动点）
        if let Some(page) = std::env::var_os("GPUI_MENU_DEBUG_SETTINGS") {
            // `=1` 打开常规页；`=appearance` 这类值直接落到对应页（截图核对版式用）
            let page = page.to_string_lossy().to_string();
            settings_ui::open_page(cx, if page == "1" { None } else { Some(&page) });
        }
        // 调试用：`GPUI_MENU_DEBUG_EDITOR=<条目 id>` 直接摆出编辑窗口
        if let Some(id) = std::env::var("GPUI_MENU_DEBUG_EDITOR")
            .ok()
            .filter(|v| !v.is_empty())
        {
            item_editor::open(&id, cx);
        }
        // 调试用：`GPUI_MENU_DEBUG_WHEN=<条目 id>` 直接摆出「生效条件」窗口
        // （不经过编辑窗口，好把「窗口本身」和「从 render 里开窗」分开看）
        if let Some(id) = std::env::var("GPUI_MENU_DEBUG_WHEN")
            .ok()
            .filter(|v| !v.is_empty())
        {
            when_ui::open(&id, cx);
        }
        // 调试用：`GPUI_MENU_DEBUG_MENU=1` 启动后自己把菜单弹出来（配合
        // `GPUI_MENU_DEBUG_SELECTION=...` 检查「菜单第一项 = 选中内容」）
        if std::env::var_os("GPUI_MENU_DEBUG_MENU").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(900))
                    .await;
                let _ = cx.update(|app| {
                    popup::open(app);
                    // 截图核对版式时把菜单钉住，否则它会因为「失焦」立刻收起
                    if std::env::var_os("GPUI_MENU_DEBUG_MENU_PIN").is_some() {
                        popup::set_pinned(true, app);
                    }
                });
            })
            .detach();
        }
        // 调试：`GPUI_MENU_DEBUG_EDIT=1` 和 `GPUI_MENU_DEBUG_MENU` 一起用 —— 菜单钉住
        // （defer 的 apply_show_all 换完整树）之后再进编辑模式
        if std::env::var_os("GPUI_MENU_DEBUG_EDIT").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1600))
                    .await;
                let _ = cx.update(|app| {
                    popup::set_edit_mode(app, true);
                });
            })
            .detach();
        }
        // 调试：`GPUI_MENU_DEBUG_DROP=路径1|路径2|https://…` 编辑模式打开后，
        // 按当前光标位置模拟一次外部拖入（核对落点 / 插入 / 取网址标题）
        if let Ok(spec) = std::env::var("GPUI_MENU_DEBUG_DROP") {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(2400))
                    .await;
                let _ = cx.update(|app| {
                    let paths: Vec<std::path::PathBuf> = spec
                        .split('|')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .map(std::path::PathBuf::from)
                        .collect();
                    let idx = popup::debug_active_index(app);
                    popup::drop_external_items(idx, &paths, app);
                });
            })
            .detach();
        }
        // 调试用：`GPUI_MENU_DEBUG_CONTEXT=<条目 id>` 菜单弹出后再弹这一项的右键菜单
        // （核对「置顶菜单 + 右键菜单共存」用）
        if let Some(id) = std::env::var("GPUI_MENU_DEBUG_CONTEXT")
            .ok()
            .filter(|value| !value.is_empty())
        {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1600))
                    .await;
                let _ = cx.update(|app| popup::open_item_context(app, &id));
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_OPEN=工具,截图` 菜单弹出后按名称展开到那一层
        if let Ok(labels) = std::env::var("GPUI_MENU_DEBUG_OPEN") {
            let labels: Vec<String> = labels
                .split(',')
                .map(|label| label.trim().to_string())
                .filter(|label| !label.is_empty())
                .collect();
            if !labels.is_empty() {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1500))
                        .await;
                    let _ = cx.update(|app| popup::open_path(app, &labels));
                })
                .detach();
            }
        }

        // 调试用：`GPUI_MENU_DEBUG_TRAY=1` 直接弹托盘右键菜单
        if std::env::var_os("GPUI_MENU_DEBUG_TRAY").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(900))
                    .await;
                let _ = cx.update(|app| popup::open_tray(app));
            })
            .detach();
        }
        // 调试用：`GPUI_MENU_DEBUG_CTX=<条目 id>` 直接弹那一项的右键菜单
        if let Some(id) = std::env::var("GPUI_MENU_DEBUG_CTX")
            .ok()
            .filter(|value| !value.is_empty())
        {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(900))
                    .await;
                let _ = cx.update(|app| popup::open_item_context(app, &id));
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_SUB=<子菜单 id>` 走一遍「按子菜单快捷键」那条路
        if let Some(id) = std::env::var("GPUI_MENU_DEBUG_SUB")
            .ok()
            .filter(|value| !value.is_empty())
        {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(900))
                    .await;
                let _ = cx.update(|app| popup::open_submenu(app, &id));
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_SHOWALL=1` 菜单弹出后直接点一下「显示全部菜单」
        if std::env::var_os("GPUI_MENU_DEBUG_SHOWALL").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1600))
                    .await;
                let _ = cx.update(|app| popup::show_all_now(app));
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_RUN=<条目 id>` 直接跑那一项的动作
        if let Some(id) = std::env::var("GPUI_MENU_DEBUG_RUN")
            .ok()
            .filter(|value| !value.is_empty())
        {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = cx.update(|app| popup::run_item_now(app, &id));
            })
            .detach();
        }

        // 调试用：`GPUI_MENU_DEBUG_ICON=<动作值>` 看看这一条能不能解析出程序
        // （只填文件名时图标就靠它），比如 `GPUI_MENU_DEBUG_ICON=AutoHotkey.exe`
        if let Some(value) = std::env::var("GPUI_MENU_DEBUG_ICON")
            .ok()
            .filter(|value| !value.is_empty())
        {
            eprintln!(
                "[icon] program_of({value:?}) = {:?}",
                crate::icon::program_of(&value)
            );
        }

        // 调试用：`GPUI_MENU_DEBUG_RESOLVE=<文件名>` 打一下索引查到的候选和最终补出来的命令
        if let Some(name) = std::env::var("GPUI_MENU_DEBUG_RESOLVE")
            .ok()
            .filter(|value| !value.is_empty())
        {
            let status = everything::status();
            eprintln!(
                "[progindex] 裸文件名交给 Everything（后端 {:?} / {}）",
                status.backend, status.source
            );
            for candidate in progindex::candidates(&name) {
                eprintln!(
                    "[progindex]   {}  mtime={}  v={}",
                    candidate.path, candidate.mtime, candidate.version
                );
            }
            eprintln!(
                "[progindex] resolve({name:?}) = {:?}",
                progindex::resolve(&name)
            );
            eprintln!(
                "[progindex] command = {:?}",
                progindex::resolve_command(&format!("{name} --flag"))
            );
        }

        // 调试用：`GPUI_MENU_DEBUG_HOTSTRING=huiz` 打一下热字符串规则和提示内容
        if let Some(text) = std::env::var("GPUI_MENU_DEBUG_HOTSTRING")
            .ok()
            .filter(|value| !value.is_empty())
        {
            hotstring::debug_match(&text);
        }

        // 调试用：`GPUI_MENU_DEBUG_TIP=<条目 id>` 不等鼠标，直接把提示摆出来
        if let Some(id) = std::env::var("GPUI_MENU_DEBUG_TIP")
            .ok()
            .filter(|value| !value.is_empty())
        {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1600))
                    .await;
                let _ = cx.update(|app| tooltip::show_now(app, &id));
            })
            .detach();
        }

        // 全局快捷键：主菜单那一键 + 每个条目自己的触发键
        // （设完在「设置 → 热键」里改，改完当场重新注册）
        hotkey::install(cx);
        boot_mark("全局快捷键就绪");

        // 诊断用：`GPUI_MENU_RUN_TEST=ahk|C:\…\cmd.exe /K ping {selection} -t`
        // 启动时直接跑一遍这条动作（选中内容取剪贴板），把最终命令和结果打到日志里。
        // 诊断：直接把一段文本当成「选中内容」（配合 GPUI_MENU_DEBUG_RUN=<条目 id> 用）
        if let Ok(text) = std::env::var("GPUI_MENU_RUN_TEST_SEL") {
            crate::selection::inject_text(&text);
            crate::selection::set_run_policy(crate::selection::RunPolicy::UseCaptured);
        }
        // 诊断：直接跑一个内置动作（`GPUI_MENU_RUN_BUILTIN=net.ping|223.198.69.78`）
        if let Ok(spec) = std::env::var("GPUI_MENU_RUN_BUILTIN") {
            let (id, arg) = match spec.split_once('|') {
                Some((id, arg)) => (id.trim().to_string(), arg.to_string()),
                None => (spec.trim().to_string(), String::new()),
            };
            let mut params = std::collections::BTreeMap::new();
            if !arg.is_empty() {
                params.insert("address".to_string(), arg);
            }
            let step = crate::settings::ActionStep {
                kind: crate::settings::ActionKind::Builtin,
                value: id,
                delay_ms: 0,
                params,
                ..Default::default()
            };
            eprintln!("[builtin-test] {:?}", crate::popup::test_run_step(cx, &step));
        }

        if let Ok(spec) = std::env::var("GPUI_MENU_RUN_TEST") {
            let (mode, value) = match spec.split_once('|') {
                Some((mode, value)) => (mode.trim().to_string(), value.to_string()),
                None => (String::new(), spec.clone()),
            };
            // 选中内容：优先用环境变量直接给（沙箱 / 远程会话里剪贴板读不到）
            let sel = std::env::var("GPUI_MENU_RUN_TEST_SEL")
                .ok()
                .or_else(|| crate::win32::read_clipboard_text());
            if let Some(text) = sel {
                crate::selection::inject_text(&text);
            }
            // 诊断时别再现场重抓（我们的窗口就是前台，抓不到东西）
            crate::selection::set_run_policy(crate::selection::RunPolicy::UseCaptured);
            let mut params = std::collections::BTreeMap::new();
            if !mode.is_empty() && mode != "direct" {
                params.insert(
                    crate::settings::run_opts::MODE.to_string(),
                    mode.clone(),
                );
            }
            let step = crate::settings::ActionStep {
                kind: crate::settings::ActionKind::Run,
                value,
                delay_ms: 0,
                params,
                ..Default::default()
            };
            let result = crate::popup::test_run_step(cx, &step);
            eprintln!("[run-test] 结果 = {result:?}");
        }

        // 退出时按设置关掉我们启动的插件进程（已注册 / 未注册分开控制）。
        // 不挂这个的话，插件会变成「孤儿」一直留在托盘里，下次启动还会撞
        // `#SingleInstance`。
        cx.on_app_quit(|cx| {
            let (registered, unregistered, close_floating) = settings::read(|settings| {
                (
                    settings.plugin_kill_registered,
                    settings.plugin_kill_unregistered,
                    settings.floating_close_on_quit,
                )
            });
            if close_floating {
                crate::floating::close_all(cx);
            }
            if registered || unregistered {
                let killed = crate::runany_plugin::kill_started_plugins(registered, unregistered);
                if killed > 0 {
                    eprintln!("[plugin] 退出时关掉了 {killed} 个插件脚本");
                }
            }
            async {}
        })
        .detach();

        // 原版 RunAny 的插件脚本：把没在跑的那几个拉起来（它们靠 COM 注册表被调用）
        // 配置在主线程读完再交给后台线程（设置是 thread_local 的）
        let auto = settings::read(|settings| settings.plugin_autostart.clone());
        let debug_auto = std::env::var_os("GPUI_MENU_DEBUG_AUTOSTART").is_some();
        cx.spawn(async move |cx| {
            let started = cx
                .background_executor()
                .spawn(async move { crate::runany_plugin::autostart_plugins(&auto) })
                .await;
            if debug_auto {
                let _ = cx.update(|_app| {
                    eprintln!("[autostart] started={started}");
                });
                eprintln!("[autostart] running={:?}", crate::runany_plugin::running_names());
            }
        })
        .detach();

        // 热字符串：在别的程序里敲一串字就执行菜单项（AHK 的 hotstring）。
        // 钩子只在真的配了短语时才装 —— 一条都没配就零开销。
        hotstring::install(cx);
        // 提示小卡片（敲到第 N 个字符时在鼠标旁边冒出来）
        hint::install(cx);

        // 自动规则：启动后按「轮次 × 间隔」检测环境条件，命中就执行菜单项
        autorule::start(cx);

        // 调试：`GPUI_MENU_DEBUG_RULE_EDIT=1` 进来就打开第一条规则的编辑窗口
        if std::env::var_os("GPUI_MENU_DEBUG_RULE_EDIT").is_some() {
            if let Some(id) = settings::read(|settings| {
                settings.auto_rules.first().map(|rule| rule.id.clone())
            }) {
                rule_editor::open(&id, cx);
            }
        }

        // 启动那一波（设置解析、programs.json、图标、两个预热窗口）干完以后，
        // 把工作集还给系统：不开菜单的时候，这程序就是托盘里挂着的一个东西，
        // 常驻三、五兆比常驻四十七兆体面得多。
        //
        // 时间点很关键：太早会把**正在初始化**的驱动页赶出去（实测 600ms 时裁，
        // 下一次弹菜单多花 700ms）；等预热全部落地（提示卡 400ms、小卡片 700ms）
        // 之后再裁，第一次弹菜单只多 10ms 上下。
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(6000))
                .await;
            let _ = cx.update(|_app| win32::trim_working_set());
        })
        .detach();
    });
}

/// 文本输入框的编辑键。
fn bind_text_input_keys(cx: &mut App) {
    use text_input::{
        Backspace, Copy, Cut, Delete, End, Home, Left, Paste, Redo, Right, SelectAll, SelectLeft,
        SelectRight, ShowCharacterPalette, Undo,
    };

    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, None),
        KeyBinding::new("delete", Delete, None),
        KeyBinding::new("left", Left, None),
        KeyBinding::new("right", Right, None),
        KeyBinding::new("shift-left", SelectLeft, None),
        KeyBinding::new("shift-right", SelectRight, None),
        KeyBinding::new("ctrl-a", SelectAll, None),
        KeyBinding::new("ctrl-v", Paste, None),
        KeyBinding::new("ctrl-c", Copy, None),
        KeyBinding::new("ctrl-x", Cut, None),
        // 撤销 / 重做：Ctrl+Z、Ctrl+Y，另外 Ctrl+Shift+Z 也算重做（很多人习惯这个）
        KeyBinding::new("ctrl-z", Undo, None),
        KeyBinding::new("ctrl-y", Redo, None),
        KeyBinding::new("ctrl-shift-z", Redo, None),
        KeyBinding::new("home", Home, None),
        KeyBinding::new("end", End, None),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, None),
    ]);
}
