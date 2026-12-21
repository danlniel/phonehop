//! phonehop core: device access, capability model, backup format, engine.

pub mod adbfetch;
pub mod capability;
pub mod category;
pub mod cmd;
pub mod device;
pub mod engine;
pub mod error;
pub mod format;
pub mod journal;
pub mod quote;
pub mod time;
pub mod xml;

pub use error::{Error, Result};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
