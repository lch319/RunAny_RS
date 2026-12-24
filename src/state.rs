//! 菜单状态：菜单树 + 当前路径（每一层高亮的项）+ 每一列的滚动偏移。
//!
//! 视图（每一列一个窗口）只读它，事件处理完再调 `popup::sync()` 让窗口跟上。

use gpui::SharedString;

use crate::layout;
use crate::menu::{self, MenuEntry, MenuItem};
use crate::settings::{self, ActionStep};

pub struct MenuState {
    pub menu: Vec<MenuEntry>,
    /// 没被搜索框筛过的原始树（换搜索词时从这儿重新筛）
    base: Vec<MenuEntry>,
    /// 搜索框里的词（空串 = 没在搜）
    query: String,
    /// 只看收藏（快捷栏的 ⭐ 切换，跟搜索一样是「在整棵树里筛」）
    favorites_only: bool,
    /// 从根到「当前高亮项」的索引路径；`path.len()` == 应显示的列数
    pub path: Vec<usize>,
    /// 每一列的行区域滚动偏移（像素），长度与 `path` 一致
    pub scroll: Vec<f32>,
    /// 构建这棵树时的设置版本（设置一变就重建）
    pub revision: u64,
    /// 这棵树属于**哪套菜单配置**（「只看收藏」筛的时候要按它区分，
    /// 否则两套配置里同 id 的项会互相串）
    pub profile: String,
    /// 编辑模式（弹出菜单里直接拖动菜单项调整布局）。每次重新弹出回到关。
    pub edit: bool,
}

/// 按加速键之后该做什么。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AccelOutcome {
    /// 没有这一项
    None,
    /// 高亮了（同一颗键有多个候选时循环），等用户按回车
    SelectOnly,
    /// 唯一命中：直接展开 / 执行
    Activate,
}

impl MenuState {
    pub fn new(menu: Vec<MenuEntry>) -> Self {
        let mut state = Self {
            menu: menu.clone(),
            base: menu,
            query: String::new(),
            favorites_only: false,
            path: vec![0],
            scroll: vec![0.0],
            revision: settings::revision(),
            profile: String::new(),
            edit: false,
        };
        state.normalize();
        state
    }

    /// 现在是不是「编辑模式」（弹出菜单里直接拖菜单项调布局）。
    pub fn edit_mode(&self) -> bool {
        self.edit
    }

    pub fn set_edit_mode(&mut self, on: bool) {
        self.edit = on;
    }

    /// 进入编辑模式：
    ///
    /// 菜单改成完整菜单（不带搜索筛选 / 只用收藏 / 抓到的选中内容插项），
    /// 这样菜单里每一行都能对应回设置里的真实菜单项，拖动改完就是所见即所得。
    /// 当前展开的路径按项 id 尽量保住（正在某个子菜单里进编辑模式时不会跳回根）。
    pub fn enter_edit_mode(&mut self) {
        let ids = self.path_ids();
        // **只取设置里真实的菜单项**：不带「最近运行 / 抓到的选中内容 / 显示全部」
        // 这些临时条目（它们只是借用了原项的 id，拖它们会把另一处的原项挪走）。
        self.base = settings::menu_items_for_edit(crate::menu_edit::hidden_shown());
        self.menu = self.base.clone();
        self.query.clear();
        self.favorites_only = false;
        self.revision = settings::revision();
        self.edit = true;
        self.restore_path_ids(&ids);
    }

    /// 退出编辑模式时（尤其点「取消」还原了设置）按最新设置重收菜单树。
    /// 编辑模式里状态里的树是按每次改动收的，取消还原后要跟着换回原样。
    pub fn reload_after_edit(&mut self) {
        let ids = self.path_ids();
        self.base = settings::menu_items_for(None);
        self.menu = self.base.clone();
        self.revision = settings::revision();
        self.restore_path_ids(&ids);
    }

    /// 拖完一项、设置已经改过：按最新设置重新收菜单树，但不退出编辑模式。
    pub fn reload_for_edit(&mut self) {
        if !self.edit {
            return;
        }
        let ids = self.path_ids();
        self.base = settings::menu_items_for_edit(crate::menu_edit::hidden_shown());
        self.menu = self.base.clone();
        self.revision = settings::revision();
        self.restore_path_ids(&ids);
    }

    /// 当前展开路径上每一项的 id（按层，根 → 最深）。
    fn path_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for level in 0..self.path.len() {
            let idx = self.path[level];
            if let Some(item) = self.item_at(level, idx) {
                ids.push(item.id.to_string());
            }
        }
        ids
    }

    /// 按项 id 把展开路径摆回去（找不到就退到第一项）。
    ///
    /// `ids` 里某一层找不到时（那一项被删了 / 被拖到别处了）：如果它的父级还在、
    /// 还有子项，就**继续把这个子菜单开着**（落到第一个可选项），只收起那一层以下；
    /// 以前是直接 break → 在展开的子菜单里删掉/拖走当前项，整个子菜单就折叠了。
    fn restore_path_ids(&mut self, ids: &[String]) {
        let mut path: Vec<usize> = Vec::new();
        let mut scroll: Vec<f32> = Vec::new();
        {
            let mut current: &[MenuEntry] = &self.menu;
            for want in ids {
                let found = current.iter().position(|entry| {
                    entry
                        .item()
                        .map(|item| item.id.as_ref() == want.as_str())
                        .unwrap_or(false)
                });
                let Some(idx) = found else {
                    if !path.is_empty() {
                        // 父级还在展开：它还有可选项就留在展开状态
                        if let Some(first) = current.iter().position(|entry| entry.is_selectable()) {
                            path.push(first);
                            scroll.push(0.0);
                        }
                    }
                    break;
                };
                path.push(idx);
                scroll.push(0.0);
                let Some(item) = current[idx].item() else {
                    break;
                };
                if item.children.is_empty() {
                    break;
                }
                current = &item.children;
            }
        }
        if path.is_empty() {
            path.push(0);
            scroll.push(0.0);
        }
        self.path = path;
        self.scroll = scroll;
        self.normalize();
    }

    /// 编辑模式：这一行（等同「不可点的分隔线 / 分隔标记 / 多列符」）在设置里的 id。
    pub fn edit_id_at(&self, level: usize, idx: usize) -> Option<&str> {
        self.entries(level).get(idx).and_then(|entry| entry.edit_id())
    }

    /// 把展开路径截到最多 `depth` 层（收起比它更深的子列）；返回有没有变。
    pub fn collapse_to_depth(&mut self, depth: usize) -> bool {
        if self.path.len() <= depth {
            return false;
        }
        self.path.truncate(depth);
        self.scroll.truncate(depth);
        true
    }

    /// 编辑模式：拖动的这几个节点里，只要有一个正展开着子菜单，就先把它收起
    /// （用户要求：移动一个当前展开的子菜单时，先关掉展开再拖）。
    pub fn collapse_for_ids(&mut self, ids: &[String]) -> bool {
        for level in 0..self.path.len() {
            if self.path.len() <= level + 1 {
                break;
            }
            let Some(id) = self
                .item_at(level, self.path[level])
                .map(|item| item.id.to_string())
            else {
                continue;
            };
            if ids.iter().any(|want| *want == id) {
                self.path.truncate(level + 1);
                self.scroll.truncate(level + 1);
                return true;
            }
        }
        false
    }

    /// 记下这棵树属于哪套配置。
    pub fn set_profile(&mut self, profile: &str) {
        self.profile = profile.to_string();
    }

    /// 搜索框里的词。
    pub fn query(&self) -> &str {
        &self.query
    }

    /// 换搜索词：从原始树重新筛一遍，选中路径回到第一项。
    ///
    /// 返回这次有没有真的变（词没变 / 筛出来的结果一样就什么都不做）。
    pub fn set_query(&mut self, query: impl Into<String>) -> bool {
        let query: String = query.into();
        if query == self.query {
            return false;
        }
        self.query = query;
        self.apply_query();
        true
    }

    /// 现在是不是「只看收藏」。
    pub fn favorites_only(&self) -> bool {
        self.favorites_only
    }

    /// 切到「只看收藏 / 看全部」（⭐ 用）。
    pub fn set_favorites_only(&mut self, on: bool) -> bool {
        if self.favorites_only == on {
            return false;
        }
        self.favorites_only = on;
        self.apply_query();
        true
    }

    /// 按当前 `query` 重算 `menu`（`base` 不动）。
    fn apply_query(&mut self) {
        let needle = self.query.trim().to_lowercase();
        if self.favorites_only {
            let favorites = settings::read(|settings| settings.favorites.clone());
            self.menu = filter_favorites(&self.base, &favorites, &self.profile);
        } else if needle.is_empty() {
            self.menu = self.base.clone();
        } else {
            self.menu = filter_entries(&self.base, &needle);
        }
        self.path.truncate(1);
        self.path[0] = 0;
        self.scroll.truncate(1);
        self.scroll[0] = 0.0;
        self.normalize();
    }

    /// 无条件重建菜单树。
    ///
    /// 每次弹出菜单都走这里：设置可能改过（看 revision 也行），但「抓到的选中内容」
    /// 是菜单第一项，它每次弹出都可能不一样，没法用 revision 表达。
    ///
    /// `filter` = 这次要不要按选中内容筛（点「显示全部菜单」重开时是 `false`）。
    /// 同 `rebuild`，但显式指定「这一份算不算完整菜单」。
    ///
    /// 不算完整（托盘菜单 / 只弹一支）时也会补一条「显示全部菜单」，
    /// 让任何「看不到全部」的形态都有出口。
    pub fn rebuild_with(&mut self, filter: bool, full: bool) {
        let t0 = std::time::Instant::now();
        self.base = sample_menu_ex(filter, !full);
        if std::env::var_os("GPUI_MENU_TIMING").is_some() {
            println!(
                "[state] 建树 {} 项，用 {}ms（filter={filter} full={full}）",
                self.base.len(),
                t0.elapsed().as_millis()
            );
        }
        self.menu = self.base.clone();
        self.revision = settings::revision();
        // 重新弹菜单时搜索框是空的，但状态里可能还留着上一轮搜过的词
        self.query.clear();
        // 「只看收藏」同理：新弹一次就回到全部，否则图标会莫名其妙亮着
        self.favorites_only = false;
        // 新弹一次菜单：编辑模式不跨次保留
        self.edit = false;
        self.reset();
    }

    /// 复用同一份菜单，只把选中路径和滚动位置复位（省掉每次重建几千条菜单）。
    pub fn reset(&mut self) {
        self.path.truncate(1);
        self.path[0] = 0;
        self.scroll.truncate(1);
        self.scroll[0] = 0.0;
        self.normalize();
    }

    /// 整棵树换成另一棵（快捷键「只弹某一支」用），顺便把选中路径复位到第一项。
    pub fn replace(&mut self, menu: Vec<MenuEntry>) {
        self.base = menu;
        self.menu = self.base.clone();
        self.revision = settings::revision();
        self.query.clear();
        self.edit = false;
        self.reset();
    }

    pub fn entries(&self, level: usize) -> &[MenuEntry] {
        let mut list: &[MenuEntry] = &self.menu;
        for depth in 0..level {
            let Some(&idx) = self.path.get(depth) else {
                return &[];
            };
            let Some(item) = list.get(idx).and_then(|entry| entry.item()) else {
                return &[];
            };
            list = &item.children;
        }
        list
    }

    pub fn item_at(&self, level: usize, idx: usize) -> Option<&MenuItem> {
        self.entries(level).get(idx).and_then(|entry| entry.item())
    }

    pub fn has_children(&self, level: usize, idx: usize) -> bool {
        self.item_at(level, idx)
            .map(|item| item.has_children())
            .unwrap_or(false)
    }

    fn first_child(&self, level: usize, idx: usize) -> Option<usize> {
        self.item_at(level, idx)
            .and_then(|item| item.children.iter().position(|entry| entry.is_selectable()))
    }

    pub fn columns(&self) -> usize {
        self.path.len()
    }

    pub fn scroll_of(&self, level: usize) -> f32 {
        self.scroll.get(level).copied().unwrap_or(0.0)
    }

    pub fn set_scroll(&mut self, level: usize, value: f32) {
        if let Some(slot) = self.scroll.get_mut(level) {
            *slot = value;
        }
    }

    fn current_level(&self) -> usize {
        self.path.len().saturating_sub(1)
    }

    /// 修掉非法状态（越界、指向分隔线、父项没子菜单却展开了下一列）。
    fn normalize(&mut self) {
        if self.path.is_empty() {
            self.path.push(0);
        }
        self.scroll.resize(self.path.len(), 0.0);

        let mut level = 0;
        while level < self.path.len() {
            let count = self.entries(level).len();
            if count == 0 {
                self.path.truncate(level + 1);
                break;
            }
            let Some(current) = self.path.get(level).copied() else {
                break;
            };
            if current >= count || !self.entries(level)[current].is_selectable() {
                let fallback = self
                    .entries(level)
                    .iter()
                    .position(|entry| entry.is_selectable());
                match fallback {
                    Some(idx) => self.path[level] = idx,
                    None => {
                        self.path.truncate(level + 1);
                        break;
                    }
                }
            }
            if level + 1 < self.path.len() && !self.has_children(level, self.path[level]) {
                self.path.truncate(level + 1);
            }
            level += 1;
        }
        self.scroll.truncate(self.path.len());
        self.scroll.resize(self.path.len(), 0.0);
    }

    /// 把某一列滚动 `delta` 像素（滚轮 / 拖动滚动条 / 点击三角箭头都走这里）。
    /// 滚完如果高亮项跑出可视区，就把高亮挪到可视区里第一个可选项，
    /// 免得"看不见的项被 Enter 触发"。
    pub fn scroll_by(&mut self, level: usize, delta: f32, card_height: f32) -> bool {
        let max = layout::max_scroll(level, self.entries(level), card_height);
        let before = self.scroll_of(level);
        let next = (before + delta).clamp(0.0, max);
        if (next - before).abs() < 0.01 {
            return false;
        }
        self.set_scroll(level, next);
        self.pull_selection_into_view(level, card_height);
        true
    }

    /// 滚动位置变了以后调用：高亮项若已完全离开可视区，换成可视区里第一个可选项。
    fn pull_selection_into_view(&mut self, level: usize, card_height: f32) {
        let viewport = layout::row_viewport(level, card_height);
        if viewport <= 0.0 {
            return;
        }
        let scroll = self.scroll_of(level);
        let Some(&idx) = self.path.get(level) else {
            return;
        };
        let out_of_view = {
            let entries = self.entries(level);
            let Some(entry) = entries.get(idx) else {
                return;
            };
            let top = layout::row_offset(entries, idx);
            top < scroll - 0.5 || top + layout::entry_height(entry) > scroll + viewport + 0.5
        };
        if !out_of_view {
            return;
        }
        let target = {
            let entries = self.entries(level);
            // 这一行在哪一列里：可见区间要按那一列自己算（多列符切出来的列各排各的）
            let (_, start, end, _) = layout::group_of(entries, idx);
            let group = &entries[start..end];
            let (first, last) = layout::visible_rows_in(group, scroll, viewport);
            group[first..last]
                .iter()
                .position(|entry| entry.is_selectable())
                .map(|offset| start + first + offset)
        };
        if let Some(target) = target {
            if let Some(slot) = self.path.get_mut(level) {
                *slot = target;
            }
        }
    }

    /// 把某一列滚到「让第 `idx` 行完整可见」。
    pub fn ensure_visible(&mut self, level: usize, card_height: f32) {
        let viewport = layout::row_viewport(level, card_height);
        if viewport <= 0.0 {
            return;
        }
        let Some(&idx) = self.path.get(level) else {
            return;
        };
        let (top, row_h, max_scroll) = {
            let entries = self.entries(level);
            let Some(entry) = entries.get(idx) else {
                return;
            };
            (
                layout::row_offset(entries, idx),
                layout::entry_height(entry),
                layout::max_scroll(level, entries, card_height),
            )
        };
        let mut scroll = self.scroll_of(level);
        if top < scroll {
            scroll = top;
        } else if top + row_h > scroll + viewport {
            scroll = top + row_h - viewport;
        }
        self.set_scroll(level, scroll.clamp(0.0, max_scroll));
    }

    /// 鼠标悬停到第 `level` 列的第 `idx` 项；返回是否有变化。
    /// 指针移到菜单**空白处**（没有落在任何一行上）时调：把比 `level` 更深的
    /// 展开列收起来。
    ///
    /// 多列菜单里，子菜单展开后是盖在右边列上的；光标挪到空白处如果不收，
    /// 用户就没法点被盖住的那几项。只收起「比当前列更深」的部分，当前列的选择
    /// 保持不动 —— 移开再移回来，位置不跳。
    pub fn collapse_below(&mut self, level: usize) -> bool {
        if self.path.len() <= level + 1 {
            return false;
        }
        self.path.truncate(level + 1);
        self.scroll.truncate(level + 1);
        true
    }

    pub fn hover(&mut self, level: usize, idx: usize) -> bool {
        // **这一列还没建出来就别动**：菜单刚重建（搜索词变了 / 换了数据）时，
        // 上一帧布局发出的 hover 会晚到一步，`path` 已经短了一截 ——
        // 直接 `path[level] = idx` 就是越界 panic（用户遇到的就是这个闪退）。
        if level >= self.path.len() {
            return false;
        }
        let has_children = self.has_children(level, idx);
        let already = self.path.get(level) == Some(&idx);
        if already && (!has_children || self.path.len() > level + 1) {
            return false;
        }
        self.path.truncate(level + 1);
        self.scroll.truncate(level + 1);
        let Some(slot) = self.path.get_mut(level) else {
            return false;
        };
        *slot = idx;
        if has_children {
            if let Some(first) = self.first_child(level, idx) {
                self.path.push(first);
                self.scroll.push(0.0);
            }
        }
        true
    }

    /// 键盘上下移动当前列的高亮项；返回是否有变化（移动了，或因为翻页滚动了）。
    pub fn move_selection(&mut self, delta: isize, card_height: f32) -> bool {
        let level = self.current_level();
        let count = self.entries(level).len() as isize;
        if count == 0 {
            return false;
        }
        let before_scroll = self.scroll_of(level);
        let Some(before_idx) = self.path.get(level).copied() else {
            return false;
        };
        let mut idx = before_idx as isize;
        // 首尾**绕回**（用户要求：第一项按 ↑ 跳到最后一个，最后一项按 ↓ 回到第一个）。
        // 最多试 `count` 次，全是不可选项时保持原位，避免死循环。
        for _ in 0..count {
            idx += delta;
            if idx < 0 {
                idx = count - 1;
            } else if idx >= count {
                idx = 0;
            }
            if self.entries(level)[idx as usize].is_selectable() {
                if let Some(slot) = self.path.get_mut(level) {
                    *slot = idx as usize;
                }
                break;
            }
        }
        self.ensure_visible(level, card_height);
        self.path[level] != before_idx || (self.scroll_of(level) - before_scroll).abs() > 0.01
    }

    /// 同一层里跨「视觉列」移动（多列菜单用 ←/→）。
    ///
    /// 多列符把同一层的项分成几段，每段是一列。这里按 `MenuEntry::ColumnBreak`
    /// 切出各段的起始下标，跳到相邻段的第一个可选项。
    /// `delta` = +1 往右列，-1 往左列。
    pub fn move_column(&mut self, delta: isize) -> bool {
        let level = self.current_level();
        let entries = self.entries(level).to_vec();
        if entries.is_empty() {
            return false;
        }
        // 每列的起始下标（总有一个：0）
        let mut starts: Vec<usize> = vec![0];
        for (index, entry) in entries.iter().enumerate() {
            if matches!(entry, MenuEntry::ColumnBreak(_)) && index + 1 < entries.len() {
                starts.push(index + 1);
            }
        }
        if starts.len() < 2 {
            return false;
        }
        let current = self.path.get(level).copied().unwrap_or(0);
        // 当前在哪一列
        let column = starts
            .iter()
            .rposition(|start| *start <= current)
            .unwrap_or(0) as isize;
        let target = column + delta;
        if target < 0 || target as usize >= starts.len() {
            return false;
        }
        let start = starts[target as usize];
        let end = starts
            .get(target as usize + 1)
            .copied()
            .unwrap_or(entries.len());
        // 落到**和目标项差不多对齐**的那一行（不是这一列的第一项）：
        // 先按「在当前列里的相对位置」算个目标下标，再从这个位置往两边找第一个可选项
        let current_start = starts[column as usize];
        let offset = current.saturating_sub(current_start);
        let rail = (start + offset).min(end.saturating_sub(1));
        let index = (rail..end)
            .chain((start..rail).rev())
            .find(|index| entries[*index].is_selectable());
        let Some(index) = index else {
            return false;
        };
        if let Some(slot) = self.path.get_mut(level) {
            *slot = index;
        }
        true
    }

    /// 展开当前项的子菜单；返回是否有变化。
    pub fn expand(&mut self) -> bool {
        let level = self.current_level();
        let idx = self.path[level];
        if !self.has_children(level, idx) {
            return false;
        }
        match self.first_child(level, idx) {
            Some(first) => {
                self.path.push(first);
                self.scroll.push(0.0);
                true
            }
            None => false,
        }
    }

    /// 收回到上一列；返回是否有变化。
    pub fn collapse(&mut self) -> bool {
        if self.path.len() > 1 {
            self.path.pop();
            self.scroll.pop();
            true
        } else {
            false
        }
    }

    /// 按加速键选中一项。
    ///
    /// 两条规则（用户要求，和系统菜单一致）：
    /// 1. **只看最后展开的那一列** —— 有子菜单展开时，加速键不该作用于上级菜单；
    /// 2. 同一列里有多项共用一个加速键时，每按一次在这些项之间**循环高亮**，
    ///    不执行也不展开；回车才执行（`Activate`）。
    pub fn select_by_accel(&mut self, key: &str) -> AccelOutcome {
        let Some(target) = crate::settings::accel_char(key) else {
            return AccelOutcome::None;
        };
        let level = self.path.len().saturating_sub(1);
        let candidates: Vec<usize> = self
            .entries(level)
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry
                    .item()
                    .and_then(|item| item.accel.as_deref())
                    .map(|accel| accel.eq_ignore_ascii_case(&target.to_string()))
                    .unwrap_or(false)
            })
            .map(|(index, _)| index)
            .collect();
        match candidates.len() {
            0 => AccelOutcome::None,
            1 => {
                self.path[level] = candidates[0];
                AccelOutcome::Activate
            }
            _ => {
                // 多个同键：已经在候选里就跳到下一个，否则落到第一个
                let next = match candidates.iter().position(|idx| *idx == self.path[level]) {
                    Some(pos) => candidates[(pos + 1) % candidates.len()],
                    None => candidates[0],
                };
                self.path[level] = next;
                AccelOutcome::SelectOnly
            }
        }
    }

    /// 执行当前高亮项：有子菜单就展开，否则返回 (id, 文案, 动作) 交给业务。
    pub fn activate(&mut self) -> Option<(SharedString, SharedString, Vec<ActionStep>)> {
        let level = self.current_level();
        let idx = self.path[level];
        if self.has_children(level, idx) {
            self.expand();
            return None;
        }
        self.item_at(level, idx)
            .map(|item| (item.id.clone(), item.label.clone(), item.actions.clone()))
    }

    /// 点击某一项：父项展开、叶子直接执行。
    pub fn click(
        &mut self,
        level: usize,
        idx: usize,
    ) -> Option<(SharedString, SharedString, Vec<ActionStep>)> {
        self.path.truncate(level + 1);
        self.scroll.truncate(level + 1);
        self.path[level] = idx;
        if self.has_children(level, idx) {
            if let Some(first) = self.first_child(level, idx) {
                self.path.push(first);
                self.scroll.push(0.0);
            }
            return None;
        }
        self.item_at(level, idx)
            .map(|item| (item.id.clone(), item.label.clone(), item.actions.clone()))
    }
}

/// 当前要显示的菜单：由设置里的菜单项构建；
/// 设了环境变量 `GPUI_MENU_ITEMS=2000` 就生成对应条数的压测菜单（跳开设置）。
///
/// 「弹出前抓到的选中内容」会作为第一项插进来（点一下就是复制回剪贴板），
/// 同时它的**类型**（文字 / 文件 / 图片）决定菜单里留下哪些项（见 `settings::menu_for`）。
///
/// `filter = false` 时不按选中内容筛（「显示全部菜单」点下去就是重开一次这样的菜单），
/// 但第一项的「选中内容」还在 —— 用户只是想看全部，不想丢掉刚抓到的东西。
pub fn sample_menu(filter: bool) -> Vec<MenuEntry> {
    // 兼容老调用：只要筛过，就等于「不是完整菜单」
    sample_menu_ex(filter, filter)
}

/// `show_all` = 要不要在末尾/开头补一条「显示全部菜单」。
///
/// 以前只在「筛过」的时候补；现在**任何不是完整菜单的形态**都补
/// （托盘菜单、只弹一支……），保证用户总有出口能看到全部。
pub fn sample_menu_ex(filter: bool, show_all: bool) -> Vec<MenuEntry> {
    match std::env::var("GPUI_MENU_ITEMS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
    {
        Some(count) if count > 0 => menu::demo_menu(count),
        _ => {
            let context = crate::selection::current_context();
            let context = if filter { context } else { None };
            let mut filtered = context.is_some();
            let mut items = settings::menu_items_for(context.clone());
            // 有选中内容、但一条匹配的项都没有：把**整份菜单**摆出来，而不是
            // 弹一张只剩「复制」的空卡片。
            //
            // 以前这里塞一条「没有『文字』菜单项 · 去设置」的提示。问题是从 RunAny
            // 导入的菜单几乎全是「通用项」（通用项有选中内容时不显示），一选中文字
            // 整张菜单就空了 —— 用户要的是「原版那样全都在」，不是一张空菜单。
            if filtered && items.is_empty() {
                items = settings::menu_items_for(None);
                filtered = false;
            }
            let entry = crate::selection::menu_entry();
            if let Some(entry) = entry {
                // 抓到的内容和真正的菜单之间隔一根线，看得清楚哪条是「临时项」
                let with_separator = settings::read(|settings| settings.show_separators);
                items.insert(0, entry);
                if with_separator && items.len() > 1 {
                    items.insert(1, MenuEntry::separator());
                }
            }
            // 「最近运行」：按设置决定要不要在筛过的菜单里也出现
            let allow_recent = !filtered || settings::read(|settings| settings.recent.in_filtered);
            if allow_recent {
                settings::append_recent(&mut items);
            }
            // 不是完整菜单就补一条「显示全部菜单」：位置、开不开都在设置里
            if filtered || show_all {
                settings::append_show_all(&mut items);
            }
            items
        }
    }
}

/// 只留收藏的项：整支子菜单被收藏时连子孙一起留；某个子孙被收藏时留着这层壳。
/// 调试：按当前收藏筛一遍整棵树，返回剩下多少条（第一层）。
pub fn debug_favorites_only_rows() -> usize {
    let (favorites, profile) = settings::read(|settings| {
        (settings.favorites.clone(), settings.shown_profile())
    });
    filter_favorites(&sample_menu_ex(false, true), &favorites, &profile).len()
}

#[allow(clippy::needless_range_loop)]
fn filter_favorites(entries: &[MenuEntry], favorites: &[String], profile: &str) -> Vec<MenuEntry> {
    // 收藏里存的是 `配置名::项id`（也可能带 `#fav`），菜单项 id 是裸的，比之前先归一。
    // **前缀必须和这棵树所属的配置对得上**：不然两套配置里同 id 的项会互相串
    // （用户看到「点收藏显示的是另一个配置里的第一项」就是这个）。
    let normalized: Vec<String> = favorites
        .iter()
        .filter_map(|fav| {
            let (owner, rest) = match fav.split_once("::") {
                Some((owner, rest)) => (Some(owner), rest),
                None => (None, fav.as_str()),
            };
            match owner {
                // 裸 id 是旧格式，没法判断属于哪套配置 —— **一律忽略**。
                // 当成"当前配置"会串号（用户看到「点收藏显示的是另一项/第一项」就是这样），
                // 宁可让那条旧收藏暂时不显示，重新收藏一次就变成带配置名的新格式了。
                None => None,
                Some(owner) if owner == profile => Some(rest.trim_end_matches("#fav").to_string()),
                Some(_) => None,
            }
        })
        .collect();
    entries
        .iter()
        .filter_map(|entry| {
            let item = entry.item()?;
            let id = item.id.to_string();
            if normalized.iter().any(|fav| *fav == id) {
                return Some(entry.clone());
            }
            if item.children.is_empty() {
                return None;
            }
            let kept = filter_favorites(&item.children, favorites, profile);
            if kept.is_empty() {
                return None;
            }
            let mut copy = item.clone();
            copy.children = kept;
            Some(MenuEntry::Item(copy))
        })
        .collect()
}

/// 按搜索词剪一棵菜单树（和「设置 → 菜单项」页那套搜索同一套规则：
/// 名称 / 备注 / 快捷键提示 / 加速键 / 图标 / 动作参数，都不分大小写）。
///
/// - 自己命中的项：整支留着（子菜单照旧，点进去还是全的）；
/// - 只有子孙命中的项：留着，但只带命中的那些子孙；
/// - 谁都没命中的：整支不要；分隔线在搜索时没有意义，一律跳过。
fn filter_entries(entries: &[MenuEntry], needle: &str) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    for entry in entries {
        let MenuEntry::Item(item) = entry else {
            continue;
        };
        let self_hit = item_hits(item, needle);
        if self_hit {
            out.push(MenuEntry::Item(item.clone()));
            continue;
        }
        let children = filter_entries(&item.children, needle);
        if children.is_empty() {
            continue;
        }
        let mut kept = item.clone();
        kept.children = children;
        out.push(MenuEntry::Item(kept));
    }
    out
}

/// 一个菜单项算不算「命中」这次搜索。
///
/// **只看名字**（外加数字开头的加速键）。以前还拿备注、快捷键提示、图标名、
/// 动作里的命令行去匹配，于是搜「测试」会冒出一堆名字里根本没这两个字的项
/// （它们的路径或参数里带「测试」），筛选结果看着就是错的。
/// 设置-菜单项页的搜索也是按名字找的，这里跟它对到一致。
fn item_hits(item: &MenuItem, needle: &str) -> bool {
    let hit = |text: &str| !text.is_empty() && text.to_lowercase().contains(needle);
    hit(&item.label) || item.accel.as_ref().map(|text| hit(text)).unwrap_or(false)
}

pub fn example() -> MenuState {
    MenuState::new(sample_menu(true))
}

/// 启动时用的**占位**树：只有一条什么都不做的项。
///
/// `example()` 会走 `settings::menu_items_for()` 把整棵菜单建出来 —— 菜单项多的
/// 用户要 3 秒出头，而那几秒主线程是卡住的（托盘图标、全局热键都排在后面，
/// 表现就是「启动后好几秒托盘才出现、按快捷键没反应」）。
/// 真正的树在 `popup::open_with` 里会无条件 `rebuild_with` 重建，占位只是为了
/// 满足「状态里得有个非空树」这个前提。
pub fn placeholder() -> MenuState {
    MenuState::new(vec![MenuEntry::Item(
        MenuItem::new("__placeholder__", "…").note("启动占位"),
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<MenuEntry> {
        vec![
            MenuEntry::Item(
                MenuItem::new("edit", "编辑")
                    .submenu(vec![
                        MenuEntry::Item(MenuItem::new("copy", "复制").shortcut("Ctrl+C")),
                        MenuEntry::Item(MenuItem::new("paste", "粘贴").shortcut("Ctrl+V")),
                    ]),
            ),
            MenuEntry::separator(),
            MenuEntry::Item(MenuItem::new("settings", "打开设置").note("调外观")),
        ]
    }

    #[test]
    fn the_search_matches_the_label() {
        let hits = filter_entries(&tree(), "设置");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item().unwrap().id.as_ref(), "settings");
    }

    #[test]
    fn a_parent_survives_when_only_a_child_matches() {
        let hits = filter_entries(&tree(), "复制");
        assert_eq!(hits.len(), 1);
        let children = &hits[0].item().unwrap().children;
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].item().unwrap().label.as_ref(), "复制");
    }

    #[test]
    fn a_matching_parent_keeps_the_whole_branch() {
        let hits = filter_entries(&tree(), "编辑");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item().unwrap().children.len(), 2);
    }

    /// 展开着的子菜单里删掉 / 拖走当前那一项后按 id 重收菜单：子菜单应保持展开，
    /// 不能整个折叠回父级（群友反馈「删除一次就折叠起来」）。
    #[test]
    fn reload_keeps_an_open_submenu_when_the_deleted_item_is_gone() {
        let parent = MenuEntry::Item(
            MenuItem::new("p", "父项").submenu(vec![MenuEntry::Item(
                MenuItem::new("p1", "子项1"),
            )]),
        );
        let mut state = MenuState::new(vec![parent.clone()]);
        state.path = vec![0, 0];
        state.scroll = vec![0.0, 0.0];
        // 模拟「子和父还在，但 ids 里那一项已经被删除」：树里只剩另一个子项
        state.menu = vec![MenuEntry::Item(
            MenuItem::new("p", "父项").submenu(vec![MenuEntry::Item(
                MenuItem::new("p2", "子项2"),
            )]),
        )];
        state.restore_path_ids(&["p".to_string(), "p1".to_string()]);
        assert_eq!(state.path.len(), 2, "父级子菜单应保持展开");
        assert_eq!(state.path[0], 0);
        assert_eq!(state.path[1], 0, "落到剩下的第一个子项上");
    }

    /// 拖动一个当前展开着的子菜单前：先把它收起。
    #[test]
    fn collapse_for_ids_closes_the_expanded_submenu_being_dragged() {
        let mut state = MenuState::new(vec![
            MenuEntry::Item(
                MenuItem::new("p", "父项").submenu(vec![MenuEntry::Item(
                    MenuItem::new("p1", "子项1"),
                )]),
            ),
            MenuEntry::Item(MenuItem::new("q", "另一项")),
        ]);
        state.path = vec![0, 0];
        state.scroll = vec![0.0, 0.0];
        assert!(!state.collapse_for_ids(&["q".to_string()]));
        assert_eq!(state.path.len(), 2);
        assert!(state.collapse_for_ids(&["p".to_string()]));
        assert_eq!(state.path, vec![0], "只收起被拖的那一项的展开");
        assert_eq!(state.scroll.len(), 1);
    }

    #[test]
    fn separators_and_labels_are_not_selectable_but_carry_ids() {
        let entry = MenuEntry::Label {
            id: "lbl-1".into(),
            text: "分组".into(),
        };
        assert!(!entry.is_selectable());
        assert_eq!(entry.edit_id(), Some("lbl-1"));
        let sep = MenuEntry::Separator("sep-1".into());
        assert!(!sep.is_selectable());
        assert_eq!(sep.edit_id(), Some("sep-1"));
    }

    #[test]
    fn separators_and_misses_are_dropped() {
        assert!(filter_entries(&tree(), "不存在的词").is_empty());
    }

    /// 备注**不**参与搜索：以前搜「测试」会冒出一堆名字里没有这两个字的项
    /// （它们的备注 / 路径里带），用户看到的就是「筛选结果不对」。
    #[test]
    fn the_note_is_not_searchable() {
        assert!(filter_entries(&tree(), "外观").is_empty());
    }
}
