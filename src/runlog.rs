//! 「运行程序」的执行日志：最后几行命令行写到临时目录，出问题时直接看。
//!
//! 只记命令本身（可能含路径、网址），不记剪贴板全文；保留最近 200 行。

use std::io::Write;

const MAX_LINES: usize = 200;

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
    let mut existing = String::new();
    if let Ok(text) = std::fs::read_to_string(&path) {
        let lines: Vec<&str> = text.lines().collect();
        let keep = lines.len().saturating_sub(MAX_LINES - 1);
        existing = lines[keep..].join("\n");
        if !existing.is_empty() {
            existing.push('\n');
        }
    }
    existing.push_str(&format!("{stamp} {line}\n"));
    let _ = std::fs::File::create(&path).and_then(|mut file| file.write_all(existing.as_bytes()));
}

/// 日志文件在哪（设置页「查看运行日志」用）。
pub fn path_display() -> String {
    log_path().display().to_string()
}
