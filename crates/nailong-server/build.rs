//! Windows：把图标和版本信息写进 exe。和启动器用同一个图标。

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/windows/cairn.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = env!("CARGO_PKG_VERSION");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../packaging/windows/cairn.ico")
        .set("ProductName", "Cairn 服务器版")
        .set("FileDescription", "Cairn 服务器版 · Minecraft 服务端管理")
        .set("CompanyName", "dkjsiogu")
        .set("LegalCopyright", "© dkjsiogu · GPL-3.0-or-later")
        .set("OriginalFilename", "cairn-server.exe")
        .set("InternalName", "cairn-server")
        .set("ProductVersion", version)
        .set("FileVersion", version)
        .set_language(0x0804);
    if let Err(e) = res.compile() {
        println!("cargo:warning=没能写入 Windows 图标和版本信息：{e}");
    }
}
