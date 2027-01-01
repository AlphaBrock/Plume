//! 在 Plume 里和 AI 对话：Plume 作为 Agent Client Protocol（ACP）客户端（设计文档第 13 节）。
//!
//! 第一个支持的是 Claude Code：用官方适配器 `claude-agent-acp` 启动用户自己装好、登录过的 Claude Code，
//! 所以 Plume 不碰 API Key，也不管登录。会话里注入 Plume 自己的 MCP 服务（`Plume.exe mcp`），
//! AI 改文档走和外部 AI 工具同一条路：正文里审阅、可撤销、按设置确认。
//!
//! - [`session`]：适配器进程和 JSON-RPC；
//! - [`transcript`]：把协议消息攒成界面要画的对话；
//! - [`adapter`]：适配器程序的位置、下载和校验。
//!
//! 都不依赖 GPUI。

pub(crate) mod adapter;
pub(crate) mod session;
pub(crate) mod transcript;
