//! RAST — Resource Administration & Storage Toolkit.
//!
//! A self-hosted server administration toolkit with a desktop-like web UI:
//! file station, application deployment, resource monitoring, control panel,
//! backups and audit logs — shipped as a single Rust binary.

pub mod access;
pub mod api;
pub mod appearance;
pub mod apphost;
pub mod audit;
pub mod auth;
pub mod backup;
pub mod casaos_store;
pub mod config;
pub mod db;
pub mod docker;
pub mod error;
pub mod events;
pub mod host_storage;
pub mod jobs;
pub mod mail;
pub mod monitor;
pub mod network;
pub mod notifications;
pub mod packages;
pub mod pty;
pub mod realtime;
pub mod sandbox;
pub mod secrets;
pub mod security;
pub mod server;
pub mod state;
pub mod storage;
pub mod studio;
pub mod terminal;
pub mod update;
pub mod update_center;
pub mod users;
pub mod worker;

/// Product name.
pub const NAME: &str = "RAST";
/// Semantic version of this build (from Cargo.toml).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Product description used in UI/metadata.
pub const DESCRIPTION: &str = "Resource Administration & Storage Toolkit";
