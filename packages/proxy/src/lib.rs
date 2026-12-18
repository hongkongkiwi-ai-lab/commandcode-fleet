//! Multi-account Command Code proxy: sticky credential failover in front of
//! any OpenAI-compatible or Anthropic-compatible coding harness, with Gemini,
//! Ollama and transparent native Command Code passthrough modes.

pub mod classify;
pub mod cli_headers;
pub mod config;
pub mod gemini;
pub mod http_body;
pub mod mitm;
pub mod native;
pub mod ollama;
pub mod pool;
pub mod server;
pub mod session;
pub mod stats;
pub mod stream_guard;
pub mod usage;
