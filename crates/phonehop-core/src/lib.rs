//! phonehop core: device access, capability model, backup format, engine.

pub mod atomic_file;
mod base64;
mod category;
pub mod checksum;
pub mod counting_reader;
pub mod device;
pub mod engine;
pub mod error;
pub mod export_dir;
#[cfg(any(test, feature = "fake"))]
pub mod fake_phone;
pub mod format;
pub mod html;
pub mod iphone;
pub mod journal;
pub mod local_time;
pub mod model;
pub mod plist;
pub mod private;
pub mod secret;
pub mod sms_backup;
pub mod state_dir;
pub mod stop;
pub mod survey;
#[cfg(test)]
mod test_support;
pub mod time;
pub mod xml;

pub use error::{Error, Result};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
