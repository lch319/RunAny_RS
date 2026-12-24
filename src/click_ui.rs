//! 「按住键点击功能」配置窗口：给某一个菜单项单独设置若干条「按住哪些键 +
//! 左键点这一项 → 执行某个功能（一个隐藏的新建功能菜单项）」。
//!
//! - 每个菜单项的编辑窗口里选「单独设置」后打开这里；选「跟随全局」则关闭它。
//! - 每一行：按键输入框（可以手写 `Ctrl` / `Ctrl+Shift` / `CapsLock` / `F8`，
//!   也可以点「键盘」用按键面板点出来——这个面板允许只选修饰键）+ 对应功能。
//! - 功能本身是一个挂在隐藏容器 `__clickbind__` 下的普通菜单项，点「编辑功能」
//!   打开常规的「编辑菜单项」窗口改名字 / 图标 / 多条动作。
//! - 可以无限添加组合键；悬停提示会按这里的绑定自动追加「按住某键：某功能」。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, size, AnyWindowHandle, App, Bounds, ClickEvent, Context, Entity, Focusable, IntoElement,
    Render, Subscription, Window, WindowBounds, WindowOptions,
};

use crate::settings::{self, ClickBinding};
use crate::text_input::TextInput;
use crate::theme;

const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 430.0;
const MIN_WIDTH: f32 = 460.0;
const MIN_HEIGHT: f32 = 280.0;

thread_local! {
    /// 当前窗口在配置哪个菜单项
    static TARGET: RefCell<Option<String>> = const { RefCell::new(None) };
    static HANDLE: RefCell<Option<AnyWindowHandle>> = const { RefCell::new(None) };
}

/// 打开（或切到）某个菜单项的按住键点击配置窗口。
pub fn open(item_id: &str, cx: &mut App) {
    TARGET.with(|slot| *slot.borrow_mut() = Some(item_id.to_string()));
    let existing = HANDLE.with(|slot| slot.borrow().clone());
    if let Some(handle) = existing {
        let alive = handle.update(cx, |view, window, cx| {
            if let Ok(entity) = view.downcast::<ClickBindingsView>() {
                entity.update(cx, |view, cx| view.sync_inputs(cx));
            }
            window.activate_window();
            window.refresh();
        });
        if alive.is_ok() {
            cx.refresh_windows();
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let hwnd_cell: Rc<Cell<Option<isize>>> = Rc::new(Cell::new(None));
    let held = hwnd_cell.clone();
    let before = crate::win32::zed_window_handles();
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
        move |_window, cx| cx.new(|cx| ClickBindingsView::new(hwnd_cell, cx)),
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
        }
    }
}

/// 这个窗口如果正开着、而且配置的就是这一项：关掉（切回「跟随全局」时用）。
pub fn close_for(item_id: &str, cx: &mut App) {
    let same = TARGET.with(|slot| slot.borrow().as_deref() == Some(item_id));
    if !same {
        return;
    }
    let Some(handle) = HANDLE.with(|slot| slot.borrow_mut().take()) else {
        return;
    };
    TARGET.with(|slot| *slot.borrow_mut() = None);
    let _ = handle.update(cx, |_, window, _| window.remove_window());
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
    /// (功能项 id, 按键输入框)。同一个功能项只对应一条绑定，id 当键稳定不乱序
    keys: Vec<(String, Entity<TextInput>)>,
    subs: Vec<Subscription>,
    chrome: crate::chrome::Chrome,
    _store: Entity<settings::SettingsStore>,
    _store_sub: Subscription,
}

impl ClickBindingsView {
    fn new(hwnd: Rc<Cell<Option<isize>>>, cx: &mut Context<Self>) -> Self {
        let store = settings::store(cx).expect("设置还没安装");
        let store_sub = cx.observe(&store, |_this, _store, cx| cx.notify());
        let mut this = Self {
            keys: Vec::new(),
            subs: Vec::new(),
            chrome: crate::chrome::Chrome::new(hwnd),
            _store: store,
            _store_sub: store_sub,
        };
        this.sync_inputs(cx);
        this
    }

    /// 自绘标题栏（透明系统标题栏）：左边拖动区 + 标题，右边关闭按钮。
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
                |_this, _: &ClickEvent, window, _cx| window.remove_window(),
            ))
            .into_any_element()
    }

    fn target() -> Option<String> {
        TARGET.with(|slot| slot.borrow().clone())
    }

    fn bindings_of(item_id: &str) -> Vec<ClickBinding> {
        settings::read(|settings| {
            settings
                .find_path(item_id)
                .and_then(|path| settings.node(&path))
                .and_then(|item| item.click_bindings.clone())
                .unwrap_or_default()
        })
    }

    /// 让按键输入框的个数 / 内容和设置里的绑定对齐（新加的建输入框、删掉的丢掉）。
    fn sync_inputs(&mut self, cx: &mut Context<Self>) {
        let Some(item_id) = Self::target() else {
            self.keys.clear();
            return;
        };
        let bindings = Self::bindings_of(&item_id);
        self.keys
            .retain(|(fn_id, _)| bindings.iter().any(|binding| &binding.item == fn_id));
        for binding in bindings {
            if let Some((_, input)) = self.keys.iter().find(|(fn_id, _)| fn_id == &binding.item) {
                if input.read(cx).text() != binding.keys {
                    input.update(cx, |input, cx| input.set_text(binding.keys.clone(), cx));
                }
                continue;
            }
            let input = cx.new(|cx| {
                TextInput::new(
                    binding.keys.clone(),
                    crate::i18n::t("例如 Ctrl / Ctrl+Shift / CapsLock"),
                    11.5,
                    cx,
                )
            });
            let owner = item_id.clone();
            let fn_id = binding.item.clone();
            let sub = cx.observe(&input, move |_view, input, cx| {
                let text = input.read(cx).text().trim().to_string();
                let changed = settings::read(|settings| {
                    settings
                        .find_path(&owner)
                        .and_then(|path| settings.node(&path))
                        .and_then(|item| item.click_bindings.as_ref())
                        .and_then(|list| list.iter().find(|b| b.item == fn_id))
                        .map(|b| b.keys != text)
                        .unwrap_or(false)
                });
                if !changed {
                    return;
                }
                let owner = owner.clone();
                let fn_id = fn_id.clone();
                settings::update(cx, move |settings| {
                    if let Some(path) = settings.find_path(&owner) {
                        if let Some(item) = settings.node_mut(&path) {
                            if let Some(list) = item.click_bindings.as_mut() {
                                if let Some(binding) = list.iter_mut().find(|b| b.item == fn_id) {
                                    binding.keys = text;
                                }
                            }
                        }
                    }
                });
            });
            self.subs.push(sub);
            self.keys.push((binding.item.clone(), input));
        }
    }

    fn add_binding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item_id) = Self::target() else {
            return;
        };
        let created = settings::update(cx, |settings| {
            if settings.find_path(&item_id).is_none() {
                return None;
            }
            let existing: Vec<String> = settings
                .find_path(&item_id)
                .and_then(|path| settings.node(&path))
                .and_then(|item| item.click_bindings.clone())
                .unwrap_or_default()
                .into_iter()
                .map(|b| b.keys.to_ascii_lowercase())
                .collect();
            // 默认给一个还没用过的常见组合，用户可以直接改 / 用键盘面板重选
            let default_keys = ["Ctrl", "Shift", "Alt", "Ctrl+Shift", "CapsLock", "Ctrl+Alt"]
                .iter()
                .find(|candidate| !existing.iter().any(|used| used == &candidate.to_ascii_lowercase()))
                .copied()
                .unwrap_or("");
            let index = existing.len() + 1;
            let label = format!("{} {}", crate::i18n::t("自定义功能"), index);
            let fn_id = settings.add_click_function(&label);
            if let Some(path) = settings.find_path(&item_id) {
                if let Some(item) = settings.node_mut(&path) {
                    item.click_bindings
                        .get_or_insert_with(Vec::new)
                        .push(ClickBinding {
                            keys: default_keys.to_string(),
                            item: fn_id.clone(),
                        });
                }
            }
            Some(fn_id)
        });
        if let Some(fn_id) = created {
            self.sync_inputs(cx);
            if let Some((_, input)) = self.keys.iter().find(|(id, _)| id == &fn_id) {
                let handle = input.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
            window.refresh();
            cx.notify();
        }
    }

    fn remove_binding(&mut self, fn_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item_id) = Self::target() else {
            return;
        };
        let fn_id = fn_id.to_string();
        settings::update(cx, |settings| {
            if let Some(path) = settings.find_path(&item_id) {
                if let Some(item) = settings.node_mut(&path) {
                    if let Some(list) = item.click_bindings.as_mut() {
                        list.retain(|binding| binding.item != fn_id);
                    }
                }
            }
            settings.remove_click_function(&fn_id);
        });
        self.keys.retain(|(id, _)| id != &fn_id);
        window.refresh();
        cx.notify();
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
        let item_id = Self::target().unwrap_or_default();
        let (item_label, bindings) = settings::read(|settings| {
            let label = settings
                .find_path(&item_id)
                .and_then(|path| settings.node(&path))
                .map(|item| item.label.clone())
                .unwrap_or_default();
            let bindings = settings
                .find_path(&item_id)
                .and_then(|path| settings.node(&path))
                .and_then(|item| item.click_bindings.clone())
                .unwrap_or_default();
            (label, bindings)
        });
        let mut list = div()
            .id("click-bind-list")
            .flex()
            .flex_col()
            .gap(px(6.))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pr(px(2.));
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
                .w(px(186.))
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
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.remove_binding(&delete_id, window, cx);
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
                                "按住下面的键再左键点这个菜单项，就执行右边的功能（不再执行它本身的动作）。按键可写 Ctrl / Shift / Ctrl+Shift / CapsLock / F8 等任意键与组合；点「键盘」也能选，键盘面板里只选修饰键也行。",
                            )),
                    )
                    .child(list)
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
                                        "「编辑功能」打开常规菜单项编辑窗口（可改名、设多条动作）；不需要的功能点「删除」。",
                                    )),
                            ),
                    ),
            )
    }
}
