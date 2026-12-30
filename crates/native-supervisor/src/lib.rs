//! Linux launcher and prerequisite checks.
#[cfg(target_os = "linux")]
pub mod doctor;
#[cfg(target_os = "linux")]
pub mod launcher;
