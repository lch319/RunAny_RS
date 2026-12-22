//! 「快捷键 / 热字符串总览」窗口：把所有配置里配过触发快捷键、局部快捷键、
//! 热字符串的菜单项列成一张可排序的表。
//!
//! 以前设置页「热键」「热字符串」页各有一个「筛选出…的项」按钮 —— 点了只把
//! **当前配置**的「菜单项」页过滤一下，看不到别的配置。这里合并成一扇独立
//! 窗口：列出所有配置，点表头按那一列正 / 反排序（像 AHK 插件里的那张表）。

use std::cell::Cell;

use gpui::prelude::*;
use gpui::{
    div, px, size, AnyElement, AnyWindowHandle, App, AppContext, Bounds, ClickEvent, Context,
    FontWeight, Global, IntoElement, MouseButton, MouseUpEvent, Render, SharedString, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions,
};

use crate::settings::{ItemKind, ItemSetting};
use crate::theme;

const WIDTH: f32 = 940.0;
const HEIGHT: f32 = 580.0;
const MIN_WIDTH: f32 = 640.0;
const MIN_HEIGHT: f32 = 340.0;
const ROW_H: f32 = 28.0;

/// 当前总览窗口的句柄（同一时间只开一扇）。
pub struct Handle(Cell<Option<AnyWindowHandle>>);
impl Global for Handle {}

pub fn install(cx: &mut App) {
    cx.set_global(Handle(Cell::new(None)));
}

fn handle(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<Handle>().and_then(|slot| slot.0.get())
}

/// 按哪一列排序。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Label,
    Hotkey,
    Local,
    Hotstring,
    Profile,
}

impl SortBy {
    fn value<'a>(&self, row: &'a Row) -> &'a str {
        match self {
            SortBy::Label => &row.label,
            SortBy::Hotkey => &row.hotkey,
            SortBy::Local => &row.local,
            SortBy::Hotstring => &row.hotstring,
            SortBy::Profile => &row.profile,
        }
    }
}

#[derive(Clone, Debug)]
struct Row {
    id: String,
    label: String,
    hotkey: String,
    /// 局部快捷键 + 生效条件（并成一行显示：`Ctrl+K · exe:chrome.exe`）
    local: String,
    hotstring: String,
    profile: String,
    enabled: bool,
}

struct OverviewView {
    rows: Vec<Row>,
    sort: SortBy,
    ascending: bool,
    /// 上次收表时的 `.runa` 指纹：任何一套配置的文件变了就重新收一遍
    stamp: u64,
    /// 选中的那一行（`(配置名, 项id)`），右键菜单弹出来前也先选上
    selected: Option<(String, String)>,
}

impl OverviewView {
    fn apply_sort(&mut self) {
        let sort = self.sort;
        let ascending = self.ascending;
        self.rows.sort_by(|a, b| {
            let ka = sort.value(a).to_lowercase();
            let kb = sort.value(b).to_lowercase();
            let order = ka
                .cmp(&kb)
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.profile.cmp(&b.profile));
            if ascending {
                order
            } else {
                order.reverse()
            }
        });
    }
}

/// 收所有配置（`menus/*.runa`）里配了触发键 / 局部快捷键 / 热字符串的菜单项。
fn collect_rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for name in crate::menu_files::list() {
        let Some(file) = crate::menu_files::load(&name) else {
            continue;
        };
        walk(&file.items, &name, &mut rows);
    }
    rows
}

/// 所有 `.runa` 的指纹（文件名 + 大小 + 修改时间）。
///
/// 总览窗口画每一帧时比一下：变了就重新收表。这样在总览里删/复制一项、
/// 或者编辑窗口里保存、或者别处切了配置，表格都会自己跟着变，不用手动点刷新。
fn menus_stamp() -> u64 {
    let Some(dir) = crate::menu_files::dir() else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut files: Vec<(String, u64, u64)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(&format!(".{}", crate::menu_files::EXT)) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs().wrapping_mul(1000) + u64::from(d.subsec_millis()))
                .unwrap_or(0);
            Some((name, meta.len(), modified))
        })
        .collect();
    files.sort();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (name, len, modified) in files {
        for byte in name.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= len;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        hash ^= modified;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 一行的右键菜单条目。走主菜单那套 `__ctx:` 命令分发，跨配置也能用：
/// - 当前配置的项用裸 id；
/// - 别的配置写成 `配置名::项id`，命令处理器会拆开前缀，在它自己那份 `.runa` 上做。
fn overview_ctx_entries(profile: &str, id: &str, enabled: bool) -> Vec<crate::menu::MenuEntry> {
    use crate::settings::ctx_entry;
    let current = crate::settings::read(|settings| settings.effective_profile());
    let qid = if profile == current {
        id.to_string()
    } else {
        format!("{profile}::{id}")
    };
    let dir_arrow = crate::i18n::t("粘贴到这一项下面").to_string();
    vec![
        ctx_entry(
            format!("__ctx:edit:{qid}"),
            crate::i18n::t("编辑这一项…").to_string(),
            "✎",
        ),
        ctx_entry(
            format!("__ctx:copy:{qid}"),
            crate::i18n::t("复制名称").to_string(),
            "⧉",
        ),
        ctx_entry(
            format!("__ctx:copyitem:{qid}"),
            crate::i18n::t("复制这一项（Ctrl+V 可粘贴）").to_string(),
            "▣",
        ),
        ctx_entry(
            format!("__ctx:duplicate:{qid}"),
            crate::i18n::t("原地复制一份").to_string(),
            "⎘",
        ),
        ctx_entry(format!("__ctx:paste:{qid}"), dir_arrow, "↓"),
        ctx_entry(
            format!("__ctx:toggle:{qid}"),
            crate::i18n::t(if enabled {
                "在菜单里隐藏"
            } else {
                "重新显示"
            })
            .to_string(),
            if enabled { "◌" } else { "◉" },
        ),
        ctx_entry(
            format!("__ctx:delete:{qid}"),
            crate::i18n::t("删除这一项").to_string(),
            "✕",
        ),
    ]
}

fn walk(items: &[ItemSetting], profile: &str, rows: &mut Vec<Row>) {
    for item in items {
        if item.kind != ItemKind::Separator {
            let hotkey = item.hotkey.trim().to_string();
            let local_key = item.hotkey_local.trim();
            let hotstring = item.hotstring.trim().to_string();
            if !hotkey.is_empty() || !local_key.is_empty() || !hotstring.is_empty() {
                let when = item
                    .hotkey_local_when
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let local = if local_key.is_empty() {
                    String::new()
                } else if when.is_empty() {
                    local_key.to_string()
                } else {
                    format!("{local_key} · {when}")
                };
                rows.push(Row {
                    id: item.id.clone(),
                    label: item.label.clone(),
                    hotkey,
                    local,
                    hotstring,
                    profile: profile.to_string(),
                    enabled: item.enabled,
                });
            }
        }
        walk(&item.children, profile, rows);
    }
}

fn cell(text: &str, dim: bool) -> AnyElement {
    let empty = text.trim().is_empty();
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(px(11.5))
        .text_color(if dim || empty {
            theme::ui_text_tertiary()
        } else {
            theme::text_primary()
        })
        .child(if empty { "—".to_string() } else { text.to_string() })
        .into_any_element()
}

impl Render for OverviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 哪套配置的文件变了（在总览里删/复制、编辑窗口保存、别处换配置）：重新收表
        let stamp = menus_stamp();
        if stamp != self.stamp {
            self.stamp = stamp;
            self.rows = collect_rows();
            self.apply_sort();
        }
        let total = self.rows.len();
        let with_global = self.rows.iter().filter(|r| !r.hotkey.is_empty()).count();
        let with_local = self.rows.iter().filter(|r| !r.local.is_empty()).count();
        let with_hs = self.rows.iter().filter(|r| !r.hotstring.is_empty()).count();
        let summary = if crate::i18n::is_english() {
            format!(
                "{total} items · hotkeys {with_global} · local {with_local} · hotstrings {with_hs}"
            )
        } else {
            format!("共 {total} 条 · 触发 {with_global} · 局部 {with_local} · 热字符串 {with_hs}")
        };
        let active = self.sort;
        let asc = self.ascending;

        let mut head = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(14.))
            .py(px(4.))
            .border_b_1()
            .border_color(theme::border());
        for (title, key) in [
            ("菜单项", SortBy::Label),
            ("触发快捷键", SortBy::Hotkey),
            ("局部快捷键", SortBy::Local),
            ("热字符串", SortBy::Hotstring),
            ("来源配置", SortBy::Profile),
        ] {
            let arrow = if key == active {
                if asc {
                    " ▲"
                } else {
                    " ▼"
                }
            } else {
                ""
            };
            head = head.child(
                div()
                    .id(SharedString::from(format!("ov-head-{title}")))
                    .flex_1()
                    .min_w_0()
                    .h(px(26.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .rounded(px(5.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if key == active {
                        theme::accent()
                    } else {
                        theme::ui_text_secondary()
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::surface_hover()))
                    .child(format!("{}{arrow}", crate::i18n::t(title)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if this.sort == key {
                            this.ascending = !this.ascending;
                        } else {
                            this.sort = key;
                            this.ascending = true;
                        }
                        this.apply_sort();
                        window.refresh();
                        cx.notify();
                    })),
            );
        }

        let mut body = div()
            .id("ov-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px(px(8.))
            .py(px(4.))
            .gap(px(1.));
        if self.rows.is_empty() {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(11.5))
                    .text_color(theme::ui_text_tertiary())
                    .child(crate::i18n::t(
                        "没有配过触发快捷键 / 局部快捷键 / 热字符串的菜单项",
                    )),
            );
        }
        for (index, row) in self.rows.iter().enumerate() {
            let dim = !row.enabled;
            let is_selected = self
                .selected
                .as_ref()
                .map(|(profile, id)| profile == &row.profile && id == &row.id)
                .unwrap_or(false);
            let click_id = row.id.clone();
            let click_profile = row.profile.clone();
            let rclick_id = row.id.clone();
            let rclick_profile = row.profile.clone();
            let rclick_enabled = row.enabled;
            body = body.child(
                div()
                    .id(SharedString::from(format!("ov-row-{index}")))
                    .w_full()
                    .h(px(ROW_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px(px(6.))
                    .rounded(px(4.))
                    .when(is_selected, |style| style.bg(theme::accent_soft()))
                    .hover(|style| style.bg(theme::surface_hover()))
                    // 双击 = 编辑这一项（别的配置的项走「外来编辑」窗口）；单击只选中
                    .on_click(cx.listener(move |this, event: &ClickEvent, _window, cx| {
                        this.selected = Some((click_profile.clone(), click_id.clone()));
                        if event.click_count() >= 2 {
                            crate::item_editor::open_for(
                                Some(click_profile.clone()),
                                &click_id,
                                cx,
                            );
                        }
                        cx.notify();
                    }))
                    // 右键：复制 / 原地复制 / 粘贴 / 隐藏 / 删除（和主菜单右键同一套命令，
                    // 用鼠标抬起避免紧跟着的松开被菜单当成「点了外面」）
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                            this.selected = Some((rclick_profile.clone(), rclick_id.clone()));
                            let entries =
                                overview_ctx_entries(&rclick_profile, &rclick_id, rclick_enabled);
                            crate::quick_menu::open(entries, cx);
                            cx.notify();
                        }),
                    )
                    .child(cell(&row.label, dim))
                    .child(cell(&row.hotkey, dim))
                    .child(cell(&row.local, dim))
                    .child(cell(&row.hotstring, dim))
                    .child(cell(&row.profile, dim)),
            );
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface_elevated())
            .text_color(theme::text_primary())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(8.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(crate::i18n::t("快捷键 / 热字符串总览")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::ui_text_tertiary())
                            .child(summary),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::ui_text_tertiary())
                            .child(crate::i18n::t("双击编辑 · 右键更多")),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("ov-refresh")
                            .h(px(22.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(theme::border_strong())
                            .text_size(px(10.5))
                            .text_color(theme::ui_text_secondary())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::surface_hover()))
                            .child(crate::i18n::t("刷新"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.stamp = menus_stamp();
                                this.rows = collect_rows();
                                this.apply_sort();
                                window.refresh();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("ov-close")
                            .size(px(24.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .text_color(theme::ui_text_tertiary())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::surface_hover()))
                            .child("✕")
                            .on_click(cx.listener(|_this, _: &ClickEvent, window, _cx| {
                                window.remove_window();
                            })),
                    ),
            )
            .child(head)
            .child(body)
    }
}

/// 打开（或重新打开）快捷键 / 热字符串总览窗口。
pub fn open(cx: &mut App) {
    // 同一时间只留一扇：再点一次就换新的（旧窗先关）
    if let Some(old) = handle(cx) {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }
    let rows = collect_rows();
    let mut width = WIDTH;
    let mut height = HEIGHT;
    if let Some(display) = cx.primary_display() {
        let screen = display.bounds();
        width = width.min(f32::from(screen.size.width) - 60.0);
        height = height.min(f32::from(screen.size.height) - 60.0);
    }
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            kind: gpui::WindowKind::Normal,
            is_resizable: true,
            is_movable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
            focus: true,
            show: true,
            window_background: WindowBackgroundAppearance::Opaque,
            ..Default::default()
        },
        move |_window, cx| {
            cx.new(|_cx| {
                let mut view = OverviewView {
                    rows,
                    sort: SortBy::Label,
                    ascending: true,
                    stamp: menus_stamp(),
                    selected: None,
                };
                view.apply_sort();
                view
            })
        },
    );
    if let Ok(opened) = opened {
        if let Some(slot) = cx.try_global::<Handle>() {
            slot.0.set(Some(AnyWindowHandle::from(opened)));
        }
    }
}
