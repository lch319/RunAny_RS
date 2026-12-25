//! 「按住键点击功能」配置窗口：给某一个菜单项单独设置若干条「按住哪些键
//! 点这一项 → 执行某个功能（一个隐藏的新建功能菜单项）」。
//!
//! - 这扇窗**绑定在菜单项编辑窗口上**：跟着编辑窗口走、始终压在它上面，
//!   编辑窗口关了它也一起关（未确定的修改丢弃）。
//! - 改动先落在草稿里，只有点「确定」才写进设置；「取消」/ 关闭都丢弃这次改动；
//!   「清空所有」清掉草稿里的全部组合键（也要点确定才生效）。
//! - 每一行：按键输入框（可以手写 `Ctrl` / `Ctrl+Shift` / `CapsLock` / `MButton`
//!   / `XButton1` / `F8`，也可以点「键盘」用按键面板点出来——这个面板允许只选
//!   修饰键）+ 对应功能。鼠标键（中键 / 侧键 / 右键）单独点就触发，不用再按左键；
//!   配修饰键（如 `Ctrl+MButton`）就是按住修饰键再点那个鼠标键。
//! - 组合键很多时列表有滚动条。
//! - 悬停提示会按这里的绑定自动追加「按住某键：某功能」。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, size, AnyWindowHandle, App, Bounds, ClickEvent, Context, Entity, Focusable, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, ScrollHandle, Subscription,
    Task, Window, WindowBounds, WindowOptions,
};

use crate::settings::{self, ClickBinding};
use crate::text_input::TextInput;
use crate::theme;

const WIDTH: f32 = 620.0;
const HEIGHT: f32 = 480.0;
const MIN_WIDTH: f32 = 480.0;
const MIN_HEIGHT: f32 = 300.0;
const BAR_W: f32 = 4.0;
const BAR_HIT_W: f32 = 10.0;
const MIN_BAR_THUMB: f32 = 28.0;

thread_local! {
    /// 当前窗口在配置哪个菜单项
    static TARGET: RefCell<Option<String>> = const { RefCell::new(None) };
    static HANDLE: RefCell<Option<AnyWindowHandle>> = const { RefCell::new(None) };
    /// 这次打开窗口后新建、但还没点「确定」的隐藏功能项 id；
    /// 取消 / 直接关窗时要删掉，免得留下一堆空功能
    static PENDING_CREATED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// 绑定跟随用的几个值：本窗口 hwnd / 宿主编辑窗口 hwnd / 上次宿主矩形
    static FOLLOW_HWND: Cell<isize> = const { Cell::new(0) };
    static EDITOR_HWND: Cell<isize> = const { Cell::new(0) };
    static LAST_EDITOR_RECT: Cell<Option<(i32, i32, i32, i32)>> = const { Cell::new(None) };
    static FOLLOW_TASK: RefCell<Option<Task<()>>> = const { RefCell::new(None) };
}

/// 打开（或切到）某个菜单项的按住键点击配置窗口。`editor_hwnd` 是它要绑定的
/// 菜单项编辑窗口（没有的话就居中显示、单独放着）。
pub fn open(item_id: &str, editor_hwnd: Option<isize>, cx: &mut App) {
    TARGET.with(|slot| *slot.borrow_mut() = Some(item_id.to_string()));
    let existing = HANDLE.with(|slot| slot.borrow().clone());
    if let Some(handle) = existing {
        let alive = handle.update(cx, |view, window, cx| {
            if let Ok(entity) = view.downcast::<ClickBindingsView>() {
                entity.update(cx, |view, cx| view.handle_open(item_id, editor_hwnd, cx));
            }
            window.activate_window();
            window.refresh();
        });
        if alive.is_ok() {
            cx.refresh_windows();
            return;
        }
        HANDLE.with(|slot| *slot.borrow_mut() = None);
    }
    let bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let hwnd_cell: Rc<Cell<Option<isize>>> = Rc::new(Cell::new(None));
    let held = hwnd_cell.clone();
    let before = crate::win32::zed_window_handles();
    let item_for_view = item_id.to_string();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(crate::chrome::titlebar(crate::i18n::t("按住键点击功能"))),
            window_decorations: Some(gpui::WindowDecorations::Client),
            kind: gpui::WindowKind::Normal,
            is_resizable: true,
            is_movable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
            focus: true,
            show: true,
            window_background: gpui::WindowBackgroundAppearance::Opaque,
            ..Default::default()
        },
        move |_window, cx| {
            cx.new(|cx| ClickBindingsView::new(item_for_view, editor_hwnd, hwnd_cell, cx))
        },
    );
    if let Ok(handle) = opened {
        let any: AnyWindowHandle = handle.into();
        HANDLE.with(|slot| *slot.borrow_mut() = Some(any));
        if let Some(hwnd) = crate::win32::zed_window_handles()
            .into_iter()
            .find(|candidate| !before.contains(candidate))
        {
            held.set(Some(hwnd));
            crate::chrome::apply(hwnd);
            if let Some(editor) = editor_hwnd {
                if crate::win32::window_alive(editor) {
                    crate::win32::set_window_owner(hwnd, editor);
                    dock_window(hwnd, editor);
                    FOLLOW_HWND.with(|cell| cell.set(hwnd));
                    EDITOR_HWND.with(|cell| cell.set(editor));
                    LAST_EDITOR_RECT.with(|cell| cell.set(crate::win32::window_rect(editor)));
                    ensure_follow_task(cx);
                }
            }
        }
    }
}

/// 把配置窗口摆到编辑窗口**正中间**（超出工作区就往里夹，别跑到屏幕外）。
///
/// 以前是「贴在编辑窗口右边、顶对齐」，在屏幕上看着像甩到了右上角；
/// 现在居中压在编辑窗口上，位置一眼就能对上。
fn dock_window(click: isize, editor: isize) {
    let Some((el, et, er, eb)) = crate::win32::window_rect(editor) else {
        return;
    };
    let Some((cl, ct, cr, cb)) = crate::win32::window_rect(click) else {
        return;
    };
    let cw = (cr - cl).max(1);
    let ch = (cb - ct).max(1);
    let ew = (er - el).max(1);
    let eh = (eb - et).max(1);
    let mut x = el + (ew - cw) / 2;
    let mut y = et + (eh - ch) / 2;
    let works = crate::win32::monitor_work_rects();
    let center = (el + er) / 2;
    let middle = (et + eb) / 2;
    let area = works
        .iter()
        .copied()
        .find(|&(wx, wy, ww, wh)| {
            center >= wx && center < wx + ww && middle >= wy && middle < wy + wh
        })
        .or_else(|| works.first().copied());
    if let Some((wx, wy, ww, wh)) = area {
        x = if cw <= ww {
            x.clamp(wx, wx + ww - cw)
        } else {
            wx
        };
        y = if ch <= wh {
            y.clamp(wy, wy + wh - ch)
        } else {
            wy
        };
    }
    crate::win32::move_window(click, x, y);
}

/// 80ms 轮询：宿主编辑窗口没了就跟着关；宿主被拖动就把本窗口按位移带着走
/// （从属窗本身已保证压在宿主上面、随宿主最小化）。
fn ensure_follow_task(cx: &mut App) {
    let task = cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(80))
            .await;
        let click = FOLLOW_HWND.with(|cell| cell.get());
        if click == 0 || !crate::win32::window_alive(click) {
            break;
        }
        let editor = EDITOR_HWND.with(|cell| cell.get());
        if editor == 0 || !crate::win32::window_alive(editor) {
            let _ = cx.update(|app: &mut App| close_all(app));
            break;
        }
        let cur = crate::win32::window_rect(editor);
        let prev = LAST_EDITOR_RECT.with(|cell| cell.get());
        if let Some(cur) = cur {
            if let Some(prev) = prev {
                if cur != prev {
                    if let Some((cl, ct, _, _)) = crate::win32::window_rect(click) {
                        crate::win32::move_window(
                            click,
                            cl + (cur.0 - prev.0),
                            ct + (cur.1 - prev.1),
                        );
                    }
                    LAST_EDITOR_RECT.with(|cell| cell.set(Some(cur)));
                }
            } else {
                LAST_EDITOR_RECT.with(|cell| cell.set(Some(cur)));
            }
        }
    });
    FOLLOW_TASK.with(|slot| *slot.borrow_mut() = Some(task));
}

fn discard_pending(cx: &mut App) {
    let ids: Vec<String> = PENDING_CREATED.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    if ids.is_empty() {
        return;
    }
    let existing: Vec<String> = settings::read(|settings| {
        ids.into_iter()
            .filter(|id| settings.find_path(id).is_some())
            .collect()
    });
    if existing.is_empty() {
        return;
    }
    settings::update(cx, move |settings| {
        for id in existing {
            settings.remove_click_function(&id);
        }
    });
    crate::settings::persist_edit_preview(cx);
}

/// 这个窗口还活着吗（`on_window_closed` 里判断要不要清理草稿）。
pub fn window_alive(cx: &mut App) -> bool {
    let Some(handle) = HANDLE.with(|slot| slot.borrow().clone()) else {
        return false;
    };
    handle.update(cx, |_, _, _| ()).is_ok()
}

/// 窗口已经被关掉（系统关窗 / Alt+F4）：清掉这次新建还没确认的隐藏功能项。
pub fn forget_window(cx: &mut App) {
    HANDLE.with(|slot| *slot.borrow_mut() = None);
    TARGET.with(|slot| *slot.borrow_mut() = None);
    FOLLOW_HWND.with(|cell| cell.set(0));
    EDITOR_HWND.with(|cell| cell.set(0));
    LAST_EDITOR_RECT.with(|cell| cell.set(None));
    FOLLOW_TASK.with(|slot| *slot.borrow_mut() = None);
    discard_pending(cx);
}

/// 这个窗口如果正开着、而且配置的就是这一项：取消草稿并关掉。
pub fn close_for(item_id: &str, cx: &mut App) {
    let same = TARGET.with(|slot| slot.borrow().as_deref() == Some(item_id));
    if same {
        close_all(cx);
    }
}

/// 关掉窗口（不保存草稿；新建未确认的隐藏功能项一并清掉）。
pub fn close_all(cx: &mut App) {
    TARGET.with(|slot| *slot.borrow_mut() = None);
    FOLLOW_HWND.with(|cell| cell.set(0));
    if let Some(handle) = HANDLE.with(|slot| slot.borrow_mut().take()) {
        let _ = handle.update(cx, |view, window, cx| {
            if let Ok(entity) = view.downcast::<ClickBindingsView>() {
                entity.update(cx, |view, cx| view.discard_local_draft(cx));
            }
            window.remove_window();
        });
    }
    FOLLOW_TASK.with(|slot| *slot.borrow_mut() = None);
    discard_pending(cx);
}

fn action_summary(step: &settings::ActionStep) -> String {
    let value = step.value.trim().replace(['\r', '\n', '\t'], " ");
    let kind = step.kind.label();
    if value.is_empty() {
        kind.to_string()
    } else {
        let short: String = value.chars().take(30).collect();
        if short.chars().count() < value.chars().count() {
            format!("{kind}：{short}…")
        } else {
            format!("{kind}：{short}")
        }
    }
}

struct ClickBindingsView {
    item_id: String,
    /// 草稿：只有点「确定」才写回设置
    draft: Vec<ClickBinding>,
    /// (功能项 id, 按键输入框)。同一个功能项只对应一条绑定，id 当键稳定不乱序
    keys: Vec<(String, Entity<TextInput>)>,
    subs: Vec<Subscription>,
    /// 原有、这次删掉、等「确定」再删的隐藏功能项 id
    removed: Vec<String>,
    /// 绑定的是哪扇编辑窗口
    editor_hwnd: Option<isize>,
    /// 已经贴靠到过的编辑窗口 hwnd（避免每次重复调整位置）
    docked_editor: Option<isize>,
    chrome: crate::chrome::Chrome,
    scroll: ScrollHandle,
    bar_drag: Option<(f32, f32)>,
    _store: Entity<settings::SettingsStore>,
    _store_sub: Subscription,
}

impl ClickBindingsView {
    fn new(
        item_id: String,
        editor_hwnd: Option<isize>,
        hwnd: Rc<Cell<Option<isize>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = settings::store(cx).expect("设置还没安装");
        let store_sub = cx.observe(&store, |_this, _store, cx| cx.notify());
        let draft = Self::stored_bindings(&item_id);
        let mut this = Self {
            item_id,
            draft,
            keys: Vec::new(),
            subs: Vec::new(),
            removed: Vec::new(),
            editor_hwnd,
            docked_editor: None,
            chrome: crate::chrome::Chrome::new(hwnd),
            scroll: ScrollHandle::new(),
            bar_drag: None,
            _store: store,
            _store_sub: store_sub,
        };
        this.sync_inputs(cx);
        this
    }

    /// 窗口已经开着时再点一次「单独设置 / 设置…」：同一项就只更新绑定宿主；
    /// 换了一项就丢掉旧草稿、读入新项的绑定。
    fn handle_open(&mut self, item_id: &str, editor_hwnd: Option<isize>, cx: &mut Context<Self>) {
        if self.item_id != item_id {
            self.discard_local_draft(cx);
            if let Some(editor) = self.editor_hwnd {
                if let Some(hwnd) = self.chrome.hwnd.get() {
                    let _ = (editor, hwnd);
                }
            }
            self.item_id = item_id.to_string();
            self.draft = Self::stored_bindings(item_id);
            self.removed.clear();
            self.keys.clear();
            self.subs.clear();
            self.bar_drag = None;
            self.docked_editor = None;
            discard_pending(cx);
            self.draft = Self::stored_bindings(item_id);
            self.sync_inputs(cx);
        }
        if editor_hwnd.is_some() {
            self.editor_hwnd = editor_hwnd;
        }
        self.bind_to_editor(cx);
        cx.notify();
    }

    fn bind_to_editor(&mut self, cx: &mut Context<Self>) {
        let (Some(editor), Some(hwnd)) = (self.editor_hwnd, self.chrome.hwnd.get()) else {
            return;
        };
        if !crate::win32::window_alive(hwnd) || !crate::win32::window_alive(editor) {
            return;
        }
        crate::win32::set_window_owner(hwnd, editor);
        if self.docked_editor != Some(editor) {
            dock_window(hwnd, editor);
            self.docked_editor = Some(editor);
        }
        FOLLOW_HWND.with(|cell| cell.set(hwnd));
        EDITOR_HWND.with(|cell| cell.set(editor));
        LAST_EDITOR_RECT.with(|cell| cell.set(crate::win32::window_rect(editor)));
        ensure_follow_task(cx);
    }

    /// 自绘标题栏（透明系统标题栏）：左边拖动区 + 标题，右边关闭按钮（= 取消）。
    fn header(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .id("clickbind-header")
            .h(px(38.))
            .flex_none()
            .flex()
            .items_center()
            .px(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::surface())
            .child(
                crate::chrome::drag_area("clickbind-titlebar", &self.chrome)
                    .flex_1()
                    .min_w_0()
                    .child(crate::chrome::title_row(
                        true,
                        crate::i18n::t("按住键点击功能"),
                    )),
            )
            .child(crate::chrome::caption_button_action(
                "✕",
                "clickbind-close",
                cx,
                |this, _: &ClickEvent, window, cx| {
                    this.cancel_and_close(window, cx);
                },
            ))
            .into_any_element()
    }

    fn stored_bindings(item_id: &str) -> Vec<ClickBinding> {
        settings::read(|settings| {
            settings
                .find_path(item_id)
                .and_then(|path| settings.node(&path))
                .and_then(|item| item.click_bindings.clone())
                .unwrap_or_default()
        })
    }

    fn is_dirty(&self) -> bool {
        self.draft != Self::stored_bindings(&self.item_id)
    }

    /// 让按键输入框的个数 / 内容和草稿对齐（新加的建输入框、删掉的丢掉）。
    /// 输入框改动只写草稿，不碰设置。
    fn sync_inputs(&mut self, cx: &mut Context<Self>) {
        let draft = self.draft.clone();
        self.keys
            .retain(|(fn_id, _)| draft.iter().any(|binding| &binding.item == fn_id));
        self.subs
            .retain(|_| true);
        for binding in draft {
            if let Some((_, input)) = self.keys.iter().find(|(fn_id, _)| fn_id == &binding.item) {
                if input.read(cx).text() != binding.keys {
                    input.update(cx, |input, cx| input.set_text(binding.keys.clone(), cx));
                }
                continue;
            }
            let input = cx.new(|cx| {
                TextInput::new(
                    binding.keys.clone(),
                    crate::i18n::t("例如 Ctrl / Ctrl+Shift / CapsLock / MButton"),
                    11.5,
                    cx,
                )
            });
            let fn_id = binding.item.clone();
            let sub = cx.observe(&input, move |view, input, cx| {
                let text = input.read(cx).text().trim().to_string();
                if let Some(binding) = view.draft.iter_mut().find(|b| b.item == fn_id) {
                    if binding.keys != text {
                        binding.keys = text;
                        cx.notify();
                    }
                }
            });
            self.subs.push(sub);
            self.keys.push((binding.item.clone(), input));
        }
    }

    fn add_binding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let item_id = self.item_id.clone();
        if settings::read(|settings| settings.find_path(&item_id).is_none()) {
            return;
        }
        let existing: Vec<String> = self
            .draft
            .iter()
            .map(|binding| binding.keys.to_ascii_lowercase())
            .collect();
        // 默认给一个还没用过的常见组合，用户可以直接改 / 用键盘面板重选
        let default_keys = ["Ctrl", "Shift", "Alt", "Ctrl+Shift", "CapsLock", "Ctrl+Alt"]
            .iter()
            .find(|candidate| {
                !existing
                    .iter()
                    .any(|used| used == &candidate.to_ascii_lowercase())
            })
            .copied()
            .unwrap_or("");
        let label = format!(
            "{} {}",
            crate::i18n::t("自定义功能"),
            self.draft.len() + 1
        );
        // 功能项要先存在设置里（「编辑功能」按钮要用常规编辑窗口打开它）；
        // 记进待清理列表，取消 / 关窗时删掉
        let fn_id = settings::update(cx, |settings| settings.add_click_function(&label));
        PENDING_CREATED.with(|slot| slot.borrow_mut().push(fn_id.clone()));
        self.draft.push(ClickBinding {
            keys: default_keys.to_string(),
            item: fn_id.clone(),
        });
        self.sync_inputs(cx);
        if let Some((_, input)) = self.keys.iter().find(|(id, _)| id == &fn_id) {
            let handle = input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
        window.refresh();
        cx.notify();
    }

    fn remove_binding(&mut self, fn_id: &str, cx: &mut Context<Self>) {
        self.draft.retain(|binding| binding.item != fn_id);
        self.keys.retain(|(id, _)| id != fn_id);
        let was_pending = PENDING_CREATED.with(|slot| {
            let mut list = slot.borrow_mut();
            let before = list.len();
            list.retain(|id| id != fn_id);
            before != list.len()
        });
        if was_pending {
            // 这次新建、还没确认过的：直接删掉隐藏功能项，不进「等确定再删」名单
            let id = fn_id.to_string();
            settings::update(cx, move |settings| settings.remove_click_function(&id));
        } else if !self.removed.iter().any(|id| id == fn_id) {
            // 原先就有的：先留着，点「确定」才真删（取消就不能丢）
            self.removed.push(fn_id.to_string());
        }
        cx.notify();
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.draft.iter().map(|b| b.item.clone()).collect();
        for id in &ids {
            let was_pending = PENDING_CREATED.with(|slot| {
                let mut list = slot.borrow_mut();
                let before = list.len();
                list.retain(|one| one != id);
                before != list.len()
            });
            if was_pending {
                let id = id.clone();
                settings::update(cx, move |settings| settings.remove_click_function(&id));
            } else if !self.removed.iter().any(|one| one == id) {
                self.removed.push(id.clone());
            }
        }
        self.draft.clear();
        self.keys.clear();
        self.subs.clear();
        self.bar_drag = None;
        cx.notify();
    }

    fn discard_local_draft(&mut self, cx: &mut Context<Self>) {
        self.removed.clear();
        let _ = cx;
    }

    fn confirm_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let item_id = self.item_id.clone();
        let draft = self.draft.clone();
        let removed = std::mem::take(&mut self.removed);
        settings::update(cx, move |settings| {
            if let Some(path) = settings.find_path(&item_id) {
                if let Some(item) = settings.node_mut(&path) {
                    item.click_bindings = Some(draft);
                    item.click_follow_global = false;
                }
            }
            for id in removed {
                settings.remove_click_function(&id);
            }
        });
        crate::settings::persist_edit_preview(cx);
        // 新建的功能项已随「确定」生效，不再算待清理
        PENDING_CREATED.with(|slot| slot.borrow_mut().clear());
        HANDLE.with(|slot| *slot.borrow_mut() = None);
        TARGET.with(|slot| *slot.borrow_mut() = None);
        FOLLOW_HWND.with(|cell| cell.set(0));
        FOLLOW_TASK.with(|slot| *slot.borrow_mut() = None);
        self.docked_editor = None;
        window.remove_window();
    }

    fn cancel_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discard_local_draft(cx);
        HANDLE.with(|slot| *slot.borrow_mut() = None);
        TARGET.with(|slot| *slot.borrow_mut() = None);
        FOLLOW_HWND.with(|cell| cell.set(0));
        FOLLOW_TASK.with(|slot| *slot.borrow_mut() = None);
        discard_pending(cx);
        self.docked_editor = None;
        window.remove_window();
    }

    /// 列表那条细滚动条（内容超出时才有；点轨道跳、拖滑块走）。
    fn scrollbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let viewport = f32::from(self.scroll.bounds().size.height);
        let max = f32::from(self.scroll.max_offset().y);
        if max <= 1.0 || viewport <= 1.0 {
            return div().into_any_element();
        }
        const PAD: f32 = 4.0;
        let track_h = (viewport - PAD * 2.0).max(1.0);
        let offset = (-f32::from(self.scroll.offset().y)).clamp(0.0, max);
        let thumb_h =
            (viewport * viewport / (viewport + max)).clamp(MIN_BAR_THUMB.min(track_h), track_h);
        let top = offset / max * (track_h - thumb_h);
        let dragging = self.bar_drag.is_some();
        div()
            .id("clickbind-scrollbar")
            .occlude()
            .absolute()
            .right(px(PAD))
            .top(px(PAD))
            .w(px(BAR_HIT_W))
            .h(px(track_h))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .right(px(0.))
                    .top(px(top))
                    .w(px(BAR_W))
                    .h(px(thumb_h))
                    .rounded(px(BAR_W / 2.0))
                    .bg(if dragging {
                        theme::accent()
                    } else {
                        theme::scrollbar()
                    }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    let base = f32::from(this.scroll.bounds().origin.y) + PAD;
                    let y = f32::from(event.position.y) - base;
                    let offset_now = -f32::from(this.scroll.offset().y);
                    let thumb_top = offset_now / max * (track_h - thumb_h);
                    if y >= thumb_top && y <= thumb_top + thumb_h {
                        this.bar_drag = Some((y, offset_now));
                    } else {
                        let ratio = ((y - thumb_h / 2.0) / (track_h - thumb_h)).clamp(0.0, 1.0);
                        this.scroll
                            .set_offset(gpui::point(px(0.), px(-ratio * max)));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                if let Some((grab_y, start)) = this.bar_drag {
                    let y = f32::from(event.position.y)
                        - (f32::from(this.scroll.bounds().origin.y) + PAD);
                    let span = (track_h - thumb_h).max(1.0);
                    let target = (start + (y - grab_y) / span * max).clamp(0.0, max);
                    this.scroll.set_offset(gpui::point(px(0.), px(-target)));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    if this.bar_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    if this.bar_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}

fn row_button(
    id: String,
    label: &'static str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let label = crate::i18n::t(label);
    let mut button = div()
        .id(gpui::ElementId::Name(id.into()))
        .flex_none()
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .text_size(px(11.5))
        .cursor_pointer()
        .child(label);
    if primary {
        button = button
            .bg(theme::accent())
            .text_color(theme::text_on_accent())
            .hover(|style| style.opacity(0.88));
    } else {
        button = button
            .bg(theme::surface_elevated())
            .border_1()
            .border_color(theme::border_strong())
            .text_color(theme::text_secondary())
            .hover(|style| style.bg(theme::surface_hover()));
    }
    button.on_click(on_click).into_any_element()
}

impl Render for ClickBindingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let item_id = self.item_id.clone();
        let item_label = settings::read(|settings| {
            settings
                .find_path(&item_id)
                .and_then(|path| settings.node(&path))
                .map(|item| item.label.clone())
                .unwrap_or_default()
        });
        let bindings = self.draft.clone();
        let dirty = self.is_dirty();
        let mut list = div().flex().flex_col().gap(px(6.)).w_full().pr(px(4.));
        if bindings.is_empty() {
            list = list.child(
                div()
                    .py(px(18.))
                    .flex()
                    .justify_center()
                    .text_size(px(11.5))
                    .text_color(theme::ui_text_tertiary())
                    .child(crate::i18n::t(
                        "还没有组合键：点下面的「添加组合键」新建一条，再选按住哪些键",
                    )),
            );
        }
        for binding in &bindings {
            let fn_id = binding.item.clone();
            let (fn_label, fn_summary) = settings::read(|settings| {
                let node = settings
                    .find_path(&fn_id)
                    .and_then(|path| settings.node(&path))
                    .cloned();
                match node {
                    Some(node) => {
                        let label = if node.label.trim().is_empty() {
                            crate::i18n::t("未命名功能").to_string()
                        } else {
                            node.label.trim().to_string()
                        };
                        let summary = node
                            .actions
                            .first()
                            .map(action_summary)
                            .unwrap_or_else(|| crate::i18n::t("还没设置动作").to_string());
                        (label, summary)
                    }
                    None => (
                        crate::i18n::t("功能已丢失").to_string(),
                        crate::i18n::t("这个功能菜单项已经不存在").to_string(),
                    ),
                }
            });
            let input = self
                .keys
                .iter()
                .find(|(id, _)| id == &fn_id)
                .map(|(_, input)| input.clone());
            let key_field = div()
                .w(px(190.))
                .flex_none()
                .h(px(26.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .bg(theme::surface_sunken())
                .border_1()
                .border_color(theme::border_strong())
                .when_some(input.clone(), |field, input| field.child(input))
                .into_any_element();
            let mut row = div()
                .id(gpui::ElementId::Name(format!("click-row-{fn_id}").into()))
                .flex()
                .items_center()
                .gap(px(6.))
                .p(px(7.))
                .rounded(px(8.))
                .bg(theme::surface_elevated())
                .border_1()
                .border_color(theme::border())
                .child(key_field);
            if let Some(input) = &input {
                row = row.child(crate::keypad::open_button_mods_only(
                    format!("click-key-btn-{fn_id}"),
                    input,
                ));
            }
            row = row
                .child(
                    div()
                        .flex_none()
                        .px(px(2.))
                        .text_size(px(12.))
                        .text_color(theme::ui_text_tertiary())
                        .child("→"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(theme::text_primary())
                                .child(fn_label),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(9.5))
                                .text_color(theme::ui_text_tertiary())
                                .child(fn_summary),
                        ),
                );
            let edit_id = fn_id.clone();
            row = row.child(row_button(
                format!("click-edit-{fn_id}"),
                "编辑功能",
                false,
                cx.listener(move |_this, _: &ClickEvent, window, cx| {
                    crate::item_editor::open_for(None, &edit_id, cx);
                    window.refresh();
                }),
            ));
            let delete_id = fn_id.clone();
            row = row.child(row_button(
                format!("click-del-{fn_id}"),
                "删除",
                false,
                cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.remove_binding(&delete_id, cx);
                }),
            ));
            list = list.child(row);
        }

        let mut add_button = div()
            .id("click-add-binding")
            .flex_none()
            .h(px(30.))
            .px(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .bg(theme::accent())
            .text_color(theme::text_on_accent())
            .text_size(px(12.))
            .cursor_pointer()
            .hover(|style| style.opacity(0.9))
            .child(format!("＋ {}", crate::i18n::t("添加组合键")))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.add_binding(window, cx);
            }));
        if item_id.is_empty() {
            add_button = add_button.opacity(0.5);
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface_window())
            .child(self.header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(10.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::text_primary())
                            .child(format!(
                                "{}：{}",
                                crate::i18n::t("正在设置菜单项"),
                                if item_label.trim().is_empty() {
                                    crate::i18n::t("（未命名）")
                                } else {
                                    item_label.as_str()
                                }
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::ui_text_tertiary())
                            .child(crate::i18n::t(
                                "按住下面的键再点这个菜单项，就执行右边的功能（不再执行它本身的动作）。按键可写 Ctrl / Shift / Ctrl+Shift / CapsLock / F8 等任意键与组合；鼠标键写 MButton（中键）/ XButton1 / XButton2（侧键）/ RButton，直接点它即可，不用再按左键（如 Ctrl+MButton 就是按住 Ctrl 再点中键）。点「键盘」也能选；点「确定」才保存修改。",
                            )),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("click-bind-list")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .child(list),
                            )
                            .child(self.scrollbar(cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(add_button)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(9.5))
                                    .text_color(theme::ui_text_tertiary())
                                    .child(crate::i18n::t(
                                        "「编辑功能」打开常规菜单项编辑窗口（可改名、设多条动作）；不需要的功能点「删除」。改动只有点「确定」才保存。",
                                    )),
                            ),
                    ),
            )
            .child(
                div()
                    .h(px(46.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(14.))
                    .border_t_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .child(row_button(
                        "clickbind-clear".to_string(),
                        "清空所有",
                        false,
                        cx.listener(|this, _: &ClickEvent, _window, cx| {
                            this.clear_all(cx);
                        }),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(10.5))
                            .text_color(if dirty {
                                theme::accent()
                            } else {
                                theme::ui_text_tertiary()
                            })
                            .child(if dirty {
                                crate::i18n::t("● 有未保存的改动（点「确定」才保存）")
                            } else {
                                crate::i18n::t("点「确定」才保存修改，取消会放弃这次改动")
                            }),
                    )
                    .child(row_button(
                        "clickbind-cancel".to_string(),
                        "取消",
                        false,
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.cancel_and_close(window, cx);
                        }),
                    ))
                    .child(row_button(
                        "clickbind-ok".to_string(),
                        "确定",
                        true,
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.confirm_and_close(window, cx);
                        }),
                    )),
            )
    }
}
