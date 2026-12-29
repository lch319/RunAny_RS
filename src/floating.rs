//! 桌面悬浮按钮（类似 Quicker 的「悬浮动作」）。
//!
//! 菜单项右键「悬浮为桌面按钮」→ 那一项变成桌面上一枚**正方形**小按钮：
//! 一直置顶在桌面，点一下执行，拖动挪位置，右键出一个小菜单（执行 / 编辑 /
//! 复制名称 / 大一点 / 小一点 / 关闭）。
//!
//! 几何全部走 `win32::move_window_to`：这套窗口是手动摆的，gpui 记的 bounds
//! 跟真实位置脱钩。位置、尺寸都存进 `settings.floating`，重启按存的摆回来。

use gpui::prelude::*;
use gpui::{
    div, px, AnyWindowHandle, App, Bounds, Context, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, SharedString, Window, WindowBounds,
    WindowDecorations, WindowKind, WindowOptions,
};

use crate::settings::{self, FloatingButton};

/// 默认边长（逻辑像素）
pub const DEFAULT_SIZE: f32 = 64.0;
const MIN_SIZE: f32 = 40.0;
const MAX_SIZE: f32 = 160.0;
/// 位移不超过这个值就当「点击」（用户要的 2px）
const CLICK_SLOP: f32 = 2.0;

thread_local! {
    static OPEN: std::cell::RefCell<Vec<Open>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 跨线程的句柄表（看门狗线程读它，定期把按钮抬回置顶层）。
static HWNDS: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());
static WATCHDOG: std::sync::Once = std::sync::Once::new();
/// 检查间隔（毫秒，0 = 不检查）。主线程改设置时刷新，看门狗线程读它。
static INTERVAL_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1000);

/// 设置改了就同步一次间隔。
pub fn refresh_interval() {
    let ms = settings::read(|settings| settings.floating_topmost_ms);
    INTERVAL_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

fn sync_hwnds() {
    let list: Vec<isize> = OPEN.with(|slot| slot.borrow().iter().map(|o| o.hwnd).collect());
    if let Ok(mut slot) = HWNDS.lock() {
        *slot = list;
    }
}

/// 每隔 1 秒把悬浮按钮重新抬到置顶层最前。
///
/// 别的程序也有置顶窗口时（播放器、悬浮工具、某些输入法），它们的置顶窗
/// 后出现就会盖住我们的按钮 —— 菜单是靠「每次 sync 都抬一次」解决的，
/// 悬浮按钮没有 sync，所以给它一个常驻的小看门狗。全是 Win32 调用，不碰 App。
fn start_watchdog() {
    WATCHDOG.call_once(|| {
        std::thread::spawn(|| loop {
            let ms = INTERVAL_MS.load(std::sync::atomic::Ordering::Relaxed);
            // 0 = 用户关掉了「保持最前」，慢慢转就行（别空转烧 CPU）
            std::thread::sleep(std::time::Duration::from_millis(if ms == 0 {
                1000
            } else {
                ms.clamp(100, 10_000) as u64
            }));
            if ms == 0 {
                continue;
            }
            // 菜单 / 右键小窗开着时不抬：按钮是置顶层，抬上去会盖住菜单，
            // 表现就是「右键按钮时按钮一直闪、挡住右键菜单」。
            if crate::popup::is_open_flag() || crate::quick_menu::is_open() {
                continue;
            }
            let list = HWNDS.lock().map(|slot| slot.clone()).unwrap_or_default();
            for hwnd in list {
                if hwnd == 0 || !crate::win32::window_alive(hwnd) {
                    continue;
                }
                // 光标正停在按钮上：别动它（`SetWindowPos` 会让 GPUI 重发
                // hover(false)/hover(true)，悬停提示的等待被反复取消，
                // 于是「有时候移上去不显示」）
                if crate::win32::cursor_over_hwnd(hwnd) {
                    continue;
                }
                let _ = crate::win32::set_topmost(hwnd, "on");
            }
        });
    });
}

struct Open {
    id: String,
    hwnd: isize,
    handle: AnyWindowHandle,
}

struct FloatingView {
    item_id: String,
    label: String,
    badge: Option<String>,
    hwnd: isize,
    size: f32,
    /// 目标屏的真实 DPI（`GetDpiForMonitor`，add / 拖动保存时记下）。
    /// 裁剪与圆角按它算，别再问窗口自己的 GetDpiForWindow（多屏下可能是旧屏的）。
    scale: f32,
    /// 按下那一刻的鼠标位置（判断「是否只是点了一下」）
    pressed_at: Option<Point<Pixels>>,
    /// 按下那一刻的修饰键（松手时用来判断「是不是按住 Ctrl 点的」）
    pressed_mods: Option<gpui::Modifiers>,
    /// 已交给系统拖动（这时候松手不再算点击）
    dragging_window: bool,
    /// 上一次按哪个尺寸设的区域裁剪（尺寸一变就得重设，否则只露出一个角）
    applied: Option<(u32, u32)>,
    /// 上一次设区域裁剪时用的圆角（圆角设置一改也要重设）
    applied_radius: f32,
    /// 上一次套到窗口上的不透明度（设置一改就重设；-1 = 还没套过）
    applied_opacity: f32,
    /// 左键按下那一刻「按住键点击」命中的功能项（松手且没拖动时执行）。
    custom_click: Option<settings::ItemSetting>,
    /// 单独设置接管但没命中、且没开共存模式：这次点击吞掉，不走普通点击 / 全局手势。
    custom_click_swallow: bool,
}

/// 悬浮按钮圆角（逻辑像素）：取设置里的值，夹到 0 ~ 边长的一半。
fn button_radius(size: f32) -> f32 {
    settings::read(|settings| settings.floating_radius)
        .clamp(0.0, (size.max(MIN_SIZE) * 0.5).max(0.0))
}

/// 按圆角裁窗口区域：半径 > 0 用圆角矩形区域；0 = 直角（把区域清掉恢复矩形）。
fn apply_radius(hwnd: isize, radius: f32, scale: f32) {
    if radius > 0.01 {
        crate::win32::clip_round_region(hwnd, radius, scale);
    } else {
        crate::win32::clear_window_region(hwnd);
    }
}

impl Render for FloatingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = self.size.max(MIN_SIZE);
        // 圆角可自定义（设置 → 行为 → 悬浮按钮「圆角」）
        let radius = button_radius(size);
        // 窗口尺寸 / 圆角变了就重设区域裁剪：OS 的区域裁剪是按**当时的客户区**算的，
        // 尺寸一变（拖动 / 改大小 / gpui 重排）不重设，整个窗口就只剩一个角能看见。
        if self.hwnd != 0 {
            let viewport = window.viewport_size();
            let key = (
                f32::from(viewport.width).round() as u32,
                f32::from(viewport.height).round() as u32,
            );
            let radius_changed = (self.applied_radius - radius).abs() > 0.01;
            if (self.applied != Some(key) || radius_changed) && key.0 > 0 && key.1 > 0 {
                let scale = if self.scale > 0.0 {
                    self.scale
                } else {
                    crate::win32::scale_factor_of_hwnd(self.hwnd).unwrap_or(1.0)
                };
                // 关掉 Win11 DWM 的固定圆角：按钮的自定义圆角全靠窗口区域裁剪 +
                // GPUI 画的圆角，DWM 的固定半径只会把形状搅乱（还会清掉区域）。
                crate::win32::disable_dwm_round_corners(self.hwnd);
                // 尺寸一变，之前的区域裁剪就失效了（区域不跟着缩放）——
                // 不重设的话四个角又会露白（用户截图里那个白角）
                apply_radius(self.hwnd, radius, scale);
                // Win11 的 DWM 会在顶层窗口周围描一圈可见边框（暗色模式下像套了个灰框），
                // 颜色设 NONE + 粗细 0 关掉它（Win10 上无效，无害）
                let _ = crate::win32::set_window_border(self.hwnd, None, 0);
                self.applied = Some(key);
                self.applied_radius = radius;
            }
        }
        // 不透明度（设置 → 外观 → 悬浮按钮 → 不透明度）：改了实时套到窗口上
        let opacity = settings::read(|settings| settings.floating_opacity)
            .clamp(0.2, 1.0);
        if self.hwnd != 0 && (self.applied_opacity - opacity).abs() > 0.004 {
            crate::win32::set_window_opacity(self.hwnd, opacity);
            self.applied_opacity = opacity;
        }
        let label_size = (size * 0.17).clamp(9.0, 15.0);
        let icon_size = (size * 0.32).clamp(14.0, 44.0);
        let label = self.label.clone();
        let glyph = match self.badge.clone() {
            Some(badge) if !badge.trim().is_empty() => crate::icon::render(
                &SharedString::from(badge),
                icon_size,
                crate::theme::text_primary(),
            ),
            _ => {
                let first = label.chars().next().unwrap_or('·').to_string();
                div()
                    .text_size(px(icon_size * 0.92))
                    .text_color(crate::theme::accent())
                    .child(first)
                    .into_any_element()
            }
        };
        div()
            .id(SharedString::from(format!("float-{}", self.item_id)))
            .relative()
            .size_full()
            .rounded(px(radius))
            .bg(crate::theme::surface_elevated())
            .border_1()
            // 边框用最**弱**的那一档：以前用 border_strong，暗色模式下就是一圈
            // 明显的浅色描边，看起来像给按钮镶了个亮边（用户以为是我们故意设计的）
            .border_color(crate::theme::border())
            .cursor_pointer()
            // 悬停不要用 `surface_hover`：那是给菜单行用的高亮，暗色下偏白，
            // 会把图标和文字糊掉。这里压暗一档，文字反而更清楚。
            .hover(|style| style.bg(crate::theme::surface_sunken()))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(1.0))
            .child(glyph)
            .child(
                div()
                    .w(px((size - 6.0).max(10.0)))
                    .overflow_hidden()
                    .text_size(px(label_size))
                    .text_color(crate::theme::text_primary())
                    .text_center()
                    .text_ellipsis()
                    .child(label),
            )
            // ---- 左键：拖动 / 点击（位移 ≤ 2px 算点击）
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, _cx| {
                    this.pressed_at = Some(event.position);
                    this.dragging_window = false;
                    // 按住 Ctrl / Shift / Alt 点按钮 = 执行右键菜单里指定的那一条
                    this.pressed_mods = Some(event.modifiers);
                    // 单独设置了「按住键点击」：按下这一刻就按住的键判好，松手（没拖动）才执行。
                    // 没命中时看「共存模式」：开着就继续走普通点击 / 全局手势，关掉就吞掉这次点击。
                    this.custom_click = None;
                    this.custom_click_swallow = false;
                    match this.match_custom_click() {
                        Some(Some(item)) => this.custom_click = Some(item),
                        Some(None) => {
                            this.custom_click_swallow =
                                !settings::read(|settings| settings.click_coexist);
                        }
                        None => {}
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                let Some(start) = this.pressed_at else {
                    // 启动时指针就压在按钮上：窗口刚出现那一下的悬停被启动保护
                    // 压掉了，鼠标真的动了之后按正常悬停补上提示
                    if crate::tooltip::startup_pending() {
                        crate::tooltip::schedule(cx, &this.item_id);
                    }
                    return;
                };
                if this.dragging_window {
                    return;
                }
                let dx = f32::from(event.position.x - start.x);
                let dy = f32::from(event.position.y - start.y);
                let slop = crate::settings::read(|settings| settings.floating_click_slop)
                    .clamp(0.0, 20.0);
                if dx.abs() <= slop && dy.abs() <= slop {
                    return;
                }
                // 超过 2px：交给系统拖窗口（`WM_NCLBUTTONDOWN` + `HTCAPTION`）。
                // 手写 SetWindowPos 会让 gpui 的 viewport 和真实客户区错位，
                // 表现就是拖动时按钮「抽搐」、背景消失只剩一个角。
                this.dragging_window = true;
                window.start_window_move();
                schedule_save(this.item_id.clone(), cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    let dragged = this.dragging_window;
                    this.pressed_at = None;
                    this.dragging_window = false;
                    let custom_click = this.custom_click.take();
                    let custom_swallow = std::mem::take(&mut this.custom_click_swallow);
                    if dragged {
                        this.save_position(cx);
                        return;
                    }
                    // 单独设置了「按住键点击」并命中：执行对应功能项，不再走普通点击 / 全局手势
                    if let Some(item) = custom_click {
                        crate::popup::run_click_function(item, cx);
                        return;
                    }
                    // 单独设置没命中 + 没开共存模式：这次点击什么都不做
                    if custom_swallow {
                        return;
                    }
                    let id = this.item_id.clone();
                    // 手势优先：按住 Ctrl / Shift / Alt 点按钮 → 执行右键菜单里指定的那条
                    if let Some(command) = this.gesture_command(true) {
                        let label = this.label.clone();
                        crate::popup::finish(
                            SharedString::from(format!("__ctx:{command}:{id}")),
                            SharedString::from(label),
                            Vec::new(),
                            cx,
                        );
                        return;
                    }
                    // 悬浮的是**子菜单**：点它直接展开那一支（不显示父项、不执行）
                    if is_branch(&id) {
                        // 先抓一次选中内容（点按钮时前台还是用户那个程序，
                        // 抓得到），再让菜单**复用**这份 —— 以前直接开子菜单，
                        // 菜单里的 {selection} 是空的（用户实测）。
                        // 光标停在按钮上，`selection_target()` 会指向我们自己 ——
                        // 明确用「最近一个别人家的前台窗口」来收复制键
                        let target = crate::win32::last_foreign_foreground();
                        let captured = if target != 0 {
                            crate::selection::capture_quick_at(target)
                        } else {
                            crate::selection::capture_quick()
                        };
                        // 抓到了才让菜单**复用**这份；没抓到就走普通路径让它自己再试一次
                        if captured.is_some() {
                            crate::popup::open_submenu_keeping_selection(cx, &id);
                        } else {
                            crate::popup::open_submenu(cx, &id);
                        }
                        return;
                    }
                    let label = this.label.clone();
                    // 跨配置的按钮 id 是 `配置名::项id`：`run_entry` 只在当前树里按 id 找，
                    // 找不到就"什么也不做"（用户报的左键没反应）。
                    // 这种交给 `run`，它知道去对应配置的文件里取动作。
                    if id.contains("::") {
                        crate::runlog::note(&format!("[float] 左键执行 {id}"));
                        crate::floating::run(&id, cx);
                        return;
                    }
                    crate::popup::run_entry(SharedString::from(id), SharedString::from(label), cx);
                }),
            )
            // ---- 悬停：弹和主菜单同款的提示卡（备注 / 路径 / 快捷键都在里面）
            .on_hover(cx.listener(|this, hovered, _window, cx| {
                // 进入时排一次；离开时**只在光标真的不在按钮上**才撤掉等待。
                // 看门狗 / 重绘会让 GPUI 补发一对 hover(false)+hover(true)，
                // 那种假离开（光标还在按钮上）不能取消，否则永远等不到提示。
                // 真离开还留着等待的话，延迟到点会按新光标位置弹到别处去。
                if *hovered {
                    crate::tooltip::schedule(cx, &this.item_id);
                } else if this.hwnd == 0
                    || !crate::win32::cursor_over_hwnd(this.hwnd)
                {
                    crate::tooltip::cancel(cx, &this.item_id);
                }
            }))
            // ---- 中键：单独设置了「按住键点击」且写了中键 → 执行对应功能项；
            //      否则按设置里的手势命令执行（没配就什么都不做）
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    match this.fire_custom_mouse_click(4, cx) {
                        Some(true) => return,
                        Some(false)
                            if !settings::read(|settings| settings.click_coexist) =>
                        {
                            return;
                        }
                        _ => {}
                    }
                    let command = this.gesture_command(false);
                    crate::runlog::note(&format!(
                        "[float] 中键命令={command:?} 按钮={}",
                        this.item_id
                    ));
                    let Some(command) = command else {
                        return;
                    };
                    let id = this.item_id.clone();
                    let label = this.label.clone();
                    crate::popup::finish(
                        SharedString::from(format!("__ctx:{command}:{id}")),
                        SharedString::from(label),
                        Vec::new(),
                        cx,
                    );
                }),
            )
            // ---- 鼠标侧键：单独设置里写了对应侧键（XButton1 / XButton2）就直接触发
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.fire_custom_mouse_click(5, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.fire_custom_mouse_click(6, cx);
                }),
            )
            // ---- 右键：单独设置里写了右键绑定就直接触发，否则弹快捷菜单
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    if this.fire_custom_mouse_click(2, cx) == Some(true) {
                        return;
                    }
                    let id = this.item_id.clone();
                    open_menu(&id, cx);
                }),
            )
    }
}

/// 悬浮按钮对应的菜单项设置：本配置的直接查，跨配置的（`配置名::项id`）走
/// `foreign_item`；收藏里的 `#fav` 后缀要去掉。
fn floating_item(item_id: &str) -> Option<settings::ItemSetting> {
    let (profile, raw) = split_profile(item_id);
    let raw = raw.trim_end_matches("#fav");
    match profile {
        Some(profile) => crate::settings::foreign_item(&profile, raw),
        None => settings::read(|settings| {
            settings
                .find_path(raw)
                .and_then(|path| settings.node(&path).cloned())
        }),
    }
}

impl FloatingView {
    /// 这一项单独配置且**启用中**的「按住键点击」列表；`None` = 跟随全局。
    fn custom_click_bindings(&self) -> Option<Vec<settings::ClickBinding>> {
        let node = floating_item(&self.item_id)?;
        if !node.click_custom_active() {
            return None;
        }
        Some(node.click_bindings.clone().unwrap_or_default())
    }

    /// 左键按下时判一次「按住键点击」：单独设置接管时返回 `Some(命中项)`，
    /// 没命中返回 `Some(None)`（不再走普通点击）；没单独设置返回 `None`。
    fn match_custom_click(&self) -> Option<Option<settings::ItemSetting>> {
        let list = self.custom_click_bindings()?;
        let target = settings::read(|settings| settings.match_click_binding(&list));
        Some(target)
    }

    /// 鼠标键（中键 / 右键 / 侧键）**直接点**：只看单独设置里写了这个鼠标键的
    /// 绑定，命中就执行对应功能项；`Some(_)` = 单独设置已接管，`None` = 跟随全局。
    fn fire_custom_mouse_click(&self, button: u8, cx: &mut Context<Self>) -> Option<bool> {
        let list = self.custom_click_bindings()?;
        let target =
            settings::read(|settings| settings.match_click_binding_for_mouse(&list, button));
        let hit = target.is_some();
        if let Some(item) = target {
            crate::popup::run_click_function(item, cx);
        }
        Some(hit)
    }

    /// 这次点击要不要走手势：返回右键菜单里的命令名（`floatrun` / `edit` / `copy` …）。
    ///
    /// `left` = 左键（看 Ctrl / Shift / Alt），`false` = 中键。
    fn gesture_command(&self, left: bool) -> Option<String> {
        let ctx = crate::settings::read(|settings| settings.floating_ctx.clone());
        let command = if left {
            let mods = self.pressed_mods?;
            let pick = if mods.alt {
                ctx.alt
            } else if mods.control {
                ctx.ctrl
            } else if mods.shift {
                ctx.shift
            } else {
                String::new()
            };
            pick
        } else {
            ctx.middle
        };
        let command = command.trim().to_string();
        if command.is_empty() {
            None
        } else {
            Some(command)
        }
    }

    fn save_position(&mut self, cx: &mut App) {
        let id = self.item_id.clone();
        let (x, y, scale) = save_origin_of(self.hwnd);
        self.scale = scale;
        settings::update(cx, |settings| {
            if let Some(button) = settings.floating.iter_mut().find(|b| b.id == id) {
                button.x = x;
                button.y = y;
                button.screen_scale = scale;
            }
        });
    }
}

/// 读窗口左上角的逻辑坐标 + 这块屏的真实 DPI。
///
/// `scale` 用 `GetDpiForMonitor`（窗口中心在哪块屏）而不是窗口自己的
/// `GetDpiForWindow`：多屏不同 DPI 时后者对刚建出来 / 刚搬过去的窗口可能还报
/// 主屏的比例，拿它换算坐标会存错（副屏 100% 被当 150% 算 → 重启后位置跑回主屏）。
fn save_origin_of(hwnd: isize) -> (f32, f32, f32) {
    let Some((left, top, w, h)) = crate::win32::window_rect(hwnd) else {
        return (100.0, 100.0, 1.0);
    };
    let scale = crate::win32::scale_factor_at_point(left + w / 2, top + h / 2)
        .or_else(|| crate::win32::scale_factor_of_hwnd(hwnd))
        .unwrap_or(1.0)
        .max(0.5);
    (left as f32 / scale, top as f32 / scale, scale)
}

/// 系统拖动结束后把位置写回设置：拖动期间 gpui 一直在改窗口位置，
/// 松手后等稳定 300ms 再读一次最准。
fn schedule_save(item_id: String, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(320))
            .await;
        let _ = cx.update(|app| {
            let hwnd = OPEN.with(|slot| {
                slot.borrow()
                    .iter()
                    .find(|open| open.id == item_id)
                    .map(|open| open.hwnd)
                    .unwrap_or(0)
            });
            if hwnd == 0 {
                return;
            }
            let (x, y, scale) = save_origin_of(hwnd);
            settings::update(app, |settings| {
                if let Some(button) = settings.floating.iter_mut().find(|b| b.id == item_id) {
                    button.x = x;
                    button.y = y;
                    button.screen_scale = scale;
                }
            });
        });
    })
    .detach();
}

/// 把某一项悬浮出来（已经在悬浮就抬起来）。
pub fn add(item_id: &str, cx: &mut App) {
    if OPEN.with(|slot| slot.borrow().iter().any(|o| o.id == item_id)) {
        raise_all();
        return;
    }
    let Some((label, badge)) = lookup(item_id) else {
        crate::runlog::note(&format!("[float] add 失败：找不到 {item_id}"));
        return;
    };
    crate::runlog::note(&format!(
        "[float] add id={item_id} label={label:?} 解析={:?}",
        split_profile(item_id)
    ));
    // anchor 的 cursor / screen 已经是「光标所在屏」的逻辑坐标（已除过该屏 DPI），
    // 别再除一次 scale —— 双重除会把位置算小；也别拿「屏宽」当右边界：副屏有
    // 原点偏移（右侧是 +1920+，左侧是负数），用 0..宽 去夹等于把按钮拽回主屏。
    let (cursor, screen, scale) = crate::cursor::anchor(cx);
    let scale = scale.max(0.5);
    let size = settings::read(|settings| {
        settings
            .floating
            .iter()
            .find(|b| b.id == item_id)
            .map(|b| b.size.max(MIN_SIZE))
            .unwrap_or(settings.floating_size.clamp(MIN_SIZE, MAX_SIZE))
    });
    // 默认摆位：**避开菜单那一块** —— 往右让出一个菜单宽 + 空隙，
    // 右边放不下就翻到左边，最后按光标所在屏的实际范围夹一下。
    let menu_w = crate::layout::panel_width() + 24.0;
    let cursor_x = f32::from(cursor.x);
    let cursor_y = f32::from(cursor.y);
    let left = f32::from(screen.origin.x);
    let top = f32::from(screen.origin.y);
    let right = left + f32::from(screen.size.width);
    let bottom = top + f32::from(screen.size.height);
    let mut x = cursor_x + menu_w;
    if x + size > right - 8.0 {
        x = cursor_x - size - 40.0;
    }
    let x = x.clamp(left + 8.0, (right - size - 8.0).max(left + 8.0));
    let y = cursor_y.clamp(top + 8.0, (bottom - size - 8.0).max(top + 8.0));
    if !settings::read(|settings| settings.floating.iter().any(|b| b.id == item_id)) {
        settings::update(cx, |settings| {
            settings.floating.push(FloatingButton {
                id: item_id.to_string(),
                x,
                y,
                size,
                screen_scale: scale,
            });
        });
    }
    spawn(item_id.to_string(), label, badge, x, y, size, scale, cx);
}

/// 悬浮按钮的 id 可能是「别的配置」里的项，编码成 `配置名::项id`。
///
/// 这样不用给每个按钮加字段、也不用改一圈"按 id 找按钮"的地方 ——
/// 只是解析一下前缀就知道该去哪套配置里找项。
fn split_profile(item_id: &str) -> (Option<String>, &str) {
    if let Some((profile, rest)) = item_id.split_once("::") {
        if !profile.trim().is_empty() && !rest.is_empty() {
            return (Some(profile.to_string()), rest);
        }
    }
    (None, item_id)
}

/// 打一个「别的配置里的项」的悬浮按钮 id。
pub fn qualified_id(profile: &str, item_id: &str) -> String {
    format!("{profile}::{item_id}")
}

fn lookup(item_id: &str) -> Option<(String, Option<String>)> {
    let (profile, raw) = split_profile(item_id);
    // 收藏子菜单里的项 id 带 `#fav`，去掉才能对上原项
    let raw = raw.trim_end_matches("#fav");
    let node = match profile {
        Some(profile) => crate::settings::foreign_item(&profile, raw),
        None => settings::read(|settings| {
            settings
                .find_path(raw)
                .and_then(|path| settings.node(&path).cloned())
        }),
    }?;
    let badge = node.badge.trim().to_string();
    Some((
        node.label.clone(),
        if badge.is_empty() { None } else { Some(badge) },
    ))
}

fn spawn(
    item_id: String,
    label: String,
    badge: Option<String>,
    x: f32,
    y: f32,
    size: f32,
    screen_scale: f32,
    cx: &mut App,
) {
    let bounds = Bounds::new(
        Point::new(gpui::px(x), gpui::px(y)),
        gpui::size(gpui::px(size), gpui::px(size)),
    );
    let before = crate::win32::zed_window_handles();
    let keep_id = item_id.clone();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            // 不要 gpui 的客户区装饰：多一圈边框会让「窗口矩形」和「客户区」
            // 差几个像素，卡片左边就被裁掉一块（用户看到的圆角缺角）
            window_decorations: None,
            kind: WindowKind::PopUp,
            focus: false,
            show: true,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            // **透明清屏**：Opaque 的时候 GPUI 用白色清屏（clear color = [1;4]），
            // 圆角的抗锯齿边缘会混进白色 → 4K / 高缩放下四角一圈白边，多余的
            // 客户区也会露白条。改成 Transparent，角落/未画到的地方是真透明。
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |_window, cx| {
            cx.new(|_cx| FloatingView {
                item_id: item_id.clone(),
                label: label.clone(),
                badge: badge.clone(),
                hwnd: 0,
                size,
                scale: 0.0,
                applied_radius: -1.0,
                applied_opacity: -1.0,
                pressed_at: None,
                pressed_mods: None,
                dragging_window: false,
                applied: None,
                custom_click: None,
                custom_click_swallow: false,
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
        // 目标屏的真实 DPI：调用方给的（add / 拖动保存 / restore 都知道按钮该在哪块屏）；
        // 旧版本存的数据（screen_scale = 0）才退回窗口自己的 GetDpiForWindow。
        // **不读 GetDpiForWindow 当准**：窗口刚在主屏建出来，它报主屏比例（1.5），
        // 副屏实际是 1.0 —— 拿它乘坐标/裁圆角，副屏上位置跑回主屏、尺寸放大 1.5 倍。
        let scale = if screen_scale > 0.0 {
            screen_scale
        } else {
            crate::win32::scale_factor_of_hwnd(hwnd).unwrap_or(1.0)
        }
        .max(0.5);
        // 不进 Alt+Tab、不抢焦点
        crate::win32::set_tool_window(hwnd, true);
        // GPUI 内部 scale / border_offset 先对齐到目标屏：建窗时 GPUI 记的是主屏比例，
        // 不对齐的话 `window.resize` 会按旧比例算外框/尺寸（同 quick_menu 的问题）。
        let gpui_before = handle
            .update(cx, |_view, window, _cx| window.scale_factor())
            .unwrap_or(scale);
        if (gpui_before - scale).abs() > 0.01 {
            let _ = handle.update(cx, |_view, window, _cx| window.sync_scale_factor(scale));
        }
        // 尺寸交给 gpui 自己设（`window.resize` 会同时更新它记的 bounds 和真实窗口）。
        // 以前用 fit_client_size 只改了系统窗口，gpui 那边还以为窗口是建窗时的
        // 默认大小 —— 它下一次重排（拖动结束 / 失焦）就把窗口「恢复」成那么大，
        // 用户看到的就是「按钮突然变得非常大」。
        let _ = handle.update(cx, |_view, window, _cx| {
            window.resize(gpui::size(gpui::px(size), gpui::px(size)));
        });
        // 同步把客户区定成「size × 目标屏比例」：`fit_client_size` 会优先读窗口
        // 自己的 GetDpiForWindow（还是旧屏的），这里改用传入的比例。
        crate::win32::fit_client_size_at(hwnd, size, size, scale);
        // 圆角：可自定义半径靠**窗口区域裁剪**（`apply_radius`）+ GPUI 画的 rounded；
        // 先把 Win11 DWM 的固定圆角关掉（它不认自定义半径，还会清掉区域裁剪）。
        crate::win32::disable_dwm_round_corners(hwnd);
        // 去掉 DWM 给这扇窗画的那圈系统阴影：用户要的是「可见部分 = 窗口大小」
        crate::win32::disable_window_shadow(hwnd);
        apply_radius(hwnd, button_radius(size), scale);
        // Win11 另一圈外框：DWM 对顶层窗口画的 1px 可见边框
        let _ = crate::win32::set_window_border(hwnd, None, 0);
        // 位置（物理像素）= 逻辑坐标 × 目标屏比例。尺寸用窗口当前实际
        // （上面 fit_client_size_at 已按目标比例设好，客户区 = 窗口，无装饰）。
        let phys = |value: f32| (value * scale).round() as i32;
        if let Some((_, _, w, h)) = crate::win32::window_rect(hwnd) {
            crate::win32::move_window_to(hwnd, (phys(x), phys(y), w, h));
        }
        let _ = crate::win32::set_topmost(hwnd, "on");
        // 建好就按设置把不透明度套上（先不显示一帧全不透明的）
        crate::win32::set_window_opacity(
            hwnd,
            settings::read(|settings| settings.floating_opacity).clamp(0.2, 1.0),
        );
        handle
            .update(cx, |view, _window, cx| {
                view.hwnd = hwnd;
                view.scale = scale;
                cx.notify();
            })
            .ok();
    }
    let any: AnyWindowHandle = handle.into();
    OPEN.with(|slot| {
        slot.borrow_mut().push(Open {
            id: keep_id,
            hwnd,
            handle: any,
        })
    });
    sync_hwnds();
    start_watchdog();
    refresh_interval();
}

/// 右键小菜单（`__ctx:` 那几条交给 `popup::run_context_action`）。
fn open_menu(item_id: &str, cx: &mut App) {
    use crate::menu::{MenuEntry, MenuItem};
    let entries: Vec<MenuEntry> = vec![
        MenuEntry::Item(MenuItem::new(format!("__ctx:floatrun:{item_id}"), crate::i18n::t("执行这一项").to_string()).badge("▶")),
        MenuEntry::Item(MenuItem::new(format!("__ctx:edit:{item_id}"), crate::i18n::t("编辑这一项…").to_string()).badge("✎")),
        MenuEntry::Item(MenuItem::new(format!("__ctx:copy:{item_id}"), crate::i18n::t("复制名称").to_string()).badge("⧉")),
        MenuEntry::Item(MenuItem::new(format!("__ctx:floatsizeup:{item_id}"), crate::i18n::t("按钮大一点").to_string()).badge("+")),
        MenuEntry::Item(MenuItem::new(format!("__ctx:floatsizedown:{item_id}"), crate::i18n::t("按钮小一点").to_string()).badge("−")),
        MenuEntry::Item(MenuItem::new(format!("__ctx:floatclose:{item_id}"), crate::i18n::t("关闭这个按钮").to_string()).badge("✕")),
    ];
    // 和主菜单一样正常弹（可激活）。之前试过「不抢焦点」弹法，
    // 结果菜单窗口 NOACTIVATE → 系统把激活交给它底下的窗口，
    // 反而更像「右键悬浮按钮，底下窗口被激活」。
    crate::quick_menu::open(entries, cx);
}

/// 改尺寸：**重建**那扇窗（窗口尺寸是手工摆的，重建最省事）。
pub fn resize(item_id: &str, delta: f32, cx: &mut App) {
    crate::runlog::note(&format!("[float] resize {item_id} {delta:+}"));
    let (current, pos, screen_scale) = settings::read(|settings| {
        settings
            .floating
            .iter()
            .find(|b| b.id == item_id)
            .map(|b| (b.size, (b.x, b.y), b.screen_scale))
            .unwrap_or((DEFAULT_SIZE, (100.0, 100.0), 0.0))
    });
    let next = (current + delta).clamp(MIN_SIZE, MAX_SIZE);
    settings::update(cx, |settings| {
        if let Some(button) = settings.floating.iter_mut().find(|b| b.id == item_id) {
            button.size = next;
        }
    });
    let found = settings::read(|settings| {
        settings.floating.iter().any(|b| b.id == item_id)
    });
    crate::runlog::note(&format!(
        "[float] resize {item_id} -> {next} 记录存在={found} 关旧窗"
    ));
    close_window_only(item_id, cx);
    let id = item_id.to_string();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(80))
            .await;
        let _ = cx.update(|app| {
            match lookup(&id) {
                Some((label, badge)) => {
                    crate::runlog::note(&format!("[float] resize 重建 {id} 尺寸={next}"));
                    spawn(id.clone(), label, badge, pos.0, pos.1, next, screen_scale, app);
                }
                None => crate::runlog::note(&format!("[float] resize 重建失败：lookup({id}) 为空")),
            }
        });
    })
    .detach();
}

/// 只收窗口（保留设置里的记录）。
fn close_window_only(item_id: &str, cx: &mut App) {
    let targets: Vec<Open> = OPEN.with(|slot| {
        let mut slot = slot.borrow_mut();
        let mut keep = Vec::new();
        let mut take = Vec::new();
        for open in slot.drain(..) {
            if open.id == item_id {
                take.push(open);
            } else {
                keep.push(open);
            }
        }
        *slot = keep;
        take
    });
    crate::runlog::note(&format!("[float] close_window_only 匹配 {} 个窗口", targets.len()));
    for open in targets {
        // 先立刻从屏幕上藏起来，再走 GPUI 的销毁：
        // `remove_window` 是异步排队的，中间可能有一两帧残留
        // （用户看到的就是「点了关闭，按钮还在」）
        if open.hwnd != 0 {
            crate::win32::hide_window(open.hwnd);
        }
        let _ = open
            .handle
            .update(cx, |_view, window, _cx| window.remove_window());
    }
    sync_hwnds();
}

/// 收掉（也从设置里删）。
pub fn close(item_id: &str, cx: &mut App) {
    crate::runlog::note(&format!("[float] close {item_id}"));
    let id = item_id.to_string();
    let before = settings::read(|settings| settings.floating.len());
    let left = settings::update(cx, |settings| {
        settings.floating.retain(|button| button.id != id);
        settings.floating.len()
    });
    let open_before = count();
    close_window_only(item_id, cx);
    crate::runlog::note(&format!(
        "[float] close 完成：记录 {before}->{left} 窗口 {open_before}->{}",
        count()
    ));
}

/// 退出时把桌面上的悬浮按钮窗口全部收掉（设置里保留记录，下次启动按设置摆回）。
///
/// 由「悬浮按钮跟随软件关闭」选项触发：关掉软件时按钮跟着一起消失，
/// 否则它们会一直留在桌面上（那些窗口是我们进程托管的，进程一退其实也就没了）。
pub fn close_all(cx: &mut App) {
    let ids: Vec<String> = OPEN.with(|slot| slot.borrow().iter().map(|o| o.id.clone()).collect());
    if ids.is_empty() {
        return;
    }
    crate::runlog::note(&format!("[float] close_all 收起 {} 个按钮", ids.len()));
    for id in ids {
        close_window_only(&id, cx);
    }
}

/// 启动一次「副屏掉线巡检」：主线程每 1 秒扫一遍悬浮按钮，发现哪个不在任何
/// **当前可见**显示器的工作区内（典型：副屏被关掉 / 断开），就把它搬回主屏
/// 工作区左上角，并把新位置写回设置。否则按钮停在已经不存在的那块屏上，
/// 看不见、也拖不动、右键菜单都够不着。
pub fn start_monitor(cx: &mut App) {
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(1000))
            .await;
        let _ = cx.update(|app| relocate_offscreen(app));
    })
    .detach();
}

/// 扫描一遍所有悬浮按钮，把「飘在已关闭副屏」上的搬回主屏工作区。
fn relocate_offscreen(cx: &mut App) {
    let work_rects = crate::win32::monitor_work_rects();
    if work_rects.is_empty() {
        return;
    }
    // 用整屏矩形（含任务栏）判「还在不在看得见的屏上」：按钮允许压到任务栏那一小条，
    // 用工作区判会把那当成掉线、误搬回主屏。
    let screens = crate::win32::monitor_rects();
    // 主屏工作区 = 枚举顺序的第一块（EnumDisplayMonitors 主屏在前）
    let primary = work_rects[0];
    let entries: Vec<(String, isize)> = OPEN.with(|slot| {
        slot.borrow()
            .iter()
            .map(|o| (o.id.clone(), o.hwnd))
            .collect()
    });
    for (id, hwnd) in entries {
        if hwnd == 0 || !crate::win32::window_alive(hwnd) {
            continue;
        }
        let Some((left, top, right, bottom)) = crate::win32::window_rect(hwnd) else {
            continue;
        };
        // 按钮矩形和任意一块可见屏有交集（哪怕只露出一个角）就算「还看得见」，
        // 不去动它 —— 用户至少还能拖得到。
        let visible = screens.iter().any(|&(sx, sy, sw, sh)| {
            let sr = sx + sw;
            let sb = sy + sh;
            !(right <= sx || left >= sr || bottom <= sy || top >= sb)
        });
        if visible {
            continue;
        }
        // 完全飘在已关闭的屏上：搬回主屏工作区左上角，留一点边距。
        // 目标屏真实 DPI 用 GetDpiForMonitor（主屏），不用窗口自己的旧比例。
        let scale = crate::win32::scale_factor_at_point(primary.0 + 1, primary.1 + 1)
            .or_else(|| crate::win32::scale_factor_of_hwnd(hwnd))
            .unwrap_or(1.0)
            .max(0.5);
        let margin = (16.0 * scale).round() as i32;
        let w = right - left;
        let h = bottom - top;
        let nx = primary.0 + margin;
        let ny = primary.1 + margin;
        crate::win32::move_window_to(hwnd, (nx, ny, w, h));
        // 写回设置（按主屏 DPI 的逻辑坐标 + 记住是哪块屏的比例），重启不飘回副屏。
        let lx = nx as f32 / scale;
        let ly = ny as f32 / scale;
        settings::update(cx, |settings| {
            if let Some(button) = settings.floating.iter_mut().find(|b| b.id == id) {
                button.x = lx;
                button.y = ly;
                button.screen_scale = scale;
            }
        });
        crate::runlog::note(&format!(
            "[float] {id} 落在已关闭的副屏，搬回主屏 ({lx:.0},{ly:.0}) dpi={scale}"
        ));
    }
}

/// 这一项是「有子项的菜单」（不是可执行动作）吗。
pub fn is_branch(item_id: &str) -> bool {
    let (profile, raw) = split_profile(item_id);
    match profile {
        Some(profile) => crate::settings::foreign_item(&profile, raw)
            .map(|node| !node.children.is_empty())
            .unwrap_or(false),
        None => settings::read(|settings| {
            settings
                .find_path(raw)
                .and_then(|path| settings.node(&path).map(|node| !node.children.is_empty()))
                .unwrap_or(false)
        }),
    }
}

/// 执行某一项（子菜单则展开那一支）。
pub fn run(item_id: &str, cx: &mut App) {
    // 别的配置里的项：这一支不能"展开"（它的树不在当前配置里），
    // 直接按它自己的动作执行
    let (profile, raw) = split_profile(item_id);
    if let Some(profile) = profile {
        crate::runlog::note(&format!(
            "[float] 执行跨配置按钮 {profile} / {raw}（按钮 id={item_id}）"
        ));
        let Some(node) = crate::settings::foreign_item(&profile, raw) else {
            crate::runlog::note(&format!("[float] {profile} 里找不到 {raw}"));
            crate::hint::show_tip(cx, crate::i18n::t("这套配置里已经找不到这一项了"));
            return;
        };
        if node.actions.is_empty() {
            crate::hint::show_tip(
                cx,
                crate::i18n::t("这是子菜单项：跨配置的悬浮按钮只能执行「动作」项"),
            );
            return;
        }
        // 每次点都重新抓一次选中内容（和快捷键执行同一套规则）
        crate::popup::run_actions_with_selection(cx, node.actions);
        return;
    }
    if is_branch(raw) {
        crate::runlog::note(&format!("[float] 本地展开子菜单 {raw}"));
        crate::popup::open_submenu(cx, raw);
        return;
    }
    crate::runlog::note(&format!("[float] 本地执行 {raw}（按钮 id={item_id}）"));
    if let Some((label, _badge)) = lookup(raw) {
        crate::popup::run_entry(
            SharedString::from(raw.to_string()),
            SharedString::from(label),
            cx,
        );
    }
}

/// 启动时把存着的悬浮按钮都摆出来。
pub fn restore_all(cx: &mut App) {
    // 设置里关掉「跟随启动」就不摆（按钮记录保留，下次手动悬浮还是原位）
    if !settings::read(|settings| settings.floating_restore) {
        return;
    }
    let buttons = settings::read(|settings| settings.floating.clone());
    for button in buttons {
        let Some((label, badge)) = lookup(&button.id) else {
            continue;
        };
        spawn(
            button.id,
            label,
            badge,
            button.x,
            button.y,
            button.size.max(MIN_SIZE),
            button.screen_scale,
            cx,
        );
    }
}

/// 只把**悬浮按钮自己**抬回置顶层。
///
/// 不能对所有窗口 `set_topmost`：设置窗口、编辑窗口也会被一起钉在最上面。
pub fn raise_all() {
    let hwnds: Vec<isize> = OPEN.with(|slot| slot.borrow().iter().map(|o| o.hwnd).collect());
    for hwnd in hwnds {
        if hwnd != 0 {
            // **只设置顶，不 bring_to_front**：后者会 SetForegroundWindow，
            // 把前台抢到悬浮按钮上（按钮本该是「完全不抢焦点」的），
            // 前台一变成我们自己，下面抓选中内容就发错窗口。
            let _ = crate::win32::set_topmost(hwnd, "on");
        }
    }
}

/// 调试：第一个悬浮按钮的 HWND。
pub fn debug_first_hwnd() -> isize {
    OPEN.with(|slot| slot.borrow().first().map(|o| o.hwnd).unwrap_or(0))
}

/// 现在有几个悬浮按钮开着。
pub fn count() -> usize {
    OPEN.with(|slot| slot.borrow().len())
}
