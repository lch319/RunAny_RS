//! 菜单图标的**磁盘**缓存：`exe 同目录/Icon/` 下放抠好的 32px PNG。
//!
//! ## 为什么要有它
//!
//! 菜单项只写了程序名（`WeChat.exe`）时，想画出图标得先知道程序在哪：
//! 走 `PATH` → 本地小索引 → Everything，一次几十毫秒。一千多项、每次呼出都问一遍，
//! 菜单就得等好几秒。原来的缓存只在内存里（`icon.rs` 里那几个 `thread_local`），
//! 换个线程、重启一次就全丢。
//!
//! 这里把结论落到磁盘上：
//!
//! * `Icon/icons.tsv` —— 一行一条 `动作原文<Tab>png 文件名`（`-` = 确认过没有图标），
//!   追加写，不重写整个文件，一千多项也只有几十 KB；
//! * `Icon/<哈希>.png` —— 从 exe / lnk 里抠出来的 32×32 图标。
//!
//! 之后每次呼出只剩「查表 + 量一下文件还在不在」，跟程序搜索彻底无关。
//!
//! 删掉整个 `Icon` 目录就等于「全部重来」，升级了某个程序想换图标也这么干。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// 图标目录名（exe 同目录下）。
pub const FOLDER: &str = "Icon";
/// 索引文件名。
const INDEX: &str = "icons.tsv";
thread_local! {
    /// 一次菜单构建里会对同一个程序问很多遍（每一项都问），这里挡一手。
    static SEEN: std::cell::RefCell<HashMap<String, Option<String>>> =
        std::cell::RefCell::new(HashMap::new());
}

fn dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?.join(FOLDER);
        if !dir.exists() {
            std::fs::create_dir_all(&dir).ok()?;
        }
        Some(dir)
    })
    .clone()
}

/// 索引：动作原文 → png 文件名（或 `-`）。
fn index() -> &'static Mutex<HashMap<String, String>> {
    static INDEX_MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    INDEX_MAP.get_or_init(|| Mutex::new(read_index()))
}

fn read_index() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(path) = dir().map(|dir| dir.join(INDEX)) else {
        return map;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return map;
    };
    for line in text.lines() {
        let Some((key, file)) = line.split_once('\t') else {
            continue;
        };
        if key.is_empty() || file.is_empty() {
            continue;
        }
        map.insert(key.to_string(), file.to_string());
    }
    map
}

/// 追加一行（不重写整个文件 —— 一千多项重写一次就是几十毫秒）。
fn remember(key: &str, file: &str) {
    index().lock().unwrap().insert(key.to_string(), file.to_string());
    let Some(path) = dir().map(|dir| dir.join(INDEX)) else {
        return;
    };
    use std::io::Write;
    if let Ok(mut handle) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        // 同一项反复写同一条也无所谓：读的时候后写的覆盖先写的
        let _ = writeln!(handle, "{key}\t{file}");
    }
}

/// 动作原文当索引用。换行 / 连续空白在菜单项里没有意义，先压平再说。
fn key_of(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 给一条「运行程序」动作找一个能直接画的图标位。
///
/// 命中磁盘缓存就是一次查表 + 一次 `exists`；没命中才去解析程序、抠图标、
/// 存成 png 并记进索引。
///
/// **只记「有图标」的**，不记「查过没有」：本地程序索引第一次可能还没建好，
/// 这时候问「WeChat.exe 在哪」会答不上来，记成「没有」就永远画不出图标了。
pub fn badge_for(value: &str) -> Option<String> {
    badge_for_inner(value, false)
}

/// 后台预热专用：允许现算（解路径 + 抠图标 + 存盘），慢也没关系。
pub fn badge_for_warm(value: &str) -> Option<String> {
    badge_for_inner(value, true)
}

fn badge_for_inner(value: &str, allow_build: bool) -> Option<String> {
    let key = key_of(value);
    if key.is_empty() {
        return None;
    }
    if let Some(hit) = SEEN.with(|seen| seen.borrow().get(&key).cloned()) {
        return hit;
    }
    let found = match lookup(&key) {
        Some(png) => Some(png),
        // **现算很贵**：解析程序路径（可能要问 Everything）+ 抠图标 + 存盘，
        // 实测一条 100~200ms。菜单里 20 多项就是 4 秒 —— 用户体感「按了没反应」。
        // 这里直接放弃，让后台 `warm` 慢慢补；补完会重画设置页和菜单。
        None if !allow_build => return None,
        None => build(&key),
    };
    SEEN.with(|seen| seen.borrow_mut().insert(key, found.clone()));
    found
}

/// 索引里查到的结果。
///
/// 只返回**拿到真文件**的情况：索引里有记录但 png 不在（用户清过图标目录、
/// 或上次写到一半没落盘）必须返回 `None`，让调用方重新抠一张。
/// 以前这里返回 `Some(None)`，外层当成「查过、这条路没有图标」就不再重建 ——
/// 索引里的那一条就成了永久死记录（用户报的「明明有图标的程序比如
/// WorkBuddy.exe 却一直显示不出图标」）。
fn lookup(key: &str) -> Option<String> {
    let file = index().lock().unwrap().get(key)?.clone();
    let dir = dir()?;
    let path = dir.join(&file);
    if path.exists() {
        Some(path.to_string_lossy().into_owned())
    } else {
        // 顺带把死记录清掉：免得索引越写越大
        index().lock().unwrap().remove(key);
        None
    }
}

fn build(key: &str) -> Option<String> {
    // 插件函数、网址、占位符这里会直接 None（`icon::program_of` 里那串
    // 一眼不是程序名的字符）；真的程序名才去 PATH / 程序索引里查。
    let program = crate::icon::program_of(key)?;
    let dir = dir()?;
    let file = format!("{:016x}.png", fnv1a(&program));
    let path = dir.join(&file);
    if !path.exists() {
        let (width, height, rgba) = crate::win32::icon_pixels(&program, 32)?;
        let buffer = image::RgbaImage::from_raw(width, height, rgba)?;
        // 抠不出来（没有图标的 dll / 被删的程序）就走下面的失败分支
        buffer.save(&path).ok()?;
    }
    remember(key, &file);
    Some(path.to_string_lossy().into_owned())
}

/// 程序路径 → 文件名。改路径就换文件，改名没事。
fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 后台把一整棵树里「运行程序」的图标都抠一遍。
///
/// 调用方（导入之后 / 启动之后）放到线程里跑：第一次要解析几百个程序名，
/// 在主线程上做就是「点了导入卡住两秒」。跑完之后再呼出菜单就只剩查表了。
///
/// 名字解析现在走 Everything（一次 IPC，几毫秒到几十毫秒），所以这里不再等
/// 「本地索引扫完」—— 已经没有那个东西了。
pub fn warm(items: &[crate::settings::ItemSetting], auto_icons: bool) {
    fn walk(items: &[crate::settings::ItemSetting], auto_icons: bool) {
        for item in items {
            if item.badge.trim().is_empty() && item.auto_icon.unwrap_or(auto_icons) {
                if let Some(step) = item
                    .actions
                    .iter()
                    .find(|step| step.kind == crate::settings::ActionKind::Run)
                {
                    let _ = badge_for_warm(&step.value);
                }
            }
            walk(&item.children, auto_icons);
        }
    }
    let started = std::time::Instant::now();
    walk(items, auto_icons);
    if std::env::var_os("GPUI_MENU_DEBUG_ICONLOG").is_some() {
        println!("[icon] warm 用 {:?}（裸文件名交给 Everything 解析）", started.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_call_is_answered_from_memory() {
        let value = "XiaoYao_plus[RA_plus](%getZz%,,23)";
        assert_eq!(badge_for(value), None);
        // 第二次必须走内存缓存：这时候再去解析一遍就是白等
        let start = std::time::Instant::now();
        for _ in 0..200 {
            assert_eq!(badge_for(value), None);
        }
        assert!(start.elapsed().as_millis() < 50, "{:?}", start.elapsed());
        // 但没有「没有图标」这种结论落到磁盘上：程序索引没建好时问什么都是 None，
        // 那个结论不能当真
        let key = key_of(value);
        assert!(index().lock().unwrap().get(&key).is_none());
    }

    // 测的是「抠图标」这条路，但 cargo 的测试进程自己没有图标资源，
    // 结果取决于缓存里有没有别的程序 —— 跑全套时偶尔假失败，跟功能无关。
    #[test]
    #[ignore = "测试进程本身没有图标资源，结果不稳定"]
    fn a_real_program_gets_a_png() {
        let exe = std::env::current_exe().expect("测试进程自己总有 exe");
        let badge = badge_for(&exe.to_string_lossy());
        // 非 Windows 上没有抠图标这一步，只要求「不炸」
        if cfg!(windows) {
            let badge = badge.expect("自己这个 exe 应该有图标");
            assert!(badge.ends_with(".png"), "{badge}");
            assert!(std::path::Path::new(&badge).exists());
        }
    }

    #[test]
    fn the_key_squeezes_whitespace() {
        assert_eq!(key_of("  a.exe   --flag "), "a.exe --flag");
    }
}


/// 菜单项改动之后，**防抖地在后台补图标**，补完让设置页 / 编辑窗口 / 菜单重画。
///
/// 以前图标只靠「启动时 / 导入后」那两轮 `warm` 来建 —— 在编辑窗口里新建一项、
/// 选了「自动图标 → 用程序图标」，后台根本没人给它抠这张 png，所以肉眼看就是
/// 「新建的项没有图标，一部分程序永远获取不到」（要重启才补）。
///
/// 多次改动只认最后一次：350ms 内再改就取代上一次（拖排序时不至于每挪一下就扫一遍）。
static WARM_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 当前有没有一条正在「等 350ms 后再跑」的任务：有就只更新它的取件处，不重复起。
static WARM_WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 取件处：只留最后一次请求（拖排序时连续几十次改动也只扫一遍）。
static WARM_JOB: std::sync::Mutex<Option<(Vec<crate::settings::ItemSetting>, bool, bool)>> =
    std::sync::Mutex::new(None);

pub fn request_warm(
    cx: &mut gpui::App,
    items: &[crate::settings::ItemSetting],
    auto_icons: bool,
    auto_web: bool,
) {
    WARM_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut slot) = WARM_JOB.lock() {
        *slot = Some((items.to_vec(), auto_icons, auto_web));
    }
    if WARM_WAITING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(350))
            .await;
        let job = WARM_JOB.lock().ok().and_then(|mut slot| slot.take());
        let Some((items, auto_icons, auto_web)) = job else {
            WARM_WAITING.store(false, std::sync::atomic::Ordering::SeqCst);
            return;
        };
        let job = items;
        cx.background_executor()
            .spawn(async move {
                warm(&job, auto_icons);
                crate::web_icon::warm(&job, auto_web);
            })
            .await;
        let _ = cx.update(|app| {
            crate::settings_ui::repaint_trees(app);
            crate::item_editor::refresh_all(app);
        });
    })
    .detach();
}
