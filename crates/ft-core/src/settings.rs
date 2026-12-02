//! Application settings compatible with `$XDG_CONFIG_HOME/finance-tracker/settings.json`.

use std::fs;
use std::path::{Path, PathBuf};

use ft_domain::{FinanceError, Result};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{DEFAULT_BOOK_CURRENCY, DEFAULT_RECONCILIATION_REVIEW_MODE};

const ALLOWED_REVIEW_MODES: [&str; 2] = ["FULL_REVIEW", "ASSISTED_REVIEW"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub book_currency: String,
    pub reconciliation_review_mode: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            book_currency: DEFAULT_BOOK_CURRENCY.to_string(),
            reconciliation_review_mode: DEFAULT_RECONCILIATION_REVIEW_MODE.to_string(),
        }
    }
}

impl Settings {
    pub fn validate(&mut self) -> Result<()> {
        if self.book_currency.len() != 3
            || !self.book_currency.bytes().all(|b| b.is_ascii_alphabetic())
        {
            return Err(FinanceError::Validation(
                "book_currency must be a three-letter currency code".to_string(),
            ));
        }
        self.book_currency = self.book_currency.to_ascii_uppercase();
        if !ALLOWED_REVIEW_MODES.contains(&self.reconciliation_review_mode.as_str()) {
            return Err(FinanceError::Validation(
                "invalid reconciliation_review_mode".to_string(),
            ));
        }
        Ok(())
    }
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Settings {
        let mut defaults = Settings::default();
        if !self.path.exists() {
            return defaults;
        }
        let Ok(text) = fs::read_to_string(&self.path) else {
            warn!(
                "Could not read settings from {}; using defaults",
                self.path.display()
            );
            return defaults;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
            warn!("Invalid JSON in {}; using defaults", self.path.display());
            return defaults;
        };
        let Some(obj) = val.as_object() else {
            warn!(
                "Invalid settings document in {}; expected JSON object, using defaults",
                self.path.display()
            );
            return defaults;
        };

        if let Some(v) = obj.get("book_currency") {
            if let Some(s) = v.as_str() {
                defaults.book_currency = s.to_string();
            } else {
                warn!(
                    "Invalid book_currency type in {}; using defaults",
                    self.path.display()
                );
                return Settings::default();
            }
        }
        if let Some(v) = obj.get("reconciliation_review_mode") {
            if let Some(s) = v.as_str() {
                defaults.reconciliation_review_mode = s.to_string();
            } else {
                warn!(
                    "Invalid reconciliation_review_mode type in {}; using defaults",
                    self.path.display()
                );
                return Settings::default();
            }
        }

        if let Err(err) = defaults.validate() {
            warn!(
                "Invalid settings in {}: {err}; using defaults",
                self.path.display()
            );
            return Settings::default();
        }
        defaults
    }
}
