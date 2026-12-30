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
/// 滚动条宽度（含右边留白）
const BAR_W: f32 = 5.0;
/// 极简搜索框根元素圆角（也是窗口区域裁剪半径）
const WINDOW_RADIUS: f32 = 10.0;

/// 收起时的高度：只有顶部按钮条 + 输入框。
fn collapsed_height() -> f32 {
    PAD * 2.0 + HEADER_H + GAP + INPUT_H
}

fn window_width() -> f32 {
    // 下限放到 200：以前是 320，用户填 200 会被悄悄拉回 320，
    // 看着就是「改了宽度没生效、重开又变回 320」
    settings::read(|settings| settings.quick_search.width).clamp(200.0, 1600.0)
}

fn max_list_height() -> f32 {
    settings::read(|settings| settings.quick_search.max_height).clamp(60.0, 1000.0)
}

/// 打开（已经开着就聚焦并回到输入框）。
pub fn toggle(cx: &mut App) {
    if let Some(handle) = HOST.with(|slot| *slot.borrow()) {
        if handle
            .update(cx, |view: &mut QuickSearch, window, cx| {
                // 已经开着的时候也按**现在的设置**重新摆一次尺寸：
                // 以前这里只聚焦，改了「宽度 / 列表最大高度」得先关掉再开才生效
                // （用户报的「改了宽度没变化」）
                view.apply_settings_size(window, cx);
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

impl QuickSearch {
    /// 按当前设置把窗口宽度 / 列表高度重新摆一遍（不重开窗口）。
    fn apply_settings_size(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        let width = window_width();
        let height = if self.list_len() > 0 {
            collapsed_height() + max_list_height()
        } else {
            collapsed_height()
        };
        crate::runlog::note(&format!(
            "[qs] 按设置重排 width={width} height={height} 视口={:?}",
            window.viewport_size()
        ));
        window.resize(size(px(width), px(height)));
        cx.notify();
    }

    fn list_len(&self) -> usize {
        self.rows.len()
    }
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
    crate::runlog::note(&format!(
        "[qs] 打开 width={width} 列表高上限={} 收起高={}",
        max_list_height(),
        collapsed_height()
    ));
    let remembered = settings::read(|settings| {
        if settings.quick_search.remember_position {
            settings.quick_search.pos
        } else {
            None
        }
    });
    let (x, y) = match remembered {
        Some((x, y)) => (x, y),
        None => {
            let left = f32::from(screen.origin.x) + (f32::from(screen.size.width) - width) / 2.0;
            (
                left.max(f32::from(screen.origin.x) + 8.0),
                f32::from(screen.origin.y) + f32::from(screen.size.height) * 0.16,
            )
        }
    };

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
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        |window, cx| cx.new(|cx| QuickSearch::new(window, cx)),
    );
    let Ok(handle) = opened else {
        return;
    };
    HOST.with(|slot| *slot.borrow_mut() = Some(handle));
    let mut opened_hwnd = 0;
    let _ = handle.update(cx, |view, window, cx| {
        if let Some(hwnd) = crate::win32::hwnd_of(window) {
            opened_hwnd = hwnd;
            let scale = window.scale_factor().max(0.01);
            crate::win32::set_rounded_corners_with(hwnd, scale, WINDOW_RADIUS);
            // 固定尺寸：去掉可调整大小的边框，鼠标贴边不会出现双箭头
            crate::win32::disable_resize(hwnd);
            // **把真实窗口尺寸按设置摆好**：`open_window` 的 bounds 只是「期望值」，
            // GPUI 建窗走的是 `CW_USEDEFAULT` —— 实际窗口常常是整块屏幕那么大
            // （用户看到的「不管填什么都是 1440 宽」就是这个）。
            // 同步改客户区，再让 GPUI 自己的 bounds 跟上，两边就一致了。
            crate::win32::fit_client_size(hwnd, width, collapsed_height(), scale);
            window.resize(size(px(width), px(collapsed_height())));
            crate::runlog::note(&format!(
                "[qs] 建窗后校正 width={width} height={} scale={scale}",
                collapsed_height()
            ));
            crate::win32::show_window(hwnd);
        }
        view.focus_input(window, cx);
        window.activate_window();
    });
    // 悬停提示的兜底：GPUI 在「鼠标直接移出窗口」时不保证发 hover(false)，
    // 提示卡就会一直挂着（用户报的「移开长时间不关」）。这里定时看一眼：
    // 光标既不在搜索窗、也不在提示卡上，就把提示收掉。
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(80))
                .await;
            let state = cx
                .update(|app| {
                    let handle = HOST.with(|slot| *slot.borrow())?;
                    let hwnd = handle
                        .update(app, |_view, window, _cx| crate::win32::hwnd_of(window))
                        .ok()
                        .flatten()
                        .unwrap_or(0);
                    Some(hwnd)
                });
            let Some(hwnd) = state else {
                return;
            };
            if hwnd == 0 || !crate::win32::window_alive(hwnd) {
                return;
            }
            if crate::shell_menu::is_busy() {
                continue;
            }
            if crate::hint::cursor_over() || crate::tooltip::cursor_over() {
                continue;
            }
            // 光标还在窗口里、但在「行区域」以上（顶部按钮条 / 输入框）→ 也算走开
            let over_rows = {
                let (cx_, cy_) = crate::win32::cursor_position();
                match crate::win32::window_rect_exact(hwnd) {
                    Some((left, top, _, _)) => {
                        let scale = 1.0_f32;
                        let rows_top = top + ((PAD + HEADER_H + GAP + INPUT_H + GAP) * scale) as i32;
                        cx_ >= left && cy_ >= rows_top
                    }
                    None => false,
                }
            };
            if over_rows && crate::win32::cursor_over_hwnd(hwnd) {
                // 光标在列表里：不动
                continue;
            }
            let _ = cx.update(|_app| {
                crate::hint::hide();
                crate::tooltip::hide_now();
            });
        }
    })
    .detach();

    // 点外面就关：和右键小窗一个套路（独立线程 + 鼠标计数，全程不碰 App）
    if opened_hwnd != 0 {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let mut clicks = crate::win32::click_tick();
            let mut busy_wait = 0u32;
            loop {
                // 点外面立刻关（16ms 一轮）；系统右键菜单开着时放慢到 80ms 再问
                std::thread::sleep(std::time::Duration::from_millis(if busy_wait > 0 {
                    80
                } else {
                    16
                }));
                if !crate::win32::window_alive(opened_hwnd) {
                    return;
                }
                // 系统右键菜单开着：这时点菜单算「点到窗口外面」，不能关搜索框
                if crate::shell_menu::is_busy() {
                    clicks = crate::win32::click_tick();
                    busy_wait = 1;
                    continue;
                }
                busy_wait = 0;
                let now = crate::win32::click_tick();
                if now != clicks {
                    if !crate::win32::cursor_over_hwnd(opened_hwnd) {
                        crate::win32::post_close(opened_hwnd);
                        return;
                    }
                    clicks = now;
                }
            }
        });
    }
}

/// 调试 / 外部调用：切换范围。
pub fn set_mode(cx: &mut App, mode: QuickSearchMode) {
    let Some(handle) = HOST.with(|slot| *slot.borrow()) else {
        return;
    };
    let _ = handle.update(cx, |view, _window, cx| {
        if view.mode != mode {
            view.mode = mode;
            view.recompute(cx);
            cx.notify();
        }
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
    if std::env::var_os("GPUI_MENU_DEBUG_QS_ACT").is_some() {
        eprintln!("[qs] close 被调用");
    }
    // 记住这次的输入（设置里打开才有意义）
    if settings::read(|settings| settings.quick_search.remember_query) {
        let text = HOST.with(|slot| {
            let handle = (*slot.borrow())?;
            handle
                .update(cx, |view: &mut QuickSearch, _window, cx| view.query(cx))
                .ok()
        });
        if let Some(text) = text {
            settings::update(cx, |settings| {
                settings.quick_search.last_query = text;
            });
        }
    }
    let handle = HOST.with(|slot| slot.borrow_mut().take());
    if let Some(handle) = handle {
        let hwnd = handle
            .update(cx, |_view, window, _cx| crate::win32::hwnd_of(window).unwrap_or(0))
            .unwrap_or(0);
        let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        // 不管 remove_window 报不报成功，都补一条 WM_CLOSE：
        // 在事件回调里 remove_window 有时只是排了个队，窗口会留在屏幕上
        if hwnd != 0 && crate::win32::window_alive(hwnd) {
            crate::win32::post_close(hwnd);
        }
    }
}

/// 搜索框里「菜单项」的右键菜单：只有三条，和主菜单那套完全独立。
fn search_menu_entries(id: &str) -> Vec<crate::menu::MenuEntry> {
    use crate::settings::ctx_entry;
    let favorite = settings::read(|settings| settings.is_favorite(id));
    vec![
        ctx_entry(
            format!("__ctx:fav:{id}"),
            if favorite {
                crate::i18n::t("取消收藏").to_string()
            } else {
                crate::i18n::t("加入收藏").to_string()
            },
            if favorite { "★" } else { "☆" },
        ),
        ctx_entry(
            format!("__ctx:edit:{id}"),
            crate::i18n::t("编辑菜单项").to_string(),
            "✎",
        ),
        ctx_entry(
            format!("__ctx:copy:{id}"),
            crate::i18n::t("复制名称").to_string(),
            "⧉",
        ),
        ctx_entry(
            format!("__ctx:delete:{id}"),
            crate::i18n::t("删除这一项").to_string(),
            "✕",
        ),
    ]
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
    /// 真图标的来源路径（菜单项的程序 / 文件本身）
    icon_path: Option<String>,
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
    /// 列表滚动位置（自己画滚动条用）
    scroll: gpui::ScrollHandle,
    /// 正在拖滚动条：`(按下时的鼠标 y, 按下时的偏移)`
    dragging: Option<(f32, f32)>,
    /// 正在拖窗口：`(按下时光标物理坐标 x, y, 窗口左上角 x, y, hwnd)`
    moving: Option<(i32, i32, i32, i32, isize)>,
    /// 正在显示「搜索记录」下拉列表
    show_history: bool,
    /// 输入序号：Everything 搜索有防抖，只有最后一次的结局才落地
    epoch: u64,
    /// 输入框内容变了 → 下一帧把输入法候选窗重新钉一下
    ime_dirty: bool,
    /// 焦点在结果列表上（↓ 进去 / ↑ 或 Esc 回到输入框）。
    /// 回车只在**这里为真**时才执行 —— 中文输入法上屏按的回车不能算执行。
    list_focus: bool,
    /// 已按哪个视口尺寸/缩放裁剪过 Win10 圆角区域
    applied_round: Option<(u32, u32, u32)>,
    _observe: Option<gpui::Subscription>,
}

impl QuickSearch {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mode = settings::read(|settings| settings.quick_search.mode);
        let placeholder = match mode {
            QuickSearchMode::Menu => "搜索菜单项…",
            QuickSearchMode::Files => "搜索本地文件",
            QuickSearchMode::Favorites => "搜索收藏…",
            QuickSearchMode::Recent => "搜索最近运行…",
        };
        let initial = settings::read(|settings| {
            if settings.quick_search.remember_query {
                settings.quick_search.last_query.clone()
            } else {
                String::new()
            }
        });
        let input = cx.new(|cx| TextInput::new(initial, placeholder, 15.0, cx));
        let observe = cx.observe(&input, |this, _input, cx| {
            this.ime_dirty = true;
            this.recompute(cx);
            cx.notify();
        });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let mut this = Self {
            input,
            mode,
            rows: Rc::new(Vec::new()),
            index: 0,
            // 哨兵：空串是合法查询，用空串当「没算过」会让第一次什么都不显示
            last_query: String::from("\u{0}"),
            last_mode: mode,
            scroll: gpui::ScrollHandle::new(),
            dragging: None,
            moving: None,
            show_history: false,
            epoch: 0,
            ime_dirty: true,
            list_focus: false,
            applied_round: None,
            _observe: Some(observe),
        };
        this.recompute(cx);
        this
    }

    fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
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

        let (limit, show_all) = settings::read(|settings| {
            (
                settings.quick_search.limit.clamp(5, 2000),
                settings.quick_search.show_all_when_empty,
            )
        });
        // 没输入：默认不列（窗口收成一条输入框）；这三个「清单型」的栏可以全列
        if query.trim().is_empty() {
            let list_all = show_all && self.mode != QuickSearchMode::Files;
            if !list_all {
                self.rows = Rc::new(Vec::new());
                return;
            }
        }
        // 「Everything」这一栏：**防抖**。它的查询是同步阻塞的（DLL 调用），
        // 每敲一个字都查一次，打字就会一顿一顿的。150ms 内没有新输入才真的查。
        if self.mode == QuickSearchMode::Files {
            self.epoch += 1;
            let epoch = self.epoch;
            let debounce = query.trim().to_string();
            // 太短不查：一个字就全盘搜，既慢又没意义
            if debounce.chars().count() < 2 {
                self.rows = Rc::new(Vec::new());
                return;
            }
            let delay = settings::read(|settings| settings.quick_search.search_delay_ms).clamp(30, 2000);
            cx.spawn(async move |_this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(delay as u64))
                    .await;
                let _ = cx.update(|app| {
                    if let Some(handle) = HOST.with(|slot| *slot.borrow()) {
                        let _ = handle.update(app, |view: &mut QuickSearch, _window, cx| {
                            if view.epoch != epoch {
                                return; // 又敲了新的，这次作废
                            }
                            let rows = search_files(&debounce, limit);
                            view.rows = Rc::new(rows);
                            cx.notify();
                        });
                    }
                });
            })
            .detach();
            return;
        }
        let rows = match self.mode {
            QuickSearchMode::Menu => search_menu(&query, limit),
            QuickSearchMode::Files => Vec::new(),
            QuickSearchMode::Favorites => search_menu_subset(&query, limit, Subset::Favorites),
            QuickSearchMode::Recent => {
                let limit = settings::read(|settings| settings.quick_search.recent_limit).clamp(1, 100);
                search_menu_subset(&query, limit, Subset::Recent)
            }
        };
        self.rows = Rc::new(rows);
    }

    fn switch_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.mode {
            QuickSearchMode::Menu => QuickSearchMode::Files,
            QuickSearchMode::Files => QuickSearchMode::Favorites,
            QuickSearchMode::Favorites => QuickSearchMode::Recent,
            QuickSearchMode::Recent => QuickSearchMode::Menu,
        };
        self.mode = next;
        // 换了范围自然要重算（把 last_mode 拨到别的值，让 recompute 真的跑）
        self.last_mode = match next {
            QuickSearchMode::Menu => QuickSearchMode::Files,
            QuickSearchMode::Files => QuickSearchMode::Favorites,
            QuickSearchMode::Favorites => QuickSearchMode::Recent,
            QuickSearchMode::Recent => QuickSearchMode::Menu,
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
        if std::env::var_os("GPUI_MENU_DEBUG_QS_ACT").is_some() {
            eprintln!("[qs] activate {} path={:?}", row.title, row.path);
        }
        // 记一条搜索记录（只记真的执行了的那次输入）
        let query = self.query(cx);
        remember_history(cx, &query);
        let close_after = settings::read(|settings| settings.quick_search.close_after_run);
        if !row.path.is_empty() {
            let quoted = settings::MenuSettings::quote_path(&row.path);
            let _ = crate::win32::launch_as(&quoted, false, None, "normal");
            if close_after {
                cx.defer(|cx| close(cx));
            }
            return;
        }
        if row.id.is_empty() {
            return;
        }
        let id = row.id.clone();
        // 子菜单：不执行动作，直接把那一支摊开（不显示父项）
        let is_submenu = settings::read(|settings| {
            settings
                .find_path(&id)
                .and_then(|path| settings.node(&path))
                .map(|item| item.kind == settings::ItemKind::Submenu)
                .unwrap_or(false)
        });
        if is_submenu {
            cx.defer(|cx| close(cx));
            crate::popup::open_submenu(cx, &id);
            return;
        }
        if let Some((label, actions)) = settings::item_actions(&id) {
            if close_after {
                cx.defer(|cx| close(cx));
            }
            crate::popup::finish(SharedString::from(id), SharedString::from(label), actions, cx);
        }
    }

    /// 这个窗口现在该有多高：没结果就一小条，有结果按行数长，最多 `max_height`。
    fn target_height(&self) -> f32 {
        // 搜索记录浮层：它贴在输入框下面，窗口得跟着长高，不然会被裁掉
        // 浮层要放得下，但只在「结果列表不够高」时才把窗口撑高：
        // 结果本来就长的时候窗口不该因为开个下拉就变（用户报的「搜索框会拉长」）
        let history_need = if self.show_history {
            let count = settings::read(|settings| settings.quick_search.history.len().clamp(1, 8)) as f32;
            count * 26.0 + 12.0
        } else {
            0.0
        };
        let row_h = if self.mode == QuickSearchMode::Files { 40.0 } else { 30.0 };
        let rows_h = self.rows.len() as f32 * row_h;
        let history_h = (history_need - rows_h).max(0.0);
        if self.rows.is_empty() {
            return collapsed_height() + history_h;
        }
        let content = self.rows.len() as f32 * ROW_H + 4.0;
        collapsed_height() + GAP + content.min(max_list_height()) + history_h
    }
}


/// 顶部按钮的顺序：设置里排过就按设置的来，没排就用默认。
pub fn chip_order() -> Vec<QuickSearchMode> {
    let custom = settings::read(|settings| settings.quick_search.chips.clone());
    if custom.len() == 4 {
        return custom;
    }
    vec![
        QuickSearchMode::Menu,
        QuickSearchMode::Files,
        QuickSearchMode::Favorites,
        QuickSearchMode::Recent,
    ]
}

/// 记一条搜索记录（去重、限量）。
fn remember_history(cx: &mut App, query: &str) {
    let query = query.trim().to_string();
    if query.is_empty() {
        return;
    }
    settings::update(cx, |settings| {
        let quick = &mut settings.quick_search;
        if !quick.history_enabled {
            return;
        }
        quick.history.retain(|item| item != &query);
        quick.history.insert(0, query.clone());
        let limit = quick.history_limit.clamp(1, 200);
        quick.history.truncate(limit);
    });
}

/// 收藏 / 最近运行：只在这两份 id 名单里找。
#[derive(Clone, Copy)]
enum Subset {
    Favorites,
    Recent,
}

/// 调试：收藏页能列出几行。
pub fn debug_favorite_rows() -> usize {
    search_menu_subset("", 50, Subset::Favorites).len()
}

fn search_menu_subset(query: &str, limit: usize, subset: Subset) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let ids: Vec<String> = settings::read(|settings| match subset {
        Subset::Favorites => settings.favorites.clone(),
        Subset::Recent => settings
            .recent_items
            .iter()
            .map(|track| track.id.clone())
            .collect(),
    });
    let mut rows = Vec::new();
    settings::read(|settings| {
        for id in ids {
            if rows.len() >= limit {
                break;
            }
            // 收藏里存的是 `配置名::项id`（也可能来自别的配置的文件），
            // 不能只用 `find_path` —— 那样一进「收藏」页就是空的
            let owned;
            let item = match subset {
                Subset::Favorites => {
                    let Some(found) = crate::settings::favorite_item_in(settings, &id) else {
                        continue;
                    };
                    owned = found;
                    &owned
                }
                _ => {
                    let Some(path) = settings.find_path(&id) else {
                        continue;
                    };
                    let Some(found) = settings.node(&path) else {
                        continue;
                    };
                    found
                }
            };
            if !item.enabled {
                continue;
            }
            if !query.is_empty() && !item.label.to_lowercase().contains(&query) {
                continue;
            }
            rows.push(Row {
                title: item.label.clone(),
                hint: if item_hint(item).is_empty() {
                    crate::i18n::t("收藏").to_string()
                } else {
                    item_hint(item)
                },
                badge: if item.badge.trim().is_empty() {
                    "▸".to_string()
                } else {
                    item.badge.clone()
                },
                icon_path: item.program_path(),
                id: item.id.clone(),
                path: String::new(),
            });
        }
    });
    rows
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
                    let is_submenu = item.kind == settings::ItemKind::Submenu;
                    let mut hint = item_hint(item);
                    if is_submenu {
                        hint = if hint.is_empty() {
                            crate::i18n::t("子菜单").to_string()
                        } else {
                            format!("{} · {}", crate::i18n::t("子菜单"), hint)
                        };
                    }
                    rows.push(Row {
                        title: item.label.clone(),
                        hint,
                        // 没配图标位：子菜单给个「文件夹」样的图标，普通项给箭头 ——
                        // 一眼能分清哪些点了会摊开、哪些会直接执行
                        badge: if item.badge.trim().is_empty() {
                            if is_submenu {
                                "🗂".to_string()
                            } else {
                                "▸".to_string()
                            }
                        } else {
                            item.badge.clone()
                        },
                        icon_path: item
                            .program_path()
                            .or_else(|| item.badge.trim().starts_with("Icon").then(|| item.badge.clone())),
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
                icon_path: Some(path.clone()),
                title,
                hint: parent,
                id: String::new(),
                path,
            }
        })
        .collect()
}


/// 文件的四行信息：名字 / 完整路径 / 大小 / 修改时间。
fn file_lines(path: &str) -> Vec<crate::hotstring::HintLine> {
    let line = |text: String, dim: bool| crate::hotstring::HintLine {
        text,
        dim,
        id: String::new(),
    };
    let meta = std::fs::metadata(path).ok();
    let name = std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string());
    let mut lines = vec![line(name, false), line(path.to_string(), true)];
    if let Some(meta) = meta {
        lines.push(line(format_size(meta.len()), true));
        if let Ok(modified) = meta.modified() {
            lines.push(line(format_time(modified), true));
        }
    }
    lines
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.1} KB", value / KB)
    } else if value < KB * KB * KB {
        format!("{:.1} MB", value / (KB * KB))
    } else {
        format!("{:.1} GB", value / (KB * KB * KB))
    }
}

fn format_time(time: std::time::SystemTime) -> String {
    let secs = time
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    // 本地时区：按 UTC+8 粗算（够用，不折腾 Win32 的时区 API）
    let local = secs + 8 * 3600;
    let days = local.div_euclid(86_400);
    let rem = local.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, (rem % 3600) / 60)
}

/// 从「1970-01-01 起的天数」反推年月日（Howard Hinnant 的算法）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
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

/// 一行的图标：本地文件用真图标（Windows shell），菜单项用它自己的 badge。
fn row_icon(row: &Row) -> gpui::AnyElement {
    if let Some(path) = row.icon_path.as_deref() {
        if let Some(source) = crate::file_icon::source_for(path) {
            return gpui::img(source)
                .size(px(16.))
                .flex_none()
                .into_any_element();
        }
    }
    crate::icon::render(
        &SharedString::from(row.badge.clone()),
        16.0,
        theme::text_secondary(),
    )
}

impl QuickSearch {
    /// Win10 下窗口区域裁剪不会随窗口缩放，客户区尺寸变了要按当前尺寸重裁一次；
    /// 半径与根元素保持一致，避免右下角露直角白底。
    fn sync_round_region(&mut self, window: &Window) {
        let Some(hwnd) = crate::win32::hwnd_of(window) else {
            return;
        };
        let viewport = window.viewport_size();
        let scale = window.scale_factor().max(0.01);
        let key = (
            f32::from(viewport.width).round().max(0.0) as u32,
            f32::from(viewport.height).round().max(0.0) as u32,
            (scale * 100.0).round() as u32,
        );
        if key.0 == 0 || key.1 == 0 || self.applied_round == Some(key) {
            return;
        }
        crate::win32::refresh_round_region_with(hwnd, scale, WINDOW_RADIUS);
        self.applied_round = Some(key);
    }
}

impl Render for QuickSearch {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_round_region(window);
        let mode = self.mode;
        // 搜索记录是**浮层**，不动下面的结果列表（Everything 那种下拉）
        let history: Vec<String> = if self.show_history {
            settings::read(|settings| settings.quick_search.history.clone())
                .into_iter()
                .take(8)
                .collect()
        } else {
            Vec::new()
        };
        let rows = self.rows.clone();
        let index_highlight = self.index;
        let focus = self.input.read(cx).focus_handle(cx);
        let width = window_width();

        // 输入内容变了：把输入法的组字窗 / 候选窗重新钉到输入框里
        if self.ime_dirty {
            self.ime_dirty = false;
            if let Some(hwnd) = crate::win32::hwnd_of(window) {
                let scale = window.scale_factor().max(0.01);
                // 输入框里文字起点：左边距 + 内边距；纵向取输入框中线
                let x = ((PAD + 8.0) * scale) as i32;
                let y = ((PAD + HEADER_H + GAP + INPUT_H * 0.75) * scale) as i32;
                crate::win32::set_ime_position(hwnd, x, y);
            }
        }

        // 高度 / 宽度按内容走：收起时只有输入框，有结果才展开
        let target = self.target_height();
        let viewport = window.viewport_size();
        // 拖动窗口时不做 resize：一边挪一边改高度会看着「飘」
        // 宽度也要跟着设置走：以前这里用 `viewport.width`（建窗时是整块屏幕的宽度），
        // 于是宽度永远停在 1440 —— 用户看到的就是「不管填什么都是 1440」。
        let want_w = window_width();
        let need_w = (f32::from(viewport.width) - want_w).abs() > 1.0;
        let need_h = (f32::from(viewport.height) - target).abs() > 1.0;
        if self.moving.is_none() && (need_w || need_h) {
            window.resize(size(px(want_w), px(target)));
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

        // 布局：**单列**。菜单项一行（图标 + 名字 + 右侧信息），
        // 本地文件两行（文件名 + 路径）—— 和资源管理器的观感一致。
        let two_line = mode == QuickSearchMode::Files;
        let row_h = if two_line { 40.0 } else { 30.0 };
        let content_h = rows.len() as f32 * row_h;
        let view_h = content_h.min(max_list_height());
        let scrollable = content_h > view_h + 1.0;

        let mut list = div()
            .id("qs-list")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .pr(px(BAR_W))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _window, cx| {
                let Some((start_y, start_offset)) = this.dragging else {
                    return;
                };
                let dy = f32::from(event.position.y) - start_y;
                let row_h = if this.mode == QuickSearchMode::Files { 40.0 } else { 30.0 };
                let content_h = this.rows.len() as f32 * row_h;
                let view_h = content_h.min(max_list_height());
                let track = (view_h - 8.0).max(1.0);
                let ratio = content_h / track;
                let offset = (start_offset - dy * ratio).min(0.0);
                this.scroll.set_offset(gpui::point(px(0.), px(offset)));
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _window, cx| {
                    this.dragging = None;
                    cx.notify();
                }),
            );

        for (index, row) in rows.iter().enumerate() {
            let active = index == index_highlight;
            let row_id = row.id.clone();
            let row_id_for_menu = row.id.clone();
            let row_path = row.path.clone();
            let row_title = row.title.clone();
            let file_path = row.path.clone();
            let mut cell = div()
                .id(SharedString::from(format!("qs-row-{index}")))
                .h(px(row_h))
                .w_full()
                .flex_none()
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(4.))
                .when(active, |style| style.bg(theme::row_selected()))
                .hover(|style| style.bg(theme::surface_hover()))
                .child(row_icon(row));
            if two_line {
                cell = cell.child(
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
                                    .text_size(px(9.5))
                                    .text_color(theme::ui_text_tertiary())
                                    .child(row.hint.clone()),
                            )
                        }),
                );
            } else {
                cell = cell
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
                            .flex_none()
                            .max_w(px(width * 0.5))
                            .truncate()
                            .text_size(px(9.5))
                            .text_color(theme::ui_text_tertiary())
                            .child(row.hint.clone()),
                    );
            }
            list = list.child(
                cell.on_hover(cx.listener(move |_this, over: &bool, _window, cx| {
                    if !*over {
                        // 离开一行时**不收**：提示卡本身就压在下一行上，一收就会和
                        // 「下一行 400ms 后才显示」抢时间，表现成「只有第一条能显示」。
                        // 收的时机只有两种：
                        //   1) 移到别的行 → 新的一次 show 直接把它顶掉
                        //   2) 光标离开整个搜索窗 → 兜底定时器收掉
                        return;
                    }
                    if !file_path.is_empty() {
                        // 文件：四行卡片（名字 / 完整路径 / 大小 / 修改时间）
                        crate::tooltip::hide_now();
                        crate::hint::show_delayed(cx, file_lines(&file_path), 400);
                    } else if !row_id.is_empty() {
                        // 菜单项：套主菜单那套提示；先收掉上一个再排新的，
                        // 否则「上一项的 hide 没及时到」会让后来的不显示
                        crate::hint::hide();
                        crate::tooltip::hide_now();
                        crate::tooltip::schedule(cx, &row_id);
                    }
                }))
                // 右键：套用主菜单的「菜单项右键菜单」（同一份条目、同一个处理器）
                // 右键**抬起**才弹菜单：按下就弹的话，紧跟着的「松开」会被系统当成
                // 「点菜单外面」，菜单一闪就没（实测 TrackPopupMenuEx 直接返回 0）
                .on_mouse_up(
                    MouseButton::Right,
                    cx.listener(move |this, _: &gpui::MouseUpEvent, window, cx| {
                        this.index = index;
                        if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
                            eprintln!("[qs] 右键 row{} path={:?} id={:?}", index, row_path, row_id_for_menu);
                        }
                        if !row_path.is_empty() {
                            // 文件 / 文件夹：系统原生右键菜单（资源管理器那一份）
                            if let Some(hwnd) = crate::win32::hwnd_of(window) {
                                let (x, y) = crate::shell_menu::cursor_point();
                                crate::shell_menu::show(hwnd, row_path.clone(), x, y);
                            }
                            return;
                        }
                        if row_id_for_menu.is_empty() {
                            return;
                        }
                        // 搜索框里的菜单项右键是**另一套**（比主菜单那套精简很多）：
                        // 只有编辑 / 复制名称 / 删除
                        crate::quick_menu::open(search_menu_entries(&row_id_for_menu), cx);
                    }),
                )
                // 单击只选中，双击才执行
                .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.index = index;
                    this.list_focus = true;
                    if event.click_count() >= 2 {
                        this.activate(cx);
                    } else {
                        cx.notify();
                    }
                })),
            );
        }

        // 自己画的滚动条（gpui 不自带）：细条 + 可按住拖
        let mut bar = div().absolute().top(px(0.)).right(px(0.)).w(px(5.)).h_full();
        if scrollable {
            let track = (view_h - 8.0).max(1.0);
            let thumb_h = (track * (view_h / content_h)).max(24.0);
            let offset = -f32::from(self.scroll.offset().y);
            let top = (offset / content_h * track).clamp(0.0, (track - thumb_h).max(0.0));
            bar = bar.child(
                div()
                    .id("qs-bar")
                    .absolute()
                    .top(px(top))
                    .right(px(0.))
                    .w(px(4.))
                    .h(px(thumb_h))
                    .rounded(px(3.))
                    .bg(theme::scrollbar())
                    .occlude()
                    .hover(|style| style.bg(theme::ui_text_tertiary()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                            this.dragging = Some((
                                f32::from(event.position.y),
                                f32::from(this.scroll.offset().y),
                            ));
                            cx.notify();
                        }),
                    ),
            );
        }

        let list_area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .child(list)
            .when(scrollable, |area| area.child(bar));

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .p(px(PAD))
            .bg(theme::surface_elevated())
            .border_1()
            .border_color(theme::border())
            .rounded(px(WINDOW_RADIUS))
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                let Some((sx, sy, wx, wy, hwnd)) = this.moving else {
                    return;
                };
                // 用「光标在窗口里的位置」算位移，避免坐标系不一致
                let (now_x, now_y) = crate::win32::cursor_position();
                let dx = now_x - sx;
                let dy = now_y - sy;
                let _ = event;
                crate::win32::move_window(hwnd, wx + dx, wy + dy);
                let _ = window;
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    let _ = event;
                    if this.moving.take().is_some() {
                        // 拖完把位置记下来（记住位置这个开关打开时才真的用得上）
                        if let Some(hwnd) = crate::win32::hwnd_of(window) {
                            if let Some((left, top, _, _)) = crate::win32::window_rect_exact(hwnd) {
                                let scale = window.scale_factor().max(0.01);
                                let x = left as f32 / scale;
                                let y = top as f32 / scale;
                                settings::update(cx, |settings| {
                                    settings.quick_search.pos = Some((x, y));
                                });
                            }
                        }
                        cx.notify();
                    }
                }),
            )
            // 点窗口里任何地方（按钮、行、空白）都先把搜索记录收起来
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseDownEvent, _window, cx| {
                    if this.show_history {
                        this.show_history = false;
                        cx.notify();
                    }
                }),
            )
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, _window, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            if this.list_focus {
                                this.list_focus = false;
                                cx.notify();
                            } else {
                                close(cx);
                            }
                        }
                        "enter" | "return" => {
                            // 输入法正在组字：这个回车是「把候选字打上屏」，不是执行
                            if crate::win32::ime_composing() {
                                return;
                            }
                            if this.list_focus {
                                this.activate(cx);
                            }
                        }
                        "up" => {
                            if this.index == 0 {
                                this.list_focus = false;
                            } else {
                                this.list_focus = true;
                                this.move_by(-1, cx);
                            }
                            cx.notify();
                        }
                        "down" => {
                            if !this.rows.is_empty() {
                                this.list_focus = true;
                                this.move_by(1, cx);
                            }
                        }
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
                        cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                            // `start_window_move()` 对这个无边框 PopUp 不起作用（实测拖不动），
                            // 自己算：记下光标和窗口左上角，移动时按位移搬窗口
                            let Some(hwnd) = crate::win32::hwnd_of(window) else {
                                return;
                            };
                            let (cx_, cy_) = crate::win32::cursor_position();
                            let Some((wx, wy, _, _)) = crate::win32::window_rect_exact(hwnd) else {
                                return;
                            };
                            this.moving = Some((cx_, cy_, wx, wy, hwnd));
                            cx.notify();
                        }),
                    )
                    .children(
                        chip_order()
                            .into_iter()
                            .map(|m| {
                                let label = match m {
                                    QuickSearchMode::Menu => "菜单项",
                                    QuickSearchMode::Files => "Everything",
                                    QuickSearchMode::Favorites => "收藏",
                                    QuickSearchMode::Recent => "最近",
                                };
                                chip(label, m, cx)
                            })
                            .collect::<Vec<_>>(),
                    )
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
                            window.focus(&focus, cx);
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
                    )
                    .when(
                        settings::read(|settings| settings.quick_search.history_enabled),
                        |row| {
                            row.child(
                                div()
                                    .id("qs-history")
                                    .w(px(18.))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .text_color(if self.show_history {
                                        theme::text_primary()
                                    } else {
                                        theme::ui_text_tertiary()
                                    })
                                    .child("▾")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.show_history = !this.show_history;
                                            this.focus_input(window, cx);
                                        },
                                    )),
                            )
                        },
                    ),
            )
            .when(!rows.is_empty(), |card| card.child(list_area))
            .when(self.show_history, |card| {
                let mut panel = div()
                    .id("qs-history-panel")
                    .absolute()
                    .left(px(PAD))
                    .right(px(PAD))
                    .top(px(PAD + HEADER_H + GAP + INPUT_H + 2.0))
                    .flex()
                    .flex_col()
                    .p(px(4.))
                    .rounded(px(6.))
                    .bg(theme::surface_elevated())
                    .border_1()
                    .border_color(theme::border_strong());
                if history.is_empty() {
                    panel = panel.child(
                        div()
                            .h(px(26.))
                            .px(px(6.))
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .text_color(theme::ui_text_tertiary())
                            .child(crate::i18n::t("还没有搜索记录（执行过一次就会有）")),
                    );
                }
                for entry in history {
                    let text = entry.clone();
                    panel = panel.child(
                        div()
                            .id(SharedString::from(format!("qs-hist-{text}")))
                            .h(px(26.))
                            .px(px(6.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .text_size(px(12.))
                            .text_color(theme::text_primary())
                            .hover(|style| style.bg(theme::surface_hover()))
                            .child(text.clone())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &gpui::MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.show_history = false;
                                let input = this.input.clone();
                                let text = text.clone();
                                input.update(cx, |input, cx| input.set_text(&text, cx));
                                this.last_query = String::from("\u{0}");
                                this.recompute(cx);
                                this.focus_input(window, cx);
                            })),
                    );
                }
                card.child(panel)
            })
    }
}
