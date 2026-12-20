pub mod catalog;
pub mod compact;
pub mod config;
pub mod health;
pub mod inference;
pub mod peer;
pub mod route;
pub mod selftest;
pub mod server;
pub mod services;
pub mod util;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
