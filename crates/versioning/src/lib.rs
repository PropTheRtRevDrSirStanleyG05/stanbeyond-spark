//! Invisible versioning: every project save is a restore point.
//!
//! Git-backed underneath. On every save the project JSON is committed
//! to a git repo (the system `git` binary is invoked — no git
//! dependency is added). If `git` is absent, or the project directory
//! is not / cannot become a git repo, the store falls back to
//! timestamped copies in a `.versions/` folder and says so honestly
//! (`StoreMode::CopyFallback`, visible in `mode()` and in every
//! `RestorePoint`'s `backend` field).
//!
//! Rollback is itself undoable: restoring a point first saves the
//! current working-tree state as a fresh restore point ("pre-rollback
//! snapshot"), so a rollback can itself be rolled back.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VersionError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("git command failed ({command}): {detail}")]
    GitFailed { command: String, detail: String },
    #[error("restore point '{0}' not found")]
    PointNotFound(String),
    #[error("project file missing: {0}")]
    ProjectMissing(PathBuf),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Which backend is actually storing the restore points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreMode {
    /// Real git commits in the project directory.
    Git,
    /// Timestamped copies under `.versions/` (git unavailable).
    CopyFallback,
}

/// One restore point: a moment the project can be rolled back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorePoint {
    /// Git commit hash, or the copy file's stem in fallback mode.
    pub id: String,
    /// Unix seconds.
    pub timestamp: u64,
    /// Human-readable message, e.g. "Save: added boss room".
    pub message: String,
    pub backend: StoreMode,
}

/// The version store for one project file.
pub struct VersionStore {
    /// Directory holding the project (the git repo root / .versions parent).
    project_dir: PathBuf,
    /// Project file name inside `project_dir`, e.g. "project.json".
    project_file: String,
    mode: StoreMode,
}

impl VersionStore {
    /// Open a store for `project_dir/project_file`. Tries git first:
    /// initialises a repo (with a local identity for commits) if the
    /// directory is not one yet. Falls back to copies if git is absent
    /// or any git step fails.
    pub fn open(project_dir: impl Into<PathBuf>, project_file: impl Into<String>) -> Self {
        Self::open_inner(project_dir.into(), project_file.into(), false)
    }

    /// Same as `open`, but never uses git (copy fallback only).
    pub fn open_copy_fallback(project_dir: impl Into<PathBuf>, project_file: impl Into<String>) -> Self {
        Self::open_inner(project_dir.into(), project_file.into(), true)
    }

    fn open_inner(project_dir: PathBuf, project_file: String, force_fallback: bool) -> Self {
        let mut store = Self { project_dir, project_file, mode: StoreMode::CopyFallback };
        if !force_fallback && git_available() && store.ensure_repo().is_ok() {
            store.mode = StoreMode::Git;
        }
        store
    }

    pub fn mode(&self) -> StoreMode { self.mode }
    pub fn project_path(&self) -> PathBuf { self.project_dir.join(&self.project_file) }
    fn versions_dir(&self) -> PathBuf { self.project_dir.join(".versions") }

    fn ensure_repo(&self) -> Result<(), VersionError> {
        if !self.project_dir.join(".git").exists() {
            self.git(&["init", "-q"])?;
            // Local identity so commits never depend on global git config.
            self.git(&["config", "user.email", "stanbeyond@local"])?;
            self.git(&["config", "user.name", "STANBEYOND Spark"])?;
        }
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String, VersionError> {
        let out = Command::new("git").args(args).current_dir(&self.project_dir).output()?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(VersionError::GitFailed {
                command: format!("git {}", args.join(" ")),
                detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            })
        }
    }

    /// Save the current project file as a new restore point.
    /// `message` is shown in the editor's restore-point list.
    pub fn save_snapshot(&self, message: impl Into<String>) -> Result<RestorePoint, VersionError> {
        let message = message.into();
        let path = self.project_path();
        if !path.exists() {
            return Err(VersionError::ProjectMissing(path));
        }
        let timestamp = now_secs();
        match self.mode {
            StoreMode::Git => self.save_git(&message, timestamp),
            StoreMode::CopyFallback => self.save_copy(&message, timestamp),
        }
    }

    fn save_git(&self, message: &str, timestamp: u64) -> Result<RestorePoint, VersionError> {
        // If the repo vanished / git broke, degrade to copies rather
        // than losing the save.
        let result = (|| -> Result<RestorePoint, VersionError> {
            self.git(&["add", &self.project_file])?;
            // Always commit, even with no content change (--allow-empty):
            // every save is a restore point, and the pre-rollback
            // snapshot taken by restore() must be a DISTINCT point from
            // HEAD, or a rollback could not itself be rolled back.
            self.git(&["commit", "-q", "--allow-empty", "-m", message])?;
            let head = self.git(&["rev-parse", "HEAD"])?;
            Ok(RestorePoint { id: head, timestamp, message: message.to_string(), backend: StoreMode::Git })
        })();
        match result {
            Ok(p) => Ok(p),
            Err(_) => self.save_copy(message, timestamp),
        }
    }

    fn save_copy(&self, message: &str, timestamp: u64) -> Result<RestorePoint, VersionError> {
        let dir = self.versions_dir();
        fs::create_dir_all(&dir)?;
        // Nanosecond precision: two saves in the same second must be
        // two distinct restore points, not one overwriting the other.
        let (mut secs, mut nanos) = now_parts();
        let _ = timestamp; // id carries its own timestamp; keep the param for the git path
        let mut id = format!("{secs}-{nanos:09}");
        while dir.join(format!("{id}.json")).exists() {
            nanos += 1;
            if nanos >= 1_000_000_000 {
                nanos = 0;
                secs += 1;
            }
            id = format!("{secs}-{nanos:09}");
        }
        let dest = dir.join(format!("{id}.json"));
        fs::copy(self.project_path(), &dest)?;
        // Sidecar message file so `list_points` can show it.
        fs::write(dir.join(format!("{id}.message")), message)?;
        Ok(RestorePoint { id, timestamp: secs, message: message.to_string(), backend: StoreMode::CopyFallback })
    }

    /// List restore points, newest first. Each entry carries its time
    /// + message for the editor's one-click list.
    pub fn list_points(&self) -> Result<Vec<RestorePoint>, VersionError> {
        match self.mode {
            StoreMode::Git => self.list_git(),
            StoreMode::CopyFallback => self.list_copy(),
        }
    }

    fn list_git(&self) -> Result<Vec<RestorePoint>, VersionError> {
        // "<hash> <unix-timestamp> <message>", one per line.
        let out = match self.git(&["log", "--format=%H %ct %s"]) {
            Ok(o) => o,
            Err(_) => return self.list_copy(),
        };
        let mut points = Vec::new();
        for line in out.lines() {
            let mut parts = line.splitn(3, ' ');
            let (Some(id), Some(ts), Some(msg)) = (parts.next(), parts.next(), parts.next()) else { continue };
            points.push(RestorePoint {
                id: id.to_string(),
                timestamp: ts.parse().unwrap_or(0),
                message: msg.to_string(),
                backend: StoreMode::Git,
            });
        }
        Ok(points)
    }

    fn list_copy(&self) -> Result<Vec<RestorePoint>, VersionError> {
        let dir = self.versions_dir();
        let mut points = Vec::new();
        if dir.exists() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(stem) = name.strip_suffix(".json") {
                    // Stem is "<unix-secs>-<nanos>"; the timestamp is the secs part.
                    let secs_part = stem.split('-').next().unwrap_or(stem);
                    if let Ok(ts) = secs_part.parse::<u64>() {
                        let message = fs::read_to_string(dir.join(format!("{stem}.message")))
                            .unwrap_or_else(|_| "(no message)".to_string());
                        points.push(RestorePoint { id: stem.to_string(), timestamp: ts, message, backend: StoreMode::CopyFallback });
                    }
                }
            }
        }
        points.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
        Ok(points)
    }

    /// Restore a point with one call. The current state is first saved
    /// as a fresh restore point ("pre-rollback snapshot ..."), so the
    /// rollback itself is undoable. Returns the pre-rollback point.
    pub fn restore(&self, id: &str) -> Result<RestorePoint, VersionError> {
        // Confirm the point exists before touching anything.
        if !self.list_points()?.iter().any(|p| p.id == id) {
            return Err(VersionError::PointNotFound(id.to_string()));
        }
        let pre = self.save_snapshot(format!("Pre-rollback snapshot (restoring {id})"))?;
        match self.mode {
            StoreMode::Git => {
                self.git(&["checkout", id, "--", &self.project_file])?;
            }
            StoreMode::CopyFallback => {
                let src = self.versions_dir().join(format!("{id}.json"));
                fs::copy(src, self.project_path())?;
            }
        }
        Ok(pre)
    }
}

pub fn git_available() -> bool {
    Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

pub fn now_secs() -> u64 {
    now_parts().0
}

fn now_parts() -> (u64, u32) {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_project() -> (PathBuf, VersionStore) {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("versioning-test-{n}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v1"}"#).unwrap();
        let store = VersionStore::open(&dir, "project.json");
        (dir, store)
    }

    fn read(dir: &std::path::Path) -> String {
        fs::read_to_string(dir.join("project.json")).unwrap()
    }

    #[test]
    fn save_creates_a_restore_point() {
        let (dir, store) = temp_project();
        assert_eq!(store.mode(), StoreMode::Git, "git is present in this VM, so git mode is expected");
        let p = store.save_snapshot("Save: first version").unwrap();
        assert!(!p.id.is_empty());
        let points = store.list_points().unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].message, "Save: first version");
        assert_eq!(points[0].id, p.id);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rollback_restores_earlier_bytes_and_is_itself_a_point() {
        let (dir, store) = temp_project();
        let first = store.save_snapshot("v1").unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v2"}"#).unwrap();
        let second = store.save_snapshot("v2").unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(read(&dir), r#"{"name":"v2"}"#);

        let pre = store.restore(&first.id).unwrap();
        assert_eq!(read(&dir), r#"{"name":"v1"}"#, "rollback must restore the earlier bytes");
        // The rollback itself created a restore point holding the v2 state.
        let points = store.list_points().unwrap();
        assert!(points.iter().any(|p| p.id == pre.id), "pre-rollback point must be listed");
        assert_eq!(points.len(), 3, "v1 + v2 + pre-rollback snapshot");
        // And the rollback is undoable: restore the pre-rollback point.
        store.restore(&pre.id).unwrap();
        assert_eq!(read(&dir), r#"{"name":"v2"}"#, "rolling back the rollback restores v2");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn restore_unknown_point_is_a_clean_error() {
        let (dir, store) = temp_project();
        store.save_snapshot("v1").unwrap();
        assert!(matches!(store.restore("deadbeef"), Err(VersionError::PointNotFound(_))));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_with_missing_project_file_is_a_clean_error() {
        let dir = std::env::temp_dir().join(format!("versioning-missing-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let store = VersionStore::open(&dir, "project.json");
        assert!(matches!(store.save_snapshot("x"), Err(VersionError::ProjectMissing(_))));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_fallback_round_trip_when_git_is_forced_off() {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("versioning-fallback-{n}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v1"}"#).unwrap();
        let store = VersionStore::open_copy_fallback(&dir, "project.json");
        assert_eq!(store.mode(), StoreMode::CopyFallback);
        let first = store.save_snapshot("v1").unwrap();
        assert!(dir.join(".versions").join(format!("{}.json", first.id)).exists());
        fs::write(dir.join("project.json"), r#"{"name":"v2"}"#).unwrap();
        let pre = store.save_snapshot("v2").unwrap();
        assert_ne!(first.id, pre.id);
        store.restore(&first.id).unwrap();
        assert_eq!(read(&dir), r#"{"name":"v1"}"#);
        let points = store.list_points().unwrap();
        assert!(points.len() >= 3, "v1 + v2 + pre-rollback, got {}", points.len());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn restore_point_serde_round_trip() {
        let p = RestorePoint { id: "abc".into(), timestamp: 1_700_000_000, message: "hi".into(), backend: StoreMode::Git };
        let json = serde_json::to_string(&p).unwrap();
        let back: RestorePoint = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }
}
