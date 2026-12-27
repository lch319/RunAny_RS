//! 一列 = 一个无边框窗口的根视图。
//!
//! 列高由 `popup.rs` 按屏幕「工作区」高度夹过，所以这一列可能装不下所有条目：
//!
//! - 滚动偏移存在 `MenuState.scroll[level]`（键盘、滚轮、滚动条、箭头共用一份）；
//! - 只渲染「当前可见区间」的行（虚拟化），上千条也只画十几行；
//! - 右侧滚动条可以**拖动**（热区 12px，视觉 4px），点滑轨也能跳；
//! - 顶部/底部还有隐藏条目时出现三角箭头，**点一下滚一页**。

use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    Focusable,
    div, px, rgba, svg, AnyElement, ClickEvent, Context, ElementId, Entity, ExternalPaths,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, ScrollDelta,
    ScrollWheelEvent, Subscription, Task, Window,
};

use crate::layout;
use crate::menu::{MenuEntry, MenuItem};
use crate::menu_edit::{DropHint, DropKind};
use crate::popup;
use crate::state::MenuState;
use crate::theme;

/// 拖动滚动条时的抓取状态。
struct Drag {
    /// 按下时指针落在滑块内的偏移（像素）
    grab: f32,
    /// 滑轨可移动长度 = viewport - 滑块高
    track: f32,
    /// 这一列最多能滚多少像素
    max_scroll: f32,
}

pub struct ColumnView {
    state: Entity<MenuState>,
    /// 这张菜单自己的搜索框（多张菜单并存时各搜各的）
    search: gpui::Entity<crate::text_input::TextInput>,
    /// 这一列属于**哪张菜单**（多张并存时，鼠标一进来就要把"当前菜单"切过去，
    /// 否则快捷栏按钮 / 键盘都会作用到另一张上）
    menu_index: usize,
    level: usize,
    /// 窗口句柄：尺寸变化时要重建圆角裁剪区域
    hwnd: Option<isize>,
    applied_size: Option<(u32, u32, u32)>,
    /// 正在拖滚动条（拖动期间禁用行悬停，免得顺手把子菜单展开）
    drag: Option<Drag>,
    /// 跨列悬停的延迟切换（存着才不会在计时途中被丢掉）
    hover_task: Option<Task<()>>,
    /// 指针在**空白处**待命的代号：一旦有某一行真的被悬停，就 +1 作废上一次
    blank_gen: u64,
    /// 这一次左键是「修饰键 + 点菜单项」（已经执行了右键菜单里的某条），
    /// 随后的普通 click 要作废，否则会把菜单项本身也执行一遍
    ctx_shortcut_fired: bool,
    /// 「停在空白处就收起深层」的待办
    blank_task: Option<Task<()>>,
    /// 指针此刻停在哪一行（None = 在留白 / 不在这一列上）
    hovered_row: Option<usize>,
    /// 最后一次收到鼠标移动的时刻：跨列切换要等指针「停下来」才算数
    /// 等待生效的那一行 + 指针「进入这一行」的时刻。
    ///
    /// 计时口径是**在这一行上停了多久**，不是「鼠标多久没动」——后者手一抖、
    /// 或指针在行内挪几像素就被重置，指针明明停在行上、子菜单却永远不出来。
    pending: Option<(usize, std::time::Instant)>,
    /// 最后一次真正处理过的鼠标屏幕坐标。
    ///
    /// GPUI 在重绘 / 布局之后会**重发** mouse_move（坐标没变），以前每一发都会
    /// 重新排一个 120ms 的 hover 定时器 —— 键盘刚选好的行被鼠标抢回去、
    /// 刚展开的子菜单被收起再展开（用户看到的「抢焦点」和「子菜单闪动」）。
    last_cursor: Option<(i32, i32)>,
    /// 状态变了要重绘，订阅必须存住
    _obs: Subscription,
    /// 编辑模式：按下待拖（行号、起点、项 id）/ 这次拖动是否真开始（源头窗口）/
    /// 松手后的那次 click 要不要吞掉（否则会顺带展开/收起一次）
    edit_press: Option<(usize, gpui::Point<gpui::Pixels>, String)>,
    edit_origin: bool,
    edit_swallow_click: bool,
    /// 编辑模式 «✕ 取消» 的二次确认：第一次点 ✕ 的时刻，限时内再点一次才真取消
    cancel_armed_at: Option<std::time::Instant>,
    /// 编辑模式：正在原地重命名的那一行
    rename: Option<InlineRename>,
    /// 编辑模式：鼠标停在编辑标题栏上（标题被截断时显示完整内容的悬停提示）
    title_hovered: bool,
    /// 编辑模式：拖入文件后等着选「运行程序」填完整路径还是裸文件名
    pending_drop: Option<PendingExternalDrop>,
}

/// 拖进编辑菜单、还没决定「运行程序」填什么的一批外部路径 + 当时的落点。
struct PendingExternalDrop {
    paths: Vec<std::path::PathBuf>,
    hint: Option<crate::menu_edit::DropHint>,
}

/// 编辑模式点 ✕ 后，隔多久内再点一次才算确认取消
const CANCEL_CONFIRM_WINDOW: Duration = Duration::from_secs(6);

/// 「按住键点击」单独设置判定一次的结果。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CustomClick {
    /// 这一项没单独设置（跟随全局）
    NotCustom,
    /// 命中了单独设置的组合键，已执行对应功能项
    Hit,
    /// 单独设置了，但按住的键没命中
    Miss,
}

/// 编辑模式下某一行的「原地重命名」状态。
struct InlineRename {
    id: String,
    original: String,
    input: gpui::Entity<crate::text_input::TextInput>,
    /// 失焦自动提交（点去别的地方 / 切窗口）：留着订阅才生效
    _blur: Subscription,
}

impl ColumnView {
    pub fn new(
        state: Entity<MenuState>,
        search: gpui::Entity<crate::text_input::TextInput>,
        menu_index: usize,
        level: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        let _obs = cx.observe(&state, |_this, _state, cx| cx.notify());
        Self {
            menu_index,
            search,
            state,
            level,
            hwnd: None,
            applied_size: None,
            drag: None,
            hover_task: None,
            blank_gen: 0,
            last_cursor: None,
            ctx_shortcut_fired: false,
            blank_task: None,
            hovered_row: None,
            pending: None,
            edit_press: None,
            edit_origin: false,
            edit_swallow_click: false,
            cancel_armed_at: None,
            rename: None,
            title_hovered: false,
            pending_drop: None,
            _obs,
        }
    }

    /// 窗口创建后才知道 HWND，回调里补上
    pub fn attach_window(&mut self, hwnd: isize) {
        self.hwnd = Some(hwnd);
        self.applied_size = None;
    }

    /// 菜单重新显示时调用：丢掉上一轮遗留的拖动状态。
    pub fn cancel_drag(&mut self) {
        self.drag = None;
        self.hover_task = None;
        self.pending = None;
    }

    /// 这一列当前的 (可视高度, 内容高度, 滚动上限)。
    fn metrics(&self, card_height: f32, cx: &Context<Self>) -> (f32, f32, f32) {
        let viewport = layout::row_viewport(self.level, card_height);
        let snapshot = self.state.read(cx);
        // 多列并排时内容高度取最高的那一列（滚动条也按它算）
        let content = layout::content_height(snapshot.entries(self.level));
        (viewport, content, (content - viewport).max(0.0))
    }

    /// 多列菜单里，鼠标从这一列挪到另一列时，一路上每行都会触发悬停 ——
    /// 如果照旧「一碰就切」，子菜单刚打开就会被路过的行抢走。
    ///
    /// 判据是「**指针在这一行上停了多久**」（见 `pending`），不是「鼠标停了多久」：
    /// 只要指针还在同一行里，手抖、挪几像素都不重新计时；换到另一行才重新开始。
    /// 指针在卡片上移动（行与行之间的留白、列表下方的空白都算）。
    ///
    /// 多列菜单里子菜单展开后会盖住右边一列：光标停在空白处如果不收，
    /// 右边那几项就永远点不到（用户报的就是这个）。这里排个 260ms 的待办，
    /// 期间只要真有某一行被悬停（`blank_gen` 变了）就作废 —— 正常在行上移动
    /// 不会误收。
    fn blank_move(&mut self, cx: &mut Context<Self>) {
        if self.drag.is_some()
            || crate::menu_edit::dragging()
            || self.state.read(cx).edit_mode()
        {
            return;
        }
        // 键盘优先期间（菜单里刚按过键、鼠标还没真动）：不许排「停在留白就收起」。
        // 关掉/切换子菜单时父列会收到 mouse_move，这里就排了个 260ms 的收起，
        // 到点把刚用方向键展开的那一层收掉 —— 用户看到的就是「展开后又消失」。
        if crate::tooltip::keyboard_mode() {
            return;
        }
        // 指针正停在某一行上：这是在点菜，不是「停在留白处」，别排待办。
        // 少了这一条，指针停在有子菜单的那行 260ms 就会被收起再展开 —— 抽搐。
        if self.hovered_row.is_some() {
            return;
        }
        let level = self.level;
        let state = self.state.clone();
        if state.read(cx).path.len() <= level + 1 {
            return;
        }
        let generation = self.blank_gen;
        // 键盘代次也记一份：这期间只要按过方向键 / 加速键，就别按「停在留白」
        // 把子菜单收掉（用户：方向键刚展开的子菜单，过一会自己没了）
        let key_generation = crate::popup::key_gen();
        let hwnd = self.hwnd.unwrap_or(0);
        let task = cx.spawn(async move |this, cx| {
            let wait = crate::settings::read(|settings| settings.blank_rest_ms).clamp(80, 1500);
            cx.background_executor()
                .timer(std::time::Duration::from_millis(wait as u64))
                .await;
            let _ = this.update(cx, |this, cx| {
                // 这期间碰过任何一行，或者现在指针就在某一行上 → 不是在留白处
                if this.blank_gen != generation
                    || this.hovered_row.is_some()
                    || crate::popup::key_gen() != key_generation
                    || crate::tooltip::keyboard_mode()
                {
                    return;
                }
                // 光标已经跑到别的窗口（比如进了展开的子菜单）→ 更不能收，
                // 一收就把用户正指着的子菜单关掉了（「移进去就消失」就是这个）
                if !crate::win32::cursor_in_window(hwnd) {
                    return;
                }
                let changed = this.state.update(cx, |state, _| state.collapse_below(level));
                if changed {
                    crate::popup::sync(cx);
                    cx.notify();
                }
            });
        });
        self.blank_task = Some(task);
    }

    /// 指针离开这一行（`cancel_hover`）就把这一行的待定项作废。
    ///
    /// 这两个值**必须很小**：手感上「鼠标一停子菜单就该在」。以前是 120/200ms，
    /// 慢得像是程序卡了（用户报的「子菜单展开速度慢了非常多」）。真正防误触的是
    /// 「指针离开这一行就作废」那一条 —— 快速划过去时每行都撑不满 25ms，
    /// 一个都不会被打开，所以不需要用长延迟去堵。
    // 原本 25 / 70ms，快速移动鼠标时高亮明显慢半拍（用户反馈「跟不上」）：
    // 防误触主要靠「离开这一行就作废」，延时只留一点点即可。
    const HOVER_REST_NEAR: Duration = Duration::from_millis(8);
    const HOVER_REST_FAR: Duration = Duration::from_millis(24);

    fn hover(&mut self, idx: usize, cx: &mut Context<Self>) {
        // 编辑模式：子菜单只跟点击展开（点开 / 再点收起 / 点别的同级子菜单换一个），
        // 鼠标划过不自动展开、离开也不自动收起
        if self.state.read(cx).edit_mode() {
            self.pending = None;
            self.hover_task = None;
            return;
        }
        // 编辑模式正在拖菜单项：不许悬停把别的列展开/收起（列一动落点就跑了）
        if crate::menu_edit::dragging() {
            self.pending = None;
            self.hover_task = None;
            return;
        }
        // 指针**真的没动**就别处理：只是重绘带来的重发事件
        let now = crate::win32::cursor_position();
        if self.last_cursor == Some(now) {
            return;
        }
        // 键盘优先期间：只有指针**离开了按键那一刻的位置**才算鼠标真的动了。
        // 关掉子菜单时指针没动、但会落到父列另一行（对那一列来说是"新位置"），
        // 以前就被判成"动了" → 自动选中并展开（用户实测的现象）。
        if crate::tooltip::keyboard_mode() {
            if crate::tooltip::pointer_left_key_position() {
                crate::tooltip::resume_after_move();
            } else {
                return;
            }
        }
        self.last_cursor = Some(now);
        // 右键小窗开着：主菜单冻住，不许悬停展开子菜单
        if crate::popup::is_frozen() {
            return;
        }
        // 键盘优先期间（菜单里刚按过键、鼠标还没重新动）：鼠标位置下的项
        // 不自动选中、也不展开/收起 —— 用户要求「按了任意键就关掉自动选中」。
        if crate::tooltip::keyboard_mode() {
            return;
        }
        // **任何一次**行悬停都作废「空白处收起」的待办。
        //
        // 之前只在 `apply_hover` 里作废，可是指针在同一行里挪动时 `hover()` 会
        // 提前 return（已经是当前项了），作废根本没发生 —— 于是 260ms 一到照样
        // 收起，收起后指针又在一个行上，立刻再展开：用户看到的就是「一直抽搐」。
        self.blank_gen = self.blank_gen.wrapping_add(1);
        self.hovered_row = Some(idx);
        // 拖滚动条时鼠标划过行不该改变高亮（否则会把沿途的子菜单一个个展开）
        if self.drag.is_some() {
            return;
        }
        // 指针还在同一行：计时继续走，不重置（这是「停在这一行上」的关键）
        if self.pending.map(|(row, _)| row) == Some(idx) {
            return;
        }
        // 这一行已经是当前选中的那一项、而且它该展开的也展开了：不用再排一次。
        // 不做这个判断的话，指针在一行里挪一下就排一个 120ms 的定时器，
        // 每 120ms 白跑一次 `apply_hover`。
        {
            let snapshot = self.state.read(cx);
            let level = self.level;
            if snapshot.path.get(level) == Some(&idx)
                && (!snapshot.has_children(level, idx) || snapshot.path.len() > level + 1)
            {
                self.pending = None;
                return;
            }
        }
        let cross = self.crosses_open_column(idx, cx);
        if std::env::var_os("GPUI_MENU_DEBUG_HOVER").is_some() {
            eprintln!("[hover] level={} idx={} cross={}", self.level, idx, cross);
        }
        // 记下当前的键盘代次：定时器到点时若键盘又动过，就作废这次 hover
        let gen_at_hover = crate::popup::key_gen();
        self.pending = Some((idx, std::time::Instant::now()));
        let rest = if cross {
            Self::HOVER_REST_FAR
        } else {
            Self::HOVER_REST_NEAR
        };
        // 换行就把上一行的计时任务顶掉（drop 掉即取消），
        // 后面那个 `pending` 判断再兜一层，双保险。
        self.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let _ = this.update(cx, |this, cx| {
                if this.pending.map(|(row, _)| row) == Some(idx) {
                    this.pending = None;
                    // 这一觉睡的期间用户按了方向键 / 加速键：鼠标没动，键盘优先
                    if crate::popup::key_gen() != gen_at_hover {
                        crate::runlog::note(&format!(
                            "[hover] 作废 idx={idx}（说明这期间按过键）"
                        ));
                        return;
                    }
                    crate::runlog::note(&format!("[hover] 应用 idx={idx} level={}", this.level));
                    this.apply_hover(idx, cx);
                }
            });
        }));
    }

    /// 这一列正开着子菜单，而鼠标从「当前选中项那一列」挪到了另一列。
    fn crosses_open_column(&self, idx: usize, cx: &Context<Self>) -> bool {
        let snapshot = self.state.read(cx);
        let level = self.level;
        if snapshot.columns() <= level + 1 {
            return false;
        }
        let entries = snapshot.entries(level);
        if idx >= entries.len() {
            return false;
        }
        let current = snapshot.path.get(level).copied().unwrap_or(0);
        layout::group_of(entries, current).0 != layout::group_of(entries, idx).0
    }

    /// 鼠标离开**某一行**：只作废这一行的待定切换（不然走了之后子菜单还会自己变）。
    ///
    /// 不能一刀切地把 `hover_task` 丢掉：GPUI 在「A 行 → B 行」这种同窗口换行时，
    /// 两个回调的先后顺序不保证，B 的 `on_hover(true)` 有可能先到；那时再被 A 的
    /// `false` 清掉，B 就永远等不到生效 —— 用户看到的就是「指针明明停在右列那一行
    /// 上，子菜单死活不出来」。
    fn cancel_hover(&mut self, idx: usize, _cx: &mut Context<Self>) {
        if self.hovered_row == Some(idx) {
            self.hovered_row = None;
        }
        if self.pending.map(|(row, _)| row) != Some(idx) {
            return;
        }
        if std::env::var_os("GPUI_MENU_DEBUG_HOVER").is_some() {
            eprintln!("[hover] level={} 指针离开 idx={}", self.level, idx);
        }
        self.pending = None;
        self.hover_task = None;
    }

    fn apply_hover(&mut self, idx: usize, cx: &mut Context<Self>) {
        if crate::menu_edit::dragging() || self.state.read(cx).edit_mode() {
            return;
        }
        let level = self.level;
        // 延迟期间菜单可能被筛短了（用户还在打字），越界的行直接忽略
        if self.state.read(cx).entries(level).get(idx).is_none() {
            return;
        }
        // 刚展开完（350ms 内）：不许任何 hover 把这一层收掉。
        // 指针停在父列某行时，那一行早就排了个延迟 hover，到点会把 path 截短 ——
        // 用户用方向键展开子菜单后「一会又自己消失」就是这个。
        if self.state.read(cx).path.len() > level + 1 && crate::popup::recently_expanded() {
            return;
        }
        // 这一行**就是当前项、而且它该展开的已经展开了**：什么都不做。
        // 不判断的话，指针停在父行上不动时，那个 25ms 前排下的 hover 到期会
        // 再 `state.hover()` 一次 —— 它会把 path 截短，刚展开的子菜单当场被收掉
        // （用户报的「展开子菜单后自己又关了」「子菜单闪」）。
        {
            let snapshot = self.state.read(cx);
            if snapshot.path.get(level) == Some(&idx)
                && (!snapshot.has_children(level, idx) || snapshot.path.len() > level + 1)
            {
                return;
            }
        }
        if std::env::var_os("GPUI_MENU_DEBUG_HOVER").is_some() {
            eprintln!("[hover] level={} apply idx={}", self.level, idx);
        }
        let state = self.state.clone();
        let before_len = state.read(cx).path.len();
        let changed = state.update(cx, |state, cx| {
            let changed = state.hover(level, idx);
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            // **只是同一列里换高亮**（没有展开 / 收起子菜单，列数没变）：几何完全
            // 一样，不必走整轮 `popup::sync`（重新算列宽 / 摆放 / 抬窗 / 区域裁剪，
            // 一轮几十毫秒）—— 快速划鼠标时高亮就「跟不上、卡卡的」。
            let after_len = state.read(cx).path.len();
            if after_len != before_len || after_len > level + 1 {
                popup::sync(cx);
            }
        }
    }

    /// 点父项只展开；点叶子执行完就关菜单。
    /// 「修饰键 + 点击」：`command` 非空就直接执行右键菜单里的那一条，
    /// 并把随后那次普通 click 作废。
    fn fire_ctx_shortcut(&mut self, idx: usize, command: String, cx: &mut Context<Self>) {
        if command.trim().is_empty() || crate::popup::is_frozen() {
            return;
        }
        let Some(id) = self
            .state
            .read(cx)
            .item_at(self.level, idx)
            .map(|item| item.id.to_string())
        else {
            return;
        };
        self.ctx_shortcut_fired = true;
        crate::popup::set_active_menu(self.menu_index, cx);
        crate::popup::run_ctx_command(&command, &id, cx);
    }

    /// 这一项单独配置且**启用中**的「按住键点击」列表；`None` = 走全局那套。
    fn custom_click_bindings(
        &self,
        idx: usize,
        cx: &Context<Self>,
    ) -> Option<Vec<crate::settings::ClickBinding>> {
        let id = self
            .state
            .read(cx)
            .item_at(self.level, idx)
            .map(|item| item.id.to_string())?;
        crate::settings::read(|settings| {
            let node = settings
                .find_path(&id)
                .and_then(|path| settings.node(&path))?;
            if node.click_custom_active() {
                Some(node.click_bindings.clone().unwrap_or_default())
            } else {
                None
            }
        })
    }

    /// 单独配置的「按住键点击」（左键 / 键盘键）：命中哪条就执行对应的功能菜单项。
    /// 没单独配置返回 `NotCustom`；单独配置但没命中返回 `Miss`（是否继续走全局
    /// 由「共存模式」决定）。
    fn fire_custom_click(&mut self, idx: usize, cx: &mut Context<Self>) -> CustomClick {
        let Some(list) = self.custom_click_bindings(idx, cx) else {
            return CustomClick::NotCustom;
        };
        let target = crate::settings::read(|settings| settings.match_click_binding(&list));
        if let Some(item) = target {
            self.ctx_shortcut_fired = true;
            crate::popup::set_active_menu(self.menu_index, cx);
            crate::popup::run_click_function(item, cx);
            CustomClick::Hit
        } else {
            CustomClick::Miss
        }
    }

    /// 鼠标键（中键 / 侧键 / 右键）**直接点**：只在单独配置里写了这个鼠标键的绑定中找，
    /// 命中就执行对应功能（不需要再按左键）；返回 `Some(命中与否)` 表示这一项由单独
    /// 配置接管，`None` 表示没单独配置（继续走全局）。
    fn fire_custom_mouse_click(
        &mut self,
        idx: usize,
        button: u8,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let list = self.custom_click_bindings(idx, cx)?;
        let target = crate::settings::read(|settings| {
            settings.match_click_binding_for_mouse(&list, button)
        });
        let hit = target.is_some();
        if let Some(item) = target {
            self.ctx_shortcut_fired = true;
            crate::popup::set_active_menu(self.menu_index, cx);
            crate::popup::run_click_function(item, cx);
        }
        Some(hit)
    }

    /// 这一项是否单独配置了「按住键点击」且启用中（中键这类的全局手势要让位）。
    fn custom_click_configured(&self, idx: usize, cx: &Context<Self>) -> bool {
        self.custom_click_bindings(idx, cx).is_some()
    }

    fn click(
        &mut self,
        idx: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 点的这一行列属于哪张菜单，就把「当前菜单」切到那张：
        // 行上的 click 不一定冒泡到卡片根，不在这里对齐，
        // 后面 `finish` 判「这张置顶没置顶」就会拿另一张的状态（用户报的正是这个）
        crate::popup::set_active_menu(self.menu_index, cx);
        // 刚才已经用「修饰键 + 点击」执行过右键菜单里的命令了，这次 click 不算
        if std::mem::take(&mut self.ctx_shortcut_fired) {
            return;
        }
        // 点了某一个菜单项 = 不再是在搜索框里打字：把「降一档」的设定撤掉，
        // 菜单恢复置顶层（下一拍 place 时生效）。
        crate::popup::set_search_ime_mode(false);
        if crate::popup::is_frozen() {
            // 冻住的时候点主菜单，视同「点到右键菜单外面」：把它关掉
            crate::quick_menu::close_raw();
            cx.notify();
            return;
        }
        if self.state.read(cx).edit_mode() {
            if self.edit_swallow_click {
                self.edit_swallow_click = false;
                return;
            }
            self.edit_click_entry(idx, event, window, cx);
            return;
        }
        let state = self.state.clone();
        let level = self.level;
        let fired = state.update(cx, |state, cx| {
            let fired = state.click(level, idx);
            cx.notify();
            fired
        });
        match fired {
            Some((id, label, actions)) => popup::finish(id, label, actions, cx),
            None => popup::sync(cx),
        }
    }

    /// 编辑模式：这一行右侧还紧挨着的分隔线 / 分隔标记 / 多列符（ids）——右键菜单里
    /// 给个删除入口。它们自己现在也能直接右键了，这里只补充「上下相邻」的。
    fn edit_neighbor_specials(&self, idx: usize, cx: &Context<Self>) -> Vec<(String, String)> {
        let snapshot = self.state.read(cx);
        let entries = snapshot.entries(self.level);
        let current_id = entries.get(idx).and_then(|entry| entry.edit_id());
        let classify = |entry: &MenuEntry| -> Option<&'static str> {
            match entry {
                MenuEntry::Separator(_) => Some("分隔线"),
                MenuEntry::Label { .. } => Some("分隔标记"),
                MenuEntry::ColumnBreak(_) => Some("多列符"),
                MenuEntry::Item(_) => None,
            }
        };
        let prev = idx
            .checked_sub(1)
            .and_then(|i| entries.get(i))
            .and_then(|entry| {
                classify(entry).map(|kind| {
                    (entry.edit_id().unwrap_or_default().to_string(), kind, true)
                })
            });
        let next = entries.get(idx + 1).and_then(|entry| {
            classify(entry).map(|kind| (entry.edit_id().unwrap_or_default().to_string(), kind, false))
        });
        let both = prev.is_some() && next.is_some();
        let mut out = Vec::new();
        for (id, kind, is_prev) in prev.into_iter().chain(next) {
            if id.is_empty() || Some(id.as_str()) == current_id {
                continue;
            }
            let label = match (both, is_prev) {
                (true, true) => format!("删除上方{kind}"),
                (true, false) => format!("删除下方{kind}"),
                (false, _) => format!("删除{kind}"),
            };
            out.push((id, label));
        }
        out
    }

    /// 右键某一项（普通菜单项或分隔线 / 分隔标记 / 多列符）。
    fn context(&mut self, idx: usize, cx: &mut Context<Self>) {
        if crate::popup::is_frozen() {
            crate::quick_menu::close_raw();
            cx.notify();
            return;
        }
        let editing = self.state.read(cx).edit_mode();
        let id = {
            let snapshot = self.state.read(cx);
            if editing {
                snapshot.edit_id_at(self.level, idx).map(str::to_string)
            } else {
                snapshot
                    .item_at(self.level, idx)
                    .map(|item| item.id.to_string())
            }
        };
        if let Some(id) = id {
            if editing {
                let neighbors = self.edit_neighbor_specials(idx, cx);
                crate::popup::open_edit_item_context(cx, &id, &neighbors);
            } else {
                popup::open_item_context(cx, &id);
            }
        }
    }

    // ---- 编辑模式：原地重命名 ----

    /// 开始原地重命名某一项（回车提交、Esc 取消、失焦提交）。
    fn start_rename_inline(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.read(cx).edit_mode() {
            return;
        }
        let (label, editable) = crate::settings::read(|settings| {
            let Some(path) = settings.find_path(id) else {
                return (String::new(), false);
            };
            let Some(node) = settings.node(&path) else {
                return (String::new(), false);
            };
            (
                node.label.clone(),
                matches!(
                    node.kind,
                    crate::settings::ItemKind::Item | crate::settings::ItemKind::Submenu
                ),
            )
        });
        if !editable {
            return;
        }
        // 已经有一个在改名字：先提交旧的
        if self.rename.is_some() {
            self.finish_rename_inline(true, cx);
        }
        let initial = label.clone();
        let input = cx.new(|cx| {
            crate::text_input::TextInput::new(
                initial,
                crate::i18n::t("输入新名称"),
                12.5,
                cx,
            )
        });
        // 默认全选：直接打字就是替换旧名字；回车提交 / Esc 取消由输入框自己吃掉
        let weak_view = cx.weak_entity();
        let submit_view = weak_view.clone();
        let cancel_view = weak_view;
        input.update(cx, |input, cx| {
            input.set_key_hooks(
                Box::new(move |_window, cx, text| {
                    // 此时 TextInput 正被 update 着：直接把文本递进去，别再去 read 它
                    let _ = submit_view
                        .update(cx, |view, cx| view.finish_rename_inline_text(true, Some(text), cx));
                }),
                Box::new(move |_window, cx, text| {
                    let _ = cancel_view
                        .update(cx, |view, cx| view.finish_rename_inline_text(false, Some(text), cx));
                }),
            );
            input.do_select_all(cx);
        });
        let focus = input.read(cx).focus_handle(cx);
        let focus_after = focus.clone();
        // 在 render 里 new 出来的输入框这一帧还没挂进焦点树：推迟到本帧结束后再聚焦
        cx.defer_in(window, move |_this, window, cx| {
            window.focus(&focus_after, cx);
        });
        let renamed_id = id.to_string();
        let blur_id = renamed_id.clone();
        let blur = cx.on_blur(&focus, window, move |this, _window, cx| {
            if this
                .rename
                .as_ref()
                .is_some_and(|rename| rename.id == blur_id)
            {
                this.finish_rename_inline(true, cx);
            }
        });
        self.rename = Some(InlineRename {
            id: renamed_id,
            original: label,
            input,
            _blur: blur,
        });
        crate::menu_edit::set_renaming(true);
        cx.notify();
    }

    /// 结束原地重命名：`commit = true` 写回设置（空名 / 未改忽略），否则放弃。
    fn finish_rename_inline(&mut self, commit: bool, cx: &mut Context<Self>) {
        self.finish_rename_inline_text(commit, None, cx);
    }

    /// 同上；`known_text` 是输入框正被 update 时由它自己递出来的文本
    /// （这时候不能去 read 输入框实体，否则 GPUI 报 already being updated）。
    fn finish_rename_inline_text(
        &mut self,
        commit: bool,
        known_text: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(rename) = self.rename.take() else {
            return;
        };
        crate::menu_edit::set_renaming(false);
        if commit {
            let text = known_text
                .unwrap_or_else(|| rename.input.read(cx).text())
                .trim()
                .to_string();
            if !text.is_empty() && text != rename.original {
                let id = rename.id.clone();
                crate::settings::update(cx, move |settings| {
                    if let Some(path) = settings.find_path(&id) {
                        if let Some(item) = settings.node_mut(&path) {
                            item.label = text;
                        }
                    }
                });
                crate::popup::refresh_edit_after_change(cx);
            }
        }
        cx.notify();
    }

    /// 把这一列滚到 `target`（像素），返回是否真的动了。
    fn scroll_to(&mut self, target: f32, cx: &mut Context<Self>) -> bool {
        let level = self.level;
        let state = self.state.clone();
        let changed = state.update(cx, |state, cx| {
            let before = state.scroll_of(level);
            if (before - target).abs() < 0.01 {
                return false;
            }
            state.set_scroll(level, target);
            cx.notify();
            true
        });
        if changed {
            popup::sync(cx);
        }
        changed
    }

    /// 滚轮：一次滚 `delta` 像素，夹在 [0, max_scroll] 里。
    fn wheel(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let card_height = f32::from(window.viewport_size().height);
        let delta = match event.delta {
            ScrollDelta::Pixels(point) => f32::from(point.y),
            ScrollDelta::Lines(point) => point.y * layout::row_height() * 3.0,
        };
        if delta.abs() < 0.01 {
            return;
        }
        let state = self.state.clone();
        let level = self.level;
        let changed = state.update(cx, |state, cx| {
            let changed = state.scroll_by(level, -delta, card_height);
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            popup::sync(cx);
        }
    }

    /// 点三角箭头：滚一页（留一行重叠，不至于看丢位置）。
    fn page(&mut self, direction: f32, window: &mut Window, cx: &mut Context<Self>) {
        let card_height = f32::from(window.viewport_size().height);
        let (viewport, _, max_scroll) = self.metrics(card_height, cx);
        if max_scroll <= layout::SCROLL_EPS {
            return;
        }
        let step = (viewport - layout::row_height()).max(layout::row_height());
        let state = self.state.clone();
        let level = self.level;
        let changed = state.update(cx, |state, cx| {
            let changed = state.scroll_by(level, direction * step, card_height);
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            popup::sync(cx);
        }
    }

    /// 在滚动条上按下：命中滑块就开始拖，命中滑轨就把滑块中心跳过来再拖。
    fn scrollbar_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let card_height = f32::from(window.viewport_size().height);
        let (viewport, content, max_scroll) = self.metrics(card_height, cx);
        let scroll = self.state.read(cx).scroll_of(self.level);
        let Some((thumb_top, thumb_h)) =
            layout::scroll_thumb(viewport, content, scroll, max_scroll)
        else {
            return;
        };

        // 指针在行区域里的 y（0 = 行区域顶部）
        let y = f32::from(event.position.y) - layout::row_top(self.level);
        let inside_thumb = y >= thumb_top - 0.5 && y <= thumb_top + thumb_h + 0.5;
        let grab = if inside_thumb {
            y - thumb_top
        } else {
            thumb_h / 2.0 // 点滑轨：让滑块中心跟过来
        };
        let track = (viewport - thumb_h).max(1.0);
        self.drag = Some(Drag {
            grab,
            track,
            max_scroll,
        });
        if !inside_thumb {
            self.drag_to(y, cx);
        }
    }

    /// 拖动中：按「滑轨位移 → 内容位移」的比例换算滚动位置。
    fn drag_to(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.as_ref() else {
            return;
        };
        let ratio = ((y - drag.grab) / drag.track).clamp(0.0, 1.0);
        let target = ratio * drag.max_scroll;
        self.scroll_to(target, cx);
    }

    fn drag_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        // 在窗口外松开时不一定收得到 mouse_up，这里用「左键是否还按着」兜底，
        // 否则拖动状态会一直挂着，把后续的悬停高亮全挡掉。
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_drag(cx);
            return;
        }
        let y = f32::from(event.position.y) - layout::row_top(self.level);
        self.drag_to(y, cx);
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify(); // 滑块颜色从「按下」恢复
        }
    }

    // ---- 编辑模式：所见即所得拖拽布局 ----

    /// 编辑模式下点了一下（菜单项 / 分隔线 / 分隔标记 / 多列符）：
    /// - 普通点击：叶子只选中，父项展开 / 收起子列；分隔标题双击直接编辑文字；
    /// - Ctrl+点击：加选 / 取消选中（批量拖动、批量删除用）；
    /// - Shift+点击：把同一列里从锚点到这一行的条目整段选中。
    /// 让同一张菜单的所有列都重画（编辑模式里选中集合 / 展开路径是跨列共享的）。
    fn notify_columns(&self, cx: &mut Context<Self>) {
        self.state.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    fn edit_click_entry(
        &mut self,
        idx: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let level = self.level;
        self.cancel_armed_at = None;
        let Some(id) = self
            .state
            .read(cx)
            .edit_id_at(level, idx)
            .map(str::to_string)
        else {
            return;
        };
        // 点到别的行了：先把上一个原地改名提交落盘
        if self.rename.is_some() {
            self.finish_rename_inline(true, cx);
        }
        let modifiers = event.modifiers();
        let clicks = match event {
            ClickEvent::Mouse(mouse) => mouse.up.click_count,
            ClickEvent::Touch(touch) => touch.tap_count,
            ClickEvent::Keyboard(_) => 1,
        };
        // 这一项在设置里的类型：普通项 / 子菜单可编辑、可改名
        let kind = crate::settings::read(|settings| {
            settings
                .find_path(&id)
                .and_then(|path| settings.node(&path))
                .map(|node| node.kind)
        });
        // 分隔标记：双击直接弹文字输入框（和设置页里双击一样）
        let is_label = matches!(
            self.state.read(cx).entries(level).get(idx),
            Some(MenuEntry::Label { .. })
        );
        if is_label && clicks >= 2 && !modifiers.control && !modifiers.shift {
            let text = self
                .state
                .read(cx)
                .entries(level)
                .get(idx)
                .and_then(|entry| match entry {
                    MenuEntry::Label { text, .. } => Some(text.to_string()),
                    _ => None,
                })
                .unwrap_or_default();
            crate::label_ui::open(&id, &text, cx);
            return;
        }
        if modifiers.shift && crate::menu_edit::selection_anchor().is_some() {
            self.edit_select_range(idx, &id, cx);
            self.notify_columns(cx);
            return;
        }
        if modifiers.control || modifiers.platform {
            crate::menu_edit::toggle_selected(&id);
            self.notify_columns(cx);
            return;
        }
        // 双击菜单项 / 子菜单：直接打开「编辑菜单项」窗口
        if clicks >= 2
            && matches!(
                kind,
                Some(crate::settings::ItemKind::Item)
                    | Some(crate::settings::ItemKind::Submenu)
            )
        {
            crate::menu_edit::select_only(&id);
            self.notify_columns(cx);
            crate::item_editor::open(&id, cx);
            return;
        }
        // 已经单独选中这一项、再点一下：普通菜单项 → 原地重命名
        let was_single_selected = {
            let selected = crate::menu_edit::selection();
            selected.len() == 1 && selected[0] == id
        };
        if was_single_selected
            && clicks == 1
            && kind == Some(crate::settings::ItemKind::Item)
        {
            self.start_rename_inline(&id, window, cx);
            return;
        }
        // 普通点击：选中只剩这一项，然后照旧处理子菜单展开 / 收起
        crate::menu_edit::select_only(&id);
        // 选中集合是跨列共享的：父列里之前点过的行也要立刻重画，
        // 不然会残留旧的选中描边（父列窗口不会因为子列点了一下就自己刷新）
        self.notify_columns(cx);
        let state = self.state.clone();
        let has = state.read(cx).has_children(level, idx);
        if !has {
            cx.notify();
            return;
        }
        let open = state.read(cx).path.get(level) == Some(&idx)
            && state.read(cx).columns() > level + 1;
        let changed = state.update(cx, |state, cx| {
            let changed = if open {
                // 再点一次已经展开的子菜单 → 收起它的子列（这一行保持选中）
                state.path.truncate(level + 1);
                state.scroll.truncate(level + 1);
                true
            } else {
                // 点开子菜单；点别的同级子菜单会自动收起上一个（hover 会截断更深层）
                state.hover(level, idx)
            };
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            crate::popup::sync(cx);
        } else {
            cx.notify();
        }
    }

    /// Shift+点击：同一「视觉列」里从锚点到这一行整段选中（不可选的条目也一起选，
    /// 方便连同分隔线 / 分隔标记一起拖走）。
    fn edit_select_range(&mut self, idx: usize, id: &str, cx: &mut Context<Self>) {
        let anchor = crate::menu_edit::selection_anchor();
        let snapshot = self.state.read(cx);
        let entries = snapshot.entries(self.level);
        let anchor_idx = anchor.as_deref().and_then(|anchor| {
            entries
                .iter()
                .position(|entry| entry.edit_id() == Some(anchor))
        });
        let Some(anchor_idx) = anchor_idx else {
            crate::menu_edit::select_only(id);
            return;
        };
        let (ga, ..) = layout::group_of(entries, anchor_idx);
        let (gb, ..) = layout::group_of(entries, idx);
        if ga != gb {
            crate::menu_edit::select_only(id);
            return;
        }
        let (from, to) = if anchor_idx <= idx {
            (anchor_idx, idx)
        } else {
            (idx, anchor_idx)
        };
        let ids: Vec<String> = entries[from..=to]
            .iter()
            .filter_map(|entry| entry.edit_id().map(str::to_string))
            .collect();
        crate::menu_edit::select_range(ids);
    }

    /// 编辑模式下在某一项上按下左键：记下起点，等拖过阈值才开始拖。
    fn edit_press(&mut self, idx: usize, pos: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(id) = self
            .state
            .read(cx)
            .edit_id_at(self.level, idx)
            .map(str::to_string)
        else {
            return;
        };
        self.edit_press_entry(idx, id, pos, cx);
    }

    fn edit_press_entry(
        &mut self,
        idx: usize,
        id: String,
        pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if !self.state.read(cx).edit_mode() {
            return;
        }
        // 只有设置里真能找到的项才拖得动（抓到的选中内容 / 最近运行这些临时项不动）
        if crate::settings::read(|settings| settings.find_path(&id)).is_none() {
            return;
        }
        crate::menu_edit::cancel();
        self.cancel_armed_at = None;
        self.edit_press = Some((idx, pos, id));
        self.edit_origin = false;
        self.edit_swallow_click = false;
        self.pending = None;
        self.hover_task = None;
        self.blank_task = None;
    }

    fn edit_drop_hint(&self, cx: &Context<Self>) -> Option<DropHint> {
        crate::popup::edit_drop_hint(self.menu_index, cx)
    }

    /// 外部拖入（资源管理器文件 / 浏览器网址）移动时算落点并显示提示线。
    /// GPUI 会把系统的文件拖动转成「左键按着的鼠标移动」发进来。
    fn external_drag_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.read(cx).edit_mode() {
            if crate::menu_edit::external_hint().is_some() {
                crate::popup::set_external_drop_hint(self.menu_index, None, cx);
            }
            return;
        }
        let external = event.pressed_button == Some(MouseButton::Left)
            && self.edit_press.is_none()
            && !crate::menu_edit::dragging();
        if external {
            match crate::popup::drop_target_at_cursor(self.menu_index, cx) {
                Some(hint) => {
                    crate::popup::set_external_drop_hint(self.menu_index, Some(hint), cx);
                    crate::popup::watch_external_drop_hint(self.menu_index, cx);
                }
                None => {
                    crate::popup::set_external_drop_hint(self.menu_index, None, cx);
                }
            }
        } else if crate::menu_edit::external_hint().is_some() {
            crate::popup::set_external_drop_hint(self.menu_index, None, cx);
        }
    }

    /// 收到外部拖入的文件 / 网址：按松手那一刻的落点加菜单项。
    fn drop_external(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.read(cx).edit_mode() {
            return;
        }
        crate::popup::set_external_drop_hint(self.menu_index, None, cx);
        let hint = crate::popup::drop_target_at_cursor(self.menu_index, cx);
        let mode = crate::settings::read(|settings| settings.drop_file_path);
        let (files, _urls) = crate::drop_add::split_dropped(&paths);
        // 拖进来的是文件、设置又是「每次都问」：先弹个小窗问「完整路径还是裸文件名」
        if matches!(mode, crate::selection::AddSelectionPath::Ask) && !files.is_empty() {
            self.pending_drop = Some(PendingExternalDrop { paths, hint });
            cx.notify();
            return;
        }
        let full_path = !matches!(mode, crate::selection::AddSelectionPath::Bare);
        if crate::popup::drop_external_items_with(
            self.menu_index,
            &paths,
            hint,
            full_path,
            cx,
        ) {
            self.cancel_armed_at = None;
            cx.notify();
        }
    }

    /// 选完了「完整路径 / 裸文件名」：按当时记下的落点真正插入。
    fn apply_pending_drop(&mut self, full_path: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_drop.take() else {
            return;
        };
        if crate::popup::drop_external_items_with(
            self.menu_index,
            &pending.paths,
            pending.hint,
            full_path,
            cx,
        ) {
            self.cancel_armed_at = None;
        }
        cx.notify();
    }

    fn edit_drag_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        // 拖动中源窗口可能被别的列窗口接管事件（子菜单自动展开后捕获会过去），
        // 所以任何一列在「本菜单有拖动进行中」时都要参与算落点 / 收尾。
        let active_here = crate::menu_edit::source_id(self.menu_index).is_some();
        if self.edit_press.is_none() && !self.edit_origin && !active_here {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            if self.edit_origin || active_here {
                self.edit_drag_finish(cx);
            } else {
                self.edit_press = None;
                cx.notify();
            }
            return;
        }
        if !self.edit_origin && !active_here {
            let Some((idx, start, id)) = self.edit_press.clone() else {
                return;
            };
            let dx = f32::from(event.position.x) - f32::from(start.x);
            let dy = f32::from(event.position.y) - f32::from(start.y);
            if dx * dx + dy * dy < 25.0 {
                return;
            }
            if self
                .state
                .read(cx)
                .edit_id_at(self.level, idx)
                .map(str::to_string)
                .as_deref()
                != Some(id.as_str())
            {
                self.edit_press = None;
                return;
            }
            self.edit_origin = true;
            self.edit_swallow_click = true;
            self.pending = None;
            self.hover_task = None;
            self.blank_task = None;
            // 拖的这项在批量选择里 → 整批一起拖；否则只拖它自己（并把选择收成它）
            let mut ids = if crate::menu_edit::selected_count() > 1
                && crate::menu_edit::is_selected(&id)
            {
                crate::menu_edit::selection()
            } else {
                crate::menu_edit::select_only(&id);
                vec![id.clone()]
            };
            // 按菜单树里的原始顺序排（相对次序在批量插入时要保持）
            let mut ordered: Vec<(Vec<usize>, String)> = ids
                .iter()
                .filter_map(|one| {
                    crate::settings::read(|settings| settings.find_path(one))
                        .map(|path| (path, one.clone()))
                })
                .collect();
            ordered.sort();
            ids = ordered.into_iter().map(|(_, one)| one).collect();
            if ids.is_empty() {
                ids.push(id.clone());
            }
            crate::menu_edit::begin(self.menu_index, &ids);
            crate::tooltip::hide_now();
            // 用户要求：拖动一个当前正展开着的子菜单时，先把它的展开收起来再拖
            let collapsed = self.state.update(cx, |state, cx| {
                let changed = state.collapse_for_ids(&ids);
                if changed {
                    cx.notify();
                }
                changed
            });
            let state = self.state.clone();
            state.update(cx, |_, cx| cx.notify());
            if collapsed {
                crate::popup::sync(cx);
            }
            // 拖出窗口后窗口事件会丢：起一条 30ms 的全局光标轮询算落点 / 兜底松开
            crate::popup::start_edit_drag_poll(self.menu_index, cx);
        }
        if crate::menu_edit::source_id(self.menu_index).is_some() {
            crate::popup::update_edit_drag_hint(self.menu_index, cx);
        }
    }

    fn edit_drag_finish(&mut self, cx: &mut Context<Self>) {
        let was_origin = self.edit_origin;
        self.edit_origin = false;
        self.edit_press = None;
        if !was_origin && crate::menu_edit::source_id(self.menu_index).is_none() {
            return;
        }
        crate::popup::finish_edit_drag(cx);
    }
}

impl Render for ColumnView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 窗口尺寸变了（切换父项会让列变高/变矮）就重建圆角裁剪区域，
        // 否则区域还按旧尺寸，会把卡片截掉一块。
        let card_height = f32::from(window.viewport_size().height);
        // **以窗口自己的真实缩放比例为准**（跨屏后 GPUI 的 scale_factor 会同步到新屏；
        // ColumnView 建窗时记下的那份可能还是主屏的，不能拿来算圆角/日志）
        let scale = window.scale_factor();
        if let Some(hwnd) = self.hwnd {
            let viewport = window.viewport_size();
            let key = (
                f32::from(viewport.width) as u32,
                f32::from(viewport.height) as u32,
                (scale * 1000.0).round() as u32,
            );
            if std::env::var_os("GPUI_MENU_DEBUG_SIZE").is_some() {
                let client = crate::win32::client_size(hwnd);
                println!(
                    "[size] #{} viewport={}x{} client={:?}",
                    self.level,
                    key.0,
                    key.1,
                    client.map(|(w, h)| (w as f32 / scale, h as f32 / scale))
                );
            }
            if self.applied_size != Some(key) {
                crate::win32::set_rounded_corners(hwnd, scale);
                self.applied_size = Some(key);
            }
        }

        let state = self.state.clone();
        let level = self.level;
        // F2 / 右键「重命名」：请求落到包含这一项的那一列，在这一帧开始原地重命名
        if self.rename.is_none() {
            if let Some(req) = crate::menu_edit::peek_rename_request() {
                let has = self
                    .state
                    .read(cx)
                    .entries(level)
                    .iter()
                    .any(|entry| entry.edit_id() == Some(req.as_str()));
                if has {
                    crate::menu_edit::clear_rename_request();
                    self.start_rename_inline(&req, window, cx);
                }
            }
        }
        if self.rename.is_some() && !self.state.read(cx).edit_mode() {
            self.rename = None;
            crate::menu_edit::set_renaming(false);
        }
        if self.pending_drop.is_some() && !self.state.read(cx).edit_mode() {
            self.pending_drop = None;
        }
        // 搜索框先建好：它要 `&mut Context`，而下面 `snapshot` 一直借着 `cx`
        // 编辑模式：搜索框不画（上面换成了编辑标题栏）
        let search_elements: Vec<AnyElement> = if level == 0 && !crate::menu_edit::active() {
            let mut elements = Vec::new();
            if let Some(top) = layout::search_top(0) {
                let input = self.search.clone();
                elements.push(search_box(top, false, input, cx));
            }
            if let Some(bottom) = layout::search_bottom(0) {
                let input = self.search.clone();
                elements.push(search_box(bottom, true, input, cx));
            }
            elements
        } else {
            Vec::new()
        };
        let snapshot = state.read(cx);
        let entries = snapshot.entries(level);
        let selected = snapshot.path.get(level).copied();
        // 这一列选中的行下面还有更深一层的展开列 → 它是「展开子菜单的父项」。
        // 编辑模式里要给它一层浅底高亮（和选中项的强调底色 + 描边区分开），
        // 不然展开子菜单后看不出是哪个父项展开的；普通菜单维持原来的行为。
        let has_deeper = snapshot.path.len() > level + 1;
        let editing = snapshot.edit_mode();
        // ✕ 二次确认状态：超时（或没在编辑）就清掉
        let cancel_armed = editing
            && self
                .cancel_armed_at
                .is_some_and(|at| at.elapsed() < CANCEL_CONFIRM_WINDOW);
        if !cancel_armed {
            self.cancel_armed_at = None;
        }
        let drag_source_ids = crate::menu_edit::source_ids(self.menu_index);
        let multi_selection: Vec<String> = if editing {
            crate::menu_edit::selection()
        } else {
            Vec::new()
        };
        let edit_hint = crate::menu_edit::hint_for(self.menu_index, level)
            .or_else(|| crate::menu_edit::external_hint_for(self.menu_index, level));

        // 能显示多少行、能滚多远
        let viewport = layout::row_viewport(level, card_height);
        let content = layout::content_height(entries);
        let max_scroll = (content - viewport).max(0.0);
        let scrollable = max_scroll > layout::SCROLL_EPS;
        let scroll = if scrollable {
            snapshot.scroll_of(level).clamp(0.0, max_scroll)
        } else {
            0.0
        };
        let has_more_above = scroll > 0.5;
        let has_more_below = scrollable && scroll < max_scroll - 0.5;
        let thumb = layout::scroll_thumb(viewport, content, scroll, max_scroll);
        let dragging = self.drag.is_some();

        // 每一段（多列符切出来的列）各画一条竖着的堆叠，共用一个滚动偏移：
        // 滚轮 / 滚动条滚的是整张卡片，几列一起上下走（和系统多列菜单一个感觉）。
        let groups = layout::groups(entries);
        // 每段自己的宽度（固定模式全都一样；自动模式按这一段的内容算），
        // 必须和 `popup::sync` 摆窗口用的是同一套口径，否则行会错位
        let widths = {
            let family = crate::theme::font_family();
            let system: &gpui::TextSystem = window.text_system();
            layout::column_widths_with(entries, &|text, size| {
                layout::measure_text(system, &family, size, text)
            })
        };
        // 记下这次量出来的列宽：编辑模式拖拽轮询（定时器里没有 Window）按它分列
        crate::menu_edit::cache_widths(self.menu_index, level, snapshot.revision, &widths);
        // 快捷栏贴在左边时，整片行区域往右让一条（贴右边则收窄行宽）
        let side_w = layout::tab_side_w(level);
        let shift_right = if side_w > 0.0
            && crate::settings::read(|settings| {
                matches!(settings.tab_bar.position, crate::settings::TabPosition::Left)
            }) {
            side_w
        } else {
            0.0
        };
        let mut stacks: Vec<AnyElement> = Vec::with_capacity(groups.len());
        let mut left = shift_right;
        for (group, &(start, end)) in groups.iter().enumerate() {
            let panel = widths.get(group).copied().unwrap_or_else(layout::panel_width);
            let slice = &entries[start..end];
            // 虚拟化：只渲染可见区间，n 再大也只画十几行
            let (first, last) = layout::visible_rows_in(slice, scroll, viewport);
            let top_of_first = layout::row_offset(slice, first);
            let last_column = group + 1 == groups.len();

            // 行的可用宽度：面板宽 - 滚动条热区（只有最后一列要扣）- 行的左右留白
            let stack_w = panel
                - if last_column && scrollable {
                    layout::SCROLLBAR_HIT_W
                } else {
                    0.0
                }
                - side_w;
            let row_w = (stack_w - 8.0 - 16.0).max(40.0);

            let mut stack = div()
                .absolute()
                .left(px(left))
                .w(px(stack_w))
                .top(px(top_of_first - scroll))
                .flex()
                .flex_col();
            for idx in first..last {
                let entry = &slice[idx];
                let row_idx = start + idx;
                stack = stack.child(match entry {
                    MenuEntry::Item(item) => {
                        let drag_source = drag_source_ids
                            .iter()
                            .any(|id| id == item.id.as_ref());
                        let drop = edit_hint
                            .as_ref()
                            .filter(|hint| hint.target_id == item.id.as_ref())
                            .map(|hint| hint.kind);
                        let multi_selected = multi_selection
                            .iter()
                            .any(|id| id.as_str() == item.id.as_ref());
                        let rename_input = self
                            .rename
                            .as_ref()
                            .filter(|rename| rename.id == item.id.as_ref())
                            .map(|rename| rename.input.clone());
                        row(
                            level,
                            row_idx,
                            item,
                            selected == Some(row_idx),
                            has_deeper && selected == Some(row_idx),
                            editing,
                            multi_selected,
                            drag_source,
                            drop,
                            rename_input,
                            row_w,
                            window,
                            cx,
                        )
                    }
                    MenuEntry::Separator(id) if editing => {
                        let id = id.to_string();
                        let drag_source = drag_source_ids.iter().any(|one| *one == id);
                        let multi_selected = multi_selection.iter().any(|one| *one == id);
                        let drop = edit_hint
                            .as_ref()
                            .filter(|hint| hint.target_id == id)
                            .map(|hint| hint.kind);
                        edit_separator_row(
                            level,
                            row_idx,
                            &id,
                            multi_selected,
                            drag_source,
                            drop,
                            cx,
                        )
                    }
                    MenuEntry::Separator(_) => separator(),
                    MenuEntry::Label { id, text } if editing => {
                        let id = id.to_string();
                        let drag_source = drag_source_ids.iter().any(|one| *one == id);
                        let multi_selected = multi_selection.iter().any(|one| *one == id);
                        let drop = edit_hint
                            .as_ref()
                            .filter(|hint| hint.target_id == id)
                            .map(|hint| hint.kind);
                        edit_label_row(
                            level,
                            row_idx,
                            &id,
                            text,
                            multi_selected,
                            drag_source,
                            drop,
                            cx,
                        )
                    }
                    MenuEntry::Label { text, .. } => label_row(text),
                    MenuEntry::ColumnBreak(_) => div().into_any_element(),
                });
            }
            stacks.push(stack.into_any_element());

            // 列与列之间那条细线（最后一列不画）：画在「这一段右边缘」和
            // 「下一段左边缘」的中间
            let next_left = left + panel + layout::COLUMN_GAP;
            if !last_column {
                stacks.push(
                    div()
                        .absolute()
                        .left(px(next_left - layout::COLUMN_GAP / 2.0))
                        .top(px(layout::row_top(level) - layout::chrome() + 4.0))
                        .w(px(1.))
                        .h(px((card_height - layout::row_top(level) - layout::row_bottom_edge(level) - 8.0)
                            .max(0.0)))
                        .bg(theme::border())
                        .into_any_element(),
                );
                // 编辑模式：多列符本身没有行高、看不见也点不着 —— 在列间缝里
                // 放一个可拖动 / 可右键的小把手（「⋮」），拖它 = 移动多列符
                if editing {
                    if let Some(MenuEntry::ColumnBreak(id)) = entries.get(end) {
                        let id = id.to_string();
                        let drag_source = drag_source_ids.iter().any(|one| *one == id);
                        let multi_selected = multi_selection.iter().any(|one| *one == id);
                        stacks.push(edit_column_break_handle(
                            level,
                            end,
                            &id,
                            left + panel + layout::COLUMN_GAP / 2.0,
                            multi_selected,
                            drag_source,
                            cx,
                        ));
                    }
                }
            }
            left = next_left;
        }

        // 卡片：白底 + 1px 描边（圆角交给窗口裁剪，见 win32::set_rounded_corners）。
        // 描边可以在设置里关掉 / 换色（见 `MenuSettings::menu_border`）；
        // 关掉时宽度也要跟着变 0，否则四周会空出一条没人画的边 ——
        // 这里的 1px 和 `layout::chrome()` 是同一个数。
        let mut card = div()
            .id(ElementId::Name(format!("menu-card-{level}").into()))
            .relative()
            .size_full()
            .bg(theme::surface_elevated())
            .when(layout::chrome() > 0.0, |card| {
                card.border_1().border_color(theme::border())
            })
            .overflow_hidden()
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                this.wheel(event, window, cx);
            }))
            // 编辑模式：从资源管理器 / 浏览器拖文件或网址进来，按最后松手位置插入
            .on_drop::<ExternalPaths>(cx.listener(
                |this, paths: &ExternalPaths, window, cx| {
                    this.drop_external(paths.paths().to_vec(), window, cx);
                },
            ))
            // 右键小窗开着（冻结状态）时，点主菜单**任何位置**都只收那个小窗：
            // 空白处、搜索框、顶栏都算。挂在卡片根上（size_full）才盖得住空白，
            // 以前挂在搜索框上，所以点空白处那个小窗一直赖着。
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    crate::popup::set_active_menu(this.menu_index, cx);
                    if crate::popup::is_frozen() {
                        crate::quick_menu::close(cx);
                    }
                }),
            )
            // 拖动滚动条时，指针几乎一定已经离开那条 12px 的滑轨了，
            // 所以 move / up 挂在铺满窗口的卡片上（父 hitbox 也在命中链里）。
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                // 指针一进这张卡片，就把它设成当前菜单（事件来自具体窗口，归属确定）
                crate::popup::set_active_menu(this.menu_index, cx);
                // 外部拖入（文件 / 网址）：跟着光标更新落点提示
                this.external_drag_move(event, window, cx);
                // 指针在卡片上动（行与行之间的留白也算）
                this.drag_move(event, cx);
                // 编辑模式拖菜单项（按全局光标算跨列落点）
                this.edit_drag_move(event, window, cx);
                // 停在空白处 → 把这一列往下的展开收掉，别挡着右边一列
                this.blank_move(cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.end_drag(cx);
                    this.edit_drag_finish(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| this.end_drag(cx)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .top(px(layout::row_top(level) - layout::chrome()))
                    .h(px(viewport))
                    .overflow_hidden()
                    .children(stacks),
            );

        // 搜索框（只在第一列、且设置里开了它的时候）：顶一条或底一条
        let query = snapshot.query().to_string();
        card = card.children(search_elements);

        // 什么都没有（搜出来是空的）：给一句提示，别留一张空白卡片
        if entries.is_empty() && !query.trim().is_empty() {
            card = card.child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .top(px(layout::row_top(level)))
                    .h(px(layout::row_height()))
                    .flex()
                    .items_center()
                    .px(px(12.0))
                    .text_size(theme::fs(11.0))
                    .text_color(theme::text_tertiary())
                    .child(crate::i18n::t("没有匹配的项")),
            );
        }

        // 顶部 / 底部还有隐藏条目时，画个可点的三角箭头
        if has_more_above {
            card = card.child(arrow(level, true, cx));
        }
        if has_more_below {
            card = card.child(arrow(level, false, cx));
        }

        // 滚动条：滑轨 12px 热区 + 4px 滑块；放在最后画，才盖得住箭头右端。
        // `.occlude()` 很关键：GPUI 把「命中的每个 hitbox」都当目标，
        // 不挡住的话点滑块会顺带点中底下的菜单行（直接把菜单项执行了）。
        // 同理，遮挡之后卡片的 move/up 收不到事件了，所以滑轨自己也要挂一份。
        if let Some((thumb_top, thumb_h)) = thumb {
            card = card.child(
                div()
                    .id(ElementId::Name(format!("menu-scroll-{level}").into()))
                    .occlude()
                    .absolute()
                    .right(px(0.0))
                    .top(px(layout::row_top(level)))
                    .w(px(layout::SCROLLBAR_HIT_W))
                    .h(px(viewport))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            this.scrollbar_down(event, window, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                        this.drag_move(event, cx);
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _window, cx| this.end_drag(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _window, cx| this.end_drag(cx)),
                    )
                    .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                        this.wheel(event, window, cx);
                    }))
                    .child(
                        div()
                            .absolute()
                            .right(px(2.0))
                            .top(px(thumb_top))
                            .w(px(layout::SCROLLBAR_W))
                            .h(px(thumb_h))
                            .rounded(px(layout::SCROLLBAR_W / 2.0))
                            .bg(if dragging {
                                theme::accent_glow()
                            } else {
                                theme::scrollbar()
                            }),
                    ),
            );
        }
        // 浮在菜单边上的快捷栏：**不占内容位置**，盖在边缘
        if level == 0 {
            let tab_bar = crate::settings::read(|settings| settings.tab_bar.clone());
            // 右键菜单 / 托盘菜单不画快捷栏（它们连搜索框都没有）
            if tab_bar.enabled && crate::layout::is_full_menu() {
                card = card.child(tab_strip(
                    &tab_bar,
                    viewport,
                    &state,
                    self.menu_index,
                    self.hwnd,
                    cx,
                ));
            }
        }
        // 编辑模式标题栏：单独占最上面一行（高度由 layout::EDIT_BAR_H 预留），
        // 左侧提示 + 右侧 ✕ 取消 / ✓ 完成（不再浮在底部盖住最后一项）
        if editing && level == 0 && crate::layout::is_full_menu() {
            let viewport_w = f32::from(window.viewport_size().width);
            card = card.child(edit_title_bar(
                self.hwnd,
                cancel_armed,
                self.title_hovered,
                viewport_w,
                window,
                cx,
            ));
        } else if !editing {
            self.title_hovered = false;
        }
        // 拖入文件后的二选一弹层：完整路径 / 裸文件名（盖在整列上面）
        if let Some(pending) = self.pending_drop.as_ref() {
            let files: Vec<std::path::PathBuf> = pending
                .paths
                .iter()
                .filter(|path| path.is_file() || path.is_dir())
                .cloned()
                .collect();
            if files.is_empty() {
                self.pending_drop = None;
            } else {
                card = card.child(drop_choice_overlay(&files, cx));
            }
        }
        card
    }
}

/// 拖文件进编辑菜单后，问「运行程序」那一栏填完整路径还是只填文件名。
fn drop_choice_overlay(
    files: &[std::path::PathBuf],
    cx: &Context<ColumnView>,
) -> AnyElement {
    let count = files.len();
    let names: Vec<String> = files
        .iter()
        .take(3)
        .map(|path| crate::tree_view::drop_label(path))
        .collect();
    let mut title = names.join("、");
    if count > names.len() {
        title.push_str(" 等");
    }
    let headline = if crate::i18n::is_english() {
        format!("Dropped {count}: {title} — what goes in \"Run program\"?")
    } else {
        format!("拖进来 {count} 项：{title}\n「运行程序」那一栏填什么？")
    };
    div()
        .id(ElementId::Name("menu-drop-choice".into()))
        .occlude()
        .absolute()
        .left_0()
        .top_0()
        .size_full()
        .px(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x000000aa))
        .child(
            div()
                .w_full()
                .max_w(px(380.0))
                .p(px(12.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(theme::accent())
                .bg(theme::surface_elevated())
                .flex()
                .flex_col()
                .gap(px(7.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(19.0))
                        .text_color(theme::text_primary())
                        .child(headline),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(15.0))
                        .text_color(theme::ui_text_tertiary())
                        .child(crate::i18n::t(
                            "完整路径最省事；只填文件名的话跟着 PATH 走，换了机器可能找不到。文件夹一律用完整路径。",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap(px(6.0))
                        .child(crate::settings_ui::ghost_button(
                            crate::i18n::t("取消"),
                            cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.pending_drop = None;
                                cx.notify();
                            }),
                        ))
                        .child(crate::settings_ui::ghost_button(
                            crate::i18n::t("只填文件名"),
                            cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.apply_pending_drop(false, cx);
                            }),
                        ))
                        .child(crate::settings_ui::primary_button(
                            crate::i18n::t("完整路径"),
                            cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.apply_pending_drop(true, cx);
                            }),
                        )),
                ),
        )
        .into_any_element()
}

/// 编辑模式顶部标题栏：提示 + 取消（✕ 需二次确认，还原进入前的菜单）/ 确定（✓ 保留并退出）。
/// 按住标题栏空白处可拖动移动整个菜单（走系统拖动，停稳后校正菜单原点、子列跟着走）。
/// 线性铅笔图标（内嵌的 `icons/edit.svg`，16px 网格、1.4 描边、跟 currentColor 走）。
fn edit_pencil_icon(size: f32, color: gpui::Rgba) -> AnyElement {
    gpui::svg()
        .path("icons/edit.svg")
        .size(px(size))
        .flex_none()
        .text_color(color)
        .into_any_element()
}

/// 编辑模式顶部标题栏：提示文案 + ✕ 取消（二次确认）/ ✓ 确定；按住标题栏可拖动整个菜单。
///
/// 标题太长被截断时，鼠标停在标题栏上弹一张小卡显示完整内容。
fn edit_title_bar(
    hwnd: Option<isize>,
    cancel_armed: bool,
    hovered: bool,
    viewport_w: f32,
    window: &Window,
    cx: &Context<ColumnView>,
) -> AnyElement {
    let icon_button = |id: &'static str, glyph: &'static str, primary: bool, danger: bool| {
        div()
            .id(ElementId::Name(format!("menu-edit-{id}").into()))
            .occlude()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(20.0))
            .rounded(px(5.0))
            .cursor_pointer()
            .text_size(px(11.0))
            .when(danger, |button| {
                button
                    .bg(theme::danger())
                    .text_color(theme::text_on_accent())
                    .hover(|style| style.opacity(0.88))
            })
            .when(primary, |button| {
                button
                    .bg(theme::accent())
                    .text_color(theme::text_on_accent())
                    .hover(|style| style.opacity(0.88))
            })
            .when(!primary && !danger, |button| {
                button
                    .bg(theme::surface_elevated())
                    .text_color(theme::text_secondary())
                    .hover(|style| style.bg(theme::row_selected()))
            })
            // 按钮自己吃掉按下事件，别冒泡到标题栏触发「拖动窗口」
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                }),
            )
            .child(glyph)
    };
    let selected_count = crate::menu_edit::selected_count();
    // 标题栏左侧：取消确认时是警示三角（文字字形够用），平时是线性铅笔图标
    // （和菜单/设置页的图标同一套线条风格，不再用「✎」这种跟 UI 不搭的字形）
    let (text, text_color) = if cancel_armed {
        (
            crate::i18n::t("再点一次 ✕ 将不保存已更改内容").to_string(),
            theme::danger(),
        )
    } else if selected_count > 1 {
        (
            format!(
                "{} {} {} · {}",
                crate::i18n::t("已选"),
                selected_count,
                crate::i18n::t("项"),
                crate::i18n::t("拖动批量移动 / 右键或 Delete 批量删除"),
            ),
            theme::accent(),
        )
    } else {
        let hidden_count = crate::settings::hidden_item_count();
        let hidden_shown = crate::menu_edit::hidden_shown();
        let title = if hidden_count > 0 || hidden_shown {
            format!(
                "{} · {} {hidden_count} · {}",
                crate::i18n::t("编辑模式"),
                crate::i18n::t("隐藏项"),
                if hidden_shown {
                    crate::i18n::t("按 H 隐藏")
                } else {
                    crate::i18n::t("按 H 显示")
                }
            )
        } else {
            crate::i18n::t("编辑模式 · 拖动调整布局 · Ctrl+点击多选").to_string()
        };
        (title, theme::text_primary())
    };
    // 标题栏里除文字以外的占位：左右各 4 的外边距 + 左右各 8 的内边距 + 铅笔 13
    // + 两颗 20 的按钮 + 三个 6 的间隙。文字比这宽就是被截断了 → 悬停显示全文。
    let fixed = 8.0 + 16.0 + 13.0 + 20.0 + 20.0 + 18.0 + if cancel_armed { 4.0 } else { 0.0 };
    let available = (viewport_w - fixed).max(24.0);
    let family = theme::font_family();
    let text_w = layout::measure_text(window.text_system(), &family, 11.5, &text);
    let truncated = text_w > available + 0.5;
    let tooltip_overlay = div()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .top(px(layout::EDIT_BAR_H - 1.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(theme::surface_elevated())
        .border_1()
        .border_color(theme::border_strong())
        .text_size(px(11.5))
        .text_color(theme::text_primary())
        .child(text.clone());
    div()
        .id(ElementId::Name("menu-edit-titlebar".into()))
        .occlude()
        .absolute()
        .left(px(4.0))
        .right(px(4.0))
        .top(px(layout::chrome() + 2.0))
        .h(px(layout::EDIT_BAR_H - 4.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .rounded(px(6.0))
        .bg(theme::surface_hover())
        .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
            if this.title_hovered != *hovered {
                this.title_hovered = *hovered;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.cancel_armed_at = None;
                // 按住标题栏 = 移动整个菜单窗口。
                //
                // 不用 `start_system_drag`（SC_MOUSEMOVE 是「不用按着键也跟着鼠标走」，
                // 松手后窗口还会追着光标再跳到下一次点击才停）：这里直接轮询左键 +
                // 光标位置，按位移搬窗口；松手后再把菜单原点校正过去，子列由 sync 跟着搬。
                let Some(hwnd) = hwnd else {
                    return;
                };
                let (cx0, cy0) = crate::win32::cursor_position();
                let Some((left, top, _, _)) = crate::win32::window_rect(hwnd) else {
                    return;
                };
                let task = cx.spawn(async move |_this, cx| {
                    let mut last = (left, top);
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(8))
                            .await;
                        if !crate::win32::window_alive(hwnd) {
                            return;
                        }
                        if !crate::win32::left_button_down() {
                            break;
                        }
                        let (nx, ny) = crate::win32::cursor_position();
                        let target = (left + (nx - cx0), top + (ny - cy0));
                        if target != last {
                            crate::win32::move_window(hwnd, target.0, target.1);
                            last = target;
                        }
                    }
                    // 松手：按窗口的真实位置校正菜单原点（sync 会把子菜单一起摆到新位置）
                    let _ = cx.update(|app| crate::popup::rebase_origin(hwnd, app));
                });
                task.detach();
            }),
        )
        .when(cancel_armed, |bar| {
            bar.child(
                div()
                    .flex_none()
                    .text_size(px(11.0))
                    .text_color(theme::danger())
                    .child("⚠"),
            )
        })
        .when(!cancel_armed, |bar| {
            bar.child(edit_pencil_icon(13.0, theme::accent()))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(11.5))
                .text_color(text_color)
                .child(text),
        )
        .child(
            icon_button("cancel", "✕", false, cancel_armed).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    let now = std::time::Instant::now();
                    let armed = this
                        .cancel_armed_at
                        .is_some_and(|at| now.duration_since(at) < CANCEL_CONFIRM_WINDOW);
                    if armed {
                        this.cancel_armed_at = None;
                        crate::popup::cancel_edit_mode(cx);
                    } else {
                        // 第一次点 ✕：只进入二次确认状态，提示这一下会丢弃未保存的更改
                        this.cancel_armed_at = Some(now);
                    }
                    window.refresh();
                    cx.notify();
                },
            )),
        )
        .child(
            icon_button("confirm", "✓", true, false).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.cancel_armed_at = None;
                    crate::popup::confirm_edit_mode(cx);
                    window.refresh();
                    cx.notify();
                },
            )),
        )
        .when(truncated && hovered, |bar| bar.child(tooltip_overlay))
        .into_any_element()
}

// 菜单边缘那条浮层快捷栏（置顶 / 明暗 / 设置 / 收藏）。
//
// 全部 `.occlude()`：不挡住的话，点按钮会同时命中底下那一行，直接执行菜单项。
thread_local! {
    /// 快捷栏上鼠标停在哪个按钮（用来弹名字）
    static TAB_HOVER: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn tab_strip(
    tab_bar: &crate::settings::TabBar,
    viewport: f32,
    state: &Entity<crate::state::MenuState>,
    menu_index: usize,
    hwnd: Option<isize>,
    cx: &Context<ColumnView>,
) -> AnyElement {
    use crate::settings::TabPosition;

    let level = 0;
    let pinned = crate::popup::pinned_of(menu_index, cx);
    if std::env::var_os("GPUI_MENU_DEBUG_PIN").is_some() {
        eprintln!(
            "[pin-render] 列窗口 menu_index={menu_index} pinned={pinned} 当前={}",
            crate::popup::debug_active_index(cx)
        );
    }
    let dark = crate::theme::palette().dark;
    // 只支持顶部 / 底部；老配置里存的左右侧按底部处理
    let vertical = false;

    let mut strip = div()
        .id(ElementId::Name("menu-tab-strip".into()))
        .occlude()
        // 按住快捷栏拖动 = 把菜单挪个位置（和拖标题栏一个味道）
        .on_mouse_down(gpui::MouseButton::Left, move |_event, _window, cx| {
            let Some(hwnd) = hwnd else {
                return;
            };
            crate::win32::start_system_drag(hwnd, crate::win32::HT_CAPTION);
            // `start_system_drag` 是 PostMessage，**立刻返回**（窗口还没动）。
            // 所以不能马上读位置 —— 那样拿到的还是旧坐标。这里轮询等它停下来
            // （连续两次位置一样 = 停稳了），再把原点校正过去。
            let task = cx.spawn(async move |cx| {
                let mut last: Option<(i32, i32)> = None;
                for _ in 0..40 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(90))
                        .await;
                    let Some(now) = crate::win32::client_origin(hwnd) else {
                        return;
                    };
                    if last == Some(now) {
                        let _ = cx.update(|cx| crate::popup::rebase_origin(hwnd, cx));
                        return;
                    }
                    last = Some(now);
                }
                let _ = cx.update(|cx| crate::popup::rebase_origin(hwnd, cx));
            });
            // 任务(detach)自己跑完，不需要保存句柄
            task.detach();
        })
        .absolute()
        .flex()
        .gap(px(3.))
        .px(px(4.))
        .bg(theme::surface_elevated())
        .border_color(theme::border())
        .when(vertical, |style| style.flex_col().py(px(4.)).border_r_1())
        .when(!vertical, |style| style.flex_row().py(px(2.)).border_b_1());

    // 占位模式：贴在边上的一条**独立带子**，行区域已经由 layout 让开了
    strip = match tab_bar.position {
        TabPosition::Top => strip
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(layout::TAB_H))
            .items_center(),
        TabPosition::Bottom => strip
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(layout::TAB_H))
            .items_center(),
        // 左右侧已废弃：老配置一律当底部，免得菜单里留一条竖带
        TabPosition::Left | TabPosition::Right => strip
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(layout::TAB_H))
            .items_center(),
    };

    let mut button = |id: &'static str,
                      icon: &'static str,
                      tip: &'static str,
                      active: bool,
                      on_click: Box<dyn Fn(&mut gpui::App)>|
     -> AnyElement {
        let hovered = TAB_HOVER.with(|slot| slot.borrow().as_str() == id);
        let mut element = div()
            .id(ElementId::Name(format!("tab-btn-{id}").into()))
            .occlude()

            .w(px(19.))
            .h(px(19.))
            .on_hover(cx.listener(move |_this, over: &bool, _window, cx| {
                if *over {
                    // 停够 400ms 才弹，鼠标扫过去不该闪一下提示
                    crate::hint::show_tip_delayed(cx, crate::i18n::t(tip), 400);
                } else {
                    crate::hint::hide();
                }
            }))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .when(active, |style| style.bg(theme::accent_soft()))
            .hover(|style| style.bg(theme::surface_hover()))
            .child(
                gpui::svg()
                    .path(icon)
                    .size(px(12.))
                    .flex_none()
                    .text_color(if active {
                        theme::accent()
                    } else {
                        theme::ui_text_secondary()
                    }),
            )
            ;
        element = element.on_click(cx.listener(move |_this, _: &gpui::ClickEvent, window, cx| {
            cx.stop_propagation();
            on_click(cx);
            window.refresh();
            cx.notify();
        }));
        element.into_any_element()
    };

    if tab_bar.pin {
        strip = strip.child(button(
            "tab-pin",
            "icons/pin.svg",
            "置顶",
            pinned,
            Box::new(move |cx| {
                let next = !crate::popup::pinned_of(menu_index, cx);
                // 先按光标/事件把「当前菜单」对齐到这张，再改它自己的置顶
                crate::popup::set_active_menu(menu_index, cx);
                crate::popup::set_pinned(next, cx);
            }),
        ));
    }
    if tab_bar.theme {
        strip = strip.child(button(
            "tab-theme",
            "icons/theme.svg",
            "明暗",
            dark,
            Box::new(|cx| {
                crate::settings::update(cx, |settings| {
                    settings.theme_mode = if theme::palette().dark {
                        crate::settings::ThemeMode::Light
                    } else {
                        crate::settings::ThemeMode::Dark
                    };
                });
                crate::settings::reapply_theme();
            }),
        ));
    }
    if tab_bar.favorites {
        let showing_favorites = state.read(cx).favorites_only();
        strip = strip.child(button(
            "tab-favorite",
            "icons/star.svg",
            "收藏",
            showing_favorites,
            Box::new({
                let state = state.clone();
                move |cx| {
                    // 和搜索框一个思路：在整棵菜单里筛，只留收藏的那些
                    let changed = state.update(cx, |state, cx| {
                        let next = !state.favorites_only();
                        let changed = state.set_favorites_only(next);
                        cx.notify();
                        changed
                    });
                    if changed {
                        crate::popup::sync(cx);
                    }
                }
            }),
        ));
    }
    if tab_bar.settings {
        strip = strip.child(button(
            "tab-settings",
            "icons/gear.svg",
            "设置",
            false,
            Box::new(|cx| {
                crate::popup::close_all(cx);
                crate::settings_ui::open(cx);
            }),
        ));
    }

    strip.into_any_element()
}

/// 第一列顶上 / 底下那条搜索框。
///
/// 是一个**真的输入框**（`text_input::TextInput` 实体）：
/// - 文字/中文输入法都由它自己接，输入一变就写进 `MenuState::query` 重新筛；
/// - 点一下就能定位光标（以前那版是个「长得像输入框」的 div，点了没反应、也打不了字）。
fn search_box(
    offset: f32,
    at_bottom: bool,
    input: gpui::Entity<crate::text_input::TextInput>,
    cx: &mut Context<ColumnView>,
) -> AnyElement {
    let focus = input.read(cx).focus_handle(cx);
    let mut boxed = div()
        .absolute()
        .left(px(6.0))
        .right(px(6.0))
        .h(px(layout::SEARCH_H - 6.0))
        .px(px(7.0))
        .flex()
        .items_center()
        .rounded(px(5.0))
        .bg(theme::surface_sunken())
        .border_1()
        .border_color(theme::border_strong());
    boxed = if at_bottom {
        boxed.bottom(px(offset))
    } else {
        boxed.top(px(offset))
    };
    boxed
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .child(input),
        )
        // 点搜索框 = 要打字：留在这扇窗里输入（不跳去极简搜索框，太割裂）。
        //
        // 输入法在这一层始终不稳，原因是菜单窗口是 TOPMOST + NOACTIVATE：
        // 1) NOACTIVATE → 系统不让 IME 挂上来（中文打不出来 / 组字状态拿不到）
        // 2) TOPMOST   → 候选窗也是置顶层，被菜单压住
        // 所以这里做三件事：解除 NOACTIVATE、走 GPUI 的窗口激活、进「搜索输入模式」
        // （模式生效时菜单整体退到普通层，见 popup::apply_search_ime_layers）。
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, _event: &MouseDownEvent, window, cx| {
                if let Some(hwnd) = crate::win32::hwnd_of(window) {
                    crate::win32::set_no_activate(hwnd, false);
                }
                crate::popup::set_search_ime_mode(true);
                // **绝不调用 `window.activate_window()`**：gpui 的 activate() 里
                // 会 `set_window_placement()`（把窗口摆回它记着的创建位置），
                // 我们这套窗口是池化 + 手动 SetWindowPos 摆的，gpui 记的位置
                // 根本不对 —— 一激活就跳走（第一次点搜索框必跳左上角，
                // 甚至整个菜单都跑位）。
                // 只做系统层：解除 NOACTIVATE + 抢前台，不惊动 gpui 的布局。
                if let Some(hwnd) = crate::win32::hwnd_of(window) {
                    crate::win32::set_no_activate(hwnd, false);
                    crate::win32::set_foreground(hwnd);
                }
                window.focus(&focus, cx);
                crate::popup::schedule_reassert(cx);
                cx.notify();
            }),
        )
                .into_any_element()
}

/// 顶部/底部的三角箭头（压在卡片边缘，只占 12px，不挡文字）。
/// 点一下滚一页。`.occlude()` 让箭头吃掉点击，不会穿透到下面那一行。
fn arrow(level: usize, up: bool, cx: &Context<ColumnView>) -> AnyElement {
    let name = if up {
        "menu-arrow-up"
    } else {
        "menu-arrow-down"
    };
    let base = div()
        .id(ElementId::Name(format!("{name}-{level}").into()))
        .occlude()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .h(px(layout::ARROW_H))
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::surface_elevated())
        .text_color(theme::text_secondary())
        .cursor_pointer()
        .hover(|style| style.bg(theme::surface_hover()))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.page(if up { -1.0 } else { 1.0 }, window, cx);
        }));
    let base = if up {
        base.top(px(layout::chrome()))
    } else {
        base.bottom(px(layout::chrome()))
    };
    // 用内嵌 svg 而不是 ▲ / ▼ 字符：字号小的时候字符会被字体的行高截掉半截，
    // 在 2 倍缩放的屏幕上尤其明显（看着像一小块被裁掉的灰点）。
    base.child(
        svg()
            .path(if up {
                "icons/arrow-up.svg"
            } else {
                "icons/arrow-down.svg"
            })
            .w(px(12.0))
            .h(px(12.0))
            .flex_none()
            .text_color(theme::text_secondary()),
    )
    .into_any_element()
}

fn row(
    level: usize,
    idx: usize,
    item: &MenuItem,
    highlighted: bool,
    expanded_parent: bool,
    editing: bool,
    multi_selected: bool,
    drag_source: bool,
    drop: Option<DropKind>,
    rename_input: Option<gpui::Entity<crate::text_input::TextInput>>,
    row_w: f32,
    window: &Window,
    cx: &Context<ColumnView>,
) -> AnyElement {
    // 悬停提示按 id 找设置，闭包里得要一份自己的
    let tip_id = item.id.to_string();
    let tip_id_nudged = tip_id.clone();
    let mut row = div()
        .id(ElementId::Name(format!("menu-row-{level}-{idx}").into()))
        .flex()
        .items_center()
        .gap_2()
        .h(px(layout::row_height()))
        .mx(px(4.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .cursor_pointer()
        // 编辑模式：选中项 = accent_soft + 强调描边；子菜单展开着的父项 = 更淡的浅底
        // （expanded_parent，和选中项区分开；以前编辑模式里父项完全没底色）。
        // 普通菜单维持原样：当前展开路径 / 悬停高亮统一用 row_selected。
        .bg(if drop == Some(DropKind::Into) {
            theme::accent_soft()
        } else if editing {
            if expanded_parent {
                theme::row_parent()
            } else if multi_selected {
                theme::accent_soft()
            } else {
                rgba(0x00000000)
            }
        } else if highlighted {
            theme::row_selected()
        } else {
            rgba(0x00000000)
        })
        .when(
            multi_selected && drop != Some(DropKind::Into),
            |style| style.border_1().border_color(theme::accent()),
        )
        .when(drop == Some(DropKind::Into), |style| {
            style.border_1().border_color(theme::accent())
        })
        .when(drop == Some(DropKind::Before), |style| {
            style.border_t_2().border_color(theme::accent())
        })
        .when(drop == Some(DropKind::After), |style| {
            style.border_b_2().border_color(theme::accent())
        })
        .when(drag_source, |style| style.opacity(0.35))
        .when(editing && item.hidden, |style| style.opacity(0.5))
        .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
            if *hovered {
                this.hover(idx, cx);
                // 停一会儿弹一张说明卡片（内容 / 延迟都在设置里，可以整体关掉）
                if !editing {
                    crate::tooltip::schedule(cx, &tip_id);
                }
            } else {
                this.cancel_hover(idx, cx);
                crate::tooltip::cancel(cx, &tip_id);
            }
        }))
        // enter 事件偶尔会漏（比如菜单正好在光标底下弹出来）：
        // 鼠标在行里动了就补一次，`nudge` 只在「什么都没在等」时才真的排一次
        .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _window, cx| {
            // 覆盖「enter 漏了」的情况：指针在行内动，说明它确实在这一行上
            this.hover(idx, cx);
            if !editing {
                crate::tooltip::nudge(cx, &tip_id_nudged);
            }
        }))
        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            this.click(idx, event, window, cx);
        }))
        // 修饰键 + 左键 / 鼠标中键：直接执行右键菜单里的某一条（设置里配）
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                // 编辑模式：按下只记起点（拖动调布局），不执行任何快捷键命令
                if editing {
                    this.edit_press(idx, event.position, cx);
                    return;
                }
                // 这一项单独配置了「按住键点击」：命中就走单独设置的功能项；
                // 没命中时看「共存模式」—— 开着就继续走全局修饰键点击，关掉就什么都不做
                match this.fire_custom_click(idx, cx) {
                    CustomClick::Hit => return,
                    CustomClick::Miss
                        if !crate::settings::read(|settings| settings.click_coexist) =>
                    {
                        return;
                    }
                    _ => {}
                }
                let command = crate::settings::read(|settings| {
                    let shortcuts = &settings.ctx_shortcuts;
                    if event.modifiers.control {
                        shortcuts.ctrl.clone()
                    } else if event.modifiers.shift {
                        shortcuts.shift.clone()
                    } else if event.modifiers.alt {
                        shortcuts.alt.clone()
                    } else {
                        String::new()
                    }
                });
                this.fire_ctx_shortcut(idx, command, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                // 单独配置了按住键点击的项：中键直接点 = 按写有中键的那条绑定触发；
                // 没命中时共存模式开着就继续走全局中键，关掉则什么都不做
                match this.fire_custom_mouse_click(idx, 4, cx) {
                    Some(true) => return,
                    Some(false)
                        if !crate::settings::read(|settings| settings.click_coexist) =>
                    {
                        return;
                    }
                    _ => {}
                }
                let command = crate::settings::read(|settings| settings.ctx_shortcuts.middle.clone());
                this.fire_ctx_shortcut(idx, command, cx);
            }),
        )
        // 鼠标侧键（XButton1 / XButton2）：写了对应侧键绑定的单独设置项直接触发
        .on_mouse_down(
            MouseButton::Navigate(gpui::NavigationDirection::Back),
            cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                if !this.state.read(cx).edit_mode() {
                    this.fire_custom_mouse_click(idx, 5, cx);
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Navigate(gpui::NavigationDirection::Forward),
            cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                if !this.state.read(cx).edit_mode() {
                    this.fire_custom_mouse_click(idx, 6, cx);
                }
            }),
        )
        // 右键：弹这一项的快捷操作（编辑 / 隐藏 / 删除 …）；
        // 如果这一项单独配置了「右键」的按住键点击绑定，右键优先按绑定执行
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                if !this.state.read(cx).edit_mode()
                    && this.fire_custom_mouse_click(idx, 2, cx) == Some(true)
                {
                    return;
                }
                this.context(idx, cx);
            }),
        );

    let badge_size = layout::badge_size();
    if let Some(badge) = &item.badge {
        // 图标位：字符/emoji 直接画（带个浅底小方块），`.svg` / `.ico` / `.png` 这类当图片画
        let image = crate::icon::is_image(badge);
        row = row.child(
            div()
                .w(px(badge_size))
                .h(px(badge_size))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(!image, |style| {
                    style.rounded(px(4.0)).bg(theme::badge_fill())
                })
                .child(crate::icon::render(
                    badge,
                    badge_size,
                    theme::text_secondary(),
                )),
        );
    }

    // 加速键和名称挨在一起（用文字之间的间距，不再吃行的大 gap）
    const ACCEL_GAP: f32 = 3.0;
    // 宽度跟着字号走：字号调大时一个字母也会变宽
    let accel_size = f32::from(theme::fs(10.5));
    let accel_w = accel_size + 4.0;
    let mut lead = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(ACCEL_GAP));

    if let Some(accel) = &item.accel {
        // 加速键：紧贴名称左侧，底下一道细线（系统菜单的老写法），颜色可单独配
        lead = lead.child(
            div()
                .flex_none()
                .w(px(accel_w))
                .flex()
                .items_center()
                .justify_center()
                .pb(px(1.0))
                .border_b_1()
                .border_color(theme::accel_underline())
                .text_size(px(accel_size))
                .font_family(theme::font_family())
                .text_color(theme::accel_text())
                .child(accel.to_string()),
        );
    }

    // 标签能用多宽：扣掉图标位 / 加速键 / 快捷键 / 箭头占的地方（gap 是 8）
    //
    // 备注不在这里画：它只是给自己看的备忘，挤在行尾反而把名称压短了
    // （现在进了悬停提示，见 tooltip）。
    const GAP: f32 = 8.0;
    let family = theme::font_family();
    let label_size = f32::from(theme::fs(13.0));
    let mut avail = row_w;
    if item.badge.is_some() {
        avail -= badge_size + GAP;
    }
    if item.accel.is_some() {
        avail -= accel_w + ACCEL_GAP;
    }
    if let Some(shortcut) = &item.shortcut {
        avail -= text_width(window, &family, f32::from(theme::fs(11.5)), shortcut) + GAP;
    }
    if item.has_children() {
        avail -= text_width(window, &family, label_size, "›") + GAP;
    }
    if let Some(input) = rename_input {
        // 原地重命名：名称位置换成输入框；Enter 提交、Esc 取消、点别处失焦也提交
        lead = lead.child(
            div()
                .id(ElementId::Name(format!("rename-input-{}", item.id).into()))
                .flex_1()
                .min_w_0()
                .h(px(22.0))
                .px(px(4.0))
                .ml(px(-4.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .bg(theme::surface())
                .border_1()
                .border_color(theme::accent())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                    }),
                )
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                    match event.keystroke.key.as_str() {
                        "enter" | "return" => {
                            cx.stop_propagation();
                            this.finish_rename_inline(true, cx);
                        }
                        "escape" | "esc" => {
                            cx.stop_propagation();
                            this.finish_rename_inline(false, cx);
                        }
                        _ => {}
                    }
                }))
                .on_click(cx.listener(|this, event: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    let clicks = match event {
                        ClickEvent::Mouse(mouse) => mouse.up.click_count,
                        ClickEvent::Touch(touch) => touch.tap_count,
                        ClickEvent::Keyboard(_) => 1,
                    };
                    if clicks >= 2 {
                        // 已经选中时双击进的是改名：第二下双击仍然打开编辑窗口
                        if let Some(rename) = this.rename.as_ref() {
                            let id = rename.id.clone();
                            this.finish_rename_inline(false, cx);
                            crate::item_editor::open(&id, cx);
                        }
                    }
                }))
                .child(input),
        );
    } else {
        let label = fit_label(window, &family, label_size, &item.label, avail);
        lead = lead.child(
            // 文字比列宽长就省略号截断
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .text_size(px(label_size))
                .font_family(family.clone())
                .text_color(theme::text_primary())
                .child(label),
        );
    }

    row = row.child(lead);

    // 编辑模式里被隐藏的项：灰着显示 + 一颗「已隐藏」小签，方便右键「重新显示」
    if editing && item.hidden {
        row = row.child(
            div()
                .flex_none()
                .px(px(4.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(theme::badge_fill())
                .text_size(px(9.5))
                .text_color(theme::ui_text_tertiary())
                .child(crate::i18n::t("已隐藏")),
        );
    }

    if let Some(shortcut) = &item.shortcut {
        row = row.child(
            div()
                .flex_none()
                .text_size(theme::fs(11.5))
                .font_family(theme::font_family())
                .text_color(theme::text_secondary())
                .child(shortcut.clone()),
        );
    }

    if item.has_children() {
        row = row.child(
            div()
                .flex_none()
                .text_size(theme::fs(13.0))
                .font_family(theme::font_family())
                .text_color(theme::text_secondary())
                .child("›"),
        );
    }

    row.into_any_element()
}

/// 量一段文字在当前字体下有多宽。
///
/// 逐字累加 `advance`（而不是靠 `text_ellipsis()`）：gpui 的文本省略号只在
/// 「测量时就知道确切宽度」的情况下才生效，而 flex 里量的是内容宽度，
/// 结果就是文字被卡片硬裁掉、没有省略号。菜单的行宽是固定的，自己算更靠谱。
fn text_width(window: &Window, family: &gpui::SharedString, size: f32, text: &str) -> f32 {
    let text_system = window.text_system();
    let font = gpui::Font {
        family: family.clone(),
        features: Default::default(),
        fallbacks: None,
        weight: gpui::FontWeight::NORMAL,
        style: gpui::FontStyle::Normal,
    };
    let font_id = text_system.resolve_font(&font);
    text.chars()
        .map(|ch| {
            text_system
                .advance(font_id, px(size), ch)
                .map(|advance| f32::from(advance.width))
                .unwrap_or(0.0)
        })
        .sum()
}

/// 放不下就截断并补一个「…」。
fn fit_label(
    window: &Window,
    family: &gpui::SharedString,
    size: f32,
    label: &str,
    max_width: f32,
) -> String {
    if max_width <= 0.0 {
        return "…".to_string();
    }
    if text_width(window, family, size, label) <= max_width {
        return label.to_string();
    }
    let mut budget = max_width - text_width(window, family, size, "…");
    let mut out = String::new();
    for ch in label.chars() {
        let width = text_width(window, family, size, &ch.to_string());
        if width > budget {
            break;
        }
        budget -= width;
        out.push(ch);
    }
    out.push('…');
    out
}

/// 编辑模式下分隔线 / 分隔标记 / 多列符的外壳：可悬停高亮、可点选、可拖动、可右键，
/// 支持批量选择与落点提示（分隔线这些以前只是一行画死的 div，编辑模式里完全碰不到）。
fn edit_special_shell(
    level: usize,
    idx: usize,
    id: &str,
    height: f32,
    multi_selected: bool,
    drag_source: bool,
    drop: Option<DropKind>,
    cx: &Context<ColumnView>,
) -> gpui::Stateful<gpui::Div> {
    let press_id = id.to_string();
    div()
        .id(ElementId::Name(
            format!("menu-edit-special-{level}-{idx}").into(),
        ))
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(height))
        .mx(px(4.0))
        .px(px(10.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .bg(if drop == Some(DropKind::Into) || multi_selected {
            theme::accent_soft()
        } else {
            rgba(0x00000000)
        })
        .when(
            multi_selected && drop != Some(DropKind::Into),
            |style| style.border_1().border_color(theme::accent()),
        )
        .when(drop == Some(DropKind::Before), |style| {
            style.border_t_2().border_color(theme::accent())
        })
        .when(drop == Some(DropKind::After), |style| {
            style.border_b_2().border_color(theme::accent())
        })
        .when(drag_source, |style| style.opacity(0.35))
        .hover(|style| style.bg(theme::row_selected()))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                this.edit_press_entry(idx, press_id.clone(), event.position, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                this.context(idx, cx);
            }),
        )
        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            this.click(idx, event, window, cx);
        }))
}

/// 编辑模式下的分隔线：和普通菜单一样一条线，但整行可点选 / 可拖动。
fn edit_separator_row(
    level: usize,
    idx: usize,
    id: &str,
    multi_selected: bool,
    drag_source: bool,
    drop: Option<DropKind>,
    cx: &Context<ColumnView>,
) -> AnyElement {
    edit_special_shell(
        level,
        idx,
        id,
        layout::separator_height(),
        multi_selected,
        drag_source,
        drop,
        cx,
    )
    .child(
        div()
            .flex_1()
            .h(px(1.0))
            .bg(if multi_selected {
                theme::accent()
            } else {
                theme::separator()
            }),
    )
    .into_any_element()
}

/// 编辑模式下的分隔标记（分组标题）：可点选 / 可拖动，双击或右键「编辑」改文字。
fn edit_label_row(
    level: usize,
    idx: usize,
    id: &str,
    text: &gpui::SharedString,
    multi_selected: bool,
    drag_source: bool,
    drop: Option<DropKind>,
    cx: &Context<ColumnView>,
) -> AnyElement {
    edit_special_shell(
        level,
        idx,
        id,
        layout::label_height(),
        multi_selected,
        drag_source,
        drop,
        cx,
    )
    .child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(10.0))
            .text_color(if multi_selected {
                theme::accent()
            } else {
                theme::ui_text_tertiary()
            })
            .child(text.clone()),
    )
    .child(edit_pencil_icon(
        11.0,
        if multi_selected {
            theme::accent()
        } else {
            theme::ui_text_tertiary()
        },
    ))
    .into_any_element()
}

/// 编辑模式下多列符的把手：长在两列之间的缝隙里（「⋮」），拖它 = 移动多列符，
/// 右键 = 编辑菜单（删除 / 添加等）。
fn edit_column_break_handle(
    level: usize,
    idx: usize,
    id: &str,
    center_x: f32,
    multi_selected: bool,
    drag_source: bool,
    cx: &Context<ColumnView>,
) -> AnyElement {
    let press_id = id.to_string();
    div()
        .id(ElementId::Name(
            format!("menu-edit-colbreak-{level}-{idx}").into(),
        ))
        .occlude()
        .absolute()
        .left(px(center_x - 7.0))
        .top(px(layout::row_top(level) + 6.0))
        .w(px(14.0))
        .h(px(30.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .bg(if multi_selected {
            theme::accent_soft()
        } else {
            theme::surface_hover()
        })
        .border_1()
        .border_color(if multi_selected {
            theme::accent()
        } else {
            theme::border_strong()
        })
        .cursor_pointer()
        .when(drag_source, |style| style.opacity(0.35))
        .hover(|style| style.bg(theme::row_selected()))
        .text_size(px(11.0))
        .text_color(theme::ui_text_secondary())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                this.edit_press_entry(idx, press_id.clone(), event.position, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                this.context(idx, cx);
            }),
        )
        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            this.click(idx, event, window, cx);
        }))
        .child("⋮")
        .into_any_element()
}

/// 「分隔标记」：一行小字分组标题（**不画尾线** —— 用户明确要求）。
fn label_row(text: &gpui::SharedString) -> AnyElement {
    div()
        .h(px(layout::label_height()))
        .flex()
        .items_center()
        .px(px(12.0))
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(px(10.0))
                .text_color(theme::ui_text_tertiary())
                .child(text.clone()),
        )
        .into_any_element()
}

fn separator() -> AnyElement {
    div()
        .h(px(layout::separator_height()))
        .flex()
        .items_center()
        .px(px(12.0))
        .child(div().h(px(1.0)).w_full().bg(theme::separator()))
        .into_any_element()
}
