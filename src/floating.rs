//! 桌面悬浮按钮（类似 Quicker 的「悬浮动作」）。
//!
//! 从菜单项的右键菜单里「悬浮为桌面按钮」：那一项就变成一个单独的小窗，
//! 一直置顶在桌面上，点一下执行它，拖动可以挪位置，右键可以收回。
//!
//! 为什么不用 gpui 自己记位置：整套菜单窗口都是「池化 + 手动 SetWindowPos」，
//! gpui 的 bounds 跟真实位置是脱钩的，所以这里所有移动都走 `win32::move_window_to`，
//! 位置自己存进设置（逻辑像素），下次启动按存的位置摆回去。

use gpui::prelude::*;
use gpui::{
    div, px, size, AnyWindowHandle, App, Bounds, Context, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, SharedString, Window,
    WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};

use crate::settings::{self, FloatingButton};

const WIDTH: f32 = 126.0;
const HEIGHT: f32 = 60.0;
/// 移动超过这个距离就算「拖动」，不算点击
const DRAG_SLOP: f32 = 3.0;

thread_local! {
    /// 已经开着的那几个（窗口句柄 → 对应哪一项）
    static OPEN: std::cell::RefCell<Vec<(String, AnyWindowHandle)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct FloatingView {
    item_id: String,
    label: String,
    badge: Option<String>,
    hwnd: isize,
    /// 拖动：按下那一刻的（鼠标屏幕坐标, 窗口左上角）
    dragging: Option<(Point<Pixels>, (i32, i32))>,
    /// 这次按下已经挪动过（松手时不该再当点击）
    moved: bool,
}

impl Render for FloatingView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self.label.clone();
        let badge = self.badge.clone();
        div()
            .id(SharedString::from(format!("float-{}", self.item_id)))
            .relative()
            .size_full()
            .rounded(px(10.0))
            .bg(crate::theme::surface_elevated())
            .border_1()
            .border_color(crate::theme::border_strong())
            .cursor_pointer()
            .hover(|style| style.bg(crate::theme::surface_hover()))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(2.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match badge {
                        Some(badge) if !badge.trim().is_empty() => crate::icon::render(
                            &SharedString::from(badge),
                            18.0,
                            crate::theme::text_primary(),
                        ),
                        _ => div()
                            .text_size(px(14.0))
                            .text_color(crate::theme::accent())
                            .child({
                                let first = label.chars().next().unwrap_or('·');
                                first.to_string()
                            })
                            .into_any_element(),
                    }),
            )
            .child(
                div()
                    .max_w(px(WIDTH - 12.0))
                    .overflow_hidden()
                    .text_size(px(10.5))
                    .text_color(crate::theme::ui_text_secondary())
                    .child(label),
            )
            // 左键：点一下执行（先判断是不是拖动）
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, _cx| {
                    let origin = crate::win32::window_rect(this.hwnd)
                        .map(|(l, t, _, _)| (l, t))
                        .unwrap_or((0, 0));
                    this.dragging = Some((event.position, origin));
                    this.moved = false;
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, _cx| {
                let Some((start, origin)) = this.dragging else {
                    return;
                };
                let dx = f32::from(event.position.x - start.x);
                let dy = f32::from(event.position.y - start.y);
                if !this.moved && dx.abs() < DRAG_SLOP && dy.abs() < DRAG_SLOP {
                    return;
                }
                this.moved = true;
                if let Some((_, _, w, h)) = crate::win32::window_rect(this.hwnd) {
                    crate::win32::move_window_to(
                        this.hwnd,
                        (
                            origin.0 + dx.round() as i32,
                            origin.1 + dy.round() as i32,
                            w,
                            h,
                        ),
                    );
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    let moved = this.moved;
                    this.dragging = None;
                    this.moved = false;
                    if moved {
                        this.save_position(cx);
                        return;
                    }
                    let id = this.item_id.clone();
                    let label = this.label.clone();
                    crate::popup::run_entry(
                        SharedString::from(id),
                        SharedString::from(label),
                        cx,
                    );
                }),
            )
            // 右键：收掉这个悬浮按钮（也从设置里删掉）
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    let id = this.item_id.clone();
                    settings::update(cx, |settings| {
                        settings.floating.retain(|button| button.id != id);
                    });
                    window.remove_window();
                }),
            )
    }
}

impl FloatingView {
    fn save_position(&mut self, cx: &mut App) {
        let Some((left, top, _, _)) = crate::win32::window_rect(self.hwnd) else {
            return;
        };
        let scale = 1.0_f32;
        let id = self.item_id.clone();
        settings::update(cx, |settings| {
            if let Some(button) = settings.floating.iter_mut().find(|b| b.id == id) {
                button.x = left as f32 / scale;
                button.y = top as f32 / scale;
            }
        });
    }
}

/// 把某一项悬浮到桌面上（已经在悬浮就只把它抬起来）。
pub fn add(item_id: &str, cx: &mut App) {
    if OPEN.with(|slot| slot.borrow().iter().any(|(id, _)| id == item_id)) {
        raise_all();
        return;
    }
    let Some((label, badge)) = settings::read(|settings| {
        settings
            .find_path(item_id)
            .and_then(|path| {
                settings.node(&path).map(|node| {
                    let badge = node.badge.trim().to_string();
                    (
                        node.label.clone(),
                        if badge.is_empty() { None } else { Some(badge) },
                    )
                })
            })
    }) else {
        return;
    };
    // 存一份位置（第一次就落在光标附近）
    let (cursor, _screen, scale) = crate::cursor::anchor(cx);
    let cursor_x = f32::from(cursor.x);
    let cursor_y = f32::from(cursor.y);
    if !settings::read(|settings| settings.floating.iter().any(|b| b.id == item_id)) {
        settings::update(cx, |settings| {
            settings.floating.push(FloatingButton {
                id: item_id.to_string(),
                x: cursor_x,
                y: cursor_y,
            });
        });
    }
    let (x, y) = settings::read(|settings| {
        settings
            .floating
            .iter()
            .find(|b| b.id == item_id)
            .map(|b| (b.x, b.y))
            .unwrap_or((cursor_x, cursor_y))
    });
    spawn(item_id.to_string(), label, badge, x, y, scale, cx);
}

fn spawn(
    item_id: String,
    label: String,
    badge: Option<String>,
    x: f32,
    y: f32,
    scale: f32,
    cx: &mut App,
) {
    let bounds = Bounds::new(
        Point::new(gpui::px(x), gpui::px(y)),
        size(gpui::px(WIDTH), gpui::px(HEIGHT)),
    );
    let before = crate::win32::zed_window_handles();
    // 后面还要用 id 记账，先留一份（闭包里那个是 move 进去的）
    let keep_id = item_id.clone();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            window_decorations: Some(WindowDecorations::Client),
            kind: WindowKind::PopUp,
            focus: false,
            show: true,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |_window, cx| {
            cx.new(|_cx| FloatingView {
                item_id: item_id.clone(),
                label: label.clone(),
                badge: badge.clone(),
                hwnd: 0,
                dragging: None,
                moved: false,
            })
        },
    );
    let Ok(handle) = opened else {
        return;
    };
    let hwnd = crate::win32::zed_window_handles()
        .into_iter()
        .find(|candidate| !before.contains(candidate))
        .unwrap_or(0);
    if hwnd != 0 {
        crate::win32::set_rounded_corners(hwnd, scale);
        let _ = crate::win32::set_topmost(hwnd, "on");
        crate::win32::set_no_activate(hwnd, false);
        crate::win32::move_window_to(
            hwnd,
            (
                (x * scale) as i32,
                (y * scale) as i32,
                (WIDTH * scale) as i32,
                (HEIGHT * scale) as i32,
            ),
        );
        handle
            .update(cx, |view, _window, cx| {
                view.hwnd = hwnd;
                cx.notify();
            })
            .ok();
    }
    let any: AnyWindowHandle = handle.into();
    OPEN.with(|slot| slot.borrow_mut().push((keep_id, any)));
}

/// 启动时把设置里存着的悬浮按钮都摆出来。
pub fn restore_all(cx: &mut App) {
    let buttons = settings::read(|settings| settings.floating.clone());
    let (_cursor, _screen, scale) = crate::cursor::anchor(cx);
    for button in buttons {
        let Some((label, badge)) = settings::read(|settings| {
            settings
                .find_path(&button.id)
                .and_then(|path| {
                    settings.node(&path).map(|node| {
                        let badge = node.badge.trim().to_string();
                        (
                            node.label.clone(),
                            if badge.is_empty() { None } else { Some(badge) },
                        )
                    })
                })
        }) else {
            continue;
        };
        spawn(button.id, label, badge, button.x, button.y, scale, cx);
    }
}

/// 把悬浮按钮重新抬到最前（菜单置顶后会被压住）。
pub fn raise_all() {
    for (_, handle) in OPEN.with(|slot| slot.borrow().clone()) {
        let _ = handle;
    }
    // 桌面按钮是置顶的，主菜单也是置顶的：谁后抬谁在上。
    // 菜单每次 sync 都会把自己抬到最前，这里在菜单关闭时把按钮抬回来。
    for hwnd in crate::win32::zed_window_handles() {
        let _ = crate::win32::set_topmost(hwnd, "on");
    }
}

/// 现在有几个悬浮按钮开着。
pub fn count() -> usize {
    OPEN.with(|slot| slot.borrow().len())
}

