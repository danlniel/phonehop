//! A backup of an iPhone that Finder, the Apple Devices app, iTunes or `idevicebackup2` made, with
//! or without a password. phonehop only reads it, and never writes anything into its folder.
//!
//! `Manifest.db` lists the files. Each lies in a folder of two hex digits under a name of 40,
//! the hash of where it was on the iPhone. The layout is the same from iOS 10.2 on.

pub mod database;
mod keys;
mod record;
pub mod stored_file;
mod wal;
