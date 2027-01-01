//! 白板数据编解码与多格式导出：Excalidraw v2 JSON、矢量 SVG、PDF、`.excalidraw.svg` 双轨自包含元数据与 PNG 编码。

pub mod export;
pub mod file;
pub mod pdf;
mod shorthand;
pub mod svg;
pub mod svg_embed;
