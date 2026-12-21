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
    FontWeight, Global, IntoElement, Render, SharedString, Window, WindowBackgroundAppearance,
    WindowBounds, WindowOptions,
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
                    .hover(|style| style.bg(theme::surface_hover()))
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
