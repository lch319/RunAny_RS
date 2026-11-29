//! 极简搜索框：快捷键呼出的独立搜索窗口。
//!
//! 顶上一排「范围」按钮（菜单项 / 本地文件）+ 可拖动窗口的空白条，
//! 中间一个输入框，下面是结果列表 —— **只有输入了内容才展开**，
//! 展开高度最多 `quick_search.max_height`，超过就滚动。

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::Focusable as _;
use gpui::{
    div, px, size, App, AppContext as _, Bounds, Context, Entity, IntoElement, MouseButton, Render,
    SharedString, Styled, Window, WindowBounds, WindowKind, WindowOptions,
};

use crate::settings::{self, QuickSearchMode};
use crate::text_input::TextInput;
use crate::theme;

thread_local! {
    static HOST: RefCell<Option<gpui::WindowHandle<QuickSearch>>> = const { RefCell::new(None) };
}

const PAD: f32 = 8.0;
const HEADER_H: f32 = 26.0;
const INPUT_H: f32 = 32.0;
const GAP: f32 = 6.0;
const ROW_H: f32 = 34.0;

/// 收起时的高度：只有顶部按钮条 + 输入框。
fn collapsed_height() -> f32 {
    PAD * 2.0 + HEADER_H + GAP + INPUT_H
}

fn window_width() -> f32 {
    settings::read(|settings| settings.quick_search.width).clamp(320.0, 1200.0)
}

fn max_list_height() -> f32 {
    settings::read(|settings| settings.quick_search.max_height).clamp(60.0, 1000.0)
}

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
    let (_cursor, screen, scale) = crate::cursor::anchor(cx);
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

    let width = window_width();
    let left = f32::from(screen.origin.x) + (f32::from(screen.size.width) - width) / 2.0;
    let x = left.max(f32::from(screen.origin.x) + 8.0);
    let y = f32::from(screen.origin.y) + f32::from(screen.size.height) * 0.16;

    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui::point(px(x), px(y)),
                size: size(px(width), px(collapsed_height())),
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
        if let Some(hwnd) = crate::win32::hwnd_of(window) {
            crate::win32::set_rounded_corners(hwnd, window.scale_factor());
            crate::win32::show_window(hwnd);
        }
        view.focus_input(window, cx);
        window.activate_window();
    });
}

/// 调试 / 外部调用：把输入框的内容换成 `text`（会立刻重算）。
pub fn set_query(cx: &mut App, text: &str) {
    let Some(handle) = HOST.with(|slot| *slot.borrow()) else {
        return;
    };
    let text = text.to_string();
    let _ = handle.update(cx, |view, _window, cx| {
        let input = view.input.clone();
        input.update(cx, |input, cx| input.set_text(&text, cx));
        view.recompute(cx);
        cx.notify();
    });
}

pub fn close(cx: &mut App) {
    let handle = HOST.with(|slot| slot.borrow_mut().take());
    if let Some(handle) = handle {
        let hwnd = handle
            .update(cx, |_view, window, _cx| crate::win32::hwnd_of(window).unwrap_or(0))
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
    /// 第二行灰字（快捷键 / 所在目录）
    hint: String,
    /// 图标位：菜单项的 badge（字符或图片路径）；文件按后缀给个 emoji
    badge: String,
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
            // 哨兵：空串是合法查询，用空串当「没算过」会让第一次什么都不显示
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
        if query == self.last_query && self.mode == self.last_mode {
            return;
        }
        self.last_query = query.clone();
        self.last_mode = self.mode;
        self.index = 0;

        // 没输入就不搜：窗口收成一条输入框（用户要求「默认不显示下拉列表」）
        if query.trim().is_empty() {
            self.rows = Rc::new(Vec::new());
            return;
        }
        let limit = settings::read(|settings| settings.quick_search.limit).clamp(5, 2000);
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
        // 换了范围自然要重算（把 last_mode 拨到另一边，让 recompute 真的跑）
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
        self.index = (self.index as i32 + delta).rem_euclid(len) as usize;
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
        let id = row.id.clone();
        if let Some((label, actions)) = settings::item_actions(&id) {
            close(cx);
            crate::popup::finish(SharedString::from(id), SharedString::from(label), actions, cx);
        }
    }

    /// 这个窗口现在该有多高：没结果就一小条，有结果按行数长，最多 `max_height`。
    fn target_height(&self) -> f32 {
        if self.rows.is_empty() {
            return collapsed_height();
        }
        let content = self.rows.len() as f32 * ROW_H + 4.0;
        collapsed_height() + GAP + content.min(max_list_height())
    }
}

/// 菜单项：按名字子串匹配（大小写不敏感）。
fn search_menu(query: &str, limit: usize) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let mut rows = Vec::new();
    settings::read(|settings| {
        fn walk(items: &[settings::ItemSetting], query: &str, limit: usize, rows: &mut Vec<Row>) {
            for item in items {
                if rows.len() >= limit {
                    return;
                }
                if item.kind == settings::ItemKind::Separator {
                    continue;
                }
                if item.label.to_lowercase().contains(query) {
                    rows.push(Row {
                        title: item.label.clone(),
                        hint: item_hint(item),
                        // 没配图标位就给个箭头，别让那 20px 空着
                        badge: if item.badge.trim().is_empty() {
                            "▸".to_string()
                        } else {
                            item.badge.clone()
                        },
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

/// 第二行的信息：快捷键提示 / 全局触发键 / 局部触发键 / 热字符串。
fn item_hint(item: &settings::ItemSetting) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !item.shortcut.trim().is_empty() {
        parts.push(item.shortcut.trim().to_string());
    }
    if !item.hotkey.trim().is_empty() {
        parts.push(format!("全局 {}", item.hotkey.trim()));
    }
    if !item.hotkey_local.trim().is_empty() {
        parts.push(format!("局部 {}", item.hotkey_local.trim()));
    }
    if !item.hotstring.trim().is_empty() {
        parts.push(format!("热字 {}", item.hotstring.trim()));
    }
    if !item.enabled {
        parts.push("已隐藏".to_string());
    }
    parts.join(" · ")
}

/// 本地文件：Everything。
fn search_files(query: &str, limit: usize) -> Vec<Row> {
    let query = query.trim();
    if query.is_empty() {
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
                badge: file_emoji(&path).to_string(),
                title,
                hint: parent,
                id: String::new(),
                path,
            }
        })
        .collect()
}

/// 按后缀给个 emoji 当图标（逐个读 shell 图标要做磁盘 IO，滚起来会卡）。
fn file_emoji(path: &str) -> &'static str {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "exe" | "msi" | "bat" | "cmd" | "ps1" => "⚙",
        "lnk" | "url" => "🔗",
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "svg" => "🖼",
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" => "🎬",
        "mp3" | "flac" | "wav" | "m4a" | "ogg" => "🎵",
        "zip" | "7z" | "rar" | "tar" | "gz" => "📦",
        "pdf" => "📕",
        "doc" | "docx" => "📘",
        "xls" | "xlsx" | "csv" => "📗",
        "ppt" | "pptx" => "📙",
        "txt" | "md" | "log" => "📄",
        "rs" | "js" | "ts" | "py" | "c" | "cpp" | "h" | "json" | "toml" | "yaml" | "yml" => "📜",
        _ => "📄",
    }
}

impl Render for QuickSearch {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let rows = self.rows.clone();
        let index = self.index;
        let focus = self.input.read(cx).focus_handle(cx);
        let width = window_width();

        // 高度 / 宽度按内容走：收起时只有输入框，有结果才展开
        let target = self.target_height();
        let viewport = window.viewport_size();
        if (f32::from(viewport.height) - target).abs() > 1.0
            || (f32::from(viewport.width) - width).abs() > 1.0
        {
            window.resize(size(px(width), px(target)));
        }

        let chip = |label: &'static str, target_mode: QuickSearchMode, cx: &mut Context<Self>| {
            let active = mode == target_mode;
            div()
                .id(SharedString::from(format!("qs-chip-{label}")))
                .px(px(10.))
                .py(px(2.))
                .rounded(px(5.))
                .text_size(px(11.))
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
                    if this.mode != target_mode {
                        this.mode = target_mode;
                        this.recompute(cx);
                    }
                    this.focus_input(window, cx);
                    cx.notify();
                }))
        };

        let mut list = div()
            .id("qs-list")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll();
        for (row_index, row) in rows.iter().enumerate() {
            let active = row_index == index;
            list = list.child(
                div()
                    .id(SharedString::from(format!("qs-row-{row_index}")))
                    .h(px(ROW_H))
                    .flex_none()
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(4.))
                    .when(active, |style| style.bg(theme::row_selected()))
                    .hover(|style| style.bg(theme::surface_hover()))
                    .child(
                        div()
                            .w(px(20.))
                            .h(px(20.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(crate::icon::render(
                                &SharedString::from(row.badge.clone()),
                                16.0,
                                theme::text_secondary(),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(theme::text_primary())
                                    .child(row.title.clone()),
                            )
                            .when(!row.hint.is_empty(), |col| {
                                col.child(
                                    div()
                                        .truncate()
                                        .text_size(px(10.))
                                        .text_color(theme::ui_text_tertiary())
                                        .child(row.hint.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme::ui_text_tertiary())
                            .child(format!("{}", row_index + 1)),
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
            .gap(px(GAP))
            .p(px(PAD))
            .bg(theme::surface_elevated())
            .border_1()
            .border_color(theme::border())
            .rounded(px(10.))
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, _window, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => close(cx),
                        "enter" | "return" => this.activate(cx),
                        "up" => this.move_by(-1, cx),
                        "down" => this.move_by(1, cx),
                        "tab" => this.switch_mode(cx),
                        _ => {}
                    }
                }),
            )
            // 顶上这一条：按住能拖窗口（和系统标题栏一个手感）
            .child(
                div()
                    .id("qs-header")
                    .h(px(HEADER_H))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _: &gpui::MouseDownEvent, window, _cx| {
                            window.start_window_move();
                        }),
                    )
                    .child(chip("菜单项", QuickSearchMode::Menu, cx))
                    .child(chip("本地文件", QuickSearchMode::Files, cx))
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
                    .h(px(INPUT_H))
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .child(self.input.clone()),
                    ),
            )
            .when(!rows.is_empty(), |card| card.child(list))
    }
}
