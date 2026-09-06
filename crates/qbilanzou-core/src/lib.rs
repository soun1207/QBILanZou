//! # qbilanzou-core
//!
//! 蓝奏云优享版 (ilanzou.com) 协议与传输内核。
//!
//! 协议知识来自公开接口行为观察（行为参考：OpenList `drivers/ilanzou`），
//! 本 crate 为独立清洁实现，未复制任何参考项目的代码。
//! 设计约束：不依赖任何 GUI 框架，可被 CLI / 测试 / Tauri 壳直接复用。

pub mod client;
pub mod download;
pub mod endpoints;
pub mod error;
pub mod sign;
pub mod types;
pub mod upload;
