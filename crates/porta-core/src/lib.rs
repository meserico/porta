//! Protocol adapters, encryption, profiles, transfers and localization of Porta. No UI dependency.
pub mod demo;
pub mod error;
pub mod fs;
pub mod i18n;
pub mod known_hosts;
pub mod oauth;
pub mod paths;
pub mod profile;
pub mod providers;
pub mod security;
pub mod transfers;
pub mod update;

pub use error::{Error, Result};
