//! 菜单「编辑模式」拖拽时的共享状态（各列窗口之间共用）。
//!
//! 菜单每一列是一扇独立小窗。拖动从某一列开始后，鼠标被系统捕获在**源窗口**里
//! （GPUI 在 mouse down 时会 `SetCapture`），所以跨列 / 跨子菜单窗口的落点只能靠
//! 全局光标位置 + 各列窗口的几何反算。落点提示存在这里，每一列渲染时都来读一份。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// 放到目标项的前面 / 后面 / 里面（变成它的子项）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropKind {
    Before,
    After,
    Into,
}

/// 当前悬停的落点：目标列窗口的层号 + 那一行的菜单项 id + 落法。
#[derive(Clone, Debug)]
pub struct DropHint {
    pub menu_index: usize,
    pub level: usize,
    pub target_id: String,
    pub kind: DropKind,
}

/// 正在拖的那一项（或批量拖动的几项）。
#[derive(Clone, Debug)]
pub struct DragSource {
    pub menu_index: usize,
    /// 第一个是鼠标按下的那一项；批量拖动时后面跟着其他被选中的项
    pub ids: Vec<String>,
    pub hint: Option<DropHint>,
}

thread_local! {
    /// 编辑模式里按 H 临时切换「显示已隐藏项」：None = 跟随设置 `edit_show_hidden`
    static HIDDEN_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// 编辑模式当前是否显示已隐藏项（临时覆盖优先，否则看设置）。
pub fn hidden_shown() -> bool {
    HIDDEN_OVERRIDE
        .with(|slot| slot.get())
        .unwrap_or_else(|| crate::settings::read(|settings| settings.edit_show_hidden))
}

pub fn reset_hidden_shown() {
    HIDDEN_OVERRIDE.with(|slot| slot.set(None));
}

pub fn toggle_hidden_shown() -> bool {
    let next = !hidden_shown();
    HIDDEN_OVERRIDE.with(|slot| slot.set(Some(next)));
    next
}

thread_local! {
    static DRAG: RefCell<Option<DragSource>> = const { RefCell::new(None) };
    /// 编辑模式里被选中的设置 id（Ctrl+点击 / Shift+点击范围 / 拖完后仍保留）。
    /// 只有一个元素时就是普通的「当前项」；多个时右键 / 拖动都按批量处理。
    static SELECTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// Shift 范围选择的锚点 id
    static ANCHOR: RefCell<Option<String>> = const { RefCell::new(None) };
    /// 拖动时因为「在子菜单上停留」自动展开的那些子菜单：`(层号, 那一项的 id)`。
    /// 指针移出它的子树后要按这个记录把它们收起来（手动点击展开的不算）。
    static DWELL_OPEN: RefCell<Vec<(usize, String)>> = const { RefCell::new(Vec::new()) };
    /// 「编辑模式开着吗」的线程本地镜像（渲染 / 右键菜单文案用，不用拿 App）
    static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// 拖动中「悬停在子菜单上等它自动展开」的代次：落点一变就 +1，旧定时器作废
    static DWELL_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// 各列最近一次渲染量出来的列宽：拖拽轮询（定时器里没有 Window）要用它分列
    static WIDTHS: RefCell<HashMap<(usize, usize), (u64, Vec<f32>)>> = RefCell::new(HashMap::new());
    /// 进入编辑模式那一刻的菜单项树快照：「取消」时还原用
    static SNAPSHOT: RefCell<Option<(Vec<crate::settings::ItemSetting>, u32)>> =
        const { RefCell::new(None) };
    /// 正在原地重命名（哪一列在显示输入框由 ColumnView 自己记；这里只是全局面包屑，
    /// 用来让菜单的全局按键拦截在改名期间把按键全交给输入框）
    static RENAMING: Cell<bool> = const { Cell::new(false) };
    /// F2 / 右键「重命名」发起的改名请求：哪一列渲染到这一项就进入原地重命名
    static RENAME_REQUEST: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Ctrl+X 剪切待移动：记下当时的剪贴板文本，粘贴时文本还对得上才删原项
    static EDIT_CUT: RefCell<Option<(String, Vec<String>)>> = const { RefCell::new(None) };
    /// 从资源管理器 / 浏览器往编辑菜单里拖东西时的落点提示（和内部拖动的 DRAG.hint 分开存）
    static EXTERNAL_HINT: RefCell<Option<DropHint>> = const { RefCell::new(None) };
}

// ---- 编辑模式：原地重命名 / 剪切粘贴 ----

pub fn request_rename(id: &str) {
    RENAME_REQUEST.with(|slot| *slot.borrow_mut() = Some(id.to_string()));
}

pub fn peek_rename_request() -> Option<String> {
    RENAME_REQUEST.with(|slot| slot.borrow().clone())
}

pub fn clear_rename_request() {
    RENAME_REQUEST.with(|slot| *slot.borrow_mut() = None);
}

pub fn set_renaming(on: bool) {
    RENAMING.with(|slot| slot.set(on));
}

pub fn is_renaming() -> bool {
    RENAMING.with(|slot| slot.get())
}

pub fn set_cut_marker(payload: &str, ids: Vec<String>) {
    EDIT_CUT.with(|slot| *slot.borrow_mut() = Some((payload.to_string(), ids)));
}

pub fn clear_cut_marker() {
    EDIT_CUT.with(|slot| *slot.borrow_mut() = None);
}

/// 粘贴时调用：剪贴板文本和剪切时写进去的一致才返回待删除的原项 id。
pub fn take_cut_if_payload(text: &str) -> Vec<String> {
    EDIT_CUT.with(|slot| {
        let mut guard = slot.borrow_mut();
        match guard.as_ref() {
            Some((payload, _)) if payload == text => guard.take().map(|(_, ids)| ids).unwrap_or_default(),
            Some(_) => {
                *guard = None;
                Vec::new()
            }
            None => Vec::new(),
        }
    })
}

/// 记下进入编辑模式前的菜单树（取消时还原）。
pub fn store_snapshot(items: Vec<crate::settings::ItemSetting>, next_id: u32) {
    SNAPSHOT.with(|slot| {
        *slot.borrow_mut() = Some((items, next_id));
    });
}

/// 取走编辑快照（点「取消」时用）。
pub fn take_snapshot() -> Option<(Vec<crate::settings::ItemSetting>, u32)> {
    SNAPSHOT.with(|slot| slot.borrow_mut().take())
}

/// 清掉编辑快照（确认 / 直接退出 / 菜单关闭）。
pub fn clear_snapshot() {
    SNAPSHOT.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

pub fn cache_widths(menu_index: usize, level: usize, revision: u64, widths: &[f32]) {
    WIDTHS.with(|slot| {
        slot.borrow_mut()
            .insert((menu_index, level), (revision, widths.to_vec()));
    });
}

pub fn cached_widths(menu_index: usize, level: usize, revision: u64) -> Option<Vec<f32>> {
    WIDTHS.with(|slot| {
        slot.borrow()
            .get(&(menu_index, level))
            .filter(|(rev, _)| *rev == revision)
            .map(|(_, widths)| widths.clone())
    })
}

pub fn bump_dwell() -> u64 {
    DWELL_GEN.with(|slot| {
        let next = slot.get().wrapping_add(1);
        slot.set(next);
        next
    })
}

pub fn dwell_gen() -> u64 {
    DWELL_GEN.with(|slot| slot.get())
}

pub fn set_active(on: bool) {
    ACTIVE.with(|slot| slot.set(on));
}

pub fn active() -> bool {
    ACTIVE.with(|slot| slot.get())
}

/// 开始拖某一项（或一批项）。`ids[0]` 是鼠标按下的那一项。
pub fn begin(menu_index: usize, ids: &[String]) {
    bump_dwell();
    if ids.is_empty() {
        return;
    }
    DRAG.with(|slot| {
        *slot.borrow_mut() = Some(DragSource {
            menu_index,
            ids: ids.to_vec(),
            hint: None,
        });
    });
}

pub fn dragging() -> bool {
    DRAG.with(|slot| slot.borrow().is_some())
}

/// 正在拖的源项 id（只有同一张菜单才返回；批量拖动时只返回第一个）。
pub fn source_id(menu_index: usize) -> Option<String> {
    DRAG.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|drag| drag.menu_index == menu_index)
            .and_then(|drag| drag.ids.first().cloned())
    })
}

/// 正在拖的全部源项 id（同一张菜单）。
pub fn source_ids(menu_index: usize) -> Vec<String> {
    DRAG.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|drag| drag.menu_index == menu_index)
            .map(|drag| drag.ids.clone())
            .unwrap_or_default()
    })
}

/// 这一项是不是正在被拖（批量拖动时所有被拖的项都算）。
pub fn is_dragged(menu_index: usize, id: &str) -> bool {
    DRAG.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|drag| drag.menu_index == menu_index)
            .map(|drag| drag.ids.iter().any(|source| source == id))
            .unwrap_or(false)
    })
}

// ---- 编辑模式的批量选择 ----

pub fn selection() -> Vec<String> {
    SELECTED.with(|slot| slot.borrow().clone())
}

pub fn selected_count() -> usize {
    SELECTED.with(|slot| slot.borrow().len())
}

pub fn is_selected(id: &str) -> bool {
    SELECTED.with(|slot| slot.borrow().iter().any(|item| item == id))
}

/// 换成只看选中这一个（普通点击）。
pub fn select_only(id: &str) {
    SELECTED.with(|slot| {
        let mut guard = slot.borrow_mut();
        guard.clear();
        guard.push(id.to_string());
    });
    ANCHOR.with(|slot| *slot.borrow_mut() = Some(id.to_string()));
}

/// Ctrl+点击：有就删掉、没有就加上（被移除的那个不再算锚点）。
pub fn toggle_selected(id: &str) -> bool {
    let now_selected = SELECTED.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(pos) = guard.iter().position(|item| item == id) {
            guard.remove(pos);
            false
        } else {
            guard.push(id.to_string());
            true
        }
    });
    ANCHOR.with(|slot| *slot.borrow_mut() = Some(id.to_string()));
    now_selected
}

/// Shift+点击：把 ids 整批换成给定范围（保持顺序）。
pub fn select_range(ids: Vec<String>) {
    SELECTED.with(|slot| *slot.borrow_mut() = ids);
}

pub fn selection_anchor() -> Option<String> {
    ANCHOR.with(|slot| slot.borrow().clone())
}

pub fn set_selection_anchor(id: Option<&str>) {
    ANCHOR.with(|slot| *slot.borrow_mut() = id.map(str::to_string));
}

/// 清掉已经不存在（被删掉 / 被移进别处）的选中项。
pub fn retain_selected(keep: impl Fn(&str) -> bool) {
    SELECTED.with(|slot| {
        slot.borrow_mut().retain(|id| keep(id));
    });
}

pub fn clear_selection() {
    SELECTED.with(|slot| slot.borrow_mut().clear());
    ANCHOR.with(|slot| *slot.borrow_mut() = None);
}

/// 记下「因为悬停自动展开」的子菜单（按层号 + 项 id）。
pub fn push_dwell_open(level: usize, id: &str) {
    DWELL_OPEN.with(|slot| {
        let mut list = slot.borrow_mut();
        if !list.iter().any(|(lvl, one)| *lvl == level && one == id) {
            list.push((level, id.to_string()));
        }
    });
}

pub fn dwell_opened() -> Vec<(usize, String)> {
    DWELL_OPEN.with(|slot| slot.borrow().clone())
}

pub fn set_dwell_opened(list: Vec<(usize, String)>) {
    DWELL_OPEN.with(|slot| *slot.borrow_mut() = list);
}

pub fn clear_dwell_opened() {
    DWELL_OPEN.with(|slot| slot.borrow_mut().clear());
}

/// 源窗口算出的落点，存给所有列窗口渲染提示用。返回有没有变。
pub fn set_hint(menu_index: usize, hint: Option<DropHint>) -> bool {
    DRAG.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(drag) = guard.as_mut().filter(|drag| drag.menu_index == menu_index) else {
            return false;
        };
        let same = match (&drag.hint, &hint) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.level == b.level && a.target_id == b.target_id && a.kind == b.kind
            }
            _ => false,
        };
        if same {
            return false;
        }
        drag.hint = hint;
        true
    })
}

/// 某一列要画的落点提示（层号不对就 None）。
pub fn hint_for(menu_index: usize, level: usize) -> Option<DropHint> {
    DRAG.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|drag| drag.menu_index == menu_index)
            .and_then(|drag| drag.hint.clone())
            .filter(|hint| hint.level == level)
    })
}

/// 外部拖入（文件管理器 / 浏览器）时的落点提示；返回有没有变化。
pub fn set_external_hint(hint: Option<DropHint>) -> bool {
    EXTERNAL_HINT.with(|slot| {
        let mut guard = slot.borrow_mut();
        let same = match (&*guard, &hint) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.menu_index == b.menu_index
                    && a.level == b.level
                    && a.target_id == b.target_id
                    && a.kind == b.kind
            }
            _ => false,
        };
        if same {
            return false;
        }
        *guard = hint;
        true
    })
}

pub fn external_hint() -> Option<DropHint> {
    EXTERNAL_HINT.with(|slot| slot.borrow().clone())
}

pub fn external_hint_for(menu_index: usize, level: usize) -> Option<DropHint> {
    EXTERNAL_HINT.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|hint| hint.menu_index == menu_index && hint.level == level)
            .cloned()
    })
}

pub fn clear_external_hint() -> bool {
    set_external_hint(None)
}

/// 松开鼠标时取走整份拖拽状态。
pub fn take() -> Option<DragSource> {
    bump_dwell();
    clear_dwell_opened();
    DRAG.with(|slot| slot.borrow_mut().take())
}

/// 取消拖动（退出编辑模式 / 菜单关闭 / 新按下时调）。
pub fn cancel() {
    bump_dwell();
    clear_dwell_opened();
    DRAG.with(|slot| {
        *slot.borrow_mut() = None;
    });
    EXTERNAL_HINT.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_marker_only_moves_when_clipboard_payload_matches() {
        clear_cut_marker();
        set_cut_marker("payload-a", vec!["x".into(), "y".into()]);
        assert!(take_cut_if_payload("payload-b").is_empty());
        // 文本对不上一次就作废，不会以后误删原项
        assert!(take_cut_if_payload("payload-a").is_empty());
        set_cut_marker("payload-a", vec!["x".into()]);
        assert_eq!(take_cut_if_payload("payload-a"), vec!["x".to_string()]);
        assert!(take_cut_if_payload("payload-a").is_empty());
    }

    #[test]
    fn rename_request_round_trips_and_clears() {
        clear_rename_request();
        request_rename("item-1");
        assert_eq!(peek_rename_request().as_deref(), Some("item-1"));
        clear_rename_request();
        assert_eq!(peek_rename_request(), None);
        set_renaming(true);
        assert!(is_renaming());
        set_renaming(false);
        assert!(!is_renaming());
    }
}
