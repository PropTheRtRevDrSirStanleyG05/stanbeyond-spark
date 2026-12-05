//! Versioning panel (Round 2, item 14).
//!
//! Invisible versioning: every project save is a restore point,
//! one-click roll back, git-backed underneath (see the
//! `versioning` crate). This panel is the editor UI over a
//! [`versioning::VersionStore`]: the restore-point list + a
//! one-click rollback button. It READS the store; the
//! save-snapshot-on-save wiring (calling
//! [`versioning::VersionStore::save_snapshot`] from the shell's
//! save path) is integration work — the panel also offers a manual
//! "Save snapshot now" button over the same call, so the seam is
//! exercised before integration lands.
//!
//! Rollback is itself undoable: `VersionStore::restore` first
//! saves the current state as a fresh "pre-rollback snapshot"
//! point, so a rollback can itself be rolled back — the panel
//! reports that point's id in its status line after every
//! rollback.
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub versioning_panel: crate::panels::versioning::VersioningPanelState,
//! // EditorState::new — init (no project attached yet; the app
//! // attaches the store when a project opens):
//! versioning_panel: crate::panels::versioning::VersioningPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel (the coordinator's panel picker decides which panels
//! // show at once; this is the call for this panel):
//! .child(crate::panels::versioning::render_versioning_panel(cx, &self.editor.versioning_panel))
//! ```
//!
//! The app attaches the store when a project opens:
//! `editor.versioning_panel.attach(VersionStore::open(dir, file))`.
//! Until then the panel shows "No project open".

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use std::cell::RefCell;
use std::rc::Rc;
use versioning::{RestorePoint, StoreMode, VersionStore};

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

/// Manual `Debug`: `VersionStore` does not derive it (it holds
/// paths, not data worth printing); the panel's debug view is the
/// mode, the cached points and the status.
impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("mode", &self.store.as_ref().map(|s| s.mode()))
            .field("points", &self.points.len())
            .field("selected", &self.selected)
            .field("status", &self.status)
            .finish()
    }
}

struct Inner {
    /// `None` until the app attaches the project store.
    store: Option<VersionStore>,
    /// Cached `list_points()` output, newest first.
    points: Vec<RestorePoint>,
    /// Id of the selected restore point, if any.
    selected: Option<String>,
    /// Last action / error, shown as a text row.
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            store: None,
            points: Vec::new(),
            selected: None,
            status: "No project open — attach a version store when a project opens.".into(),
        }
    }
}

/// The Versioning panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`versioning_panel`).
#[derive(Debug, Clone, Default)]
pub struct VersioningPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl VersioningPanelState {
    /// No store attached yet (the app attaches one per project).
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach (or replace) the store for the open project and
    /// refresh the list.
    pub fn attach(&self, store: VersionStore) {
        let mut inner = self.inner.borrow_mut();
        inner.store = Some(store);
        inner.selected = None;
        drop(inner);
        self.refresh();
    }

    /// Re-read the restore-point list from the store. A list error
    /// is reported in the status line; the old list is kept.
    pub fn refresh(&self) {
        let mut inner = self.inner.borrow_mut();
        let Some(store) = inner.store.as_ref() else {
            inner.status = "No project open — attach a version store when a project opens.".into();
            return;
        };
        match store.list_points() {
            Ok(points) => {
                inner.points = points;
                if let Some(selected) = &inner.selected {
                    if !inner.points.iter().any(|p| &p.id == selected) {
                        inner.selected = None;
                    }
                }
                inner.status = format!("{} restore point(s).", inner.points.len());
            }
            Err(e) => inner.status = format!("Could not list restore points: {e}"),
        }
    }

    /// The cached restore points, newest first.
    pub fn points(&self) -> Vec<RestorePoint> {
        self.inner.borrow().points.clone()
    }

    /// Id of the selected restore point, if any.
    pub fn selected(&self) -> Option<String> {
        self.inner.borrow().selected.clone()
    }

    /// Which backend the attached store uses, if any.
    pub fn mode(&self) -> Option<StoreMode> {
        self.inner.borrow().store.as_ref().map(|s| s.mode())
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Select a restore point by id (no-op for unknown ids).
    pub fn select(&self, id: &str) {
        let mut inner = self.inner.borrow_mut();
        if inner.points.iter().any(|p| p.id == id) {
            inner.selected = Some(id.to_string());
        }
    }

    /// Save the current project file as a new restore point
    /// (the same call the shell's save path will make on every
    /// save). Refreshes the list on success.
    pub fn save_snapshot_now(&self) -> Result<String, String> {
        let point = {
            let inner = self.inner.borrow();
            let store = inner
                .store
                .as_ref()
                .ok_or_else(|| "No project open.".to_string())?;
            store
                .save_snapshot("Manual snapshot from the Versioning panel")
                .map_err(|e| e.to_string())?
        };
        self.refresh();
        self.inner.borrow_mut().selected = Some(point.id.clone());
        Ok(point.id)
    }

    /// Roll back to the selected restore point. The store first
    /// saves the current state as a pre-rollback point, so the
    /// rollback is itself undoable; the returned id is that
    /// pre-rollback point. The panel re-reads the list (the new
    /// pre-rollback point appears at the top) and selects it, so
    /// one more click undoes the rollback.
    pub fn rollback_selected(&self) -> Result<String, String> {
        let selected = self
            .inner
            .borrow()
            .selected
            .clone()
            .ok_or_else(|| "Select a restore point first.".to_string())?;
        let pre = {
            let inner = self.inner.borrow();
            let store = inner
                .store
                .as_ref()
                .ok_or_else(|| "No project open.".to_string())?;
            store.restore(&selected).map_err(|e| e.to_string())?
        };
        self.refresh();
        let mut inner = self.inner.borrow_mut();
        inner.selected = Some(pre.id.clone());
        inner.status = format!(
            "Rolled back to {selected}. Undo: roll back to pre-rollback point {} instead.",
            short_id(&pre.id)
        );
        Ok(pre.id)
    }

    fn backend_label(inner: &Inner) -> String {
        match inner.store.as_ref().map(|s| s.mode()) {
            None => "Backend: none (no project open)".to_string(),
            Some(StoreMode::Git) => "Backend: git (real commits in the project folder)".into(),
            Some(StoreMode::CopyFallback) => {
                "Backend: copy fallback (timestamped copies in .versions/ — git unavailable)".into()
            }
        }
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn point_label(point: &RestorePoint) -> String {
    let backend = match point.backend {
        StoreMode::Git => "git",
        StoreMode::CopyFallback => "copy",
    };
    format!(
        "#{} · {} · {} [{}]",
        short_id(&point.id),
        point.timestamp,
        point.message,
        backend
    )
}

impl Panel for VersioningPanelState {
    fn title(&self) -> String {
        "Versioning — restore points".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(Self::backend_label(&inner)),
            PanelRow::Text(inner.status.clone()),
        ];
        if inner.store.is_none() {
            return rows;
        }
        if inner.points.is_empty() {
            rows.push(PanelRow::Text(
                "No restore points yet — save the project once to create the first one.".into(),
            ));
        }
        for point in &inner.points {
            rows.push(PanelRow::Select {
                id: format!("point:{}", point.id),
                label: point_label(point),
                selected: inner.selected.as_deref() == Some(point.id.as_str()),
            });
        }
        rows.push(PanelRow::Button {
            id: "rollback".into(),
            label: "Roll back to selected restore point".into(),
        });
        rows.push(PanelRow::Button {
            id: "snapshot".into(),
            label: "Save snapshot now".into(),
        });
        rows.push(PanelRow::Button {
            id: "refresh".into(),
            label: "Refresh list".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(point_id) = id.strip_prefix("point:") {
                    self.select(point_id);
                }
            }
            PanelAction::Press(id) => match id.as_str() {
                "rollback" => {
                    if let Err(e) = self.rollback_selected() {
                        self.inner.borrow_mut().status = e;
                    }
                }
                "snapshot" => match self.save_snapshot_now() {
                    Ok(point_id) => {
                        self.inner.borrow_mut().status =
                            format!("Snapshot saved ({}).", short_id(&point_id));
                    }
                    Err(e) => self.inner.borrow_mut().status = e,
                },
                "refresh" => self.refresh(),
                _ => {}
            },
            _ => {}
        }
    }
}

/// Render the Versioning panel (GPUI desktop shell). See the
/// module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_versioning_panel(
    cx: &mut Context<EditorView>,
    panel: &VersioningPanelState,
) -> Stateful<Div> {
    render_panel(cx, "versioning", panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_store() -> (std::path::PathBuf, VersionStore) {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("versioning-panel-{n}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v1"}"#).unwrap();
        // Copy fallback: deterministic, no git dependence in tests.
        let store = VersionStore::open_copy_fallback(&dir, "project.json");
        (dir, store)
    }

    #[test]
    fn panel_without_a_store_says_so() {
        let panel = VersioningPanelState::new();
        let rows = panel.rows();
        assert!(rows
            .iter()
            .any(|r| matches!(r, PanelRow::Text(t) if t.contains("No project open"))));
        assert!(panel.rollback_selected().is_err());
    }

    #[test]
    fn restore_points_list_and_select() {
        let (dir, store) = temp_store();
        store.save_snapshot("v1").unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v2"}"#).unwrap();
        store.save_snapshot("v2").unwrap();
        let panel = VersioningPanelState::new();
        panel.attach(store);
        assert_eq!(panel.points().len(), 2);
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("v1"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("v2"))));
        let newest = panel.points()[0].id.clone();
        panel.apply(PanelAction::Select(format!("point:{newest}")));
        assert_eq!(panel.selected().as_deref(), Some(newest.as_str()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn one_click_rollback_restores_and_is_undoable() {
        let (dir, store) = temp_store();
        let first = store.save_snapshot("v1").unwrap();
        fs::write(dir.join("project.json"), r#"{"name":"v2"}"#).unwrap();
        store.save_snapshot("v2").unwrap();
        let panel = VersioningPanelState::new();
        panel.attach(store);
        panel.select(&first.id);
        let pre = panel.rollback_selected().expect("rollback works");
        assert_eq!(
            fs::read_to_string(dir.join("project.json")).unwrap(),
            r#"{"name":"v1"}"#,
            "rollback restores the earlier bytes"
        );
        assert!(
            panel.points().iter().any(|p| p.id == pre),
            "pre-rollback point is listed, so the rollback is undoable"
        );
        // Undo the rollback via the panel's own selection.
        panel.rollback_selected().expect("rollback of the rollback works");
        assert_eq!(
            fs::read_to_string(dir.join("project.json")).unwrap(),
            r#"{"name":"v2"}"#,
            "rolling back the rollback restores v2"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rollback_without_a_selection_is_a_clean_status() {
        let (dir, store) = temp_store();
        store.save_snapshot("v1").unwrap();
        let panel = VersioningPanelState::new();
        panel.attach(store);
        panel.apply(PanelAction::Press("rollback".into()));
        assert!(panel.status_line().contains("Select a restore point first"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn manual_snapshot_button_adds_a_point() {
        let (dir, store) = temp_store();
        let panel = VersioningPanelState::new();
        panel.attach(store);
        panel.apply(PanelAction::Press("snapshot".into()));
        assert_eq!(panel.points().len(), 1);
        assert!(panel.status_line().contains("Snapshot saved"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_fallback_backend_is_labelled_honestly() {
        let (dir, store) = temp_store();
        let panel = VersioningPanelState::new();
        panel.attach(store);
        assert_eq!(panel.mode(), Some(StoreMode::CopyFallback));
        assert!(panel
            .rows()
            .iter()
            .any(|r| matches!(r, PanelRow::Text(t) if t.contains("copy fallback"))));
        let _ = fs::remove_dir_all(dir);
    }
}
