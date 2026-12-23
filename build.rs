fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        println!("cargo:rerun-if-changed=assets/runany_rs.rc");
        embed_resource::compile("assets/runany_rs.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("嵌入 exe 图标资源失败");
    }
}
