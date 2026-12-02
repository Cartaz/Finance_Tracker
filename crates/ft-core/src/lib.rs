//! Finance Tracker core persistence (SQLite v10), accounting services,
//! reporting, reconciliation, scheduling, budgeting, loans, forecasting and backup/restore.

pub mod account;
pub mod account_setup;
pub mod app_state;
pub mod backup;
pub mod book;
pub mod budget;
pub mod category;
pub mod controller;
pub mod currency;
pub mod database;
pub mod forecast;
pub mod fx;
pub mod ledger;
pub mod loan;
pub mod migrations;
pub mod payee;
pub mod reconciliation;
pub mod reporting;
pub mod scheduled;
pub mod settings;

pub const APP_SLUG: &str = "finance-tracker";
pub const SCHEMA_VERSION: i64 = 10;
pub const DEFAULT_BOOK_CURRENCY: &str = "EUR";
pub const DEFAULT_RECONCILIATION_REVIEW_MODE: &str = "FULL_REVIEW";

use std::path::PathBuf;
use suite_platform::XdgPaths;

/// Canonical XDG paths for Finance Tracker, matching `config/constants.py`.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub database_path: PathBuf,
    pub backup_dir: PathBuf,
    pub log_dir: PathBuf,
    pub settings_path: PathBuf,
}

impl AppPaths {
    pub fn from_xdg() -> Self {
        let xdg = XdgPaths::for_app(APP_SLUG);
        let database_path = xdg.data_dir.join("finance.db");
        let backup_dir = xdg.data_dir.join("backups");
        let log_dir = xdg.data_dir.join("logs");
        let settings_path = xdg.config_dir.join("settings.json");
        Self {
            data_dir: xdg.data_dir,
            config_dir: xdg.config_dir,
            database_path,
            backup_dir,
            log_dir,
            settings_path,
        }
    }

    pub fn ensure_directories(&self) -> std::result::Result<(), suite_platform::PlatformError> {
        suite_platform::ensure_dir_0700(&self.data_dir)?;
        suite_platform::ensure_dir_0700(&self.config_dir)?;
        suite_platform::ensure_dir_0700(&self.backup_dir)?;
        suite_platform::ensure_dir_0700(&self.log_dir)?;
        Ok(())
    }
}
