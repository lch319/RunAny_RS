//! 菜单会话 + 窗口池。
//!
//! ## 为什么要有「窗口池」
//!
//! GPUI 的 `App::open_window` 在 Windows 上会给新窗口新建一整套 DirectX 渲染器
//! （建管线 + 建 swapchain），实测一次 **约 380ms**。级联菜单每一级都要一个窗口，
//! 如果每次弹菜单都现建，手感和卡顿都会很难受。
//!
//! 所以这里启动时就把「每一层一个窗口」预创建好、`SW_HIDE` 藏起来。
//! 之后打开菜单只做「移动 + 改尺寸 + 显示」，实测 12ms 出菜单。
//!
//! ## 窗口位置
//!
//! - 第 0 列客户区左上角 = 光标位置（只有第一列都放不下时才夹）；
//! - 第 L 列 = 第 L-1 列里「被高亮那一行」的左上角（父列滚动偏移要算进去）；
//! - 右侧放不下就**翻到父列左边**（和系统菜单一样），不会跑出屏幕；
//! - 高度按「从列顶到屏幕底还剩多少」夹，夹出来的部分变成列内滚动（见 `column.rs`）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    point, px, size, AnyWindowHandle, App, AppContext, BorrowAppContext, Bounds, Entity, Global,
    Focusable, KeystrokeEvent, Pixels, Point, SharedString, Subscription, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};

use crate::column::ColumnView;
use crate::cursor;
use crate::host::AppStateHandle;
use crate::hotstring::Replay;
use crate::layout::{self, FRAME_INSET};
use crate::settings::{self, ActionKind, ActionStep, BuiltinAction};
use crate::state::MenuState;
use crate::win32;

/// 失焦（点到别的窗口）时是否自动收起
const CLOSE_ON_FOCUS_LOST: bool = true;
/// 显示/藏完窗口后多久之内不算「用户点走了」（藏窗口会引起系统级的焦点抖动）
const FOCUS_GRACE: Duration = Duration::from_millis(200);
/// 池里窗口的初始高度（真正显示时会 resize）
const INITIAL_HEIGHT: f32 = 180.0;
/// 能不能移动窗口（决定用「池化 + 移动」还是「每次重建」）
const CAN_MOVE_WINDOWS: bool = cfg!(windows);
/// 菜单关掉以后，静置多久就把窗口池收掉。
///
/// 一个窗口的交换链 + MSAA 中间纹理 + 图集都是按窗口分的 GPU 缓冲，
/// 菜单用完这些窗口只是藏起来，内存却一直占着 —— 而后台挂着的时候它们
/// 一点用都没有。25 秒是个折中：连开两三次菜单不会来回建，
/// 真正放下不用了就把几十兆还给系统（下次弹菜单现建一列 16 ms 量级）。
const IDLE_SHRINK: Duration = Duration::from_secs(25);

/// 打开耗时打点：`GPUI_MENU_TIMING=1` 时在控制台打一行各阶段毫秒数。
pub(crate) fn timing_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("GPUI_MENU_TIMING").is_some())
}

macro_rules! timing {
    ($t0:expr, $($arg:tt)*) => {
        if crate::popup::timing_enabled() {
            println!("[timing] +{:>4}ms  {}", $t0.elapsed().as_millis(), format!($($arg)*));
        }
    };
}
pub(crate) use timing;

struct Slot {
    handle: AnyWindowHandle,
    hwnd: Option<isize>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    on_screen: bool,
    /// 上一次把它画出来时菜单树是哪一版（`MenuState::revision`）。
    /// 内容换了但窗口尺寸恰好没变时（比如「显示全部菜单」换出来的树刚好一样高），
    /// 光看尺寸不会重画 —— 屏幕上就会留着旧内容。
    revision: u64,
    /// 当前是不是「临时退出置顶层」的状态（输入法候选窗期间 / 编辑模式）。
    /// 只有它为真时，下一次 sync 才需要把置顶重新按上去。
    topmost_off: bool,
    /// 当前是不是「编辑模式的任务栏窗口」（`WS_EX_APPWINDOW` + 标题）。
    /// 退出编辑模式 / 关菜单时要按它恢复成普通工具窗。
    edit_chrome: bool,
}

pub(crate) struct Live {
    /// 第 0 列客户区左上角（逻辑像素，屏幕坐标）
    origin: Point<Pixels>,
    screen: Bounds<Pixels>,
    scale: f32,
    /// 打开菜单前的前台窗口，关闭时把焦点还给它
    previous_foreground: isize,
    /// 每一列当前的卡片高度（键盘翻页时算可见区间要用）
    heights: Vec<f32>,
    _keys: Subscription,
}

/// 一张开着的菜单（每张各有一套窗口 / 树 / 状态）。
///
/// 以前 `MenuHost` 只有一份 `slots/live/state`，所以「菜单2 一呼出就把菜单1 关掉」。
/// 现在一期一张：置顶的菜单留着，新的那份另起一套，各管各的。
pub struct MenuInstance {
    pub(crate) state: Entity<MenuState>,
    pub(crate) search: Entity<crate::text_input::TextInput>,
    pub(crate) slots: Vec<Slot>,
    pub(crate) live: Option<Live>,
    pub(crate) pinned: bool,
    grace: Option<std::time::Instant>,
    /// 打开这张菜单那一刻的鼠标点击计数（`click_tick`）。
    /// 只有**比它更新**的点击才算「用户在菜单打开之后点了一下」——
    /// 打开菜单的那一下点击（托盘 / 悬浮按钮）来了也不算「点走了」。
    open_tick: u64,
    sync_retry: u8,
    /// 这张菜单是**哪套配置**弹出来的（空 = 当前配置的正式名字）
    profile: String,
    /// 这张菜单是「临时切到某套配置」弹出来的：收掉它时要切回这份
    restore: Option<String>,
    /// 弹出来那一刻的菜单树快照：这张菜单停下之后，别的配置怎么切都不影响它，
    /// 点击执行 / 右键也都按这份快照找项（不会串到别的配置里同 id 的项）
    items: Vec<crate::settings::ItemSetting>,
    next_id: u32,
}

pub struct MenuHost {
    /// 开着的菜单（最后一个是当前活动的）
    menus: Vec<MenuInstance>,
    active: usize,
    /// 临时切过配置的栈：每呼出一张「别的配置」的菜单压一层，关掉时逐层还原
    restore_stack: Vec<String>,
}

impl Global for MenuHost {}

/// 让 `MenuHost` **直接当成当前那张菜单**用：字段访问会自动走到活动实例上。
///
/// 这样一来，原来那几十处 `host.slots` / `host.live` / `host.state` 一行都不用改 ——
/// 多菜单改造才可能在一轮里做完而不是把整个 popup.rs 翻一遍。
impl std::ops::Deref for MenuHost {
    type Target = MenuInstance;
    fn deref(&self) -> &MenuInstance {
        self.a()
    }
}

impl std::ops::DerefMut for MenuHost {
    fn deref_mut(&mut self) -> &mut MenuInstance {
        self.a_mut()
    }
}

impl MenuHost {
    /// 当前活动的那张菜单。**永远有一份**（初始化时就建了一个空的），
    /// 所以访问器不用 `Option`，几百处 `host.slots` 的写法可以原样留着。
    pub fn a(&self) -> &MenuInstance {
        &self.menus[self.active]
    }

    pub fn a_mut(&mut self) -> &mut MenuInstance {
        &mut self.menus[self.active]
    }

    /// 菜单现在是不是开着（设置窗口里的「预览」按钮要用）。
    pub fn is_open(&self) -> bool {
        self.a().live.is_some()
    }

    pub fn is_pinned(&self) -> bool {
        self.a().pinned
    }

    /// 这张菜单开着、而且是置顶的（"再呼一张不关它"要判断这个）。
    pub fn has_pinned_open(&self) -> bool {
        self.menus.iter().any(|menu| menu.live.is_some() && menu.pinned)
    }

    pub fn active_profile(&self) -> &str {
        &self.a().profile
    }

    pub fn active_items(&self) -> &[crate::settings::ItemSetting] {
        &self.a().items
    }
}

/// 菜单开着吗（设置界面读它决定按钮文案）。
/// 菜单现在开着吗（跨线程可读：悬浮按钮的看门狗据此避开菜单）。
static OPEN_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_open_flag() -> bool {
    OPEN_FLAG.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_open_flag(open: bool) {
    OPEN_FLAG.store(open, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<MenuHost>()
        .map(|host| host.is_open())
        .unwrap_or(false)
}

/// 当前菜单（活动那张）的列窗口：`(层号, 窗口句柄)`，从低层到高层。
/// 给「编辑模式」跨列拖动时按全局光标找落点用。
pub(crate) fn edit_columns(menu_index: usize, cx: &App) -> Vec<(usize, isize)> {
    cx.try_global::<MenuHost>()
        .and_then(|host| host.menus.get(menu_index))
        .map(|menu| {
            menu.slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.on_screen)
                .filter_map(|(level, slot)| slot.hwnd.map(|hwnd| (level, hwnd)))
                .collect()
        })
        .unwrap_or_default()
}

/// 进入 / 退出「编辑模式」（在弹出菜单里直接拖动菜单项调整布局）。
pub fn set_edit_mode(cx: &mut App, on: bool) {
    set_edit_mode_exit(cx, on, false);
}

/// 编辑模式点「✓」：保留改动，退出编辑模式。
pub fn confirm_edit_mode(cx: &mut App) {
    if crate::menu_edit::active() {
        set_edit_mode_exit(cx, false, false);
    }
}

/// 编辑模式点「✕」：把菜单还原回进入编辑模式前的样子，再退出。
pub fn cancel_edit_mode(cx: &mut App) {
    if crate::menu_edit::active() {
        set_edit_mode_exit(cx, false, true);
    }
}

fn set_edit_mode_exit(cx: &mut App, on: bool, revert: bool) {
    let Some(state) = cx
        .try_global::<MenuHost>()
        .and_then(|host| host.live.as_ref().map(|_| host.state.clone()))
    else {
        return;
    };
    if on && !crate::layout::is_full_menu() {
        crate::hint::show_tip(
            cx,
            crate::i18n::t("只有完整菜单可以编辑布局"),
        );
        return;
    }
    crate::menu_edit::cancel();
    crate::menu_edit::clear_selection();
    if on {
        // 进编辑模式前先把整棵菜单树留一份，点「取消」时原样还原
        let (items, next_id) = settings::read(|settings| (settings.items.clone(), settings.next_id));
        crate::menu_edit::store_snapshot(items, next_id);
    } else if revert {
        if let Some((items, next_id)) = crate::menu_edit::take_snapshot() {
            crate::settings::restore_items_snapshot(cx, items, next_id);
            // 预览别的配置时 update 不写 `.runa`：这里显式写回去
            crate::settings::persist_edit_preview(cx);
        }
    } else {
        crate::menu_edit::clear_snapshot();
    }
    crate::menu_edit::set_active(on);
    // 进入 / 离开编辑模式都回到设置里的默认（临时按 H 切换的不带出去）；
    // 改名请求 / 剪切标记也一并清掉
    crate::menu_edit::reset_hidden_shown();
    crate::menu_edit::clear_rename_request();
    crate::menu_edit::set_renaming(false);
    crate::menu_edit::clear_cut_marker();
    if on {
        // 搜索框先清空：编辑模式按完整菜单来，不让搜索词筛掉项
        let input = cx.global::<MenuHost>().a().search.clone();
        input.update(cx, |input, cx| input.set_text("", cx));
    }
    state.update(cx, |state, cx| {
        if on {
            state.enter_edit_mode();
        } else {
            state.set_edit_mode(false);
            // 退出编辑（含「取消」还原了设置）：菜单树按最新设置重收，别留着旧项
            state.reload_after_edit();
        }
        cx.notify();
    });
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        if let Some(live) = host.live.as_mut() {
            live.heights.clear();
        }
        for slot in host.slots.iter_mut() {
            slot.revision = 0;
            if on {
                // 编辑模式：全部列先退出置顶层（不再压着别的窗口）
                if let Some(hwnd) = slot.hwnd {
                    let _ = win32::set_topmost(hwnd, "off");
                }
                slot.topmost_off = true;
            }
        }
    });
    sync(cx);
    if on {
        apply_edit_chrome(cx, true);
        // `set_edit_taskbar` 靠「隐藏再显示」刷新任务栏按钮，这一步会把窗口的 z 序 /
        // 前台弄丢：刚按 F2 进来时会发现编辑模式整块跑到别的窗口后面看不见了。
        // 样式全部切完后，重新把各列抬回当前层级的最前面，并把前台交回第 0 列。
        bring_edit_columns_front(cx);
    } else {
        apply_edit_chrome(cx, false);
        // 退出编辑模式后恢复置顶 / 尺寸（标题栏没了，行区域变高）
        sync(cx);
        // 同理：退出时切回工具窗的「隐藏再显示」会丢掉前台，watchdog 下一拍就会
        // 把它当成「用户点了别的窗口」而收掉菜单（点 ✓ / ✕ 后菜单消失）。
        bring_edit_columns_front(cx);
    }
    cx.refresh_windows();
}

/// 进入 / 退出编辑模式后把菜单各列重新抬到最前，并把前台交回第 0 列。
///
/// 编辑模式本身是非置顶的（方便别的窗口盖住它、从任务栏点回来），所以进入时只能
/// 用 `raise_window_soft` 抬到普通窗口最上面；退出后已经恢复置顶，用 `raise_window`
/// 维持各列之间的层级（后面的列压在父列上面）。
fn bring_edit_columns_front(cx: &mut App) {
    let (topmost, hwnds) = {
        let Some(host) = cx.try_global::<MenuHost>() else {
            return;
        };
        let topmost = !crate::menu_edit::active();
        let mut out: Vec<isize> = host
            .a()
            .slots
            .iter()
            .filter(|slot| slot.on_screen)
            .filter_map(|slot| slot.hwnd)
            .collect();
        for (index, menu) in host.menus.iter().enumerate() {
            if index == host.active {
                continue;
            }
            out.extend(
                menu.slots
                    .iter()
                    .filter(|slot| slot.on_screen)
                    .filter_map(|slot| slot.hwnd),
            );
        }
        (topmost, out)
    };
    if hwnds.is_empty() {
        return;
    }
    // 先把前台交回第 0 列（任务栏窗口 / 当前编辑列），再按列顺序抬一遍
    win32::set_foreground(hwnds[0]);
    for hwnd in hwnds {
        if topmost {
            win32::raise_window(hwnd);
        } else {
            win32::raise_window_soft(hwnd);
        }
    }
}

/// 编辑模式的任务栏 / 标题栏：只给第 0 列开（其它列仍是工具窗）。
///
/// `on=true` 时把第 0 列变成任务栏窗口并改标题；`on=false` 时所有列恢复成
/// 普通菜单窗口（工具窗、恢复置顶、按设置恢复不抢焦点）。
fn apply_edit_chrome(cx: &mut App, on: bool) {
    let no_activate = settings::read(|settings| settings.menu_no_focus);
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        for menu in host.menus.iter_mut() {
            for (level, slot) in menu.slots.iter_mut().enumerate() {
                let Some(hwnd) = slot.hwnd else {
                    continue;
                };
                let want = on && slot.on_screen && level == 0;
                if want && !slot.edit_chrome {
                    win32::set_edit_taskbar(
                        hwnd,
                        true,
                        crate::i18n::t("菜单编辑模式 - RunAny_RS"),
                        false,
                    );
                    // 切到任务栏窗口（APPWINDOW）后 Win11 的 DWM 往往重新描出可见边框：
                    // 再关一次，保持和普通菜单一样干净
                    let _ = win32::set_window_border(hwnd, None, 0);
                    slot.edit_chrome = true;
                } else if !want && slot.edit_chrome {
                    win32::set_edit_taskbar(hwnd, false, "", no_activate);
                    let _ = win32::set_window_border(hwnd, None, 0);
                    slot.edit_chrome = false;
                }
                if on {
                    if slot.on_screen {
                        let _ = win32::set_topmost(hwnd, "off");
                        slot.topmost_off = true;
                    }
                } else {
                    slot.topmost_off = false;
                    if slot.on_screen {
                        let _ = win32::set_topmost(hwnd, "on");
                    }
                }
            }
        }
    });
}

/// 编辑模式：按 H 临时显示 / 隐藏「已隐藏项」（不改设置，退出编辑模式恢复默认）。
pub fn toggle_edit_hidden_items(cx: &mut App) {
    if !crate::menu_edit::active() {
        return;
    }
    crate::menu_edit::toggle_hidden_shown();
    let state = cx
        .try_global::<MenuHost>()
        .and_then(|host| host.live.as_ref().map(|_| host.state.clone()));
    if let Some(state) = state {
        state.update(cx, |state, cx| {
            state.reload_for_edit();
            cx.notify();
        });
    }
    after_edit_layout_change(cx);
    cx.refresh_windows();
}

/// 编辑模式下拖完一项：设置已经改了，把窗口尺寸/重画对齐到新的菜单树。
pub fn after_edit_layout_change(cx: &mut App) {
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        if let Some(live) = host.live.as_mut() {
            live.heights.clear();
        }
        for slot in host.slots.iter_mut() {
            slot.revision = 0;
            slot.height = -1.0;
            slot.width = -1.0;
        }
    });
    sync(cx);
    cx.refresh_windows();
}

/// 编辑模式拖动：按全局光标位置 + 各列窗口几何算当前落点。
///
/// 不依赖某个窗口的鼠标事件（拖出源窗口后系统捕获只把事件发给源窗口、
/// 出了窗口甚至收不到移动）—— 所以由鼠标移动和 30ms 轮询共用来算。
fn edit_real_item(id: &str) -> bool {
    crate::settings::read(|settings| settings.find_path(id)).is_some()
}

fn edit_nearest_hint(
    slice: &[crate::menu::MenuEntry],
    row: usize,
) -> Option<(String, crate::menu_edit::DropKind)> {
    use crate::menu_edit::DropKind;
    for j in (0..row.min(slice.len())).rev() {
        if let Some(id) = slice[j].edit_id() {
            if edit_real_item(id) {
                return Some((id.to_string(), DropKind::After));
            }
        }
    }
    for entry in slice.iter().skip(row.min(slice.len())) {
        if let Some(id) = entry.edit_id() {
            if edit_real_item(id) {
                return Some((id.to_string(), DropKind::Before));
            }
        }
    }
    None
}

fn edit_target_ok(from: &str, to: &str) -> bool {
    if from == to {
        return false;
    }
    crate::settings::read(|settings| {
        let Some(from_path) = settings.find_path(from) else {
            return false;
        };
        let Some(to_path) = settings.find_path(to) else {
            return false;
        };
        !to_path.starts_with(&from_path)
    })
}

pub(crate) fn edit_drop_hint(
    menu_index: usize,
    cx: &App,
) -> Option<crate::menu_edit::DropHint> {
    let source_id = crate::menu_edit::source_id(menu_index)?;
    drop_target_at_cursor_inner(menu_index, cx, Some(&source_id))
}

/// 按全局光标位置 + 各列窗口几何算当前拖放落点（不要求正在内部拖动）。
/// 外部拖入（文件管理器 / 浏览器）也用它判断最后松手的位置。
pub(crate) fn drop_target_at_cursor(
    menu_index: usize,
    cx: &App,
) -> Option<crate::menu_edit::DropHint> {
    drop_target_at_cursor_inner(menu_index, cx, None)
}

fn drop_target_at_cursor_inner(
    menu_index: usize,
    cx: &App,
    source_id: Option<&str>,
) -> Option<crate::menu_edit::DropHint> {
    use crate::menu_edit::DropKind;
    let (cx_phys, cy_phys) = crate::win32::cursor_position();
    let columns = edit_columns(menu_index, cx);
    let state = cx
        .try_global::<MenuHost>()
        .and_then(|host| host.menus.get(menu_index))
        .map(|menu| menu.state.clone())?;
    let snapshot = state.read(cx);
    // 高层窗口画在低层上面：倒着找，命中的优先
    for (level, hwnd) in columns.into_iter().rev() {
        let Some((ox, oy)) = win32::client_origin(hwnd) else {
            continue;
        };
        let Some((cw, ch)) = win32::client_size(hwnd) else {
            continue;
        };
        if cw <= 0 || ch <= 0 {
            continue;
        }
        let scale = win32::window_scale(hwnd).unwrap_or(1.0).max(0.1);
        let lx = (cx_phys - ox) as f32 / scale;
        let ly = (cy_phys - oy) as f32 / scale;
        let w_log = cw as f32 / scale;
        let h_log = ch as f32 / scale;
        if lx < 0.0 || ly < 0.0 || lx > w_log || ly > h_log {
            continue;
        }
        let entries = snapshot.entries(level);
        if entries.is_empty() {
            // 空的子菜单列：整列都是这个子菜单的子项区域 → 目标是它的父项（Into）
            if level > 0 {
                let parent_id = snapshot
                    .path
                    .get(level - 1)
                    .and_then(|&idx| snapshot.entries(level - 1).get(idx))
                    .and_then(|entry| entry.edit_id())
                    .map(str::to_string);
                if let Some(parent_id) = parent_id {
                    if edit_real_item(&parent_id)
                        && source_id.map_or(true, |src| edit_target_ok(src, &parent_id))
                    {
                        return Some(crate::menu_edit::DropHint {
                            menu_index,
                            level,
                            target_id: parent_id,
                            kind: DropKind::Into,
                        });
                    }
                }
            }
            continue;
        }
        let viewport = layout::row_viewport(level, h_log);
        if viewport <= 0.0 {
            continue;
        }
        let row_top = layout::row_top(level);
        let scroll = snapshot.scroll_of(level);
        // 在列表上方（标题栏 / 顶边）落下的按第一项之前算；下方由 picked=None 兜底到末尾
        let y_rel = (ly - row_top + scroll).max(0.0);
        let widths = crate::menu_edit::cached_widths(menu_index, level, snapshot.revision)
            .unwrap_or_else(|| {
                layout::column_widths_with(entries, &|text, size| {
                    layout::estimate_width(text, size)
                })
            });
        let groups = layout::groups(entries);
        let mut left = 0.0_f32;
        let mut best_group: Option<(usize, usize)> = None;
        let mut best_dist = f32::MAX;
        for (g, &(start, end)) in groups.iter().enumerate() {
            let pw = widths.get(g).copied().unwrap_or_else(layout::panel_width);
            let dist = if lx >= left && lx <= left + pw {
                0.0
            } else if lx < left {
                left - lx
            } else {
                lx - (left + pw)
            };
            if dist < best_dist {
                best_dist = dist;
                best_group = Some((start, end));
            }
            left += pw + layout::COLUMN_GAP;
        }
        let (start, end) = best_group?;
        let slice = &entries[start..end];
        let mut acc = 0.0_f32;
        let mut picked: Option<(usize, f32, f32)> = None;
        for (i, entry) in slice.iter().enumerate() {
            let h = layout::entry_height(entry);
            if h <= 0.0 {
                continue;
            }
            if y_rel < acc + h {
                picked = Some((i, y_rel - acc, h));
                break;
            }
            acc += h;
        }
        let target = match picked {
            Some((i, off, h)) => match &slice[i] {
                crate::menu::MenuEntry::Item(item) if edit_real_item(item.id.as_ref()) => {
                    let is_sub = !item.children.is_empty();
                    let kind = if is_sub && off >= h * 0.25 && off <= h * 0.75 {
                        DropKind::Into
                    } else if off < h * 0.5 {
                        DropKind::Before
                    } else {
                        DropKind::After
                    };
                    Some((item.id.to_string(), kind))
                }
                // 分隔线 / 分隔标记 / 多列符也能当落点（前面 / 后面，不能塞进去）
                entry => match entry.edit_id() {
                    Some(id) if edit_real_item(id) => Some((
                        id.to_string(),
                        if off < h * 0.5 {
                            DropKind::Before
                        } else {
                            DropKind::After
                        },
                    )),
                    _ => edit_nearest_hint(slice, i),
                },
            },
            None => edit_nearest_hint(slice, slice.len()),
        };
        let (target_id, kind) = target?;
        if let Some(source_id) = source_id {
            if !edit_target_ok(source_id, &target_id) {
                return None;
            }
        }
        return Some(crate::menu_edit::DropHint {
            menu_index,
            level,
            target_id,
            kind,
        });
    }
    None
}

/// 算落点并更新给所有列窗口；落到可展开的子菜单上停留 420ms 自动展开它。
pub(crate) fn update_edit_drag_hint(menu_index: usize, cx: &mut App) {
    // 批量拖动时：落点不能是正在被拖的这些项自己（否则拖一下只是把它们互相换位）
    let dragging_ids = crate::menu_edit::source_ids(menu_index);
    let hint = edit_drop_hint(menu_index, cx).filter(|hint| {
        !dragging_ids.iter().any(|id| id == &hint.target_id)
    });
    if !crate::menu_edit::set_hint(menu_index, hint.clone()) {
        return;
    }
    // 拖动时「停在子菜单上自动展开」的那些列：指针移出它的子树（换到别的行 / 移出菜单）
    // 就收起来 —— 以前只负责展开，移开后子菜单一直挂着（群友反馈）。
    // 还停在它自己或它的子孙上就留着（方便继续往子菜单里拖）。
    let mut collapsed_any = false;
    {
        let state = cx
            .try_global::<MenuHost>()
            .and_then(|host| host.menus.get(menu_index))
            .map(|menu| menu.state.clone());
        let target = hint.as_ref().map(|hint| hint.target_id.clone());
        let mut keep: Vec<(usize, String)> = Vec::new();
        for (lvl, opened_id) in crate::menu_edit::dwell_opened() {
            let still_under = target.as_ref().is_some_and(|tid| {
                crate::settings::read(|settings| {
                    let Some(opened_path) = settings.find_path(&opened_id) else {
                        return false;
                    };
                    let Some(target_path) = settings.find_path(tid) else {
                        return false;
                    };
                    target_path.starts_with(&opened_path)
                })
            });
            if still_under {
                keep.push((lvl, opened_id));
            } else {
                if let Some(state) = &state {
                    let did = state.update(cx, |state, cx| {
                        let did = state.collapse_to_depth(lvl + 1);
                        if did {
                            cx.notify();
                        }
                        did
                    });
                    if did {
                        collapsed_any = true;
                    }
                }
                // 更深的自动展开随这一刀一起收掉了
                break;
            }
        }
        crate::menu_edit::set_dwell_opened(keep);
    }
    if collapsed_any {
        sync(cx);
    }
    let gen = crate::menu_edit::bump_dwell();
    let state = cx
        .try_global::<MenuHost>()
        .and_then(|host| host.menus.get(menu_index))
        .map(|menu| menu.state.clone());
    if let Some(state) = &state {
        state.update(cx, |_, cx| cx.notify());
    }
    let expandable = hint.as_ref().is_some_and(|hint| {
        hint.kind == crate::menu_edit::DropKind::Into
            && crate::settings::read(|settings| {
                settings
                    .find_path(&hint.target_id)
                    .and_then(|path| settings.node(&path))
                    .map(|item| item.children.iter().any(|child| child.enabled))
                    .unwrap_or(false)
            })
    });
    let Some(hint) = hint.filter(|_| expandable) else {
        return;
    };
    let level = hint.level;
    let target_id = hint.target_id.clone();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(240))
            .await;
        let _ = cx.update(|app| {
            if !crate::menu_edit::dragging() || crate::menu_edit::dwell_gen() != gen {
                return;
            }
            let still = crate::menu_edit::hint_for(menu_index, level)
                .map(|h| {
                    h.kind == crate::menu_edit::DropKind::Into && h.target_id == target_id
                })
                .unwrap_or(false);
            if !still {
                return;
            }
            let state = app
                .try_global::<MenuHost>()
                .and_then(|host| host.menus.get(menu_index))
                .map(|menu| menu.state.clone());
            let Some(state) = state else {
                return;
            };
            let idx = state.read(app).entries(level).iter().position(|entry| {
                entry
                    .item()
                    .map(|item| item.id.as_ref() == target_id.as_str())
                    .unwrap_or(false)
            });
            let Some(idx) = idx else {
                return;
            };
            let changed = state.update(app, |state, cx| {
                let changed = state.hover(level, idx);
                if changed {
                    cx.notify();
                }
                changed
            });
            if changed {
                // 记下这个子菜单是「停留自动展开」的：指针移出它的子树时要收起来
                crate::menu_edit::push_dwell_open(level, &target_id);
                sync(app);
            }
        });
    })
    .detach();
}

/// 拖动期间每 16ms（约 60 帧）按全局光标算一次落点：鼠标离开源窗口后系统只把
/// 事件发给捕获窗口（出了窗口连移动都收不到），不能只靠窗口里的 mouse_move。
/// 同时用 `left_button_down` 兜底松开（在外面松开时 mouse_up 也可能丢）。
pub(crate) fn start_edit_drag_poll(menu_index: usize, cx: &mut App) {
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
        let active = cx.update(|_app| crate::menu_edit::source_id(menu_index).is_some());
        if !active {
            break;
        }
        if !crate::win32::left_button_down() {
            let _ = cx.update(|app| {
                finish_edit_drag(app);
            });
            break;
        }
        let _ = cx.update(|app| update_edit_drag_hint(menu_index, app));
    })
    .detach();
}

/// 完成一次编辑模式拖拽：按当前保存的落点调用 `move_node` 并刷新菜单。
///
/// 由**收到鼠标松开的那一列窗口**调用（不一定是最初按下拖动的源窗口：
/// 拖到子菜单上停留自动展开出新列窗口后，系统的鼠标捕获可能转到新窗口上）。
pub fn finish_edit_drag(cx: &mut App) -> bool {
    let Some(src) = crate::menu_edit::take() else {
        return false;
    };
    let notify_only = |cx: &mut App| {
        let state = cx
            .try_global::<MenuHost>()
            .and_then(|host| host.live.as_ref().map(|_| host.state.clone()));
        if let Some(state) = state {
            state.update(cx, |_, cx| cx.notify());
        }
    };
    let Some(hint) = src.hint else {
        notify_only(cx);
        return true;
    };
    let from_ids = src.ids.clone();
    let target_id = hint.target_id.clone();
    let kind = hint.kind;
    let moved = settings::update(cx, |settings| {
        if from_ids.len() <= 1 {
            let Some(from_id) = from_ids.first().cloned() else {
                return false;
            };
            let Some(from) = settings.find_path(&from_id) else {
                return false;
            };
            let Some(to) = settings.find_path(&target_id) else {
                return false;
            };
            let target = match kind {
                crate::menu_edit::DropKind::Before => settings::DropTarget::Before(to),
                crate::menu_edit::DropKind::After => settings::DropTarget::After(to),
                crate::menu_edit::DropKind::Into => settings::DropTarget::Into(to),
            };
            settings.move_node(&from, &target)
        } else {
            // 批量拖动：整批按原顺序插到落点（锚点位置在移动过程中动态重找）
            settings.move_many_to(&from_ids, &target_id, kind)
        }
    });
    if moved {
        refresh_edit_after_change(cx);
    } else {
        notify_only(cx);
    }
    true
}

/// 编辑模式下改动了菜单项（拖动 / 右键增删改）：写回（别的配置预览时）、
/// 按新设置重新收菜单树并重排窗口，保持编辑模式不关菜单。
pub fn refresh_edit_after_change(cx: &mut App) {
    crate::settings::persist_edit_preview(cx);
    // 选中集合里可能有已经被删掉的项：清掉不存在的
    crate::menu_edit::retain_selected(|id| crate::settings::read(|settings| settings.find_path(id)).is_some());
    let state = cx
        .try_global::<MenuHost>()
        .and_then(|host| host.live.as_ref().map(|_| host.state.clone()));
    if let Some(state) = state {
        state.update(cx, |state, cx| {
            if state.edit_mode() {
                state.reload_for_edit();
            }
            cx.notify();
        });
    }
    after_edit_layout_change(cx);
}

thread_local! {
    /// 外部拖入的落点监视循环跑着没有（只跑一条）
    static EXT_HINT_WATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 更新外部拖入的落点提示；有变化就通知所有列窗口重画。
pub(crate) fn set_external_drop_hint(
    menu_index: usize,
    hint: Option<crate::menu_edit::DropHint>,
    cx: &mut App,
) -> bool {
    let changed = crate::menu_edit::set_external_hint(hint);
    if changed {
        let state = cx
            .try_global::<MenuHost>()
            .and_then(|host| host.menus.get(menu_index))
            .map(|menu| menu.state.clone());
        if let Some(state) = state {
            state.update(cx, |_, cx| cx.notify());
        }
    }
    changed
}

/// 外部拖动过程中光标可能直接离开菜单窗口（系统就不发鼠标事件了）：
/// 100ms 看一次，光标离开菜单列或左键松开就把落点提示收掉。
pub(crate) fn watch_external_drop_hint(menu_index: usize, cx: &mut App) {
    if EXT_HINT_WATCH.with(|flag| flag.replace(true)) {
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
        let state = cx.update(|app| {
            if crate::menu_edit::external_hint().is_none() {
                return None;
            }
            let over = edit_columns(menu_index, app)
                .into_iter()
                .any(|(_, hwnd)| win32::cursor_over_hwnd(hwnd));
            Some((over, win32::left_button_down()))
        });
        let Some((over, button_down)) = state else {
            EXT_HINT_WATCH.with(|flag| flag.set(false));
            break;
        };
        if !over || !button_down {
            cx.update(|app| {
                set_external_drop_hint(menu_index, None, app);
            });
            EXT_HINT_WATCH.with(|flag| flag.set(false));
            break;
        }
    })
    .detach();
}

/// 从资源管理器 / 浏览器拖进编辑菜单：按最后松手位置的落点插入菜单项。
/// 返回有没有加进东西。
pub(crate) fn drop_external_items(
    menu_index: usize,
    paths: &[std::path::PathBuf],
    cx: &mut App,
) -> bool {
    let hint = drop_target_at_cursor(menu_index, cx);
    // 调试钩子 / 直接调用没有弹窗可问：按设置来，默认完整路径
    let full_path = !matches!(
        settings::read(|settings| settings.drop_file_path),
        crate::selection::AddSelectionPath::Bare
    );
    drop_external_items_with(menu_index, paths, hint, full_path, cx)
}

/// 同 [`drop_external_items`]，但落点固定为 `hint`（弹窗选完才真正插入时用），
/// `full_path` 决定「运行程序」那一栏写完整路径还是裸文件名。
pub(crate) fn drop_external_items_with(
    menu_index: usize,
    paths: &[std::path::PathBuf],
    hint: Option<crate::menu_edit::DropHint>,
    full_path: bool,
    cx: &mut App,
) -> bool {
    let editing = cx
        .try_global::<MenuHost>()
        .and_then(|host| host.menus.get(menu_index))
        .map(|menu| menu.state.read(cx).edit_mode())
        .unwrap_or(false);
    if !editing || !crate::menu_edit::active() {
        return false;
    }
    let (target_id, kind) = match &hint {
        Some(hint) if !hint.target_id.is_empty() => {
            (Some(hint.target_id.clone()), hint.kind)
        }
        _ => (None, crate::menu_edit::DropKind::After),
    };
    let title_hint = crate::drop_add::title_hint_of(paths);
    let (files, urls) = crate::drop_add::split_dropped(paths);
    if files.is_empty() && urls.is_empty() {
        return false;
    }
    let mut new_ids: Vec<String> = Vec::new();
    if !files.is_empty() {
        let specs: Vec<(String, String)> = files
            .iter()
            .map(|path| crate::drop_add::file_spec_with(path, full_path))
            .collect();
        let ids = settings::update(cx, |settings| {
            settings.add_action_items_at(
                target_id.as_deref(),
                kind,
                ActionKind::Run,
                &specs,
            )
        });
        new_ids.extend(ids);
    }
    let mut url_jobs: Vec<(String, String, String)> = Vec::new();
    if !urls.is_empty() {
        // 浏览器拖网址时带了候选标题（链接锚文本 / 地址栏拖拽的当前标签页标题）就先顶上，
        // 抓不到 / 抓到登录页时不至于只剩网址或写个「登录」假标题
        let specs: Vec<(String, String)> = urls
            .iter()
            .map(|url| {
                let label = title_hint
                    .clone()
                    .unwrap_or_else(|| crate::drop_add::fallback_url_label(url));
                (label, url.clone())
            })
            .collect();
        let ids = settings::update(cx, |settings| {
            settings.add_action_items_at(
                target_id.as_deref(),
                kind,
                ActionKind::Url,
                &specs,
            )
        });
        for (id, (label, url)) in ids.iter().zip(specs.iter()) {
            url_jobs.push((id.clone(), url.clone(), label.clone()));
        }
        new_ids.extend(ids);
    }
    if new_ids.is_empty() {
        return false;
    }
    if let Some(last) = new_ids.iter().rev().find(|id| {
        settings::read(|settings| settings.find_path(id).is_some())
    }) {
        crate::menu_edit::select_only(last);
    }
    refresh_edit_after_change(cx);
    for (id, url, placeholder) in url_jobs {
        spawn_url_title_update(id, url, placeholder, cx);
    }
    true
}

/// 后台取一次网页标题，回来把兜底文案换成真正的标题（只换一次，用户改过名就不动）。
pub(crate) fn spawn_url_title_update(
    item_id: String,
    url: String,
    placeholder: String,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let fetched = cx
            .background_executor()
            .spawn(async move { crate::drop_add::fetch_title(&url) })
            .await;
        let Some(title) = fetched else {
            return;
        };
        let _ = cx.update(|app| {
            let changed = settings::update(app, |settings| {
                let Some(path) = settings.find_path(&item_id) else {
                    return false;
                };
                let Some(node) = settings.node_mut(&path) else {
                    return false;
                };
                if node.label != placeholder || title == placeholder {
                    return false;
                }
                node.label = title;
                true
            });
            if !changed {
                return;
            }
            if crate::menu_edit::active() {
                refresh_edit_after_change(app);
            } else {
                settings::persist_edit_preview(app);
                crate::settings_ui::repaint_trees(app);
                crate::item_editor::refresh_all(app);
            }
        });
    })
    .detach();
}

/// 「保持显示」当前是开还是关。
/// 窗口被拖动之后，把菜单原点校正到窗口的真实位置。
pub fn rebase_origin(hwnd: isize, cx: &mut App) {
    let Some((left, top)) = win32::client_origin(hwnd) else {
        return;
    };
    let scale = menu_scale(cx);
    let origin = gpui::point(gpui::px(left as f32 / scale), gpui::px(top as f32 / scale));
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        if let Some(live) = host.live.as_mut() {
            live.origin = origin;
        }
    });
    sync(cx);
}

/// 当前菜单的缩放比（拖窗口校正原点时要用）。
pub fn menu_scale(cx: &App) -> f32 {
    cx.try_global::<MenuHost>()
        .and_then(|host| host.live.as_ref().map(|live| live.scale))
        .unwrap_or(1.0)
}

/// 所有**开着的**菜单窗口（多张菜单并存时，每一张都算"我们自己的"）。
///
/// 以前只看活动那张 → 用户点置顶的菜单1 时，钩子认为是"点了外面"，
/// 一个 `close_all` 把两张一起关掉（"菜单1 置顶消失、也不能点"就是这个）。
fn all_menu_windows(cx: &App) -> Vec<isize> {
    let Some(host) = cx.try_global::<MenuHost>() else {
        return Vec::new();
    };
    host.menus
        .iter()
        .flat_map(|menu| menu.slots.iter())
        .filter(|slot| slot.on_screen)
        .filter_map(|slot| slot.hwnd)
        .collect()
}

/// 当前所有菜单列窗口的 HWND（关菜单后判断前台是否已经离开菜单用）。
pub fn menu_windows(cx: &App) -> Vec<isize> {
    all_menu_windows(cx)
}

/// 主菜单是否被「冻住」：右键小窗开着的时候，主菜单不许点、不许展开子菜单。
///
/// 用原子而不是 thread_local：关窗的轮询跑在**独立线程**上（不能碰 App），
/// 那条线程也要能解冻。
static FROZEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 有人（右键小窗那条线程）要求把主菜单也关掉。
///
/// 那个线程碰不了 `App`，只能置个旗子；主菜单的监视循环每 60ms 读一次。
static CLOSE_REQUEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 监视任务的代号：每次打开菜单 `spawn_watchdog` 都 +1，旧任务看到代号变了就退出。
/// 以前每次呼出都会再起一条循环、旧的又不退，跑得越久后台多出来的循环越多。
static WATCHDOG_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 请求关闭主菜单（任何线程都能调）。
pub fn request_close() {
    CLOSE_REQUEST.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 冻住 / 解冻主菜单（右键小窗开着时用）。
pub fn set_frozen(frozen: bool) {
    FROZEN.store(frozen, std::sync::atomic::Ordering::Relaxed);
}

/// 主菜单现在是不是被冻住的。
pub fn is_frozen() -> bool {
    FROZEN.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn is_pinned(cx: &App) -> bool {
    cx.try_global::<MenuHost>()
        .map(|host| host.is_pinned())
        .unwrap_or(false)
}

/// 不透明度改了：立刻套到所有菜单窗口上（拖滑块时能当场看到变化）。
pub fn apply_opacity(cx: &mut App) {
    let opacity = layout::menu_opacity();
    let Some(host) = cx.try_global::<MenuHost>() else {
        return;
    };
    let handles: Vec<isize> = host.slots.iter().filter_map(|slot| slot.hwnd).collect();
    for hwnd in handles {
        win32::set_window_opacity(hwnd, opacity);
    }
}

/// 切换「保持显示」。开着菜单时切到「保持」会立刻重新盯一次焦点。
pub fn set_pinned(pinned: bool, cx: &mut App) {
    // 调用方（快捷栏按钮）已经用 `set_active_menu` 把「当前菜单」对准了这张；
    // 这里**不要**再按光标猜一次 —— 键盘触发时光标可能停在别的菜单上。
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        host.pinned = pinned;
    });
    if pinned {
        // 置顶之后菜单会长期挂在桌面上，**选中内容随时可能变**：
        // 1) 把这次打开时抓到的那份作废（否则点菜单项会用到过期内容）
        // 2) 换成不筛的完整菜单，顺带把第一项「复制选中内容」去掉
        //    （它代表的是「打开那一刻」的内容，置顶后就没意义了）
        // 3) 请求重抓：真正执行菜单项时现场抓一次
        crate::selection::clear();
        crate::selection::request_recapture();
        cx.defer(apply_show_all);
        return;
    }
    // 关掉「保持」后**不要**在这里判死。
    //
    // 以前是「前台不在我们窗口上就直接 close_all」：但菜单本来就不一定拿着前台
    // （不抢焦点模式、或者用户刚点了别处），于是「取消置顶」经常直接把菜单关掉。
    // 现在只把宽限期清掉，交给那条一直在跑的监视循环按正常规则判断
    // （它看的是「有没有点在外面」，比看前台准）。
    if cx
        .try_global::<MenuHost>()
        .map(|host| host.live.is_some())
        .unwrap_or(false)
    {
        cx.update_global(|host: &mut MenuHost, _app: &mut App| {
            host.grace = None;
        });
    }
}

// ---------------------------------------------------------------------------
// 初始化 / 预热
// ---------------------------------------------------------------------------

/// 建一对「菜单状态 + 搜索框」，并把两者接上（输入 → 重新筛菜单）。
fn new_entities(
    cx: &mut App,
) -> (
    Entity<MenuState>,
    Entity<crate::text_input::TextInput>,
) {
    let state = cx.new(|_| crate::state::placeholder());
    let search = cx.new(|cx| {
        crate::text_input::TextInput::new("", crate::i18n::t("搜索菜单项…"), 11.0, cx)
    });
    {
        let state = state.clone();
        cx.observe(&search, move |input, cx| {
            let text = input.read(cx).text();
            let changed = state.update(cx, |state, cx| {
                if state.query() == text {
                    return false;
                }
                state.set_query(text);
                cx.notify();
                true
            });
            if changed {
                sync(cx);
            }
            crate::popup::apply_search_ime_layers(cx);
        })
        .detach();
    }
    (state, search)
}

/// 启动时调用一次：建好状态实体，并把窗口池预热起来。
pub fn init(cx: &mut App) {
    // **不要**在这里摆一份示例菜单：`state::example()` 会走
    // `settings::menu_items_for()` 把整棵树都建出来（菜单项多的用户要 3 秒多，
    // 期间主线程卡死 —— 托盘图标和全局热键都排在它后面，表现就是
    // 「启动后好几秒托盘才出现、按快捷键没反应」）。
    // 真正的树在 `open_with` 里由 `rebuild_with` / `replace` 现建，这里留空即可。
    // 先摆一个**空实例**占位：访问器 `a()` 因此永远安全，
    // 真正要用时 `open_with` 会把它填满（或另起一张）。
    let (state, search) = new_entities(cx);
    cx.set_global(MenuHost {
        menus: vec![MenuInstance {
            state,
            search,
            slots: Vec::new(),
            live: None,
            pinned: false,
            grace: None,
            open_tick: 0,
            sync_retry: 0,
            restore: None,
            profile: String::new(),
            items: Vec::new(),
            next_id: 1,
        }],
        active: 0,
        restore_stack: Vec::new(),
    });
    // **不再预建菜单窗口**：一个空窗口就是 25~39 MB（swapchain + 图集 + 一堆
    // GPU 缓冲，GPUI 按窗口分资源），后台常驻时这是最大的一块开销 ——
    // 预建 3 列 136.6 MB 私有内存，一列都不建只有 58.8 MB。
    //
    // 不预建也照样秒开：真正贵的是「渲染管线第一次建」（两三百毫秒），而这一步
    // 已经被悬停提示窗口在启动 400ms 后那次全透明试画点着了（见 `tooltip`）。
    // 至于菜单列本身，现建一列 16 ms 量级，弹一次菜单的实测总耗时约 215 ms，
    // 其中绝大部分花在抢前台和抓选中内容上，跟建不建窗口没关系。
}

// ---------------------------------------------------------------------------
// 打开 / 关闭
// ---------------------------------------------------------------------------

/// 这次弹出的是哪一种菜单。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    /// 完整菜单（`filter` = 要不要按选中内容筛，`capture` = 弹出前要不要抓选中内容）
    All { filter: bool, capture: bool },
    /// 只弹某一个子菜单（菜单项 / 子菜单自己的触发键）
    Submenu(String),
    /// 托盘图标右键弹的菜单
    Tray,
    /// 右键某一个菜单项时的快捷操作
    ItemContext(String),
    /// 「把选中内容加到这一项后面」：第二问（完整路径 / 只填文件名）
    AddSelection(String),
}

/// 菜单原点：光标位置，按屏幕边界夹一下。
///
/// x 只按「第一列的实际宽度」夹（菜单要出现在鼠标处，展开时再向右/向左翻）；
/// y 至少留出一行的高度，剩下的交给 `column_targets` 按屏幕底部夹。
fn anchor_origin(cursor_pos: Point<Pixels>, screen: Bounds<Pixels>, first_width: f32) -> Point<Pixels> {
    let max_x = screen.origin.x + screen.size.width - px(first_width.clamp(80.0, 640.0));
    let min_height = layout::min_column_height(0);
    let max_y = screen.origin.y + screen.size.height - px(layout::SCREEN_MARGIN + min_height);
    point(
        cursor_pos.x.min(max_x).max(screen.origin.x),
        cursor_pos.y.min(max_y).max(screen.origin.y),
    )
}

/// 第一列（或某个菜单树根）的实际宽度：自动列宽时得量一遍才知道。
fn root_width(cx: &App, entries: &[crate::menu::MenuEntry]) -> f32 {
    let family = crate::theme::font_family();
    let system: &gpui::TextSystem = cx.text_system();
    let widths = layout::column_widths_with(entries, &|text, size| {
        layout::measure_text(system, &family, size, text)
    });
    layout::column_span(&widths)
}

pub fn toggle(cx: &mut App) {
    let (is_open_now, any_pinned) = {
        let host = cx.global::<MenuHost>();
        (host.a().live.is_some(), host.has_pinned_open())
    };
    if is_open_now {
        if any_pinned {
            // 已经有一张置顶的菜单挂着：这一下**不是**要关它，而是要再叫一张出来
            // （用户：先呼出菜单2 并置顶，再按当前配置的呼出键，结果菜单2 被关掉了）
            if !crate::settings::foreground_blocked() {
                open(cx);
            }
            return;
        }
        close_all(cx);
        return;
    }
    // 「禁用应用」名单里的程序在前面：快捷键不该抢，直接不弹
    if crate::settings::foreground_blocked() {
        return;
    }
    open(cx);
}

pub fn open(cx: &mut App) {
    open_with(cx, Source::All { filter: true, capture: true });
}

/// 同一份菜单，但**不抓**选中内容（`popup_hotkey_noselect` 那一颗）。
///
/// 为什么要有它：抓取是一次「注入 Ctrl+C」，在终端里是中断、在全屏游戏里会卡一下、
/// 还会把剪贴板翻一遍。有些时候用户只想把菜单叫出来，压根不要 `{selection}`。
pub fn toggle_no_select(cx: &mut App) {
    if cx.global::<MenuHost>().a().live.is_some() {
        close_all(cx);
        return;
    }
    if crate::settings::foreground_blocked() {
        return;
    }
    open_with(cx, Source::All { filter: false, capture: false });
}

thread_local! {
    /// 「搜索框正在输入」模式：菜单临时退出置顶层，让输入法候选窗（同属置顶层）
    /// 能盖在菜单上。搜索框失焦 / 菜单关掉时恢复。
    static SEARCH_IME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 进 / 出「搜索框输入」模式。进：菜单降一档；出：恢复置顶。
pub fn set_search_ime_mode(on: bool) {
    SEARCH_IME.with(|flag| flag.set(on));
}

/// 立刻按「搜索框输入模式」调整所有已显示菜单窗口的层级。
///
/// 只在 `place()` 里改是不够的：用户点进搜索框之后往往还没触发重新摆放，
/// 候选窗就已经被压住了。这里在每次文本变化时直接改，不依赖 sync。
pub fn apply_search_ime_layers(cx: &mut App) {
    // 编辑模式：菜单故意不置顶（切去别的窗口后让别的窗口盖住它、任务栏点回来）。
    // 进编辑模式时清空搜索框会触发这里，若不跳过就把置顶又按回去了。
    if crate::menu_edit::active() {
        return;
    }
    let on = search_ime_active();
    let Some(host) = cx.try_global::<MenuHost>() else {
        return;
    };
    let slots: Vec<isize> = host
        .slots
        .iter()
        .filter(|slot| slot.on_screen)
        .filter_map(|slot| slot.hwnd)
        .collect();
    for hwnd in slots {
        // 菜单保持置顶（取消置顶会被别的置顶窗口覆盖），
        // 只把候选窗抬到置顶层最前。
        let _ = crate::win32::set_topmost(hwnd, "on");
    }
    if on {
        crate::win32::raise_ime_windows();
    }
}

/// 现在是不是「搜索框正在输入」（菜单要降一档，让输入法候选能盖上来）。
fn search_ime_active() -> bool {
    SEARCH_IME.with(|flag| flag.get())
}

thread_local! {
    /// 按「某套配置的专用键」弹出的菜单：关掉时要把配置切回原来那份。
    /// 以前是按一下就**把当前配置改成那套**，用户以为只是「看一眼菜单2」，
    /// 结果主菜单都换了 —— 这里登记一下，收菜单时还原。
    static RESTORE_PROFILE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// 登记「收菜单时要切回的配置」。
thread_local! {
    /// 这一次右键菜单是哪套配置弹出来的（编辑按 id 找项要用到）
    static CTX_PROFILE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// 调试用：跨配置执行一条右键命令。
pub fn debug_foreign_action(profile: &str, command: &str, id: &str, cx: &mut App) {
    foreign_context_action(profile, command, id, cx);
}

/// 调试用：直接按「右键来自 profile」的方式打开某一项的编辑器。
pub fn debug_external_ctx(profile: &str, id: &str, cx: &mut App) {
    CTX_PROFILE.with(|slot| *slot.borrow_mut() = Some(profile.to_string()));
    crate::item_editor::open_for(Some(profile.to_string()), id, cx);
}

/// 右键菜单点击**入口**调一次：趁菜单还没关、配置还没还原，记下它属于哪套。
fn note_ctx_source(id: &str, cx: &mut App) {
    if !id.starts_with("__ctx:") {
        return;
    }
    if CTX_PROFILE.with(|slot| slot.borrow().is_some()) {
        return;
    }
    let profile = settings::read(|settings| settings.shown_profile());
    CTX_PROFILE.with(|slot| *slot.borrow_mut() = Some(profile));
    let _ = cx;
}

/// 调试：把光标挪到第 index 张菜单上（验证「悬停切当前菜单」）。
pub fn debug_point_at_menu(cx: &App, index: usize) -> bool {
    let host = cx.global::<MenuHost>();
    let Some(menu) = host.menus.get(index) else {
        return false;
    };
    let hwnd = menu
        .slots
        .iter()
        .find(|slot| slot.on_screen)
        .and_then(|slot| slot.hwnd);
    match hwnd {
        Some(hwnd) => win32::move_cursor_to_window(hwnd),
        None => false,
    }
}

/// 调试：给第 index 张菜单的搜索框写字，返回各菜单的 query（验证各搜各的）。
pub fn debug_search(cx: &mut App, index: usize, text: &str) -> Vec<String> {
    let search = cx
        .global::<MenuHost>()
        .menus
        .get(index)
        .map(|menu| menu.search.clone());
    if let Some(search) = search {
        search.update(cx, |input, cx| input.set_text(text, cx));
    }
    let host = cx.global::<MenuHost>();
    host.menus
        .iter()
        .filter(|menu| menu.live.is_some())
        .map(|menu| menu.state.read(cx).query().to_string())
        .collect()
}

/// 调试：第一张（非活动）菜单的首列窗口句柄。
pub fn debug_first_menu_hwnd(cx: &App) -> Option<isize> {
    let host = cx.global::<MenuHost>();
    host.menus
        .iter()
        .enumerate()
        .find(|(index, menu)| *index != host.active && menu.live.is_some())
        .and_then(|(_, menu)| menu.slots.iter().find(|slot| slot.on_screen).and_then(|slot| slot.hwnd))
}

/// 调试：几张菜单、各自几列窗口、属于哪套配置。
pub fn debug_menu_stats(cx: &App) -> String {
    let host = cx.global::<MenuHost>();
    let list: Vec<String> = host
        .menus
        .iter()
        .enumerate()
        .filter(|(_, menu)| menu.live.is_some())
        .map(|(index, menu)| {
            format!(
                "#{index}[{}] 列={} 置顶={}",
                menu.profile,
                menu.slots.len(),
                menu.pinned
            )
        })
        .collect();
    format!("活动={} 共{}张 {:?}", host.active, list.len(), list)
}

/// 记下「这张菜单是临时切了哪套配置弹出来的」，收它的时候切回去。
///
/// 以前是全局一个值，多张配置菜单并存时会互相覆盖；现在存在各自的实例上。
pub fn note_restore(cx: &mut App, original: String) {
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        host.a_mut().restore = Some(original);
    });
}

pub fn take_restore_profile() -> Option<String> {
    RESTORE_PROFILE.with(|slot| slot.borrow_mut().take())
}

pub fn set_restore_profile(name: Option<String>) {
    RESTORE_PROFILE.with(|slot| *slot.borrow_mut() = name);
}

thread_local! {
    /// 这一次弹出**别再去抓一次**：内容已经在 `selection::current()` 里了。
    ///
    /// 一键直达先抓一遍用来匹配规则，没命中才弹菜单 —— 那时候再抓一次不光白花
    /// 半秒（注入 Ctrl+C + 等剪贴板），还会把用户的剪贴板翻来翻去。
    static KEEP_SELECTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 弹完整菜单，但**复用**刚抓到的那份选中内容（不再复制一次）。
///
/// 一键直达「一条规则都没命中」时用它兜底：用户按了键总得有点反应。
pub fn open_keeping_selection(cx: &mut App) {
    if cx.global::<MenuHost>().a().live.is_some() {
        return;
    }
    if crate::settings::foreground_blocked() {
        return;
    }
    KEEP_SELECTION.with(|flag| flag.set(true));
    open_with(cx, Source::All { filter: true, capture: false });
}

/// 只弹某一支子菜单，同样复用已经抓到的那份内容。
pub fn open_submenu_keeping_selection(cx: &mut App, id: &str) {
    if cx.global::<MenuHost>().a().live.is_some() {
        return;
    }
    if crate::settings::foreground_blocked() {
        return;
    }
    KEEP_SELECTION.with(|flag| flag.set(true));
    open_with(cx, Source::Submenu(id.to_string()));
}

/// 只弹某一个子菜单（菜单项 / 子菜单自己的快捷键用它）。
///
/// 树根就换成这个子菜单里的那几项 —— 按快捷键的人要的是「这一支的项」，
/// 直接摊开摆着，不用再移上去展开一次。尾巴上会有一条「显示全部菜单」。
/// 不抓选中内容地弹出完整菜单（鼠标组合键触发时用）。
///
/// 鼠标键还按着（`RButton+1` 这种）的时候去抓选中内容会额外等焦点 / 等剪贴板，
/// 菜单要几百毫秒才出来，用户体感就是「按住不放不弹，松手才蹦出来」。
pub fn open_without_capture(cx: &mut App) {
    crate::selection::clear();
    open_with(
        cx,
        Source::All {
            capture: false,
            filter: true,
        },
    );
}

pub fn open_submenu(cx: &mut App, id: &str) {
    open_with(cx, Source::Submenu(id.to_string()));
}

/// 弹**别的配置**里的某个子菜单：临时切到那套配置再展开，关闭时还原。
///
/// 不切配置直接用 `open_submenu(id)` 是不行的：id 在当前树里找不到，
/// 结果会弹成当前配置的第一支（用户报的就是这个）。
pub fn open_foreign_submenu(cx: &mut App, profile: &str, id: &str) {
    let original = crate::settings::read(|settings| settings.effective_profile());
    if profile.trim() != original.trim() {
        if crate::settings::switch_profile(cx, profile).is_ok() {
            note_restore(cx, original);
        }
    }
    crate::popup::open_submenu(cx, id);
}

/// 调试用：菜单已经弹出来之后，按「名称路径」展开到某一层。
///
/// `GPUI_MENU_DEBUG_OPEN=工具,截图` → 第一列选中「工具」、第二列选中「截图」，
/// 正好能看到「多列父卡片 + 子菜单」这种最容易错位的组合。
pub fn open_path(cx: &mut App, labels: &[String]) {
    if labels.is_empty() {
        return;
    }
    let state = cx.global::<MenuHost>().a().state.clone();
    let found = state.update(cx, |state, cx| {
        let mut path: Vec<usize> = Vec::new();
        let mut list: &[crate::menu::MenuEntry] = &state.menu;
        for label in labels {
            let Some(index) = list.iter().position(|entry| {
                entry
                    .item()
                    .map(|item| item.label.as_str() == label.as_str())
                    .unwrap_or(false)
            }) else {
                return false;
            };
            path.push(index);
            list = list
                .get(index)
                .and_then(|entry| entry.item())
                .map(|item| item.children.as_slice())
                .unwrap_or(&[]);
        }
        if path.len() < 2 {
            return false;
        }
        state.path = path;
        state.scroll = vec![0.0; state.path.len()];
        cx.notify();
        true
    });
    if found {
        sync(cx);
    }
}

/// 托盘图标右键：弹托盘菜单（和弹出菜单同一套渲染，菜单项也是同一棵树里的）。
///
/// 如果**已经有一个菜单开着**（比如置顶钉住的那个），`open_with` 会直接 return
/// —— 表现就是「点了托盘右键什么都没发生，像卡住了」。这种情况下原地把内容
/// 换成托盘菜单（和菜单项右键同一个做法）。
pub fn open_tray(cx: &mut App) {
    // 主菜单还开着（多半是置顶的那个）：托盘菜单也**另开一扇小窗**。
    // 以前是「原地换内容」，结果置顶菜单被顶掉、而且托盘菜单继承了置顶状态
    // ——点它外面都不关。
    if cx.global::<MenuHost>().a().live.is_some() {
        let entries = crate::settings::tray_menu();
        if entries.is_empty() {
            return;
        }
        crate::quick_menu::open(entries, cx);
        return;
    }
    open_with(cx, Source::Tray);
}

/// 调试：在指定菜单里点第一项（走真实的 finish 路径）。
pub fn debug_click_first(cx: &mut App, index: usize) -> bool {
    let picked = {
        let host = cx.global::<MenuHost>();
        let Some(menu) = host.menus.get(index) else {
            return false;
        };
        let state = menu.state.read(cx);
        state
            .menu
            .iter()
            .filter_map(|entry| entry.item())
            .next()
            .map(|item| (item.id.clone(), item.label.clone(), item.actions.clone()))
    };
    let Some((id, label, actions)) = picked else {
        return false;
    };
    set_active_menu(index, cx);
    finish(id, label, actions, cx);
    true
}

/// 调试：当前活动菜单的索引。
pub fn debug_active_index(cx: &App) -> usize {
    cx.try_global::<MenuHost>()
        .map(|host| host.active)
        .unwrap_or(0)
}

/// 某套配置的文件被改过之后，把**属于它**的已打开菜单收起来。
///
/// 菜单窗口显示的是呼出那一刻的树快照，文件改了不会自己更新 ——
/// 以前要退出重启才看得到（用户报的「加到选中内容后面要重启才显」）。
/// 收起来之后，下次按它的键就是重新读文件的最新内容。
pub fn refresh_profile_menus(profile: &str, cx: &mut App) {
    for _ in 0..8 {
        let idx = cx.global::<MenuHost>().menus.iter().rposition(|menu| {
            menu.live.is_some() && menu.profile.trim() == profile.trim()
        });
        let Some(idx) = idx else {
            break;
        };
        cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = idx);
        close_active_menu(cx);
    }
}

/// 键盘操作的代次：每处理一次方向键 / 加速键就 +1。
///
/// 列的 hover 定时器要拿它比对：**键盘刚动过、鼠标没动**时，那个 120ms 后
/// 才到期的 hover 不该把高亮抢回去（用户看到的「鼠标不动，按方向键却来回跳」），
/// 更不该把刚展开的子菜单又收起再展开（看到的「子菜单闪动」）。
static KEY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 最近一次「展开子菜单」的时刻（毫秒）。
///
/// 展开之后的一小段时间里，指针所在那一行排队等着的 hover 不该立刻把新的
/// 那一层收掉 —— 用户用方向键展开后「一会又自己消失」就是它。
static LAST_EXPAND_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_ms() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// 刚刚（350ms 内）展开过子菜单吗。
pub fn recently_expanded() -> bool {
    let last = LAST_EXPAND_MS.load(std::sync::atomic::Ordering::Relaxed);
    last != 0 && now_ms().saturating_sub(last) < 350
}

pub fn key_gen() -> u64 {
    KEY_GEN.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn bump_key_gen() {
    KEY_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// 有置顶的菜单开着吗（快捷键要据此决定「再叫一张」而不是「收起」）。
pub fn has_pinned_open(cx: &App) -> bool {
    cx.try_global::<MenuHost>()
        .map(|host| host.has_pinned_open())
        .unwrap_or(false)
}

/// 第 index 张菜单是不是置顶的（快捷栏的按钮要按**自己那张**显示，
/// 不然两张并存时点菜单2 的置顶按钮，菜单1 的按钮也会跟着变色）。
pub fn pinned_of(index: usize, cx: &App) -> bool {
    cx.try_global::<MenuHost>()
        .and_then(|host| host.menus.get(index).map(|menu| menu.pinned))
        .unwrap_or(false)
}

/// 把某张菜单设成「当前」。
///
/// 列视图在自己的鼠标事件里调它 —— 事件是从**具体那扇窗口**里冒出来的，
/// 归属是确定的，比"轮询猜光标/前台"可靠得多。
pub fn set_active_menu(index: usize, cx: &mut App) {
    let host = cx.global::<MenuHost>();
    if index < host.menus.len() && index != host.active {
        cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = index);
    }
}

/// 光标停在哪张菜单上，就把「当前菜单」切到哪张。
///
/// 两个作用：
/// 1) 多张菜单并存时，把鼠标移到菜单2 上就该操作菜单2（不点也能展开子菜单）；
/// 2) 快捷栏按钮（置顶 / 显示全部 …）是**按窗口**触发的，但设置它是改「当前菜单」的
///    状态 —— 不先对齐，点菜单2 的置顶按钮会把菜单1 的置顶取消掉（用户报的就是这个）。
pub fn sync_active_to_cursor(cx: &mut App) -> bool {
    let mut target = None;
    {
        let Some(host) = cx.try_global::<MenuHost>() else {
            return false;
        };
        for (index, menu) in host.menus.iter().enumerate() {
            if menu.live.is_none() {
                continue;
            }
            // 用**列内容矩形**判断：菜单窗口本身是整块屏幕大的（GPUI 的窗口
            // 只用来装一列卡片），拿窗口矩形判断光标永远是"在里面"。
            let Some((mx, my)) = win32::cursor_position_physical() else {
                return false;
            };
            let scale = menu.live.as_ref().map(|live| live.scale).unwrap_or(1.0);
            let hit = menu.slots.iter().filter(|slot| slot.on_screen).any(|slot| {
                let x = slot.x * scale;
                let y = slot.y * scale;
                let w = slot.width * scale;
                let h = slot.height * scale;
                (mx as f32) >= x && (mx as f32) <= x + w && (my as f32) >= y && (my as f32) <= y + h
            });
            if std::env::var_os("GPUI_MENU_DEBUG_CURSOR").is_some() {
                let rects: Vec<_> = menu
                    .slots
                    .iter()
                    .filter(|slot| slot.on_screen)
                    .map(|slot| (slot.x, slot.y, slot.width, slot.height))
                    .collect();
                eprintln!(
                    "[cursor] 菜单#{index} 光标=({mx},{my}) scale={scale} 内容矩形={rects:?} 命中={hit}"
                );
            }
            if hit {
                target = Some(index);
                break;
            }
        }
    }
    if let Some(index) = target {
        if index != cx.global::<MenuHost>().active {
            cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = index);
        }
        return true;
    }
    false
}

/// 点的是哪张菜单就把哪张设成「当前」。
///
/// 多张菜单并存时，用户可能点的是置顶的菜单1（它的窗口在前台），
/// 而"当前"还停在最后呼出的菜单2 上 —— 右键 / 执行都必须跟着被点的那张走，
/// 否则就会拿另一套配置的 id 去办事。
fn focus_menu_of_foreground(cx: &mut App) {
    let foreground = win32::foreground_window();
    if foreground == 0 {
        return;
    }
    let mut target: Option<usize> = None;
    {
        let host = cx.global::<MenuHost>();
        for (index, menu) in host.menus.iter().enumerate() {
            if menu
                .slots
                .iter()
                .any(|slot| slot.on_screen && slot.hwnd == Some(foreground))
            {
                target = Some(index);
                break;
            }
        }
    }
    if let Some(index) = target {
        if index != cx.global::<MenuHost>().active {
            cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = index);
        }
    }
}

/// 右键一个菜单项：弹「编辑 / 删除 / 复制名称」这几条。
///
/// 菜单开着的时候**不关再开**，只把树换掉（顺便把原点挪到光标处），
/// 否则会闪一下、还会把焦点还给别的程序。
pub fn open_item_context(cx: &mut App, id: &str) {
    open_item_context_ex(cx, id, false);
}

/// 编辑模式：按菜单树顺序列出选中的项（祖先被选中时不再单独列它的后代）。
fn selected_edit_ids_ordered() -> Vec<String> {
    let selected = crate::menu_edit::selection();
    if selected.is_empty() {
        return Vec::new();
    }
    fn walk(items: &[settings::ItemSetting], selected: &[String], out: &mut Vec<String>) {
        for item in items {
            if selected.iter().any(|id| id == &item.id) {
                out.push(item.id.clone());
                continue;
            }
            walk(&item.children, selected, out);
        }
    }
    let mut out = Vec::new();
    settings::read(|settings| walk(&settings.items, &selected, &mut out));
    out
}

/// 编辑模式 Ctrl+C / Ctrl+X：把 id 对应的菜单项写成可粘贴的剪贴板内容。
/// `cut = true` 时记下剪切标记，随后 Ctrl+V 粘贴会删掉原项（移动）。
pub(crate) fn edit_copy_or_cut(ids: &[String], cut: bool, cx: &mut App) {
    if ids.is_empty() {
        return;
    }
    let items: Vec<settings::ItemSetting> = settings::read(|settings| {
        ids.iter()
            .filter_map(|id| settings.item_by_id(id).cloned())
            .collect()
    });
    if items.is_empty() {
        return;
    }
    let Some(text) = settings::clipboard_payload(&items) else {
        return;
    };
    let _ = cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
    win32::write_clipboard_text(&text);
    if cut {
        crate::menu_edit::set_cut_marker(&text, ids.to_vec());
    } else {
        crate::menu_edit::clear_cut_marker();
    }
}

/// 编辑模式 Ctrl+V / 右键粘贴：把剪贴板里的菜单项粘贴到 `after_id` 后面
/// （没有选中项就放到根菜单末尾）；如果接着 Ctrl+X 的剪切，顺带删掉原项。
pub(crate) fn edit_paste_clipboard(after_id: Option<&str>, cx: &mut App) {
    let missing = || crate::i18n::t("剪贴板里没有菜单项：先选中要复制的项，按 Ctrl+C");
    let Some(text) = win32::read_clipboard_text() else {
        crate::hint::show_tip(cx, missing());
        return;
    };
    let Some(items) = settings::items_from_clipboard(&text) else {
        crate::hint::show_tip(cx, missing());
        return;
    };
    if items.is_empty() {
        crate::hint::show_tip(cx, missing());
        return;
    }
    let cut = crate::menu_edit::take_cut_if_payload(&text);
    let inserted = settings::update(cx, |settings| {
        let (container, after) = match after_id.and_then(|id| settings.find_path(id)) {
            Some(path) => (
                path[..path.len().saturating_sub(1)].to_vec(),
                Some(path),
            ),
            None => (Vec::new(), None),
        };
        let ids = settings.paste_items(&container, after.as_deref(), items);
        if !cut.is_empty() {
            let alive: Vec<String> = cut
                .into_iter()
                .filter(|id| settings.find_path(id).is_some())
                .collect();
            if !alive.is_empty() {
                settings.remove_many(&alive);
            }
        }
        ids
    });
    if let Some(last) = inserted.last() {
        crate::menu_edit::select_only(last);
    }
    refresh_edit_after_change(cx);
}

/// 编辑模式：请求某一项进入原地重命名（右键「重命名」用；F2 走选中项）。
pub fn request_edit_rename(id: &str, cx: &mut App) {
    if !crate::menu_edit::active() || id.is_empty() {
        return;
    }
    let editable = settings::read(|settings| {
        settings
            .find_path(id)
            .and_then(|path| settings.node(&path))
            .map(|node| {
                matches!(
                    node.kind,
                    settings::ItemKind::Item | settings::ItemKind::Submenu
                )
            })
            .unwrap_or(false)
    });
    if !editable {
        return;
    }
    crate::menu_edit::select_only(id);
    crate::menu_edit::request_rename(id);
    cx.refresh_windows();
}

/// 编辑模式按 F2：给当前选中的那一项原地重命名。
fn rename_selected_in_edit(cx: &mut App) {
    if !crate::menu_edit::active() {
        return;
    }
    if let Some(id) = crate::menu_edit::selection().last().cloned() {
        request_edit_rename(&id, cx);
    }
}

/// 编辑模式下右键某个条目（菜单项 / 分隔线 / 分隔标记 / 多列符）的菜单：
/// 编辑（双击）/ 重命名（F2）/ 复制（Ctrl+C）/ 剪切（Ctrl+X）/ 粘贴（Ctrl+V）/
/// 删除（Delete）/ 在菜单里隐藏（重新显示）/ 添加菜单项 / 子菜单 / 分隔线 /
/// 分隔标记 / 多列符。右侧带快捷键提示。
///
/// - 分隔线、多列符没有可编辑的内容，不显示「编辑 / 重命名」；
/// - 当前是批量选择（Ctrl+点击选了多项）且右键的项在选中集合里时，最上面多一条
///   「删除选中的 N 项」；
/// - 上下紧挨着的分隔线 / 分隔标记 / 多列符（`neighbors`，由列视图算好）补「删除…」。
pub fn open_edit_item_context(cx: &mut App, id: &str, neighbors: &[(String, String)]) {
    use crate::settings::ctx_entry;
    let kind = settings::read(|settings| {
        settings
            .find_path(id)
            .and_then(|path| settings.node(&path))
            .map(|node| (node.kind, node.column_break, node.enabled))
    });
    let renamable = matches!(
        kind,
        Some((settings::ItemKind::Item, _, _)) | Some((settings::ItemKind::Submenu, _, _))
    );
    // 批量删除：右键的这一项在多选集合里，且选了不止一项
    let multi: Vec<String> = if crate::menu_edit::is_selected(id)
        && crate::menu_edit::selected_count() > 1
    {
        crate::menu_edit::selection()
    } else {
        Vec::new()
    };
    let mut entries = Vec::new();
    let delete_sc = renamable.then_some("Delete");
    if multi.len() > 1 {
        entries.push(settings::ctx_entry_sc(
            format!("__ctx:delete_many:{}", multi.join("\u{1f}")),
            format!(
                "{} {} {}",
                crate::i18n::t("删除选中的"),
                multi.len(),
                crate::i18n::t("项")
            ),
            "✕",
            delete_sc,
        ));
    }
    let editable = matches!(
        kind,
        Some((settings::ItemKind::Item, _, _))
            | Some((settings::ItemKind::Submenu, _, _))
            | Some((settings::ItemKind::Label, _, _))
    );
    if editable {
        entries.push(settings::ctx_entry_sc(
            format!("__ctx:edit:{id}"),
            crate::i18n::t("编辑").to_string(),
            "✎",
            renamable.then_some(crate::i18n::t("双击")),
        ));
    }
    if renamable {
        entries.push(settings::ctx_entry_sc(
            format!("__ctx:rename:{id}"),
            crate::i18n::t("重命名").to_string(),
            "T",
            Some("F2"),
        ));
    }
    entries.push(settings::ctx_entry_sc(
        format!("__ctx:copyitem:{id}"),
        crate::i18n::t("复制").to_string(),
        "⧉",
        renamable.then_some("Ctrl+C"),
    ));
    entries.push(settings::ctx_entry_sc(
        format!("__ctx:cut:{id}"),
        crate::i18n::t("剪切").to_string(),
        "✂",
        renamable.then_some("Ctrl+X"),
    ));
    entries.push(settings::ctx_entry_sc(
        format!("__ctx:paste:{id}"),
        crate::i18n::t("粘贴").to_string(),
        "↓",
        renamable.then_some("Ctrl+V"),
    ));
    entries.push(settings::ctx_entry_sc(
        format!("__ctx:delete:{id}"),
        crate::i18n::t("删除").to_string(),
        "✕",
        delete_sc,
    ));
    // 「变成子菜单」只给普通菜单项：以它自己的名字新建一个子菜单，把它装进去
    if matches!(kind, Some((settings::ItemKind::Item, _, _))) {
        entries.push(ctx_entry(
            format!("__ctx:mksub:{id}"),
            crate::i18n::t("变成子菜单").to_string(),
            "▸",
        ));
    }
    for (command, label, badge) in [
        ("additem", crate::i18n::t("添加菜单项"), "+"),
        ("addsub", crate::i18n::t("添加子菜单"), "▸"),
        ("addsep", crate::i18n::t("添加分隔线"), "―"),
        ("addlabel", crate::i18n::t("添加分隔标记"), "≡"),
        ("addcol", crate::i18n::t("添加多列符"), "⫼"),
    ] {
        entries.push(ctx_entry(format!("__ctx:{command}:{id}"), label.to_string(), badge));
    }
    // 在菜单里隐藏 / 重新显示：菜单项与子菜单才有意义
    if renamable {
        let enabled = matches!(kind, Some((_, _, true)));
        if let Some(at) = entries.iter().position(|entry| {
            entry
                .item()
                .map(|item| item.id.starts_with("__ctx:delete:"))
                .unwrap_or(false)
        }) {
            entries.insert(
                at + 1,
                ctx_entry(
                    format!("__ctx:toggle:{id}"),
                    if enabled {
                        crate::i18n::t("在菜单里隐藏").to_string()
                    } else {
                        crate::i18n::t("重新显示").to_string()
                    },
                    if enabled { "◌" } else { "◉" },
                ),
            );
        }
    }
    for (sep_id, label) in neighbors {
        if sep_id == id {
            continue;
        }
        entries.push(ctx_entry(
            format!("__ctx:delete:{sep_id}"),
            label.clone(),
            "✕",
        ));
    }
    crate::quick_menu::open(entries, cx);
}

/// 呼出菜单的右键菜单里插一条「编辑模式（拖动布局）」/「退出编辑模式」，
/// 放在「悬浮为桌面按钮」后面（和更早的位置一致）；找不到就放最上面。
pub(crate) fn add_edit_mode_entry(
    entries: &mut Vec<crate::menu::MenuEntry>,
    id: &str,
    editing: bool,
) {
    use crate::menu::MenuEntry;
    let at = entries
        .iter()
        .position(|entry| {
            entry
                .item()
                .map(|item| item.id.starts_with("__ctx:float:"))
                .unwrap_or(false)
        })
        .map(|pos| pos + 1)
        .unwrap_or_else(|| {
            entries
                .iter()
                .position(|entry| matches!(entry, MenuEntry::Item(_)))
                .unwrap_or(entries.len())
        });
    entries.insert(
        at,
        settings::ctx_entry(
            format!("__ctx:editmode:{id}"),
            crate::i18n::t(if editing {
                "退出编辑模式"
            } else {
                "编辑模式（拖动布局）"
            })
            .to_string(),
            "⠿",
        ),
    );
}

/// `with_add` = 要不要加「添加菜单项 / 子菜单 / 分隔线 / 分隔标记 / 多列符」这五条。
///
/// 只有**设置页的菜单项列表**需要它们（那儿是"编辑树的界面"）；
/// 呼出菜单和搜索栏上的右键是"使用菜单"，加了反而误点。
pub fn open_item_context_ex(cx: &mut App, id: &str, with_add: bool) {
    crate::runlog::note(&format!("[ctx] open_item_context id={id} 带添加={with_add}"));
    // 跨屏右键：菜单还开在原来那块屏上（比如主屏 100%），光标已经在副屏（200%）。
    // 复用旧窗口改树 + 挪原点，DPI 还是旧的 —— 尺寸差一倍、位置也不对。
    // 这种情况直接把菜单全收掉，按现在光标的位置和 DPI 重新开一次。
    if is_open(cx) {
        let now = win32::scale_factor_at_cursor().unwrap_or_else(|| menu_scale(cx));
        if (now - menu_scale(cx)).abs() > 0.05 {
            crate::runlog::note(&format!(
                "[ctx] 光标在另一块屏（DPI {now} != {}），收掉重开",
                menu_scale(cx)
            ));
            close_all(cx);
        }
    }
    focus_menu_of_foreground(cx);
    // 先留一份「这一刻的选中内容」：等会儿点「加到这一项后面」时
    // 全局那份可能已经没了
    stash_selection_for_context();
    // 用**这张菜单自己的**树快照建右键菜单（多张菜单并存时不会串）
    let items = cx.global::<MenuHost>().a().items.clone();
    let menu_profile = cx.global::<MenuHost>().a().profile.clone();
    let mut entries = if items.is_empty() {
        crate::settings::item_context_menu(id)
    } else {
        crate::settings::item_context_menu_in(Some(&menu_profile), &items, id)
    };
    // 呼出菜单里右键某一项：给「编辑模式（拖动布局）」入口；
    // 设置页的菜单项列表（with_add）里不要这一条（用户要求）。
    if !with_add {
        add_edit_mode_entry(&mut entries, id, crate::menu_edit::active());
    }
    if with_add {
        // 「复制 id」：给命令行 `--run` / 写配置时用。
        // 设置页右键最顶上是「编辑这一项」（用户要求），所以复制 id 插在它后面；
        // 其它来源没有这一条，照旧插在最上面的第一项前面。
        let edit_first = entries.first().is_some_and(|entry| {
            entry
                .item()
                .map(|item| item.id.as_str() == format!("__ctx:edit:{id}").as_str())
                .unwrap_or(false)
        });
        let at_top = if edit_first {
            1
        } else {
            entries
                .iter()
                .position(|entry| matches!(entry, crate::menu::MenuEntry::Item(_)))
                .unwrap_or(entries.len())
        };
        entries.insert(
            at_top,
            crate::menu::MenuEntry::Item(
                crate::menu::MenuItem::new(format!("__ctx:copyid:{id}"), "复制菜单项 id".to_string())
                    .badge("⧉"),
            ),
        );
        entries.insert(at_top + 1, crate::menu::MenuEntry::separator());
        // 设置页专用：在这一项后面插新东西（插到同一层）
        let mut head = Vec::new();
        let is_plain_item = settings::read(|settings| {
            settings
                .find_path(id)
                .and_then(|path| settings.node(&path))
                .map(|node| node.kind == settings::ItemKind::Item)
                .unwrap_or(false)
        });
        if is_plain_item {
            head.push(crate::menu::MenuEntry::Item(
                crate::menu::MenuItem::new(
                    format!("__ctx:mksub:{id}"),
                    crate::i18n::t("变成子菜单").to_string(),
                )
                .badge("▸"),
            ));
        }
        for (command, label, badge) in [
            ("addsub", crate::i18n::t("添加子菜单"), "▸"),
            ("additem", crate::i18n::t("添加菜单项"), "+"),
            ("addsep", crate::i18n::t("添加分隔线"), "―"),
            ("addlabel", crate::i18n::t("添加分隔标记"), "≡"),
            ("addcol", crate::i18n::t("添加多列符"), "⫼"),
        ] {
            head.push(crate::menu::MenuEntry::Item(
                crate::menu::MenuItem::new(format!("__ctx:{command}:{id}"), label.to_string())
                    .badge(badge),
            ));
        }
        // 放在「删除这一项」**之前**：
        // - 满足「在底部」；
        // - 又不会因为菜单贴着屏幕下沿被裁掉（第一次放末尾就是这么丢的，
        //   用户截图里一条都看不到）
        let at = entries
            .iter()
            .rposition(|entry| match entry {
                crate::menu::MenuEntry::Item(item) => item.id.starts_with("__ctx:delete:"),
                _ => false,
            })
            .unwrap_or(entries.len());
        head.push(crate::menu::MenuEntry::separator());
        for (offset, entry) in head.into_iter().enumerate() {
            entries.insert(at + offset, entry);
        }
        let labels: Vec<String> = entries
            .iter()
            .filter_map(|entry| entry.item().map(|item| item.label.to_string()))
            .collect();
        crate::runlog::note(&format!(
            "[ctx] 右键菜单最终 {} 条：{:?}",
            entries.len(),
            labels
        ));
    }
    if entries.is_empty() {
        return;
    }
    // 只要主菜单还开着，右键菜单就**另开一扇小窗**，不管置不置顶。
    // 以前是「把主菜单内容换掉」：置顶时等于把主菜单顶掉，没置顶也会让用户
    // 丢掉刚刚的菜单。现在两扇窗各活各的。
    // 设置页（with_add）必须**直接把拼好的这份**弹出来：
    // 走 `open_with(Source::ItemContext)` 会让它按 id 自己再建一遍菜单，
    // 我们加进去的那 5 条就被丢掉了（用户三版都看不到，就是这个原因）。
    if with_add {
        // 设置页的菜单项列表弹出来的右键菜单：命令统一标成 `local:`，强制作用在
        // **当前配置**上。以前直接用 `__ctx:<cmd>:<id>`，而主菜单已经关掉后
        // `MenuHost` 里可能还留着上一次弹出的另一套配置名 —— 命令会被误判成
        // 「跨配置右键」，结果点「变成子菜单」之类的操作静默落到别的配置或直接
        // 提示「没有生效」。这里统一带上 local 前缀，彻底绕开那套来源判断。
        for entry in &mut entries {
            if let crate::menu::MenuEntry::Item(item) = entry {
                if let Some(rest) = item.id.strip_prefix("__ctx:") {
                    if !rest.starts_with("local:") {
                        item.id = format!("__ctx:local:{rest}").into();
                    }
                }
            }
        }
    }
    if with_add || cx.global::<MenuHost>().a().live.is_some() {
        crate::quick_menu::open(entries, cx);
        return;
    }
    open_with(cx, Source::ItemContext(id.to_string()));
}

/// 光标所在显示器的整块范围（逻辑像素）；拿不到就返回 None。
fn monitor_screen(scale: f32) -> Option<gpui::Bounds<gpui::Pixels>> {
    let (left, top, width, height) = win32::monitor_rect_at_cursor()?;
    let scale = scale.max(0.01);
    Some(gpui::Bounds {
        origin: gpui::point(gpui::px(left as f32 / scale), gpui::px(top as f32 / scale)),
        size: gpui::size(
            gpui::px(width as f32 / scale),
            gpui::px(height as f32 / scale),
        ),
    })
}

/// 呼出前定「用哪张菜单」：
///
/// - 当前这张**置顶**着 → 保留它，另起一张（这就是「菜单1 / 菜单2 同时存在」）
/// - 当前这张没置顶 → 安静地收掉它，复用同一个实例（窗口池还能用）
/// - 本来就没开 → 直接用当前实例
///
/// 顺手把「这次菜单属于哪套配置、那一刻的树」存进实例：菜单定格之后，
/// 别的配置怎么切都不影响它，右键 / 执行也都按这份树找项。
fn prepare_open(cx: &mut App, source: &Source) {
    let (open, pinned) = {
        let host = cx.global::<MenuHost>();
        // 用「有没有置顶菜单」而不是「当前这张置不置顶」：
        // 当前那张可能正好是刚点过的那张没置顶的菜单
        (host.a().live.is_some(), host.has_pinned_open())
    };
    crate::runlog::note(&format!(
        "[menu] prepare_open 现有{}{} 已置顶={}",
        if open { "一张" } else { "零张" },
        "",
        pinned
    ));
    if open {
        if pinned {
            let (state, search) = new_entities(cx);
            cx.update_global(|host: &mut MenuHost, _app: &mut App| {
                host.menus.push(MenuInstance {
                    state,
                    search,
                    slots: Vec::new(),
                    live: None,
                    pinned: false,
                    grace: None,
                    open_tick: 0,
                    sync_retry: 0,
                    restore: None,
                    profile: String::new(),
                    items: Vec::new(),
                    next_id: 1,
                });
                host.active = host.menus.len() - 1;
            });
            crate::runlog::note("[menu] prepare_open 另起一张");
        } else {
            close_active_menu(cx);
        }
    }
    let _ = source;
    let (profile, items, next_id) =
        settings::read(|settings| (settings.shown_profile(), settings.items.clone(), settings.next_id));
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        let instance = host.a_mut();
        instance.profile = profile;
        instance.items = items;
        instance.next_id = next_id;
    });
}

fn open_with(cx: &mut App, source: Source) {
    prepare_open(cx, &source);
    set_open_flag(true);
    crate::menu_edit::cancel();
    crate::menu_edit::set_active(false);
    // 只有「完整菜单 / 单支子菜单」带搜索框和快捷栏；
    // 右键某一项、托盘右键、第二问都是小窗，不该有那两条
    crate::layout::set_full_menu(matches!(
        source,
        Source::All { .. } | Source::Submenu(_)
    ));
    let t0 = std::time::Instant::now();
    if std::env::var_os("GPUI_MENU_DEBUG_LAYOUT").is_some() {
        eprintln!("[open] 进入 open_with {source:?}");
    }
    // 「跟随系统」模式下，每次弹出前问一次系统明暗
    settings::set_system_dark(matches!(
        cx.window_appearance(),
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
    ));
    timing!(t0, "开始（{source:?}）");

    // 1) 先抓「当前选中的内容」。
    //
    // 必须赶在打开任何自己的窗口之前：一旦我们的窗口拿到前台，注入的 Ctrl+C 就发到
    // 自己身上了。抓到的东西会成为菜单第一项，也是 `{selection}` 的值。
    //
    // 托盘 / 右键菜单**不抓**：那时候用户是在点我们的图标，往别的窗口发 Ctrl+C
    // 反而是打扰（还会把用户的剪贴板搅一遍）。
    let previous_foreground = win32::foreground_window();
    // 一键直达已经抓过一遍：这一次直接用那份内容
    let keep = KEEP_SELECTION.with(|flag| flag.replace(false));
    // `keep` 表示「刚抓过，别重复抓」。但如果**其实什么都没抓到**（一键直达那边
    // 抢先抓了一次却扑空），这里就该老老实实再抓一次，否则菜单里 `{selection}`
    // 永远是空的 —— 用户报的「用一键直达的快捷键呼出，拿不到选中内容」就是这个。
    let has_selection = crate::selection::current().is_some();
    if matches!(source, Source::All { capture: true, .. } | Source::Submenu(_))
        && (!keep || !has_selection)
    {
        // **先只试一次**：抓不到就立刻把菜单弹出来，别让用户干等。
        //
        // 以前是「最多试 3 次」（每次 300ms 上下），目标程序不理你的 Ctrl+C 时
        // 光这一步就要一秒多，加上后面的实时生成，用户体感是「按了没反应」。
        let captured = crate::selection::capture_quick();
        if captured.is_none() {
            // 后台再补两次；真抓到了就把菜单原地换成「按选中内容筛」那一版。
            // 只在菜单还开着、用户还没开始打字的时候换，不然会打断操作。
            let state = cx.global::<MenuHost>().a().state.clone();
            cx.spawn(async move |cx| {
                let found = cx
                    .background_executor()
                    .spawn(async move {
                        std::thread::sleep(std::time::Duration::from_millis(140));
                        // `Rc<Selection>` 不能跨线程：只把纯数据带回来，主线程再装
                        crate::selection::capture_plain(2)
                    })
                    .await;
                let Some(found) = found else {
                    return;
                };
                let _ = cx.update(|app| {
                    if !is_open(app) {
                        return;
                    }
                    crate::selection::install_plain(found);
                    state.update(app, |state, cx| {
                        if !state.query().is_empty() {
                            return;
                        }
                        state.rebuild_with(true, false);
                        cx.notify();
                    });
                    sync(app);
                });
            })
            .detach();
        }
        timing!(t0, "抓选中内容完成");
        if std::env::var_os("GPUI_MENU_DEBUG_LAYOUT").is_some() {
            eprintln!("[open] 抓取返回");
        }
    } else if matches!(source, Source::All { capture: false, .. }) && !keep {
        // 「不抓选中内容」那一颗：把上一次抓到的清掉，否则 `{selection}` 里
        // 会躺着上一次的旧内容，用户以为这次也抓到了
        crate::selection::clear();
    }

    // 1.5) 「实时生成」的子菜单：在呼出这一刻按文件夹内容重建（会清空）。
    //
    // 放在建状态之前：清空 + 重填会改设置，`rebuild_with` 随后读到的就是新内容。
    // 只跑 Live 那些，手动/仅启动时的不碰（前者等用户点，后者启动时已经跑过）。
    match &source {
        Source::All { .. } | Source::Tray => {
            // 只放运行时缓存，不写配置：写配置会让每次呼出都改一次 settings.json
            // （文件一直变、设置页那棵树跟着重建 → 行在闪）
            let n = crate::settings::refresh_runtime(crate::settings::AutoFillMode::Live, None, false);
            if n > 0 {
                timing!(t0, "实时生成重建了 {n} 项");
            }
        }
        Source::Submenu(id) => {
            // 只弹这一支：强制刷（用户就是冲着它按的键）
            crate::settings::refresh_runtime(crate::settings::AutoFillMode::Live, Some(id), true);
        }
        _ => {}
    }

    // 2) 重建菜单状态（设置改过、抓到的内容也变了，所以要无条件重建）
    //
    // `Submenu` 是「只弹这一支」：按子菜单的触发快捷键，用户要的就是这一支里的项，
    // 直接摊开摆着 —— 不是整张菜单（还得重新找一次那个子菜单在哪），
    // 也不是「只弹一个名字、移到上面才展开」。
    // 代价是它「不是完整菜单」，所以尾巴上补一条「显示全部菜单」当出口。
    let scoped = match &source {
        Source::All { .. } => None,
        Source::Submenu(id) => Some(crate::settings::submenu_entries(id)),
        Source::Tray => Some(crate::settings::tray_menu()),
        Source::ItemContext(id) => Some(crate::settings::item_context_menu(id)),
        Source::AddSelection(id) => Some(add_selection_entries(id)),
    };
    let scope_kind = match &source {
        Source::Submenu(_) => "这一支",
        Source::Tray => "托盘菜单",
        Source::ItemContext(_) => "快捷操作",
        Source::AddSelection(_) => "加入选中内容",
        Source::All { .. } => "",
    };
    let filter = matches!(source, Source::All { filter: true, .. });
    let state = cx.global::<MenuHost>().a().state.clone();
    let search = cx.global::<MenuHost>().a().search.clone();
    let menu_profile = cx.global::<MenuHost>().a().profile.clone();
    let empty = state.update(cx, |state, cx| {
        state.set_profile(&menu_profile);
        match scoped {
            Some(entries) => {
                if entries.is_empty() {
                    return true;
                }
                state.replace(entries);
            }
            None => {
                // 完整菜单：不补「显示全部菜单」（它就是全部）
                state.rebuild_with(filter, true);
                state.reset();
            }
        }
        cx.notify();
        state.entries(0).is_empty()
    });
    if std::env::var_os("GPUI_MENU_DEBUG_LAYOUT").is_some() {
        eprintln!("[open] 重建完成 entries={} empty={empty}", state.read(cx).entries(0).len());
    }
    if empty {
        // 菜单项全被关掉 / 删光了：弹一张空卡片没意义，提示一句就算了
        if !scope_kind.is_empty() {
            println!("[popup-menu] {scope_kind}里没有可显示的项");
        } else {
            println!("[popup-menu] 菜单里没有可显示的项，去设置里加一条");
        }
        return;
    }
    timing!(t0, "重建菜单树完成");
    if std::env::var_os("GPUI_MENU_DEBUG_LAYOUT").is_some() {
        eprintln!("[open] 到第 3 步（算锚点）");
    }

    // 3) 算锚点（记住刚才那个前台窗口，关菜单时把焦点还给它）
    let (cursor_pos, screen, scale) = cursor::anchor(cx);
    // 用**整块显示器**的范围（含任务栏）：贴着任务栏呼出时，
    // gpui 给的工作区会把菜单挤上去，看着离鼠标有段距离
    let screen = monitor_screen(scale).unwrap_or(screen);
    if std::env::var_os("GPUI_MENU_DEBUG_ANCHOR").is_some() {
        eprintln!(
            "[anchor] cursor=({}, {}) screen=({}, {}) {}x{}",
            f32::from(cursor_pos.x),
            f32::from(cursor_pos.y),
            f32::from(screen.origin.x),
            f32::from(screen.origin.y),
            f32::from(screen.size.width),
            f32::from(screen.size.height)
        );
    }
    // 第一列可能比设置的固定列宽宽/窄（自动列宽），x 要按它的实际宽度夹
    let first_width = {
        let snapshot = state.read(cx);
        root_width(cx, snapshot.entries(0))
    };
    let origin = anchor_origin(cursor_pos, screen, first_width);
    timing!(
        t0,
        "光标=({}, {}) 屏幕=({}, {} {}x{}) 原点=({}, {}) scale={scale}",
        f32::from(cursor_pos.x),
        f32::from(cursor_pos.y),
        f32::from(screen.origin.x),
        f32::from(screen.origin.y),
        f32::from(screen.size.width),
        f32::from(screen.size.height),
        f32::from(origin.x),
        f32::from(origin.y)
    );

    // 3) 键盘拦截（App 级，不依赖 FocusHandle）
    let keys = cx.intercept_keystrokes(|event, window, cx| on_key(event, window, cx));

    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        host.live = Some(Live {
            origin,
            screen,
            scale,
            previous_foreground,
            heights: Vec::new(),
            _keys: keys,
        });
    });

    // 4) 兜底：预热还没跑完就先补建
    let needed = layout::max_columns(&state.read(cx).menu);
    for level in cx.global::<MenuHost>().a().slots.len()..needed {
        let menu_index = cx.global::<MenuHost>().active;
        create_slot(cx, state.clone(), search.clone(), menu_index, level, scale, None);
    }
    timing!(t0, "窗口池就绪（需要 {needed} 列）");

    // 5) 摆窗口 + 抢焦点（键盘导航需要焦点在菜单窗口上）
    cx.activate(true);
    timing!(t0, "activate 完成");
    // 这里不要顺带抢前台：下面几步马上就做了，白抢一次要多花两百毫秒
    sync_with(cx, false);
    timing!(t0, "sync 完成");
    // 如果菜单是从我们自己的窗口（设置 / 编辑）里打开的：菜单抢了前台之后，
    // Windows 会把那个窗口顺便沉到别的程序底下。弹出前把它抬回普通窗口最前
    // （菜单本身是 TOPMOST，仍然压在上面），关掉菜单后它还得在原位。
    if previous_foreground != 0
        && win32::window_process_id(previous_foreground) == std::process::id()
    {
        win32::raise_above(previous_foreground);
    }
    timing!(t0, "摆窗口完成");
    // GPUI 侧的激活 + 系统侧兜底各来一次：热键刚按下时我们持有"最近输入"权限，
    // 这个时机 SetForegroundWindow 不会被系统拒绝。
    //
    // **千万别再调 `window.activate_window()`**：它会把 GPUI 记着的那套「初始
    // bounds」再 `SetWindowPos` 一遍（创建时的 0,0 / 预热高度），刚摆好的第一列
    // 就被拽回屏幕左上角、高度也变回预热那一版 —— 实测每次必现。
    // `cx.activate(true)` + `set_foreground` 已经够了：键盘事件照样进得来
    // （Esc 收一层、↑↓ 换行都是好的）。
    // 「不抢焦点」：给菜单窗口加 NOACTIVATE，并且**不**抢前台。
    // 这样在重命名文件、编辑框里按快捷键，原窗口的焦点不会丢。
    let no_focus = settings::read(|settings| settings.menu_no_focus);
    let focus_hwnd = cx
        .global::<MenuHost>()
        .slots
        .iter()
        .filter(|slot| slot.on_screen)
        .filter_map(|slot| slot.hwnd)
        .collect::<Vec<_>>();
    for hwnd in &focus_hwnd {
        win32::set_no_activate(*hwnd, no_focus);
    }
    if !no_focus {
        if let Some(hwnd) = focus_hwnd.first().copied() {
            win32::set_foreground(hwnd);
        }
    }
    // 收尾再钉一次位置：`set_foreground` 走的是系统消息，GPUI 那边可能还会补一帧
    // 布局（顺带把它记着的原点用上）。两次 SetWindowPos 一两毫秒，比「偶尔弹到
    // 屏幕左上角」强。
    reassert_positions(cx);
    timing!(t0, "钉位置完成");
    // 打开之后再「对一次账」。
    //
    // 为什么要无条件来一次：字体度量在**第一帧之前**可能还没就绪，`column_steps`
    // 量出来的文字偏窄 → 卡片偏窄 → 长名字被截断；而行高也会因为字体回退里的
    // 行距差异算出不一样的高度 → 底部被切。这都是一次性的，等几十毫秒就正常。
    // 以前只有「这一轮动过尺寸」才延后对账，宽度算错（尺寸没变）那种情况就漏了，
    // 表现正是用户说的「偶尔菜单显示不完整」。
    // 对两三遍：字体度量 / 输入法窗口的出现都会把中键那一拍的行高推后一点，
    // 只补 60ms 那一遍，偶尔还是会留下「最后一行被切掉」。
    for delay in [60u64, 160] {
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
            // 不要 steal_focus：这次只是补尺寸，别去动前台
            let _ = cx.update(|app| sync_with(app, false));
        })
        .detach();
    }
    // 6) 搜索框：每次打开都清空，并把焦点直接给它 ——
    //    用户弹菜单就是为了打字，不该还得先点一下输入框（点不到就等于「输入不了」）。
    if layout::search_place().enabled() && !no_focus {
        let input = cx.global::<MenuHost>().a().search.clone();
        input.update(cx, |input, cx| input.set_text("", cx));
        if let Some(handle) = cx.global::<MenuHost>().a().slots.first().map(|slot| slot.handle) {
            let _ = handle.update(cx, |_, window, cx| {
                let focus = input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            });
        }
    }
    // 调试用：`GPUI_MENU_DEBUG_QUERY=新建` 弹出来就把这串字打进搜索框
    // （这台机器上注入按键会被吞，验「搜索 + 筛选 + 版式」只能这么来）
    if let Ok(text) = std::env::var("GPUI_MENU_DEBUG_QUERY") {
        let input = cx.global::<MenuHost>().a().search.clone();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = cx.update(|cx| {
                input.update(cx, |input, cx| input.set_text(text, cx));
            });
        })
        .detach();
    }
    // 打开这张菜单的「那一刻」：记下当前点击计数。之后 watchdog 只忽略这**一次**
    // 点击（打开菜单本身按的那一下，比如点托盘 / 点悬浮按钮），再来的任何点击都算。
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        host.grace = Some(std::time::Instant::now());
        host.open_tick = crate::win32::click_tick();
    });
    spawn_watchdog(cx);
    spawn_selftest(cx);
    spawn_key_script(cx);
}

/// 按 `Slot` 里记着的目标位置再搬一遍（见 `open_with` 结尾的说明）。
/// 菜单搜索框现在填着什么（点它切去极简搜索框时要把词带过去）。
pub fn search_text(cx: &mut App) -> String {
    cx.try_global::<MenuHost>()
        .map(|host| host.state.read(cx).query().to_string())
        .unwrap_or_default()
}

/// 激活窗口之后连钉几次位置。
///
/// `activate_window()` 会让 GPUI 按它记着的原点再摆一次窗（我们这套是池化 +
/// 手动移动的，它记的原点经常是 0,0）—— 表现就是「点搜索框，菜单跑到左上角
/// 然后消失」。钉一次不够：GPUI 自己的那一次 SetWindowPos 可能晚一两帧到。
pub fn schedule_reassert(cx: &mut App) {
    for delay in [30u64, 120, 300] {
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(delay))
                .await;
            let _ = cx.update(|app| reassert_positions(app));
        })
        .detach();
    }
}

pub fn reassert_positions(cx: &mut App) {
    let Some(scale) = cx
        .try_global::<MenuHost>()
        .and_then(|host| host.live.as_ref().map(|live| live.scale))
    else {
        return;
    };
    let targets: Vec<(isize, f32, f32)> = cx
        .global::<MenuHost>()
        .slots
        .iter()
        .filter(|slot| slot.on_screen)
        .filter_map(|slot| slot.hwnd.map(|hwnd| (hwnd, slot.x, slot.y)))
        .collect();
    for (hwnd, x, y) in targets {
        win32::move_window(
            hwnd,
            win32::px_to_physical(x - FRAME_INSET, scale),
            win32::px_to_physical(y, scale),
        );
    }
}

/// 自检用的一行状态：菜单还开着吗、当前几列、前台窗口是不是菜单里的某一列。
fn selftest_snapshot(cx: &mut App) -> String {
    let Some(host) = cx.try_global::<MenuHost>() else {
        return "（没有菜单宿主）".to_string();
    };
    let open = host.live.is_some();
    let path = host.state.read(cx).path.clone();
    let columns = path.len();
    let ours: Vec<isize> = host
        .slots
        .iter()
        .filter(|slot| slot.on_screen)
        .filter_map(|slot| slot.hwnd)
        .collect();
    let foreground = win32::foreground_window();
    format!(
        "开={open} 列={columns} 路径={path:?} 前台={foreground:#x}({}) 可见列={ours:?}",
        if ours.contains(&foreground) {
            "在菜单里"
        } else {
            "不在菜单里"
        }
    )
}

/// 调试用自检：`GPUI_MENU_SELFTEST=1` 时，菜单弹出后自动跑一遍「↓ → ← ←」。
///
/// 为什么不用真按键：这台机器上给 GPUI 窗口注入按键会被沙箱吞掉
/// （SendInput 返回成功，窗口收不到），所以改成自己调 `handle_key` ——
/// 走的是同一条代码路径，而这一步要验证的正是「藏掉一列窗口会不会把整个菜单连带收掉」。
fn spawn_selftest(cx: &mut App) {
    if std::env::var_os("GPUI_MENU_SELFTEST").is_none() {
        return;
    }
    cx.spawn(async move |cx| {
        // ↓×3 走到「编辑」→ → 展开二级 → ↓×3 走到「变量命名」→ → 展开三级
        // → ←×4 一路退回来（第四下已经在根层，绝不能关菜单）
        let script = [
            "down", "down", "down", "right", "down", "down", "down", "right", "left", "left",
            "left", "left",
        ];
        for (index, key) in script.iter().enumerate() {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = cx.update(|app| {
                let before = selftest_snapshot(app);
                handle_key(key, app);
                let after = selftest_snapshot(app);
                println!(
                    "[selftest] #{} {key}\n    之前 {before}\n    之后 {after}",
                    index + 1
                );
            });
        }
        println!("[selftest] 结束");
    })
    .detach();
}

/// 调试用：`GPUI_MENU_DEBUG_KEYS=down,down,enter` 按顺序敲这几下（每下隔 400ms）。
///
/// 和 `GPUI_MENU_SELFTEST` 一样直接走 `handle_key` —— 这台机器上往 GPUI 窗口
/// `SendInput` 注入的按键会被吞掉（返回成功但窗口收不到），而这里要验的是
/// 「点了这一项之后菜单变成什么样」，键本身怎么进来的不重要。
///
/// 只跑一次：`__show_all__` 会重新走一遍 `open_with`，不设防就会无限重放。
static KEY_SCRIPT_PLAYED: AtomicBool = AtomicBool::new(false);

fn spawn_key_script(cx: &mut App) {
    let Ok(script) = std::env::var("GPUI_MENU_DEBUG_KEYS") else {
        return;
    };
    let keys: Vec<String> = script
        .split(',')
        .map(|key| key.trim().to_lowercase())
        .filter(|key| !key.is_empty())
        .collect();
    if keys.is_empty() || KEY_SCRIPT_PLAYED.swap(true, Ordering::SeqCst) {
        return;
    }
    cx.spawn(async move |cx| {
        for key in keys {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = cx.update(|app| {
                handle_key(&key, app);
                println!("[keys] {key} → {}", selftest_snapshot(app));
            });
        }
    })
    .detach();
}

/// 执行了一个菜单项：关菜单 → 按顺序跑动作 → 更新主窗口状态。
///
/// 顺序很重要：先关菜单，焦点才会还给用户原来那个窗口；
/// 「发送按键 / 发送文本」这类动作打的正是那个窗口。
pub fn finish(id: SharedString, label: SharedString, actions: Vec<ActionStep>, cx: &mut App) {
    note_ctx_source(&id, cx);
    // 右键菜单里那几条不是普通动作：id 前缀认出来交给专门的处理器
    // 设置页的「下拉选择」：`__pick:<槽位>:<命令>`，选中后直接写进设置
    if let Some(rest) = id.strip_prefix("__pick:") {
        let mut parts = rest.splitn(2, ':');
        let slot = parts.next().unwrap_or("").to_string();
        let command = parts.next().unwrap_or("").to_string();
        crate::settings::update(cx, |settings| match slot.as_str() {
            "ctrl" => settings.ctx_shortcuts.ctrl = command.clone(),
            "shift" => settings.ctx_shortcuts.shift = command.clone(),
            "alt" => settings.ctx_shortcuts.alt = command.clone(),
            "middle" => settings.ctx_shortcuts.middle = command.clone(),
            "fctrl" => settings.floating_ctx.ctrl = command.clone(),
            "fshift" => settings.floating_ctx.shift = command.clone(),
            "falt" => settings.floating_ctx.alt = command.clone(),
            "fmiddle" => settings.floating_ctx.middle = command.clone(),
            _ => {}
        });
        return;
    }
    if let Some(rest) = id.strip_prefix("__ctx:") {
        // 先把这个右键菜单收掉（quick_menu 那扇小窗）。
        //
        // 主菜单**不跟着关**：以前只要它不是置顶就直接 close_all，
        // 结果「点了右键菜单里的项，主菜单和右键菜单一起消失」——
        // 用户想的是先看效果、不对再换个操作。
        // 只有会**改菜单内容**的命令（删除 / 新建 / 粘贴 / 编辑…）才收起主菜单，
        // 因为下次看到的应该是改过之后的样子。
        crate::quick_menu::close(cx);
        if is_open(cx) && !is_pinned(cx) {
            close_active_menu(cx);
        }
        run_context_action(rest, cx);
        return;
    }
    // 「显示全部菜单」：**原地**换成不筛的完整菜单。
    //
    // 以前是「关掉再重新弹一次」：窗口被收起来又摆出来，尺寸/内容偶尔来不及跟上，
    // 表现就是「点了以后菜单还是原来那么小，下半截不见了」。原地换树只走一次
    // `sync()`（该 resize 的 resize、该重画的现画），不闪、尺寸也不会错。
    // 顺手保住「刚抓到的选中内容」——它还在树里，只是这次不按它筛。
    if std::env::var_os("GPUI_MENU_DEBUG_SHOWALL").is_some() {
        eprintln!("[finish] id={id}");
    }
    if id.as_ref() == "__show_all__" {
        // 换树 + 重排窗口池放到**这一拍之后**：在点击回调里直接做，
        // 等于在菜单自己的事件处理中途重建窗口，偶发卡死/半截菜单（甚至崩）。
        cx.defer(apply_show_all);
        return;
    }
    println!("[popup-menu] 触发菜单项: {label} ({id})");
    // 「最近运行」：执行过的项记一笔（关掉开关就不记）
    crate::settings::record_recent(cx, id.as_ref());
    let state = cx.global::<AppStateHandle>().0.clone();
    state.update(cx, |state, cx| {
        state.last_action = Some(label);
        state.hits += 1;
        cx.notify();
    });
    // 这次执行用哪份选中内容：
    // - 置顶菜单：放了一会儿，内容可能已经换了 → 现场抓
    // - 未置顶菜单且打开时抓到了：**就用那份**，连「执行前重新抓取」都不许覆盖
    //   （重抓时光标压在菜单上 / 资源管理器的重命名框已经关了，只会抓到别的东西）
    // - 其它（打开时就没抓到）：现场抓
    let pinned = is_pinned(cx);
    let policy = if pinned {
        crate::selection::RunPolicy::Fresh
    } else if crate::selection::current().is_some() {
        crate::selection::RunPolicy::UseCaptured
    } else {
        crate::selection::RunPolicy::Fresh
    };
    crate::selection::set_run_policy(policy);
    if pinned {
        crate::selection::request_recapture();
    }
    // 置顶 + 「点了也不收」：连续点几项时菜单不该每点一次就消失
    // 只关**执行的那一张**（置顶的其它菜单不该被它带走）
    let menu_was_open = is_open(cx) || crate::quick_menu::is_open();
    let stay_open = is_pinned(cx) && crate::settings::read(|settings| settings.pin_stays_open);
    if !stay_open && menu_was_open {
        // 快捷键直接执行时菜单本来就没开：没必要走一遍 close_active_menu
        // （它会写日志、清空搜索框、重置菜单状态并 notify，长按连发时白做几十次）。
        close_active_menu(cx);
    }
    let append = crate::settings::appends_selection(&id);
    // 要现场抓的话，先把前台还给别人：置顶菜单 + 「不抢焦点」关闭时，
    // 此刻前台就是我们自己的菜单窗口，Ctrl+C 发过去抓不到任何东西。
    //
    // **只在菜单真的开着时做**：如果是编辑菜单项 / 设置窗口在前台（比如在输入框里
    // 选中文字，按触发快捷键直接执行一项），把前台还给「最近一个别人的窗口」会把
    // 编辑窗口的焦点抢走 —— 用户看到的就是「编辑菜单项失去焦点、也抓不到选中内容」。
    if policy == crate::selection::RunPolicy::Fresh && menu_was_open {
        crate::win32::release_foreground_for_capture();
    }
    run_actions(actions, append, None, false, cx);
}

/// 交给 `start` 的网址：空格换成 `%20`、去掉引号/换行。
///
/// 不处理的话，选中内容带空格时 `start "" https://…?q=Disney in`
/// 会被 cmd 当成两个参数 —— 只搜到第一个词。
fn url_for_shell(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .replace(' ', "%20")
        .replace(['\r', '\n', '\t'], "")
}

/// 菜单项右键菜单里那几条（`__ctx:` 后面那半截）。
/// 快捷菜单（独立窗口）点到一条时走这里：右键命令走 `run_context_action`，
/// 普通项走 `finish`（和主菜单点一下完全一样）。
thread_local! {
    /// 弹出「菜单项右键菜单」那一刻抓到/持有的选中内容。
    ///
    /// 用户可能过一会儿才点「把选中内容加到这一项后面」，这期间 `selection::current()`
    /// 可能已经被清掉（别处又弹了一次不抓取的菜单、或者抓取超时），
    /// 那样点了就没反应 —— 表现成「这个功能失效了」。
    static CTX_SELECTION: std::cell::RefCell<Option<std::rc::Rc<crate::selection::Selection>>> =
        const { std::cell::RefCell::new(None) };
}

/// 弹右键菜单时调一次：留一份选中内容。
fn stash_selection_for_context() {
    CTX_SELECTION.with(|slot| *slot.borrow_mut() = crate::selection::current());
}

/// 右键菜单里要用选中内容时，优先用「现在的」，没有就用弹出时留下的那份。
fn context_selection() -> Option<std::rc::Rc<crate::selection::Selection>> {
    crate::selection::current().or_else(|| CTX_SELECTION.with(|slot| slot.borrow().clone()))
}

/// 命令行用：按 id 直接跑一个菜单项（和点菜单项同一条路）。
pub fn run_item_from_cli(cx: &mut App, id: &str) {
    let label = crate::settings::read(|settings| {
        settings
            .item_ref(id)
            .map(|item| item.label.clone())
            .unwrap_or_default()
    });
    run_entry(SharedString::from(id.to_string()), SharedString::from(label), cx);
}

/// 按住键点击命中的「功能菜单项」：和普通点击一样关菜单 → 按顺序执行它的动作。
/// 功能项的 id 以 `__` 开头（隐藏容器里的），不会进「最近运行」。
pub fn run_click_function(item: crate::settings::ItemSetting, cx: &mut App) {
    crate::quick_menu::close_raw();
    finish(
        SharedString::from(item.id),
        SharedString::from(item.label),
        item.actions,
        cx,
    );
}

pub fn run_entry(id: SharedString, label: SharedString, cx: &mut App) {
    note_ctx_source(&id, cx);
    if std::env::var_os("GPUI_MENU_DEBUG_ENTRY").is_some() {
        eprintln!("[entry] id={id} label={label}");
    }
    if let Some(rest) = id.strip_prefix("__ctx:") {
        // `local:` = 来自设置页的菜单项列表：强制只操作当前配置（见 open_item_context_ex）
        let (rest, force_local) = match rest.strip_prefix("local:") {
            Some(rest) => (rest, true),
            None => (rest, false),
        };
        // 只关小窗；主菜单（可能置顶着）留着 —— 但下面这几条会**改菜单内容**，
        // 收起主菜单才是合理的（下次打开才是新的样子）
        crate::quick_menu::close_raw();
        let command = rest.split_once(':').map(|(c, _)| c).unwrap_or(rest);
        // 注意不含 `addsel`：它可能要先弹「完整路径 / 裸文件名」那一问，
        // 这里跟着收就把刚弹出来的问题菜单又关掉了
        let mutating = ctx_changes_menu(command);
        run_context_action_ex(rest, force_local, cx);
        if mutating {
            if crate::menu_edit::active() && is_open(cx) {
                // 编辑模式：改完菜单项不关菜单，原地按新树重排（所见即所得）
                refresh_edit_after_change(cx);
            } else {
                crate::popup::close_active_menu(cx);
            }
        }
        return;
    }
    let actions = crate::settings::read(|settings| {
        settings
            .find_path(&id)
            .and_then(|path| settings.node(&path))
            .map(|item| item.actions.clone())
            .unwrap_or_default()
    });
    crate::settings::record_recent(cx, &id);
    let append = crate::settings::appends_selection(&id);
    // 没经过菜单（触发键 / 悬浮按钮 / 搜索框直达）：没有「打开那一刻」的内容，
    // 必须现场抓一次
    crate::selection::set_run_policy(crate::selection::RunPolicy::Fresh);
    crate::selection::request_recapture();
    run_actions(actions, append, None, false, cx);
}

/// 右键菜单里这条命令会不会改动菜单内容（改了就顺带收起主菜单）。
///
/// 只影响「看一眼就走」的命令（打开所在位置、复制路径、把选中内容加到这一项…）
/// 一律保留主菜单 —— 否则用户点一下菜单就没了，得重新呼出。
fn ctx_changes_menu(command: &str) -> bool {
    matches!(
        command,
        "paste" | "addselfull" | "addselbare" | "toggle" | "icon" | "delete"
            | "delete_many"
            | "duplicate" | "add" | "additem" | "addsub" | "addsep" | "addlabel"
            | "addcol" | "mksub" | "edit"
    )
}

/// 「修饰键 + 点菜单项」用：直接执行右键菜单里的某条命令。
pub fn run_ctx_command(command: &str, id: &str, cx: &mut App) {
    // 先把右键小窗收掉（如果开着），再按普通路径执行
    crate::quick_menu::close(cx);
    // 这是「绕过菜单直达」的一种，选中内容按现场抓
    crate::selection::set_run_policy(crate::selection::RunPolicy::Fresh);
    crate::selection::request_recapture();
    run_context_action(&format!("{command}:{id}"), cx);
}

/// 右键菜单作用在**别的配置**的某一项上。
///
/// 每个命令都在那份文件上做（脱离的 `MenuSettings`），做完写回同一个文件；
/// 当前配置的内存树和文件都不参与。
fn foreign_context_action(profile: &str, command: &str, id: &str, cx: &mut App) {
    // 「悬浮为桌面按钮」可以：按钮 id 编码成 `配置名::项id`，按钮自己知道去那套里找项
    if command == "float" {
        let qualified = crate::floating::qualified_id(profile, id);
        crate::floating::add(&qualified, cx);
        return;
    }
    // 「加到这一项后面」可以：直接在它那套配置的文件上插入
    if command == "addselfull" {
        add_selection_items_foreign(profile, id, true, cx);
        return;
    }
    if command == "addselbare" {
        add_selection_items_foreign(profile, id, false, cx);
        return;
    }
    if command == "addsel" {
        // 要问「完整路径 / 裸文件名」的那一问属于主菜单流程；跨配置时按设置里定好的来
        let full = !matches!(
            crate::settings::read(|settings| settings.add_selection_path),
            crate::selection::AddSelectionPath::Bare
        );
        add_selection_items_foreign(profile, id, full, cx);
        return;
    }
    if command == "fav" {
        // 收藏是**全局一份**（存 `配置名::项id`），跨配置也能收藏，删配置也不会丢
        let qualified = format!("{profile}::{id}");
        crate::settings::toggle_favorite_qualified(cx, &qualified);
        return;
    }
    if false {
        crate::hint::show_tip(
            cx,
            crate::i18n::t("这个菜单来自别的配置：这条操作只能在它自己的配置里用"),
        );
        return;
    }
    let done = crate::settings::with_foreign_profile(profile, |detached| match command {
        "copy" => detached
            .find_path(id)
            .and_then(|path| detached.node(&path).map(|item| item.label.clone()))
            .map(|label| {
                if !label.is_empty() {
                    win32::write_clipboard_text(&label);
                }
            })
            .is_some(),
        "copyitem" => detached
            .find_path(id)
            .and_then(|path| detached.node(&path))
            .and_then(|item| crate::settings::clipboard_payload(std::slice::from_ref(item)))
            .map(|text| win32::write_clipboard_text(&text))
            .is_some(),
        "duplicate" => match detached.find_path(id) {
            Some(path) => {
                let Some(item) = detached.node(&path).cloned() else {
                    return false;
                };
                let container = path[..path.len().saturating_sub(1)].to_vec();
                detached.paste_items(&container, Some(&path), vec![item]);
                true
            }
            None => false,
        },
        "delete" => match detached.find_path(id) {
            Some(path) => {
                detached.remove_at(&path);
                true
            }
            None => false,
        },
        "toggle" => match detached.find_path(id) {
            Some(path) => {
                if let Some(item) = detached.node_mut(&path) {
                    item.enabled = !item.enabled;
                }
                true
            }
            None => false,
        },
        "paste" => {
            let Some(text) = win32::read_clipboard_text() else {
                return false;
            };
            let Some(items) = crate::settings::items_from_clipboard(&text) else {
                return false;
            };
            let Some(path) = detached.find_path(id) else {
                return false;
            };
            let container = path[..path.len().saturating_sub(1)].to_vec();
            detached.paste_items(&container, Some(&path), items);
            true
        }
        _ => false,
    });
    if done != Some(true) {
        crate::hint::show_tip(cx, crate::i18n::t("这条操作在这里没有生效"));
    }
}

fn run_context_action(rest: &str, cx: &mut App) {
    run_context_action_ex(rest, false, cx);
}

/// `force_local` = 这条命令来自设置页菜单项列表，必须只作用在当前配置上。
fn run_context_action_ex(rest: &str, force_local: bool, cx: &mut App) {
    focus_menu_of_foreground(cx);
    let (command, id) = match rest.split_once(':') {
        Some((command, id)) => (command, id),
        None => (rest, ""),
    };
    // 「编辑模式」：在当前弹出的菜单上直接拖动菜单项调整布局（所见即所得）。
    // 放在最前面：别的配置弹出来的菜单也要能进（下面那段会把外来命令直接
    // 丢给 foreign_context_action，editmode 没实现就成「这条操作没有生效」）。
    if command == "editmode" {
        set_edit_mode(cx, !crate::menu_edit::active());
        return;
    }
    // 编辑模式专属命令：重命名 / 剪切（粘贴在下面 paste 分支里走统一入口）
    if crate::menu_edit::active() {
        match command {
            "rename" if !id.is_empty() => {
                request_edit_rename(id, cx);
                return;
            }
            "cut" if !id.is_empty() => {
                edit_copy_or_cut(&[id.to_string()], true, cx);
                return;
            }
            _ => {}
        }
    }
    // 编辑模式开着时：右键菜单的命令都作用在当前内存树（哪怕是别的配置菜单的
    // 临时预览树），改完由 `refresh_edit_after_change` 写回那套配置自己的 `.runa`
    let editing = crate::menu_edit::active();
    let menu_profile = cx
        .try_global::<MenuHost>()
        .map(|host| host.a().profile.clone())
        .unwrap_or_default();
    let editing_foreign = editing && {
        let effective = settings::read(|settings| settings.effective_profile());
        !menu_profile.trim().is_empty() && menu_profile != effective
    };
    if editing_foreign && command == "edit" && !id.is_empty() {
        crate::runlog::note(&format!(
            "[ctx] 编辑模式下编辑外来配置项 id={id:?} 来源={menu_profile:?}"
        ));
        crate::item_editor::open_for(Some(menu_profile.clone()), id, cx);
        return;
    }
    // 悬浮按钮的 id 可能是 `配置名::项id`（跨配置）：先拆开，
    // 否则后面每条命令都拿这个复合 id 去找项 → 全都"没有生效"
    let (id_prefix, id) = if force_local {
        (None, id)
    } else {
        match id.split_once("::") {
            Some((profile, rest)) if !profile.trim().is_empty() && !rest.is_empty() => {
                (Some(profile.to_string()), rest.trim_end_matches("#fav"))
            }
            _ => (None, id),
        }
    };
    // 右键来自**别的配置**：所有条目都要作用到那套配置里的那一项上。
    // 做法是拿一份**脱离的**设置对象在它的 `.runa` 上做操作再写回 ——
    // 内存里那棵树（当前配置）全程不碰，也就不会写错文件。
    let source = if force_local || id.is_empty() {
        if force_local {
            // 把可能残留的跨配置来源清掉，免得污染下一条右键命令
            let _ = CTX_PROFILE.with(|slot| slot.borrow_mut().take());
        }
        None
    } else if let Some(profile) = id_prefix.clone() {
        // 悬浮按钮那种：来源就是 id 里写的那套配置
        let current = settings::read(|settings| settings.effective_profile());
        if profile != current {
            Some(profile)
        } else {
            None
        }
    } else {
        let from_menu = cx.global::<MenuHost>().a().profile.clone();
        let picked = CTX_PROFILE.with(|slot| slot.borrow_mut().take());
        let profile = if from_menu.trim().is_empty() {
            picked
        } else {
            Some(from_menu)
        };
        profile.filter(|profile| {
            let current = settings::read(|settings| settings.effective_profile());
            !profile.trim().is_empty() && profile != &current
        })
    };
    // 这次操作属于哪套配置：id 里写的（悬浮按钮）优先，其次是菜单来源
    let ctx_owner = if force_local {
        None
    } else {
        id_prefix.clone().or_else(|| source.clone())
    };
    // 编辑模式：跳过跨配置分支，下面统一走本地 match（作用在预览中的那份树上），
    // 改完 `refresh_edit_after_change` 会 persist 到它自己的 .runa 并重收菜单
    if !editing {
    if let Some(profile) = ctx_owner.clone() {
        // 这三条是「按钮自己」的事，要落到下面的本地 match（那里用编码 id 找按钮）
        if matches!(
            command,
            "float" | "floatrun" | "floatclose" | "floatsizeup" | "floatsizedown"
        ) {
            // 继续往下走
        } else if command == "edit" {
            crate::runlog::note(&format!(
                "[ctx] 外来 edit id={id:?} 来源={profile:?} 当前={:?}",
                settings::read(|s| s.effective_profile())
            ));
            crate::item_editor::open_for(Some(profile), id, cx);
            return;
        } else {
            foreign_context_action(&profile, command, id, cx);
            // 跨配置写的是另一份 `.runa`，`settings::update` 不会跑；手动让开着的窗口
            // （快捷键总览表格等）刷一帧，按新文件重新收表
            cx.refresh_windows();
            return;
        }
    }
    }
    match command {
        // 「悬浮为桌面按钮」：把这一项变成桌面上一个独立置顶的小按钮
        // ---- 设置页的「添加…」：都在这一项**后面、同一层**插 ----
        "mksub" => {
            let id = id.to_string();
            settings::update(cx, |settings| {
                if let Some(path) = settings.find_path(&id) {
                    settings.wrap_in_submenu(&path);
                }
            });
            return;
        }
        "additem" | "addsub" | "addsep" | "addlabel" | "addcol" => {
            let command = command.to_string();
            let id = id.to_string();
            settings::update(cx, |settings| {
                let Some(path) = settings.find_path(&id) else {
                    return;
                };
                let container: Vec<usize> = path[..path.len().saturating_sub(1)].to_vec();
                let after = Some(path.as_slice());
                match command.as_str() {
                    "addsub" => {
                        settings.add_submenu_in(&container, after);
                    }
                    "additem" => {
                        settings.add_item_in(&container, after);
                    }
                    "addsep" => {
                        settings.add_separator_in(&container, after);
                    }
                    "addlabel" => {
                        settings.add_label_in(&container, after);
                    }
                    _ => {
                        settings.add_column_break_in(&container, after);
                    }
                }
            });
            return;
        }
        "float" => {
            let target = match &ctx_owner {
                Some(profile) => crate::floating::qualified_id(profile, id),
                None => id.to_string(),
            };
            crate::floating::add(&target, cx);
        }
        "floatrun" => {
            let target = match &ctx_owner {
                Some(profile) => crate::floating::qualified_id(profile, id),
                None => id.to_string(),
            };
            crate::floating::run(&target, cx);
        }
        "floatclose" => {
            let target = match &ctx_owner {
                Some(profile) => crate::floating::qualified_id(profile, id),
                None => id.to_string(),
            };
            crate::floating::close(&target, cx);
        }
        "floatsizeup" => {
            let target = match &ctx_owner {
                Some(profile) => crate::floating::qualified_id(profile, id),
                None => id.to_string(),
            };
            crate::floating::resize(&target, 8.0, cx);
        }
        "floatsizedown" => {
            let target = match &ctx_owner {
                Some(profile) => crate::floating::qualified_id(profile, id),
                None => id.to_string(),
            };
            crate::floating::resize(&target, -8.0, cx);
        }
        "edit" => {
            // 分隔标记：打开专门的小输入框改文字（菜单项编辑器不是给它用的）
            let label_text = settings::read(|settings| {
                settings
                    .find_path(id)
                    .and_then(|path| settings.node(&path))
                    .filter(|node| node.kind == crate::settings::ItemKind::Label)
                    .map(|node| node.label.clone())
            });
            if let Some(text) = label_text {
                crate::label_ui::open(id, &text, cx);
                return;
            }
            // 悬浮按钮那种（`配置名::项id` 已在上面拆好）：直接编辑那一套
            if let Some(wanted) = id_prefix.clone() {
                crate::item_editor::open_for(Some(wanted), id, cx);
                return;
            }
            let profile = CTX_PROFILE.with(|slot| slot.borrow_mut().take());
            crate::runlog::note(&format!(
                "[ctx] edit id={id:?} 来源={profile:?} 当前配置={:?} 菜单快照={:?}",
                settings::read(|s| s.effective_profile()),
                cx.try_global::<MenuHost>().map(|h| h.a().profile.clone())
            ));
            crate::item_editor::open_for(profile, id, cx);
        }
        // 「在这一项后面新建…」：插成它的兄弟（和列表上方那排按钮同一套规则）
        "add" | "addsub" | "addsep" | "addcol" => {
            let kind = command;
            settings::update(cx, |settings| {
                let Some(path) = settings.find_path(id) else {
                    return;
                };
                let container = path[..path.len().saturating_sub(1)].to_vec();
                let after = Some(path.as_slice());
                match kind {
                    "add" => settings.add_item_in(&container, after),
                    "addsub" => settings.add_submenu_in(&container, after),
                    "addsep" => settings.add_separator_in(&container, after),
                    _ => settings.add_column_break_in(&container, after),
                };
            });
        }
        "settings" => crate::settings_ui::open(cx),
        // 「复制菜单项 id」：命令行 `--run <id>`、写配置、发给别人都用得上
        "copyid" => {
            let qualified = match &ctx_owner {
                Some(profile) => format!("{profile}:{id}"),
                None => id.to_string(),
            };
            win32::write_clipboard_text(&qualified);
            crate::runlog::note(&format!("[ctx] 复制 id = {qualified}"));
        }
        "copy" => {
            let label = crate::settings::read(|settings| {
                settings
                    .find_path(id)
                    .and_then(|path| settings.node(&path))
                    .map(|item| item.label.clone())
                    .unwrap_or_default()
            });
            if !label.is_empty() {
                win32::write_clipboard_text(&label);
            }
        }
        "toggle" => {
            settings::update(cx, |settings| {
                if let Some(path) = settings.find_path(id) {
                    if let Some(item) = settings.node_mut(&path) {
                        item.enabled = !item.enabled;
                    }
                }
            });
            // 编辑模式：不关菜单，稍后 run_entry 里 refresh_edit_after_change 原地刷新
            if !crate::menu_edit::active() {
                close_all(cx);
            }
        }
        "icon" => {
            settings::update(cx, |settings| {
                if let Some(path) = settings.find_path(id) {
                    if let Some(item) = settings.node_mut(&path) {
                        if item.badge.trim().is_empty() {
                            if let Some(program) = item.program_path() {
                                item.badge = program;
                            }
                        } else {
                            item.badge.clear();
                        }
                    }
                }
            });
        }
        "delete" => {
            settings::update(cx, |settings| {
                if let Some(path) = settings.find_path(id) {
                    settings.remove_at(&path);
                }
            });
        }
        // 编辑模式批量删除：id 里是用 \x1f 拼起来的一串设置 id
        "delete_many" => {
            let ids: Vec<String> = id
                .split('\u{1f}')
                .map(str::trim)
                .filter(|one| !one.is_empty())
                .map(str::to_string)
                .collect();
            settings::update(cx, |settings| {
                settings.remove_many(&ids);
            });
        }
        // 复制成「可粘贴的菜单项」：和列表里 Ctrl+C 同一份格式
        "copyitem" => {
            let payload = settings::read(|settings| {
                settings
                    .find_path(id)
                    .and_then(|path| settings.node(&path))
                    .and_then(|item| settings::clipboard_payload(std::slice::from_ref(item)))
            });
            if let Some(text) = payload {
                win32::write_clipboard_text(&text);
                // 普通复制：清掉之前 Ctrl+X 留着的剪切标记，免得之后粘贴误删原项
                crate::menu_edit::clear_cut_marker();
            }
        }
        // 原地复制一份，插在这一项下面
        "duplicate" => {
            settings::update(cx, |settings| {
                let Some(path) = settings.find_path(id) else {
                    return;
                };
                let Some(item) = settings.node(&path).cloned() else {
                    return;
                };
                let container = path[..path.len().saturating_sub(1)].to_vec();
                settings.paste_items(&container, Some(&path), vec![item]);
            });
        }
        // 粘贴到这一项下面（从系统剪贴板读，格式同 Ctrl+C）
        "paste" => {
            // 编辑模式：统一走编辑粘贴（支持剪切移动，并把新项选中）
            if crate::menu_edit::active() {
                edit_paste_clipboard(if id.is_empty() { None } else { Some(id) }, cx);
                return;
            }
            let Some(text) = win32::read_clipboard_text() else {
                return;
            };
            let Some(items) = settings::items_from_clipboard(&text) else {
                return;
            };
            settings::update(cx, |settings| {
                let Some(path) = settings.find_path(id) else {
                    settings.paste_items(&[], None, items);
                    return;
                };
                let container = path[..path.len().saturating_sub(1)].to_vec();
                settings.paste_items(&container, Some(&path), items);
            });
            // 菜单内容变了：普通模式收掉主菜单（下次打开才是新的样子）；
            // 编辑模式不关菜单，由 run_entry 里的 refresh_edit_after_change 原地重排
            if !crate::menu_edit::active() {
                close_all(cx);
            }
        }
        // 把当前选中的东西变成菜单项，插在这一项后面。
        //
        // 选中是**文件**时要问一句写完整路径还是裸文件名（和从资源管理器拖进设置页
        // 的菜单项一模一样）：`运行程序` 那一栏本来就走 PATH，写 `notepad.exe` 才
        // 跟着 PATH 走；写死 C:\Windows\notepad.exe 换了机器就废。
        // 选中是**文字**时没得选，直接当一项加进去。
        "addsel" => {
            let Some(selection) = context_selection() else {
                return;
            };
            if selection.files.is_empty() {
                add_selection_items(id, true, cx);
            } else {
                // 老行为是每次都问一句；设置里可以定死成「总是完整路径 / 总是裸文件名」，
                // 天天往菜单里加文件的人就不用每次点两下了
                match crate::settings::read(|settings| settings.add_selection_path) {
                    crate::selection::AddSelectionPath::Ask => {
                        open_add_selection_question(cx, id);
                    }
                    crate::selection::AddSelectionPath::Full => {
                        add_selection_items(id, true, cx);
                        close_all(cx);
                    }
                    crate::selection::AddSelectionPath::Bare => {
                        add_selection_items(id, false, cx);
                        close_all(cx);
                    }
                }
            }
        }
        "fav" => {
            // 加入 / 取消收藏（右键菜单里的「★ / ☆」）
            crate::settings::toggle_favorite(cx, id);
            // **不要** close_all：右键小窗自己会关，主菜单（可能是置顶的）要留着
        }
        "addselfull" => add_selection_items(id, true, cx),
        "addselbare" => add_selection_items(id, false, cx),
        other => eprintln!("[popup-menu] 不认识的快捷操作 {other:?}"),
    }
}

/// 「把选中内容加到这一项后面」的第二问：完整路径还是只填文件名。
fn add_selection_entries(id: &str) -> Vec<crate::menu::MenuEntry> {
    vec![
        crate::settings::ctx_entry(
            format!("__ctx:addselfull:{id}"),
            crate::i18n::t("写完整路径").to_string(),
            "📄",
        ),
        crate::settings::ctx_entry(
            format!("__ctx:addselbare:{id}"),
            crate::i18n::t("只填文件名（跟着 PATH 找）").to_string(),
            "✎",
        ),
    ]
}

/// 真的加：一批文件（或一段文字）变成菜单项，插在 `target` 后面。
///
/// 落点和设置页里拖文件进来完全一致（`add_program_items` + 「插在选中项后面」），
/// 所以两边的结果长得一模一样 —— 名字取文件名去后缀、文件夹一律完整路径。
/// 弹「完整路径 / 只填文件名」那一问。
///
/// **菜单已经开着的时候不能走 `open_with`**：它开头就 `if live.is_some() { return }`，
/// 于是什么也不会发生（用户报的「这个功能失效了」就是这个）。
/// 这种情况直接把主菜单内容换成这一问。
fn open_add_selection_question(cx: &mut App, id: &str) {
    // 菜单已经开着：**用独立小窗**问这一句。
    // 不能走 `open_with`（它开头 `if live.is_some() { return }`，等于什么都不做），
    // 也不该去改主菜单内容（那是置顶菜单，动了就没了）。
    if cx.global::<MenuHost>().a().live.is_some() {
        crate::quick_menu::open(add_selection_entries(id), cx);
        return;
    }
    open_with(cx, Source::AddSelection(id.to_string()));
}

/// 「选中内容 → 若干菜单项（文案 + 程序值）」。
fn selection_specs(full_path: bool) -> Option<Vec<(String, String)>> {
    let selection = context_selection()?;
    let mut specs: Vec<(String, String)> = Vec::new();
    for path in &selection.files {
        let path = std::path::Path::new(path);
        let label = crate::tree_view::drop_label(path);
        // 和拖进设置页同一个口径：一律套双引号（带空格的路径才不会散架）
        let program = if full_path || path.is_dir() {
            crate::settings::MenuSettings::quote_path(&path.display().to_string())
        } else {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());
            crate::settings::MenuSettings::quote_path(&name)
        };
        specs.push((label, program));
    }
    if specs.is_empty() {
        // 文字：整段当「运行程序」，名字取第一行头几十个字
        let text = selection.text.trim().to_string();
        if text.is_empty() {
            return None;
        }
        let label: String = text
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(24)
            .collect();
        let label = if label.trim().is_empty() {
            crate::i18n::t("选中内容").to_string()
        } else {
            label.trim().to_string()
        };
        specs.push((label, text));
    }
    Some(specs)
}

fn add_selection_items(target: &str, full_path: bool, cx: &mut App) {
    let Some(specs) = selection_specs(full_path) else {
        return;
    };
    let target = target.to_string();
    let shown = target.clone();
    let ids = settings::update(cx, move |settings| {
        let Some(path) = settings.find_path(&target) else {
            return Vec::new();
        };
        let container: Vec<usize> = path[..path.len().saturating_sub(1)].to_vec();
        settings.add_program_items(&container, Some(&path), &specs)
    });
    println!("[popup-menu] 把选中内容加到 {shown} 后面：{} 项", ids.len());
}

/// 把选中内容加到**别的配置**的某一项后面：在它自己的 `.runa` 上改完写回。
fn add_selection_items_foreign(profile: &str, target: &str, full_path: bool, cx: &mut App) {
    let Some(specs) = selection_specs(full_path) else {
        return;
    };
    let target = target.to_string();
    let added = crate::settings::with_foreign_profile(profile, |detached| {
        let Some(path) = detached.find_path(&target) else {
            return 0;
        };
        let container: Vec<usize> = path[..path.len().saturating_sub(1)].to_vec();
        detached
            .add_program_items(&container, Some(&path), &specs)
            .len()
    });
    crate::runlog::note(&format!(
        "[ctx] 外来 addsel {profile} / {target} 加了 {:?} 项",
        added.unwrap_or(0)
    ));
    if added.unwrap_or(0) > 0 {
        // 那张菜单还开着的话内容已经旧了：收起来，下次呼出重新读文件
        refresh_profile_menus(profile, cx);
        crate::hint::show_tip(
            cx,
            crate::i18n::t("已加到那套菜单；再呼出一次就能看到（菜单已收起）"),
        );
    }
}

/// 调试用：不等点菜单，直接跑某一项的动作（`GPUI_MENU_DEBUG_RUN=<条目 id>`）。
///
/// 用来验证「运行程序只填文件名」有没有真补成完整路径 —— 补成了才会真的启动。
/// 直接跑一批动作（自动规则用：它的菜单项不在主菜单树里）。
/// 跑一批动作，并且**像快捷键那样**先抓一次选中内容。
///
/// 悬浮按钮是常驻的，用户点它的时候选中内容早换过好几次了；
/// 以前直接 `run_actions_now`（不抓、不接）→ `{selection}` 是空的 / 用的是很久以前的。
/// 命令行 / 外部调用用：把一批动作按给定「接上选中」跑掉。
pub fn run_actions_public(cx: &mut App, actions: Vec<ActionStep>, append: bool) {
    run_actions(actions, append, None, false, cx);
}

pub fn run_actions_with_selection(cx: &mut App, actions: Vec<ActionStep>) {
    if actions.is_empty() {
        return;
    }
    // 动作里有「运行程序」/ `{selection}` / 需要划词的扩展才值得去抓
    let needs = crate::settings::actions_need_selection(&actions);
    if needs {
        let _ = crate::selection::capture_quick_for_entry();
    } else {
        crate::selection::clear();
    }
    run_actions(actions, needs, None, false, cx);
}

pub fn run_actions_now(cx: &mut App, actions: Vec<ActionStep>) {
    if actions.is_empty() {
        return;
    }
    run_actions(actions, false, None, false, cx);
}

pub fn run_item_now(cx: &mut App, id: &str) {
    let actions = settings::read(|settings| {
        let path = settings.find_path(id)?;
        settings.node(&path).map(|item| item.actions.clone())
    });
    match actions {
        Some(actions) if !actions.is_empty() => run_actions(actions, false, None, false, cx),
        _ => eprintln!("[popup-menu] 条目 {id:?} 没有动作可跑"),
    }
}

/// 热字符串命中：跑这一项的动作，跑完把被吞掉的结束键补出去。
///
/// 和点菜单的区别：
/// - **不关菜单**（本来就没开）；
/// - **不接选中内容**（打字场景没有选中内容，接了等于凭空往命令里塞东西）；
/// - 第一条动作**不等那 80ms**：触发词刚从屏幕上删掉，晚一点出字用户就看得出卡；
/// - 动作全跑完要补发结束键（Tab / 回车被钩子吞掉了，得还给目标程序）。
pub fn run_hotstring(
    cx: &mut App,
    id: &str,
    replay: Option<Replay>,
    ime_cleanup: Option<usize>,
) {
    // 中文输入法还压着组字（拼音在候选窗里没上屏）：先让输入法把这段丢掉，
    // 再按「屏幕上已提交的字符数」退格。这两步必须在这里做 —— `Imm*` 是
    // 线程绑定的，钩子线程调了也没用。
    if let Some(count) = ime_cleanup {
        // 输入法的上下文挂在**拿到焦点的那个控件**上（浏览器、编辑器都是这样），
        // 只在顶层窗口上取消是取消不掉的
        let target = crate::win32::input_target();
        let hwnd = if target.1 != 0 { target.1 } else { target.0 };
        if std::env::var_os("GPUI_MENU_DEBUG_HS").is_some() {
            eprintln!(
                "[hs] 取消组字前 composition={} 要退格={count}",
                crate::win32::ime_composition_len(hwnd)
            );
        }
        // 先按一下 Esc：输入法收到 Esc 会自己把组字丢掉（和人手按一样）。
        //
        // 为什么不用 `ImmNotifyIME(CPS_CANCEL)`：跨进程调 Imm* 拿到的 context
        // 读不到组字内容（实测 `ImmGetCompositionString` 一直返回 0），
        // 取消也就时灵时不灵。Esc 是走正常输入通道的，输入法一定认。
        crate::win32::send_virtual_key(0x1B);
        std::thread::sleep(std::time::Duration::from_millis(40));
        crate::win32::cancel_ime_composition(hwnd);
        // 取消是**异步**的。以前只固定睡 25ms 就往下走，结果组字窗还开着，
        // 注入的替换文本被输入法当成拼音吃掉 —— 屏幕上什么都不剩。
        // 现在轮询到「组字真的没了」再继续，最多等 300ms。
        for _ in 0..30 {
            if crate::win32::ime_composition_len(hwnd) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
        if std::env::var_os("GPUI_MENU_DEBUG_HS").is_some() {
            eprintln!(
                "[hs] 取消组字后 composition={} 目标窗口={hwnd}",
                crate::win32::ime_composition_len(hwnd)
            );
        }
        crate::win32::send_backspaces(count);
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    // 绑在子菜单上：先把被吞掉的结束字符还给目标程序，再弹那一支
    if settings::item_is_submenu(id) {
        if let Some(replay) = replay {
            replay.send();
        }
        open_submenu(cx, id);
        return;
    }
    let actions = settings::read(|settings| {
        settings
            .find_path(id)
            .and_then(|path| settings.node(&path))
            .map(|item| item.actions.clone())
            .unwrap_or_default()
    });
    if actions.is_empty() {
        // 没动作（比如只是个占位项）：至少别把用户敲的那个结束字符吞掉
        if let Some(replay) = replay {
            replay.send();
        }
        return;
    }
    run_actions(actions, false, replay, true, cx);
}

/// 按顺序执行多条动作，每条之间按 `delay_ms` 等待。
///
/// 用 `cx.spawn` 跑成一条异步链，界面不会被 `sleep` 卡住；
/// `Keys` / `Text` 前面再多等一点，等系统把前台窗口切回去。
///
/// `replay` 是热字符串场景专用的：动作全跑完以后把被钩子吞掉的结束字符
/// （空格 / 标点 / Tab / 回车）补发出去，否则用户在目标程序里按的那一下就像没按。
/// `eager` = 第一条动作不等那 80ms（热字符串要求「立刻出字」）。
fn run_actions(
    actions: Vec<ActionStep>,
    append_selection: bool,
    replay: Option<Replay>,
    eager: bool,
    cx: &mut App,
) {
    if actions.is_empty() {
        return;
    }
    // 无代码扩展动作先展开成普通动作序列（执行的仍是同一套代码）；
    // 脚本扩展保持原样，由 `execute_step` 丢到后台线程跑。
    let actions: Vec<ActionStep> = actions
        .iter()
        .flat_map(|step| {
            // 无代码扩展先过一遍 requires / regex 门禁：不满足就保留原步骤，
            // 让 execute_step 把明确的错误原因弹出来（不悄悄执行）
            if step.kind == ActionKind::Extension {
                if let Some(ext) = crate::extensions::enabled(step.value.trim()) {
                    if crate::extensions::gate_extension(&ext).is_err() {
                        return vec![step.clone()];
                    }
                }
            }
            crate::extensions::resolve_steps(step).unwrap_or_else(|| vec![step.clone()])
        })
        .collect();
    cx.spawn(async move |cx| {
        for (index, step) in actions.iter().enumerate() {
            if step.kind.needs_focus_back() && !(eager && index == 0) {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(80))
                    .await;
            }
            let mut failure = None;
            let _ = cx.update(|app| {
                if let Err(err) = execute_step(app, step, append_selection) {
                    failure = Some(err);
                }
            });
            if let Some(err) = failure {
                eprintln!(
                    "[popup-menu] 第 {} 条动作失败（{}）: {err}",
                    index + 1,
                    step.summary()
                );
                // 以前只打日志，用户点了没反应也不知道为什么（「没效果」）。
                // 在鼠标旁边弹一句，至少能看到失败原因。
                let text = if crate::i18n::is_english() {
                    format!("Action failed: {err}")
                } else {
                    format!("执行失败：{err}")
                };
                let _ = cx.update(|app| {
                    crate::hint::show_tip(app, &text);
                    crate::hint::hide_soon(app, 5000);
                });
            }
            if step.delay_ms > 0 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(step.delay_ms as u64))
                    .await;
            }
        }
        if let Some(replay) = replay {
            replay.send();
        }
    })
    .detach();
}

/// 执行单条动作。
/// 单独跑一条动作（编辑窗口里的「测试」按钮用）。
///
/// 和菜单里执行走的是同一段代码：占位符展开、程序解析、按键发送全一致，
/// 差别只在于不抓选中内容（`append_selection = false`）。
pub fn test_run_step(cx: &mut App, step: &ActionStep) -> Result<(), String> {
    // 无代码扩展：展开成普通动作逐个跑（不经过 run_actions 的展平）
    if step.kind == ActionKind::Extension {
        if let Some(steps) = crate::extensions::resolve_steps(step) {
            for sub in steps {
                execute_step(cx, &sub, false)?;
            }
            return Ok(());
        }
    }
    execute_step(cx, step, false)
}

pub(crate) fn execute_step(cx: &mut App, step: &ActionStep, append_selection: bool) -> Result<(), String> {
    // 占位符在**执行的这一刻**才替换：`{clipboard}` 这类要取实时值。
    // 内置动作的值是动作 key，替换了反而认不出来，所以它不参与。
    // 脚本是**代码**：`{...}` 在 AHK 里是对象字面量 / 热键语法，不能整套替换；
    // 但 RunAny 的 `%getZz%` 必须认（用户从 RunAny 导进来的脚本里到处是它）。
    let value = if matches!(step.kind, ActionKind::Builtin | ActionKind::Extension) {
        step.value.trim().to_string()
    } else if step.kind == ActionKind::Script {
        crate::placeholders::expand_runany(step.value.trim())
    } else {
        crate::placeholders::expand(step.value.trim())
    };
    // 选中内容里常带**看不见的字符**（从网页/PDF 复制来的零宽空格、NBSP…）。
    // 直接塞进命令行会让 `ping` / `cmd` 认不出来（用户报「换成 {selection} 就报错误的参数」）。
    let cleaned = sanitize_cli(&value);
    let value = cleaned.as_str();
    // 每条「运行程序」的最终命令行都落一份日志：出问题时直接看这个文件，
    // 不用再让用户设环境变量重跑（`%TEMP%\runany-run.log`，只保留最近 200 行）
    let note_selection = crate::selection::current()
        .map(|selection| selection.placeholder_text())
        .unwrap_or_default();
    let note_selection = note_selection.chars().take(40).collect::<String>();
    crate::runlog::note(&format!(
        "[{}] {} 最终命令 = {value:?} | 选中={note_selection:?}",
        step.kind.label(),
        if append_selection { "接选中内容" } else { "单独执行" }
    ));
    if std::env::var_os("GPUI_MENU_DEBUG_RUNLINE").is_some() {
        eprintln!("[run] 最终命令 = {value:?}");
    }
    match step.kind {
        ActionKind::Run => {
            if value.is_empty() {
                return Ok(());
            }
            // 「运行程序 + 接上选中内容」：`code ` + `"D:\a b.txt"` 这样拼
            // 有时候（尤其是**直接用快捷键**跑这一项时）根本没抓过选中内容：
            // 菜单没弹出来过，`current()` 是空的 —— 命令后面就少一个文件路径，
            // 看着像「没获取到选中文件」。这里补一次现场抓取再取参数。
            // 命令里**已经写了** `{selection}` / `%getZz%`：说明作者自己在控制选中内容
            // 放在哪儿，再往末尾接一份就成了两份（用户要求：这种情况下不管
            // 「末尾自动接上选中」开没开，都不追加）。
            let already_uses_selection = crate::settings::step_mentions_selection(step);
            let appended = if append_selection && !already_uses_selection {
                match crate::selection::append_arg() {
                    Some(arg) => Some(arg),
                    None => {
                        crate::selection::capture_quick_for_entry();
                        crate::selection::append_arg()
                    }
                }
            } else {
                None
            };
            let command = match appended {
                Some(argument) => format!("{value} {argument}"),
                None => value.to_string(),
            };
            // 只填了文件名（没有 `\` 没有 `:`）就去本地索引里补成完整路径：
            // `cmd` 自己只会按 PATH 找，装进 Program Files 的那些它找不到。
            let command = crate::progindex::resolve_command(&command);
            // 管理员 / 已在运行的处置 / 工作目录 / 窗口状态都在 `runopts` 里分叉，
            // 没有这些参数时还是走原来那条「交给 shell 起一个」的路
            // 「运行方式」：AHK Run（ShellExecute）/ 命令行窗口 / 直接启动
            let mode = crate::runopts::RunMode::from_key(
                step.params
                    .get(crate::settings::run_opts::MODE)
                    .map(String::as_str)
                    .unwrap_or(""),
            );
            match mode {
                crate::runopts::RunMode::Ahk => {
                    // AHK 的 `Run`：**原样**把整条命令行交给系统，一个字符都不改
                    // （不加引号、不拆程序/参数、不补路径 —— 用户明确要求）。
                    // 只把换行拍平，因为命令行里换行等于「第二条命令」。
                    let line = command.replace(['\r', '\n'], " ").trim().to_string();
                    if crate::win32::create_process(&line).is_ok() {
                        return Ok(());
                    }
                    // 网址 / 文档关联这类 CreateProcess 起不来的，整条丢给外壳
                    crate::win32::shell_execute(&line, "").map_err(|err| err.to_string())
                }
                // 命令行窗口：开一个看得见的窗口，命令原样丢进去（不做引号处理）
                crate::runopts::RunMode::Cmd => spawn_command_raw(&command)
                    .map_err(|err| err.to_string()),
                crate::runopts::RunMode::Direct => {
                    // `… cmd.exe /K ping … ` 这种「要开一个命令行窗口」的写法，
                    // 交给 cmd /C 会多套一层命令解释器，参数被再拆一次 ——
                    // 直接 CreateProcess 整条命令行（和 AHK 一样）最稳。
                    let lower = command.to_ascii_lowercase();
                    let console_style = (lower.contains("cmd.exe ")
                        || lower.starts_with("cmd "))
                        && (lower.contains(" /k ") || lower.contains(" /c "));
                    if console_style && crate::win32::create_process(&command).is_ok() {
                        return Ok(());
                    }
                    // 直接启动：路径带空格又没写引号时替用户补上（老行为，别的模式不再这么干）
                    let command = quote_program(&command);
                    crate::runopts::execute(cx, &command, &step.params, |line| {
                        spawn_command(line).map_err(|err| err.to_string())
                    })
                }
            }
        }
        ActionKind::Url => {
            if value.is_empty() {
                return Ok(());
            }
            // 选中内容里带空格时，`start "" https://…?q=Disney in` 会被 cmd 拆成两条：
            // 只搜到 "Disney"。空格换成 %20 再整体加引号，`&` 之类的也不会被当成
            // 命令分隔符。
            let url = url_for_shell(value);
            spawn_command(&format!("start \"\" \"{url}\"")).map_err(|err| err.to_string())
        }
        ActionKind::Keys => {
            if value.is_empty() {
                return Ok(());
            }
            win32::send_keys(value)
        }
        ActionKind::Text => {
            if value.is_empty() {
                return Ok(());
            }
            // 每条动作自己记这两个开关（`None` = 默认：认记号、不用粘贴）
            let escapes = step.text_escapes.unwrap_or(true);
            let paste = step.text_paste.unwrap_or(false);
            if paste {
                // 剪贴板粘贴：稳，能进长文本；执行完会把剪贴板还原
                win32::paste_text(value, step.paste_wait_ms.unwrap_or(220) as u64)
            } else if escapes {
                // 认识 `{Enter}` `{Tab}` `{Backspace}` 这类记号（`{{` 打一个大括号）
                win32::send_text_with_keys(value)
            } else {
                // 关掉记号：`{Enter}` 就是这六个字符，原样打出去
                win32::send_text(value)
            }
        }
        ActionKind::Builtin => {
            // 老配置里的 9 个内置动作（open-settings / quit …）还要能跑
            if let Some(action) = BuiltinAction::from_key(value) {
                run_builtin_action(action, cx);
                return Ok(());
            }
            crate::actions::execute(cx, value, &step.params)
        }
        ActionKind::Script => {
            let lang = crate::actions::ScriptLang::from_key(step.param("lang").unwrap_or("v1"));
            crate::actions::run_script(value, lang)
        }
        ActionKind::Extension => run_extension(cx, value, step),
    }
}

/// 执行一条扩展动作。
///
/// - 无代码扩展正常情况下已被 `run_actions` 展平成普通步骤；走到这里说明是
///   单独测试，按顺序同步跑一遍子步骤即可。
/// - 脚本扩展：后台线程跑（带超时 + 杀进程树），结果回到界面线程后写剪贴板 / 弹提示。
fn run_extension(cx: &mut App, id: &str, step: &ActionStep) -> Result<(), String> {
    let id = id.trim();
    if id.is_empty() {
        return Err(crate::i18n::t("还没选择扩展").to_string());
    }
    let Some(ext) = crate::extensions::enabled(id) else {
        let reason = match crate::extensions::get(id) {
            Some(found) if found.error.is_some() => {
                let detail = found.error.unwrap_or_default();
                if crate::i18n::is_english() {
                    format!("Extension \"{id}\" failed to load: {detail}")
                } else {
                    format!("扩展「{id}」加载失败：{detail}")
                }
            }
            Some(_) => {
                if crate::i18n::is_english() {
                    format!("Extension \"{id}\" is disabled (Settings → Extensions)")
                } else {
                    format!("扩展「{id}」还没启用（设置 → 扩展中心）")
                }
            }
            None => {
                if crate::i18n::is_english() {
                    format!("Extension \"{id}\" is not installed (Settings → Extensions)")
                } else {
                    format!("找不到扩展「{id}」（设置 → 扩展中心）")
                }
            }
        };
        return Err(reason);
    };
    if !ext.is_script() {
        crate::extensions::gate_extension(&ext)?;
        let steps = crate::extensions::resolve_steps(step)
            .ok_or_else(|| crate::i18n::t("扩展动作配置无效").to_string())?;
        for sub in steps {
            execute_step(cx, &sub, false)?;
        }
        return Ok(());
    }
    let params = step.params.clone();
    // 脚本扩展默认靠 `runany.input.text` 拿当前选中内容：直达执行（快捷键 /
    // 悬浮按钮 / 命令行 / 置顶菜单）时菜单没经历过抓取或内容已旧，按运行策略
    // 在这里现场补抓一次（前台是自己窗口时会转给最近的外部窗口）。
    if ext.manifest.grab_selection.unwrap_or(true) {
        let policy = crate::selection::take_run_policy();
        let recapture = crate::selection::take_recapture();
        let auto_fresh = crate::settings::read(|settings| settings.recapture_before_run);
        let fresh = match policy {
            crate::selection::RunPolicy::UseCaptured => false,
            crate::selection::RunPolicy::Fresh => true,
            crate::selection::RunPolicy::Auto => recapture || auto_fresh,
        };
        if fresh || crate::selection::current().is_none() {
            let _ = crate::selection::capture_quick_for_entry();
        }
    } else {
        let _ = crate::selection::take_run_policy();
        let _ = crate::selection::take_recapture();
    }
    // 选中内容是主线程 thread_local：必须在主线程先拍一份快照，再丢给后台线程跑脚本
    let snapshot = crate::extensions::SelectionSnapshot::from_current();
    let run_token = crate::ext_ui::next_run_token();
    crate::ext_ui::claim_live_run(cx, run_token);
    let (tx, rx) = std::sync::mpsc::channel::<crate::ext_js::LiveUiUpdate>();
    let sink: crate::ext_js::UiSink = std::sync::Arc::new(move |update| {
        let _ = tx.send(update);
    });
    let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // 运行期实时刷新卡片（先画出「翻译中…」，哪个引擎返回就先更新哪个）
    {
        let ext_poll = ext.clone();
        let params_poll = params.clone();
        let snapshot_poll = snapshot.clone();
        let rx_poll = rx.clone();
        let done_poll = done.clone();
        cx.spawn(async move |cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            let mut updates: Vec<crate::ext_js::LiveUiUpdate> = Vec::new();
            if let Ok(guard) = rx_poll.lock() {
                updates.extend(guard.try_iter());
            }
            let finished = done_poll.load(std::sync::atomic::Ordering::SeqCst);
            if finished {
                if let Ok(guard) = rx_poll.lock() {
                    updates.extend(guard.try_iter());
                }
            }
            if !updates.is_empty() {
                let _ = cx.update(|app| {
                    for update in updates {
                        crate::ext_ui::apply_live_update(
                            app,
                            &ext_poll,
                            &params_poll,
                            &snapshot_poll,
                            run_token,
                            update,
                        );
                    }
                });
            }
            if finished {
                break;
            }
        })
        .detach();
    }

    let ext_bg = ext.clone();
    let params_bg = params.clone();
    let snapshot_bg = snapshot.clone();
    cx.spawn(async move |cx| {
        let outcome = cx
            .background_executor()
            .spawn(async move {
                crate::extensions::run_script_with_live(
                    &ext_bg,
                    &params_bg,
                    Some(snapshot_bg),
                    Some(sink),
                )
            })
            .await;
        let _ = cx.update(|app| {
            crate::extensions::apply_outcome_for_run(
                app,
                &ext,
                &params,
                &snapshot,
                &outcome,
                Some(run_token),
            )
        });
        done.store(true, std::sync::atomic::Ordering::SeqCst);
    })
    .detach();
    Ok(())
}

/// 内置动作：都是本程序自己的事，所以直接在这里分发。
pub fn run_builtin_action(action: BuiltinAction, cx: &mut App) {
    match action {
        BuiltinAction::OpenSettings => crate::settings_ui::open(cx),
        // 极简搜索框：和全局快捷键是同一条路径（已经开着就收起）
        BuiltinAction::OpenQuickSearch => {
            // 已经开着就收起，没开就打开（同一个快捷键那种手感）
            crate::quick_search::toggle(cx);
        }
        BuiltinAction::ToggleTheme => {
            // 跟随系统时要按「现在实际是深还是浅」来决定切到哪一边
            let dark_now = settings::read(|settings| {
                match settings.theme_mode {
                    settings::ThemeMode::Dark => true,
                    settings::ThemeMode::Light => false,
                    settings::ThemeMode::FollowSystem => {
                        matches!(
                            cx.window_appearance(),
                            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
                        )
                    }
                }
            });
            let next = if dark_now {
                settings::ThemeMode::Light
            } else {
                settings::ThemeMode::Dark
            };
            settings::update(cx, |settings| settings.theme_mode = next);
            crate::settings_ui::repaint_trees(cx);
        }
        BuiltinAction::ToggleSuspend => {
            let paused = crate::suspend::toggle();
            // 托盘菜单上的文字要跟着变（下次右键就能看到「恢复」）
            crate::settings::update(cx, |_| {});
            crate::tray::refresh(cx);
            crate::runlog::note(&format!(
                "[suspend] 现在{}",
                if paused { "暂停（热键放行）" } else { "已恢复" }
            ));
        }
        BuiltinAction::OpenConfigDir => {
            if let Some(path) = settings::config_path_display().and_then(|path| {
                std::path::Path::new(&path)
                    .parent()
                    .map(|p| p.to_path_buf())
            }) {
                // 和 AHK 插件页的「打开文件夹」走同一个入口：
                // 配了第三方文件管理器就用它，没配才用系统默认
                crate::win32::open_folder(&path.display().to_string());
            }
        }
        // 「关于」是设置窗口里的一页：没开就开、开着就翻过去
        BuiltinAction::About => crate::settings_ui::open_about(cx),
        BuiltinAction::ReloadMenu => {
            // 设置已经在内存里，菜单树按 revision 重建；这里只把窗口池收一下再预热
            settings::update(cx, |_| {});
            close_all(cx);
        }
        // 托盘菜单里的「打开完整菜单」：菜单这会儿已经收起来了，重开一份
        BuiltinAction::OpenMenu => open(cx),
        BuiltinAction::Restart => {
            // 先把菜单收掉、把焦点还给用户原来的窗口，再拉一个新的自己。
            // 用 `cmd` 中转 + 等一秒：直接 `spawn` 的话，旧进程还没退干净，
            // 新进程可能和它抢同一个托盘图标 / 全局热键。
            close_all(cx);
            restart_self();
            cx.quit();
        }
        BuiltinAction::Quit => cx.quit(),
        BuiltinAction::CloseMenu => close_active_menu(cx),
        BuiltinAction::CopySelection => {
            // 菜单第一项：把弹出前抓到的选中内容写回剪贴板
            // （用抓取那一刻的剪贴板快照，所以文件 / 图片也是原样回去的）
            crate::selection::copy_back();
        }
    }
}

/// 退出后把自己重新拉起来（等一秒，让旧进程把托盘图标、热键还回去）。
///
/// 用 `ping` 当 `sleep`：`timeout` 在 `CREATE_NO_WINDOW` 下会报「输入重定向不受支持」。
fn restart_self() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let command = format!("ping -n 2 127.0.0.1 >nul & start \"\" \"{}\"", exe.display());
    let _ = spawn_command(&command);
}

/// 起一个后台进程，走 shell（Windows 用 `cmd`，其它平台用 `sh`）。
#[cfg(windows)]
/// 让 `cmd /C` 原样吃掉一整串命令。
///
/// 这里必须用 `raw_arg`（不是 `arg`）：路径里有空格时要靠 `"..."` 让 cmd 认出
/// 程序名，而普通的 `arg` 会再套一层引号转义，cmd 拿到的就成了带引号的
/// **名字**（实测报「'"C:\...\a.exe"' 不是内部或外部命令」）。
/// 程序路径带空格、而用户没写引号时，替他把**程序那一截**引起来。
///
/// `D:\Tools\Notepad4.exe D:\a b\x.json`（程序路径本身没空格）→ 不动；
/// `D:\Green Apps\Notepad4.exe x.json`（程序路径有空格）→ `"D:\Green Apps\Notepad4.exe" x.json`。
/// 判断依据：从长到短截取前缀，看哪一段真的是一个存在的文件。
fn quote_program(command: &str) -> String {
    let text = command.trim();
    if text.is_empty() || text.starts_with('"') {
        return text.to_string();
    }
    // 整条就是一个存在的文件（路径里有空格、但没有任何参数）：
    // 这种也要引起来，否则 `cmd /C` 会把它拆成好几截。
    if std::path::Path::new(text).is_file() {
        return if text.contains(' ') {
            format!("\"{text}\"")
        } else {
            text.to_string()
        };
    }
    if !text.contains(' ') {
        return text.to_string();
    }
    // 逐个空格当作「程序 / 参数」的分界，取**最长**的那个存在的文件
    let mut best: Option<&str> = None;
    for (index, _) in text.match_indices(' ') {
        let candidate = &text[..index];
        if std::path::Path::new(candidate).is_file() {
            best = Some(candidate);
        }
    }
    match best {
        // **路径本身没空格就不要加引号**：`"C:\Windows\System32\cmd.exe" /K ping 1.2.3.4 -t`
        // 交给 cmd 时，cmd 会把开头这对引号当成「窗口标题」处理掉，后面的参数就错位，
        // ping 于是回一句「错误的参数 1.2.3.4。」（用户实测）。只有真的带空格时才需要引号。
        Some(program) if program.contains(' ') => {
            format!("\"{program}\"{}", &text[program.len()..])
        }
        Some(program) => format!("{program}{}", &text[program.len()..]),
        None => text.to_string(),
    }
}

/// 清掉从网页 / PDF 复制过来时夹带的无形字符。
///
/// 这些字符肉眼看不见，但会让命令行认不出参数（`ping 1.2.3.4<ZWSP>` 就是
/// 「错误的参数」）。控制字符一律换成空格，连续的空白合并成一个。
fn sanitize_cli(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for ch in text.chars() {
        // 零宽 / 方向标记 / BOM / NBSP：直接丢掉（NBSP 换空格）
        let ch = match ch {
            '\u{00a0}' | '\u{2007}' | '\u{202f}' => ' ',
            '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
            | '\u{feff}' => continue,
            _ => ch,
        };
        let ch = if ch.is_control() { ' ' } else { ch };
        if ch == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        out.push(ch);
    }
    out.trim().to_string()
}
/// 开一个**看得见**的命令行窗口，命令原样交给 cmd（不额外包引号）。
fn spawn_command_raw(command: &str) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("cmd")
        .arg("/C")
        .raw_arg(command.trim())
        .creation_flags(0x0000_0010) // CREATE_NEW_CONSOLE：看得见
        .spawn()
        .map(|_| ())
}
fn spawn_command(command: &str) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW：别为一个菜单项闪一下黑窗口
    //
    // **命令以引号开头时要再套一层**（并把 /S 带上）：
    //   字面量形如  /S /C  ""C:\a b\app.exe" "arg""  （最外层那一对是给我们自己的）
    // 系统的命令解释器会把最外层的一对引号吃掉；只套一层的话，
    // `"C:\a b\app.exe" "arg"` 会被拆坏，启动失败（用户实测的第二种写法）。
    let command = command.trim();
    let mut line = std::process::Command::new("cmd");
    if command.starts_with('"') {
        line.arg("/S").arg("/C");
        line.raw_arg(format!("\"{command}\""));
    } else {
        line.arg("/C");
        line.raw_arg(command);
    }
    line.creation_flags(0x0800_0000).spawn().map(|_| ())
}

#[cfg(not(windows))]
fn spawn_command(command: &str) -> std::io::Result<()> {
    std::process::Command::new("sh")
        .args(["-c", command])
        .spawn()
        .map(|_| ())
}

fn spawn_shell(args: &[&str]) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW：别为一个菜单项闪一下黑窗口
    std::process::Command::new("cmd")
        .args(args)
        .creation_flags(0x0800_0000)
        .spawn()
        .map(|_| ())
}

#[cfg(not(windows))]
fn spawn_shell(args: &[&str]) -> std::io::Result<()> {
    let command = args.last().copied().unwrap_or("");
    std::process::Command::new("sh")
        .args(["-c", command])
        .spawn()
        .map(|_| ())
}

/// 调试用：直接把菜单换成「完整菜单」（`GPUI_MENU_DEBUG_SHOWALL=1`）。
///
/// 走的就是「显示全部菜单」那一条代码路径 —— 手上没有选中内容时，
/// 正常途径弹出来的本来就是完整菜单，压根没有那条入口可点。
/// 「显示全部菜单」：**原地**换成不筛的完整菜单。
///
/// 在 `finish` 里用 `cx.defer` 调：换树 + 重排窗口池会动窗口，
/// 在菜单自己的点击回调中途做，偶发卡死 / 半截菜单。
fn apply_show_all(cx: &mut App) {
    // 延迟这一拍之间菜单可能已经被关了（点了外面 / Esc）：那就什么都不做
    if cx.global::<MenuHost>().a().live.is_none() {
        return;
    }
    let started = std::time::Instant::now();
    // 关键在 `set_full_menu(true)`：版式要从「筛选菜单」切回完整菜单
    // （搜索框 / 快捷栏 / 高度基准都跟着变）。少了它，换完树窗口还是
    // 筛选时那套尺寸 —— 也就是「菜单还是原来那么小」。
    crate::layout::set_full_menu(true);
    let state = cx.global::<MenuHost>().a().state.clone();
    state.update(cx, |state, cx| {
        state.rebuild_with(false, true);
        state.reset();
        cx.notify();
    });
    // 搜索框清空（否则内容全了、框里还留着上一轮的词）
    let input = cx.global::<MenuHost>().a().search.clone();
    input.update(cx, |input, cx| input.set_text("", cx));
    // 旧的可视高度、以及每列「上次画的是哪版树」全部作废：
    // 不清的话，新树恰好一样高时那一列不会重画（屏幕上留着旧内容），
    // 键盘翻页也还按旧高度算
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        if let Some(live) = host.live.as_mut() {
            live.heights.clear();
        }
        for slot in host.slots.iter_mut() {
            slot.revision = 0;
            slot.height = -1.0; // 逼 place() 重新 resize（它拿这个和算出来的比）
            slot.width = -1.0;
        }
    });
    sync(cx);
    if std::env::var_os("GPUI_MENU_DEBUG_SHOWALL").is_some() {
        eprintln!(
            "[showall] 换完完整菜单用了 {:.1} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
}

pub fn show_all_now(cx: &mut App) {
    if cx.global::<MenuHost>().a().live.is_none() {
        return;
    }
    finish(
        SharedString::from("__show_all__"),
        SharedString::from(crate::i18n::t("显示全部菜单")),
        Vec::new(),
        cx,
    );
}

/// 只收**没有置顶**的菜单（置顶的那几张留着）。
///
/// 点菜单外面时用这个：置顶的菜单1 不该被菜单2 陪着一起关掉。
pub fn close_unpinned(cx: &mut App) {
    if let Some(host) = cx.try_global::<MenuHost>() {
        let list: Vec<String> = host
            .menus
            .iter()
            .filter(|menu| menu.live.is_some())
            .map(|menu| format!("{}(置顶={})", menu.profile, menu.pinned))
            .collect();
        crate::runlog::note(&format!("[menu] close_unpinned 开着的：{list:?}"));
    }
    for _ in 0..16 {
        let idx = cx
            .global::<MenuHost>()
            .menus
            .iter()
            .rposition(|menu| menu.live.is_some() && !menu.pinned);
        let Some(idx) = idx else {
            break;
        };
        cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = idx);
        close_active_menu(cx);
    }
    // 还有开着的（置顶的）就继续保持"菜单开着"的旗子，
    // 并把「当前」挪到还活着的那张上（否则 active 指着一个已经关掉的空实例）
    let alive = cx
        .global::<MenuHost>()
        .menus
        .iter()
        .rposition(|menu| menu.live.is_some());
    let still_open = alive.is_some();
    if let Some(index) = alive {
        cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = index);
    }
    set_open_flag(still_open);
    if !still_open {
        cx.update_global(|host: &mut MenuHost, _app: &mut App| {
            host.active = 0;
            let instance = host.a_mut();
            instance.profile.clear();
            instance.items.clear();
            instance.restore = None;
        });
    }
}

#[track_caller]
pub fn close_all(cx: &mut App) {
    // 记下**是谁**调的：置顶菜单被莫名其妙关掉时，日志直接指向那一行
    let loc = std::panic::Location::caller();
    crate::runlog::note(&format!(
        "[menu] close_all（全关）来自 {}:{}",
        loc.file().rsplit(['\\', '/']).next().unwrap_or(loc.file()),
        loc.line()
    ));
    // 一次收掉**所有**还开着的菜单（置顶的那几张也一起收）：
    // 从最后一张往前关，关一张就是「当前这张」
    for _ in 0..16 {
        let idx = cx
            .global::<MenuHost>()
            .menus
            .iter()
            .rposition(|menu| menu.live.is_some());
        let Some(idx) = idx else {
            break;
        };
        cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = idx);
        close_active_menu(cx);
    }
    set_open_flag(false);
    // 关完之后回到那个空实例上，并把它的快照清掉：
    // 留着旧的配置名，下一次右键会误判成「来自别的配置」
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        host.active = 0;
        let instance = host.a_mut();
        instance.profile.clear();
        instance.items.clear();
        instance.restore = None;
    });
}

pub(crate) fn close_active_menu(cx: &mut App) {
    let was_editing = crate::menu_edit::active();
    crate::menu_edit::cancel();
    crate::menu_edit::clear_snapshot();
    crate::menu_edit::set_active(false);
    if was_editing {
        // 编辑模式没点确定就关了菜单：任务栏按钮 / 置顶状态要还原，
        // 否则窗口池里的这扇窗下次复用还会挂在任务栏上
        apply_edit_chrome(cx, false);
    }
    if let Some(host) = cx.try_global::<MenuHost>() {
        let menu = host.a();
        crate::runlog::note(&format!(
            "[menu] close_active 当前#{}({}) 置顶={} 共{}张",
            host.active,
            menu.profile,
            menu.pinned,
            host.menus.iter().filter(|m| m.live.is_some()).count()
        ));
    }
    set_open_flag(false);
    // 搜索框那套层级设定要复原，不然下次打开菜单它就是普通层
    set_search_ime_mode(false);
    // 搜索框里的词跟着菜单一起清掉：下次呼出应该是干净的完整菜单
    if let Some(host) = cx.try_global::<MenuHost>() {
        let input = host.search.clone();
        let state = host.state.clone();
        input.update(cx, |input, cx| input.set_text("", cx));
        state.update(cx, |state, cx| {
            state.set_query(String::new());
            cx.notify();
        });
    }
    // 主菜单收了，挂在它上面的点右键小窗也要一起收（否则会孤零零留在屏幕上）
    crate::quick_menu::close(cx);
    // 悬停提示跟着菜单一起收（它是独立窗口，不收就一直挂在那儿）
    crate::tooltip::hide_now();
    let Some(live) = cx.global_mut::<MenuHost>().a_mut().live.take() else {
        return;
    };
    // 先把焦点还给用户原来的窗口，再把菜单挪走，
    // 否则焦点会留在一个看不见的窗口上。
    //
    // 用 `bring_to_front` 而不是只 `set_foreground`：菜单是 TOPMOST、又抢过前台，
    // 光交还前台不一定能把那个窗口从别的程序下面捞出来（点「打开菜单试试」之后
    // 设置窗口跑到别的窗口底下，就是这个原因）。
    // 只有当「前台还停在我们自己的窗口上」时才把焦点还回去。
    //
    // 用户反馈的坑：在记事本里打开菜单 → 置顶 → 切到别的窗口 → 取消置顶 →
    // 点菜单外面关掉 → **记事本被捞到最前面**。因为这里的 previous_foreground
    // 还是记事本，无条件 bring_to_front 就等于把它从用户正看着的窗口后面拽出来。
    let ours: Vec<isize> = all_menu_windows(cx);
    let foreground = win32::foreground_window();
    let still_ours = foreground == 0 || ours.contains(&foreground);
    if still_ours && live.previous_foreground != 0 {
        win32::bring_to_front(live.previous_foreground);
    }
    drop(live); // _keys 随之解绑

    // 桌面悬浮按钮也是置顶层：刚才菜单把自己抬到最前，把它们压住了。
    // 菜单关掉之后重新抬一次，它们才回到桌面最上面。
    crate::floating::raise_all();

    // 按「配置专用键」弹出的菜单：收起来时把配置切回原来那份
    // （切回去只是预览态还原，不落盘）。
    let restore = cx.update_global(|host: &mut MenuHost, _app: &mut App| host.a_mut().restore.take());
    // 收菜单要把「临时切过去的配置」还原 —— 但**正在编辑别的配置的项**时不能还原：
    // 编辑器读的是全局那棵树，一还原它就变成当前配置里的同 id 项了
    // （用户报的「编辑窗口显示的不是这个菜单项」，日志里就是关菜单紧跟在打开编辑器之后）
    if crate::settings::foreign_edit_target().is_none() {
        if let Some(original) = restore {
            let _ = crate::settings::switch_profile(cx, &original);
            crate::settings::cancel_pending_profile(cx);
        }
    }

    if CAN_MOVE_WINDOWS {
        let mut slots = std::mem::take(&mut cx.global_mut::<MenuHost>().a_mut().slots);
        for slot in slots.iter_mut() {
            park(slot);
        }
        cx.global_mut::<MenuHost>().a_mut().slots = slots;
        schedule_idle_shrink(cx);
    } else {
        let old = std::mem::take(&mut cx.global_mut::<MenuHost>().a_mut().slots);
        for slot in old {
            slot.handle
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
    }
}

// ---------------------------------------------------------------------------
// 空闲回收
// ---------------------------------------------------------------------------

/// 关掉菜单 `IDLE_SHRINK` 之后如果还没再弹过，就把池里的窗口全收掉。
///
/// 只在「菜单已经关掉」时动手：键盘导航、看门狗那些都要求窗口还在。
/// 等待期间又弹了一次菜单就什么都不做 —— 那一轮关掉时自己会排下一次。
fn schedule_idle_shrink(cx: &mut App) {
    if cx.global::<MenuHost>().a().slots.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(IDLE_SHRINK).await;
        let _ = cx.update(|app| {
            if app.global::<MenuHost>().live.is_some() {
                return;
            }
            let slots = std::mem::take(&mut app.global_mut::<MenuHost>().slots);
            if slots.is_empty() {
                return;
            }
            let count = slots.len();
            for slot in slots {
                slot.handle
                    .update(app, |_, window, _| window.remove_window())
                    .ok();
            }
            // 窗口没了，句柄也撤了；剩下的驱动页 / 图集缓冲全是冷的，收回去。
            // （实测 73 MB → 几 MB，下一次弹出的代价约 50ms。）
            win32::trim_working_set();
            println!("[popup-menu] 窗口池已回收（{count} 列），内存还给系统");
        });
    })
    .detach();
}

// ---------------------------------------------------------------------------
// 窗口几何（纯函数，有单测）
// ---------------------------------------------------------------------------

/// 计算每一列的 (x, y, height, width)。
///
/// `steps[level]` = (整列完整高度, 相对父列「行区域顶部」的 y 偏移, 卡片宽度,
/// **子菜单从父列左边多少像素处起（父项那一列的右边缘）**,
/// **翻到左边时从父列左边多少像素处起（父项那一列的左边缘）**）。
///
/// 横向：默认贴着父项那一列的右边缘展开（跟系统自带右键菜单一样，鼠标往右
/// 一挪就进去了，盖住右边并排的列也无所谓）；右边确实放不下才整条翻到左边，
/// 翻过去贴的是**父项那一列的左边缘**，不是整张卡片的左边缘。
///
/// 竖向两条规则：
///
/// 1. **首行先对齐父项那一行**（顶边 = 父行顶边 - 行区留白）。
/// 2. **下方放不下就整张往上挪**，挪到刚好贴住屏幕底 —— 也就是「往上长」。
///    整张一律不缩，只有比整个屏幕还高时才截到屏幕高、内部滚动。
///
/// 以前试过「顶边死钉在父项那一行、下方剩多少就切成多高、剩下的滚动」，
/// 结果是父项在屏幕中上部时，一列长菜单被切成半截还带滚动条；用户要的是
/// Windows 自带右键菜单那种手感：宁可顶边离开父项，也要整张摊开。
fn column_targets(
    origin: (f32, f32),
    screen: (f32, f32, f32, f32),
    steps: &[(f32, f32, f32, f32, f32)],
) -> Vec<(f32, f32, f32, f32)> {
    let (screen_left, screen_top, screen_w, screen_h) = screen;
    let screen_right = screen_left + screen_w;
    let screen_bottom = screen_top + screen_h - layout::SCREEN_MARGIN;
    let min_height = layout::min_column_height(0);

    let mut targets = Vec::with_capacity(steps.len());
    let (mut prev_x, mut prev_y) = origin;
    // 上一级「子菜单该从哪儿起」：右边界和左边界各一份，都由 `sync` 按
    // 「父项落在多列卡片里的哪一段」算好递进来
    let mut prev_right = steps.first().map(|step| step.3).unwrap_or(0.0);
    let mut prev_left = steps.first().map(|step| step.4).unwrap_or(0.0);
    // 一旦某级翻到左边，后面各级都继续往左，避免来回横跳
    let mut going_left = false;
    // 屏幕可用的整块高度：子菜单比它还高才需要滚动
    let screen_avail = screen_bottom - screen_top;

    for (level, &(full_height, offset, width, child_right, child_left)) in steps.iter().enumerate()
    {
        if level == 0 {
            // 第一列贴着光标；太高就往上顶，把屏幕高度用满（剩下的滚动）
            let x = prev_x.min(screen_right - width).max(screen_left);
            let height = layout::clamp_column_height(0, full_height, screen_avail);
            let mut y = prev_y;
            if y + height > screen_bottom {
                y = screen_bottom - height;
            }
            y = y.min(screen_bottom - min_height).max(screen_top);
            targets.push((x, y, height, width));
            prev_x = x;
            prev_y = y;
            prev_right = child_right;
            prev_left = child_left;
            continue;
        }

        // 横向：先试右边（贴父项那一列的右边缘）；右边放不下就翻到左边，
        // 贴父项那一列的**左边缘**（不是整张卡片的左边缘）
        if !going_left && prev_x + prev_right + width > screen_right {
            going_left = true;
        }
        let mut x = if going_left {
            prev_x + prev_left - width
        } else {
            prev_x + prev_right
        };
        // 翻到左边还是放不下（子菜单比父项左边那点空间还宽）：贴屏幕左边，
        // 至少保证整列都在屏幕里
        x = x.min(screen_right - width).max(screen_left);

        // 父项那一行的顶边（屏幕坐标）—— 子菜单要「对齐」的就是它
        let anchor_y = prev_y + offset;
        // 首行对齐：卡片顶边 = 父行顶边 - 行区上方的留白
        let aligned_top = anchor_y - layout::row_top(level);

        // 高度：**整张一律不缩**（只有比整个屏幕还高才截到屏幕高，剩下的滚动）。
        //
        // 位置：原版 RunAny 的手感 ——
        //   · 光标在上面、下方还有地方：**子菜单第一项跟父项那一行齐平**（往下长）；
        //   · 光标贴着屏幕下面、下方放不下：**子菜单最后一项跟父项那一行齐平**
        //     （往上长）。视线不用离开父项，也不用去够屏幕底部。
        // 两种对齐都以「父项那一行」为基准，所以翻上翻下的时候菜单不会跳来跳去。
        let height = full_height.min(screen_avail);
        let mut y = aligned_top;
        if y + height > screen_bottom {
            // 往上长：让**最后一行**压在父项那一行上 ——
            // 卡片底边 = 父项行底 + 行区下方留白，倒推卡片顶边。
            y = anchor_y + layout::row_height() + layout::row_bottom_edge(level) - height;
        }
        // 上边也不能顶出屏幕（父项很靠下、子菜单又比屏幕高时）
        y = y.max(screen_top);

        targets.push((x, y, height, width));
        prev_x = x;
        prev_y = y;
        prev_right = child_right;
        prev_left = child_left;
    }
    targets
}

// ---------------------------------------------------------------------------
// 同步窗口
// ---------------------------------------------------------------------------

/// 把菜单状态拍成 `column_targets` 要的那串 `steps`。
///
/// 每列五元组：完整高度、**父项那一行相对父卡片顶边的 y 偏移**、卡片宽度、
/// 子菜单往右展开时的起点 x、翻到左边时的起点 x。
///
/// 这里最容易错的是第二项：算父行位置必须用**父项所在那一层**的条目。
/// 以前拿的是子菜单自己的条目 `entries`，多列卡片里父项在第 2 段时，
/// 索引落到子菜单里一个毫不相干的行上 —— 子菜单整张往下挪「索引×行高」，
/// 用户看到的就是「右列的子菜单跑到屏幕下半截去了」。
fn column_steps(
    snapshot: &MenuState,
    measure: &dyn Fn(&str, f32) -> f32,
) -> Vec<(f32, f32, f32, f32, f32)> {
    (0..snapshot.columns())
        .map(|level| {
            let entries = snapshot.entries(level);
            // 至少要有「一行」那么高：搜索词一条都没命中时行数是 0，
            // 不兜这一下卡片会缩成只有搜索框那么一条缝，
            // 连「没有匹配的项」那句提示都塞不进去。
            let full = layout::column_height(level, entries).max(layout::min_column_height(level));
            let offset = if level == 0 {
                0.0
            } else {
                let parent = snapshot.entries(level - 1);
                let index = snapshot.path.get(level - 1).copied().unwrap_or(0);
                layout::row_top(level - 1) + layout::row_offset(parent, index)
                    - snapshot.scroll_of(level - 1)
            };
            // 多列符切出来的列并排在同一张卡片里，每段各按自己的内容算宽
            let widths = layout::column_widths_with(entries, measure);
            // 快捷栏在左侧 / 右侧时占掉一条竖带：窗口要宽这么多
            let width = layout::column_span(&widths) + layout::tab_side_w(level);
            // 子菜单就贴在**父项自己那一列**的右边缘展开 —— 跟 Windows 自带的
            // 右键菜单一样：名字旁边一格就是子菜单，鼠标往右一挪就进去了。
            //
            // 多列卡片里，父项在第 2 段、子菜单就从第 2 段右边出来，会盖住
            // 第 3 段。以前贴的是整张卡片的右边缘：看着不盖东西，但子菜单
            // 和名字之间隔着一整列不相干的内容，眼睛要跨过去才找得到。
            //
            // 想「不盖住右边几列」可以在设置里选「贴卡片」，那时从头到尾
            // 都贴整张卡片的右边缘（= `width`）。
            let hugs = settings::read(|settings| settings.submenu_anchor).hugs_name();
            let (child_right, child_left) = match snapshot.path.get(level) {
                Some(&idx) if hugs => (
                    layout::item_column_right_edge(entries, idx, &widths),
                    layout::item_column_left_edge(entries, idx, &widths),
                ),
                // 贴卡片：往右就从整张卡片右边出来，往左也从整张卡片左边出来
                _ => (width, 0.0),
            };
            (full, offset, width, child_right, child_left)
        })
        .collect()
}

pub fn sync(cx: &mut App) {
    sync_with(cx, true);
}

/// `steal_focus` = 藏/显了一列之后要不要顺手把前台抢回菜单。
///
/// 打开菜单那一刻**不要**（`open_with` 自己马上就会 activate + set_foreground），
/// 否则会白付一次 `SetForegroundWindow`：调用方不是前台进程时，系统会把这次调用
/// 拖到两百毫秒上下才返回 —— 一秒都没到，但「按下去就该立刻出来」的手感全毁在这儿。
fn sync_with(cx: &mut App, steal_focus: bool) {
    let Some((state, origin, screen, scale)) = cx.try_global::<MenuHost>().and_then(|host| {
        host.live
            .as_ref()
            .map(|live| (host.state.clone(), live.origin, live.screen, live.scale))
    }) else {
        return;
    };

    // **跨屏 DPI 校正**：摆到副屏（200%）后，已显示的那一列会报出真实 2.0。
    // 继续按 open 时的 1.0 算 targets，位置和尺寸都会差一倍（白底、错位）。
    // 以窗口报的真实比例为准重算一遍（递归最多一次：比例已经改过了）。
    {
        let hwnds: Vec<isize> = cx
            .try_global::<MenuHost>()
            .map(|host| {
                host.menus
                    .iter()
                    .flat_map(|menu| menu.slots.iter())
                    .filter(|slot| slot.on_screen)
                    .filter_map(|slot| slot.hwnd)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(real) = hwnds
            .iter()
            .find_map(|hwnd| win32::scale_factor_of_hwnd(*hwnd))
        {
            if (real - scale).abs() > 0.05 && real > 0.1 {
                crate::runlog::note(&format!("[sync] 跨屏 DPI {scale} -> {real}，重算这一轮"));
                cx.update_global(|host: &mut MenuHost, _app: &mut App| {
                    if let Some(live) = host.live.as_mut() {
                        live.scale = real;
                    }
                });
                sync_with(cx, steal_focus);
                return;
            }
        }
    }

    let t_sync = std::time::Instant::now();
    // 这一轮要画的菜单树是哪一版（尺寸没变、内容变了也要重画）
    let revision = state.read(cx).revision;
    // 每列：完整高度 + 相对父列行区域顶部的偏移 + 卡片宽度 + 子菜单的起止 x
    let steps = {
        let snapshot = state.read(cx);
        // 自动列宽要按真实字体量文字，量不准就会截字/留白过多
        let family = crate::theme::font_family();
        let system: &gpui::TextSystem = cx.text_system();
        column_steps(&snapshot, &|text, size| {
            layout::measure_text(system, &family, size, text)
        })
    };

    let targets = column_targets(
        (f32::from(origin.x), f32::from(origin.y)),
        (
            f32::from(screen.origin.x),
            f32::from(screen.origin.y),
            f32::from(screen.size.width),
            f32::from(screen.size.height),
        ),
        &steps,
    );

    if timing_enabled() {
        println!("[timing]     steps {}ms", t_sync.elapsed().as_millis());
        println!(
            "[timing]     origin=({}, {}) screen=({}, {}, {}, {}) scale={scale} steps={steps:?} targets={targets:?}",
            f32::from(origin.x),
            f32::from(origin.y),
            f32::from(screen.origin.x),
            f32::from(screen.origin.y),
            f32::from(screen.size.width),
            f32::from(screen.size.height)
        );
    }
    // 键盘翻页要用「当前列的可视高度」
    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        if let Some(live) = host.live.as_mut() {
            live.heights = targets.iter().map(|&(_, _, height, _)| height).collect();
        }
    });

    if CAN_MOVE_WINDOWS {
        // 槽位不够就补建（正常情况下一列一列现建，16ms 量级）
        //
        // **建的时候就把目标位置/尺寸给它**：以前先建在 (0,0) 再搬过去，中间有一帧
        // 窗口是「GPUI 自己那套初始 bounds」——x 还是 -8（FRAME_INSET），GPUI 判定
        // 出屏了，直接换成「屏幕居中 1440×753」显示出来。用户看到的就是展开子菜单
        // 那一瞬闪一下大白块（也是「卡」的一部分）。
        let mut created_any = false;
        let search = cx.global::<MenuHost>().a().search.clone();
        while cx.global::<MenuHost>().a().slots.len() < targets.len() {
            let level = cx.global::<MenuHost>().a().slots.len();
            let before = level;
            let at = targets.get(level).copied();
            let menu_index = cx.global::<MenuHost>().active;
            create_slot(cx, state.clone(), search.clone(), menu_index, level, scale, at);
            if cx.global::<MenuHost>().a().slots.len() == before {
                break; // 建失败，别死循环
            }
            // 新窗口一出来，前台可能被系统抖一下 —— 和「收/开一列」一样要放过失焦
            created_any = true;
        }

        let mut slots = std::mem::take(&mut cx.global_mut::<MenuHost>().a_mut().slots);
        let opened = targets.len().min(slots.len());
        if timing_enabled() {
            println!("[timing]     取 slots {}ms", t_sync.elapsed().as_millis());
        }

        // 将要被藏起来的那几列里，如果有一列正拿着前台，必须在**藏之前**把前台交给
        // 还开着的最上面那一列。顺序反了就来不及：`SW_HIDE` 一执行，Windows 立刻
        // 自己挑下一个前台（多半是别的程序），这时本进程已经没资格再
        // `SetForegroundWindow`，菜单就会被 watchdog 当成「用户点走了」收掉。
        let foreground = win32::foreground_window();
        if foreground != 0
            && slots
                .iter()
                .skip(opened)
                .any(|slot| slot.on_screen && slot.hwnd == Some(foreground))
        {
            let next = slots[..opened]
                .iter()
                .rev()
                .find(|slot| slot.on_screen)
                .and_then(|slot| slot.hwnd);
            // 不抢焦点模式：新露一列也不许抢前台
            if let Some(next) = next {
                if !settings::read(|settings| settings.menu_no_focus) {
                    win32::set_foreground(next);
                }
            }
        }

        let mut churn = created_any;
        // 这一轮有没有动过尺寸：动了才需要延后读回真实尺寸对账
        let mut resized_any = false;
        let t_place = std::time::Instant::now();
        for (level, slot) in slots.iter_mut().enumerate() {
            match targets.get(level) {
                Some(&(x, y, height, width)) => {
                    if !slot.on_screen {
                        churn = true;
                    }
                    if place(cx, slot, level, x, y, width, height, scale, revision) {
                        resized_any = true;
                    }
                }
                None => {
                    if slot.on_screen {
                        churn = true;
                    }
                    park(slot);
                }
            }
        }
        if timing_enabled() {
            println!("[timing]     place×{opened} 花了 {}ms", t_place.elapsed().as_millis());
        }
        // 层级：按列顺序各抬一次。屏幕不够宽时几列会被夹到同一个 x，
        // 不抬的话后显示的那一列可能压在前一列下面（看着就是「子菜单没出来」）。
        // 抬到置顶层，顺带保证菜单压在用户当前那个程序上面。
        // **只在需要的时候抬**（新列建出来 / 尺寸变化）。以前每一轮 sync 都按顺序
        // 把每一列 raise 一遍，父子列的相对层级每轮重排一次 —— 子菜单压住父列
        // 的那一块就一直在闪。
        let t_raise = std::time::Instant::now();
        // 编辑模式：菜单不置顶（故意让别的窗口能盖住它）。这时如果只是菜单内容/列宽
        // 变了（比如正在「编辑菜单项」窗口里改名称，每打一个字列宽都可能变），把各列
        // 用 `raise_window_soft` 抬到普通窗口最上面，就会把用户正在打字的编辑窗口
        // 盖住、甚至像「菜单被激活」一样抢走视线（空格 / 退格改字时必现）。
        // 只有菜单自己当前就在前台（用户正在菜单里操作）时，才需要重排各列层级。
        let edit_menu_active = crate::menu_edit::active();
        let menu_is_foreground = !edit_menu_active
            || slots
                .iter()
                .any(|slot| slot.on_screen && slot.hwnd == Some(win32::foreground_window()));
        if (churn || resized_any) && menu_is_foreground {
        for slot in slots.iter().filter(|slot| slot.on_screen) {
            if let Some(hwnd) = slot.hwnd {
                let t_one = std::time::Instant::now();
                // **始终置顶**：降到普通层会被别的置顶窗口直接盖掉（用户实测
                // 「菜单直接消失」）。输入法候选窗靠 `raise_ime_windows()` 压上来，
                // 不靠我们让位。
                // 编辑模式：菜单本来就不置顶，这里也只能抬到普通窗口最上面
                // （用 HWND_TOPMOST 会把「取消置顶」又顶回去）。
                if crate::menu_edit::active() {
                    win32::raise_window_soft(hwnd);
                } else {
                    win32::raise_window(hwnd);
                }
                if timing_enabled() {
                    println!("[timing]     raise 一列 {}ms", t_one.elapsed().as_millis());
                }
            }
        }
        }
        if timing_enabled() {
            println!("[timing]     raise 共 {}ms", t_raise.elapsed().as_millis());
        }
        cx.global_mut::<MenuHost>().a_mut().slots = slots;

        if timing_enabled() {
            println!("[timing]     sync 总计 {}ms", t_sync.elapsed().as_millis());
        }

        if timing_enabled() {
            let handles: Vec<String> = cx
                .global::<MenuHost>()
                .slots
                .iter()
                .enumerate()
                .map(|(level, slot)| {
                    format!(
                        "#{level} hwnd={:?} on={} at=({}, {}) {}x{}",
                        slot.hwnd, slot.on_screen, slot.x, slot.y, slot.width, slot.height
                    )
                })
                .collect();
            println!("[timing]     slots: {}", handles.join(" | "));
        }

        if churn {
            // **只在真正打开菜单时设宽限，展开/收起子菜单不设**。
            //
            // 展开二级菜单（或收起来）都会走到 churn。以前这里每次都刷新 grace，
            // 而 watchdog 在 grace 的 200ms 内是「把点击计数直接同步成当前值、
            // 这一拍跳过」—— 等于用户在展开子菜单后 200ms 内点外面，那一下
            // 点击被**永久吞掉**（计数已同步，之后也不会再补判）→ 菜单不关。
            // 这就是「展开二级菜单后点空白处还是有概率不关闭」的主因。
            if steal_focus {
                // 收起一列时前台可能已经掉出去了，趁还开着的时候拉回来。
                keep_focus_inside(cx);
            }
        }

        // ---- 尺寸对账 ----
        //
        // `window.resize()` 只是往 executor 里排了个 `SetWindowPos`，不是立即生效：
        // 这一轮刚排下去时读回来的客户区还是旧值，偶尔还会被别的 `SetWindowPos`
        // 顶掉。所以延后一点点读真实客户区，还对不上就再 sync 一次（最多几次），
        // 保证窗口一定收敛到算出来的高度。
        //
        // 少了这一步，「显示全部菜单」把内容从几行换成几十行时，窗口可能停在
        // 原来那个高度：内容超出视口 → 多出一条滚动条 + 底部「还有更多」的箭头，
        // 而且因为 `slot.height` 已经记成新值，后面的 sync 全都不会再补尺寸。
        if resized_any {
            let retry = cx.update_global(|host: &mut MenuHost, _app: &mut App| {
                if host.sync_retry < 4 {
                    host.sync_retry += 1;
                    true
                } else {
                    false
                }
            });
            if retry {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                    let _ = cx.update(|app| sync_with(app, false));
                })
                .detach();
            }
        } else {
            cx.update_global(|host: &mut MenuHost, _app: &mut App| host.sync_retry = 0);
        }
    } else {
        // 非 Windows：没有移动窗口的能力，只能每次重建
        let old = std::mem::take(&mut cx.global_mut::<MenuHost>().a_mut().slots);
        for slot in old {
            slot.handle
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
        let search = cx.global::<MenuHost>().a().search.clone();
        let mut slots = Vec::new();
        for (level, &(x, y, height, width)) in targets.iter().enumerate() {
            let menu_index = cx.global::<MenuHost>().active;
            if create_slot(cx, state.clone(), search.clone(), menu_index, level, scale, Some((x, y, width, height))).is_some() {
                if let Some(slot) = cx.global_mut::<MenuHost>().a_mut().slots.pop() {
                    slots.push(slot);
                }
            }
        }
        cx.global_mut::<MenuHost>().a_mut().slots = slots;
    }
}

/// 把一列摆到 `(x, y)`、高 `height`。
///
/// **顺序是有讲究的：显示 → 改尺寸 → 最后搬位置。**
///
/// 以前是「改尺寸 → 搬位置 → 显示」，结果第一列老是回到屏幕左上角、高度也不对：
/// GPUI 的 `window_bounds` 不是创建时就落到系统窗口上的，而是**第一次显示的那一帧**
/// 才应用（实测创建后窗口其实是默认的 1440x759）。所以：
///
/// - 改尺寸要排在显示**之后** —— 排在前面会被「应用初始 bounds」这一步盖掉，
///   表现就是「菜单窗口在自己该在的位置上，但只有半截高、下半截是空白」；
/// - 搬位置要排在**最后** —— GPUI 应用尺寸时会用它自己记的窗口原点重新
///   `SetWindowPos`，我们先前设的位置会被顺手拽回初始原点（(0,0) 那一套）。
fn place(
    cx: &mut App,
    slot: &mut Slot,
    level: usize,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    scale: f32,
    revision: u64,
) -> bool {
    // 先把「不抢焦点」按到这一列上：必须在 ShowWindow 之前生效，
    // 否则新露脸的子菜单窗口照样会抢一次前台（用户的焦点就丢了）
    // 编辑模式第 0 列要在任务栏出现、点了能激活，不能挂 NOACTIVATE
    if settings::read(|settings| settings.menu_no_focus)
        && !(crate::menu_edit::active() && level == 0)
    {
        if let Some(hwnd) = slot.hwnd {
            win32::set_no_activate(hwnd, true);
        }
    }
    // 「搜索框正在输入」/「编辑模式」：菜单退出置顶层（但有前台窗口的身份，仍压着别的程序），
    // 输入法候选窗在置顶层，就能盖在菜单上了；编辑模式还允许别的窗口盖在菜单上，
    // 方便切到别的程序后用任务栏按钮再叫回来。
    // **只有第一次显示（或刚从 IME 状态回来）才动置顶属性**。
    //
    // 以前每一轮 sync 对每一列都调 `set_topmost(on)`：`HWND_TOPMOST` 会把窗口
    // 移到置顶层最前面，于是「子菜单盖住父列」的相对顺序每帧翻一次 ——
    // 用户看到的就是「子菜单底下压着菜单的那一块一直在闪」。
    if let Some(hwnd) = slot.hwnd {
        if crate::menu_edit::active() {
            if !slot.topmost_off || !slot.on_screen {
                let _ = win32::set_topmost(hwnd, "off");
                slot.topmost_off = true;
            }
        } else if search_ime_active() {
            let _ = win32::set_topmost(hwnd, "off");
            slot.topmost_off = true;
            win32::bring_to_front(hwnd);
        } else if !slot.on_screen || slot.topmost_off {
            let _ = win32::set_topmost(hwnd, "on");
            slot.topmost_off = false;
        }
    }
    // 列宽（多列时是一整张卡片的总宽）、列高都可能被设置改，两者都要跟着 resize。
    //
    // **判定依据是系统里的真实客户区，不是自己记的 `slot.height`。**
    // GPUI 的 `window.resize()` 只是往 executor 排了个 `SetWindowPos`（异步），
    // 窗口刚显示、正被搬位置、或一轮里连着改几次时都可能没落到窗口上；
    // 而 `slot.height` 在请求的一瞬间就被改成新值，之后每一轮 sync 都以为
    // 「尺寸已经对了」不再补 —— 结果就是菜单卡在旧高度：内容超出，多出一条
    // 滚动条和底部「还有更多」的向下箭头。点「显示全部菜单」长不大也是这个。
    // **让 GPUI 自己的 scale_factor 也跟到窗口的真实 DPI。**
    //
    // 窗口池里的窗口是在主屏**藏着建**出来的（GPUI 的 scale_factor 记的是建窗那块屏的
    // 比例）。搬到副屏时如果系统没给隐藏窗口补发 WM_DPICHANGED，GPUI 就一直按旧比例
    // 算 `window.resize()`：客户区物理尺寸 ≠ 目标逻辑尺寸 × 真实比例 →
    //   - `resized` 恒为 true，每一轮 sync 都重设尺寸；
    //   - 重设尺寸的 SetWindowPos 会把那一列抬起，展开子菜单后父列被抬到子菜单上面，
    //     鼠标一移进子菜单的覆盖区就落到父列右列上，子菜单被「抢走」收起；
    //   - 内容按旧比例排，可视高度和算出来的卡片高度对不上，明明没超屏也冒出滚动条。
    // 这里进入 place 先把两边对齐（隐藏和已显示都覆盖）。
    let mut geom_scale = scale;
    let real_dpi = slot.hwnd.and_then(win32::scale_factor_of_hwnd);
    let mut dpi_synced = false;
    if let Some(real) = real_dpi {
        if real > 0.1 {
            let changed = slot
                .handle
                .update(cx, |_, window, _| {
                    if (window.scale_factor() - real).abs() > 0.01 {
                        window.sync_scale_factor(real);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if changed {
                dpi_synced = true;
                geom_scale = real;
                crate::runlog::note(&format!(
                    "[place] 同步 GPUI 缩放 -> {real}（真实 DPI；原锚点 {scale}）"
                ));
            }
        }
    }
    let resized = dpi_synced
        || match slot.hwnd.and_then(win32::client_size) {
            Some((client_w, client_h)) => {
                let client_w = client_w as f32 / geom_scale;
                let client_h = client_h as f32 / geom_scale;
                // 容差放宽到 2px：多列菜单里各列高度是按行数算出来的浮点数，
                // 差 1px 就 resize 会让窗口每帧重排一次（用户看到的「子菜单闪动」）
                (client_w - width).abs() > 1.5 || (client_h - height).abs() > 2.0
            }
            // 还读不到（窗口没建好）：退回自己记的值，聊胜于无
            None => (slot.height - height).abs() > 0.5 || (slot.width - width).abs() > 0.5,
        };
    // 尺寸没变也要重画的情况：菜单树换了一版（「显示全部菜单」/ 搜索筛过 / 重建）
    let stale = slot.revision != revision;
    let debug_layout = std::env::var_os("GPUI_MENU_DEBUG_LAYOUT").is_some();
    if debug_layout {
        let client = slot.hwnd.and_then(win32::client_size);
        let viewport = slot
            .handle
            .update(cx, |_, window, _| {
                let size = window.viewport_size();
                (f32::from(size.width), f32::from(size.height))
            })
            .ok();
        let hidden = !slot.on_screen;
        eprintln!(
            "[layout] want={width:.0}x{height:.0} client={client:?} viewport={viewport:?} resized={resized} stale={stale} hidden={hidden}",
        );
    }
    let moved = (slot.x - x).abs() > 0.5 || (slot.y - y).abs() > 0.5;
    let was_hidden = !slot.on_screen;
    if was_hidden || resized || stale || moved {
        crate::runlog::note(&format!(
            "[place] level? hidden={was_hidden} resized={resized} stale={stale} moved={moved} rev={revision}"
        ));
    }
    if let Some(hwnd) = slot.hwnd {
        // 1) 从隐藏里出来这一路，**先把几何同步落到位、再显示**：
        //
        //    GPUI 建窗走 `CreateWindowExW` + `CW_USEDEFAULT`，我们给的 bounds 并不会
        //    立刻落到系统窗口上 —— 真实窗口一开始是「整块屏幕居中」（实测 1440×753）。
        //    以前是「显示 → 排队 resize → 搬位置」，中间那一两帧就是一块盖满屏幕的
        //    白板：鼠标扫过子菜单时「闪一下」就是它，也是「卡」的一半。
        //
        //    现在的顺序是：alpha=0 → 原地改尺寸/搬位置 → 显示 → 刷一帧 → 恢复 alpha。
        //    任何还没画好的帧都是全透明的，用户看到的第一个像素就是正确尺寸的菜单。
        // **只有还藏着的窗口才能用同步 `SetWindowPos` 改尺寸。**
        //
        // 已经显示出来的窗口走这条路会踩到 GPUI 的一个坑：系统那边尺寸变了，
        // 但它自己记的 `viewport` 还停在旧值（实测客户区 373×623、viewport 仍是
        // 348×521），于是整列按**旧高度**排版 —— 卡片在旧高度那里被切一刀，
        // 切面以下那一截永远不画，露出来的就是壁纸。也就是用户看到的
        // 「子菜单展开后显示不全、下面一大块空白」。
        //
        // 可见窗口一律交给 `window.resize()`：它排进 executor 之后由 GPUI 自己
        // `SetWindowPos`，WM_SIZE 走的是它认得的那条路，viewport 会跟着改。
        if was_hidden {
            // **先搬到目标位置，再按那里的真实 DPI 定尺寸。**
            //
            // 窗口建在我们自己的（隐藏）位置时，DPI 是建窗那一屏的；跨屏（比如
            // 悬浮按钮拖到 200% 的副屏再右键）必须等窗口真正挪过去，`GetDpiForWindow`
            // 才会给到 2.0。以前是「先 fit 尺寸、再 move」：GPUI 按 1.0 记下逻辑
            // bounds，窗口挪到副屏后系统 DPI 变 2.0，GPUI 又按 2.0 把窗口放大一倍 ——
            // 内容和窗口对不上，就是用户截图里那块白底。
            win32::set_window_opacity(hwnd, 0.0);
            win32::move_window(
                hwnd,
                win32::px_to_physical(x - FRAME_INSET, scale),
                win32::px_to_physical(y, scale),
            );
            // 挪过去之后的**真实** DPI（跨屏时会和 open 时算的不一样，以它为准）
            let real = win32::scale_factor_of_hwnd(hwnd).unwrap_or(scale);
            if (real - scale).abs() > 0.05 {
                crate::runlog::note(&format!(
                    "[place] 跨屏 DPI {scale} -> {real}，按新比例重摆 {width}x{height}"
                ));
                win32::move_window(
                    hwnd,
                    win32::px_to_physical(x - FRAME_INSET, real),
                    win32::px_to_physical(y, real),
                );
                geom_scale = real;
            }
            // 搬完到新屏后 GPUI 的缩放可能还是旧屏的（隐藏窗口收不到 WM_DPICHANGED）：
            // 再对一次，确保下面 `window.resize` 按真实比例算物理尺寸
            if real > 0.1 {
                let wrong = slot
                    .handle
                    .update(cx, |_, window, _| {
                        if (window.scale_factor() - real).abs() > 0.01 {
                            window.sync_scale_factor(real);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if wrong {
                    geom_scale = real;
                    crate::runlog::note(&format!(
                        "[place] 搬屏后同步 GPUI 缩放 -> {real}（锚点 {scale}）"
                    ));
                }
            }
            win32::fit_client_size(hwnd, width, height, real);
            // 让 GPUI 自己的 viewport 也跟着对上，**必须在显示之前**：
            // 窗口刚建出来时 viewport 还是「整块屏幕」，直接显示第一帧就按那块
            // 尺寸排版，画到框外面的那段被裁掉就是「菜单显示不全」。
            slot.handle
                .update(cx, |_, window, _| {
                    window.resize_no_activate(size(px(width), px(height)));
                })
                .ok();
            // 不抢焦点地显示出来（此时 alpha 还是 0）
            win32::show_window(hwnd);
        }
        // 2) 尺寸改了 / 刚从隐藏状态出来：内容可能是旧的那一版（GPUI 的 resize 是
        //    「改窗口 + 等下一帧重新布局」，这时候如果不主动刷一帧，用户看到的就是
        //    「窗口变大了但里面的菜单还是原来那么短」）。这里同步刷一帧，让新尺寸
        //    和新内容一次到位。顺便清掉上一轮遗留的「拖滚动条」状态。
        //
        //    窗口尺寸本身已经在第 1 步用同步 `SetWindowPos` 落好了；这里的
        //    `window.resize()` 是让 GPUI 自己的布局状态跟上（它按自己记的 bounds 排版）。
        // 区域裁剪：只保留「这一列真正可见的那块」。
        //
        // 内容比可视高度长时，窗口矩形下方会拖出一截被别的列盖住、但照旧吃点击
        // 的区域 —— 用户点"看着是空白"的地方，实际点在某一列的隐藏部分上，
        // 菜单因此不关（用户报的「点空白有时不消失」）。
        if let Some(hwnd) = slot.hwnd {
            win32::clip_region_size(hwnd, width, height, crate::layout::radius(), geom_scale);
        }
        if resized || was_hidden {
            slot.handle
                .update(cx, |_, window, _| {
                    window.resize_no_activate(size(px(width), px(height)))
                })
                .ok();
            slot.height = height;
            slot.width = width;
        }
        if was_hidden || resized || stale {
            slot.revision = revision;
            let t_refresh = std::time::Instant::now();
            slot.handle
                .update(cx, |view, window, cx| {
                    if let Ok(entity) = view.downcast::<ColumnView>() {
                        // **不能在这里同步再 update 同一个 ColumnView**：外层
                        // `slot.handle.update` 已经把这扇窗的根视图（就是
                        // ColumnView）的 update 锁住了，再进 `entity.update`
                        // 直接 panic（"cannot update ... while it is already
                        // being updated"），panic=abort 整个进程闪退
                        // （群友副屏呼出菜单 / 托盘右键的崩溃就是这个；
                        // 主因是 scale_factor_of_hwnd 报错比例导致 resized 恒真，
                        // 每轮 sync 都走到这里）。延后到本轮 update 结束再做。
                        cx.defer(move |cx| {
                            let _ = entity.update(cx, |view, cx| {
                                view.cancel_drag();
                                cx.notify();
                            });
                        });
                    }
                    window.refresh();
                })
                .ok();
            if timing_enabled() {
                println!(
                    "[timing]     refresh(hidden={was_hidden} resized={resized}) {}ms",
                    t_refresh.elapsed().as_millis()
                );
            }
            // 隔一帧再画一次（「闪现旧帧」的收尾，见 `settle_frame`）：
            // 窗口刚改过尺寸 / 刚显示出来时，DWM 会先把**上一帧按新尺寸拉伸**着顶着，
            // 要等下一帧合成上来才换掉。只画一次的话，用户看到的就是
            // 「列表被切掉一截、下面一片空白」，而且不动鼠标就一直是那样。
            // 顺带在这一帧之后才把 alpha 恢复成正常值（隐藏→显示的路径），
            // 保证用户看见的第一个像素就是干净的成品。
            settle_frame(cx, slot.handle, hwnd, was_hidden, width, height, geom_scale);
        }
        // 搬位置**永远放最后**，而且跟「这一轮改没改尺寸」无关：
        //
        // GPUI 改尺寸时用它自己记的原点重新 `SetWindowPos`，先搬会被拽回去；
        // 但反过来「改了尺寸就跳过搬位置」更糟 —— 从「工具」挪到「窗口」时子菜单
        // 高度变了、位置也该往下走 24px，结果 y 一直停在上一个父项那一行：
        // 用户看到的「子菜单跟父项没对齐、跑到上面去了」就是这个。
        // （`window.resize()` 带的是 `SWP_NOMOVE`，所以搬完不会被它推翻。）
        if moved && !was_hidden {
            win32::move_window(
                hwnd,
                win32::px_to_physical(x - FRAME_INSET, geom_scale),
                win32::px_to_physical(y, geom_scale),
            );
        }
    }
    if timing_enabled() {
        println!(
            "[timing]     place @({x}, {y}) {}x{height} moved={moved} hidden={was_hidden} resized={resized} rect={:?}",
            width,
            slot.hwnd.and_then(win32::window_rect)
        );
    }
    // 不抢焦点模式下，每一列**刚显示**时都要补一次 NOACTIVATE：
    // 窗口池里的窗口是新建/复用的，只在打开菜单那一刻设过，
    // 展开子菜单时新露出来的那列还是会抢前台（用户报的就是这个）
    // 编辑模式第 0 列要出现在任务栏、可被激活，例外
    if settings::read(|settings| settings.menu_no_focus)
        && !(crate::menu_edit::active() && level == 0)
    {
        if let Some(hwnd) = slot.hwnd {
            win32::set_no_activate(hwnd, true);
        }
    }
    // 圆角裁剪区域是按**当时的客户区大小**算的：这里刚 resize 过，
    // 不补一次就会用上一轮的小区域去裁 —— 右侧/底部被切掉一块，或者
    // 圆角只剩两个（用户报的「偶尔右侧没显示完整 / 没有圆角」）。
    //
    // **只在刚改过尺寸 / 刚从隐藏出来时补**：悬停换行这种每轮都来的 sync 里
    // 几何没变，还每轮 SetWindowRgn(NULL)+DwmSetWindowAttribute 会把高亮刷新拖慢
    // （快速移动鼠标时高亮「跟不上、卡卡的」）。
    if let Some(hwnd) = slot.hwnd {
        if resized || was_hidden {
            win32::set_rounded_corners(hwnd, geom_scale);
            // Win11：圆角交给 DWM 后它会顺带描出 1px 可见边框（就是用户截图里
            // 「菜单周围多一圈半透明外框」），这里和悬浮按钮 / 右键小窗一样关掉
            let _ = win32::set_window_border(hwnd, None, 0);
        }
    }
    // 子菜单刚露脸会顶到最前，把右键小窗盖住（它俩都是 TOPMOST，谁后抬谁在上）。
    // 这里把右键小窗重新抬一次，保持「右键菜单永远在最上层」。
    crate::quick_menu::raise_if_open();
    // 编辑模式的任务栏窗口：只给第 0 列开（切到别的窗口后能从任务栏点回来）
    if let Some(hwnd) = slot.hwnd {
        let want_taskbar = crate::menu_edit::active() && level == 0;
        if want_taskbar != slot.edit_chrome {
            if want_taskbar {
                win32::set_edit_taskbar(
                    hwnd,
                    true,
                    crate::i18n::t("菜单编辑模式 - RunAny_RS"),
                    false,
                );
                let _ = win32::set_window_border(hwnd, None, 0);
            } else {
                let no_activate = settings::read(|settings| settings.menu_no_focus);
                win32::set_edit_taskbar(hwnd, false, "", no_activate);
                let _ = win32::set_window_border(hwnd, None, 0);
            }
            slot.edit_chrome = want_taskbar;
        }
    }
    slot.x = x;
    slot.y = y;
    slot.on_screen = true;
    // 这一轮动过尺寸（或刚从隐藏里出来，GPUI 会先套用它自己记的初始 bounds）：
    // 调用方要延后读回真实尺寸对账，不对就再 sync 一次。
    resized || was_hidden
}

/// 改完尺寸/刚显示出来后，隔几帧再画，顺便把「还没真正露脸」的窗口点亮。
///
/// 要补帧的理由有两条（都是实测撞出来的）：
///
/// 1. 窗口是 `WS_EX_LAYERED`（不透明度那一套），DWM 合成时用的是「上一次抓到的
///    位图」。改尺寸的那一瞬间它手里只有上一帧，于是会先把那张旧图按新尺寸拉伸着
///    顶着 —— 看到的就是「菜单被切掉一截、下面一片空白」。
/// 2. 可见窗口改尺寸走的是 `window.resize()`（异步 `SetWindowPos`），它落地之前
///    画出来的那一帧还是旧尺寸的排版；而尺寸变化本身又未必再触发一次重画。
///
/// 所以 ~16ms 补一帧（顺便兜底校尺寸），~48ms 再补一帧（等异步 resize 落地后的
/// 排版）。`was_hidden` 的窗口在 16ms 那帧之后才恢复 alpha：点亮之后到新位图合成
/// 上来之间，露出来的可能正是那张拉伸的旧帧。
fn settle_frame(
    cx: &mut App,
    handle: AnyWindowHandle,
    hwnd: isize,
    was_hidden: bool,
    width: f32,
    height: f32,
    scale: f32,
) {
    let draw = move |cx: &mut gpui::AsyncApp, resize: bool| {
        let _ = cx.update(|app| {
            let _ = handle.update(app, |_, window, _| {
                if resize {
                    // 可见窗口只能让 GPUI 自己去改：同步 `SetWindowPos` 会让它的
                    // viewport 停在旧值，内容按旧高度排版（见 `place` 里的说明）。
                    window.resize_no_activate(size(px(width), px(height)));
                }
                window.refresh();
            });
        });
    };
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
        let mismatch = win32::client_size(hwnd).is_some_and(|(client_w, client_h)| {
            (client_w as f32 / scale - width).abs() > 0.5
                || (client_h as f32 / scale - height).abs() > 1.0
        });
        draw(cx, mismatch);
        if was_hidden {
            win32::set_window_opacity(hwnd, layout::menu_opacity());
        }
        // 第二帧：等异步 resize 落地，让内容按新高度重新排一次。
        // 不再固定等 32ms：每 4ms 看一眼实际客户区尺寸，对上了立刻补帧
        // （通常几毫秒就到位），最多等 48ms 兜底。
        for _ in 0..12 {
            cx.background_executor()
                .timer(Duration::from_millis(4))
                .await;
            let matched = win32::client_size(hwnd).is_some_and(|(client_w, client_h)| {
                (client_w as f32 / scale - width).abs() <= 0.5
                    && (client_h as f32 / scale - height).abs() <= 1.0
            });
            if matched {
                break;
            }
        }
        draw(cx, false);
    })
    .detach();
}

fn park(slot: &mut Slot) {    if !slot.on_screen {
        return;
    }
    if let Some(hwnd) = slot.hwnd {
        win32::hide_window(hwnd);
    }
    slot.on_screen = false;
}

/// 建一个列窗口。`at` 为 None 时建在屏幕内的小位置再立刻隐藏（预热）。
fn create_slot(
    cx: &mut App,
    state: Entity<MenuState>,
    search: Entity<crate::text_input::TextInput>,
    menu_index: usize,
    level: usize,
    scale: f32,
    at: Option<(f32, f32, f32, f32)>,
) -> Option<()> {
    // 注意：不能给"屏幕外"的初始 bounds——GPUI 会把整块窗口判定为无效，
    // 换成显示器默认尺寸（实测 1440×753）并**居中显示出来**。
    // 而 `x - FRAME_INSET` 在 x=0 时正好是负的：所以兜底位置从 FRAME_INSET 起。
    let (x, y, width, height) = at.unwrap_or((
        FRAME_INSET,
        0.0,
        layout::panel_width(),
        INITIAL_HEIGHT,
    ));
    let bounds = Bounds::new(
        point(px(x - FRAME_INSET), px(y)),
        size(px(width), px(height)),
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        window_decorations: Some(WindowDecorations::Client),
        kind: WindowKind::PopUp,
        focus: false,
        // **一律藏起来建**：我们给的 bounds 这时并没有落到系统窗口上（GPUI 用
        // `CW_USEDEFAULT` 建窗，真实窗口是整块屏幕那么大），建出来就显示的话
        // 必然先闪一帧大白板。窗口交给 `place()` 显示 —— 它会先把几何同步落好、
        // 画好第一帧，再把 alpha 恢复成正常值。
        show: false,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };

    // 「创建前后差集」拿到新窗口的 HWND（GPUI 不暴露裸句柄）
    let before = win32::zed_window_handles();
    let handle = cx
        .open_window(options, |_window, cx| {
            cx.new(|cx| ColumnView::new(state, search, menu_index, level, cx))
        })
        .ok()?;
    let hwnd = win32::zed_window_handles()
        .into_iter()
        .find(|candidate| !before.contains(candidate));
    if let Some(hwnd) = hwnd {
        // 窗口一建好就按「不抢焦点」定样式：等它第一次 ShowWindow 之后再设就晚了，
        // 展开子菜单那一下已经把前台抢走（用户报的就是这个）
        if settings::read(|settings| settings.menu_no_focus) {
            win32::set_no_activate(hwnd, true);
        }
        handle
            .update(cx, |view, _window, cx| {
                view.attach_window(hwnd);
                cx.notify();
            })
            .ok();
        win32::set_rounded_corners(hwnd, scale);
        // Win11 的 DWM 会给有圆角的窗口描一圈 1px 可见边框（暗色下看着像多了一圈
        // 半透明外框）：主菜单这条路径以前一直没关，和悬浮按钮 / 右键小窗 / OSD 对齐
        let _ = win32::set_window_border(hwnd, None, 0);
        // GPUI 建窗走 `CW_USEDEFAULT`，我们给的 bounds 这时还没落到窗口上 ——
        // 真实窗口是「整块屏幕」那么大（一张 1424×744 的交换链 + 缓冲 ≈ 8 MB）。
        // 趁它还没显示、还没画过，先收成目标尺寸（预热路径就只剩一个小方块）。
        win32::fit_client_size(hwnd, width, height, scale);
        // 不透明度不在这里管：预热路径下面自己会设，正常路径由 `place()` 负责
        // （显示前 alpha=0 → 画好第一帧 → 再恢复），任何中间帧都不会露给用户。
        if at.is_none() {
            // 预热：**在整个窗口 alpha=0 的情况下**先显示一次、刷一帧，再把窗口藏起来。
            //
            // 为什么非要多这一步：GPUI 的渲染器（管线 + swapchain）是「第一次画」的
            // 时候才真正建起来的，那一下要两三百毫秒。如果一直藏着不画，这笔账就会
            // 记在**第一次弹菜单**上 —— 菜单看着就像卡了一下。
            // 而这条预热路径 alpha 是 0，用户什么都看不见，等于免费把渲染器点着了。
            win32::set_window_opacity(hwnd, 0.0);
            win32::show_window(hwnd);
            handle
                .update(cx, |_, window, _| window.refresh())
                .ok();
            win32::hide_window(hwnd);
            // 藏好之后把不透明度设回去，下次真正显示时就是对的
            win32::set_window_opacity(hwnd, layout::menu_opacity());
        }
    }

    cx.update_global(|host: &mut MenuHost, _app: &mut App| {
        host.slots.push(Slot {
            handle: handle.into(),
            hwnd,
            x,
            y,
            width: at.map(|(_, _, w, _)| w).unwrap_or_else(layout::panel_width),
            height,
            // 建的时候就摆好了（at 有值）→ 它已经在屏幕上，不用再走一遍「显示」
            on_screen: at.is_some(),
            revision: 0,
            topmost_off: false,
            edit_chrome: false,
        });
    });
    Some(())
}

// ---------------------------------------------------------------------------
// 键盘
// ---------------------------------------------------------------------------

/// 一个按键对菜单做了什么。
///
/// 抽成枚举 + 纯函数，方向键的语义（尤其是「在根层按 ← 不能关菜单」）就能靠
/// 单测钉住，不用真的开一堆窗口去点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyOutcome {
    /// 没变化（例如已经在根层还按 ←）
    Idle,
    /// 选中项 / 列数变了，需要重摆窗口
    Changed,
    /// 执行当前项
    Activate,
    /// 收起整个菜单
    Close,
}

fn moved(changed: bool) -> KeyOutcome {
    if changed {
        KeyOutcome::Changed
    } else {
        KeyOutcome::Idle
    }
}

/// 把 `key` 应用到菜单状态上，返回后续该做什么。
///
/// 语义对齐系统菜单：↑↓ 在同列里换行（跳过不可选项、到边界停住并滚动），
/// → 进子菜单，← 退一层，Esc 退一层、已经在根层才关菜单。
/// **← 永远不会关菜单** —— 之前「按两下左方向键菜单就没了」就是这里漏了。
/// 单个数字/字母 = 加速键，直接选到对应的那一项（有子菜单就展开，否则执行）。
fn apply_key(state: &mut MenuState, key: &str, card_height: f32) -> KeyOutcome {
    match key {
        "down" | "arrowdown" => moved(state.move_selection(1, card_height)),
        "up" | "arrowup" => moved(state.move_selection(-1, card_height)),
        // →：先展开子菜单；已经展开了就跨到下一视觉列（多列菜单）
        "right" | "arrowright" => {
            if state.expand() {
                LAST_EXPAND_MS.store(now_ms(), std::sync::atomic::Ordering::Relaxed);
                KeyOutcome::Changed
            } else {
                moved(state.move_column(1))
            }
        }
        // ←：先跨回上一视觉列；已经在最左列才退一层
        "left" | "arrowleft" => {
            if state.move_column(-1) {
                KeyOutcome::Changed
            } else {
                moved(state.collapse())
            }
        }
        "enter" | "return" => KeyOutcome::Activate,
        "escape" | "esc" => {
            if state.collapse() {
                KeyOutcome::Changed
            } else {
                KeyOutcome::Close
            }
        }
        other => {
            // 加速键：唯一命中才直接展开 / 执行；
            // 同一颗键命中多项时只循环高亮，等回车（用户要求）
            match state.select_by_accel(other) {
                crate::state::AccelOutcome::Activate => KeyOutcome::Activate,
                crate::state::AccelOutcome::SelectOnly => KeyOutcome::Changed,
                crate::state::AccelOutcome::None => KeyOutcome::Idle,
            }
        }
    }
}

/// 这次按键是不是发生在菜单自己的列窗口上。
///
/// `intercept_keystrokes` 是 **App 级**的：只要菜单还开着（编辑模式下打开「编辑菜单项」
/// 窗口时菜单也还留着），**任何窗口**的按键都会先走到 `on_key`。不挑窗口的话，在编辑
/// 窗口的输入框里按退格会命中编辑模式的「删除选中菜单项」，按 Ctrl+V 会命中编辑模式的
/// 「粘贴菜单项」（剪贴板里没有菜单项就弹那句提示），F2 / H / Esc 也会串过去。
fn is_menu_column_window(window: &gpui::Window, cx: &App) -> bool {
    let Some(hwnd) = win32::hwnd_of(window) else {
        return false;
    };
    cx.try_global::<MenuHost>()
        .map(|host| {
            host.menus
                .iter()
                .any(|menu| menu.slots.iter().any(|slot| slot.hwnd == Some(hwnd)))
        })
        .unwrap_or(false)
}

fn on_key(event: &KeystrokeEvent, window: &mut gpui::Window, cx: &mut App) {
    // 别的窗口（编辑菜单项、设置、右键小窗…）里的按键不归菜单处理，原样交给那个窗口
    if !is_menu_column_window(window, cx) {
        return;
    }
    let keystroke = &event.keystroke;
    // 菜单里**按了任意键**：先把悬停提示收掉，等鼠标再动才恢复
    // （用户的要求：菜单存在期间按键 → 关提示；鼠标移动 → 恢复）。
    // 放在最前面，Ctrl/Alt 那些被放行的键也算「按过键」。
    crate::tooltip::suppress_on_key(cx);
    // 原地重命名中：所有按键都交给输入框（Enter / Esc 由它外层处理，Ctrl+C/X/V 也是文本框自己的）
    if crate::menu_edit::is_renaming() {
        return;
    }
    let key = keystroke.key.as_str();
    // 编辑模式：Ctrl+C / Ctrl+X / Ctrl+V
    let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
    if ctrl && !keystroke.modifiers.alt && crate::menu_edit::active() {
        match key.to_ascii_lowercase().as_str() {
            "c" => {
                let ids = selected_edit_ids_ordered();
                edit_copy_or_cut(&ids, false, cx);
                return;
            }
            "x" => {
                let ids = selected_edit_ids_ordered();
                edit_copy_or_cut(&ids, true, cx);
                return;
            }
            "v" => {
                let after = crate::menu_edit::selection().last().cloned();
                edit_paste_clipboard(after.as_deref(), cx);
                return;
            }
            _ => {}
        }
    }
    // 编辑模式：按 H 临时显示 / 隐藏「已隐藏项」
    if crate::menu_edit::active()
        && key == "h"
        && !keystroke.modifiers.control
        && !keystroke.modifiers.alt
    {
        toggle_edit_hidden_items(cx);
        return;
    }
    // Ctrl / Alt 组合留给全局热键和系统，别在菜单里吃掉
    if keystroke.modifiers.control || keystroke.modifiers.alt {
        return;
    }
    // F2：不在编辑模式进编辑模式；在编辑模式 = 给选中项原地重命名
    if key == "f2" {
        if crate::menu_edit::active() {
            rename_selected_in_edit(cx);
        } else {
            set_edit_mode(cx, true);
        }
        return;
    }
    if key == "escape" && crate::menu_edit::active() {
        set_edit_mode(cx, false);
        return;
    }

    // 搜索框真的拿到焦点时，字符 / 退格都归它自己（中文输入法也走它），
    // 这边只留下「菜单导航」那几个键 —— 否则同一键会被处理两遍。
    let focused = !crate::menu_edit::active()
        && layout::search_place().enabled()
        && cx
            .try_global::<MenuHost>()
            .map(|host| {
                let handle = host.search.read(cx).focus_handle(cx);
                handle.is_focused(window)
            })
            .unwrap_or(false);
    if focused {
        let input = cx.global::<MenuHost>().a().search.clone();
        // **组字期间一个键都不许我们自己处理**（抄 QcClip 的做法：从窗口的
        // IME 上下文读 `GCS_COMPSTR`）。以前只信 `input.is_composing()`，
        // gpui 那边有时还没收到组字消息，于是字母照样被塞进输入框 ——
        // 表现就是「拼音字母和汉字一起上屏」。
        let composing = input.read(cx).is_composing()
            || crate::win32::hwnd_of(window)
                .map(crate::win32::ime_composition_active)
                .unwrap_or(false);
        if composing {
            return;
        }
        match key {
            // 方向键 / 翻页：菜单导航（选中项移动），搜索框保持焦点
            "up" | "down" | "pageup" | "pagedown" => handle_key(key, cx),
            // 回车：搜索框聚焦时**绝不**执行菜单项。
            //
            // 中文输入法下，回车是用来「确认候选词」的 —— 组字还没上屏时按回车，
            // 如果把菜单项执行了（或把菜单关了），就是用户报的那个 bug。
            // 输入法组字期间（有候选），回车本该由 IME 自己吃掉确认候选；
            // 即便组字已经上屏、marked_range 已经清空，这时的回车也只该「结束搜索」，
            // 不该误伤菜单。所以这里一律不执行，交给输入框 / IME 去消化。
            "enter" | "return" => {
                // 正在组字：让 IME 收下这次回车（什么都不做，事件继续传播给输入框）
                let composing = input.read(cx).is_composing();
                if !composing {
                    // 没在组字：回车 = 确认搜索。把焦点交回菜单本身，
                    // 之后方向键继续导航、再回车才是执行（和没有搜索框时一致）。
                    // 这里先不动选中项，只让「回车」不再误执行。
                }
            }
            // 退格 / 删除：删搜索框里光标前一个字符
            "backspace" | "delete" => {
                input.update(cx, |input, cx| input.delete_backward(cx));
                return;
            }
            "escape" => {
                let some_word = !cx
                    .global::<MenuHost>()
                    .state
                    .read(cx)
                    .query()
                    .trim()
                    .is_empty();
                if some_word {
                    // 有词先清词（菜单不关）：清输入框，它一空 query 也跟着空
                    input.update(cx, |input, cx| input.set_text("", cx));
                } else {
                    handle_key("escape", cx);
                }
            }
            // 其它键：**什么都不做**，交给 TextInput / 输入法走正常路径。
            //
            // 这里以前是「自己把字符塞进输入框」兜底。副作用：输入法组字被取消
            // （比如选了别的候选、按 Esc 取消）时，我们塞进去的英文字母没有人
            // 负责回退，就留在框里了（用户报的「英文不回退」）。
            // gpui-ce 自己会把 WM_CHAR / 组字消息喂给输入框，兜底不再需要。
            _ => {}
        }
        return;
    }
    handle_key(key, cx);
}

/// `on_key` 的实体部分（自检脚本也走这里，保证测的就是真实路径）。
fn handle_key(key: &str, cx: &mut App) {
    let Some((state, heights)) = cx.try_global::<MenuHost>().and_then(|host| {
        host.live
            .as_ref()
            .map(|live| (host.state.clone(), live.heights.clone()))
    }) else {
        return;
    };

    let editing = state.read(cx).edit_mode();
    if editing {
        // 编辑模式：只放行方向键导航（展开子菜单方便往子菜单里拖），
        // 回车 / 加速键都不执行 —— 免得拖布局时误触发了菜单动作。
        match key {
            "escape" | "esc" => {
                set_edit_mode(cx, false);
                return;
            }
            // Delete / Backspace：删掉当前选中的一项或一批（Ctrl+点击多选后一起删）
            "delete" | "backspace" => {
                let ids = crate::menu_edit::selection();
                if !ids.is_empty() {
                    settings::update(cx, |settings| {
                        settings.remove_many(&ids);
                    });
                    refresh_edit_after_change(cx);
                }
                return;
            }
            // H：临时显示 / 隐藏「已隐藏项」
            "h" => {
                toggle_edit_hidden_items(cx);
                return;
            }
            // F2（自检 / 调试通道）：给选中项原地重命名
            "f2" => {
                rename_selected_in_edit(cx);
                return;
            }
            "up" | "down" | "arrowup" | "arrowdown" | "left" | "right" | "arrowleft"
            | "arrowright" | "pageup" | "pagedown" => {}
            _ => return,
        }
    }

    // 搜索框开着的时候，可打印字符先进搜索框（不进加速键那条路）
    if !editing && layout::search_place().enabled() {
        // **输入法正在组字**：字母只是拼音/码表的中间产物，不该自己上屏。
        // 以前这里照样把 a/b/c 塞进查询串，于是「中文 + 字母」一起出现
        // （用户实测）。组字期间把按键全交给输入框 / IME。
        let composing = cx
            .try_global::<MenuHost>()
            .map(|host| host.search.read(cx).is_composing())
            .unwrap_or(false);
        if composing {
            return;
        }
        if let Some(handled) = search_key(&state, key, cx) {
            let _ = handled;
            return;
        }
    }

    let level = state.read(cx).columns().saturating_sub(1);
    // 当前列的可视高度（还没 sync 过就先用一个保守值）
    let card_height = heights
        .get(level)
        .copied()
        .unwrap_or(layout::min_column_height(level));

    let outcome = state.update(cx, |state, cx| {
        let outcome = apply_key(state, key, card_height);
        if outcome == KeyOutcome::Changed {
            cx.notify();
        }
        outcome
    });
    // 键盘动过：列里那些「到点抢高亮 / 展开子菜单」的 hover 定时器要作废
    // （鼠标没动的时候，键盘优先 —— 用户报的「互相抢焦点」）
    if matches!(
        outcome,
        KeyOutcome::Changed | KeyOutcome::Activate | KeyOutcome::Close
    ) {
        bump_key_gen();
    }

    match outcome {
        KeyOutcome::Close => close_active_menu(cx),
        KeyOutcome::Activate => match state.update(cx, |state, _cx| state.activate()) {
            Some((id, label, action)) => finish(id, label, action, cx),
            None => sync(cx),
        },
        // 键盘移动后列高可能变（子菜单展开/收起），sync 会重新摆窗口
        KeyOutcome::Changed => sync(cx),
        KeyOutcome::Idle => {}
    }
}

/// 搜索框吃掉的键：普通字符 / 空格 / 退格 / Esc（先清词）。
///
/// 返回 `Some(())` = 这个键归搜索框了，别再去当加速键；
/// `None` = 不归它（方向键、Enter、菜单没开搜索框时的普通键）。
/// 输入的查询串先攒着，`search_delay_ms` 之后再真的过滤。
///
/// 每敲一个字就整棵树重建一次（`set_query`）会明显顿；这里只留最后一次。
fn apply_query_later(state: &Entity<MenuState>, query: String, cx: &mut App) {
    static EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let epoch = EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let delay = settings::read(|settings| settings.quick_search.search_delay_ms).clamp(30, 2000);
    let state = state.clone();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(delay as u64))
            .await;
        if EPOCH.load(std::sync::atomic::Ordering::SeqCst) != epoch {
            return;
        }
        let _ = cx.update(|app| {
            state.update(app, |state, cx| {
                state.set_query(query);
                cx.notify();
            });
            sync(app);
        });
    })
    .detach();
}

fn search_key(state: &Entity<MenuState>, key: &str, cx: &mut App) -> Option<()> {
    match key {
        "backspace" | "delete" => {
            let mut next = None;
            state.update(cx, |state, _cx| {
                let mut query = state.query().to_string();
                if query.pop().is_some() {
                    next = Some(query);
                }
            });
            if let Some(query) = next {
                apply_query_later(state, query, cx);
            }
            Some(())
        }
        "escape" => {
            // 有词先清词（菜单不关）；没词就让上层去收菜单
            let non_empty = state.read(cx).query().trim().to_string();
            if non_empty.is_empty() {
                return None;
            }
            state.update(cx, |state, cx| {
                state.set_query(String::new());
                cx.notify();
            });
            sync(cx);
            Some(())
        }
        other => {
            let ch = typed_char(other)?;
            let mut next = String::new();
            state.update(cx, |state, _cx| {
                next = state.query().to_string();
                next.push(ch);
            });
            apply_query_later(state, next, cx);
            Some(())
        }
    }
}

/// 一个按键对应的「打出来的那个字符」。
///
/// GPUI 给的是按键名：字母/数字就是它自己，空格是 `space`，
/// 其余（`up` / `enter` / `f5` 这类）都不是能打出来的字符。
fn typed_char(key: &str) -> Option<char> {
    if key == "space" {
        return Some(' ');
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if !ch.is_control() && ch.is_ascii() => Some(ch),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 失焦关闭
// ---------------------------------------------------------------------------

/// 把焦点留在菜单里。
///
/// 场景：用鼠标点进第 2 列、再按 ← 收起 —— 第 2 列的窗口被 `SW_HIDE` 藏起来时，
/// 它正好是前台窗口，Windows 会把前台交给本进程的另一个窗口（或者干脆变成 0，
/// 更糟的是交给别的程序）。后两种都会让 watchdog 觉得「用户跑去点别的窗口了」，
/// 于是整个菜单被收掉 —— 这就是「按两下 ← 菜单自己关了」。
///
/// `sync()` 里已经尽量在藏之前交棒；这里再兜一次底：只要前台不在菜单里，
/// 就把它拉回还开着的最上面那一列。
fn keep_focus_inside(cx: &mut App) {
    // 「不抢焦点」模式：这条函数的存在意义就是把前台拉回菜单，
    // 和用户的需求正好相反 —— 展开子菜单时就这样把前台抢走了。直接不做。
    if settings::read(|settings| settings.menu_no_focus) {
        return;
    }
    let (foreground, ours, top, owner) = {
        let Some(host) = cx.try_global::<MenuHost>() else {
            return;
        };
        let ours: Vec<isize> = host
            .menus
            .iter()
            .flat_map(|menu| menu.slots.iter())
            .filter(|slot| slot.on_screen)
            .filter_map(|slot| slot.hwnd)
            .collect();
        let top = host
            .a()
            .slots
            .iter()
            .rev()
            .find(|slot| slot.on_screen)
            .and_then(|slot| slot.hwnd);
        let top = top.or_else(|| ours.last().copied());
        let foreground = win32::foreground_window();
        // 前台落在哪一张菜单上（多张并存时要跟着它切换"当前菜单"）
        let owner = host.menus.iter().position(|menu| {
            menu.slots
                .iter()
                .any(|slot| slot.on_screen && slot.hwnd == Some(foreground))
        });
        (foreground, ours, top, owner)
    };
    let Some(top) = top else {
        return;
    };
    // 前台就在菜单的某一列上：别去动它；如果它属于**另一张**菜单
    // （用户点了置顶的菜单1），把"当前"切到那一张 —— 以前这里直接 return，
    // 当前还停在菜单2，于是后面所有键盘/搜索/右键都对着菜单2，
    // 用户看到的就是"菜单1 点不动"。
    if ours.contains(&foreground) {
        if let Some(index) = owner {
            if index != cx.global::<MenuHost>().active {
                cx.update_global(|host: &mut MenuHost, _app: &mut App| host.active = index);
            }
        }
        return;
    }
    win32::set_foreground(top);
}

/// 还有开着的菜单吗（异步上下文里用）。
fn still_any_open(cx: &mut gpui::AsyncApp) -> bool {
    cx.update(|app| {
        app.try_global::<MenuHost>()
            .map(|host| host.menus.iter().any(|menu| menu.live.is_some()))
            .unwrap_or(false)
    })
}

/// 还有没置顶的菜单开着吗。
fn any_unpinned_open(cx: &mut App) -> bool {
    cx.try_global::<MenuHost>()
        .map(|host| {
            host.menus
                .iter()
                .any(|menu| menu.live.is_some() && !menu.pinned)
        })
        .unwrap_or(false)
}

/// 当前前台窗口 + 开着的菜单窗口列表 + 上一次窗口扰动的时间 + 是否「保持显示」
/// （异步上下文里用）。
fn focus_snapshot(
    cx: &mut gpui::AsyncApp,
) -> Option<(isize, Vec<isize>, Option<std::time::Instant>, bool)> {
    cx.update(|app| {
        let host = app.try_global::<MenuHost>()?;
        Some((
            win32::foreground_window(),
            host.menus
                .iter()
                .flat_map(|menu| menu.slots.iter())
                .filter(|slot| slot.on_screen)
                .filter_map(|slot| slot.hwnd)
                .collect(),
            host.grace,
            host.pinned,
        ))
    })
}

fn spawn_watchdog(cx: &mut App) {
    if !CLOSE_ON_FOCUS_LOST {
        return;
    }
    // 同一时间只留最新那一条监视（每次 open_with 都会调这里；旧任务不退出的话
    // 会拿着过期的点击基线继续跑，后台越积越多，判定也更乱）。
    let generation = WATCHDOG_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    cx.spawn(async move |cx| {
        // **不在入口「等菜单拿到前台」了。**
        //
        // 以前这里最多等 2 秒：那 2 秒里完全不看点击，等完又把 `clicks` 初值设成
        // 当下 —— 这期间用户点外面，那一下就被当成初值吞掉（用户报的
        // 「点空白有概率不关」的来源之一）。`activated` 改到主循环里持续更新：
        // 菜单窗口某一拍成为过前台就置真。
        let mut activated = false;
        let mut start_fg: Option<isize> = None;
        // 钩子记的「鼠标被按了几下」。低层鼠标钩子比 60ms 轮询可靠：
        // 一下很快的点击（按住不到 60ms）用 `GetAsyncKeyState` 是捞不到的。
        //
        // 初值用**打开菜单那一刻的计数**（`open_tick`），而不是等任务真正跑起来
        // 再读一次当前值：任务从被 spawn 到第一次 poll 之间如果用户已经点了一下，
        // 用当前值当初值就会把这一次点击当成"已经看过"而漏掉。
        let mut clicks = cx.update(|app| {
            app.try_global::<MenuHost>()
                .map(|host| host.open_tick)
                .unwrap_or(0)
        });
        if clicks == 0 {
            clicks = crate::win32::click_tick();
        }
        let mut misses = 0u8;
        // 编辑模式：上一拍的前台窗口。切回菜单（点任务栏按钮）时把非置顶的各列一起抬上来
        let mut edit_fg: isize = 0;
        loop {
            if WATCHDOG_GEN.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return;
            }
            if !still_any_open(cx) {
                // 菜单全关了（点菜单项 / Esc / 点外面）：这条监视该退出了。
                // 以前没有这条，每次呼出菜单都会在后台多留一条循环。
                return;
            }
            // 编辑模式：**点外面 / 失焦都不关菜单**（用户要慢慢拖布局）；
            // 同时盯着设置版本号 —— 编辑窗口保存、别处改了配置时把菜单原地重收一遍。
            if crate::menu_edit::active() {
                let _ = CLOSE_REQUEST.swap(false, std::sync::atomic::Ordering::SeqCst);
                // 从别的窗口点任务栏按钮切回来：菜单各列已不置顶，要一起抬回前台之上
                let fg_now = win32::foreground_window();
                if fg_now != edit_fg {
                    edit_fg = fg_now;
                    if fg_now != 0 {
                        let hwnds: Vec<isize> = cx
                            .update(|app| {
                                app.try_global::<MenuHost>()
                                    .map(|host| {
                                        host.menus
                                            .iter()
                                            .flat_map(|menu| menu.slots.iter())
                                            .filter(|slot| slot.on_screen)
                                            .filter_map(|slot| slot.hwnd)
                                            .collect::<Vec<_>>()
                                    })
                                    .unwrap_or_default()
                            });
                        if hwnds.contains(&fg_now) {
                            for hwnd in hwnds {
                                win32::raise_window_soft(hwnd);
                            }
                        }
                    }
                }
                let stale = cx.update(|app| {
                    let state = app
                        .try_global::<MenuHost>()
                        .and_then(|host| host.live.as_ref().map(|_| host.state.clone()));
                    let Some(state) = state else {
                        return false;
                    };
                    let stale = {
                        let snapshot = state.read(app);
                        snapshot.edit_mode() && snapshot.revision != crate::settings::revision()
                    };
                    if stale {
                        state.update(app, |state, cx| {
                            state.reload_for_edit();
                            cx.notify();
                        });
                    }
                    stale
                });
                if stale {
                    let _ = cx.update(|app| after_edit_layout_change(app));
                }
                clicks = crate::win32::click_tick();
                misses = 0;
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                continue;
            }
            // 每一拍都看一眼「前台在谁身上」：用户点了置顶的菜单1，
            // 「当前菜单」就要跟着换成菜单1（键盘 / 搜索 / 右键都对着它）。
            // 以前这里只判断"是不是在外面"，点了菜单1 也不会切过去，
            // 表现就是菜单1 看着在、却点不动。
            let _ = cx.update(|app| {
                // **光标优先**：鼠标停在哪张菜单上，那就是"当前菜单"。
                // 只有光标不在任何菜单上（移到了别处/别的程序）才退回去看前台。
                // 反过来会让两张菜单抢着改 active（前台停在置顶那张、光标在另一张），
                // 表现就是"移过去也不切换"。
                if !sync_active_to_cursor(app) {
                    focus_menu_of_foreground(app);
                }
            });
            let Some((foreground, ours, _grace, pinned)) = focus_snapshot(cx) else {
                return;
            };
            // 激活判定：菜单窗口成为过前台就记下（不再阻塞等待）
            if !activated && ours.contains(&foreground) {
                activated = true;
            }
            // 记下「开菜单那一刻用户正在用的程序」：失焦判定靠它
            if start_fg.is_none() && foreground != 0 && !ours.contains(&foreground) {
                start_fg = Some(foreground);
            }
            // 右键小窗那边判定「用户点到外面了」时会置这个旗子
            if CLOSE_REQUEST.swap(false, std::sync::atomic::Ordering::SeqCst) {
                if crate::menu_edit::active() {
                    // 编辑模式：右键小窗点外面只收小窗，主菜单留着继续编辑
                    crate::quick_menu::close_raw();
                    clicks = crate::win32::click_tick();
                    misses = 0;
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    continue;
                }
                // 只收没置顶的那几张（置顶的留着）
                let _ = cx.update(|app| close_unpinned(app));
                if !still_any_open(cx) {
                    return;
                }
                clicks = crate::win32::click_tick();
                misses = 0;
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                continue;
            }
            // 置顶的菜单自己不用管"点外面"；但**别的**（没置顶的）菜单照样要收，
            // 所以这里不再整个跳过，只是把「关谁」交给 `close_unpinned`。
            let has_unpinned = cx.update(|app| any_unpinned_open(app));
            if pinned && !has_unpinned {
                clicks = crate::win32::click_tick();
                misses = 0;
                // 置顶菜单会长时间挂着：不用 16ms 全速转，40ms 足够跟手也不烧 CPU
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                continue;
            }

            // 1) 点在菜单外面：最可靠的一条 —— 又按了一下鼠标，而光标不在我们
            //    任何一个窗口上（菜单列、提示卡、设置窗口都算「里面」）。
            //    不依赖前台有没有变，所以「菜单根本没抢到前台」时照样能收。
            let now_clicks = crate::win32::click_tick();
            if now_clicks != clicks {
                // **只忽略打开菜单的那一下点击**（它的计数就是 `open_tick`）。
                //
                // 以前这里是「churn 后 200ms 内整段忽略」：展开/收起子菜单会 churn
                // → 刷新 grace → 这 200ms 里点外面，click 计数直接被同步成当前值，
                // 那一下**永久丢失** → 菜单不关（用户报的
                // 「展开二级菜单后点空白处有概率不关闭」主因）。
                let open_tick = cx.update(|app| {
                    app.try_global::<MenuHost>()
                        .map(|host| host.open_tick)
                        .unwrap_or(0)
                });
                if now_clicks == open_tick {
                    clicks = now_clicks;
                    misses = 0;
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    continue;
                }
                // 只认**菜单自己那几扇窗**：设置页、编辑窗口也是本进程的窗口，
                // 用 `cursor_over_self()` 判断的话，点它们会被当成「点在菜单里」，
                // 菜单就赖着不走了
                let over_menu = {
                    let slots: Vec<isize> = cx.update(|app| all_menu_windows(app));
                    slots.into_iter().any(crate::win32::cursor_over_hwnd)
                };
                let over_quick =
                    crate::quick_menu::is_open() && crate::quick_menu::cursor_over();
                if std::env::var_os("GPUI_MENU_DEBUG_WATCH").is_some() {
                    eprintln!(
                        "[watch] click {now_clicks} open_tick={open_tick} over_menu={over_menu} over_quick={over_quick} frozen={}",
                        crate::popup::is_frozen()
                    );
                }
                if !over_menu && !over_quick {
                    // 点在所有菜单之外：右键小窗先收，主菜单跟着收
                    if crate::quick_menu::is_open() {
                        crate::quick_menu::close_raw();
                    }
                    // 不再有「宽限期内不算」这一说：新点击一律算点外面
                    let _ = cx.update(|app| close_unpinned(app));
                    if !still_any_open(cx) {
                        return;
                    }
                    clicks = crate::win32::click_tick();
                    misses = 0;
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    continue;
                }
            }
            clicks = now_clicks;

            // 2) 失焦：抢到过前台又丢了，或者压根没抢到、但前台已经换了个人
            // `ours` 就是菜单那几扇窗（不含设置/编辑窗口），所以这里不用特判自家窗口
            // 右键小窗（quick_menu）也是「我们的人」：它接管前台的时候
            // 主菜单不该判定成「失焦」把自己关掉 —— 那正是「一右键两个都没了」。
            let quick = crate::quick_menu::hwnd();
            let away = foreground != 0
                && !ours.contains(&foreground)
                && !(quick != 0 && foreground == quick);
            let left = away && (activated || start_fg.is_some_and(|start| start != foreground));
            if left {
                misses += 1;
                if misses >= 2 {
                    // 失焦只收**没置顶**的那些：执行一个程序（cmd / 别的 App）
                    // 必然把前台抢走，置顶的菜单不该因此被关掉（用户报的正是这个）
                    let _ = cx.update(|app| close_unpinned(app));
                    if !still_any_open(cx) {
                        return;
                    }
                    misses = 0;
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    continue;
                }
            } else {
                misses = 0;
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    /// 程序路径**没有空格**时不要加引号：cmd 会把开头那对引号当窗口标题吃掉，
    /// 后面的参数就错位（用户实测 `"C://Windows//System32//cmd.exe" /K ping …` 报「错误的参数」）
    #[test]
    fn popped_menu_context_gets_edit_mode_entry_after_float() {
        let mut entries = crate::settings::item_context_menu("settings");
        assert!(
            entries.iter().all(|entry| entry
                .item()
                .map(|item| !item.id.starts_with("__ctx:editmode:"))
                .unwrap_or(true)),
            "共用的菜单项右键模板里不该自带编辑模式条目"
        );
        super::add_edit_mode_entry(&mut entries, "settings", false);
        let ids: Vec<String> = entries
            .iter()
            .filter_map(|entry| entry.item().map(|item| item.id.to_string()))
            .collect();
        let float_at = ids
            .iter()
            .position(|id| id == "__ctx:float:settings")
            .expect("要有悬浮为桌面按钮");
        let edit_at = ids
            .iter()
            .position(|id| id == "__ctx:editmode:settings")
            .expect("呼出菜单要补上编辑模式条目");
        assert_eq!(edit_at, float_at + 1, "编辑模式紧跟在悬浮为桌面按钮后面");
        let label = entries[edit_at].item().unwrap().label.to_string();
        assert_eq!(label, crate::i18n::t("编辑模式（拖动布局）"));
        // 已经在编辑模式里再右键：显示「退出编辑模式」
        super::add_edit_mode_entry(&mut entries, "settings", true);
        let labels: Vec<String> = entries
            .iter()
            .filter_map(|entry| entry.item().map(|item| item.label.to_string()))
            .collect();
        assert!(labels.iter().any(|label| *label == crate::i18n::t("退出编辑模式")));
    }

    #[test]
    fn no_space_program_stays_unquoted() {
        let exe = r"C://Windows//System32//cmd.exe";
        if !std::path::Path::new(exe).is_file() {
            return; // 不是 Windows / 没有这个文件就跳过
        }
        let fixed = super::quote_program(&format!("{exe} /K ping 1.2.3.4 -t"));
        assert_eq!(fixed, format!("{exe} /K ping 1.2.3.4 -t"));
    }

    /// 从网页复制来的看不见的字符要被清掉，否则命令行认不出参数
    #[test]
    fn invisible_characters_are_cleaned_from_commands() {
        // 零宽空格 + 不间断空格
        let raw = "cmd.exe /K ping 223.198.69.78\u{200b}\u{00a0}-t";
        assert_eq!(
            super::sanitize_cli(raw),
            "cmd.exe /K ping 223.198.69.78 -t"
        );
        // 制表符 / 换行 / 连续空格都并成一个空格
        assert_eq!(super::sanitize_cli("a\tb\nc   d"), "a b c d");
        // 头尾空白去掉
        assert_eq!(super::sanitize_cli("  x  "), "x");
    }

    /// 程序路径带空格、又没写引号时，自动把**程序那一截**引起来。
    #[test]
    fn quote_program_wraps_only_the_program() {
        let dir = std::env::temp_dir().join("runany quote prog");
        let _ = std::fs::create_dir_all(&dir);
        let exe = dir.join("app.exe");
        let _ = std::fs::write(&exe, b"x");
        let command = format!("{} arg.txt", exe.display());
        let fixed = super::quote_program(&command);
        let program = exe.display().to_string();
        assert!(fixed.starts_with('"'), "带空格的程序路径要加引号: {fixed}");
        assert!(fixed.contains(&program), "引号要包住程序本身: {fixed}");
        assert!(fixed.ends_with("arg.txt"), "参数保持原样: {fixed}");
        // 整条就是一个带空格的路径（用户实际遇到的写法）→ 整体加引号
        let only_path = exe.display().to_string();
        let fixed_only = super::quote_program(&only_path);
        assert!(fixed_only.starts_with('"') && fixed_only.ends_with('"'), "{fixed_only}");

        // 本来就没空格：一个字都不改
        assert_eq!(super::quote_program("notepad.exe a.txt"), "notepad.exe a.txt");
    }

    use super::{apply_key, column_steps, column_targets, KeyOutcome};
    use crate::layout::{self, SCREEN_MARGIN};
    use crate::menu::{item, sep, MenuEntry, MenuItem};
    use crate::state::MenuState;

    const SCREEN: (f32, f32, f32, f32) = (0.0, 0.0, 1920.0, 1040.0);
    /// 测试里给的「列可视高度」，够高所以不会触发滚动
    const CARD: f32 = 400.0;

    /// 三列：高度 212 / 143 / 164，子列相对父列行区顶部的偏移都是 106。
    /// 最后两个字段是「子菜单从父列左边多少像素处起」：往右时是父项那一列的
    /// 右边缘，翻到左边时是它那一列的左边缘。单列时 = 这一列的宽度 / 0。
    fn steps() -> Vec<(f32, f32, f32, f32, f32)> {
        let w = layout::panel_width();
        vec![
            (212.0, 0.0, w, w, 0.0),
            (143.0, 106.0, w, w, 0.0),
            (164.0, 106.0, w, w, 0.0),
        ]
    }

    #[test]
    fn normal_cascade_goes_right() {
        let t = column_targets((100.0, 100.0), SCREEN, &steps());
        assert_eq!(t.len(), 3);
        assert_eq!((t[0].0, t[0].1, t[0].2), (100.0, 100.0, 212.0));
        // 子菜单的第一行和父项那一行齐平：卡片顶边 = 父行顶边 - 行区上方的留白
        let aligned = |anchor: f32, level: usize| anchor - layout::row_top(level);
        assert_eq!(
            (t[1].0, t[1].1, t[1].2),
            (100.0 + layout::panel_width(), aligned(206.0, 1), 143.0)
        );
        assert_eq!(
            (t[2].0, t[2].1, t[2].2),
            (
                100.0 + 2.0 * layout::panel_width(),
                aligned(aligned(206.0, 1) + 106.0, 2),
                164.0
            )
        );
        // 第一行确实落在父项那一行上（差一像素以内）
        let parent_row_top = 100.0 + 106.0;
        assert!((t[1].1 + layout::row_top(1) - parent_row_top).abs() < 0.5);
    }

    /// 多列菜单：子菜单从**父项那一列**的右边缘出来（跟系统右键菜单一样，贴着名字），
    /// 盖住右边并排的列也无所谓。
    #[test]
    fn a_submenu_opens_right_beside_the_item() {
        let w = layout::panel_width();
        let span = w * 2.0 + layout::COLUMN_GAP; // 两列并排的卡片
        // 父项在第 1 段（多列卡片里的左边那一列）：子菜单从第 1 段右边起
        let steps = vec![(300.0, 0.0, span, w, 0.0), (200.0, 40.0, w, w, 0.0)];
        let t = column_targets((100.0, 100.0), SCREEN, &steps);
        assert_eq!(t[1].0, 100.0 + w);
        assert!(t[1].0 < t[0].0 + t[0].2, "子菜单要贴在名字旁边，不跨过整张卡片");
    }

    /// 翻到左边时贴的是**父项那一列的左边缘**：父项在卡片第 2 段时，子菜单
    /// 的右边就在第 2 段的左边，不是跑到整张卡片外面去。
    #[test]
    fn flipping_left_hugs_the_items_own_column() {
        let w = 200.0;
        let gap = layout::COLUMN_GAP;
        let span = w * 3.0 + gap * 2.0;
        // 父项落在第 3 段：右边缘 = 2*(w+gap)+w，左边缘 = 2*(w+gap)
        let steps = vec![
            (300.0, 0.0, span, 2.0 * (w + gap) + w, 2.0 * (w + gap)),
            (200.0, 40.0, w, w, 0.0),
        ];
        // 贴着屏幕右边开，右边肯定放不下 → 翻左
        let t = column_targets((1920.0 - span - 40.0, 100.0), SCREEN, &steps);
        assert_eq!(t[1].0 + w, t[0].0 + 2.0 * (w + gap));
        assert!(t[1].0 + w < t[0].0 + span, "翻左也在卡片里面，不能贴整张卡片的左边");
    }

    #[test]
    fn near_right_edge_flips_left() {
        let origin_x = 1900.0f32.min(1920.0 - layout::panel_width());
        let t = column_targets((origin_x, 100.0), SCREEN, &steps());
        assert_eq!(t[0].0, 1920.0 - layout::panel_width());
        assert_eq!(t[1].0, 1920.0 - 2.0 * layout::panel_width());
        assert_eq!(t[2].0, 1920.0 - 3.0 * layout::panel_width());
        for (x, _, _, _) in &t {
            assert!(*x >= 0.0 && *x + layout::panel_width() <= 1920.0);
        }
    }

    #[test]
    fn tall_column_fills_screen_then_scrolls() {
        // 一列 1000 条：优先把屏幕高度用满，从屏幕顶部开始，剩下的靠滚动
        let w = layout::panel_width();
        let t = column_targets((100.0, 600.0), SCREEN, &[(30000.0, 0.0, w, w, 0.0)]);
        let (_, y, h, _) = t[0];
        assert_eq!(y, 0.0);
        assert_eq!(h, 1040.0 - SCREEN_MARGIN);
    }

    #[test]
    fn short_column_stays_at_cursor() {
        // 内容比屏幕矮：就贴着光标，不上移也不用滚动
        let w = layout::panel_width();
        let t = column_targets((100.0, 600.0), SCREEN, &[(212.0, 0.0, w, w, 0.0)]);
        assert_eq!((t[0].1, t[0].2), (600.0, 212.0));
    }

    /// 首行和父项那一行齐平（能对齐就对齐）。
    #[test]
    fn a_submenu_starts_level_with_its_row() {
        let w = layout::panel_width();
        let anchor = 300.0; // 父项那一行的顶边
        let steps = vec![(400.0, 0.0, w, w, 0.0), (200.0, anchor - 100.0, w, w, 0.0)];
        let t = column_targets((100.0, 100.0), SCREEN, &steps);
        let (_, y, h, _) = t[1];
        assert!((y + layout::row_top(1) - anchor).abs() < 0.5, "顶边对齐父项那一行");
        assert_eq!(h, 200.0);
    }

    /// 下方放不下就**整张往上挪**（往上长）：最后一行跟父项那一行齐平，
    /// 高度一个像素都不缩。这是原版 RunAny 的手感。
    #[test]
    fn a_long_submenu_grows_up_wards_instead_of_scrolling() {
        let w = layout::panel_width();
        let steps = vec![(400.0, 0.0, w, w, 0.0), (400.0, 700.0, w, w, 0.0)];
        let t = column_targets((100.0, 100.0), SCREEN, &steps);
        let (_, y, h, _) = t[1];
        assert_eq!(h, 400.0, "整张 400 都得留着，不能切成半截");
        // 首行对齐的话，底边 800+400 会超到屏幕外 —— 所以应该往上长
        assert!(y < 100.0 + 700.0 - layout::row_top(1), "不是首行对齐");
        // 父项那一行的底边 = 100（卡片顶）+ 700（偏移）+ 一行
        let row_bottom = 100.0 + 700.0 + layout::row_height();
        let card_bottom = y + h - layout::row_bottom_edge(1);
        assert!(
            (card_bottom - row_bottom).abs() < 0.5,
            "最后一行要跟父项齐平：底边 {card_bottom} vs 父项底边 {row_bottom}"
        );
        assert!(y > 0.0, "是往上挪，不是贴顶铺满");
    }

    /// 比屏幕还高：这才允许截到屏幕高、内部滚动，并且贴顶铺满。
    #[test]
    fn only_a_submenu_taller_than_the_screen_scrolls() {
        let w = layout::panel_width();
        let steps = vec![(400.0, 0.0, w, w, 0.0), (5000.0, 300.0, w, w, 0.0)];
        let t = column_targets((100.0, 100.0), SCREEN, &steps);
        let (_, y, h, _) = t[1];
        assert_eq!(y, 0.0);
        assert_eq!(h, 1040.0 - SCREEN_MARGIN);
    }

    /// 父项贴着屏幕底：整张还是 300，往上长到「最后一行跟父项齐平」，
    /// 而不是硬贴屏幕底（那样最后一项会跑到父项下面去）。
    #[test]
    fn a_submenu_at_the_bottom_slides_up_whole() {
        let w = layout::panel_width();
        let steps = vec![(400.0, 0.0, w, w, 0.0), (300.0, 900.0, w, w, 0.0)];
        let t = column_targets((100.0, 100.0), SCREEN, &steps);
        let (_, y, h, _) = t[1];
        assert_eq!(h, 300.0);
        let row_bottom = 100.0 + 900.0 + layout::row_height();
        let card_bottom = y + h - layout::row_bottom_edge(1);
        assert!(
            (card_bottom - row_bottom).abs() < 0.5,
            "最后一行跟父项齐平：{card_bottom} vs {row_bottom}"
        );
        assert!(y + h <= 1040.0, "整张还是得在屏幕里");
    }

    /// 右列（多列卡片里的第 2 段）的子菜单，必须对齐**父项自己那一行**。
    ///
    /// 以前这里拿子菜单的条目去数父项的索引：父项在根列表里是第 6 项、
    /// 子菜单只有 2 项时，偏移就成了「6 行」，子菜单整张往下掉一大截
    /// （用户报的「双列菜单右列子菜单展开位置还是不对」）。
    #[test]
    fn a_submenu_of_the_second_column_starts_at_its_own_row() {
        let menu = vec![
            item("a", "A"),
            item("b", "B"),
            item("c", "C"),
            MenuEntry::column_break(),
            item("d", "D"),
            MenuEntry::Item(
                MenuItem::new("e", "E").submenu(vec![item("e1", "E1"), item("e2", "E2")]),
            ),
        ];
        let mut state = MenuState::new(menu);
        // 选中第 2 段第 2 项（根列表索引 5），展开它的子菜单
        state.path = vec![5, 0];
        state.scroll = vec![0.0, 0.0];
        let steps = column_steps(&state, &layout::estimate_width);
        assert_eq!(steps.len(), 2);
        // 父项那一行相对父卡片顶边 = 行区顶部 + 1 行（它上面只有 D）
        let want = layout::row_top(0) + layout::row_height();
        assert!(
            (steps[1].1 - want).abs() < 0.5,
            "offset 要按父项那一行算：{} vs {want}",
            steps[1].1
        );
        // 摆成窗口坐标后，子菜单第一行正好压在父项那一行上
        let targets = column_targets((100.0, 100.0), SCREEN, &steps);
        let parent_row_y = 100.0 + want;
        assert!((targets[1].1 + layout::row_top(1) - parent_row_y).abs() < 0.5);
    }

    // -- 键盘语义 ---------------------------------------------------------

    /// 新建 / 最近打开(有子菜单) / ─── / 退出
    fn tree() -> Vec<MenuEntry> {
        vec![
            item("new", "新建文件"),
            MenuEntry::Item(
                MenuItem::new("recent", "最近打开")
                    .submenu(vec![item("a", "打开 A"), item("b", "打开 B")]),
            ),
            sep(),
            item("quit", "退出"),
        ]
    }

    fn state() -> MenuState {
        MenuState::new(tree())
    }

    #[test]
    fn left_at_root_never_closes_the_menu() {
        let mut state = state();
        assert_eq!(apply_key(&mut state, "left", CARD), KeyOutcome::Idle);
        assert_eq!(apply_key(&mut state, "left", CARD), KeyOutcome::Idle);
        assert_eq!(apply_key(&mut state, "arrowleft", CARD), KeyOutcome::Idle);
        assert_eq!(state.columns(), 1);
    }

    #[test]
    fn right_then_left_twice_only_leaves_the_submenu() {
        // 用户报的那个：→ 进子菜单，再按两下 ← 菜单整个关掉
        let mut state = state();
        assert_eq!(apply_key(&mut state, "down", CARD), KeyOutcome::Changed);
        assert_eq!(apply_key(&mut state, "right", CARD), KeyOutcome::Changed);
        assert_eq!(state.columns(), 2);
        assert_eq!(apply_key(&mut state, "left", CARD), KeyOutcome::Changed);
        assert_eq!(state.columns(), 1);
        // 第二下、第三下都停在根层，不能关
        assert_eq!(apply_key(&mut state, "left", CARD), KeyOutcome::Idle);
        assert_eq!(apply_key(&mut state, "left", CARD), KeyOutcome::Idle);
        assert_eq!(state.columns(), 1);
    }

    #[test]
    fn escape_goes_up_one_level_then_closes() {
        let mut state = state();
        apply_key(&mut state, "down", CARD);
        apply_key(&mut state, "right", CARD);
        assert_eq!(apply_key(&mut state, "escape", CARD), KeyOutcome::Changed);
        assert_eq!(state.columns(), 1);
        assert_eq!(apply_key(&mut state, "escape", CARD), KeyOutcome::Close);
    }

    #[test]
    fn arrows_skip_separators_and_wrap_at_the_edges() {
        let mut state = state();
        // 新建文件 → 最近打开
        assert_eq!(apply_key(&mut state, "down", CARD), KeyOutcome::Changed);
        assert_eq!(state.path[0], 1);
        // 最近打开 →（跳过分隔线）退出
        assert_eq!(apply_key(&mut state, "down", CARD), KeyOutcome::Changed);
        assert_eq!(state.path[0], 3);
        // ★ 用户要求：末项再按 ↓ 回到第一项（首尾绕回，不是停住）
        assert_eq!(apply_key(&mut state, "down", CARD), KeyOutcome::Changed);
        assert_eq!(state.path[0], 0);
        // 第一项按 ↑ 也绕到最后一个可选项
        assert_eq!(apply_key(&mut state, "up", CARD), KeyOutcome::Changed);
        assert_eq!(state.path[0], 3);
    }

    #[test]
    fn right_without_children_is_a_no_op() {
        let mut state = state();
        // 「新建文件」没有子菜单：按 → 什么都不该发生（更不能关菜单）
        assert_eq!(apply_key(&mut state, "right", CARD), KeyOutcome::Idle);
        assert_eq!(state.columns(), 1);
    }

    #[test]
    fn enter_on_a_parent_expands_instead_of_closing() {
        let mut state = state();
        apply_key(&mut state, "down", CARD);
        assert_eq!(apply_key(&mut state, "enter", CARD), KeyOutcome::Activate);
        // activate() 对父项是「展开」，返回 None，菜单留在原地
        assert!(state.activate().is_none());
        assert_eq!(state.columns(), 2);
    }

    /// 带加速键的菜单：N=新建 Q=退出 R=最近打开（有子菜单）
    fn accel_tree() -> Vec<MenuEntry> {
        vec![
            MenuEntry::Item(MenuItem::new("new", "新建文件").accel("N")),
            MenuEntry::Item(MenuItem::new("recent", "最近打开").accel("R").submenu(vec![
                MenuEntry::Item(MenuItem::new("a", "打开 A").accel("A")),
                MenuEntry::Item(MenuItem::new("b", "打开 B")),
            ])),
            MenuEntry::Item(MenuItem::new("quit", "退出").accel("Q")),
        ]
    }

    #[test]
    fn accelerator_selects_and_fires_the_item() {
        let mut state = MenuState::new(accel_tree());
        // 小写也认，选中之后是 Activate（叶子 = 执行）
        assert_eq!(apply_key(&mut state, "q", CARD), KeyOutcome::Activate);
        assert_eq!(state.path, vec![2]);
        let fired = state.activate().expect("叶子项应该返回动作");
        assert_eq!(fired.0.as_ref(), "quit");
    }

    #[test]
    fn accelerator_on_a_parent_expands_the_submenu() {
        let mut state = MenuState::new(accel_tree());
        assert_eq!(apply_key(&mut state, "r", CARD), KeyOutcome::Activate);
        // activate() 对父项只是展开
        assert!(state.activate().is_none());
        assert_eq!(state.columns(), 2);
        // 展开之后，子项的加速键也能用
        assert_eq!(apply_key(&mut state, "a", CARD), KeyOutcome::Activate);
        assert_eq!(state.path, vec![1, 0]);
    }

    #[test]
    fn unknown_accelerator_changes_nothing() {
        let mut state = MenuState::new(accel_tree());
        for key in ["z", "1", "space", "f5"] {
            assert_eq!(apply_key(&mut state, key, CARD), KeyOutcome::Idle);
        }
        assert_eq!(state.path, vec![0]);
    }
}

#[cfg(test)]
mod url_tests {
    use super::url_for_shell;

    /// 选中内容带空格时不能把 URL 拆成两条参数。
    #[test]
    fn spaces_in_url_become_percent20() {
        assert_eq!(
            url_for_shell("https://search.douban.com/movie/subject_search?search_text=Disney in"),
            "https://search.douban.com/movie/subject_search?search_text=Disney%20in"
        );
        assert_eq!(url_for_shell("\"https://a.b/c d\""), "https://a.b/c%20d");
        assert_eq!(url_for_shell("https://a.b/c\n"), "https://a.b/c");
    }
}
