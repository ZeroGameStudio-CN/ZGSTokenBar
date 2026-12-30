pub mod activity;
pub(crate) mod agy_db;
pub mod dpapi;
pub mod env_hygiene;
pub mod history;
pub mod ipc;
pub mod ledger;
pub mod mail_sync;
pub mod paths;
pub mod providers;
pub mod rate;
pub mod reset_forecast;
pub mod router;
pub mod scanner;
pub mod settings;
pub mod sysmetrics;
pub mod updates;

pub const PRODUCT_VERSION: &str = env!("CARGO_PKG_VERSION");
