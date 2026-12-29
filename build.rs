fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        println!("cargo:rerun-if-changed=assets/runany_rs.rc");
        embed_resource::compile("assets/runany_rs.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("嵌入 exe 图标资源失败");
    }
    gen_builtin_extensions();
}

/// 扫描 `extensions/builtin/<目录>/`，生成内置扩展到 `$OUT_DIR/builtin_extensions.rs`。
///
/// 内置扩展的 manifest / README / 脚本全部 `include_str!` 进 exe：
/// 发布 zip 只有 exe + dll 两个文件，内置扩展靠这一步随程序走。
fn gen_builtin_extensions() {
    use std::path::{Path, PathBuf};

    println!("cargo:rerun-if-changed=extensions/builtin");

    fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut items: Vec<_> = entries.flatten().collect();
        items.sort_by_key(|entry| entry.file_name());
        for entry in items {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            // 跳过隐藏文件 / 缓存 / 开发时顺手留下的东西
            if name.starts_with('.') || name == "__pycache__" || name == "node_modules" {
                continue;
            }
            if path.is_dir() {
                collect(root, &path, out);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, path.display().to_string()));
            }
        }
    }

    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    let root = cwd.join("extensions").join("builtin");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut ids: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = PathBuf::from(entry.path());
            if path.is_dir() && path.join("manifest.json").is_file() {
                ids.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    ids.sort();

    let mut code = String::new();
    code.push_str("/// 随 exe 内置的扩展（由 build.rs 从 extensions/builtin/ 生成，勿手改）。\n");
    code.push_str("pub struct BuiltinExtension {\n    pub id: &'static str,\n    pub files: &'static [(&'static str, &'static str)],\n}\n\n");
    code.push_str("pub static BUILTIN_EXTENSIONS: &[BuiltinExtension] = &[\n");
    for id in &ids {
        let dir = root.join(id);
        let mut files: Vec<(String, String)> = Vec::new();
        collect(&dir, &dir, &mut files);
        code.push_str("    BuiltinExtension {\n");
        code.push_str(&format!("        id: {id:?},\n"));
        code.push_str("        files: &[\n");
        for (rel, abs) in files {
            println!("cargo:rerun-if-changed={abs}");
            code.push_str(&format!("            ({rel:?}, include_str!({abs:?})),\n"));
        }
        code.push_str("        ],\n    },\n");
    }
    code.push_str("];\n");

    let out = PathBuf::from(std::env::var("OUT_DIR").expect("没有 OUT_DIR")).join("builtin_extensions.rs");
    std::fs::write(&out, code).expect("写入内置扩展清单失败");
}
