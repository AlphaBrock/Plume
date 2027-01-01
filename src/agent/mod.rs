//! AI 工具接入（MCP 服务端）。设计见 `docs/design/AGENT_MCP_DESIGN.md`。
//!
//! `Plume.exe mcp` 是 AI 客户端通过标准输入输出启动的桥接进程（[`bridge`]），
//! 协议层（[`protocol`]）、工具定义（[`tools`]）、无界面实现（[`headless`]）、编辑引擎（[`doc_ops`]）、
//! 路径沙箱（[`paths`]）和活动日志（[`activity`]）都不依赖 GPUI。
//!
//! [`acp`] 是反过来的方向：Plume 启动 AI，在自己的面板里和它对话。

pub(crate) mod acp;
pub(crate) mod activity;
pub mod bridge;
mod discovery;
pub(crate) mod doc_ops;
pub(crate) mod headless;
#[cfg(windows)]
pub mod host;
mod live;
pub(crate) mod paths;
pub(crate) mod setup;
pub(crate) mod word_diff;
pub(crate) mod pipe;
mod protocol;
pub(crate) mod tools;
