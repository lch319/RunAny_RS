//! 独立的「快捷菜单」窗口：右键某个菜单项时弹的那种小列表。
//!
//! 为什么单独开一个窗口，而不是沿用主菜单那个：
//!
//! 主菜单是**单实例**的（一个 `MenuState` + 一组窗口），右键菜单以前是把它的
//! 内容换掉 —— 于是「置顶的菜单」会被右键菜单顶掉。用户要的是两个同时存在、
//! 互不干扰：置顶的那个留在原位，右键菜单另开一扇窗，不置顶、不抢前台，
//! 点自己外面就关自己。
//!
//! 这里的列表是**平的**（右键菜单本来也是平的），所以不需要级联、不需要
//! 窗口池，现开一扇窗就够。

use std::cell::RefCell;

use gpui::prelude::*;
use gpui::{
    div, px, size, AnyWindowHandle, App, Bounds, Context, IntoElement, MouseButton, Render,
    SharedString, Styled, Window, WindowBounds, WindowOptions,
};

use crate::menu::{MenuEntry, MenuItem};
use crate::theme;

const ROW_H: f32 = 26.0;
const PAD: f32 = 6.0;

/// 本窗口的 HWND。用原子而不是 thread_local：轮询跑在独立线程上，
/// thread_local 在别的线程里读到的是自己那份空的（之前就栽在这上面）。
static HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn hwnd_get() -> isize {
    HWND.load(std::sync::atomic::Ordering::Relaxed)
}

fn hwnd_set(value: isize) {
    HWND.store(value, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    static ENTRIES: RefCell<Vec<MenuItem>> = const { RefCell::new(Vec::new()) };
    static HOVER: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// 这次弹出用的尺寸（渲染时要照着画，否则 GPUI 会按内容重算，宽度对不上）
    static SIZE: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((220.0, 120.0)) };

    static WINDOW: std::cell::Cell<Option<gpui::AnyWindowHandle>> = const { std::cell::Cell::new(None) };
}

/// 弹一个独立的快捷菜单（列表是平的）。已经在显示就先关掉旧的。
pub fn open(entries: Vec<MenuEntry>, cx: &mut App) {
    let items: Vec<MenuItem> = entries
        .into_iter()
        .filter_map(|entry| match entry {
            MenuEntry::Item(item) => Some(item),
            _ => None,
        })
        .collect();
    if std::env::var_os("GPUI_MENU_DEBUG_QUICK").is_some() {
        eprintln!("[quick] 打开：{} 条", items.len());
    }
    if items.is_empty() {
        return;
    }
    close(cx);

    let rows = items.len();
    let height = rows as f32 * ROW_H + PAD * 2.0;
    crate::runlog::note(&format!(
        "[quick] 打开 {rows} 行，高 {height:.0} 光标所在显示器={:?}",
        crate::win32::monitor_rect_at_cursor()
    ));
    // 宽度按最长那条估：以前写死 220，长条目（「把选中的 1 个文件 / 文件夹加到这一项」）
    // 右边就被切掉了 —— 用户报的「右侧没显示完整」
    let text_px = |text: &str, ascii: f32, cjk: f32| -> f32 {
        text.chars()
            .map(|ch| if ch.is_ascii() { ascii } else { cjk })
            .sum()
    };
    let widest = items
        .iter()
        .map(|item| {
            let text_w = text_px(&item.label, 7.0, 12.5);
            // 右侧快捷键提示（Ctrl+C / F2 / Delete …）也要给够宽度
            let shortcut_w = item
                .shortcut
                .as_ref()
                .map(|shortcut| text_px(shortcut, 6.0, 11.0) + 14.0)
                .unwrap_or(0.0);
            text_w + shortcut_w + 14.0 + 8.0 + 20.0
        })
        .fold(0.0_f32, f32::max);
    let width = widest.clamp(180.0, 420.0).ceil();

    // 主菜单先冻住：右键菜单开着的时候它不该还能点、还能展开子菜单
    crate::popup::set_frozen(true);
    ENTRIES.with(|slot| *slot.borrow_mut() = items);
    SIZE.with(|slot| slot.set((width, height)));
    HOVER.with(|slot| slot.set(usize::MAX));

    let (cursor, screen, scale) = crate::cursor::anchor(cx);
    // 整块显示器（含任务栏）：托盘右键就发生在任务栏上，用工作区会把菜单挤上去
    let screen = crate::win32::monitor_rect_at_cursor()
        .map(|(left, top, width, height)| gpui::Bounds {
            origin: gpui::point(px(left as f32 / scale.max(0.01)), px(top as f32 / scale.max(0.01))),
            size: size(px(width as f32 / scale.max(0.01)), px(height as f32 / scale.max(0.01))),
        })
        .unwrap_or(screen);
    let mut x = f32::from(cursor.x);
    let mut y = f32::from(cursor.y);
    let screen_right = f32::from(screen.origin.x) + f32::from(screen.size.width);
    let screen_bottom = f32::from(screen.origin.y) + f32::from(screen.size.height);
    // 往右下弹，放不下就翻到左上（**夹到这块屏**，不是夹到 0：
    // 副屏在主屏左边时坐标是负的，`.max(0.0)` 会把菜单拽回主屏）
    let screen_left = f32::from(screen.origin.x);
    let screen_top = f32::from(screen.origin.y);
    if x + width > screen_right {
        x = (x - width).max(screen_left);
    }
    if y + height > screen_bottom {
        y = (y - height).max(screen_top);
    }

    let bounds = Bounds {
        origin: gpui::point(px(x), px(y)),
        size: size(px(width), px(height)),
    };
    let before = crate::win32::zed_window_handles();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            window_decorations: Some(gpui::WindowDecorations::Client),
            kind: gpui::WindowKind::PopUp,
            is_resizable: false,
            is_movable: false,
            window_min_size: Some(size(px(width), px(height))),
            focus: false,
            // **藏起来建、摆好再显示**：`window_bounds` 只是期望值，GPUI 走
            // `CW_USEDEFAULT` 建出来的窗口默认在主屏 —— 右键菜单会跑到主屏上
            // （用户报的「右键菜单位置还是错的，显示在主屏」）。
            show: false,
            // **透明清屏**（不是 Opaque）：Opaque 时 GPUI 用白色清屏，窗口比内容
            // 多出几个像素（高 DPI / 副屏下客户区略大）时会在右边 / 底下露出白条，
            // 圆角抗锯齿也会混进白色。清成透明后多余处 / 圆角外都是真透明。
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        |_window, cx| cx.new(QuickMenu::new),
    );
    let handle = match opened {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("[quick] 开窗失败：{err:?}");
            return;
        }
    };
    WINDOW.with(|slot| slot.set(Some(gpui::AnyWindowHandle::from(handle))));
    // 用「创建前后差集」拿到这扇窗的 HWND（和菜单窗口池同一套办法）
    let hwnd = crate::win32::zed_window_handles()
        .into_iter()
        .find(|candidate| !before.contains(candidate));
    if let Some(hwnd) = hwnd {
        hwnd_set(hwnd);
        if crate::settings::read(|settings| settings.menu_no_focus) {
            crate::win32::set_no_activate(hwnd, true);
        }
        // 圆角是**窗口裁剪区域**实现的（不是 GPUI 的 rounded）：
        // 不设就成了直角方块，和主菜单放一起看着像另一个软件
        crate::win32::set_rounded_corners(hwnd, scale);
        // 位置 / 尺寸一律按**光标所在那块屏**的 DPI（`cursor::anchor` 的 `scale`，
        // 来自 `GetDpiForMonitor`，这个才准）落下去。
        //
        // **别再读这扇窗自己的 `scale_factor_of_hwnd`（GetDpiForWindow）**：
        // 它刚在主屏藏着建出来，这个值一直报主屏的比例（主屏 1.5、副屏 1.0），
        // 拿它当「真实 DPI」会连环出错：
        //   - 按 real 再 move 一次：坐标乘了两遍 1.5 → 菜单整体错位（x=-699 变 -1048）；
        //   - GPUI 内部 scale 也正好是 1.5，跟这个假 real 判等 → `sync_scale_factor`
        //     被跳过，客户区按 1.5 算，右边 / 底部露出一圈白底（Opaque 清屏色）；
        //   - 圆角、区域裁剪也全是错比例。
        // 所以：只算一次位置（用 scale），GPUI 内部无脑对齐到 scale。
        crate::win32::move_window(
            hwnd,
            crate::win32::px_to_physical(x, scale),
            crate::win32::px_to_physical(y, scale),
        );
        let gpui_before = handle
            .update(cx, |_view, window, _cx| window.scale_factor())
            .unwrap_or(scale);
        if (gpui_before - scale).abs() > 0.01 {
            let _ = handle.update(cx, |_view, window, _cx| window.sync_scale_factor(scale));
        }
        let gpui_scale = handle
            .update(cx, |_view, window, _cx| window.scale_factor())
            .unwrap_or(scale);
        crate::runlog::note(&format!(
            "[quick] 定位 x={x:.0} y={y:.0} {width:.0}x{height:.0} scale={scale} gpui={gpui_before}->{gpui_scale} hwnd={hwnd:x}"
        ));
        // 客户区按光标屏比例同步改好（不能用 `fit_client_size`：它会优先读窗口自己的
        // GetDpiForWindow，那个还是旧屏的 1.5，会把窗口放大 1.5 倍）
        crate::win32::fit_client_size_at(hwnd, width, height, scale);
        // 尺寸落好之后再设圆角/边框（区域裁剪按当时客户区算，先设会被旧尺寸带偏）
        let _ = handle.update(cx, |_view, window, _cx| {
            window.resize(size(px(width), px(height)));
        });
        crate::win32::set_rounded_corners(hwnd, scale);
        let _ = crate::win32::set_window_border(hwnd, None, 0);
        // **先在 alpha=0 下显示、刷出一帧再恢复不透明度**：GPUI 的 DirectComposition
        // 交换链在第一次合成前还没有画面，直接显示会在副屏上闪一下黑框
        // （用户反馈）。和主菜单 place/settle_frame 的「先透明 → 画好 → 再显示」
        // 同一套做法。
        crate::win32::set_window_opacity(hwnd, 0.0);
        crate::win32::show_window(hwnd);
        // 主菜单本身是 TOPMOST，右键菜单不跟着置顶就会被它盖住（用户报的
        // 「右键菜单被置顶菜单挡住」）。这里也设 TOPMOST —— 但**不**代表「钉住」，
        // 它照样点外面就关。
        let _ = crate::win32::set_topmost(hwnd, "on");
        // 刷第一帧（16ms）→ 恢复不透明度 → 再刷一帧（等异步 resize 落地）
        let any: AnyWindowHandle = handle.into();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(16))
                .await;
            let _ = cx.update(|app| {
                let _ = any.update(app, |_, window, _| window.refresh());
                crate::win32::set_window_opacity(hwnd, crate::layout::menu_opacity());
            });
            cx.background_executor()
                .timer(std::time::Duration::from_millis(32))
                .await;
            let _ = cx.update(|app| {
                let _ = any.update(app, |_, window, _| window.refresh());
            });
        })
        .detach();
    }

    // 点自己外面就关：用**独立线程**轮询，全程不碰 App。
    //
    // 以前用 `cx.spawn` + `cx.update`：GPUI 的 executor 是在 App 借用期间被 poll 的，
    // 任务里再 `cx.update` 就是重入借用 → `RefCell already borrowed` 直接崩
    // （用户报的「点条目闪退」就是这个）。
    {
        // HWND 在 render 里才拿得到：这里先起线程，等它出现
        let _ = hwnd;
        std::thread::spawn(move || {
            // 等 render 把 HWND 填进来（最多 3 秒）
            let mut hwnd = 0;
            for _ in 0..60 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                hwnd = hwnd_get();
                if hwnd != 0 {
                    break;
                }
            }
            if hwnd == 0 {
                eprintln!("[quick] 一直没拿到自己的 HWND，放弃监视");
                return;
            }
            // 前 220ms 不算：右键那一下的点击计数不能当成「点走了」
            std::thread::sleep(std::time::Duration::from_millis(220));
            let mut clicks = crate::win32::click_tick();
            let mut tick = 0u32;
            loop {
                // 点外面要立刻收：16ms 看一次点击计数；把右键小窗抬回最前
                // 不用这么勤（每 4 拍 ≈ 64ms 一次就够，免得白烧 CPU / 抢 z 序）
                std::thread::sleep(std::time::Duration::from_millis(16));
                if !crate::win32::window_alive(hwnd) {
                    crate::popup::set_frozen(false);
                    return;
                }
                tick = tick.wrapping_add(1);
                if tick % 4 == 0 {
                    // 主菜单每次 sync 都会把自己 SetWindowPos 到 TOPMOST 最前，
                    // 会把右键小窗压下去。这里定期把它抬回来（很便宜）。
                    let _ = crate::win32::set_topmost(hwnd, "on");
                    crate::win32::bring_to_front(hwnd);
                }
                let now = crate::win32::click_tick();
                if now != clicks {
                    if !crate::win32::cursor_over_hwnd(hwnd) {
                        // 点在主菜单自己的地盘里（空白处 / 搜索框 / 顶部快捷栏）：
                        // **只收右键小窗**，主菜单留着 —— 以前这里一律
                        // `request_close()`，于是点主菜单任何位置整个菜单都没了。
                        if crate::win32::cursor_over_self() {
                            crate::quick_menu::close_raw();
                            return;
                        }
                        // 点到真外面了：两个一起收（主菜单是冻结状态，
                        // 光靠它自己那条循环判不出来）
                        crate::popup::request_close();
                        crate::quick_menu::close_raw();
                        return;
                    }
                    clicks = now;
                }
            }
        });
    }
}

/// 关掉（不碰 App：任何线程都能调）。
pub fn close_raw() {
    crate::popup::set_frozen(false);
    let hwnd = hwnd_get();
    hwnd_set(0);
    WINDOW.with(|slot| slot.replace(None));
    if hwnd != 0 && crate::win32::window_alive(hwnd) {
        // 交给窗口自己关（GPUI 收 WM_CLOSE 会走它自己的清理）
        crate::win32::post_close(hwnd);
    }
}

/// 右键小窗的 HWND（没开着 = 0）。主菜单的「失焦就关」要靠它把
/// 这扇窗也算成「自己人」，否则右键菜单一开、主菜单就判定失焦把自己收了。
pub fn hwnd() -> isize {
    hwnd_get()
}

/// 右键小窗现在开着吗。
pub fn is_open() -> bool {
    let hwnd = hwnd_get();
    hwnd != 0 && crate::win32::window_alive(hwnd)
}

/// 光标是不是落在右键小窗上。
pub fn cursor_over() -> bool {
    let hwnd = hwnd_get();
    hwnd != 0 && crate::win32::cursor_over_hwnd(hwnd)
}

/// 把右键小窗重新抬到最前（主菜单展开子菜单时会被盖住）。
pub fn raise_if_open() {
    let hwnd = hwnd_get();
    if hwnd != 0 {
        let _ = crate::win32::set_topmost(hwnd, "on");
        crate::win32::bring_to_front(hwnd);
    }
}

/// 关掉（如果开着）。
pub fn close(cx: &mut App) {
    let _ = cx;
    close_raw();
}

pub struct QuickMenu;

impl QuickMenu {
    fn new(cx: &mut Context<Self>) -> Self {
        // 建好之后把 HWND 记下来（GPUI 不暴露裸句柄，用前后差集拿）
        let _ = cx;
        Self
    }
}

impl Render for QuickMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // HWND 直接从窗口对象拿（稳定），顺便把圆角 / 置顶 / 前台一次做完
        if let Some(hwnd) = crate::win32::hwnd_of(window) {
            if hwnd_get() != hwnd {
                hwnd_set(hwnd);
                let scale = window.scale_factor();
                crate::win32::set_rounded_corners(hwnd, scale);
                if crate::settings::read(|settings| settings.menu_no_focus) {
                    crate::win32::set_no_activate(hwnd, true);
                }
                let _ = crate::win32::set_topmost(hwnd, "on");
                crate::win32::bring_to_front(hwnd);
            }
        }
        let items = ENTRIES.with(|slot| slot.borrow().clone());
        let (width, height) = SIZE.with(|slot| slot.get());
        let mut list = div()
            .w(px(width))
            .h(px(height))
            .flex()
            .flex_col()
            .p(px(PAD))
            .bg(theme::surface_elevated())
            .border_1()
            .border_color(theme::border())
            .rounded(px(crate::layout::radius()));

        for (index, item) in items.into_iter().enumerate() {

            let id = item.id.clone();
            let label = item.label.clone();
            let label_for_click = label.clone();
            let shortcut = item.shortcut.clone();
            let mut row = div()
                .id(SharedString::from(format!("quick-{index}")))
                .h(px(ROW_H))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(theme::text_primary())
                // 纯样式悬停：这是 NOACTIVATE 窗口，靠状态 + notify 会闪
                .hover(|style| style.bg(theme::row_selected()))
                .on_click(cx.listener(move |_this, _: &gpui::ClickEvent, _window, cx| {
                    // 两件事都必须**推迟到本帧结束**再做：
                    // 在窗口自己的点击回调里直接 remove_window / 改设置，GPUI 会
                    // 报 `RefCell already borrowed`（这就是「点条目闪退」的真因）。
                    // 先关窗，再执行命令（defer 按顺序跑）。
                    let id = id.clone();
                    let label = label_for_click.clone();
                    // 两件事都丢到本帧之后：先关窗，再执行命令
                    cx.defer(|_cx| crate::quick_menu::close_raw());
                    cx.defer(move |cx| crate::popup::run_entry(id, label, cx));
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(label),
                );
            if let Some(shortcut) = shortcut {
                row = row.child(
                    div()
                        .flex_none()
                        .ml(px(12.))
                        .text_size(px(10.5))
                        .text_color(theme::ui_text_tertiary())
                        .child(shortcut),
                );
            }
            list = list.child(row);
        }

        list
    }
}
