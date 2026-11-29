//! 极简搜索框：快捷键呼出的独立搜索窗口。
//!
//! 顶部两个「范围」切换：菜单项 / 本地文件（走 Everything）。
//! 中间一个输入框，下面是结果列表：↑↓ 选、回车执行、Esc 收起、Tab 切范围。

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::Focusable as _;
use gpui::{
    div, px, size, App, AppContext as _, Bounds, Context, Entity, FontWeight,
    IntoElement, Keystroke, MouseButton, Pixels, Render, SharedString, Styled, Window, WindowBounds,
    WindowKind, WindowOptions,
};

use crate::settings::{self, QuickSearchMode};
use crate::text_input::TextInput;
use crate::theme;

thread_local! {
    static HOST: RefCell<Option<gpui::WindowHandle<QuickSearch>>> = const { RefCell::new(None) };
}

const WIDTH: f32 = 560.0;
const HEIGHT: f32 = 420.0;
const ROW_H: f32 = 30.0;

/// 打开（已经开着就聚焦并回到输入框）。
pub fn toggle(cx: &mut App) {
    if let Some(handle) = HOST.with(|slot| *slot.borrow()) {
        if handle
            .update(cx, |view: &mut QuickSearch, window, cx| {
                view.focus_input(window, cx);
                window.activate_window();
            })
            .is_ok()
        {
            return;
        }
        HOST.with(|slot| *slot.borrow_mut() = None);
    }
    open(cx);
}

pub fn open(cx: &mut App) {
    let (cursor, screen, scale) = crate::cursor::anchor(cx);
    let screen = crate::win32::monitor_rect_at_cursor()
        .map(|(left, top, width, height)| Bounds {
            origin: gpui::point(
                px(left as f32 / scale.max(0.01)),
                px(top as f32 / scale.max(0.01)),
            ),
            size: size(
                px(width as f32 / scale.max(0.01)),
                px(height as f32 / scale.max(0.01)),
            ),
        })
        .unwrap_or(screen);

    let left = f32::from(screen.origin.x) + (f32::from(screen.size.width) - WIDTH) / 2.0;
    let x = left.max(f32::from(screen.origin.x) + 8.0);
    let y = f32::from(screen.origin.y) + f32::from(screen.size.height) * 0.16;
    let _ = cursor;

    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui::point(px(x), px(y)),
                size: size(px(WIDTH), px(HEIGHT)),
            })),
            titlebar: None,
            window_decorations: Some(gpui::WindowDecorations::Client),
            kind: WindowKind::PopUp,
            focus: true,
            show: false,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            window_background: gpui::WindowBackgroundAppearance::Opaque,
            ..Default::default()
        },
        |window, cx| cx.new(|cx| QuickSearch::new(window, cx)),
    );
    let Ok(handle) = opened else {
        return;
    };
    HOST.with(|slot| *slot.borrow_mut() = Some(handle));
    let _ = handle.update(cx, |view, window, cx| {
        let hwnd = crate::win32::hwnd_of(window);
        if let Some(hwnd) = hwnd {
            crate::win32::set_rounded_corners(hwnd, window.scale_factor());
        }
        crate::win32::show_window(hwnd.unwrap_or(0));
        view.focus_input(window, cx);
        window.activate_window();
    });
}

pub fn close(cx: &mut App) {
    let handle = HOST.with(|slot| slot.borrow_mut().take());
    if let Some(handle) = handle {
        let hwnd = handle
            .update(cx, |view, window, _cx| {
                crate::win32::hwnd_of(window).unwrap_or(0)
            })
            .unwrap_or(0);
        let removed = handle
            .update(cx, |_view, window, _cx| window.remove_window())
            .is_ok();
        if !removed && hwnd != 0 && crate::win32::window_alive(hwnd) {
            crate::win32::post_close(hwnd);
        }
    }
}

/// 一条搜索结果。
#[derive(Clone)]
struct Row {
    /// 主标题（菜单项名字 / 文件名）
    title: String,
    /// 右侧灰字（快捷键 / 所在目录）
    hint: String,
    /// 菜单项 id（文件行为空）
    id: String,
    /// 文件路径（菜单行为空）
    path: String,
}

pub struct QuickSearch {
    input: Entity<TextInput>,
    mode: QuickSearchMode,
    rows: Rc<Vec<Row>>,
    index: usize,
    /// 最近一次算结果用的词：避免每帧都重算
    last_query: String,
    last_mode: QuickSearchMode,
    _observe: Option<gpui::Subscription>,
}

impl QuickSearch {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mode = settings::read(|settings| settings.quick_search.mode);
        let placeholder = match mode {
            QuickSearchMode::Menu => "搜索菜单项…",
            QuickSearchMode::Files => "搜索本机文件（Everything）…",
        };
        let input = cx.new(|cx| TextInput::new("", placeholder, 15.0, cx));
        let observe = cx.observe(&input, |this, _input, cx| {
            this.recompute(cx);
            cx.notify();
        });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus);
        let mut this = Self {
            input,
            mode,
            rows: Rc::new(Vec::new()),
            index: 0,
            // 用哨兵：空串是合法查询，用空串当「没算过」会让第一次什么都不显示
            last_query: String::from("\u{0}"),
            last_mode: mode,
            _observe: Some(observe),
        };
        this.recompute(cx);
        this
    }

    fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus);
        cx.notify();
    }

    fn query(&self, cx: &Context<Self>) -> String {
        self.input.read(cx).text()
    }

    /// 重新算结果。菜单模式本地过滤，很快；文件模式走 Everything（有缓存）。
    fn recompute(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        // 同一个词、同一范围就不重算（输入框每次 notify 都进来一次）
        if query == self.last_query && self.mode == self.last_mode {
            return;
        }
        self.last_query = query.clone();
        self.last_mode = self.mode;
        self.index = 0;
        let limit = settings::read(|settings| settings.quick_search.limit).clamp(5, 200);

        let rows = match self.mode {
            QuickSearchMode::Menu => search_menu(&query, limit),
            QuickSearchMode::Files => search_files(&query, limit),
        };
        self.rows = Rc::new(rows);
    }

    fn switch_mode(&mut self, cx: &mut Context<Self>) {
        self.mode = match self.mode {
            QuickSearchMode::Menu => QuickSearchMode::Files,
            QuickSearchMode::Files => QuickSearchMode::Menu,
        };
        // 换了范围自然要重算：把 last_mode 改掉
        self.last_mode = match self.mode {
            QuickSearchMode::Menu => QuickSearchMode::Files,
            QuickSearchMode::Files => QuickSearchMode::Menu,
        };
        self.recompute(cx);
        cx.notify();
    }

    fn move_by(&mut self, delta: i32, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let len = self.rows.len() as i32;
        let next = (self.index as i32 + delta).rem_euclid(len);
        self.index = next as usize;
        cx.notify();
    }

    fn activate(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.index).cloned() else {
            return;
        };
        if !row.path.is_empty() {
            let quoted = settings::MenuSettings::quote_path(&row.path);
            let _ = crate::win32::launch_as(&quoted, false, None, "normal");
            close(cx);
            return;
        }
        if row.id.is_empty() {
            return;
        }
        let label = row.title.clone();
        let id = row.id.clone();
        if let Some((label, actions)) = settings::item_actions(&id) {
            close(cx);
            crate::popup::finish(
                SharedString::from(id),
                SharedString::from(label),
                actions,
                cx,
            );
        }
    }
}

/// 菜单项：按名字子串匹配（大小写不敏感）。
fn search_menu(query: &str, limit: usize) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let mut rows = Vec::new();
    settings::read(|settings| {
        fn walk(
            items: &[settings::ItemSetting],
            query: &str,
            limit: usize,
            rows: &mut Vec<Row>,
        ) {
            if rows.len() >= limit {
                return;
            }
            for item in items {
                if rows.len() >= limit {
                    return;
                }
                if item.kind == settings::ItemKind::Separator {
                    continue;
                }
                if query.is_empty() || item.label.to_lowercase().contains(query) {
                    rows.push(Row {
                        title: item.label.clone(),
                        hint: item.shortcut.clone(),
                        id: item.id.clone(),
                        path: String::new(),
                    });
                }
                walk(&item.children, query, limit, rows);
            }
        }
        walk(&settings.items, &query, limit, &mut rows);
    });
    rows
}

/// 本地文件：Everything。
fn search_files(query: &str, limit: usize) -> Vec<Row> {
    let query = query.trim();
    if query.len() < 1 {
        return Vec::new();
    }
    crate::everything::search(query, limit)
        .into_iter()
        .map(|hit| {
            let path = hit.path;
            let title = path
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(&path)
                .to_string();
            let parent = path
                .rsplit_once(['\\', '/'])
                .map(|(dir, _)| dir.to_string())
                .unwrap_or_default();
            Row {
                title,
                hint: parent,
                id: String::new(),
                path,
            }
        })
        .collect()
}

impl Render for QuickSearch {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let rows = self.rows.clone();
        let index = self.index;
        let focus = self.input.read(cx).focus_handle(cx);

        let chip = |label: &'static str, active: bool, cx: &mut Context<Self>| {
            let target = match label {
                "菜单项" => QuickSearchMode::Menu,
                _ => QuickSearchMode::Files,
            };
            div()
                .id(SharedString::from(format!("qs-chip-{label}")))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .text_size(px(11.5))
                .cursor_pointer()
                .when(active, |style| {
                    style
                        .bg(theme::accent())
                        .text_color(theme::text_on_accent())
                })
                .when(!active, |style| {
                    style
                        .bg(theme::surface_hover())
                        .text_color(theme::ui_text_secondary())
                })
                .child(crate::i18n::t(label))
                .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                    if this.mode != target {
                        this.mode = target;
                        this.recompute(cx);
                    }
                    this.focus_input(window, cx);
                    cx.notify();
                }))
        };

        let mut list = div().flex_1().min_h_0().flex().flex_col().px(px(4.));
        if rows.is_empty() {
            list = list.child(
                div()
                    .px(px(8.))
                    .py(px(10.))
                    .text_size(px(11.5))
                    .text_color(theme::ui_text_tertiary())
                    .child(match mode {
                        QuickSearchMode::Menu => crate::i18n::t("没有匹配的菜单项"),
                        QuickSearchMode::Files => {
                            crate::i18n::t("输入两个以上字符开始搜本机文件")
                        }
                    }),
            );
        }
        for (row_index, row) in rows.iter().enumerate() {
            let active = row_index == index;
            list = list.child(
                div()
                    .id(SharedString::from(format!("qs-row-{row_index}")))
                    .h(px(ROW_H))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(5.))
                    .when(active, |style| style.bg(theme::row_selected()))
                    .hover(|style| style.bg(theme::surface_hover()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(theme::text_primary())
                            .child(row.title.clone()),
                    )
                    .child(
                        div()
                            .max_w(px(260.))
                            .truncate()
                            .text_size(px(10.5))
                            .text_color(theme::ui_text_tertiary())
                            .child(row.hint.clone()),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &gpui::MouseDownEvent, _window, cx| {
                            this.index = row_index;
                            this.activate(cx);
                        }),
                    ),
            );
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .bg(theme::surface_elevated())
            .border_1()
            .border_color(theme::border())
            .rounded(px(10.))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _window, cx| {
                let key = event.keystroke.key.as_str();
                match key {
                    "escape" => close(cx),
                    "enter" | "return" => this.activate(cx),
                    "up" => this.move_by(-1, cx),
                    "down" => this.move_by(1, cx),
                    "tab" => this.switch_mode(cx),
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(2.))
                    .child(chip("菜单项", mode == QuickSearchMode::Menu, cx))
                    .child(chip("本地文件", mode == QuickSearchMode::Files, cx))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme::ui_text_tertiary())
                            .child(crate::i18n::t("Tab 切换 · 回车执行 · Esc 收起")),
                    ),
            )
            .child(
                div()
                    .h(px(32.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(theme::surface_sunken())
                    .border_1()
                    .border_color(theme::border_strong())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _: &gpui::MouseDownEvent, window, cx| {
                            window.focus(&focus);
                            cx.notify();
                        }),
                    )
                    .child(div().flex_1().min_w_0().h_full().flex().items_center().child(self.input.clone())),
            )
            .child(list)
    }
}

/// 键盘事件里用不到的字形簇垫片，避免未使用告警。
#[allow(dead_code)]
fn unused(_: Keystroke, _: Pixels) {}
