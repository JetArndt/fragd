//! FRAGD transfer engine.
//!
//! The engine is independent of any GUI toolkit. Native hosts use
//! [`EngineHandle`] (directly in Rust or through the C ABI crate) and read
//! immutable snapshots while treating change callbacks as invalidation hints.

pub mod engine;
pub mod error;
pub mod identity;
pub mod local;
pub mod transport;
mod ws;

pub use engine::{EngineConfig, EngineHandle, UiCommand, DEFAULT_SERVER_URL};
pub use error::CoreError;
pub use identity::Identity;
