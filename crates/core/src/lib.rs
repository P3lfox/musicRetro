//! Platform-agnostic core of Reproductor Retro.
//!
//! This crate must never depend on UI code so it can be reused by the
//! desktop, Android, and iOS front-ends.

pub mod config;
pub mod library;
pub mod metadata;
pub mod player;
pub mod system;

#[cfg(test)]
mod test_support;
