//! 菜单项的鼠标悬停提示。
//!
//! 鼠标在某一项上停够 `tooltip.delay_ms` 之后，在光标右下角弹一张小卡片。
//! 卡片上写什么由**模板**决定（见 `tip_template`），宽多少也归设置管。
//!
//! ## 为什么是一个独立窗口
//!
//! 提示要出现在菜单卡片**外面**（菜单列只有 200~360px 宽，写不下动作参数），
//! 而 GPUI 的绘制会被窗口边界裁掉，所以只能单开一个窗口。
//!
//! 这个窗口**一启动就建好藏起来**（和菜单窗口池一样）：`open_window` 一次
//! 要 300 多毫秒，那时候再建，提示就永远比鼠标慢半拍。
//!
//! ## 不能抢焦点
//!
//! 菜单靠「前台窗口还是不是自己」判断要不要收起（`popup.rs` 的 watchdog）。
//! 所以提示窗口一律用 `SWP_NOACTIVATE` 显示 —— 焦点始终留在菜单那一列上。
//!
//! ## 「悬停半天不出来」是怎么修的
//!
//! 以前用一个全局 `TICKET` 计数器防抖：每次悬停 `+1`，延迟醒来发现号变了就不弹。
//! 问题是「离开 A 行 → 进入 B 行」这两个事件**先后顺序不保证**：
//! 如果 B 的 enter 先到（排上号），A 的 leave 后到（又 `+1`），
//! B 那次等待就被自己前面那一行的 leave 作废了 —— 表现就是「有时弹、有时不弹」。
//!
//! 现在改成记「**待弹的是哪一项**」：只有同一项的 leave 才撤掉它自己的等待，
//! 别的行的 leave 一律不影响。另外给行加了 `on_mouse_move` 兜底：
//! 万一 enter 事件本身漏了（比如菜单刚好在光标底下弹出来），下一次鼠标移动会补上。

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    div, px, AnyWindowHandle, App, AppContext, Bounds, Context, IntoElement, Render, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};

use crate::settings;
use crate::theme;
use crate::tip_template::{self, TipAlign, TipContext, TipLine};
use crate::win32;

/// 内边距
const PAD: f32 = 9.0;
/// 标题行高
const TITLE_H: f32 = 21.0;
/// 正文字号 / 行高
const TEXT_SIZE: f32 = 11.5;
const LINE_H: f32 = 19.0;
/// 行与行之间的空隙
const LINE_GAP: f32 = 2.0;
/// 光标右下角的偏移
const OFFSET: (f32, f32) = (16.0, 20.0);
/// 卡片最窄多少（再窄就不好看了）
const MIN_W: f32 = 120.0;

thread_local! {
    /// 每行量出来的高度（渲染时按它给行高；长了会折行，所以不能写死）
    static HEIGHTS: std::cell::RefCell<Vec<f32>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// 提示卡上现在要显示的几行（渲染时从这儿取）。
    static LINES: std::cell::RefCell<Vec<TipLine>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 提示卡的根视图。内容全在 thread-local `LINES` 里 —— 只有一个提示窗口，
/// 没必要为它维护一个 Entity + 订阅，`window.refresh()` 一刷就重新读一遍。
struct Tooltip;

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // 卡片尺寸直接用「量出来的那个数」，**不用** `size_full()`。
        //
        // 原因：窗口是用 `SetWindowPos` 改的（不能用 `window.resize()`，见 `show()`），
        // 改完这一帧 gpui 手里还是旧 bounds —— 按 `size_full()` 排版就会拿一个
        // 一千多像素宽的旧尺寸去排，文本不折行、整张卡片被窗口裁掉。
        // 写死宽高之后，排版和窗口大小脱钩，第一帧就是对的。
        let (card_w, card_h) = HOST.with(|host| {
            let host = host.borrow();
            host.size
        });
        let mut card = div()
            .w(px(card_w))
            .h(px(card_h))
            .flex()
            .flex_col()
            .gap(px(LINE_GAP))
            .px(px(PAD))
            .py(px(PAD))
            .rounded(px(7.))
            .bg(theme::surface_elevated())
            .border_1()
            .border_color(theme::border_strong())
            .font_family(theme::font_family())
            .text_color(theme::text_primary())
            .overflow_hidden();

        let lines = LINES.with(|lines| lines.borrow().clone());
        let heights = HEIGHTS.with(|heights| heights.borrow().clone());
        for (index, line) in lines.iter().enumerate() {
            let title = line.title;
            // 行高来自测量（内容超过最大卡片宽度时会折行，行高就不是固定值了）
            let row_h = heights
                .get(index)
                .copied()
                .unwrap_or(if title { TITLE_H } else { LINE_H });
            // 对齐用 flex 的 justify 做（不是补空格）：比例字体里补空格对不齐
            let mut row = div()
                .w_full()
                .min_w_0()
                .h(px(row_h))
                .flex()
                .items_center()
                .flex_none()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(if title { 12.5 } else { TEXT_SIZE }))
                        .when(title, |style| style.font_weight(gpui::FontWeight::SEMIBOLD))
                        .text_color(if title {
                            theme::text_primary()
                        } else {
                            theme::text_secondary()
                        })
                        .child(line.text.clone()),
                );
            row = match line.align {
                TipAlign::Left | TipAlign::Custom => row.justify_start(),
                TipAlign::Center => row.justify_center(),
                TipAlign::Right => row.justify_end(),
            };
            card = card.child(row);
        }
        card
    }
}

struct Host {
    handle: Option<AnyWindowHandle>,
    hwnd: Option<isize>,
    visible: bool,
    /// 现在显示的是哪一项（同一个 id 不重复摆）
    shown_id: Option<String>,
    size: (f32, f32),
    scale: f32,
    building: bool,
}

thread_local! {
    static HOST: Rc<std::cell::RefCell<Host>> = Rc::new(std::cell::RefCell::new(Host {
        handle: None,
        hwnd: None,
        visible: false,
        shown_id: None,
        size: (288.0, 60.0),
        scale: 1.0,
        building: false,
    }));
}

// 等着弹的那一项（`id` + 这一次等待的号）。
thread_local! {
    static PENDING: std::cell::RefCell<Option<(String, u64)>> =
        const { std::cell::RefCell::new(None) };
}

/// 每次悬停换一个号；延迟醒来时号变了就说明这一项已经被换掉了。
static TICKET: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// 「光标还在不在菜单上」的轮询跑着没有（只有一个，别每个提示起一个）
    static WATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 启动时把提示窗口建好藏起来（跟着窗口池后面跑，不抢启动时间）。
pub fn install(cx: &mut App) {
    if !cfg!(windows) {
        return;
    }
    let scale = crate::cursor::scale_factor(cx);
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(400))
            .await;
        let _ = cx.update(move |app| ensure_window(app, scale));
    })
    .detach();
}

fn ensure_window(cx: &mut App, scale: f32) -> bool {
    if HOST.with(|host| host.borrow().handle.is_some()) {
        return true;
    }
    if HOST.with(|host| host.borrow().building) {
        return false;
    }
    HOST.with(|host| host.borrow_mut().building = true);

    let width = tip_width();
    let bounds = Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(width), px(60.)));
    let before = win32::zed_window_handles();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            window_decorations: Some(WindowDecorations::Client),
            kind: WindowKind::PopUp,
            focus: false,
            // 一开始就藏起来：还没内容的时候闪一下比不弹更难看
            show: false,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        |_window, cx| cx.new(|_cx| Tooltip),
    );
    HOST.with(|host| host.borrow_mut().building = false);
    let Ok(handle) = opened else {
        return false;
    };
    let hwnd = win32::zed_window_handles()
        .into_iter()
        .find(|candidate| !before.contains(candidate));
    if let Some(hwnd) = hwnd {
        win32::set_rounded_corners_with(hwnd, scale, 7.0);
        // 先把窗口收成提示卡真正的大小：GPUI 建窗用的是 `CW_USEDEFAULT`，
        // 真实窗口是整块屏幕那么大（1424×744 的交换链光缓冲就 8 MB），
        // 常驻着白占内存。提示卡弹出前本来就要 resize，收小没有任何代价。
        win32::resize_window(hwnd, width, 60.0, scale);
        win32::refresh_round_region_with(hwnd, scale, 7.0);
        win32::hide_window(hwnd);
        // 和菜单窗口池一样：alpha=0 时先画一帧，把 GPUI 的渲染器点着，
        // 这样第一次悬停不用等那两三百毫秒（反正全透明，看不见）。
        win32::set_window_opacity(hwnd, 0.0);
        win32::show_window(hwnd);
        let _ = handle.update(cx, |_, window, _| window.refresh());
        win32::hide_window(hwnd);
        // 预热完恢复 1.0（调试钩子：`GPUI_MENU_DEBUG_TIP_STUCK=1` 故意留在 0，用来验证 show() 的兜底）
        let restore = if std::env::var_os("GPUI_MENU_DEBUG_TIP_STUCK").is_some() {
            0.0
        } else {
            1.0
        };
        win32::set_window_opacity(hwnd, restore);
    }
    HOST.with(|host| {
        let mut host = host.borrow_mut();
        host.handle = Some(handle.into());
        host.hwnd = hwnd;
        host.scale = scale;
        host.size = (width, 60.0);
    });
    true
}

/// 提示卡的宽度（设置里可以填）。
fn tip_width() -> f32 {
    let (min, max) = settings::TooltipSettings::limits_width();
    let value = settings::read(|settings| settings.tooltip.width);
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        min.max(400.0)
    }
}

/// 鼠标停到某一项上：`delay` 毫秒后弹提示。
///
/// 同一项重复调用是**幂等**的（不会把已经开始的等待重新计时）。
/// 菜单开着期间按过键 → 提示先压住，等下次鼠标移动再放出来。
///
/// 用户的要求就这一条：**菜单存在时按任意键，把提示关掉；鼠标再动就恢复**。
/// 比之前那套「检测菜单是否开着 + 最近有没有移动」简单得多，也不会误伤。
static SUPPRESSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 按下那颗键时指针在屏幕上的位置。只有指针**离开这个点**才算「鼠标真的动了」。
///
/// 光比"每个列窗口上次记的位置"不够：关掉子菜单时指针物理上没动，
/// 但它落到了父列的另一行，GPUI 会给父列发一次 mouse_move（坐标对父列来说是新的），
/// 于是被判成"动了" → 自动选中并展开（用户实测就是这个）。
static KEY_POS: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static KEY_POS_Y: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// 启动时先压住悬停提示：指针不动就不弹。
///
/// 悬浮按钮等窗口是在上次保存的位置直接显示出来的；如果启动那一刻指针
/// 正好压在它上面，系统/GPUI 会把这当成一次悬停 —— 程序刚起来就莫名其妙
/// 冒出一张菜单项提示卡。这里记下启动时的指针位置，真有位移了才放行。
static STARTUP_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static STARTUP_X: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static STARTUP_Y: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// 启动时调一次：在鼠标真的移动之前，不弹悬停提示。
pub fn suppress_until_move() {
    let (x, y) = crate::win32::cursor_position();
    STARTUP_X.store(x as isize, std::sync::atomic::Ordering::Relaxed);
    STARTUP_Y.store(y as isize, std::sync::atomic::Ordering::Relaxed);
    STARTUP_ARMED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// 启动时的「指针还没动」保护还挂着吗（悬浮按钮的 mouse_move 用它决定要不要补排提示）。
pub fn startup_pending() -> bool {
    STARTUP_ARMED.load(std::sync::atomic::Ordering::Relaxed)
}

fn startup_blocked() -> bool {
    if !STARTUP_ARMED.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let (x, y) = crate::win32::cursor_position();
    if x as isize == STARTUP_X.load(std::sync::atomic::Ordering::Relaxed)
        && y as isize == STARTUP_Y.load(std::sync::atomic::Ordering::Relaxed)
    {
        return true;
    }
    STARTUP_ARMED.store(false, std::sync::atomic::Ordering::Relaxed);
    false
}

/// 按了任意键：立刻收起当前提示，并压住后面的。
pub fn suppress_on_key(cx: &mut App) {
    SUPPRESSED.store(true, std::sync::atomic::Ordering::Relaxed);
    let (x, y) = crate::win32::cursor_position();
    KEY_POS.store(x as isize, std::sync::atomic::Ordering::Relaxed);
    KEY_POS_Y.store(y as isize, std::sync::atomic::Ordering::Relaxed);
    hide_current(cx);
}

/// 鼠标真的移动了：解除压制（提示照常按延迟弹）。
pub fn resume_after_move() {
    SUPPRESSED.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// 键盘优先期间：指针有没有离开「按键那一刻」的位置。
/// false = 没动（这时的 hover 一律不作数），true = 真的动了（可以退出键盘优先）。
pub fn pointer_left_key_position() -> bool {
    let (x, y) = crate::win32::cursor_position();
    x as isize != KEY_POS.load(std::sync::atomic::Ordering::Relaxed)
        || y as isize != KEY_POS_Y.load(std::sync::atomic::Ordering::Relaxed)
}

/// 现在是不是「键盘优先」状态（菜单里刚按过键、鼠标还没重新动）。
///
/// 这个状态下列的 hover **完全不生效**：鼠标位置下的那一项不会再自动选中、
/// 也不会继续展开/收起子菜单 —— 否则用户按方向键展开的子菜单，会被指针
/// 所在那一行的延迟 hover 抢走（「展开后一会就被关掉」）。
pub fn keyboard_mode() -> bool {
    is_suppressed()
}

fn is_suppressed() -> bool {
    SUPPRESSED.load(std::sync::atomic::Ordering::Relaxed)
}

/// 把当前显示着的提示收掉（不动待办的那种）。
fn hide_current(cx: &mut App) {
    let hwnd = HOST.with(|host| host.borrow().hwnd);
    if let Some(hwnd) = hwnd {
        if hwnd != 0 {
            win32::hide_window(hwnd);
        }
    }
    HOST.with(|host| {
        let mut host = host.borrow_mut();
        host.visible = false;
        host.shown_id = None;
    });
    let _ = cx;
}

pub fn schedule(cx: &mut App, id: &str) {
    // 刚启动、指针还没动过：窗口恰好出现在指针下面不算悬停
    if startup_blocked() {
        return;
    }
    // 菜单里刚按过键：先不弹（鼠标一动就恢复）
    if is_suppressed() {
        return;
    }
    let cfg = settings::read(|settings| settings.tooltip.clone());
    if !cfg.enabled || id.starts_with("__") {
        cancel(cx, id);
        return;
    }
    // 同一项已经显示着：不动它
    if HOST.with(|host| {
        let host = host.borrow();
        host.visible && host.shown_id.as_deref() == Some(id)
    }) {
        return;
    }
    // 显示着**别的**项：先收掉再排新的。
    //
    // 鼠标从 A 行滑到 B 行时，A 的 `on_hover(false)` 不一定先到（甚至可能根本不来），
    // 不在这里收一下就会留着 A 的提示卡在屏幕上，看着像「提示不消失」。
    if HOST.with(|host| host.borrow().visible) {
        hide();
    }
    // 已经在等这一项了：别重新计时（否则鼠标一动就永远等不到）
    if PENDING.with(|pending| {
        pending
            .borrow()
            .as_ref()
            .is_some_and(|(pending_id, _)| pending_id == id)
    }) {
        return;
    }

    let ticket = TICKET.fetch_add(1, Ordering::SeqCst) + 1;
    let id = id.to_string();
    PENDING.with(|pending| *pending.borrow_mut() = Some((id.clone(), ticket)));
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(cfg.delay_ms.max(60)))
            .await;
        let still_wanted = PENDING.with(|pending| {
            let mut pending = pending.borrow_mut();
            match pending.as_ref() {
                Some((pending_id, pending_ticket))
                    if pending_id == &id && *pending_ticket == ticket =>
                {
                    *pending = None;
                    true
                }
                _ => false,
            }
        });
        if !still_wanted {
            return;
        }
        let _ = cx.update(move |app| {
            // 延迟到点前光标可能已经移走了（悬浮按钮的悬停离开不一定会取消等待）：
            // 这时提示不能按新光标位置弹到别处去。
            if !crate::win32::cursor_over_self() {
                return;
            }
            show(app, &id);
        });
    })
    .detach();
}

/// 鼠标在这一行里动了，但没收到 enter 事件时的兜底：只在「什么都没在等」时补一次。
pub fn nudge(cx: &mut App, id: &str) {
    let idle = PENDING.with(|pending| pending.borrow().is_none())
        && !HOST.with(|host| host.borrow().visible);
    if idle {
        schedule(cx, id);
    }
}

/// 鼠标离开某一项：撤掉**它自己**那次等待，并把已经显示着的收起来。
pub fn cancel(cx: &mut App, id: &str) {
    let _ = cx;
    let hit = PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        if pending
            .as_ref()
            .is_some_and(|(pending_id, _)| pending_id == id)
        {
            *pending = None;
            true
        } else {
            false
        }
    });
    if hit {
        TICKET.fetch_add(1, Ordering::SeqCst);
    }
    let showing = HOST.with(|host| host.borrow().shown_id.as_deref() == Some(id));
    if showing {
        hide();
    }
}

/// 直接把提示收起来（菜单关了 / 整个列的高亮没了的时候）。
/// 光标是不是压在提示卡上。
pub fn cursor_over() -> bool {
    HOST.with(|host| {
        let host = host.borrow();
        host.hwnd
            .map(|hwnd| crate::win32::cursor_over_hwnd(hwnd))
            .unwrap_or(false)
    })
}

/// 过一会儿再收（区间内又被 `schedule` 排上就作废）。
///
/// 提示卡是独立窗口，压在鼠标旁边：鼠标从一格移到下一格时会先「离开」再「进入」，
/// 立刻收会让卡片一闪就没了（用户报的「只有第一个能显示」）。
pub fn hide_now_soon(cx: &mut App, ms: u64) {
    let ticket = TICKET.load(Ordering::SeqCst);
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(ms))
            .await;
        if TICKET.load(Ordering::SeqCst) != ticket {
            return;
        }
        let _ = cx.update(|_cx| hide_now());
    })
    .detach();
}

pub fn hide_now() {
    TICKET.fetch_add(1, Ordering::SeqCst);
    PENDING.with(|pending| *pending.borrow_mut() = None);
    if HOST.with(|host| host.borrow().visible) {
        hide();
    }
}

fn hide() {
    HOST.with(|host| {
        let mut host = host.borrow_mut();
        if let Some(hwnd) = host.hwnd {
            win32::hide_window(hwnd);
        }
        host.visible = false;
        host.shown_id = None;
    });
}

/// 调试用：不走延时，直接把某一项的提示摆出来（看版式用）。
pub fn show_now(cx: &mut App, id: &str) {
    show(cx, id);
}

/// 量出「卡片要多宽、每行要多高」。
///
/// 宽度取最长那一行的自然宽度（夹在 `MIN_W` 和设置里的「最大卡片宽度」之间）；
/// 单行超过最大宽度时按 `wrap_width` 折行，所以行高由换行后的行数决定。
fn measure(
    cx: &mut App,
    handle: AnyWindowHandle,
    lines: &[TipLine],
    max_width: f32,
) -> (f32, Vec<f32>) {
    let wrap_w = (max_width - PAD * 2.0).max(60.0);
    let fallback = || {
        (
            max_width,
            lines
                .iter()
                .map(|line| if line.title { TITLE_H } else { LINE_H })
                .collect::<Vec<f32>>(),
        )
    };
    let measured = handle.update(cx, |_, window, _| {
        let text_system = window.text_system().clone();
        // `gpui::Font` 没有 `Default`，只能从 `font(family)` 起手再盖字段
        let base = gpui::font(theme::font_family());
        let mut widest: f32 = 0.0;
        let mut heights: Vec<f32> = Vec::with_capacity(lines.len());
        for line in lines {
            let size = px(if line.title { 12.5 } else { TEXT_SIZE });
            let line_h = px(if line.title { TITLE_H } else { LINE_H });
            let font = gpui::Font {
                weight: if line.title {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                },
                ..base.clone()
            };
            let run = gpui::TextRun {
                len: line.text.len(),
                font,
                color: gpui::black(),
                background_color: None,
            letter_spacing: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = text_system.shape_text::<gpui::SharedString>(
                line.text.clone().into(),
                size,
                &[run],
                Some(px(wrap_w)),
                None,
            );
            match shaped {
                Ok(shaped) => {
                    let mut width: f32 = 0.0;
                    let mut height: f32 = 0.0;
                    for shaped_line in &shaped {
                        width = width.max(f32::from(shaped_line.width()));
                        // 用真实字形高度（ascent + descent），而不是写死的行高：
                        // 11.5px 的中文（尤其中英混排）字形高度会超过 16px 的固定行高，
                        // 行高不够时文字在渲染端溢出、和下一行叠在一起（详见截图）。
                        let glyph_h = f32::from(shaped_line.ascent())
                            + f32::from(shaped_line.descent());
                        height += glyph_h.max(f32::from(line_h));
                    }
                    widest = widest.max(width);
                    heights.push(height.max(f32::from(line_h)));
                }
                Err(_) => heights.push(f32::from(line_h)),
            }
        }
        (widest, heights)
    });
    let Ok((widest, heights)) = measured else {
        return fallback();
    };
    let width = (widest + PAD * 2.0).clamp(MIN_W, max_width);
    (width, heights)
}

fn show(cx: &mut App, id: &str) {
    let (lines, cfg) = settings::read(|settings| {
        let cfg = settings.tooltip.clone();
        let Some(path) = settings.find_path(id) else {
            return (Vec::new(), cfg);
        };
        let Some(item) = settings.node(&path) else {
            return (Vec::new(), cfg);
        };
        let trail = settings.trail_labels(&path).join(" › ");
        let context = TipContext::of(item, &trail);
        let mut lines = tip_template::render(&cfg.template, &context, cfg.align);
        // 「运行程序」里只写了裸文件名的，把解析出来的完整路径补一行 ——
        // 菜单上看到的只是 `explorer.exe`，谁知道它到底会启动哪一个
        if let Some(full) = item.tooltip_path() {
            lines.push(crate::tip_template::TipLine {
                text: full,
                align: cfg.align,
                title: false,
            });
        }
        // 按住键点击：把这一项配置的按键 / 功能也列出来（单独配置的优先，
        // 否则跟随全局的 Ctrl / Shift / Alt / 鼠标中键）
        let mut click_hints: Vec<String> = Vec::new();
        if item.click_custom_active() {
            if let Some(bindings) = &item.click_bindings {
                for binding in bindings {
                    let keys = binding.keys.trim();
                    if keys.is_empty() {
                        continue;
                    }
                    let label = settings
                        .item_ref(&binding.item)
                        .map(|node| node.label.trim().to_string())
                        .filter(|label| !label.is_empty())
                        .unwrap_or_else(|| crate::i18n::t("自定义功能").to_string());
                    let (pretty, mouse) = settings::describe_click_keys(keys);
                    if mouse {
                        // 鼠标键（中键 / 侧键 / 右键）：直接点它就触发，不用再按左键
                        let has_mods = keys
                            .split('+')
                            .map(str::trim)
                            .filter(|part| !part.is_empty())
                            .any(|part| crate::win32::mouse_button_token(part).is_none());
                        if has_mods {
                            click_hints.push(format!("按住 {pretty}：{label}"));
                        } else {
                            click_hints.push(format!("{pretty}：{label}"));
                        }
                    } else {
                        click_hints.push(format!("按住 {pretty} + 左键：{label}"));
                    }
                }
            }
        } else {
            let shortcuts = &settings.ctx_shortcuts;
            let mut push = |mod_name: &str, command: &str, click: &str| {
                if command.trim().is_empty() {
                    return;
                }
                let label = match command {
                    "float" => crate::i18n::t("悬浮为按钮"),
                    "edit" => crate::i18n::t("编辑这一项"),
                    "copy" => crate::i18n::t("复制名称"),
                    "copyitem" => crate::i18n::t("复制整项"),
                    "paste" => crate::i18n::t("粘贴到下面"),
                    "fav" => crate::i18n::t("加入收藏"),
                    other => other,
                };
                if mod_name.is_empty() {
                    click_hints.push(format!("{click}：{label}"));
                } else {
                    click_hints.push(format!("按住 {mod_name} + 左键：{label}"));
                }
            };
            push("Ctrl", &shortcuts.ctrl, "");
            push("Shift", &shortcuts.shift, "");
            push("Alt", &shortcuts.alt, "");
            push("", &shortcuts.middle, crate::i18n::t("鼠标中键"));
        }
        if !click_hints.is_empty() {
            lines.push(crate::tip_template::TipLine {
                text: crate::i18n::t("按住键点击").to_string(),
                align: cfg.align,
                title: true,
            });
            for hint in click_hints {
                lines.push(crate::tip_template::TipLine {
                    text: hint,
                    align: cfg.align,
                    title: false,
                });
            }
        }
        (lines, cfg)
    });
    if !cfg.enabled || lines.is_empty() {
        return;
    }

    let scale = HOST.with(|host| host.borrow().scale);
    if !ensure_window(cx, scale) {
        return;
    }

    let (handle, hwnd) = HOST.with(|host| {
        let host = host.borrow();
        (host.handle, host.hwnd)
    });
    let Some(handle) = handle else { return };

    // 宽度：先按「最长那一行」算自然宽度，再夹到最大卡片宽度以内。
    // 超过最大宽度的行会自动折行，所以高度也得跟着测量结果走（不能按行数拍脑袋）。
    let max_width = tip_width();
    let (width, heights) = measure(cx, handle, &lines, max_width);
    if std::env::var_os("GPUI_MENU_DEBUG_TIPLOG").is_some() {
        let bounds = handle
            .update(cx, |_, window, _| window.bounds())
            .unwrap_or_else(|_| Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(0.), px(0.))));
        eprintln!(
            "[tooltip] max={max_width} got=({width}, {:?}) heights={:?} window={:?}",
            heights.iter().sum::<f32>(),
            heights,
            bounds
        );
        for line in &lines {
            eprintln!("  line({}) {:?}", line.text.len(), line.text);
        }
    }
    let height = PAD * 2.0
        + heights.iter().sum::<f32>()
        + LINE_GAP * lines.len().saturating_sub(1) as f32
        + 2.0;
    // ---- 摆窗口的位置**全程用物理像素** ----
    //
    // 以前是「`anchor()` 给逻辑坐标 → 加偏移 → 再乘 scale 变物理」。缩放 100%
    // 没事，175% 时提示会甩到屏幕左上角去（用户截图报过）：逻辑坐标本来就
    // 是除法得来的浮点数，再乘回去，误差 + 窗口自身的 DPI 一叠加就偏了几百像素。
    // 现在直接从系统拿物理光标位置，按 scale 放大**偏移量**，一次换算都不来回。
    let (cursor_x, cursor_y) = win32::cursor_position_physical().unwrap_or((0, 0));
    // 缩放按**光标所在那块屏**取，不用提示窗口自己的（它可能还停在上一块屏上，
    // 拿旧屏比例算尺寸 / 偏移，换屏后就会弹到错的位置、大小也不对）
    let tip_scale = win32::scale_factor_at_point(cursor_x, cursor_y)
        .or_else(|| hwnd.and_then(win32::window_scale))
        .unwrap_or_else(|| crate::cursor::scale_factor(cx))
        .max(0.5);
    let (physical_width, physical_height) = ((width * tip_scale) as i32, (height * tip_scale) as i32);
    // 翻转 / 夹紧都按光标所在显示器的**工作区**算（不是主屏尺寸：
    // 副屏在左/在上有负坐标、高度和主屏也不一样，拿主屏尺寸判会翻错边）
    let works = win32::monitor_work_rects();
    let (area_x, area_y, area_w, area_h) = works
        .iter()
        .copied()
        .find(|&(wx, wy, ww, wh)| {
            cursor_x >= wx && cursor_x < wx + ww && cursor_y >= wy && cursor_y < wy + wh
        })
        .or_else(|| {
            // 光标压在任务栏上等不在任何工作区里：找离它最近的屏
            works.iter().copied().min_by_key(|&(wx, wy, ww, wh)| {
                let dx = if cursor_x < wx {
                    wx - cursor_x
                } else if cursor_x >= wx + ww {
                    cursor_x - (wx + ww)
                } else {
                    0
                };
                let dy = if cursor_y < wy {
                    wy - cursor_y
                } else if cursor_y >= wy + wh {
                    cursor_y - (wy + wh)
                } else {
                    0
                };
                dx.abs() + dy.abs()
            })
        })
        .unwrap_or_else(|| {
            let (sw, sh) = win32::screen_size_physical();
            (0, 0, sw, sh)
        });
    let gap = (OFFSET.0 * tip_scale) as i32;
    let gap_y = (OFFSET.1 * tip_scale) as i32;
    let mut x = cursor_x + gap;
    let mut y = cursor_y + gap_y;
    // 右/下放不下就翻到左边/上面，再整体夹进工作区，别跑出屏幕
    if x + physical_width > area_x + area_w {
        x = cursor_x - physical_width - gap;
    }
    if y + physical_height > area_y + area_h {
        y = cursor_y - physical_height - gap_y;
    }
    x = if physical_width <= area_w {
        x.clamp(area_x, area_x + area_w - physical_width)
    } else {
        area_x
    };
    y = if physical_height <= area_h {
        y.clamp(area_y, area_y + area_h - physical_height)
    } else {
        area_y
    };

    HOST.with(|host| {
        let mut host = host.borrow_mut();
        host.shown_id = Some(id.to_string());
        host.size = (width, height);
    });

    // 内容先塞进去，再摆窗口：顺序反了会看到上一次的旧内容
    LINES.with(|current| *current.borrow_mut() = lines);
    HEIGHTS.with(|current| *current.borrow_mut() = heights);
    let foreground = win32::foreground_window();
    if let Some(hwnd) = hwnd {
        // **不用 `window.resize()`**：它内部那次 `SetWindowPos` 没带
        // `SWP_NOACTIVATE`，会把提示自身抢成前台，菜单 watchdog 立刻判定
        // 「用户点走了」把整张菜单收掉（实测必现）。这里改用不激活的那版。
        // 按**光标那块屏**的比例定尺寸（不读窗口自己的 DPI：窗口可能还停在旧屏上）
        win32::fit_client_size_at(hwnd, width, height, tip_scale);
        win32::refresh_round_region_with(hwnd, tip_scale, 7.0);
        // 位置本来就是物理像素了，只把「非客户区左边那圈阴影」扣掉
        let frame = (crate::layout::FRAME_INSET * tip_scale) as i32;
        // 放到光标所在屏上会触发一次 WM_DPICHANGED，GPUI 可能按系统建议的矩形
        // 重新摆一次；所以 show 之后再按算好的位置摆一次（以我们为准）。
        win32::move_window(hwnd, x - frame, y);
        // 鼠标穿透：提示卡就贴在鼠标右上，不穿透的话鼠标一进卡片，
        // 底下那一行就收到 hover(false) → 卡片立刻消失（「只有第一项能显示」）
        win32::set_click_through(hwnd, true);
        // 每次显示都重新钉回 1.0：提示窗口是常驻隐藏的，只靠建窗时那一次恢复不够 ——
        // visual 不透明度一旦停在 0（或残留了分层窗口的 alpha），窗口还会被系统画出来，
        // 但 GPUI 画的内容全部透明，只剩 Win11 加的一圈 DWM 边框
        // （用户反馈「调了不透明度后悬停提示只显示一个边框」）。
        win32::set_window_opacity(hwnd, 1.0);
        win32::show_window(hwnd);
        win32::move_window(hwnd, x - frame, y);
        // 提示要压在菜单（TOPMOST）上面
        win32::raise_window(hwnd);
    }
    let _ = handle.update(cx, |_, window, _| window.refresh());
    // 兜底：万一还是有哪一步把前台抢过来了，立刻还给菜单 ——
    // 菜单一失焦，方向键就按不动了。
    if foreground != 0 && win32::foreground_window() != foreground {
        win32::set_foreground(foreground);
    }
    HOST.with(|host| host.borrow_mut().visible = true);
    watch_cursor(cx);
}

/// 光标离开菜单之后把提示收掉。
///
/// 为什么需要轮询：提示是**独立窗口**，鼠标从菜单直接移到桌面 / 别的程序时，
/// 菜单那一行收到的 `on_hover(false)` 并不保证送达（GPUI 只有在鼠标经过某个
/// 元素时才更新悬停状态，直接移出窗口就没人告诉它）。表现就是「提示一直挂着」。
/// 这里每 250ms 问一次系统「光标下还是我们自己的窗口吗」，不是就收。
fn watch_cursor(cx: &mut App) {
    if WATCHING.with(|flag| flag.replace(true)) {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            if !HOST.with(|host| host.borrow().visible) {
                break;
            }
            if win32::cursor_over_self() {
                continue;
            }
            let _ = cx.update(|_app: &mut App| hide());
            break;
        }
        WATCHING.with(|flag| flag.set(false));
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{ActionKind, ActionStep, ItemSetting};

    fn item() -> ItemSetting {
        let mut node = ItemSetting::item("a".to_string(), "记事本");
        node.actions = vec![ActionStep::new(ActionKind::Run, "notepad.exe")];
        node
    }

    fn render(node: &ItemSetting, cfg: &settings::TooltipSettings) -> Vec<TipLine> {
        let context = TipContext::of(node, "");
        tip_template::render(&cfg.template, &context, cfg.align)
    }

    #[test]
    fn the_label_always_comes_first() {
        let cfg = settings::TooltipSettings::default();
        let lines = render(&item(), &cfg);
        assert_eq!(lines[0].text, "记事本");
        assert!(lines[0].title);
    }

    #[test]
    fn a_bare_template_shows_only_the_label() {
        let cfg = settings::TooltipSettings {
            template: "{label}".to_string(),
            ..settings::TooltipSettings::default()
        };
        let lines = render(&item(), &cfg);
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn actions_show_up_when_the_template_asks_for_them() {
        let cfg = settings::TooltipSettings::default();
        let lines = render(&item(), &cfg);
        assert!(lines.iter().any(|line| line.text.starts_with("1. ")));
    }

    #[test]
    fn the_old_flags_migrate_into_a_template() {
        let mut cfg = settings::TooltipSettings {
            template: String::new(),
            show_keys: false,
            show_note: false,
            show_meta: false,
            show_actions: false,
            ..settings::TooltipSettings::default()
        };
        assert!(cfg.migrate());
        assert_eq!(cfg.template, "{label}\n?{hidden}");
        // 再迁一次什么也不做
        assert!(!cfg.migrate());
    }
}
