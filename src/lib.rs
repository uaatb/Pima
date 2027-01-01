//! Backend for the standalone watch-quote agent.
//!
//! The GPUI desktop shell lives in the binary; this library holds the quote
//! book, local persistence and DeepSeek conversation loop so they can be tested
//! without opening a window.

pub mod agent;
pub mod quote;
pub mod service;
pub mod usage;
