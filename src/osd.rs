//! 音量 / 亮度调节时的屏幕提示条（Win11 风格 OSD）。
//!
//! 一扇无边框、不抢焦点、置顶的小窗：默认贴在当前显示器工作区底部居中。
//! 执行 `sys.volume` / `sys.brightness` 之后弹出来，完全显示后停留一会儿再淡出；
//! 鼠标停在上面可以拖滑条、点喇叭图标切静音，滚轮也能调（由全局鼠标钩子转发）。
//!
//! 窗口只建一次、用完藏起来复用；**连续触发（长按快捷键）时只改数值和内容，
//! 几何/裁剪/置顶全走缓存跳过** —— 否则每 30ms 做一次 SetWindowRgn + resize
//! 会把主线程拖到卡顿。淡入淡出和停留计时由一条常驻 ticker 负责，不再每触发
//! 一次就 spawn 一条定时任务。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, px, rgba, size, svg, App, AppContext, Bounds, Context, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Window, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowHandle, WindowKind, WindowOptions,
};

use crate::settings::OsdPosition;

/// 提示条默认宽高（设置里可以自由填，创建窗口时先用这个）。
const DEFAULT_W: f32 = 240.0;
const DEFAULT_H: f32 = 48.0;
/// 贴边时离工作区边缘多远（底部要贴得近一点，Win11 的 OSD 就在任务栏上方不远处）
const BOTTOM_MARGIN: f32 = 16.0;
const TOP_MARGIN: f32 = 48.0;

/// 按设置里的宽高算出来的一套几何（内部间距/图标/字号按高度派生，全部取整）。
#[derive(Clone, Copy, Debug)]
struct Metrics {
    w: f32,
    h: f32,
    pad_x: f32,
    icon_box: f32,
    gap: f32,
    value_w: f32,
    track_x: f32,
    track_w: f32,
    track_h: f32,
    thumb: f32,
    radius: f32,
    icon: f32,
    value_font: f32,
}

impl Metrics {
    fn from_size(width: u32, height: u32, radius_px: u32) -> Self {
        let (min_w, max_w) = crate::settings::OsdSettings::limits_width();
        let (min_h, max_h) = crate::settings::OsdSettings::limits_height();
        let (min_r, max_r) = crate::settings::OsdSettings::limits_radius();
        let w = (width as f32).clamp(min_w, max_w).round();
        let h = (height as f32).clamp(min_h, max_h).round();
        let radius = (radius_px as f32).clamp(min_r, max_r).round();
        let pad_x = (h * 0.28).clamp(8.0, 24.0).round();
        let icon_box = (h * 0.57).clamp(18.0, 48.0).round();
        let gap = (h * 0.20).clamp(6.0, 18.0).round();
        let value_w = (h * 0.72).clamp(28.0, 64.0).round();
        let track_x = pad_x + icon_box + gap;
        let track_w = (w - track_x - gap - value_w - pad_x).max(24.0);
        Self {
            w,
            h,
            pad_x,
            icon_box,
            gap,
            value_w,
            track_x,
            track_w,
            track_h: (h * 0.085).clamp(2.0, 6.0).round(),
            thumb: (h * 0.25).clamp(8.0, 24.0).round(),
            radius,
            icon: (h * 0.40).clamp(12.0, 34.0).round(),
            value_font: (h * 0.23).clamp(9.0, 20.0).round(),
        }
    }
}

fn hex_of(text: &str, fallback: u32) -> u32 {
    crate::theme::parse_hex(text).unwrap_or(fallback)
}

/// 提示条可自定义的几种颜色（都存成 `#rrggbb`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Look {
    bg: u32,
    text: u32,
    track: u32,
    accent: u32,
    mute: u32,
}

impl Look {
    fn from_settings(osd: &crate::settings::OsdSettings) -> Self {
        Self {
            bg: hex_of(&osd.bg_color, 0x2b2b2d),
            text: hex_of(&osd.text_color, 0xf2f2f2),
            track: hex_of(&osd.track_color, 0x5a5a5a),
            accent: hex_of(&osd.accent_color, 0x60cdff),
            mute: hex_of(&osd.mute_color, 0x8b8b8b),
        }
    }
}

/// `0xRRGGBB` → 不透明 `Rgba`。
fn solid(rgb: u32) -> gpui::Rgba {
    rgba((rgb << 8) | 0xff)
}

/// OSD 现在显示的是谁。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsdKind {
    Volume { pid: u32 },
    Brightness,
}

#[derive(Clone, Debug)]
struct Runtime {
    kind: OsdKind,
    percent: f32,
    muted: bool,
    /// 亮度 OSD：这次动作作用到的显示器（HMONITOR 的裸值；0 个 = DDC 不通，只更新条）
    monitors: Vec<isize>,
    metrics: Metrics,
    look: Look,
}

struct WinHandle {
    handle: WindowHandle<OsdView>,
    hwnd: isize,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    FadingIn,
    Holding,
    FadingOut,
}

struct Ticker {
    phase: Phase,
    /// 当前已经设到窗口上的不透明度（0..=100）
    opacity: i32,
    deadline: Instant,
    last_touch: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GeomKey {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    scale: u32,
}

pub struct OsdView {
    hwnd: isize,
    dragging: bool,
}

impl OsdView {
    fn new() -> Self {
        Self {
            hwnd: 0,
            dragging: false,
        }
    }
}

thread_local! {
    static WINDOW: RefCell<Option<WinHandle>> = const { RefCell::new(None) };
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    static TICKER: RefCell<Option<Ticker>> = const { RefCell::new(None) };
    static GEOM: RefCell<Option<GeomKey>> = const { RefCell::new(None) };
}

static OSD_HWND: AtomicIsize = AtomicIsize::new(0);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static WHEEL_ON: AtomicBool = AtomicBool::new(false);
static DRAGGING: AtomicBool = AtomicBool::new(false);
/// 每交互一次 +1（滚轮 / 拖动 / 点击）：ticker 看到它变了就把停留截止时间往后推
static TOUCH_TICK: AtomicU64 = AtomicU64::new(0);

type WheelSender = std::sync::mpsc::Sender<i32>;
static WHEEL_TX: Mutex<Option<WheelSender>> = Mutex::new(None);

/// 挂上全局滚轮转发 + 主线程收件循环 + OSD 淡入淡出 ticker。启动时调一次。
pub fn install(cx: &mut App) {
    let (tx, rx) = std::sync::mpsc::channel::<i32>();
    if let Ok(mut slot) = WHEEL_TX.lock() {
        *slot = Some(tx);
    }
    crate::win32::add_mouse_sink(Box::new(|raw| {
        if raw.wheel == 0
            || !VISIBLE.load(Ordering::Relaxed)
            || !WHEEL_ON.load(Ordering::Relaxed)
        {
            return false;
        }
        let hwnd = OSD_HWND.load(Ordering::Relaxed);
        if hwnd == 0 || !crate::win32::cursor_over_hwnd(hwnd) {
            return false;
        }
        WHEEL_TX
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|tx| tx.send(raw.wheel).is_ok()))
            .unwrap_or(false)
    }));
    // 滚轮事件转发到主线程（钩子线程不能直接碰界面）
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(24))
            .await;
        let mut deltas: Vec<i32> = Vec::new();
        while let Ok(delta) = rx.try_recv() {
            deltas.push(delta);
        }
        if deltas.is_empty() {
            continue;
        }
        let _ = cx.update(|app: &mut App| {
            for delta in deltas {
                on_wheel(app, delta);
            }
        });
    })
    .detach();
    // 常驻 ticker：淡入 / 停留 / 淡出都在这里，连续触发不额外派任务
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
        let _ = cx.update(|app: &mut App| tick(app));
    })
    .detach();
}

fn current_handle() -> Option<WindowHandle<OsdView>> {
    WINDOW.with(|slot| slot.borrow().as_ref().map(|win| win.handle))
}

fn current_window() -> Option<(WindowHandle<OsdView>, isize)> {
    WINDOW.with(|slot| slot.borrow().as_ref().map(|win| (win.handle, win.hwnd)))
}

fn runtime() -> Option<Runtime> {
    RUNTIME.with(|slot| slot.borrow().clone())
}

fn apply_percent(percent: f32) {
    let p = percent.clamp(0.0, 100.0);
    RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(rt) = guard.as_mut() else {
            return;
        };
        rt.percent = p;
        match rt.kind {
            OsdKind::Volume { pid } => {
                crate::audiovol::write_volume(pid, p / 100.0);
                if p > 0.5 && rt.muted {
                    crate::audiovol::write_mute(pid, false);
                    rt.muted = false;
                }
            }
            OsdKind::Brightness => {
                for handle in &rt.monitors {
                    apply_brightness_handle(*handle, p.round() as u32);
                }
            }
        }
    });
}

fn apply_brightness_handle(handle: isize, percent: u32) -> bool {
    #[cfg(windows)]
    {
        crate::audiovol::brightness_set(
            windows::Win32::Graphics::Gdi::HMONITOR(handle as *mut core::ffi::c_void),
            percent as f32,
        )
        .is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = (handle, percent);
        false
    }
}

fn toggle_mute() {
    RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(rt) = guard.as_mut() else {
            return;
        };
        if let OsdKind::Volume { pid } = rt.kind {
            let now = crate::audiovol::read_mute(pid).unwrap_or(rt.muted);
            let next = !now;
            crate::audiovol::write_mute(pid, next);
            rt.muted = next;
            crate::runlog::note(&format!("[osd] 点喇叭 pid={pid} 静音={next}"));
        }
    });
}

fn set_from_x(x: f32) {
    let Some(metrics) = RUNTIME.with(|slot| slot.borrow().as_ref().map(|rt| rt.metrics)) else {
        return;
    };
    let frac = ((x - metrics.track_x) / metrics.track_w).clamp(0.0, 1.0);
    apply_percent(frac * 100.0);
}

fn refresh_view(cx: &mut App) {
    if let Some(handle) = current_handle() {
        let _ = handle.update(cx, |_view, window, cx| {
            cx.notify();
            window.refresh();
        });
    }
}

fn on_wheel(cx: &mut App, wheel: i32) {
    if !VISIBLE.load(Ordering::SeqCst) || wheel == 0 {
        return;
    }
    if !crate::settings::read(|settings| settings.osd.wheel_scroll) {
        return;
    }
    let Some(rt) = runtime() else {
        return;
    };
    let dir = if wheel > 0 { 1.0 } else { -1.0 };
    let notches = ((wheel.abs() + 119) / 120).clamp(1, 10) as f32;
    let step = match rt.kind {
        OsdKind::Volume { .. } => 2.0,
        OsdKind::Brightness => 5.0,
    };
    let target = (rt.percent + dir * step * notches).clamp(0.0, 100.0);
    if (target - rt.percent).abs() < 0.01 {
        return;
    }
    apply_percent(target);
    TOUCH_TICK.fetch_add(1, Ordering::SeqCst);
    let kind = rt.kind;
    let now = RUNTIME.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|r| (r.percent, r.muted))
            .unwrap_or((target, rt.muted))
    });
    crate::runlog::note(&format!(
        "[osd] 滚轮 wheel={wheel} kind={kind:?} -> {:.0}%{}",
        now.0,
        if now.1 { " 静音" } else { "" }
    ));
    refresh_view(cx);
}

/// 弹「音量」提示条。
pub fn show_volume(cx: &mut App, pid: u32, percent: f32, muted: bool) {
    if !crate::settings::read(|settings| settings.osd.enabled) {
        return;
    }
    show(cx, OsdKind::Volume { pid }, percent, muted, Vec::new());
}

/// 弹「亮度」提示条；`monitors` 是这次调整的显示器 HMONITOR 裸值。
pub fn show_brightness(cx: &mut App, percent: f32, monitors: Vec<isize>) {
    if !crate::settings::read(|settings| settings.osd.enabled) {
        return;
    }
    show(cx, OsdKind::Brightness, percent, false, monitors);
}

fn show(cx: &mut App, kind: OsdKind, percent: f32, muted: bool, monitors: Vec<isize>) {
    let Some((handle, hwnd)) = ensure_window(cx) else {
        return;
    };
    let (position, cfg_w, cfg_h, cfg_radius, opacity_pct, stay_ms, look) =
        crate::settings::read(|settings| {
            let osd = &settings.osd;
            (
                osd.position,
                osd.width,
                osd.height,
                osd.radius,
                osd.opacity,
                osd.stay_ms.max(100) as u64,
                Look::from_settings(osd),
            )
        });
    let metrics = Metrics::from_size(cfg_w, cfg_h, cfg_radius);
    let base_opacity = opacity_pct.clamp(20, 100) as f32 / 100.0;
    let scale = crate::win32::scale_factor_at_cursor()
        .filter(|value| *value > 0.1)
        .unwrap_or(1.0);
    let (left, top, width, height) = crate::win32::monitor_work_rect_at_cursor()
        .or_else(crate::win32::monitor_rect_at_cursor)
        .or_else(|| crate::win32::monitor_work_area(1))
        .unwrap_or((0, 0, 1920, 1080));
    let (wl, wt, ww, wh) = (
        left as f32 / scale,
        top as f32 / scale,
        width as f32 / scale,
        height as f32 / scale,
    );
    let (mut x, mut y) = match position {
        OsdPosition::BottomCenter => (
            wl + (ww - metrics.w) / 2.0,
            wt + wh - metrics.h - BOTTOM_MARGIN,
        ),
        OsdPosition::TopCenter => (wl + (ww - metrics.w) / 2.0, wt + TOP_MARGIN),
        OsdPosition::Center => (wl + (ww - metrics.w) / 2.0, wt + (wh - metrics.h) / 2.0),
        OsdPosition::BottomLeft => (wl + BOTTOM_MARGIN, wt + wh - metrics.h - BOTTOM_MARGIN),
        OsdPosition::BottomRight => (
            wl + ww - metrics.w - BOTTOM_MARGIN,
            wt + wh - metrics.h - BOTTOM_MARGIN,
        ),
    };
    x = x.clamp(wl, (wl + ww - metrics.w).max(wl));
    y = y.clamp(wt, (wt + wh - metrics.h).max(wt));

    let was_visible = VISIBLE.load(Ordering::SeqCst);
    let key = GeomKey {
        x: x.to_bits(),
        y: y.to_bits(),
        w: metrics.w.to_bits(),
        h: metrics.h.to_bits(),
        scale: scale.to_bits(),
    };
    let same_geom = GEOM.with(|slot| *slot.borrow() == Some(key));
    let need_setup = !was_visible || !same_geom;
    if need_setup {
        // 搬过去 -> 读真实 DPI -> GPUI 内部比例/边框同步 -> 按真实比例定客户区
        crate::win32::move_window(
            hwnd,
            crate::win32::px_to_physical(x - crate::layout::FRAME_INSET, scale),
            crate::win32::px_to_physical(y, scale),
        );
        let real = crate::win32::scale_factor_of_hwnd(hwnd).unwrap_or(scale);
        if (real - scale).abs() > 0.05 {
            crate::win32::move_window(
                hwnd,
                crate::win32::px_to_physical(x - crate::layout::FRAME_INSET, real),
                crate::win32::px_to_physical(y, real),
            );
        }
        let gpui_before = handle
            .update(cx, |_view, window, _cx| window.scale_factor())
            .unwrap_or(real);
        if (gpui_before - real).abs() > 0.01 {
            let _ = handle.update(cx, |_view, window, _cx| window.sync_scale_factor(real));
        }
        crate::win32::fit_client_size(hwnd, metrics.w, metrics.h, real);
        let _ = handle.update(cx, |_view, window, _cx| {
            window.resize(size(px(metrics.w), px(metrics.h)));
        });
        crate::win32::clip_region_size(hwnd, metrics.w, metrics.h, metrics.radius, real);
        let _ = crate::win32::set_window_border(hwnd, None, 0);
        let _ = crate::win32::set_topmost(hwnd, "on");
        GEOM.with(|slot| *slot.borrow_mut() = Some(key));
        crate::runlog::note(&format!(
            "[osd] 摆窗 kind={kind:?} pos={position:?} x={x:.0} y={y:.0} {:.0}x{:.0} cfg={cfg_w}x{cfg_h} r={cfg_radius} op={opacity_pct}% scale={scale} real={real} gpui={gpui_before}->{} hwnd={hwnd:x}",
            metrics.w,
            metrics.h,
            handle
                .update(cx, |_view, window, _cx| window.scale_factor())
                .unwrap_or(real)
        ));
    }

    let new_percent = percent.clamp(0.0, 100.0);
    let changed = RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let same = guard
            .as_ref()
            .map(|prev| {
                prev.kind == kind
                    && (prev.percent - new_percent).abs() < 0.01
                    && prev.muted == muted
                    && prev.metrics.w == metrics.w
                    && prev.metrics.h == metrics.h
                    && prev.metrics.radius == metrics.radius
                    && prev.look == look
                    && prev.monitors == monitors
            })
            .unwrap_or(false);
        *guard = Some(Runtime {
            kind,
            percent: new_percent,
            muted,
            monitors,
            metrics,
            look,
        });
        !same
    });
    let wheel_on = crate::settings::read(|settings| settings.osd.wheel_scroll);
    WHEEL_ON.store(wheel_on, Ordering::SeqCst);
    TOUCH_TICK.fetch_add(1, Ordering::SeqCst);
    // 已经显示着：连续触发（长按快捷键）只刷新内容、重置停留计时；
    // 窗口不重摆、不裁剪、不重新置顶。
    let opacity_fix = was_visible
        && TICKER.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|t| t.phase != Phase::Holding || t.opacity != 100)
                .unwrap_or(true)
        });
    if !was_visible {
        crate::win32::set_window_opacity(hwnd, 0.0);
        crate::win32::show_window(hwnd);
    } else if opacity_fix {
        crate::win32::set_window_opacity(hwnd, base_opacity);
    }
    let deadline = Instant::now() + Duration::from_millis(stay_ms);
    TICKER.with(|slot| {
        let touch = TOUCH_TICK.load(Ordering::SeqCst);
        let mut guard = slot.borrow_mut();
        let ticker = guard.get_or_insert(Ticker {
            phase: Phase::Hidden,
            opacity: 0,
            deadline,
            last_touch: touch,
        });
        if was_visible {
            ticker.phase = Phase::Holding;
            ticker.opacity = 100;
        } else {
            ticker.phase = Phase::FadingIn;
            ticker.opacity = 0;
        }
        ticker.deadline = deadline;
        ticker.last_touch = touch;
    });
    VISIBLE.store(true, Ordering::SeqCst);
    if changed || !was_visible {
        let _ = handle.update(cx, |_view, _window, cx| cx.notify());
    }
}

/// 常驻 ticker：淡入 / 停留 / 淡出，只做状态机和必要的窗口透明度更新。
fn tick(_app: &mut App) {
    let Some((_handle, hwnd)) = current_window() else {
        return;
    };
    let phase = TICKER.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|ticker| ticker.phase)
            .unwrap_or(Phase::Hidden)
    });
    if phase == Phase::Hidden {
        return;
    }
    let (stay_ms, hover_pause, wheel_on, opacity_pct) = crate::settings::read(|settings| {
        (
            settings.osd.stay_ms.max(100) as u64,
            settings.osd.hover_pause,
            settings.osd.wheel_scroll,
            settings.osd.opacity,
        )
    });
    let base_opacity = opacity_pct.clamp(20, 100) as f32 / 100.0;
    WHEEL_ON.store(wheel_on, Ordering::SeqCst);
    let stay = Duration::from_millis(stay_ms);
    let now = Instant::now();
    let mut hide = false;
    TICKER.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(ticker) = guard.as_mut() else {
            return;
        };
        match ticker.phase {
            Phase::Hidden => {}
            Phase::FadingIn => {
                let next = (ticker.opacity + 13).min(100);
                if next != ticker.opacity {
                    ticker.opacity = next;
                    crate::win32::set_window_opacity(hwnd, next as f32 / 100.0 * base_opacity);
                }
                if next >= 100 {
                    ticker.phase = Phase::Holding;
                    ticker.deadline = now + stay;
                    ticker.last_touch = TOUCH_TICK.load(Ordering::SeqCst);
                }
            }
            Phase::Holding => {
                let touch = TOUCH_TICK.load(Ordering::SeqCst);
                if touch != ticker.last_touch {
                    ticker.last_touch = touch;
                    ticker.deadline = now + stay;
                }
                let over = crate::win32::cursor_over_hwnd(hwnd);
                let dragging = DRAGGING.load(Ordering::SeqCst);
                if dragging || (hover_pause && over) {
                    ticker.deadline = now + stay;
                }
                if now >= ticker.deadline {
                    ticker.phase = Phase::FadingOut;
                }
            }
            Phase::FadingOut => {
                let next = (ticker.opacity - 10).max(0);
                if next != ticker.opacity {
                    ticker.opacity = next;
                    crate::win32::set_window_opacity(hwnd, next as f32 / 100.0 * base_opacity);
                }
                if next <= 0 {
                    ticker.phase = Phase::Hidden;
                    hide = true;
                }
            }
        }
    });
    if hide {
        crate::win32::hide_window(hwnd);
        VISIBLE.store(false, Ordering::SeqCst);
        WHEEL_ON.store(false, Ordering::SeqCst);
        crate::runlog::note("[osd] 淡出隐藏");
    }
}

fn ensure_window(cx: &mut App) -> Option<(WindowHandle<OsdView>, isize)> {
    if let Some((handle, hwnd)) = current_window() {
        if crate::win32::window_alive(hwnd) {
            return Some((handle, hwnd));
        }
        WINDOW.with(|slot| *slot.borrow_mut() = None);
        GEOM.with(|slot| *slot.borrow_mut() = None);
    }
    let bounds = Bounds::new(
        gpui::point(px(crate::layout::FRAME_INSET), px(0.0)),
        size(px(DEFAULT_W), px(DEFAULT_H)),
    );
    let before = crate::win32::zed_window_handles();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            window_decorations: Some(WindowDecorations::Client),
            kind: WindowKind::PopUp,
            focus: false,
            show: false,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Opaque,
            ..Default::default()
        },
        |_window, cx| cx.new(|_cx| OsdView::new()),
    );
    let handle = opened.ok()?;
    let hwnd = crate::win32::zed_window_handles()
        .into_iter()
        .find(|candidate| !before.contains(candidate))?;
    crate::win32::set_tool_window(hwnd, true);
    crate::win32::set_no_activate(hwnd, true);
    crate::win32::disable_window_shadow(hwnd);
    let _ = crate::win32::set_window_border(hwnd, None, 0);
    let _ = crate::win32::set_topmost(hwnd, "on");
    let _ = handle.update(cx, |view, _window, cx| {
        view.hwnd = hwnd;
        cx.notify();
    });
    WINDOW.with(|slot| {
        *slot.borrow_mut() = Some(WinHandle { handle, hwnd });
    });
    GEOM.with(|slot| *slot.borrow_mut() = None);
    OSD_HWND.store(hwnd, Ordering::SeqCst);
    crate::runlog::note(&format!("[osd] 窗口已建 hwnd={hwnd:x}"));
    Some((handle, hwnd))
}

impl Render for OsdView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(rt) = runtime() else {
            return div().size_full().into_any_element();
        };
        let m = rt.metrics;
        let percent = rt.percent.clamp(0.0, 100.0);
        let muted = rt.muted;
        let is_volume = matches!(rt.kind, OsdKind::Volume { .. });
        let icon_path = if is_volume && (muted || percent <= 0.5) {
            "icons/osd-volume-mute.svg"
        } else if is_volume {
            "icons/osd-volume.svg"
        } else {
            "icons/osd-brightness.svg"
        };
        let interactive = crate::settings::read(|settings| settings.osd.interactive);
        let look = rt.look;
        let fill_color = solid(if is_volume && muted { look.mute } else { look.accent });
        let thumb_color = solid(look.text);

        let mut icon = div()
            .id("osd-icon")
            .flex_none()
            .size(px(m.icon_box))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px((m.radius * 0.7).round().max(3.0)));
        if interactive && is_volume {
            icon = icon
                .cursor_pointer()
                .hover(|style| style.bg(rgba(0xffffff1c)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _: &MouseDownEvent, _window, cx| {
                        toggle_mute();
                        TOUCH_TICK.fetch_add(1, Ordering::SeqCst);
                        cx.notify();
                    }),
                )
                // 右键喇叭：媒体键「播放 / 暂停」（VK_MEDIA_PLAY_PAUSE）
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|_this, _: &MouseDownEvent, _window, cx| {
                        crate::win32::send_virtual_key(0xB3);
                        TOUCH_TICK.fetch_add(1, Ordering::SeqCst);
                        crate::runlog::note("[osd] 右键喇叭 播放/暂停");
                        cx.notify();
                    }),
                );
        }
        icon = icon.child(
            svg()
                .path(icon_path)
                .size(px(m.icon))
                .flex_none()
                .text_color(solid(look.text)),
        );

        let fill_w = m.track_w * percent / 100.0;
        let thumb_x = (fill_w - m.thumb / 2.0).clamp(0.0, m.track_w - m.thumb);
        let track_top = ((m.h - m.track_h) / 2.0).round();
        let thumb_top = ((m.h - m.thumb) / 2.0).round();
        let mut slider = div()
            .id("osd-slider")
            .relative()
            .flex_none()
            .w(px(m.track_w))
            .h(px(m.h))
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(track_top))
                    .w(px(m.track_w))
                    .h(px(m.track_h))
                    .rounded(px(m.track_h / 2.0))
                    .bg(solid(look.track)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(track_top))
                    .w(px(fill_w))
                    .h(px(m.track_h))
                    .rounded(px(m.track_h / 2.0))
                    .bg(fill_color),
            )
            .child(
                div()
                    .absolute()
                    .left(px(thumb_x))
                    .top(px(thumb_top))
                    .size(px(m.thumb))
                    .rounded(px(m.thumb / 2.0))
                    .bg(thumb_color),
            );
        if interactive {
            slider = slider.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    this.dragging = true;
                    DRAGGING.store(true, Ordering::SeqCst);
                    set_from_x(f32::from(event.position.x));
                    TOUCH_TICK.fetch_add(1, Ordering::SeqCst);
                    cx.notify();
                }),
            );
        }

        let value_text = format!("{}%", percent.round() as i32);
        let value_label = div()
            .w(px(m.value_w))
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .child(
                div()
                    .text_size(px(m.value_font))
                    .text_color(solid(look.text))
                    .child(value_text),
            );

        div()
            .id("osd-root")
            .size_full()
            .relative()
            .flex()
            .items_center()
            .px(px(m.pad_x))
            .gap(px(m.gap))
            .bg(solid(look.bg))
            .on_mouse_move(cx.listener(
                |this, event: &MouseMoveEvent, _window, cx| {
                    if !this.dragging {
                        return;
                    }
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.dragging = false;
                        DRAGGING.store(false, Ordering::SeqCst);
                        return;
                    }
                    set_from_x(f32::from(event.position.x));
                    TOUCH_TICK.fetch_add(1, Ordering::SeqCst);
                    cx.notify();
                },
            ))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    if this.dragging {
                        this.dragging = false;
                        DRAGGING.store(false, Ordering::SeqCst);
                        let now = RUNTIME.with(|slot| {
                            slot.borrow().as_ref().map(|r| (r.percent, r.muted))
                        });
                        if let Some((percent, muted)) = now {
                            crate::runlog::note(&format!(
                                "[osd] 拖滑条 -> {percent:.0}%{}",
                                if muted { " 静音" } else { "" }
                            ));
                        }
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    if this.dragging {
                        this.dragging = false;
                        DRAGGING.store(false, Ordering::SeqCst);
                        cx.notify();
                    }
                }),
            )
            .child(icon)
            .child(slider)
            .child(value_label)
            .into_any_element()
    }
}
