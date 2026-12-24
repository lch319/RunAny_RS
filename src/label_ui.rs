//! 「分隔标记」的小输入框：一个文本框 + 取消 / 确定。
//!
//! 分隔标记只是一行文字，没必要复用「编辑菜单项」那一整套窗口
//! （用户明确要求：就弹个输入框，输完就完事）。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, size, App, Bounds, Context, IntoElement, Render, Styled, Window, WindowBounds,
    WindowOptions,
};

use crate::settings_ui::{ghost_button_tagged, primary_button};
use crate::text_input::TextInput;
use crate::theme;

const WIDTH: f32 = 460.0;
const HEIGHT: f32 = 196.0;

thread_local! {
    /// 正在编辑哪一项（窗口只有一个）
    static TARGET: RefCell<Option<String>> = const { RefCell::new(None) };
    static HANDLE: RefCell<Option<gpui::AnyWindowHandle>> = const { RefCell::new(None) };
}

/// 打开输入框。`id` 是菜单项的 id，确认后把文字写进它的 `label`。
pub fn open(id: &str, initial: &str, cx: &mut App) {
    // 已经开着一个了：直接换目标，不叠窗口
    let existing = HANDLE.with(|slot| slot.borrow().clone());
    if let Some(handle) = existing {
        let alive = handle
            .update(cx, |_view, window, _cx| {
                window.activate_window();
            })
            .is_ok();
        if alive {
            TARGET.with(|slot| *slot.borrow_mut() = Some(id.to_string()));
            cx.refresh_windows();
            return;
        }
    }
    TARGET.with(|slot| *slot.borrow_mut() = Some(id.to_string()));

    let bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let initial = initial.to_string();
    let hwnd_cell: Rc<Cell<Option<isize>>> = Rc::new(Cell::new(None));
    let held = hwnd_cell.clone();
    let before = crate::win32::zed_window_handles();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(crate::chrome::titlebar(crate::i18n::t("分隔标记"))),
            window_decorations: Some(gpui::WindowDecorations::Client),
            kind: gpui::WindowKind::Normal,
            is_resizable: false,
            is_movable: true,
            window_min_size: Some(size(px(WIDTH), px(HEIGHT))),
            focus: true,
            show: true,
            window_background: gpui::WindowBackgroundAppearance::Opaque,
            ..Default::default()
        },
        move |_window, cx| cx.new(|cx| LabelDialog::new(initial.clone(), hwnd_cell, cx)),
    );
    if let Ok(handle) = opened {
        let any: gpui::AnyWindowHandle = handle.into();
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

struct LabelDialog {
    input: gpui::Entity<TextInput>,
    chrome: crate::chrome::Chrome,
}

impl LabelDialog {
    fn new(initial: String, hwnd: Rc<Cell<Option<isize>>>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new(initial, crate::i18n::t("这里写分组标题"), 12.0, cx));
        Self {
            input,
            chrome: crate::chrome::Chrome::new(hwnd),
        }
    }

    /// 自绘标题栏：拖动区 + 标题 + 关闭。
    fn header(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .id("label-header")
            .h(px(36.))
            .flex_none()
            .flex()
            .items_center()
            .px(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::surface())
            .child(
                crate::chrome::drag_area("label-titlebar", &self.chrome)
                    .flex_1()
                    .min_w_0()
                    .child(crate::chrome::title_row(true, crate::i18n::t("分隔标记"))),
            )
            .child(crate::chrome::caption_button_action(
                "✕",
                "label-close",
                cx,
                |_this, _: &gpui::ClickEvent, window, _cx| window.remove_window(),
            ))
            .into_any_element()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).text().trim().to_string();
        let Some(id) = TARGET.with(|slot| slot.borrow().clone()) else {
            window.remove_window();
            return;
        };
        crate::settings::update(cx, move |settings| {
            if let Some(path) = settings.find_path(&id) {
                if let Some(item) = settings.node_mut(&path) {
                    item.label = text;
                }
            }
        });
        // 编辑模式里正在预览别的配置时，`update` 只改内存树：这里显式写回 .runa
        crate::settings::persist_edit_preview(cx);
        HANDLE.with(|slot| *slot.borrow_mut() = None);
        TARGET.with(|slot| *slot.borrow_mut() = None);
        window.remove_window();
        cx.refresh_windows();
    }
}

impl Render for LabelDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface_window())
            .child(self.header(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(16.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .w(px(64.))
                                    .flex_none()
                                    .text_size(px(11.5))
                                    .text_color(theme::ui_text_secondary())
                                    .child(crate::i18n::t("文字")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(28.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(6.))
                                    .bg(theme::surface_sunken())
                                    .border_1()
                                    .border_color(theme::border_strong())
                                    .child(self.input.clone()),
                            ),
                    )
                    // 说明单独一行（以前和按钮挤在一行，窗口一窄就被切开 —— 用户截图里
                    // 「取消」只露出一半、确定干脆看不见）
                    .child(
                        div()
                            .w_full()
                            .text_size(px(10.))
                            .text_color(theme::ui_text_tertiary())
                            .child(crate::i18n::t(
                                "分隔标记不可点击，只在菜单里当分组标题；双击它就能再改",
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(ghost_button_tagged(
                                "label-cancel",
                                crate::i18n::t("取消"),
                                cx.listener(|_this, _: &gpui::ClickEvent, window, _cx| {
                                    HANDLE.with(|slot| *slot.borrow_mut() = None);
                                    TARGET.with(|slot| *slot.borrow_mut() = None);
                                    window.remove_window();
                                }),
                            ))
                            .child(primary_button(
                                crate::i18n::t("确定"),
                                cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                                    this.save(window, cx);
                                }),
                            )),
                    ),
            )
    }
}
