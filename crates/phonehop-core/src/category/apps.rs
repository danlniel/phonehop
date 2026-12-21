//! Apps (spec §8.6): listing, APK backup, install sessions, Play Protect pause.

/// `pm path` for many packages in one adb call; packages are the positional arguments.
pub const APK_PATHS_SCRIPT: &str = "for p in \"$@\"; do echo \"@pkg $p\"; pm path \"$p\"; done";
