//! 菜单「编辑模式」拖拽时的共享状态（各列窗口之间共用）。
//!
//! 菜单每一列是一扇独立小窗。拖动从某一列开始后，鼠标被系统捕获在**源窗口**里
//! （GPUI 在 mouse down 时会 `SetCapture`），所以跨列 / 跨子菜单窗口的落点只能靠
//! 全局光标位置 + 各列窗口的几何反算。落点提示存在这里，每一列渲染时都来读一份。

use std::cell::RefCell;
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

/// 正在拖的那一项。
#[derive(Clone, Debug)]
pub struct DragSource {
    pub menu_index: usize,
    pub id: String,
    pub hint: Option<DropHint>,
}

thread_local! {
    static DRAG: RefCell<Option<DragSource>> = const { RefCell::new(None) };
    /// 「编辑模式开着吗」的线程本地镜像（渲染 / 右键菜单文案用，不用拿 App）
    static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// 拖动中「悬停在子菜单上等它自动展开」的代次：落点一变就 +1，旧定时器作废
    static DWELL_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// 各列最近一次渲染量出来的列宽：拖拽轮询（定时器里没有 Window）要用它分列
    static WIDTHS: RefCell<HashMap<(usize, usize), (u64, Vec<f32>)>> = RefCell::new(HashMap::new());
    /// 进入编辑模式那一刻的菜单项树快照：「取消」时还原用
    static SNAPSHOT: RefCell<Option<(Vec<crate::settings::ItemSetting>, u32)>> =
        const { RefCell::new(None) };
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

/// 开始拖某一项。
pub fn begin(menu_index: usize, id: &str) {
    bump_dwell();
    DRAG.with(|slot| {
        *slot.borrow_mut() = Some(DragSource {
            menu_index,
            id: id.to_string(),
            hint: None,
        });
    });
}

pub fn dragging() -> bool {
    DRAG.with(|slot| slot.borrow().is_some())
}

/// 正在拖的源项 id（只有同一张菜单才返回）。
pub fn source_id(menu_index: usize) -> Option<String> {
    DRAG.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|drag| drag.menu_index == menu_index)
            .map(|drag| drag.id.clone())
    })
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

/// 松开鼠标时取走整份拖拽状态。
pub fn take() -> Option<DragSource> {
    bump_dwell();
    DRAG.with(|slot| slot.borrow_mut().take())
}

/// 取消拖动（退出编辑模式 / 菜单关闭 / 新按下时调）。
pub fn cancel() {
    bump_dwell();
    DRAG.with(|slot| {
        *slot.borrow_mut() = None;
    });
}
