//! Verified SQLite Online Backup API snapshots and rollback-safe restore state machine
//! (`core/backup_service.py` + `core/backup_controller.py`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use ft_domain::{FinanceError, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, backup::Backup};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::SCHEMA_VERSION;
use crate::database::Database;

const BACKUP_SUFFIX: &str = ".sqlite3";
const BACKUP_PREFIX: &str = "finance-tracker-";
pub const MANAGED_BACKUP_RETENTION: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupInfo {
    pub name: String,
    pub size_bytes: u64,
    pub modified_utc: String,
    pub schema_version: i64,
}

#[derive(Debug, Clone)]
pub struct RestorePlan {
    pub source: PathBuf,
    pub staged_database: PathBuf,
    pub source_schema_version: i64,
    pub safety_backup_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreResult {
    pub restored_from: String,
    pub safety_backup: String,
    pub source_schema_version: i64,
    pub schema_version: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BackupMetaStamp {
    ino: u64,
    size_bytes: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
}

pub struct BackupService {
    live_db_path: PathBuf,
    backup_dir: PathBuf,
    /// Listing-only cache mapping managed backup filename -> (inode/size/mtime stamp, schema_version).
    /// Any change in inode, byte length, or nanosecond mtime invalidates the entry immediately.
    /// Restore and inspect paths always bypass this cache and verify SQLite directly.
    list_cache: Mutex<HashMap<String, (BackupMetaStamp, i64)>>,
}

impl BackupService {
    pub fn new(live_db_path: impl Into<PathBuf>, backup_dir: impl Into<PathBuf>) -> Self {
        Self {
            live_db_path: live_db_path.into(),
            backup_dir: backup_dir.into(),
            list_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    pub fn list_backups(&self) -> Result<Vec<BackupInfo>> {
        fs::create_dir_all(&self.backup_dir)
            .map_err(|e| FinanceError::Backup(format!("cannot create backup dir: {e}")))?;
        let mut items = Vec::new();
        let mut seen_names = HashSet::new();
        let entries = fs::read_dir(&self.backup_dir)
            .map_err(|e| FinanceError::Backup(format!("cannot list backups: {e}")))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with(BACKUP_PREFIX) || !name.ends_with(BACKUP_SUFFIX) {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let mod_dur = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            let stamp = mod_dur.map(|d| BackupMetaStamp {
                ino: meta.ino(),
                size_bytes: meta.len(),
                mtime_secs: d.as_secs(),
                mtime_nanos: d.subsec_nanos(),
            });
            let cached_version = stamp.and_then(|s| {
                self.list_cache
                    .lock()
                    .ok()
                    .and_then(|guard| guard.get(name).copied())
                    .filter(|(cached_stamp, _)| *cached_stamp == s)
                    .map(|(_, ver)| ver)
            });
            let schema_version = if let Some(ver) = cached_version {
                ver
            } else {
                match Self::read_schema_version(&path) {
                    Ok(v) => {
                        if let Some(s) = stamp
                            && let Ok(mut guard) = self.list_cache.lock()
                        {
                            guard.insert(name.to_string(), (s, v));
                        }
                        v
                    }
                    Err(err) => {
                        warn!(
                            "Ignoring unreadable managed backup {}: {err}",
                            path.display()
                        );
                        continue;
                    }
                }
            };
            seen_names.insert(name.to_string());
            let modified_utc = mod_dur
                .and_then(|d| DateTime::<Utc>::from_timestamp(d.as_secs() as i64, d.subsec_nanos()))
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();
            items.push(BackupInfo {
                name: name.to_string(),
                size_bytes: meta.len(),
                modified_utc,
                schema_version,
            });
        }
        if let Ok(mut guard) = self.list_cache.lock() {
            guard.retain(|k, _| seen_names.contains(k));
        }
        items.sort_by(|a, b| b.modified_utc.cmp(&a.modified_utc));
        Ok(items)
    }

    pub fn backup_to(&self, destination: &Path) -> Result<BackupInfo> {
        let dest_canon = Self::resolve_path(destination);
        let live_canon = Self::resolve_path(&self.live_db_path);
        if dest_canon == live_canon {
            return Err(FinanceError::Backup(
                "backup destination cannot be the live database".to_string(),
            ));
        }
        self.backup_live_database(&dest_canon)?;
        self.inspect(&dest_canon)
    }

    pub fn create_managed_backup(&self, prune: bool) -> Result<BackupInfo> {
        fs::create_dir_all(&self.backup_dir)
            .map_err(|e| FinanceError::Backup(format!("cannot create backup dir: {e}")))?;
        let stamp = Utc::now().format("%Y%m%dT%H%M%S.%6fZ");
        let dest = self
            .backup_dir
            .join(format!("{BACKUP_PREFIX}{stamp}{BACKUP_SUFFIX}"));
        let info = self.backup_to(&dest)?;
        if let Ok(meta) = fs::metadata(&dest)
            && let Some(mod_dur) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            && let Ok(mut guard) = self.list_cache.lock()
        {
            guard.insert(
                info.name.clone(),
                (
                    BackupMetaStamp {
                        ino: meta.ino(),
                        size_bytes: meta.len(),
                        mtime_secs: mod_dur.as_secs(),
                        mtime_nanos: mod_dur.subsec_nanos(),
                    },
                    info.schema_version,
                ),
            );
        }
        if prune {
            self.prune_managed_backups(&dest);
        }
        Ok(info)
    }

    pub fn export_backup(&self, destination: &Path) -> Result<BackupInfo> {
        let mut dest = destination.to_path_buf();
        let has_ext = dest
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("sqlite3"));
        if !has_ext {
            let mut s = dest.into_os_string();
            s.push(BACKUP_SUFFIX);
            dest = PathBuf::from(s);
        }
        self.backup_to(&dest)
    }

    pub fn managed_path(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty()
            || Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name)
            || !name.starts_with(BACKUP_PREFIX)
            || !name.ends_with(BACKUP_SUFFIX)
        {
            return Err(FinanceError::Backup(
                "invalid managed backup identifier".to_string(),
            ));
        }
        let candidate = self.backup_dir.join(name);
        if !candidate.is_file() {
            return Err(FinanceError::Backup(
                "backup file does not exist".to_string(),
            ));
        }
        Ok(candidate)
    }

    pub fn inspect(&self, source: &Path) -> Result<BackupInfo> {
        if !source.is_file() {
            return Err(FinanceError::Backup(
                "backup file does not exist".to_string(),
            ));
        }
        let schema_version = Self::verify_sqlite_file(source, false)?;
        let meta = fs::metadata(source)
            .map_err(|e| FinanceError::Backup(format!("cannot stat backup: {e}")))?;
        let modified_utc = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| DateTime::<Utc>::from_timestamp(d.as_secs() as i64, d.subsec_nanos()))
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();
        Ok(BackupInfo {
            name: source
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("backup.sqlite3")
                .to_string(),
            size_bytes: meta.len(),
            modified_utc,
            schema_version,
        })
    }

    pub fn prepare_restore(&self, source: &Path) -> Result<RestorePlan> {
        let src_canon = Self::resolve_path(source);
        let live_canon = Self::resolve_path(&self.live_db_path);
        if src_canon == live_canon {
            return Err(FinanceError::Backup(
                "cannot restore the live database onto itself".to_string(),
            ));
        }
        let source_schema = Self::verify_sqlite_file(&src_canon, false)?;
        let safety = self.create_managed_backup(false)?;

        let parent = self
            .live_db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base_name = self
            .live_db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("finance.db");
        let staging = parent.join(format!(
            ".{base_name}.restore-{}.tmp",
            Uuid::new_v4().simple()
        ));

        let prep_res = (|| -> Result<()> {
            Self::copy_sqlite_database(&src_canon, &staging)?;
            let mut staged = Database::new(&staging);
            staged.open()?;
            let res = (|| -> Result<()> {
                staged.migrate()?;
                staged.integrity_check()?;
                staged.checkpoint()?;
                Ok(())
            })();
            staged.close();
            Self::remove_sidecars(&staging);
            res
        })();

        if let Err(err) = prep_res {
            let _ = fs::remove_file(&staging);
            Self::remove_sidecars(&staging);
            return Err(err);
        }

        Ok(RestorePlan {
            source: src_canon,
            staged_database: staging,
            source_schema_version: source_schema,
            safety_backup_name: safety.name,
        })
    }

    pub fn cancel_restore(&self, plan: &RestorePlan) {
        let _ = fs::remove_file(&plan.staged_database);
        Self::remove_sidecars(&plan.staged_database);
    }

    /// Perform the short live-file swap on the owning Database instance with rollback protection.
    pub fn finalize_restore(
        &self,
        live_db: &mut Database,
        plan: &RestorePlan,
    ) -> Result<RestoreResult> {
        let staging = &plan.staged_database;
        if !staging.is_file() {
            return Err(FinanceError::Backup(
                "prepared restore database is missing".to_string(),
            ));
        }
        if Self::read_schema_version(staging)? != SCHEMA_VERSION {
            return Err(FinanceError::Backup(
                "prepared restore database is not at the current schema".to_string(),
            ));
        }

        let live = live_db.path().to_path_buf();
        let parent = live
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|e| FinanceError::Backup(format!("cannot create db dir: {e}")))?;
        let base_name = live
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("finance.db");
        let rollback = parent.join(format!(
            ".{base_name}.rollback-{}.tmp",
            Uuid::new_v4().simple()
        ));
        let failed = parent.join(format!(
            ".{base_name}.failed-{}.tmp",
            Uuid::new_v4().simple()
        ));

        let mut original_moved = false;
        let swap_res: Result<()> = (|| {
            live_db.checkpoint()?;
            live_db.close();
            Self::remove_sidecars(&live);
            if live.exists() {
                fs::rename(&live, &rollback)
                    .map_err(|e| FinanceError::Backup(format!("cannot move live db: {e}")))?;
                original_moved = true;
            }
            fs::rename(staging, &live)
                .map_err(|e| FinanceError::Backup(format!("cannot place restored db: {e}")))?;
            Self::remove_sidecars(&live);
            live_db.open()?;
            Ok(())
        })();

        if let Err(err) = swap_res {
            let recovery: Result<()> = (|| {
                if original_moved {
                    live_db.close();
                    if live.exists() {
                        fs::rename(&live, &failed).map_err(|e| {
                            FinanceError::Backup(format!("cannot quarantine failed db: {e}"))
                        })?;
                    }
                    Self::remove_sidecars(&live);
                    fs::rename(&rollback, &live).map_err(|e| {
                        FinanceError::Backup(format!("cannot restore rollback db: {e}"))
                    })?;
                }
                if !live.is_file() {
                    return Err(FinanceError::Backup(
                        "previous live database is missing".to_string(),
                    ));
                }
                live_db.open()?;
                Ok(())
            })();
            let _ = fs::remove_file(staging);
            if recovery.is_err() {
                return Err(FinanceError::Backup(
                    "restore failed and the previous database could not be reopened".to_string(),
                ));
            }
            let _ = fs::remove_file(&failed);
            return Err(FinanceError::Backup(format!(
                "restore failed; previous database was restored ({err})"
            )));
        }

        let _ = fs::remove_file(&rollback);
        let _ = fs::remove_file(staging);
        Ok(RestoreResult {
            restored_from: plan
                .source
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("backup.sqlite3")
                .to_string(),
            safety_backup: plan.safety_backup_name.clone(),
            source_schema_version: plan.source_schema_version,
            schema_version: SCHEMA_VERSION,
        })
    }

    fn backup_live_database(&self, destination: &Path) -> Result<()> {
        if let Some(parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| FinanceError::Backup(format!("cannot create backup parent: {e}")))?;
        }
        let file_name = destination
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("backup.sqlite3");
        let temp =
            destination.with_file_name(format!(".{file_name}.{}.tmp", Uuid::new_v4().simple()));
        let res = (|| -> Result<()> {
            Self::copy_sqlite_database(&self.live_db_path, &temp)?;
            Self::verify_sqlite_file(&temp, true)?;
            fs::rename(&temp, destination)
                .map_err(|e| FinanceError::Backup(format!("cannot move backup into place: {e}")))?;
            Self::restrict_permissions(destination);
            Ok(())
        })();
        let _ = fs::remove_file(&temp);
        res
    }

    fn copy_sqlite_database(source: &Path, destination: &Path) -> Result<()> {
        if !source.is_file() {
            return Err(FinanceError::Backup(
                "source database does not exist".to_string(),
            ));
        }
        if let Some(parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| FinanceError::Backup(format!("cannot create target dir: {e}")))?;
        }
        let _ = fs::remove_file(destination);

        let src_conn = Self::connect_readonly(source)?;
        let mut dst_conn = Connection::open(destination)
            .map_err(|e| FinanceError::Backup(format!("SQLite backup open failed: {e}")))?;
        Self::restrict_permissions(destination);
        {
            let backup = Backup::new(&src_conn, &mut dst_conn)
                .map_err(|e| FinanceError::Backup(format!("SQLite backup init failed: {e}")))?;
            backup
                .run_to_completion(256, Duration::ZERO, None)
                .map_err(|e| FinanceError::Backup(format!("SQLite backup failed: {e}")))?;
        }
        Ok(())
    }

    fn verify_sqlite_file(path: &Path, require_current_schema: bool) -> Result<i64> {
        let schema_version = Self::read_schema_version(path)?;
        let conn = Self::connect_readonly(path)?;
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(|e| FinanceError::Backup(format!("backup verification failed: {e}")))?;
        if integrity != "ok" {
            return Err(FinanceError::Backup(format!(
                "backup integrity_check failed: {integrity}"
            )));
        }
        let mut stmt = conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(|e| FinanceError::Backup(format!("backup verification failed: {e}")))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| FinanceError::Backup(format!("backup verification failed: {e}")))?;
        if rows
            .next()
            .map_err(|e| FinanceError::Backup(format!("backup verification failed: {e}")))?
            .is_some()
        {
            return Err(FinanceError::Backup(
                "backup foreign_key_check reported violations".to_string(),
            ));
        }
        if require_current_schema && schema_version != SCHEMA_VERSION {
            return Err(FinanceError::Backup(format!(
                "prepared database schema {schema_version} does not match current schema {SCHEMA_VERSION}"
            )));
        }
        Ok(schema_version)
    }

    fn read_schema_version(path: &Path) -> Result<i64> {
        let conn = Self::connect_readonly(path)?;
        let has_table: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::Backup(format!("backup schema inspection failed: {e}")))?;
        if has_table.is_none() {
            return Err(FinanceError::Backup(
                "file is not a Finance Tracker database".to_string(),
            ));
        }
        let version: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::Backup(format!("backup schema inspection failed: {e}")))?;
        if version <= 0 {
            return Err(FinanceError::Backup(
                "backup schema version is invalid".to_string(),
            ));
        }
        if version > SCHEMA_VERSION {
            return Err(FinanceError::Backup(format!(
                "backup schema {version} is newer than supported schema {SCHEMA_VERSION}"
            )));
        }
        Ok(version)
    }

    fn connect_readonly(path: &Path) -> Result<Connection> {
        if !path.is_file() {
            return Err(FinanceError::Backup(
                "backup file does not exist".to_string(),
            ));
        }
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| FinanceError::Backup(format!("cannot open backup database read-only: {e}")))
    }

    fn is_managed_backup_name(name: &str) -> bool {
        // Exact match for `^finance-tracker-\d{8}T\d{6}\.\d{6}Z\.sqlite3$`
        let Some(rest) = name.strip_prefix(BACKUP_PREFIX) else {
            return false;
        };
        let Some(stamp) = rest.strip_suffix(BACKUP_SUFFIX) else {
            return false;
        };
        let bytes = stamp.as_bytes();
        bytes.len() == 23
            && bytes[0..8].iter().all(|b| b.is_ascii_digit())
            && bytes[8] == b'T'
            && bytes[9..15].iter().all(|b| b.is_ascii_digit())
            && bytes[15] == b'.'
            && bytes[16..22].iter().all(|b| b.is_ascii_digit())
            && bytes[22] == b'Z'
    }

    fn prune_managed_backups(&self, keep: &Path) {
        let Ok(entries) = fs::read_dir(&self.backup_dir) else {
            return;
        };
        let keep_canon = Self::resolve_path(keep);
        let mut candidates: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() {
                    return None;
                }
                let name = p.file_name()?.to_str()?.to_string();
                if Self::is_managed_backup_name(&name) {
                    Some((name, p))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        for (name, path) in candidates.into_iter().skip(MANAGED_BACKUP_RETENTION) {
            if Self::resolve_path(&path) == keep_canon {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => {
                    if let Ok(mut guard) = self.list_cache.lock() {
                        guard.remove(&name);
                    }
                    info!("Removed old managed backup {name}");
                }
                Err(err) => warn!("Could not remove old managed backup {name}: {err}"),
            }
        }
    }

    fn restrict_permissions(path: &Path) {
        if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            warn!(
                "Could not restrict backup permissions for {}: {err}",
                path.display()
            );
        }
    }

    fn remove_sidecars(path: &Path) {
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        let _ = fs::remove_file(wal);
        let mut shm = path.as_os_str().to_os_string();
        shm.push("-shm");
        let _ = fs::remove_file(shm);
    }

    fn resolve_path(path: &Path) -> PathBuf {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }
}

#[derive(Default)]
struct LifecycleState {
    operation_active: bool,
    restore_in_progress: bool,
}

/// Serializes backup, export, and restore lifecycle transitions across threads.
pub struct BackupController {
    service: BackupService,
    state: Mutex<LifecycleState>,
}

impl BackupController {
    pub fn new(service: BackupService) -> Self {
        Self {
            service,
            state: Mutex::new(LifecycleState::default()),
        }
    }

    pub fn service(&self) -> &BackupService {
        &self.service
    }

    pub fn is_busy(&self) -> bool {
        self.state
            .lock()
            .map(|s| s.operation_active || s.restore_in_progress)
            .unwrap_or(false)
    }

    pub fn list_backups(&self) -> Result<Vec<BackupInfo>> {
        self.service.list_backups()
    }

    pub fn create_backup(&self) -> Result<BackupInfo> {
        self.begin_operation()?;
        let res = self.service.create_managed_backup(true);
        self.end_operation(false);
        res
    }

    pub fn export_backup(&self, destination: &Path) -> Result<BackupInfo> {
        self.begin_operation()?;
        let res = self.service.export_backup(destination);
        self.end_operation(false);
        res
    }

    pub fn prepare_managed_restore(&self, name: &str) -> Result<RestorePlan> {
        self.begin_restore()?;
        let res = self
            .service
            .managed_path(name)
            .and_then(|p| self.service.prepare_restore(&p));
        match res {
            Ok(plan) => {
                self.end_operation(true);
                Ok(plan)
            }
            Err(err) => {
                self.abort_restore_state();
                Err(err)
            }
        }
    }

    pub fn prepare_external_restore(&self, source: &Path) -> Result<RestorePlan> {
        self.begin_restore()?;
        match self.service.prepare_restore(source) {
            Ok(plan) => {
                self.end_operation(true);
                Ok(plan)
            }
            Err(err) => {
                self.abort_restore_state();
                Err(err)
            }
        }
    }

    pub fn cancel_restore(&self, plan: &RestorePlan) {
        self.service.cancel_restore(plan);
        self.abort_restore_state();
    }

    pub fn finalize_restore(
        &self,
        live_db: &mut Database,
        plan: &RestorePlan,
    ) -> Result<RestoreResult> {
        {
            let mut st = self
                .state
                .lock()
                .map_err(|_| FinanceError::Backup("backup lock poisoned".to_string()))?;
            if !st.restore_in_progress {
                return Err(FinanceError::Backup(
                    "no prepared restore is in progress".to_string(),
                ));
            }
            if st.operation_active {
                return Err(FinanceError::Backup(
                    "another backup or restore operation is already in progress".to_string(),
                ));
            }
            st.operation_active = true;
        }
        let res = self.service.finalize_restore(live_db, plan);
        self.abort_restore_state();
        res
    }

    fn begin_operation(&self) -> Result<()> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| FinanceError::Backup("backup lock poisoned".to_string()))?;
        if st.operation_active || st.restore_in_progress {
            return Err(FinanceError::Backup(
                "another backup or restore operation is already in progress".to_string(),
            ));
        }
        st.operation_active = true;
        Ok(())
    }

    fn begin_restore(&self) -> Result<()> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| FinanceError::Backup("backup lock poisoned".to_string()))?;
        if st.operation_active || st.restore_in_progress {
            return Err(FinanceError::Backup(
                "another backup or restore operation is already in progress".to_string(),
            ));
        }
        st.operation_active = true;
        st.restore_in_progress = true;
        Ok(())
    }

    fn end_operation(&self, keep_restore: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.operation_active = false;
            if !keep_restore {
                st.restore_in_progress = false;
            }
        }
    }

    fn abort_restore_state(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.operation_active = false;
            st.restore_in_progress = false;
        }
    }
}
