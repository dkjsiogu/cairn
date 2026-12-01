#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
//! Cairn 服务器版：管理 Minecraft 服务端的图形程序。
//!
//! 同一个程序两种身份：不带参数是窗口；`--serve <id>` 是看着一台服务器的守护进程，没有窗口。
//!
//! - `app`：状态和每一帧的流程；`tasks`：后台任务。
//! - `pages/`：八个页面；`dialogs/`：转换、回档区块、确认、设置。

mod app;
mod dialogs;
mod pages;
mod prefs;
mod tasks;
mod ui;

use nailong_core::server::{Data, daemon};

fn main() -> eframe::Result<()> {
    let data = Data::new(Data::default_dir());
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--serve") => {
            let id = args.next().unwrap_or_default();
            // 出错写在状态文件里，窗口看得到。
            let ok = daemon::serve(&data, &id).is_ok();
            std::process::exit(if ok { 0 } else { 1 });
        }
        Some("--version") => {
            println!("cairn-server {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {}
    }
    app::run(data)
}
