//! 全局快捷键：弹出菜单那一键，外加每个菜单项 / 子菜单自己的触发键。
//!
//! ## 三类目标
//!
//! | 目标 | 按下去做什么 |
//! | --- | --- |
//! | 主菜单 | 在鼠标处弹出完整菜单（再按一次收起） |
//! | 普通项 | **先抓选中内容**（动作里可能有 `{selection}`），然后直接跑它的动作 |
//! | 子菜单 | 先抓选中内容，然后只弹这一支（根层就它一项，并且自动展开一层） |
//!
//! ## 为什么不用 `RegisterHotKey`
//!
//! 原来这一层是交给系统的 `RegisterHotKey`（`global-hotkey` 这个 crate）。它有三个
//! 用户一眼就能看见的硬伤：
//!
//! 1. **不区分左右**：注册表里只有一颗 `MOD_CONTROL`，`RCtrl+0` 和 `LCtrl+0` 是同一个键；
//! 2. **抢不过别人**：别的程序先注册了 `Win+0`，我们就注册失败，界面上只留一句
//!    「注册失败（被别的软件占了？）」，用户完全没辙；
//! 3. **没有鼠标**：`RegisterHotKey` 只认键盘，鼠标侧键 / 中键根本没入口。
//!
//! 现在改成**底层钩子**（`WH_KEYBOARD_LL` / `WH_MOUSE_LL`，和热字符串共用一条线程）：
//! 钩子在「按键送到目标窗口之前」被调用，所以既能看清左右修饰键，也能把键**吞掉**
//! —— 谁先装钩子谁说话，本程序一律优先，别的程序的热键也就压过去了。
//!
//! 代价是自己要做匹配：把设置里的写法解析成「四族修饰键 + 一个主键」，
//! 每次按键拿 `GetAsyncKeyState` 读一遍真实的修饰键状态再比。这部分全是内存操作，
//! 一次按键几十纳秒，用户感觉不到。
//!
//! ## 「要不要区分左右」是**每一条**自己的事
//!
//! 有人希望弹菜单那一颗左右都能按（顺手），又希望某个项只认右边的 Alt（不和别的软件撞）。
//! 所以这个开关跟着每一条快捷键走（`ItemSetting::hotkey_sided` /
//! `MenuSettings::popup_hotkey_sided`），在**键盘面板**里拨 —— 不是全局一刀切。
//! 关掉之后带 `L` / `R` 前缀的写法在那一条上按「任意一边」算。
//!
//! ## 生效条件（`#If`）
//!
//! 每条菜单项还能配一组条件（`ItemSetting::hotkey_when`，语法见 `when.rs`）：
//! 前台不是那个程序时，**键不吞、也不触发**，原样交给别的程序。
//!
//! ## 什么时候重新编表
//!
//! `settings::update()` 末尾会调 [`sync`]：整表重建（比原来的增量注册简单得多，
//! 因为这里没有「注册」这个有代价的动作）。写错格式的写法会保留上一次能用的那一颗，
//! 并把问题记进 [`problems`] 给界面显示。

use std::sync::Mutex;
use std::time::Duration;

use gpui::App;

use crate::settings::{self, ItemKind};
use crate::win32::{self, MouseKind, RawKey, RawMouse};

/// 「弹出菜单」那两颗全局键在冲突检查里的身份（菜单项用的是自己的 id）。
pub const POPUP_ID: &str = "$popup";
pub const POPUP_NOSELECT_ID: &str = "$noselect";
/// 「一键直达」那一颗（设置页查冲突时不算它自己）
pub const MAGIC_ID: &str = "$magic";

/// 同一颗键的重复事件在这之内只算一次 —— 只是个防抖下限。
///
/// 比系统默认的重复间隔（31ms，控制面板「键盘 → 速度」）**小**，所以按住不放时
/// 的节奏仍由系统决定：故意不用一个大的固定值，那样按着会一格一格地爬。
const REPEAT_FLOOR: Duration = Duration::from_millis(8);
/// 收起菜单到「焦点回到原窗口」大概要这么久，抓取要等它。
const FOCUS_BACK: Duration = Duration::from_millis(140);

/// 一个快捷键绑给了谁。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    /// 完整菜单（先抓一次选中内容）
    Popup,
    /// 一键直达：抓内容 → 按规则表匹配 → 命中就执行，没命中（看设置）再弹菜单
    Magic,
    /// 完整菜单，但**不抓**选中内容（`{selection}` 是空的）
    PopupNoSelect,
    Item(String),
    /// 别的菜单配置里的项（那套配置不常驻内存，执行时按 id 去读文件）
    ForeignItem { profile: String, id: String },
    Submenu(String),
    /// 极简搜索框（菜单项 / 本地文件）
    QuickSearch,
    /// 某一套菜单配置专用：切到它、弹出它的菜单
    Profile(String),
}

/// 修饰键的匹配要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    /// 写的是 `Ctrl` / `Shift` / `Alt` / `Win`：左右哪一颗都行
    Any,
    Left,
    Right,
}

/// 四族修饰键各自的要求（`None` = 这一族不许按着）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mods {
    ctrl: Option<Side>,
    shift: Option<Side>,
    alt: Option<Side>,
    win: Option<Side>,
}

/// 主键：键盘上的一个虚拟键，或者鼠标上的一个位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Vk(u16),
    Mouse(MousePart),
}

/// 能当主键按的鼠标位置（滚轮分上下两个方向）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MousePart {
    Left,
    Right,
    Middle,
    X1,
    X2,
    WheelUp,
    WheelDown,
}

/// 解析好的一条组合键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Combo {
    mods: Mods,
    /// 主键。带 `second` 时它是「要先按住的那颗」
    key: Key,
    /// 要不要 CapsLock 处于**开启**状态（`CapsLock+Q` 这种写法）
    caps: bool,
    /// 双键组合的第二颗（`1+2`：按住 1 再按 2 才触发）
    second: Option<Key>,
    /// 写法前面带 `~`（AHK 的波浪号）：触发时**不屏蔽**按键原有功能
    /// —— 钩子照常把这次按键放给系统 / 目标程序。
    gentle: bool,
    /// 写法后面带 `Up`（AHK 的 `Up`）：**松开**时触发，而不是按下时。
    on_up: bool,
}

impl Combo {
    /// 现在的真实按键状态能不能满足这条组合键。
    ///
    /// `physical` 是 [`win32::modifier_state`] 那八个数；`sided == false` 时
    /// 带左右前缀的写法按「任意一边」算。
    fn fits(&self, key: Key, physical: &[bool; 8], sided: bool) -> bool {
        self.fits_with(key, physical, sided, false, &|_| false)
    }

    /// 同上，额外带上 CapsLock 状态和「现在还按着哪些键」。
    ///
    /// 双键组合（`1+2`）判定的是**后按的那颗**：`held` 里要有第一颗。
    fn fits_with(
        &self,
        key: Key,
        physical: &[bool; 8],
        sided: bool,
        caps_on: bool,
        held: &dyn Fn(Key) -> bool,
    ) -> bool {
        // CapsLock 写法要求它此刻是开着的（它是开关量，按不住）
        if self.caps && !caps_on {
            return false;
        }
        match self.second {
            // 双键：这次按下的必须是第二颗，且第一颗还按着
            Some(second) => {
                if second != key || !held(self.key) {
                    return false;
                }
            }
            None => {
                if self.key != key {
                    return false;
                }
            }
        }
        self.mods_fit(physical, sided)
    }

    /// 只管「修饰键是否满足」（Ctrl / Shift / Alt / Win，含左右约定），
    /// 不看主键 / 第二颗。
    fn mods_fit(&self, physical: &[bool; 8], sided: bool) -> bool {
        let family = |requirement: Option<Side>, left: bool, right: bool| -> bool {
            match requirement {
                None => !left && !right,
                Some(Side::Any) => left || right,
                Some(Side::Left) => {
                    if sided {
                        left
                    } else {
                        left || right
                    }
                }
                Some(Side::Right) => {
                    if sided {
                        right
                    } else {
                        left || right
                    }
                }
            }
        };
        family(self.mods.ctrl, physical[0], physical[1])
            && family(self.mods.shift, physical[2], physical[3])
            && family(self.mods.alt, physical[4], physical[5])
            && family(self.mods.win, physical[6], physical[7])
    }

    /// 两条快捷键会不会「同时被同一个按键满足」。
    ///
    /// 只看写法相等是不够的：`RAlt+0`（区分左右）和 `Alt+0`（不区分）写法不同，
    /// 但按右 Alt 时两条都成立 —— 它们就是撞了。这里按**实际能命中的集合**比：
    /// 每一族修饰键算出一个允许集合（`{左}` / `{右}` / `{左,右}` / 空 = 必须松着）。
    fn overlaps(&self, other: &Combo, self_sided: bool, other_sided: bool) -> bool {
        if self.key != other.key {
            return false;
        }
        // 双键组合（`RButton+X` / `CapsLock+Q`）还要**第二颗也一样**才算冲突。
        // 以前只比第一颗，于是所有 `RButton+*` 互相判成重复（用户看到一屏红色）。
        if self.second != other.second {
            return false;
        }
        // 按下触发 vs 松开触发（`Up`）不冲突：这两条永远不会在同一刻发生
        if self.on_up != other.on_up {
            return false;
        }
        let allowed = |requirement: Option<Side>, sided: bool| -> Vec<Side> {
            match requirement {
                None => Vec::new(),
                Some(Side::Any) => vec![Side::Left, Side::Right],
                Some(Side::Left) => {
                    if sided {
                        vec![Side::Left]
                    } else {
                        vec![Side::Left, Side::Right]
                    }
                }
                Some(Side::Right) => {
                    if sided {
                        vec![Side::Right]
                    } else {
                        vec![Side::Left, Side::Right]
                    }
                }
            }
        };
        let overlaps_one = |a: Option<Side>, b: Option<Side>| -> bool {
            let left = allowed(a, self_sided);
            let right = allowed(b, other_sided);
            match (left.is_empty(), right.is_empty()) {
                // 两边都要求「这一族不按」：互不冲突
                (true, true) => true,
                // 一边要求松着、一边要求按着：不可能同时成立
                (true, false) | (false, true) => false,
                (false, false) => left.iter().any(|side| right.contains(side)),
            }
        };
        overlaps_one(self.mods.ctrl, other.mods.ctrl)
            && overlaps_one(self.mods.shift, other.mods.shift)
            && overlaps_one(self.mods.alt, other.mods.alt)
            && overlaps_one(self.mods.win, other.mods.win)
    }
}

struct Binding {
    id: u32,
    /// 用户写的原文（`NumpadDown` / `Ctrl+Alt+M`）—— 诊断日志用
    text: String,
    combo: Combo,
    target: Target,
    /// 这一条区分左右修饰键吗（每条自己定，见 `hotkey_sided`）
    sided: bool,
    /// 生效条件（空 = 任何程序里都生效）。钩子里同步判。
    when: crate::when::Conditions,
    /// 有没有写生效条件（冲突判定用：带条件的两条可能永远不同时成立）
    conditional: bool,
    /// 条件的原文（只给冲突判定用：两条条件一模一样才真的会同时响）
    when_text: String,
    /// 这一项开了「按住连发」吗（建表时算好，钩子里不再读设置 ——
    /// 读设置要拿锁，主线程正在写设置时钩子会被卡住，表现就是「菜单卡死」）
    repeat: bool,
}

thread_local! {
    /// 上一次同步时遇到的问题（写错格式 / 被多处占用），界面拿它显示
    static PROBLEMS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 钩子线程要读的那张表（不能用 thread_local：钩子跑在另一条线程上）。
static TABLE: Mutex<Vec<Binding>> = Mutex::new(Vec::new());
/// 钩子线程往界面送「哪个快捷键被按了」
static SENDER: Mutex<Option<async_channel::Sender<u32>>> = Mutex::new(None);

/// 上一次同步时没能生效的快捷键说明（空 = 全部正常）。
pub fn problems() -> Vec<String> {
    PROBLEMS.with(|slot| slot.borrow().clone())
}

/// 现在真正生效的快捷键个数（主菜单那一键也算一个）。
pub fn registered() -> usize {
    TABLE.lock().map(|table| table.len()).unwrap_or(0)
}

/// 文本 → 组合键。认不出来（空串、`Ctrl+`、`Ctrl+M+N`）返回 `None`。
pub fn parse(text: &str) -> Option<Combo> {
    // `~` 前缀（AHK 的波浪号）与 ` Up` 后缀（AHK 的 Up）先剥掉，再按普通写法解析。
    // 加上它们之后写法里就是「修饰键 + 主键（+ 第二颗）」。
    let mut raw = text.trim();
    let mut gentle = false;
    if let Some(rest) = raw.strip_prefix('~') {
        gentle = true;
        raw = rest.trim();
    }
    let mut on_up = false;
    let lowered = raw.to_ascii_lowercase();
    if lowered.ends_with(" up") {
        on_up = true;
        raw = raw[..raw.len() - 3].trim_end();
    }
    let text = raw;
    let mut mods = Mods::default();
    let mut key: Option<Key> = None;
    let mut caps = false;
    let mut second: Option<Key> = None;
    for part in text.trim().split('+') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // CapsLock 是开关量的「修饰键」：`CapsLock+Q`
        let lower = part.to_ascii_lowercase();
        // **CapsLock 按 AHK 的「前缀键」处理**（`CapsLock & Q` 的语义）：
        // 它是物理键，必须**按住**才算数，不是「CapsLock 开着」这个开关量。
        //
        // 以前这里写成 `caps = true`（要求 CapsLock 处于开启状态），于是
        // 「按一下 CapsLock 松开、再按 Q」也会触发 —— 因为 CapsLock 被按过就亮了
        // （用户实测：「按了 CapsLock 后松开，再按 Q 也执行」）。
        // AHK 文档：前缀键要和后缀键**同时**按着，松开前缀再按后缀不算。
        if lower == "capslock" || lower == "caps" || part == "大写" {
            const VK_CAPITAL: u16 = 0x14;
            if key.is_some() {
                if second.is_some() {
                    return None;
                }
                second = Some(Key::Vk(VK_CAPITAL));
            } else {
                key = Some(Key::Vk(VK_CAPITAL));
            }
            continue;
        }
        if let Some((slot, side)) = modifier_token(part) {
            let target = match slot {
                Slot::Ctrl => &mut mods.ctrl,
                Slot::Shift => &mut mods.shift,
                Slot::Alt => &mut mods.alt,
                Slot::Win => &mut mods.win,
            };
            // 同一族写了两次（`Ctrl+LCtrl+A`）取更「具体」的那个
            *target = Some(match (*target, side) {
                (Some(Side::Left), _) | (_, Side::Left) => Side::Left,
                (Some(Side::Right), _) | (_, Side::Right) => Side::Right,
                _ => Side::Any,
            });
            continue;
        }
        let parsed = mouse_token(part)
            .map(Key::Mouse)
            .or_else(|| win32::virtual_key(part).map(Key::Vk))?;
        // 第二个主键 = 双键组合（`1+2`：按住 1 再按 2）
        //
        // 只允许**一颗**这样的键：`1+2+3` 这种三键组合手感太差，也容易误触
        if key.is_some() {
            if second.is_some() {
                return None;
            }
            second = Some(parsed);
            continue;
        }
        key = Some(parsed);
    }
    let key = key?;
    // 只有修饰键没有主键（`Ctrl+Alt`）不算
    Some(Combo {
        mods,
        key,
        caps,
        second,
        gentle,
        on_up,
    })
}

/// 这个写法能不能用（设置界面用来标红）。
pub fn is_valid(text: &str) -> bool {
    reason(text).is_none()
}

/// 这条写法为什么不能用（能用 = `None`，空串也算能用）。
///
/// 单独一档给「单按鼠标左右键 / 中键」：它技术上是能注册的，但钩子会把
/// **全系统**的点击都吞掉 —— 菜单自己都点不动，只能算写法错误。
pub fn reason(text: &str) -> Option<&'static str> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let Some(combo) = parse(text) else {
        return Some(crate::i18n::either(
            "写法不合法：修饰键 + 主键，或「按住一颗再按另一颗」，例如 Ctrl+Alt+1、CapsLock+Q、1+2",
            "Not a hotkey - modifiers plus one main key, e.g. Ctrl+Alt+1 or XButton2",
        ));
    };
    // 单按左键 / 右键现在也放行（用户明确要求「任意键都能设置」）。
    // 面板里给这类组合**默认打开** `~`（保留原功能），但允许手动关掉 ——
    // 关掉就等于把全系统的点击吞掉，那是用户自己的选择。
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Ctrl,
    Shift,
    Alt,
    Win,
}

/// 修饰键的别名 → （哪一族, 左右）。
fn modifier_token(part: &str) -> Option<(Slot, Side)> {
    let lower = part.trim().to_ascii_lowercase();
    Some(match lower.as_str() {
        "ctrl" | "control" => (Slot::Ctrl, Side::Any),
        "lctrl" | "lcontrol" | "leftctrl" | "leftcontrol" => (Slot::Ctrl, Side::Left),
        "rctrl" | "rcontrol" | "rightctrl" | "rightcontrol" => (Slot::Ctrl, Side::Right),
        "shift" => (Slot::Shift, Side::Any),
        "lshift" | "leftshift" => (Slot::Shift, Side::Left),
        "rshift" | "rightshift" => (Slot::Shift, Side::Right),
        "alt" => (Slot::Alt, Side::Any),
        "lalt" | "leftalt" => (Slot::Alt, Side::Left),
        "ralt" | "rightalt" => (Slot::Alt, Side::Right),
        "win" | "super" | "cmd" | "meta" | "windows" => (Slot::Win, Side::Any),
        "lwin" | "leftwin" => (Slot::Win, Side::Left),
        "rwin" | "rightwin" => (Slot::Win, Side::Right),
        _ => return None,
    })
}

/// 鼠标键的别名（AHK 的叫法优先）。
fn mouse_token(part: &str) -> Option<MousePart> {
    let lower = part.trim().to_ascii_lowercase();
    Some(match lower.as_str() {
        "lbutton" | "leftbutton" | "mouseleft" | "左键" => MousePart::Left,
        "rbutton" | "rightbutton" | "mouseright" | "右键" => MousePart::Right,
        "mbutton" | "middlebutton" | "mousemiddle" | "中键" => MousePart::Middle,
        "xbutton1" | "x1button" | "side1" | "侧键1" => MousePart::X1,
        "xbutton2" | "x2button" | "side2" | "侧键2" => MousePart::X2,
        "wheelup" | "wheelu" | "滚轮上" => MousePart::WheelUp,
        "wheeldown" | "wheeld" | "滚轮下" => MousePart::WheelDown,
        _ => return None,
    })
}

/// 启动时调一次：装钩子、拉起分发任务，然后按当前设置编一遍表。
pub fn install(cx: &mut App) {
    // 记「用户刚才在哪个窗口」：按快捷键时如果前台是我们自己的窗口，
    // 抓取要回到那个窗口去复制（见 win32::capture_target）
    crate::win32::watch_foreground();

    let (tx, rx) = async_channel::bounded::<u32>(32);
    if let Ok(mut slot) = SENDER.lock() {
        *slot = Some(tx);
    }

    let key_ready = win32::set_key_gate(Box::new(|raw: RawKey| on_key(raw)));
    let mouse_ready = win32::set_mouse_gate(Box::new(|raw: RawMouse| on_mouse(raw)));
    if !key_ready {
        PROBLEMS.with(|slot| {
            slot.borrow_mut().push(
                crate::i18n::either(
                    "装不上键盘钩子：全局快捷键用不了（可能被安全软件拦了）",
                    "Could not install the keyboard hook - global hotkeys are unavailable",
                )
                .to_string(),
            )
        });
    }
    if !mouse_ready {
        eprintln!("[popup-menu] 鼠标钩子装不上：鼠标键不能当快捷键");
    }

    // 系统事件是阻塞式通道：钩子里只 try_send，转到 GPUI 这边再慢慢处理
    cx.spawn(async move |cx| {
        // 上一次真正派发的是哪颗键、什么时候
        let mut last_fired: Option<(u32, std::time::Instant)> = None;
        while let Ok(first) = rx.recv().await {
            // 按住不放时，系统会按自己的速率连续发 keydown（就是记事本里按住 a
            // 的节奏），钩子每个都 try_send 过来。这里**不再给每次派发加固定
            // 睡眠**：原来那样睡 150ms，比系统慢太多，而且睡的时候事件还在通道
            // 里堆 —— 表现就是「按着 F1 音量一格格爬，松手了还在爬」。
            //
            // 现在：先把握着的这一段里**同一颗键**的积压折叠成一个，再立刻派发。
            let mut batch = vec![first];
            while let Ok(next) = rx.try_recv() {
                if batch.last() != Some(&next) {
                    batch.push(next);
                }
            }
            for id in batch {
                // 刚发过同一颗键（小于防抖下限）就跳过，避免一次按下算两次
                if let Some((last_id, at)) = last_fired {
                    if last_id == id && at.elapsed() < REPEAT_FLOOR {
                        continue;
                    }
                }
                last_fired = Some((id, std::time::Instant::now()));
                let Some(target) = lookup(id) else { continue };
                // 菜单开着 + 要「执行 / 只弹一支」：先收起来（焦点还给原窗口），
                // 否则抓到的选中内容是空的。主菜单那一键不能这么干 —— 它自己会 toggle。
                let close_first = matches!(
                    target,
                    Target::Item(_) | Target::Submenu(_) | Target::Magic
                );
                if close_first {
                    let was_open = cx.update(|app| crate::popup::is_open(app));
                    if was_open {
                        let _ = cx.update(|app| crate::popup::close_all(app));
                        cx.background_executor().timer(FOCUS_BACK).await;
                    }
                }
                let _ = cx.update(move |app| dispatch(target, app));
            }
        }
    })
    .detach();

    sync(cx);
    println!(
        "[popup-menu] 全局快捷键已就绪（钩子模式，{} 个）",
        registered()
    );
}

/// 按当前设置重建整张表。设置一变就调（`settings::update` 末尾）。
pub fn sync(cx: &mut App) {
    // 1) 期望的绑定：主菜单两颗 + 一键直达一颗 + 每个开了「触发快捷键」的条目
    let mut wanted: Vec<Wanted> = Vec::new();
    let popup = settings::read(|settings| settings.popup_hotkey.trim().to_string());
    let popup = if popup.is_empty() {
        settings::DEFAULT_POPUP_HOTKEY.to_string()
    } else {
        popup
    };
    let popup_sided = settings::read(|settings| settings.popup_hotkey_sided);
    wanted.push(Wanted {
        text: popup,
        target: Target::Popup,
        sided: popup_sided,
        when: String::new(),
        repeat: false,
    });
    // 「不抓选中内容」的那一颗：留空 = 不注册
    let (noselect, noselect_sided) = settings::read(|settings| {
        (
            settings.popup_hotkey_noselect.trim().to_string(),
            settings.popup_hotkey_noselect_sided,
        )
    });
    if !noselect.is_empty() {
        wanted.push(Wanted {
            text: noselect,
            target: Target::PopupNoSelect,
            sided: noselect_sided,
            when: String::new(),
            repeat: false,
        });
    }
    // 一键直达：自己配了键才单独注册。**留空 = 跟弹出菜单共用那一颗**
    // （按下先问规则，一条不中再照常弹菜单），所以这里不建绑定 —— 共用同一颗时
    // 再建一条就是「一个键两条绑定」，后建的那条永远轮不到。
    let magic = settings::read(|settings| settings.magic.clone());
    // 一键直达**有意**和弹出菜单共用同一颗键（`shares_popup_hotkey()`）：
    // 那种情况下它不该算「占用」，否则设置页一直红着报重复。
    let magic_shares = magic.hotkey.trim().is_empty() || crate::magic::shares_popup_hotkey();
    if magic.enabled && !magic_shares {
        wanted.push(Wanted {
            text: magic.hotkey.trim().to_string(),
            target: Target::Magic,
            sided: magic.sided,
            when: String::new(),
            repeat: false,
        });
    }
    // 每套菜单配置自己的呼出键（原版「菜单1 / 菜单2」同时可用的那种感觉）
    let profile_hotkeys = settings::read(|settings| settings.profile_hotkeys.clone());
    for (profile, hotkey) in profile_hotkeys {
        let hotkey = hotkey.trim();
        if hotkey.is_empty() {
            continue;
        }
        wanted.push(Wanted {
            text: hotkey.to_string(),
            target: Target::Profile(profile),
            sided: false,
            when: String::new(),
            repeat: false,
        });
    }
    // 极简搜索框：自己一颗键，没开 / 没填就不注册
    let quick = settings::read(|settings| settings.quick_search.clone());
    if quick.enabled && !quick.hotkey.trim().is_empty() {
        wanted.push(Wanted {
            text: quick.hotkey.trim().to_string(),
            target: Target::QuickSearch,
            sided: quick.sided,
            when: String::new(),
            repeat: false,
        });
    }
    settings::read(|settings| collect_hotkeys(&settings.items, &mut wanted, None));
    // 其它菜单配置：只有它自己勾了「非当前配置也生效」才注册它的快捷键。
    // 默认关 —— 几套配置里常有重复的键，全注册会互相抢。
    let current_profile = settings::read(|settings| settings.effective_profile());
    for name in crate::menu_files::list() {
        if name == current_profile {
            continue;
        }
        let Some(file) = crate::menu_files::load(&name) else {
            continue;
        };
        if !file.hotkeys_when_inactive {
            continue;
        }
        collect_hotkeys(&file.items, &mut wanted, Some(&name));
    }

    // 2) 解析 + 去重
    let mut problems = Vec::new();
    let mut next: Vec<Binding> = Vec::new();
    for item in wanted {
        let text = item.text;
        // 写错了 / 单按鼠标左右键：保留上一次能用的那一颗，别把用户原本能用的快捷键弄丢
        let parsed = match (reason(&text), parse(&text)) {
            (Some(problem), _) => {
                keep_old(&text, item.target.clone(), &mut next);
                problems.push(problem_line(&text, problem));
                continue;
            }
            (None, Some(combo)) => combo,
            (None, None) => {
                keep_old(&text, item.target.clone(), &mut next);
                problems.push(problem_line(
                    &text,
                    crate::i18n::either("不是合法的快捷键", "not a valid hotkey"),
                ));
                continue;
            }
        };
        let combo = parsed;
        // 生效条件写错：这条不生效（但也别把用户原本能用的绑弄丢）
        let when = crate::when::compile(&item.when);
        let conditional = !item.when.trim().is_empty();
        if let Some(problem) = when.problems().first() {
            problems.push(if crate::i18n::is_english() {
                format!(
                    "{text} has a broken condition ({}), so it never fires",
                    problem
                )
            } else {
                format!("{text} 的生效条件写错了（{problem}），这条不会触发")
            });
        }
        // 两条「会不会撞」不看写法定成一样，而是看**实际能不能同时命中**
        // （`RAlt+0` 和 `Alt+0` 写法不同，但按右 Alt 时两条都满足）
        //
        // 带生效条件的（局部快捷键）只有在**两边条件一模一样**时才真会同时响：
        // 一个只在 QQ 里、一个只在微信里，静态判不出来，不该吓唬用户。
        if let Some(clash) = next
            .iter()
            .find(|binding| binding.combo.overlaps(&combo, binding.sided, item.sided))
        {
            if !conditional || !clash.conditional || same_scope(&item.when, &clash.when_text) {
                problems.push(if crate::i18n::is_english() {
                    format!(
                        "{text} is already used by \"{}\" - only the first one works",
                        describe(&clash.target)
                    )
                } else {
                    format!(
                        "{text} 已经被「{}」占用了，同一条只有先设置的那个生效",
                        describe(&clash.target)
                    )
                });
                continue;
            }
        }
        let raw_text = text.clone();
        next.push(Binding {
            id: next.len() as u32 + 1,
            text: raw_text,
            combo,
            target: item.target,
            sided: item.sided,
            when,
            conditional,
            when_text: item.when.clone(),
            repeat: item.repeat,
        });
    }

    if std::env::var_os("GPUI_MENU_DEBUG_HOTKEY").is_some() {
        for binding in &next {
            eprintln!(
                "[hotkey] 绑定 #{} {:?} -> {:?}",
                binding.id, binding.combo, binding.target
            );
        }
    }
    // **双键组合排在前面**：`~LButton+`` 和单键 ` 同时存在时，按住左键再按
    // ` 应该走组合那一条（原版 RunAny 就是这个顺序）。以前按表的插入顺序匹配，
    // 先注册的单键 ` 会抢先命中，组合永远轮不到。
    next.sort_by_key(|binding| binding.combo.second.is_none());
    for (index, binding) in next.iter_mut().enumerate() {
        binding.id = index as u32 + 1;
    }
    let count = next.len();
    if let Ok(mut table) = TABLE.lock() {
        *table = next;
    }
    // 问题只在「跟上次不一样」时打一遍日志，免得每次改设置都刷屏
    let before = PROBLEMS.with(|slot| slot.borrow().clone());
    if before != problems {
        for problem in &problems {
            eprintln!("[popup-menu] 快捷键：{problem}");
        }
    }
    PROBLEMS.with(|slot| *slot.borrow_mut() = problems);
    let _ = (cx, count);
}

/// 一条「想要注册的快捷键」（还没解析）。
struct Wanted {
    text: String,
    target: Target,
    sided: bool,
    when: String,
    repeat: bool,
}

/// 这一条没生效：把上一次能用的那颗原样接回去（别因为改坏一行就全没了）。
fn keep_old(text: &str, target: Target, next: &mut Vec<Binding>) {
    let _ = text;
    let old = TABLE.lock().ok().and_then(|table| {
        table
            .iter()
            .find(|binding| binding.target == target)
            .map(|binding| Binding {
                id: 0, // 下面按顺序重排
                text: binding.text.clone(),
                combo: binding.combo,
                target: binding.target.clone(),
                sided: binding.sided,
                when: crate::when::Conditions::default(),
                conditional: false,
                when_text: String::new(),
                repeat: binding.repeat,
            })
    });
    if let Some(binding) = old {
        next.push(Binding {
            id: next.len() as u32 + 1,
            ..binding
        });
    }
}

/// `「X」用不了：原因` / `"X" cannot be used: reason`
fn problem_line(text: &str, problem: &str) -> String {
    if crate::i18n::is_english() {
        format!("\"{text}\" cannot be used - {problem}")
    } else {
        format!("「{text}」用不了：{problem}")
    }
}

/// 树里所有「配了触发快捷键」的条目（禁用的、分隔线不算）。
///
/// 每个条目有**两颗**键：全局的 `hotkey` 和「只在某些窗口里生效」的
/// `hotkey_local`。两颗都各自占一个坑，互不影响。
fn collect_hotkeys(
    items: &[settings::ItemSetting],
    out: &mut Vec<Wanted>,
    profile: Option<&str>,
) {
    for item in items {
        if item.enabled && item.kind != ItemKind::Separator {
            let target = || match profile {
                // 别的配置里的项：记下「哪套配置 + 哪个 id」，执行时读文件
                Some(name) => Target::ForeignItem {
                    profile: name.to_string(),
                    id: item.id.clone(),
                },
                _ => {
                    if item.is_submenu() {
                        Target::Submenu(item.id.clone())
                    } else {
                        Target::Item(item.id.clone())
                    }
                }
            };
            let text = item.hotkey.trim();
            if !text.is_empty() {
                out.push(Wanted {
                    text: text.to_string(),
                    target: target(),
                    sided: item.hotkey_sided,
                    when: String::new(),
                    repeat: item.repeat,
                });
            }
            let local = item.hotkey_local.trim();
            if !local.is_empty() {
                out.push(Wanted {
                    text: local.to_string(),
                    target: target(),
                    sided: item.hotkey_local_sided,
                    when: item.hotkey_local_when.clone(),
                    repeat: item.repeat,
                });
            }
        }
        collect_hotkeys(&item.children, out, profile);
    }
}

/// 在一棵菜单树里按 id 找项（给「别的配置」执行用）。
fn find_item<'a>(
    items: &'a [settings::ItemSetting],
    id: &str,
) -> Option<&'a settings::ItemSetting> {
    for item in items {
        if item.id == id {
            return Some(item);
        }
        if let Some(found) = find_item(&item.children, id) {
            return Some(found);
        }
    }
    None
}

/// 在一棵菜单树里按 id 找名字（给「别的配置」显示用）。
fn find_item_label(items: &[settings::ItemSetting], id: &str) -> Option<String> {
    for item in items {
        if item.id == id {
            return Some(if item.label.trim().is_empty() {
                crate::i18n::t("未命名的菜单项").to_string()
            } else {
                item.label.clone()
            });
        }
        if let Some(found) = find_item_label(&item.children, id) {
            return Some(found);
        }
    }
    None
}

fn lookup(id: u32) -> Option<Target> {
    TABLE
        .lock()
        .ok()?
        .iter()
        .find(|binding| binding.id == id)
        .map(|binding| binding.target.clone())
}

/// 钩子那一关：这个按键是不是哪个快捷键要的？是就吞掉。
///
/// 只看「按下」：抬起留给系统自己派发（吞掉的话有些程序会以为键卡住了）。
///
/// 顺序：先按组合键筛，再问**生效条件** —— 条件不满足时**不吞键**，
/// 那个组合在这个程序里还是它本来的意思（这就是 `#If` 的语义）。
/// 此刻还按着的键（双键组合 `1+2` 靠它判断「1 是不是还按着」）
static HELD: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u16>>> =
    std::sync::OnceLock::new();

fn held_now() -> std::collections::HashSet<u16> {
    // 同样用 try_lock：拿不到就当「这一刻没有按着别的键」，
    // 宁可组合判定偶尔不中，也不能阻塞钩子。
    HELD.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .try_lock()
        .map(|set| set.clone())
        .unwrap_or_default()
}

/// `Up` 后缀的条目：按键**抬起**这一刻触发。`~` 前缀同样生效。
fn on_key_up(raw: RawKey) -> bool {
    let mut cx = CtxOnce::new();
    let blocked = crate::settings::foreground_blocked();
    let physical = win32::modifier_state();
    let caps_on = win32::caps_lock_on();
    // **只用 try_lock**：主线程正在重建表时宁可这一下不处理（按键照常输出），
    // 也不能把低层钩子卡住（卡住 = 整台机器的输入都停了）。
    let Ok(table) = TABLE.try_lock() else {
        return false;
    };
    let debug = std::env::var_os("GPUI_MENU_DEBUG_HOTKEY").is_some();
    let mut swallow = false;
    for binding in table.iter() {
        if !binding.combo.on_up {
            continue;
        }
        // 双键组合（`RButton+A Up`）等的是**第二颗**抬起
        let trigger = binding.combo.second.unwrap_or(binding.combo.key);
        if trigger != Key::Vk(raw.vk) {
            continue;
        }
        // 组合的第一颗**必须还按着**：否则单按 A 就会触发 `RButton+A Up`
        // （用户实测：「没按右键，只按 1 也弹菜单」）。
        if let Some(first) = binding.combo.second.map(|_| binding.combo.key) {
            if !first_still_armed(first) {
                continue;
            }
        }
        // 修饰键按当前状态比（松手的先后顺序不同，这里不做额外要求）
        let probe = Combo { key: trigger, second: None, ..binding.combo };
        if !probe.fits_with(Key::Vk(raw.vk), &physical, binding.sided, caps_on, &|_| true) {
            continue;
        }
        if !cx.ok(&binding.when) {
            continue;
        }
        if debug {
            hotkey_log(&format!("[hotkey] up 命中 #{} -> {:?}", binding.id, binding.target));
        }
        if blocked {
            return false;
        }
        // 组合的第一颗是鼠标键时：它的 up 要吞掉，否则松开右键会弹出
        // 目标程序自己的右键菜单（down 那一下已经按组合预吞了）
        if let Key::Mouse(p) = binding.combo.key {
            if binding.combo.second.is_some() && !binding.combo.gentle {
                crate::win32::consume_mouse_combo(mouse_bit(p));
            }
        }
        send(binding.id);
        swallow = !binding.combo.gentle;
        break;
    }
    swallow
}

fn hook_watchdog(started: std::time::Instant, what: &str) {
    if std::env::var_os("GPUI_MENU_DEBUG_HOTKEY").is_none() {
        return;
    }
    let spent = started.elapsed();
    if spent > std::time::Duration::from_millis(30) {
        hotkey_log(&format!(
            "[hotkey] ⚠ {} 在钩子里花了 {}ms（超过 Windows 的低层钩子预算就会冻结全局输入）",
            what,
            spent.as_millis()
        ));
    }
}

/// 「按下 CapsLock 被当作前缀吞掉了，还没决定要不要补切换」。
///
/// `CapsLock+J` 这种前缀热键：按下先吞（不切大小写）。
/// - 若只是**单按** CapsLock：松手时（抬起分支）补发一次 CapsLock → 正常切换；
/// - 若按住期间按了 `CapsLock+J`：命中处把这里清掉 → 不补发 → 不切大小写。
static CAPS_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 一条组合是不是「CapsLock 当前缀键 + 第二颗」（`CapsLock+J` 这种）。
fn is_caps_prefix(combo: &Combo) -> bool {
    const VK_CAPITAL: u16 = 0x14;
    combo.key == Key::Vk(VK_CAPITAL) && combo.second.is_some()
}

/// 按下 CapsLock 这一下能不能吞（当作前缀键）？
///
/// 表里有「CapsLock 前缀 + 第二颗」并且**没写 `~`** 的绑定、修饰键和生效条件
/// 满足、前台也不在禁用应用里时吞。没这类绑定（含只配了 `~CapsLock+J` 想保留
/// 原功能）时照常放行。
fn caps_lock_prefix_active() -> bool {
    const VK_CAPITAL: u16 = 0x14;
    if crate::settings::foreground_blocked() {
        return false;
    }
    let Ok(table) = TABLE.try_lock() else {
        return false;
    };
    let physical = win32::modifier_state();
    let mut cx = CtxOnce::new();
    for binding in table.iter() {
        if binding.combo.key != Key::Vk(VK_CAPITAL) || binding.combo.second.is_none() {
            continue;
        }
        // `~` = 保留按键原有功能（CapsLock 照常切大小写）
        if binding.combo.gentle {
            continue;
        }
        if !binding.combo.mods_fit(&physical, binding.sided) {
            continue;
        }
        if !cx.ok(&binding.when) {
            continue;
        }
        return true;
    }
    false
}

/// 单按 CapsLock 的补发：松手后隔几毫秒注入一次 CapsLock 按下+抬起。
///
/// 要在**物理键抬起之后**再注入（那时系统认为 CapsLock 是 up，注入的 down 才算
/// 一次新的按下 → 才会切换）。钩子里直接注入时物理键还按着，系统当成 auto-repeat
/// 不切换（实测状态翻不回来）。注入带 `INJECT_MAGIC`，我们自己的钩子看到标记
/// 会直接放行。
fn schedule_caps_fixup() {
    crate::runlog::note("[hotkey] CapsLock 单按：补发大小写切换");
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(12));
        win32::toggle_caps_lock_injected();
    });
}

fn on_key(raw: RawKey) -> bool {
    const VK_CAPITAL: u16 = 0x14;
    // 暂停中：一颗键都不碰（不执行、也不吞），行为回到「没装这个软件」
    if crate::suspend::active() {
        return false;
    }
    let started = std::time::Instant::now();
    // 抬起：先看有没有「`Up` 后缀」的条目要在这一刻触发，再维护按住表
    if !raw.down {
        // CapsLock 抬起：按下的那一下被吞了（当前缀），如果期间没被前缀热键
        // 用掉（pending 仍为 true）= 单按 —— 现在补发一次，正常切换大小写。
        if raw.vk == VK_CAPITAL
            && CAPS_PENDING.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            schedule_caps_fixup();
        }
        let fired = on_key_up(raw);
        // 松手立刻停掉连发（不等连发线程下一轮醒来）；清掉状态也避免再按同键时
        // 撞上旧线程的清理窗口。
        stop_repeat(RepeatTrigger::Key(raw.vk));
        hook_watchdog(started, "按键抬起");
        // try_lock：拿不到就跳过（顶多这一颗键的「按着」状态晚一点清掉）
        if let Ok(mut set) = HELD
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
            .try_lock()
        {
            set.remove(&raw.vk);
        }
        return fired;
    }
    if let Ok(mut set) = HELD
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .try_lock()
    {
        set.insert(raw.vk);
    }
    // CapsLock 自己永远不触发（它只是开关键）。
    //
    // 有 CapsLock 前缀热键时先吞下这一下（别立刻切大小写）：若只是单按，
    // 抬起分支会补发切换（照常切大小写）；若按住期间按了 `CapsLock+J`，
    // 命中处清掉 pending、不补发（组合键不切大小写），和 AHK 的 `CapsLock & J`
    // 一个效果。没有这类绑定时照常放行。
    if raw.vk == VK_CAPITAL {
        if caps_lock_prefix_active() {
            CAPS_PENDING.store(true, std::sync::atomic::Ordering::SeqCst);
            return true;
        }
        return false;
    }
    // 修饰键本身不触发（`Ctrl+Alt+M` 里的 Ctrl 不能算「按下了 M」）
    if is_modifier_vk(raw.vk) {
        return false;
    }
    let physical = win32::modifier_state();
    // **只用 try_lock**：主线程正在重建表时宁可这一下不处理（按键照常输出），
    // 也不能把低层钩子卡住（卡住 = 整台机器的输入都停了）。
    let Ok(table) = TABLE.try_lock() else {
        return false;
    };
    let debug = std::env::var_os("GPUI_MENU_DEBUG_HOTKEY").is_some();
    if debug {
        hotkey_log(&format!(
            "[hotkey] vk={:#04x} mods={physical:?} table={} mouse={:?}",
            raw.vk,
            table.len(),
            crate::win32::mouse_buttons_down()
        ));
    }
    // 「按住连发」接管了这一颗：系统自己的自动重复 keydown 不再重复执行
    if REPEAT_ITEM.load(std::sync::atomic::Ordering::SeqCst) != 0
        && REPEAT_ON.load(std::sync::atomic::Ordering::SeqCst) == trigger_code(RepeatTrigger::Key(raw.vk))
    {
        return true;
    }
    let mut cx = CtxOnce::new();
    let blocked = crate::settings::foreground_blocked();
    let caps_on = win32::caps_lock_on();
    let held = held_now();
    // 鼠标键也得能当「先按住的那颗」（`RButton+A`）：直接问系统它按着没
    let buttons = win32::mouse_buttons_down();
    let mouse_held = |part: MousePart| match part {
        MousePart::Left => buttons[0],
        MousePart::Right => buttons[1],
        MousePart::Middle => buttons[2],
        MousePart::X1 => buttons[3],
        MousePart::X2 => buttons[4],
        MousePart::WheelUp | MousePart::WheelDown => false,
    };
    for binding in table.iter() {
        // `Up` 后缀的条目等抬起那一拍，这里不碰、也不吞
        if binding.combo.on_up {
            continue;
        }
        let is_held = |key: Key| match key {
            Key::Vk(vk) => held.contains(&vk),
            Key::Mouse(part) => mouse_held(part),
        };
        if !binding
            .combo
            .fits_with(Key::Vk(raw.vk), &physical, binding.sided, caps_on, &is_held)
        {
            continue;
        }
        // `RButton+A` 这种：触发靠的是 A，但右键还按着 —— 抬起时把它吞掉，
        // 不然松开右键会弹出目标程序自己的右键菜单（用户实测）。
        if let Key::Mouse(p) = binding.combo.key {
            // `~` 前缀的条目不占用这次按键：不吞、也不记「用掉了」
            if binding.combo.second.is_some() && !binding.combo.gentle {
                crate::win32::consume_mouse_combo(mouse_bit(p));
            }
        }
        // 只有条件里写了 `mouse.` 才去取鼠标下那扇窗口：钩子里每按一个键都要判，
        // 多取一份现场就多一次开进程句柄
        if !cx.ok(&binding.when) {
            if debug {
                eprintln!("[hotkey] #{} 组合对上了，但生效条件不满足", binding.id);
            }
            continue;
        }
        // **禁用应用（黑名单）里不吞键**：不执行这条，但按键照常输出
        if blocked {
            if debug {
                hotkey_log(&format!("[hotkey] #{} 命中但前台被禁用，放行", binding.id));
            }
            return false;
        }
        crate::runlog::note(&format!(
            "[hotkey] 命中 键={:?} vk={:#04x} ext_vk={:#04x} -> {:?}",
            binding.text, raw.vk, raw.vk, binding.target
        ));
        if debug {
            hotkey_log(&format!("[hotkey] 命中 #{} -> {:?}", binding.id, binding.target));
        }
        // CapsLock 前缀热键命中（`CapsLock+J`，没写 `~`）：这次按下就不算「单按」了，
        // 清掉 pending —— 松手时不补发切换，组合键不切大小写。`~` 的不清（保留原功能）。
        if !binding.combo.gentle && is_caps_prefix(&binding.combo) {
            CAPS_PENDING.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        send(binding.id);
        // 「按住连发」：按住不放就按设置里的延迟 / 速率反复执行这一项
        if let Target::Item(_) = &binding.target {
            if binding.repeat {
                let trigger = match binding.combo.second {
                    Some(Key::Mouse(part)) => RepeatTrigger::Mouse(part),
                    _ => RepeatTrigger::Key(raw.vk),
                };
                // 连发要送**这条绑定的编号**（消费端按 binding.id 查表）；
                // 以前送的是菜单项字符串的哈希，lookup 永远查不到 = 连发没生效，
                // 长按只剩 Windows 自动重复的 keydown 一下下全走完整执行链。
                start_repeat(binding.id, trigger);
            }
        }
        hook_watchdog(started, "按键按下");
        return !binding.combo.gentle;
    }
    hook_watchdog(started, "按键按下（没命中）");
    false
}

/// 鼠标键 → 内部状态位（和 win32 里那份一致）。

/// 「组合的第一颗现在还按着吗」。
///
/// 鼠标那一颗用**钩子自己记的位图**（`MOUSE_BITS`）：现在吞键前后都会更新，
/// 所以它反映的是真实物理状态 —— 和 AHK 的做法一致（自己维护按键状态，
/// 不问系统、也不靠计时）。键盘的第一颗用按住表。
fn first_still_armed(key: Key) -> bool {
    match key {
        Key::Vk(vk) => held_now().contains(&vk),
        Key::Mouse(part) => {
            let buttons = win32::mouse_buttons_down();
            match part {
                MousePart::Left => buttons[0],
                MousePart::Right => buttons[1],
                MousePart::Middle => buttons[2],
                MousePart::X1 => buttons[3],
                MousePart::X2 => buttons[4],
                MousePart::WheelUp | MousePart::WheelDown => false,
            }
        }
    }
}

fn mouse_bit(part: MousePart) -> u8 {
    match part {
        MousePart::Left => 1,
        MousePart::Right => 2,
        MousePart::Middle => 4,
        MousePart::X1 => 8,
        MousePart::X2 => 16,
        MousePart::WheelUp | MousePart::WheelDown => 0,
    }
}

/// 鼠标那一关：侧键 / 中键 / 左右键 / 滚轮上下能不能当快捷键。
fn on_mouse(raw: RawMouse) -> bool {
    let part = match (raw.button, raw.wheel.signum()) {
        (Some(MouseKind::Left), _) => MousePart::Left,
        (Some(MouseKind::Right), _) => MousePart::Right,
        (Some(MouseKind::Middle), _) => MousePart::Middle,
        (Some(MouseKind::X1), _) => MousePart::X1,
        (Some(MouseKind::X2), _) => MousePart::X2,
        (None, 1) => MousePart::WheelUp,
        (None, -1) => MousePart::WheelDown,
        _ => return false,
    };
    let physical = win32::modifier_state();
    // **只用 try_lock**：主线程正在重建表时宁可这一下不处理（按键照常输出），
    // 也不能把低层钩子卡住（卡住 = 整台机器的输入都停了）。
    let Ok(table) = TABLE.try_lock() else {
        return false;
    };
    let debug = std::env::var_os("GPUI_MENU_DEBUG_HOTKEY").is_some();
    if debug {
        hotkey_log(&format!(
            "[hotkey] mouse={part:?} mods={physical:?} table={} down={:?}",
            table.len(),
            crate::win32::mouse_buttons_down()
        ));
    }
    // 「第二颗也是鼠标」的组合（`RButton+LButton`）要靠这一份真实按键状态判：
    // 以前这里用的是 `fits()`，它内部把「第一颗按着吗」当成 false，
    // 于是所有鼠标+鼠标的组合永远匹配不上（用户实测）。
    let mut cx = CtxOnce::new();
    let blocked = crate::settings::foreground_blocked();
    let held_keys = held_now();
    // 「这颗鼠标键是某条组合的第一颗」：按下先吞掉。
    //
    // 为什么不放过去再吞 up：目标程序已经收到 down 了，我们再吞 up，
    // 它就会认为「这个键一直按着」—— 用户实测：`RButton+1` 之后右键像卡住一样，
    // `LButton+1` 之后左键一直按着（拖拽状态回不来）。
    // 所以按下就吞、抬起也吞，目标程序一次都收不到（AHK 的 `RButton & 1` 就是这个行为）。
    // `~` 前缀的条目不预吞 —— 那是用户明确要「保留原功能」。
    let first_of_chord = table.iter().any(|binding| {
        matches!(binding.combo.key, Key::Mouse(p) if p == part)
            && binding.combo.second.is_some()
            && !binding.combo.gentle
    });
    if first_of_chord {
        // 例外：这一刻它同时是另一条组合的**第二颗**（`~S+RButton` 里 S 已经按着），
        // 那就让它走正常的匹配流程，不要被预吞拦下。
        let as_second_ready = table.iter().any(|binding| {
            binding.combo.second == Some(Key::Mouse(part))
                && match binding.combo.key {
                    Key::Vk(vk) => held_keys.contains(&vk),
                    Key::Mouse(p) => {
                        let buttons = win32::mouse_buttons_down();
                        match p {
                            MousePart::Left => buttons[0],
                            MousePart::Right => buttons[1],
                            MousePart::Middle => buttons[2],
                            MousePart::X1 => buttons[3],
                            MousePart::X2 => buttons[4],
                            MousePart::WheelUp | MousePart::WheelDown => false,
                        }
                    }
                }
        });
        if !as_second_ready {
            crate::win32::arm_mouse_combo(mouse_bit(part));
            // 这颗键**同时**还单独绑了动作（`XButton2` 弹菜单 + `XButton2+X`）：
            // 按下先吞（免得左/右键状态卡住），短窗口内没有第二颗键就执行那条单键绑定。
            let plain = table.iter().find_map(|binding| {
                if binding.combo.second.is_none()
                    && matches!(binding.combo.key, Key::Mouse(p) if p == part)
                {
                    Some(binding.id)
                } else {
                    None
                }
            });
            if let Some(id) = plain {
                // AHK v1 的做法：前缀键**自己的动作放到抬起时**再决定 ——
                // 抬起那一刻如果后缀键没按下，就执行它；按下了就只执行组合。
                // 这样单按侧键没有人为延迟，也不用猜一个「组合窗口」。
                crate::win32::mark_mouse_plain(mouse_bit(part));
                PLAIN_PENDING.store(id, std::sync::atomic::Ordering::SeqCst);
            }
            return true;
        }
    }
    let held_mouse = win32::mouse_buttons_down();
    let caps_on = win32::caps_lock_on();
    for binding in table.iter() {
        // `Up` 后缀的鼠标组合等抬起那一拍（这里只管按下）
        if binding.combo.on_up {
            continue;
        }
        let is_held = |key: Key| match key {
            Key::Vk(vk) => held_keys.contains(&vk),
            Key::Mouse(p) => match p {
                MousePart::Left => held_mouse[0],
                MousePart::Right => held_mouse[1],
                MousePart::Middle => held_mouse[2],
                MousePart::X1 => held_mouse[3],
                MousePart::X2 => held_mouse[4],
                MousePart::WheelUp | MousePart::WheelDown => false,
            },
        };
        if !binding.combo.fits_with(
            Key::Mouse(part),
            &physical,
            binding.sided,
            caps_on,
            &is_held,
        ) {
            continue;
        }
        // 只有条件里写了 `mouse.` 才去取鼠标下那扇窗口：钩子里每按一个键都要判，
        // 多取一份现场就多一次开进程句柄
        if !cx.ok(&binding.when) {
            if debug {
                eprintln!("[hotkey] #{} 组合对上了，但生效条件不满足", binding.id);
            }
            continue;
        }
        // **禁用应用（黑名单）里不吞键**：不执行这条，但按键照常输出
        if blocked {
            if debug {
                hotkey_log(&format!("[hotkey] #{} 命中但前台被禁用，放行", binding.id));
            }
            return false;
        }
        // 鼠标这一下算用掉了：抬起时要吞掉 up（别让目标程序弹自己的右键菜单）。
        // 组合里的**每一颗**鼠标键都要标记 —— 只标当前这颗的话，`RButton+LButton`
        // 用完松开右键仍会补发一次点击，目标程序照样弹出它自己的右键菜单。
        // `~` 前缀的条目**不**占用这次点击（AHK 的波浪号语义）。
        if !binding.combo.gentle {
            crate::win32::consume_mouse_combo(mouse_bit(part));
            if let Key::Mouse(first) = binding.combo.key {
                if binding.combo.second.is_some() {
                    crate::win32::consume_mouse_combo(mouse_bit(first));
                }
            }
            if let Some(Key::Mouse(second)) = binding.combo.second {
                crate::win32::consume_mouse_combo(mouse_bit(second));
            }
        }
        if debug {
            hotkey_log(&format!("[hotkey] 命中 #{} -> {:?}", binding.id, binding.target));
        }
        // CapsLock 前缀热键命中（`CapsLock+J`，没写 `~`）：这次按下就不算「单按」了，
        // 清掉 pending —— 松手时不补发切换，组合键不切大小写。`~` 的不清（保留原功能）。
        if !binding.combo.gentle && is_caps_prefix(&binding.combo) {
            CAPS_PENDING.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        send(binding.id);
        return !binding.combo.gentle;
    }
    false
}

/// 八颗修饰键的虚拟键码（钩子里要跳过它们）。
fn is_modifier_vk(vk: u16) -> bool {
    matches!(vk, 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// 热键调试日志：既打 stderr，也**写文件**。
///
/// GUI 程序（windows 子系统）没有控制台，`eprintln!` 用户根本看不到 ——
/// 排查「按了没反应」时只能写成文件让用户发回来。
fn hotkey_log(text: &str) {
    if std::env::var_os("GPUI_MENU_DEBUG_HOTKEY").is_none() {
        return;
    }
    eprintln!("{text}");
    use std::io::Write;
    let path = std::env::temp_dir().join("runany-hotkey.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(file, "{text}");
    }
}

/// 连发时盯着的「还在按着的是什么」。
#[derive(Clone, Copy, PartialEq, Eq)]
enum RepeatTrigger {
    Key(u16),
    Mouse(MousePart),
}

/// 正在连发的那一颗（0 = 没有）。
static REPEAT_ON: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 正在连发的菜单项（用来忽略系统自己的自动重复 keydown，避免双倍速率）。
static REPEAT_ITEM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 连发代次：每次开始 / 停止都 +1，旧线程看到代次变了就安静退出，
/// 不会把新一次按住的状态清掉。
static REPEAT_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn trigger_code(trigger: RepeatTrigger) -> u32 {
    match trigger {
        RepeatTrigger::Key(vk) => 0x1_0000 | vk as u32,
        RepeatTrigger::Mouse(part) => 0x2_0000 | mouse_bit(part) as u32,
    }
}

fn trigger_held(trigger: RepeatTrigger) -> bool {
    match trigger {
        // 用钩子自己维护的按住表（和组合键判定同一份）：低层钩子吞掉按键后
        // `GetAsyncKeyState` 在部分情况下读不到按下状态，连发线程一上来就以为
        // 已经松手退出，长按只剩系统慢吞吞的自动重复（用户看到的「缓慢增减」）。
        RepeatTrigger::Key(vk) => HELD
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
            .try_lock()
            .map(|set| set.contains(&vk))
            .unwrap_or_else(|_| {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
                unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
            }),
        RepeatTrigger::Mouse(part) => {
            let buttons = win32::mouse_buttons_down();
            match part {
                MousePart::Left => buttons[0],
                MousePart::Right => buttons[1],
                MousePart::Middle => buttons[2],
                MousePart::X1 => buttons[3],
                MousePart::X2 => buttons[4],
                MousePart::WheelUp | MousePart::WheelDown => false,
            }
        }
    }
}

/// 松开按键时立刻停掉对应的连发（清状态 + 换代次让旧线程退出）。
fn stop_repeat(trigger: RepeatTrigger) {
    let code = trigger_code(trigger);
    if REPEAT_ON.load(std::sync::atomic::Ordering::SeqCst) == code {
        REPEAT_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        REPEAT_ON.store(0, std::sync::atomic::Ordering::SeqCst);
        REPEAT_ITEM.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 开始一条连发线程。
///
/// 同一颗键按住期间系统自己发来的重复 keydown 在 `on_key` 里就被吞掉了，
/// 不会叠出第二条线程。
fn start_repeat(item: u32, trigger: RepeatTrigger) -> bool {
    let code = trigger_code(trigger);
    let gen = REPEAT_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    REPEAT_ON.store(code, std::sync::atomic::Ordering::SeqCst);
    REPEAT_ITEM.store(item, std::sync::atomic::Ordering::SeqCst);
    std::thread::spawn(move || {
        let (delay, rate) = crate::settings::repeat_timing();
        // 按住要一直等到延迟结束；期间松手了就直接退
        let started = std::time::Instant::now();
        let delay = std::time::Duration::from_millis(delay as u64);
        while started.elapsed() < delay {
            if REPEAT_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen
                || !trigger_held(trigger)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        let interval = (1000 / rate.max(1)).max(10) as u64;
        let mut fired = 0u32;
        while REPEAT_GEN.load(std::sync::atomic::Ordering::SeqCst) == gen
            && trigger_held(trigger)
        {
            send(item);
            fired += 1;
            // 兜底：一直按着也别无限跑（10 分钟）
            if fired > 60 * 600 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(interval));
        }
        // 只有这一轮还是最新的才清状态（避免旧线程把新按下的连发清掉）
        if REPEAT_GEN
            .compare_exchange(
                gen,
                0,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
        {
            REPEAT_ON.store(0, std::sync::atomic::Ordering::SeqCst);
            REPEAT_ITEM.store(0, std::sync::atomic::Ordering::SeqCst);
        }
    });
    false
}

/// 一次按键里的生效条件判定：现场（`input_context`）**只取一次**。
///
/// 以前每条绑定都各自 `win32::input_context(...)` 一次，而它要
/// `OpenProcess` + 查进程路径 + 取窗口类名 —— 19 条绑定 × 每次按键 = 几十次
/// 进程查询，钩子线程直接被拖过 Windows 的低层钩子超时（1 秒），
/// 系统就把钩子摘掉：用户看到的就是「菜单卡死、动不了」。
struct CtxOnce {
    plain: Option<crate::when::Context>,
    mouse: Option<crate::when::Context>,
}

impl CtxOnce {
    fn new() -> Self {
        Self {
            plain: None,
            mouse: None,
        }
    }

    /// 没有条件的绑定直接放行（大多数情况，零开销）。
    fn ok(&mut self, conditions: &crate::when::Conditions) -> bool {
        if conditions.is_empty() {
            return conditions.problems().is_empty();
        }
        if conditions.needs_mouse() {
            let ctx = self
                .mouse
                .get_or_insert_with(|| win32::input_context(true));
            conditions.matches(ctx)
        } else {
            let ctx = self
                .plain
                .get_or_insert_with(|| win32::input_context(false));
            conditions.matches(ctx)
        }
    }
}

/// 按下时被预吞、还等着「抬起时决定要不要执行」的那条单键绑定。
static PLAIN_PENDING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 鼠标键抬起（组合没用到它）时由 win32 的钩子调这里：补执行那条单键绑定。
pub fn fire_pending_plain() {
    let id = PLAIN_PENDING.swap(0, std::sync::atomic::Ordering::SeqCst);
    if id != 0 {
        if debug_enabled() {
            hotkey_log(&format!("[hotkey] 前缀键单独按下 -> 补执行 #{id}"));
        }
        send(id);
    }
}

fn debug_enabled() -> bool {
    std::env::var_os("GPUI_MENU_DEBUG_HOTKEY").is_some()
}

fn send(id: u32) {
    if let Ok(slot) = SENDER.lock() {
        if let Some(tx) = slot.as_ref() {
            // 界面那头忙不过来就丢掉：连按没人要 30 次
            let _ = tx.try_send(id);
        }
    }
}

/// 目标的可读名字（冲突提示里要说「被谁占了」）。
fn describe(target: &Target) -> String {
    match target {
        Target::Popup => crate::i18n::t("弹出菜单（抓选中内容）").to_string(),
        Target::QuickSearch => crate::i18n::t("极简搜索框").to_string(),
        Target::PopupNoSelect => crate::i18n::t("弹出菜单（不抓选中内容）").to_string(),
        Target::Magic => crate::i18n::t("一键直达").to_string(),
        Target::Profile(name) => {
            if crate::i18n::is_english() {
                format!("Menu profile: {name}")
            } else {
                format!("菜单配置：{name}")
            }
        }
        Target::ForeignItem { profile, id } => crate::menu_files::load(profile)
            .and_then(|file| find_item_label(&file.items, id))
            .unwrap_or_else(|| crate::i18n::t("其它配置里的菜单项").to_string()),
        Target::Item(id) | Target::Submenu(id) => settings::read(|settings| {
            settings
                .find_path(id)
                .and_then(|path| settings.node(&path))
                .map(|item| {
                    if item.label.trim().is_empty() {
                        crate::i18n::t("未命名的菜单项").to_string()
                    } else {
                        item.label.clone()
                    }
                })
                .unwrap_or_else(|| crate::i18n::t("已删除的菜单项").to_string())
        }),
    }
}

/// 一处「配了快捷键」的地方。
struct Owner {
    text: String,
    who: String,
    /// 菜单项 / 弹菜单两颗自己的 id（`None` = 一键直达）
    id: Option<String>,
    sided: bool,
    /// 这颗键的生效条件（空串 = 到处都生效）。
    ///
    /// 只有**局部键**才有值。判断「撞没撞」时要拿它比一比：两颗 `Ctrl+1`
    /// 一个限定在 QQ、一个限定在 Chrome，本来就不会同时响应，不该报冲突。
    when: String,
}

/// 两段生效条件算不算「同一片地盘」。
///
/// - 两边都空（都到处生效）→ 是
/// - 一边空一边有条件 → 是（到处生效那颗会盖住有条件那颗）
/// - 两边都有 → 规范化后逐条相等才算（行顺序无所谓：行与行之间本来就是「或」）
fn same_scope(a: &str, b: &str) -> bool {
    fn norm(text: &str) -> Vec<String> {
        let mut lines: Vec<String> = text
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        lines.sort();
        lines
    }
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a == b
}

/// 现在配了快捷键的所有地方。
fn owners() -> Vec<Owner> {
    let mut out: Vec<Owner> = Vec::new();
    let (popup, noselect, popup_sided, noselect_sided, magic) = settings::read(|settings| {
        (
            settings.popup_hotkey.trim().to_string(),
            settings.popup_hotkey_noselect.trim().to_string(),
            settings.popup_hotkey_sided,
            settings.popup_hotkey_noselect_sided,
            settings.magic.clone(),
        )
    });
    let popup = if popup.is_empty() {
        settings::DEFAULT_POPUP_HOTKEY.to_string()
    } else {
        popup
    };
    out.push(Owner {
        text: popup,
        who: crate::i18n::t("弹出菜单（抓选中内容）").to_string(),
        id: Some(POPUP_ID.to_string()),
        sided: popup_sided,
        when: String::new(),
    });
    if !noselect.is_empty() {
        out.push(Owner {
            text: noselect,
            who: crate::i18n::t("弹出菜单（不抓选中内容）").to_string(),
            id: Some(POPUP_NOSELECT_ID.to_string()),
            sided: noselect_sided,
            when: String::new(),
        });
    }
    if magic.enabled && !magic.hotkey.trim().is_empty() {
        out.push(Owner {
            text: magic.hotkey.trim().to_string(),
            who: crate::i18n::t("一键直达").to_string(),
            id: Some(MAGIC_ID.to_string()),
            sided: magic.sided,
            when: String::new(),
        });
    }
    fn walk(items: &[settings::ItemSetting], out: &mut Vec<Owner>) {
        for item in items {
            let text = item.hotkey.trim();
            let usable = item.enabled && item.kind != ItemKind::Separator;
            if usable && (!text.is_empty() || !item.hotkey_local.trim().is_empty()) {
                let who = if item.label.trim().is_empty() {
                    crate::i18n::t("未命名的菜单项").to_string()
                } else {
                    item.label.clone()
                };
                if !text.is_empty() {
                    out.push(Owner {
                        text: text.to_string(),
                        who: who.clone(),
                        id: Some(item.id.clone()),
                        sided: item.hotkey_sided,
                        when: String::new(),
                    });
                }
                // 局部键单独占一行：界面上要能说清「撞的是那颗局部的」
                let local = item.hotkey_local.trim();
                if !local.is_empty() {
                    out.push(Owner {
                        text: local.to_string(),
                        who: if crate::i18n::is_english() {
                            format!("{who} (local)")
                        } else {
                            format!("{who}（局部）")
                        },
                        id: Some(item.id.clone()),
                        sided: item.hotkey_local_sided,
                        when: item.hotkey_local_when.clone(),
                    });
                }
            }
            walk(&item.children, out);
        }
    }
    settings::read(|settings| walk(&settings.items, &mut out));
    out
}

/// 这个写法被谁占用了？（`exclude_id` 是正在编辑的那一项，不算它自己）
///
/// `sided` 是**这一条自己**的「区分左右」设置 —— 判断标准是「按同一个键会不会
/// 同时命中两条」，不是写法字符串相等（见 [`Combo::overlaps`]）。
///
/// `when` 是**这一条自己**的生效条件（全局键传空串）。两颗键就算写法一样，
/// 各自限定在互不相干的窗口里时也不会同时响应，那不叫撞（见 [`same_scope`]）。
pub fn taken_by(text: &str, exclude_id: Option<&str>, sided: bool, when: &str) -> Option<String> {
    let combo = parse(text)?;
    for owner in owners() {
        if owner.id.as_deref() == exclude_id {
            continue;
        }
        let Some(other) = parse(&owner.text) else {
            continue;
        };
        if !combo.overlaps(&other, sided, owner.sided) {
            continue;
        }
        if !same_scope(when, &owner.when) {
            continue;
        }
        return Some(owner.who);
    }
    None
}

/// 所有「一个键被多处占用」的情况：`(写法, 占用者列表)`。
pub fn conflicts() -> Vec<(String, Vec<String>)> {
    let all = owners();
    let parsed: Vec<(Combo, String, String, bool, String)> = all
        .into_iter()
        .filter_map(|owner| {
            let combo = parse(&owner.text)?;
            Some((combo, owner.text, owner.who, owner.sided, owner.when))
        })
        .collect();
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for (index, (combo, text, who, sided, when)) in parsed.iter().enumerate() {
        let others: Vec<String> = parsed
            .iter()
            .enumerate()
            .filter(|(other_index, (other, _, _, other_sided, other_when))| {
                *other_index != index
                    && combo.overlaps(other, *sided, *other_sided)
                    && same_scope(when, other_when)
            })
            .map(|(_, (_, _, name, _, _))| name.clone())
            .collect();
        if others.is_empty() {
            continue;
        }
        let mut names = vec![who.clone()];
        names.extend(others);
        match out.iter_mut().find(|(seen, _)| seen == text) {
            Some((_, list)) => {
                for name in names {
                    if !list.contains(&name) {
                        list.push(name);
                    }
                }
            }
            None => out.push((text.clone(), names)),
        }
    }
    out
}

/// 真的做事：主菜单 / 执行一个条目 / 只弹一支 / 一键直达。
/// 调试用：模拟按一下「弹出菜单」这颗键。
pub fn debug_popup_hotkey(cx: &mut App) {
    dispatch(Target::Popup, cx);
}

fn dispatch(target: Target, cx: &mut App) {
    match target {
        Target::Popup => {
            // 这颗键弹的应该是**当前配置**的菜单。
            // 之前用「配置专用键」呼出过别的配置时，树只是临时换过去（pending），
            // 不还原就会把那份当成"当前配置"再弹一张（用户：冒出来的还是菜单2）。
            if crate::settings::read(|settings| settings.pending_profile.is_some()) {
                crate::settings::cancel_pending_profile(cx);
            }
            if crate::magic::shares_popup_hotkey() {
                // 一键直达没单独配键：和弹菜单共用这一颗 —— 先问规则，
                // 一条都不中再照常弹菜单（用户按的本来就是这个键）。
                // 菜单开着时：有置顶那张就**再叫一张**（不关它）；
                // 否则按老规矩收起，别让它去跑规则。
                if crate::popup::is_open(cx) {
                    if crate::popup::has_pinned_open(cx) {
                        crate::popup::open(cx);
                    } else {
                        crate::popup::close_unpinned(cx);
                    }
                } else if !crate::settings::foreground_blocked() {
                    run_magic(cx, true);
                }
            } else if crate::win32::any_mouse_button_down() {
                // 鼠标组合键（`RButton+1` 等）：鼠标键还按着的时候去抓选中内容
                // 会等焦点 / 等剪贴板，菜单要几百毫秒才出来（用户体感：按住不弹、
                // 松手才蹦出来）。这时直接弹，不抓。
                if crate::popup::is_open(cx) {
                    if crate::popup::has_pinned_open(cx) {
                        // 置顶那张留着，另起一张（同「弹出菜单」键）
                        crate::popup::open_without_capture(cx);
                    } else {
                        crate::popup::close_unpinned(cx);
                    }
                } else {
                    crate::popup::open_without_capture(cx);
                }
            } else {
                crate::popup::toggle(cx)
            }
        }
        Target::Profile(name) => {
            // 只是**用这套配置弹一次菜单**，不把「当前配置」改成它：
            // 记下原来那份，收菜单时还原（`close_all` 里处理）。
            let original = settings::read(|settings| settings.effective_profile());
            let switched = settings::switch_profile(cx, &name).is_ok();
            // 已经有一张**置顶**的菜单开着：别关它，另起一张（菜单1 / 菜单2 并存）
            let keep_pinned = {
                let host = cx.global::<crate::popup::MenuHost>() as &crate::popup::MenuHost;
                host.a().live.is_some() && host.a().pinned
            };
            if keep_pinned {
                crate::popup::open(cx);
            } else if crate::popup::is_open(cx) {
                crate::popup::close_all(cx);
            } else if !crate::settings::foreground_blocked() {
                crate::popup::open(cx);
            }
            if switched {
                crate::popup::note_restore(cx, original);
            }
        }
        Target::PopupNoSelect => crate::popup::toggle_no_select(cx),
        Target::QuickSearch => crate::quick_search::toggle(cx),
        Target::Magic => run_magic(cx, false),
        Target::Item(id) => {
            // 从别的程序直接按快捷键时，菜单没弹过，选中内容要在这儿自己抓。
            //
            // 但**不是每一项都要**：只有「运行程序」这种会接上选中内容的、或者动作用了
            // `{selection}` 的才值得发一次 Ctrl+C。发送按键 / 发送文本 / 打开网址这些
            // 抓了也没人用 —— 而抓一次要等剪贴板（最长半秒），连按几下就叠起来，
            // 用户看到的就是「连续按会卡住」。
            if settings::item_needs_selection(&id) {
                // 只抓一次：这里要的只是「命令后面那个路径」，抓不到也不能
                // 往目标程序里连发 3 次 Ctrl+C（终端里那是三次中断）
                crate::selection::capture_quick();
            } else {
                crate::selection::clear();
            }
            if let Some((label, actions)) = settings::item_actions(&id) {
                crate::popup::finish(id.into(), label.into(), actions, cx);
            }
        }
        // 别的配置里的项：读那套文件，按 id 找动作直接跑
        Target::ForeignItem { profile, id } => {
            if settings::item_needs_selection(&id) {
                crate::selection::capture_quick();
            } else {
                crate::selection::clear();
            }
            let found = crate::menu_files::load(&profile).and_then(|file| {
                find_item(&file.items, &id).map(|item| {
                    (
                        item.label.clone(),
                        item.actions.clone(),
                        !item.children.is_empty(),
                    )
                })
            });
            match found {
                // 别的配置里的**子菜单**：以前这里也当成普通项，于是
                // `Target::Submenu` 拿 id 去当前树找 → 找不到 → 弹成当前配置的第一支
                // （用户报的「别的配置的子菜单快捷键呼出的是当前配置的」）。
                Some((_label, _actions, true)) => {
                    crate::popup::open_foreign_submenu(cx, &profile, &id);
                }
                Some((label, actions, false)) => {
                    crate::popup::finish(id.into(), label.into(), actions, cx);
                }
                None => {}
            }
        }
        // 子菜单：抓完内容只弹这一支（open_submenu 内部会抓）
        Target::Submenu(id) => crate::popup::open_submenu(cx, &id),
    }
}

/// 一键直达：抓一次选中内容 → 按规则表从上往下问 → 第一条命中就执行。
///
/// 抓到的内容已经在 `selection::current()` 里了，所以命中子菜单时走
/// `open_submenu_keeping_selection`，**不再复制第二次**（那要多等半秒）。
///
/// `shared` = 这次是按「弹出菜单」那一颗进来的（一键直达没配自己的键）：
/// 那时候一条不中都**必须**弹菜单 —— 用户按的是「弹菜单」的键，什么都不做
/// 等于这颗键坏了。
fn run_magic(cx: &mut App, shared: bool) {
    let magic = settings::read(|settings| settings.magic.clone());
    let selection = crate::selection::capture();
    let text = selection
        .as_ref()
        .map(|selection| selection.placeholder_text())
        .unwrap_or_default();
    // 「选中的是文件」：资源管理器里选中文件时抓出来的是路径列表，
    // 这时勾了「只匹配纯文本」的规则要跳过
    let from_files = selection
        .as_ref()
        .map(|selection| !selection.files.is_empty())
        .unwrap_or(false);
    let hit = crate::magic::first_hit_with(&magic.rules, &text, from_files).cloned();
    if std::env::var_os("GPUI_MENU_DEBUG_MAGIC").is_some() {
        eprintln!(
            "[magic] 内容 {} 个字 -> {}",
            text.chars().count(),
            match &hit {
                Some(rule) => format!("命中 {}", rule.summary()),
                None => "没命中".to_string(),
            }
        );
    }
    let fallback = shared || magic.fallback_menu;
    match hit {
        Some(rule) => {
            let id = rule.target.clone();
            if crate::magic::target_is_submenu(&id) {
                crate::popup::open_submenu_keeping_selection(cx, &id);
            } else if let Some((label, actions)) = settings::item_actions(&id) {
                crate::popup::finish(id.into(), label.into(), actions, cx);
            } else if fallback {
                // 规则绑的那一项被删了：当没命中处理，别让按键变成「没反应」
                crate::popup::open_keeping_selection(cx);
            }
        }
        None => {
            if fallback {
                crate::popup::open_keeping_selection(cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical(
        lctrl: bool,
        rctrl: bool,
        lshift: bool,
        rshift: bool,
        lalt: bool,
        ralt: bool,
        lwin: bool,
        rwin: bool,
    ) -> [bool; 8] {
        [lctrl, rctrl, lshift, rshift, lalt, ralt, lwin, rwin]
    }

    const NONE: [bool; 8] = [false; 8];

    #[test]
    fn parses_modifiers_and_the_main_key() {
        let combo = parse("Ctrl+Alt+M").expect("认得出来");
        assert_eq!(combo.key, Key::Vk(0x4D));
        assert_eq!(combo.mods.ctrl, Some(Side::Any));
        assert_eq!(combo.mods.alt, Some(Side::Any));

        // 小键盘 / 功能键 / 鼠标都认
        assert_eq!(parse("Num7").unwrap().key, Key::Vk(0x67));
        assert_eq!(parse("F13").unwrap().key, Key::Vk(0x7C));
        assert_eq!(parse("Ctrl+LButton").unwrap().key, Key::Mouse(MousePart::Left));
        assert_eq!(parse("WheelUp").unwrap().key, Key::Mouse(MousePart::WheelUp));
    }

    #[test]
    fn rejects_things_that_are_not_one_combo() {
        assert!(parse("").is_none());
        assert!(parse("Ctrl+Alt").is_none(), "只有修饰键不算");
        assert!(parse("1+2+3").is_none(), "三颗主键不支持（最多两颗）");
        assert!(parse("Ctrl+M+N").is_some(), "修饰键 + 两颗键也算双键组合");
        assert!(parse("1+2").is_some(), "两颗主键 = 双键组合");
        assert!(parse("Ctrl+").is_none());
    }

    #[test]
    /// 任意键都能当快捷键（用户要求）：单按左/右/中键一律合法。
    /// `~` 只是面板的**默认建议**（鼠标开头自动开），不再是硬性校验。
    #[test]
    fn any_key_can_be_a_hotkey() {
        for text in [
            "LButton", "RButton", "MButton", "~LButton", "~RButton", "~MButton",
            "Ctrl+LButton", "Clear", "LCtrl+Clear", "Pause", "Break", "Help",
            "Kana", "OEM_1", "NumpadClear",
        ] {
            assert!(reason(text).is_none(), "{text} 应该能设");
        }
    }

    /// `~` 前缀与 ` Up` 后缀（AHK 语法）
    #[test]
    fn tilde_prefix_and_up_suffix_parse() {
        let plain = parse("Ctrl+Alt+M").unwrap();
        assert!(!plain.gentle && !plain.on_up);

        let gentle = parse("~Ctrl+Alt+M").unwrap();
        assert!(gentle.gentle && !gentle.on_up);
        assert_eq!(gentle.key, plain.key);
        assert_eq!(gentle.mods.ctrl, plain.mods.ctrl);

        let up = parse("Ctrl+Alt+M Up").unwrap();
        assert!(up.on_up && !up.gentle);

        let both = parse("~Ctrl+Alt+M up").unwrap();
        assert!(both.gentle && both.on_up);
    }

    /// 双键组合按「第一颗 + 第二颗」一起判重。
    ///
    /// 以前只比第一颗，于是 `RButton+1` / `RButton+2` / `RButton+3` 全被判成
    /// 互相重复（设置页整页红色），实际它们根本不冲突。
    #[test]
    fn chords_with_different_second_keys_do_not_conflict() {
        let a = parse("RButton+1").unwrap();
        let b = parse("RButton+2").unwrap();
        assert!(!a.overlaps(&b, false, false));
        let same = parse("RButton+1").unwrap();
        assert!(a.overlaps(&same, false, false));
    }

    /// `CapsLock+Q` = AHK 的 `CapsLock & Q`：CapsLock 是**按住**的前缀键，
    /// 不是「CapsLock 开着」这个开关量。
    #[test]
    fn caps_lock_is_a_held_prefix_key() {
        let caps = parse("CapsLock+Q").expect("CapsLock 前缀 + Q");
        assert_eq!(caps.key, Key::Vk(0x14), "CapsLock 是前缀");
        assert_eq!(caps.second, Some(Key::Vk(0x51)), "Q 是后缀");
        assert!(!caps.caps, "不再要求 CapsLock 处于开启状态");

        // **松开 CapsLock 之后再按 Q 不该触发**（用户报的那个 bug）
        assert!(!caps.fits_with(Key::Vk(0x51), &[false; 8], true, false, &|_| false));
        // 按住 CapsLock 时按 Q 才算
        assert!(caps.fits_with(
            Key::Vk(0x51),
            &[false; 8],
            true,
            true,
            &|key| key == Key::Vk(0x14)
        ));

        // 反过来写（Q+CapsLock）也认
        let flipped = parse("Q+CapsLock").expect("Q + CapsLock");
        assert_eq!(flipped.key, Key::Vk(0x51));
        assert_eq!(flipped.second, Some(Key::Vk(0x14)));
    }

    #[test]
    fn caps_lock_and_chords_parse() {

        let chord = parse("1+2").expect("双键组合");
        assert_eq!(chord.key, Key::Vk(0x31));
        assert_eq!(chord.second, Some(Key::Vk(0x32)));
        assert!(!chord.caps);
    }

    #[test]
    fn left_and_right_modifiers_are_told_apart() {
        let combo = parse("RAlt+0").expect("认得出来");
        // 右边那颗 Alt 按着 → 命中
        assert!(combo.fits(Key::Vk(0x30), &physical(false, false, false, false, false, true, false, false), true));
        // 左边那颗按着 → 不命中（这正是 RegisterHotKey 做不到的）
        assert!(!combo.fits(Key::Vk(0x30), &physical(false, false, false, false, true, false, false, false), true));
    }

    #[test]
    fn the_sided_switch_makes_both_hands_equal() {
        let combo = parse("RAlt+0").expect("认得出来");
        assert!(combo.fits(
            Key::Vk(0x30),
            &physical(false, false, false, false, true, false, false, false),
            false,
        ));
    }

    #[test]
    fn extra_modifiers_do_not_fire() {
        // 只配了 Ctrl+M：按 Ctrl+Shift+M 不该触发（和 RegisterHotKey 一样严格）
        let combo = parse("Ctrl+M").expect("认得出来");
        assert!(combo.fits(Key::Vk(0x4D), &physical(true, false, false, false, false, false, false, false), true));
        assert!(!combo.fits(Key::Vk(0x4D), &physical(true, false, false, true, false, false, false, false), true));
        // 什么修饰键都不按：`M` 也算，只要组合键里没要求修饰键
        assert!(parse("M").unwrap().fits(Key::Vk(0x4D), &NONE, true));
    }

    #[test]
    fn win_keys_can_be_hotkeys() {
        let combo = parse("RWin+0").expect("认得出来");
        assert!(combo.fits(Key::Vk(0x30), &physical(false, false, false, false, false, false, false, true), true));
        assert!(!combo.fits(Key::Vk(0x30), &physical(false, false, false, false, false, false, true, false), true));
    }

    #[test]
    fn a_sided_binding_and_a_loose_one_collide() {
        let left = parse("LCtrl+A").unwrap();
        let loose = parse("Ctrl+A").unwrap();
        assert!(
            left.overlaps(&loose, true, false),
            "「区分左右」的 LCtrl+A 和「不分左右」的 Ctrl+A 会撞车"
        );
        let right = parse("RCtrl+A").unwrap();
        assert!(
            !left.overlaps(&right, true, true),
            "左右分开的两条互不干扰"
        );
        assert!(
            left.overlaps(&right, true, false),
            "两条都不分左右时，同一族修饰键算同一条"
        );
    }

    #[test]
    fn modifier_vks_are_skipped_in_the_hook() {
        for vk in [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C] {
            assert!(is_modifier_vk(vk), "{vk:#x} 是修饰键");
        }
        assert!(!is_modifier_vk(0x41));
    }

    #[test]
    fn side_buttons_and_the_wheel_work_on_their_own() {
        // 侧键 / 滚轮单按不干扰别的东西，可以单独当快捷键
        for text in ["XButton1", "XButton2", "WheelUp", "WheelDown"] {
            assert!(is_valid(text), "{text} 应该能单独用");
            assert!(reason(text).is_none(), "{text} 不该报错");
        }
        // 左右键 / 中键配了修饰键就能用
        for text in ["Ctrl+LButton", "Alt+RButton", "Shift+MButton"] {
            assert!(is_valid(text), "{text} 应该能用");
        }
    }

    #[test]
    fn bare_clicks_are_allowed_now() {
        // 用户要求「任意键都能设置」：单按左/右/中键都放行，
        // 面板会默认给它们带上 `~`（保留原功能），也可以手动关掉。
        for text in ["LButton", "RButton", "lbutton", "rbutton", "MButton"] {
            assert!(is_valid(text), "{text} 现在允许单按");
        }
        for text in ["RButton+A", "LButton+XButton1", "XButton1+Q"] {
            assert!(is_valid(text), "{text} 应该能用");
        }
        // 空串 = 没配，不算错
        assert!(is_valid(""));
    }

    #[test]
    fn reason_names_the_problem() {
        assert!(reason("Ctrl+Alt").is_some(), "只有修饰键要说清楚");
        assert!(reason("1+2+3").is_some(), "三颗主键要说清楚");
        assert!(reason("1+2").is_none(), "双键组合是合法的");
        assert!(reason("Ctrl+Alt+M").is_none());
    }

    #[test]
    fn caps_lock_prefix_combo_is_recognized() {
        // `CapsLock+J`：CapsLock 是第一颗（前缀）+ 第二颗 J
        let combo = parse("CapsLock+J").expect("CapsLock+J");
        assert_eq!(combo.key, Key::Vk(0x14));
        assert_eq!(combo.second, Some(Key::Vk(0x4A)));
        assert!(is_caps_prefix(&combo));
        assert!(!combo.gentle, "没写 ~：命中前缀热键时把 CapsLock 的切换撤回");
        // 写了 `~`：保留 CapsLock 原功能（照常切大小写）
        let gentle = parse("~CapsLock+J").expect("~CapsLock+J");
        assert!(gentle.gentle && is_caps_prefix(&gentle));
        // 单按 CapsLock 不是前缀组合（放行给系统 → 单按照常切换大小写）
        let alone = parse("CapsLock").expect("CapsLock");
        assert_eq!(alone.key, Key::Vk(0x14));
        assert!(alone.second.is_none());
        assert!(!is_caps_prefix(&alone));
        // 普通键不是前缀组合
        assert!(!is_caps_prefix(&parse("J").expect("J")));
        // 修饰键条件：没有修饰键时成立，按住 Ctrl 就不是这一条了
        let none = [false; 8];
        assert!(combo.mods_fit(&none, false));
        let mut ctrl = [false; 8];
        ctrl[0] = true;
        assert!(!combo.mods_fit(&ctrl, false));
    }
}
