//! The runtime halves of the built-in provider plugins (Azure, OpenAI, GitHub Copilot, the local model servers)
//! and which of them reload their providers when an integration's active credential switches.

pub mod azure;
pub mod copilot;
pub mod google_ai_plan;
pub mod litellm;
pub mod local;
pub mod openai;
pub mod reload;
