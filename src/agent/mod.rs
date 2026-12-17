//! AI 工具接入（MCP 服务端）。设计见 `docs/AGENT_MCP_DESIGN.md`。
//!
//! `Plume.exe mcp` 是 AI 客户端通过标准输入输出启动的桥接进程（[`bridge`]），
//! 协议层（[`protocol`]）、工具定义与实现（[`tools`]）、路径沙箱（[`paths`]）都不依赖 GPUI。

pub mod bridge;
mod paths;
mod protocol;
mod tools;
