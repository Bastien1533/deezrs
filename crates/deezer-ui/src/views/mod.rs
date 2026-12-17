//! Official-Deezer UI views composed by `RootView`.

pub mod artist;
pub mod components;
pub mod connect;
pub mod detail;
pub mod downloads;
pub mod explore;
pub mod home;
pub mod library;
pub mod login;
pub mod modals;
pub mod player_bar;
pub mod queue_overlay;
pub mod search;
pub mod settings;
pub mod shell;

pub use shell::{ActiveInput, RootView};
