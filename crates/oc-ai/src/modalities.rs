//! Non-chat modalities (spec §8).
//!
//! The Rust crate has OpenAI-compatible image streaming, generic queued image route composition, a provider-neutral
//! generation poller, and initial OpenAI-compatible speech and transcription routes. Remaining parity work: native
//! queued image protocols; Google, ElevenLabs, Deepgram and Cartesia speech; Google, ElevenLabs,
//! Deepgram and AssemblyAI transcription; and provider-specific response/event parity for the OpenAI routes.
//!
//! The upstream `packages/ai/src` checkout has no evaluation client module, so there is no evaluation integration
//! to port from that package. Evaluation tooling outside `packages/ai` is not part of this crate's modality API.
