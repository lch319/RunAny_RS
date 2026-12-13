//! 暂停 / 恢复：暂停期间**所有**热键与热字符串都不生效，按键原样交给系统。
//!
//! 场景：打游戏、远程桌面、给别人演示时，自己配的 `Ctrl+1` / `` ` `` 老是被吃。
//! 暂停后行为完全回到「没装这个软件」的状态，再按一下恢复。

use std::sync::atomic::{AtomicBool, Ordering};

static SUSPENDED: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    SUSPENDED.load(Ordering::Relaxed)
}

/// 切换暂停状态，返回切换后是否处于暂停。
pub fn toggle() -> bool {
    let next = !SUSPENDED.load(Ordering::Relaxed);
    SUSPENDED.store(next, Ordering::Relaxed);
    crate::runlog::note(&format!(
        "[suspend] {}",
        if next { "已暂停（热键 / 热字符串全部放行）" } else { "已恢复" }
    ));
    next
}

/// 托盘菜单 / 按钮上该显示的文字。
pub fn label() -> &'static str {
    if active() {
        crate::i18n::t("恢复（热键已暂停）")
    } else {
        crate::i18n::t("暂停热键")
    }
}
