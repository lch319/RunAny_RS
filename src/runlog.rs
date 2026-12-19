//! 「运行程序」的执行日志：最后几行命令行写到临时目录，出问题时直接看。
//!
//! 只记命令本身（可能含路径、网址），不记剪贴板全文；保留最近 200 行。
//!
//! **热路径要便宜**：长按快捷键连发时每秒会往这里写十几条，以前每条都
//! 「读整份文件 → 截断 → 重写整份文件」，主线程光写日志就卡住了。现在内存里
//! 留一份环形缓冲，每条只追加一行（O_APPEND），攒够几十条再整体重写裁一次。

use std::collections::VecDeque;
use std::io::Write;
use std::sync::Mutex;

const MAX_LINES: usize = 200;
/// 追加这么多条之后再整体重写一次，把文件裁回最近 200 行
const TRIM_EVERY: usize = 32;

struct LogState {
    lines: VecDeque<String>,
    appended: usize,
}

static STATE: Mutex<Option<LogState>> = Mutex::new(None);

fn log_path() -> std::path::PathBuf {
    let dir = std::env::temp_dir();
    dir.join("runany-run.log")
}

/// 追加一行（带时间）。写失败就算了，日志不该影响执行。
pub fn note(line: &str) {
    let path = log_path();
    let stamp = {
        let time = crate::win32::local_time();
        format!(
            "{:02}:{:02}:{:02}",
            time.hour, time.minute, time.second
        )
    };
    let entry = format!("{stamp} {line}");
    let Ok(mut guard) = STATE.lock() else {
        return;
    };
    if guard.is_none() {
        let mut lines = VecDeque::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            let all: Vec<&str> = text.lines().collect();
            for item in all.iter().skip(all.len().saturating_sub(MAX_LINES)) {
                lines.push_back((*item).to_string());
            }
        }
        *guard = Some(LogState {
            lines,
            appended: 0,
        });
    }
    let state = guard.as_mut().unwrap();
    if state.lines.len() >= MAX_LINES {
        state.lines.pop_front();
    }
    state.lines.push_back(entry.clone());
    state.appended += 1;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = file.write_all(entry.as_bytes());
        let _ = file.write_all(b"\n");
    }
    if state.appended >= TRIM_EVERY {
        state.appended = 0;
        let mut text = state
            .lines
            .iter()
            .map(|line| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        let _ = std::fs::File::create(&path).and_then(|mut file| file.write_all(text.as_bytes()));
    }
}

/// 日志文件在哪（设置页「查看运行日志」用）。
pub fn path_display() -> String {
    log_path().display().to_string()
}
