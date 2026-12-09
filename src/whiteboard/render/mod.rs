//! 2D 矢量与光栅渲染管线：`tiny-skia` 画布渲染、手绘路径生成、图片解码（共享 `system_fontdb`）、属性图标与工具指针。

pub mod canvas;
pub mod cursor;
#[allow(dead_code)] // 将于阶段 4.3 接入属性面板图标
pub mod glyphs;
pub mod picture;
pub mod rough;

pub use canvas::*;
