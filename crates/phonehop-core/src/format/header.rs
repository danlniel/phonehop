use serde::{Deserialize, Serialize};

use crate::{Error, Result};

pub const FORMAT_NAME: &str = "phonehop-backup";
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub format: String,
    pub version: u32,
    pub encrypted: bool,
    pub created_by: String,
}

impl Header {
    pub fn new(encrypted: bool) -> Self {
        Header {
            format: FORMAT_NAME.into(),
            version: FORMAT_VERSION,
            encrypted,
            created_by: format!("phonehop {}", crate::VERSION),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT_NAME {
            return Err(Error::Format(format!(
                "not a phonehop backup (format `{}`)",
                self.format
            )));
        }
        if self.version > FORMAT_VERSION {
            return Err(Error::Format(format!(
                "made by a newer phonehop (format version {}); please update phonehop",
                self.version
            )));
        }
        Ok(())
    }
}
