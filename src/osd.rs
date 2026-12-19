//! 音量 / 亮度调节时的屏幕提示条（Win11 风格 OSD）。
//!
//! 一扇无边框、不抢焦点、置顶的小窗：默认贴在当前显示器工作区底部居中。
//! 执行 `sys.volume` / `sys.brightness` 之后弹出来，完全显示后停留一会儿再淡出；
//! 鼠标停在上面可以拖滑条、点喇叭图标切静音，滚轮也能调（由全局鼠标钩子转发）。
//!
//! 窗口只建一次、用完藏起来复用 —— 第一次弹可能要等 GPUI 建渲染器，
//! 之后每次只需要摆位置 + 改内容。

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

/// 卡片尺寸（逻辑像素）：和 Win11 的 OSD 接近
const W: f32 = 320.0;
const H: f32 = 56.0;
const RADIUS: f32 = 10.0;
const PAD_X: f32 = 16.0;
const ICON_BOX: f32 = 32.0;
const GAP: f32 = 12.0;
const TRACK_X: f32 = PAD_X + ICON_BOX + GAP;
const TRACK_W: f32 = W - TRACK_X - PAD_X;
const TRACK_H: f32 = 4.0;
const THUMB: f32 = 14.0;
/// 贴边时离工作区边缘多远
const EDGE_MARGIN: f32 = 48.0;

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
}

struct WinHandle {
    handle: WindowHandle<OsdView>,
    hwnd: isize,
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
}

static OSD_HWND: AtomicIsize = AtomicIsize::new(0);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static WHEEL_ON: AtomicBool = AtomicBool::new(false);
static DRAGGING: AtomicBool = AtomicBool::new(false);
static TOUCH_TICK: AtomicU64 = AtomicU64::new(0);
static GEN: AtomicU64 = AtomicU64::new(0);

type WheelSender = std::sync::mpsc::Sender<i32>;
static WHEEL_TX: Mutex<Option<WheelSender>> = Mutex::new(None);

/// 挂上全局滚轮转发 + 主线程收件循环。启动时调一次。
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
        let sent = WHEEL_TX
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|tx| tx.send(raw.wheel).is_ok()))
            .unwrap_or(false);
        sent
    }));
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
        crate::audiovol::set_brightness(
            windows::Win32::Graphics::Gdi::HMONITOR(handle as *mut core::ffi::c_void),
            percent,
        )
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
            crate::runlog::note(&format!(
                "[osd] 点喇叭 pid={pid} 静音={next}"
            ));
        }
    });
}

fn set_from_x(x: f32) {
    let frac = ((x - TRACK_X) / TRACK_W).clamp(0.0, 1.0);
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
    let now = RUNTIME.with(|slot| slot.borrow().as_ref().map(|r| (r.percent, r.muted)).unwrap_or((target, rt.muted)));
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
    let position = crate::settings::read(|settings| settings.osd.position);
    let (mut x, mut y) = match position {
        OsdPosition::BottomCenter => (wl + (ww - W) / 2.0, wt + wh - H - EDGE_MARGIN),
        OsdPosition::TopCenter => (wl + (ww - W) / 2.0, wt + EDGE_MARGIN),
        OsdPosition::Center => (wl + (ww - W) / 2.0, wt + (wh - H) / 2.0),
        OsdPosition::BottomLeft => (wl + EDGE_MARGIN, wt + wh - H - EDGE_MARGIN),
        OsdPosition::BottomRight => (wl + ww - W - EDGE_MARGIN, wt + wh - H - EDGE_MARGIN),
    };
    x = x.clamp(wl, (wl + ww - W).max(wl));
    y = y.clamp(wt, (wt + wh - H).max(wt));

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
    crate::win32::fit_client_size(hwnd, W, H, real);
    let _ = handle.update(cx, |_view, window, _cx| {
        window.resize(size(px(W), px(H)));
    });
    crate::win32::clip_region_size(hwnd, W, H, RADIUS, real);
    let _ = crate::win32::set_window_border(hwnd, None, 0);

    let now = RUNTIME.with(|slot| {
        *slot.borrow_mut() = Some(Runtime {
            kind,
            percent: percent.clamp(0.0, 100.0),
            muted,
            monitors,
        });
        percent.clamp(0.0, 100.0)
    });
    let wheel_on = crate::settings::read(|settings| settings.osd.wheel_scroll);
    WHEEL_ON.store(wheel_on, Ordering::SeqCst);
    TOUCH_TICK.fetch_add(1, Ordering::SeqCst);
    let was_visible = VISIBLE.swap(true, Ordering::SeqCst);
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = handle.update(cx, |_view, _window, cx| cx.notify());
    if was_visible {
        // 连续按键：已经显示着，保持不透明、只刷新内容并重新计时
        crate::win32::set_window_opacity(hwnd, 1.0);
    } else {
        crate::win32::set_window_opacity(hwnd, 0.0);
    }
    crate::win32::show_window(hwnd);
    let _ = crate::win32::set_topmost(hwnd, "on");
    crate::runlog::note(&format!(
        "[osd] 显示 kind={kind:?} {now:.0}% pos={position:?} x={x:.0} y={y:.0} scale={scale} real={real} gpui={gpui_before}->{} hwnd={hwnd:x}",
        handle
            .update(cx, |_view, window, _cx| window.scale_factor())
            .unwrap_or(real)
    ));
    spawn_timeline(cx, gen, hwnd, !was_visible);
}

fn ensure_window(cx: &mut App) -> Option<(WindowHandle<OsdView>, isize)> {
    if let Some((handle, hwnd)) = current_window() {
        if crate::win32::window_alive(hwnd) {
            return Some((handle, hwnd));
        }
        WINDOW.with(|slot| *slot.borrow_mut() = None);
    }
    let bounds = Bounds::new(
        gpui::point(px(crate::layout::FRAME_INSET), px(0.0)),
        size(px(W), px(H)),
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
    OSD_HWND.store(hwnd, Ordering::SeqCst);
    crate::runlog::note(&format!("[osd] 窗口已建 hwnd={hwnd:x}"));
    Some((handle, hwnd))
}

fn spawn_timeline(cx: &mut App, gen: u64, hwnd: isize, fade_in: bool) {
    cx.spawn(async move |cx| {
        if fade_in {
            const STEPS: u32 = 8;
            for step in 1..=STEPS {
                cx.background_executor()
                    .timer(Duration::from_millis(9))
                    .await;
                if GEN.load(Ordering::SeqCst) != gen {
                    return;
                }
                let _ = cx.update(|_app: &mut App| {
                    crate::win32::set_window_opacity(hwnd, step as f32 / STEPS as f32);
                });
            }
        }
        let mut last_touch = TOUCH_TICK.load(Ordering::SeqCst);
        let mut deadline = Instant::now();
        let mut first = true;
        loop {
            if GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            let (stay, hover_pause, wheel_on) = cx.update(|_app: &mut App| {
                crate::settings::read(|settings| {
                    (
                        settings.osd.stay_ms.max(100) as u64,
                        settings.osd.hover_pause,
                        settings.osd.wheel_scroll,
                    )
                })
            });
            WHEEL_ON.store(wheel_on, Ordering::SeqCst);
            let stay_d = Duration::from_millis(stay);
            let now = Instant::now();
            if first {
                first = false;
                deadline = now + stay_d;
            }
            let touch = TOUCH_TICK.load(Ordering::SeqCst);
            if touch != last_touch {
                last_touch = touch;
                deadline = now + stay_d;
            }
            let dragging = DRAGGING.load(Ordering::SeqCst);
            let over = crate::win32::cursor_over_hwnd(hwnd);
            if dragging || (hover_pause && over) {
                deadline = now + stay_d;
            }
            if now >= deadline {
                break;
            }
            let sleep = (deadline - now).min(Duration::from_millis(32));
            cx.background_executor().timer(sleep).await;
        }
        const OUT_STEPS: u32 = 10;
        for step in (0..OUT_STEPS).rev() {
            if GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            let _ = cx.update(|_app: &mut App| {
                crate::win32::set_window_opacity(hwnd, step as f32 / OUT_STEPS as f32);
            });
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
        if GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        let _ = cx.update(|_app: &mut App| {
            if GEN.load(Ordering::SeqCst) == gen {
                crate::win32::hide_window(hwnd);
                VISIBLE.store(false, Ordering::SeqCst);
                WHEEL_ON.store(false, Ordering::SeqCst);
                crate::runlog::note("[osd] 淡出隐藏");
            }
        });
    })
    .detach();
}

impl Render for OsdView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(rt) = runtime() else {
            return div().size_full().into_any_element();
        };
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
        let fill_color = if is_volume && muted {
            rgba(0x8b8b8bff)
        } else {
            rgba(0x60cdffff)
        };
        let thumb_color = if is_volume && muted {
            rgba(0xd0d0d0ff)
        } else {
            rgba(0xffffffff)
        };

        let mut icon = div()
            .id("osd-icon")
            .flex_none()
            .size(px(ICON_BOX))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.));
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
                .size(px(22.))
                .flex_none()
                .text_color(rgba(0xf2f2f2ff)),
        );

        let fill_w = TRACK_W * percent / 100.0;
        let thumb_x = (fill_w - THUMB / 2.0).clamp(0.0, TRACK_W - THUMB);
        let mut slider = div()
            .id("osd-slider")
            .relative()
            .flex_none()
            .w(px(TRACK_W))
            .h(px(H))
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px((H - TRACK_H) / 2.0))
                    .w(px(TRACK_W))
                    .h(px(TRACK_H))
                    .rounded(px(TRACK_H / 2.0))
                    .bg(rgba(0x5a5a5aff)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px((H - TRACK_H) / 2.0))
                    .w(px(fill_w))
                    .h(px(TRACK_H))
                    .rounded(px(TRACK_H / 2.0))
                    .bg(fill_color),
            )
            .child(
                div()
                    .absolute()
                    .left(px(thumb_x))
                    .top(px((H - THUMB) / 2.0))
                    .size(px(THUMB))
                    .rounded(px(THUMB / 2.0))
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

        div()
            .id("osd-root")
            .size_full()
            .relative()
            .flex()
            .items_center()
            .px(px(PAD_X))
            .gap(px(GAP))
            .bg(rgba(0x2b2b2dff))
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
            .into_any_element()
    }
}
