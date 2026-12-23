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
    FontWeight, Global, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Render, ScrollHandle, SharedString, Window, WindowBackgroundAppearance, WindowBounds,
    WindowOptions,
};

use crate::settings::{ItemKind, ItemSetting};
use crate::theme;

const WIDTH: f32 = 940.0;
const HEIGHT: f32 = 580.0;
const MIN_WIDTH: f32 = 640.0;
const MIN_HEIGHT: f32 = 340.0;
const ROW_H: f32 = 28.0;
/// 自定义滚动条（和设置页同一套尺寸）
const BAR_W: f32 = 4.0;
const BAR_HIT_W: f32 = 10.0;
const MIN_BAR_THUMB: f32 = 28.0;
const BAR_PAD: f32 = 4.0;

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
    /// 只显示「快捷键生效」的项（当前配置 + 勾了「非当前配置也生效」的配置里的启用项）；
    /// 默认是。点顶部「全部」切到看所有配置。
    only_active: bool,
    scroll: ScrollHandle,
    /// 滚动条滑块拖动：按下时的 (鼠标 y, 当时的滚动偏移)
    bar_drag: Option<(f32, f32)>,
}

impl OverviewView {
    fn reload(&mut self) {
        self.stamp = menus_stamp();
        self.rows = collect_rows(self.only_active);
        self.apply_sort();
    }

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
///
/// `only_active` = 只收「快捷键真的生效」的：当前配置里的启用项，加上
/// 勾了「非当前配置也生效」(`hotkeys_when_inactive`) 的那几套里的启用项 ——
/// 和 `hotkey::sync` 真正去注册键盘钩子的口径一致。没勾的配置收进来也是
/// 不会触发的，混在表里只会看花眼。
fn collect_rows(only_active: bool) -> Vec<Row> {
    let current = crate::settings::read(|settings| settings.effective_profile());
    let mut rows = Vec::new();
    for name in crate::menu_files::list() {
        let Some(file) = crate::menu_files::load(&name) else {
            continue;
        };
        if only_active && name != current && !file.hotkeys_when_inactive {
            continue;
        }
        walk(&file.items, &name, &mut rows, only_active);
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
fn overview_ctx_entries(profile: &str, id: &str) -> Vec<crate::menu::MenuEntry> {
    use crate::settings::ctx_entry;
    let current = crate::settings::read(|settings| settings.effective_profile());
    let qid = if profile == current {
        id.to_string()
    } else {
        format!("{profile}::{id}")
    };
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
            format!("__ctx:delete:{qid}"),
            crate::i18n::t("删除这一项").to_string(),
            "✕",
        ),
    ]
}

fn walk(items: &[ItemSetting], profile: &str, rows: &mut Vec<Row>, only_active: bool) {
    for item in items {
        if item.kind != ItemKind::Separator && !(only_active && !item.enabled) {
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
        walk(&item.children, profile, rows, only_active);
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
            self.rows = collect_rows(self.only_active);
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
            .track_scroll(&self.scroll)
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
                    // 右键：编辑 / 复制名称 / 复制整项 / 删除（和主菜单右键同一套命令，
                    // 用鼠标抬起避免紧跟着的松开被菜单当成「点了外面」）
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                            this.selected = Some((rclick_profile.clone(), rclick_id.clone()));
                            let entries = overview_ctx_entries(&rclick_profile, &rclick_id);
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
                    // 只看「快捷键生效」的项 / 全部配置（默认只看生效的）
                    .child(self.mode_button("仅生效", true, cx))
                    .child(self.mode_button("全部", false, cx))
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
                                this.rows = collect_rows(this.only_active);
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
            // 表格 + 自定义细滚动条（gpui 的 overflow_y_scroll 自己不画条）
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .flex()
                    .child(body)
                    .child(self.scrollbar(cx)),
            )
    }
}

impl OverviewView {
    /// 顶部的「仅生效 / 全部」切换按钮：`active_only` = 这个按钮代表「仅生效」模式。
    fn mode_button(&self, label: &'static str, active_only: bool, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.only_active == active_only;
        div()
            .id(SharedString::from(format!("ov-mode-{label}")))
            .h(px(22.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(if selected {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .when(selected, |style| style.bg(theme::accent_soft()))
            .text_size(px(10.5))
            .text_color(if selected {
                theme::accent()
            } else {
                theme::ui_text_secondary()
            })
            .cursor_pointer()
            .hover(|style| style.bg(theme::surface_hover()))
            .child(crate::i18n::t(label))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.only_active != active_only {
                    this.only_active = active_only;
                    this.reload();
                    window.refresh();
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    /// 自定义细滚动条：照 `ScrollHandle` 的偏移量手画，支持点轨道跳转 / 拖滑块。
    fn scrollbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let viewport = f32::from(self.scroll.bounds().size.height);
        let max = f32::from(self.scroll.max_offset().y);
        if max <= 1.0 || viewport <= 1.0 {
            return div().into_any_element();
        }
        let track_h = (viewport - BAR_PAD * 2.0).max(1.0);
        // 注意 `offset().y` 是负数（往下滚越来越负），位置要用 -offset
        let offset = (-f32::from(self.scroll.offset().y)).clamp(0.0, max);
        let thumb_h = (viewport * viewport / (viewport + max)).clamp(MIN_BAR_THUMB.min(track_h), track_h);
        let top = offset / max * (track_h - thumb_h);
        let dragging = self.bar_drag.is_some();
        div()
            .id("ov-scrollbar")
            .occlude()
            .absolute()
            .right(px(BAR_PAD))
            .top(px(BAR_PAD))
            .w(px(BAR_HIT_W))
            .h(px(track_h))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .right(px(0.))
                    .top(px(top))
                    .w(px(BAR_W))
                    .h(px(thumb_h))
                    .rounded(px(BAR_W / 2.0))
                    .bg(if dragging {
                        theme::accent()
                    } else {
                        theme::scrollbar()
                    }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    let base = f32::from(this.scroll.bounds().origin.y) + BAR_PAD;
                    let y = f32::from(event.position.y) - base;
                    let offset_now = -f32::from(this.scroll.offset().y);
                    let thumb_top = offset_now / max * (track_h - thumb_h);
                    if y >= thumb_top && y <= thumb_top + thumb_h {
                        this.bar_drag = Some((y, offset_now));
                    } else {
                        let ratio = ((y - thumb_h / 2.0) / (track_h - thumb_h)).clamp(0.0, 1.0);
                        this.scroll
                            .set_offset(gpui::point(px(0.), px(-ratio * max)));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                if let Some((grab_y, start)) = this.bar_drag {
                    let y = f32::from(event.position.y)
                        - (f32::from(this.scroll.bounds().origin.y) + BAR_PAD);
                    let span = (track_h - thumb_h).max(1.0);
                    let target = (start + (y - grab_y) / span * max).clamp(0.0, max);
                    this.scroll.set_offset(gpui::point(px(0.), px(-target)));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    if this.bar_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    if this.bar_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}

/// 打开（或重新打开）快捷键 / 热字符串总览窗口。
pub fn open(cx: &mut App) {
    // 同一时间只留一扇：再点一次就换新的（旧窗先关）
    if let Some(old) = handle(cx) {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }
    let rows = collect_rows(true);
    let mut width = WIDTH;
    let mut height = HEIGHT;
    if let Some(display) = cx.primary_display() {
        let screen = display.bounds();
        width = width.min(f32::from(screen.size.width) - 60.0);
        height = height.min(f32::from(screen.size.height) - 60.0);
    }
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    // 任务栏 / Alt+Tab 的窗口图标：GPUI 建窗不挂 WM_SETICON，要自己补
    let before = crate::win32::zed_window_handles();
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
                    only_active: true,
                    scroll: ScrollHandle::new(),
                    bar_drag: None,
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
        if let Some(hwnd) = crate::win32::zed_window_handles()
            .into_iter()
            .find(|candidate| !before.contains(candidate))
        {
            crate::win32::set_window_icon(hwnd);
        }
    }
}
