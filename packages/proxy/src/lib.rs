//! Multi-account Command Code proxy: sticky credential failover in front of
//! any OpenAI-compatible or Anthropic-compatible coding harness.

pub mod classify;
pub mod config;
pub mod pool;
pub mod server;
