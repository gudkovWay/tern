//! Tern Learn host integration: built-in `tern learn` CLI and shared
//! host/Android Even G2 runtime helpers.

pub mod cli;
pub mod g2_session;

pub use cli::main;
