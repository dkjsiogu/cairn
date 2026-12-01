//! 启动器和服务器版共用的界面：配色、动效、转场、通用组件和字体。
//!
//! 不认识任何一个程序的状态，只画组件。

pub mod chunkmap;
pub mod fonts;
pub mod motion;
pub mod theme;
pub mod transition;
pub mod widgets;

pub use fonts::bold_family;

/// 各模块开头共用的一行。
mod prelude {
    pub use crate::fonts::*;
    pub use crate::theme as t;
    pub use crate::{motion, transition};
    pub use eframe::egui;
    pub use nailong_core::progress::Progress;
    pub use nailong_core::versions::Loader;
    pub use std::sync::Arc;
}
