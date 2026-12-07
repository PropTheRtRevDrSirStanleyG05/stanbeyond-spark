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
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

const GIT_SNAPSHOT_PREFIX: &str = "STANBEYOND_VERSION_SNAPSHOT:";
const GIT_SCOPED_SNAPSHOT_PREFIX: &str = "STANBEYOND_VERSION_SNAPSHOT_FILE:";

fn scoped_snapshot_prefix(project_file: &str) -> String {
    let scope = project_file
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{GIT_SCOPED_SNAPSHOT_PREFIX}{scope}: ")
}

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
    #[error("invalid project file name '{0}' (expected one file name inside the project directory)")]
    InvalidProjectFile(String),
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
    pub fn open_copy_fallback(
        project_dir: impl Into<PathBuf>,
        project_file: impl Into<String>,
    ) -> Self {
        Self::open_inner(project_dir.into(), project_file.into(), true)
    }

    fn open_inner(project_dir: PathBuf, project_file: String, force_fallback: bool) -> Self {
        let mut store = Self {
            project_dir,
            project_file,
            mode: StoreMode::CopyFallback,
        };
        if !force_fallback
            && project_file_is_valid(&store.project_file)
            && git_available()
            && store.ensure_repo().is_ok()
        {
            store.mode = StoreMode::Git;
        }
        store
    }

    pub fn mode(&self) -> StoreMode {
        self.mode
    }

    /// Path to the configured project file. An invalid configured name
    /// never produces a path outside the project directory; persistence
    /// operations return [`VersionError::InvalidProjectFile`] instead.
    pub fn project_path(&self) -> PathBuf {
        if project_file_is_valid(&self.project_file) {
            self.project_dir.join(&self.project_file)
        } else {
            self.project_dir.clone()
        }
    }
    fn versions_dir(&self) -> PathBuf {
        self.project_dir.join(".versions")
    }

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
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.project_dir)
            .output()?;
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
        validate_project_file(&self.project_file)?;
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
            let commit_message = format!("{}{message}", scoped_snapshot_prefix(&self.project_file));
            self.git(&[
                "commit",
                "-q",
                "--allow-empty",
                "--only",
                "-m",
                &commit_message,
                "--",
                &self.project_file,
            ])?;
            let head = self.git(&["rev-parse", "HEAD"])?;
            Ok(RestorePoint {
                id: head,
                timestamp,
                message: message.to_string(),
                backend: StoreMode::Git,
            })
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
        Ok(RestorePoint {
            id,
            timestamp: secs,
            message: message.to_string(),
            backend: StoreMode::CopyFallback,
        })
    }

    /// List restore points, newest first. Each entry carries its time
    /// + message for the editor's one-click list.
    pub fn list_points(&self) -> Result<Vec<RestorePoint>, VersionError> {
        validate_project_file(&self.project_file)?;
        match self.mode {
            StoreMode::Git => {
                let mut points = self.list_git().unwrap_or_default();
                points.extend(self.list_copy()?);
                // `list_git` merges two separate git-log queries. When commits
                // share a second-resolution timestamp, preserve the repository
                // log's order rather than the arbitrary order of that merge.
                let git_order = self
                    .git(&["log", "--format=%H"])
                    .unwrap_or_default()
                    .lines()
                    .enumerate()
                    .map(|(index, id)| (id.to_string(), index))
                    .collect::<HashMap<_, _>>();
                points.sort_by(|a, b| {
                    b.timestamp.cmp(&a.timestamp).then_with(|| {
                        match (git_order.get(&a.id), git_order.get(&b.id)) {
                            (Some(a_order), Some(b_order)) => a_order.cmp(b_order),
                            _ => b.id.cmp(&a.id),
                        }
                    })
                });
                Ok(points)
            }
            StoreMode::CopyFallback => self.list_copy(),
        }
    }

    fn list_git(&self) -> Result<Vec<RestorePoint>, VersionError> {
        // Include commits that changed the configured project file, plus
        // explicitly tagged version-store snapshots (which may be empty
        // commits when the file did not change).
        let changed_file = self.git(&["log", "--format=%H %ct %s", "--", &self.project_file])?;
        let saved_snapshots = self.git(&[
            "log",
            "--format=%H %ct %s",
            "--grep=^STANBEYOND_VERSION_SNAPSHOT",
        ])?;
        let changed_file_ids = changed_file
            .lines()
            .filter_map(|line| line.split_whitespace().next().map(str::to_string))
            .collect::<HashSet<_>>();
        let scoped_prefix = scoped_snapshot_prefix(&self.project_file);
        let mut points = Vec::new();
        let mut seen = HashSet::new();
        for line in changed_file.lines().chain(saved_snapshots.lines()) {
            let mut parts = line.splitn(3, ' ');
            let (Some(id), Some(ts), Some(msg)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if !seen.insert(id.to_string()) {
                continue;
            }
            let msg = if let Some(message) = msg.strip_prefix(&scoped_prefix) {
                message
            } else if msg.starts_with(GIT_SCOPED_SNAPSHOT_PREFIX) {
                // New snapshot commits identify the project file they belong to.
                // Never expose another file's empty snapshot in this store.
                continue;
            } else if let Some(message) = msg.strip_prefix(GIT_SNAPSHOT_PREFIX) {
                // Legacy snapshot commits did not carry a file identity. They are
                // safe to include only when Git confirms this file changed in them.
                if !changed_file_ids.contains(id) {
                    continue;
                }
                message.trim_start()
            } else {
                msg
            };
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
                        points.push(RestorePoint {
                            id: stem.to_string(),
                            timestamp: ts,
                            message,
                            backend: StoreMode::CopyFallback,
                        });
                    }
                }
            }
        }
        sort_copy_points(&mut points);
        Ok(points)
    }

    /// Restore a point with one call. The current state is first saved
    /// as a fresh restore point ("pre-rollback snapshot ..."), so the
    /// rollback itself is undoable. Returns the pre-rollback point.
    pub fn restore(&self, id: &str) -> Result<RestorePoint, VersionError> {
        validate_project_file(&self.project_file)?;
        // Confirm the point exists before touching anything.
        let point = self
            .list_points()?
            .into_iter()
            .find(|point| point.id == id)
            .ok_or_else(|| VersionError::PointNotFound(id.to_string()))?;
        let pre = self.save_snapshot(format!("Pre-rollback snapshot (restoring {id})"))?;
        match point.backend {
            StoreMode::Git => {
                self.git(&["checkout", id, "--", &self.project_file])?;
            }
            StoreMode::CopyFallback => {
                let src = self.versions_dir().join(format!("{id}.json"));
                copy_file_atomically(&src, &self.project_path())?;
            }
        }
        Ok(pre)
    }
}

fn project_file_is_valid(project_file: &str) -> bool {
    let path = Path::new(project_file);
    !project_file.is_empty()
        && !project_file.contains('/')
        && !project_file.contains('\\')
        && path.components().count() == 1
        && matches!(path.components().next(), Some(Component::Normal(_)))
}

fn validate_project_file(project_file: &str) -> Result<(), VersionError> {
    if project_file_is_valid(project_file) {
        Ok(())
    } else {
        Err(VersionError::InvalidProjectFile(
            project_file.to_string(),
        ))
    }
}

fn copy_file_atomically(src: &Path, destination: &Path) -> std::io::Result<()> {
    copy_file_atomically_with(src, destination, |from, to| fs::copy(from, to))
}

fn copy_file_atomically_with<F>(src: &Path, destination: &Path, copy: F) -> std::io::Result<()>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<u64>,
{
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = destination.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "restore destination has no file name",
        )
    })?;
    let mut temporary_path: Option<PathBuf> = None;
    for attempt in 0..100 {
        let candidate = parent.join(format!(
            ".{}.restore-{}-{attempt}.tmp",
            file_name.to_string_lossy(),
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                drop(file);
                temporary_path = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let temporary_path = temporary_path.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not create a unique restore temporary file",
        )
    })?;

    if let Err(error) = copy(src, &temporary_path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary_path, destination) {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    Ok(())
}

fn sort_copy_points(points: &mut [RestorePoint]) {
    let nanos = |id: &str| {
        id.rsplit_once('-')
            .and_then(|(_, nanos)| nanos.parse::<u32>().ok())
            .unwrap_or(0)
    };
    points.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| nanos(&b.id).cmp(&nanos(&a.id)))
            .then_with(|| b.id.cmp(&a.id))
    });
}

pub fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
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
        assert_eq!(
            store.mode(),
            StoreMode::Git,
            "git is present in this VM, so git mode is expected"
        );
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
        assert_eq!(
            read(&dir),
            r#"{"name":"v1"}"#,
            "rollback must restore the earlier bytes"
        );
        // The rollback itself created a restore point holding the v2 state.
        let points = store.list_points().unwrap();
        assert!(
            points.iter().any(|p| p.id == pre.id),
            "pre-rollback point must be listed"
        );
        assert_eq!(points.len(), 3, "v1 + v2 + pre-rollback snapshot");
        // And the rollback is undoable: restore the pre-rollback point.
        store.restore(&pre.id).unwrap();
        assert_eq!(
            read(&dir),
            r#"{"name":"v2"}"#,
            "rolling back the rollback restores v2"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn restore_unknown_point_is_a_clean_error() {
        let (dir, store) = temp_project();
        store.save_snapshot("v1").unwrap();
        assert!(matches!(
            store.restore("deadbeef"),
            Err(VersionError::PointNotFound(_))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_with_missing_project_file_is_a_clean_error() {
        let dir = std::env::temp_dir().join(format!("versioning-missing-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let store = VersionStore::open(&dir, "project.json");
        assert!(matches!(
            store.save_snapshot("x"),
            Err(VersionError::ProjectMissing(_))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_fallback_rejects_project_paths_outside_the_project_root() {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "versioning-path-escape-{n}-{}",
            std::process::id()
        ));
        let project_dir = root.join("project");
        let outside = root.join("outside.json");
        fs::create_dir_all(&project_dir).unwrap();
        fs::write(&outside, b"must remain outside the project").unwrap();

        let traversal = VersionStore::open_copy_fallback(&project_dir, "../outside.json");
        let traversal_result = traversal.save_snapshot("must be rejected");
        let absolute = VersionStore::open_copy_fallback(
            &project_dir,
            outside.to_string_lossy().into_owned(),
        );
        let absolute_result = absolute.save_snapshot("must also be rejected");
        let outside_contents = fs::read(&outside).unwrap();
        let _ = fs::remove_dir_all(root);

        assert!(traversal_result.is_err(), "parent traversal must be rejected");
        assert!(absolute_result.is_err(), "absolute paths must be rejected");
        assert_eq!(outside_contents, b"must remain outside the project");
    }

    #[test]
    fn copy_fallback_round_trip_when_git_is_forced_off() {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("versioning-fallback-{n}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v1"}"#).unwrap();
        let store = VersionStore::open_copy_fallback(&dir, "project.json");
        assert_eq!(store.mode(), StoreMode::CopyFallback);
        let first = store.save_snapshot("v1").unwrap();
        assert!(dir
            .join(".versions")
            .join(format!("{}.json", first.id))
            .exists());
        fs::write(dir.join("project.json"), r#"{"name":"v2"}"#).unwrap();
        let pre = store.save_snapshot("v2").unwrap();
        assert_ne!(first.id, pre.id);
        store.restore(&first.id).unwrap();
        assert_eq!(read(&dir), r#"{"name":"v1"}"#);
        let points = store.list_points().unwrap();
        assert!(
            points.len() >= 3,
            "v1 + v2 + pre-rollback, got {}",
            points.len()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_fallback_restore_failure_preserves_live_project() {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "versioning-restore-failure-{n}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("snapshot.json");
        let project = dir.join("project.json");
        fs::write(&source, b"old snapshot contents").unwrap();
        fs::write(&project, b"current project contents").unwrap();

        let error = copy_file_atomically_with(&source, &project, |_, temporary| {
            fs::write(temporary, b"partial snapshot")?;
            Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "injected copy failure",
            ))
        })
        .unwrap_err();

        assert_eq!(error.to_string(), "injected copy failure");
        assert_eq!(fs::read(&project).unwrap(), b"current project contents");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            2,
            "temporary file cleaned up"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_fallback_same_second_points_are_sorted_by_nanoseconds() {
        let older = "1900000000-100000000";
        let newer = "1900000000-900000000";
        // Supply the older point first to deterministically catch a seconds-only sort.
        let mut points = vec![older, newer]
            .into_iter()
            .map(|id| RestorePoint {
                id: id.to_string(),
                timestamp: 1_900_000_000,
                message: String::new(),
                backend: StoreMode::CopyFallback,
            })
            .collect::<Vec<_>>();
        sort_copy_points(&mut points);
        assert_eq!(points[0].id, newer);
        assert_eq!(points[1].id, older);
    }

    #[test]
    fn git_failure_fallback_snapshot_is_listed_and_restorable() {
        let (dir, store) = temp_project();
        store.save_snapshot("v1").unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v2"}"#).unwrap();

        // A stale index lock makes `git add` fail deterministically,
        // forcing this save into the copy fallback while Git stays usable.
        let lock = dir.join(".git/index.lock");
        fs::write(&lock, b"test lock").unwrap();
        let fallback = store.save_snapshot("v2 fallback").unwrap();
        fs::remove_file(lock).unwrap();
        assert_eq!(fallback.backend, StoreMode::CopyFallback);

        let listed = store.list_points().unwrap();
        assert!(listed
            .iter()
            .any(|p| p.id == fallback.id && p.backend == StoreMode::CopyFallback));
        fs::write(dir.join("project.json"), r#"{"name":"v3"}"#).unwrap();
        store.restore(&fallback.id).unwrap();
        assert_eq!(read(&dir), r#"{"name":"v2"}"#);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn git_restore_points_only_include_commits_that_touched_the_project_file() {
        let (dir, store) = temp_project();
        fs::write(dir.join("README.md"), "unrelated history").unwrap();
        store.git(&["add", "README.md"]).unwrap();
        store
            .git(&["commit", "-q", "-m", "unrelated commit"])
            .unwrap();
        let unrelated = store.git(&["rev-parse", "HEAD"]).unwrap();

        let project_point = store.save_snapshot("project version").unwrap();
        let points = store.list_points().unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].id, project_point.id);
        assert!(matches!(
            store.restore(&unrelated),
            Err(VersionError::PointNotFound(_))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn git_restore_points_do_not_leak_between_project_files() {
        let (dir, _initial_store) = temp_project();
        fs::write(dir.join("a.json"), r#"{"name":"a"}"#).unwrap();
        fs::write(dir.join("b.json"), r#"{"name":"b"}"#).unwrap();
        let a_store = VersionStore::open(&dir, "a.json");
        let b_store = VersionStore::open(&dir, "b.json");

        let a_point = a_store.save_snapshot("a snapshot").unwrap();
        let b_point = b_store.save_snapshot("b snapshot").unwrap();

        let a_points = a_store.list_points().unwrap();
        assert_eq!(a_points.len(), 1);
        assert_eq!(a_points[0].id, a_point.id);
        assert!(matches!(
            a_store.restore(&b_point.id),
            Err(VersionError::PointNotFound(_))
        ));

        let b_points = b_store.list_points().unwrap();
        assert_eq!(b_points.len(), 1);
        assert_eq!(b_points[0].id, b_point.id);
        assert!(matches!(
            b_store.restore(&a_point.id),
            Err(VersionError::PointNotFound(_))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn git_snapshot_does_not_commit_unrelated_staged_changes() {
        let (dir, store) = temp_project();
        fs::write(dir.join("unrelated.txt"), "must remain staged").unwrap();
        store.git(&["add", "unrelated.txt"]).unwrap();

        store.save_snapshot("project only").unwrap();

        let committed = store.git(&["ls-tree", "--name-only", "HEAD"]).unwrap();
        assert!(committed.lines().any(|path| path == "project.json"));
        assert!(!committed.lines().any(|path| path == "unrelated.txt"));
        let staged = store.git(&["diff", "--cached", "--name-only"]).unwrap();
        assert!(staged.lines().any(|path| path == "unrelated.txt"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn git_points_with_same_second_are_listed_newest_first() {
        let (dir, store) = temp_project();
        let fixed_date = "@1900000000 +0000";
        for (key, value, message) in [
            ("one", "1", "first"),
            ("two", "2", "second"),
            ("two", "2", "third empty snapshot"),
        ] {
            fs::write(
                dir.join("project.json"),
                format!(r#"{{"{key}":"{value}"}}"#),
            )
            .unwrap();
            // Pin commit time so timestamp sorting cannot distinguish these.
            std::env::set_var("GIT_AUTHOR_DATE", fixed_date);
            std::env::set_var("GIT_COMMITTER_DATE", fixed_date);
            store.save_snapshot(message).unwrap();
        }
        std::env::remove_var("GIT_AUTHOR_DATE");
        std::env::remove_var("GIT_COMMITTER_DATE");

        let points = store.list_points().unwrap();
        assert_eq!(points.len(), 3);
        assert_eq!(points[0].message, "third empty snapshot");
        assert_eq!(points[1].message, "second");
        assert_eq!(points[2].message, "first");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn restore_point_serde_round_trip() {
        let p = RestorePoint {
            id: "abc".into(),
            timestamp: 1_700_000_000,
            message: "hi".into(),
            backend: StoreMode::Git,
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: RestorePoint = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }
}
