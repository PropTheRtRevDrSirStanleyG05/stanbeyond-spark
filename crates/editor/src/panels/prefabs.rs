//! Prefabs panel (Round 3, item 20).
//!
//! Prefabs — save any object as a reusable template; edit once,
//! every copy everywhere updates (see the `prefabs` crate). This
//! panel is the editor UI over a [`prefabs::PrefabStore`]:
//!
//! - prefab list (template name + how many instances resolve
//!   from it),
//! - "save object as prefab" (the selected scene object becomes
//!   a template),
//! - "edit once, updates everywhere": instances keep only their
//!   template id + overrides and resolve from the LIVE template
//!   on every read, so editing the template updates every
//!   instance; the panel shows the instance count and a
//!   "Re-resolve all instances" button that proves the link by
//!   resolving each one and reporting the count.
//!
//! ## Saving an object needs the live scene
//!
//! The selected object lives in the editor scene, which the panel
//! does not own. The "Save selected object as prefab" button
//! records a pending request; the shell drains it with the
//! selected object (one drain line, see below). Instantiating,
//! resolving and updating templates are self-contained and run
//! immediately.
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub prefabs_panel: crate::panels::prefabs::PrefabsPanelState,
//! // EditorState::new — init:
//! prefabs_panel: crate::panels::prefabs::PrefabsPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::prefabs::render_prefabs_panel(cx, &self.editor.prefabs_panel))
//! // crates/editor/src/shell.rs — render_right prologue, so
//! // "save object as prefab" runs on the selected scene object:
//! self.editor.prefabs_panel.drain_pending(
//!     self.editor.selected_object_id()
//!         .and_then(|id| self.editor.scene.objects.iter().find(|o| o.id == id))
//!         .cloned(),
//! );
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use engine_core::GameObject;
use prefabs::{PrefabError, PrefabStore, PrefabTemplate};
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

#[derive(Debug)]
struct Inner {
    store: PrefabStore,
    selected_template: Option<String>,
    selected_instance: Option<String>,
    /// Set by "Save selected object as prefab"; the shell drains
    /// it with the selected scene object.
    save_requested: bool,
    next_instance: u32,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            store: PrefabStore::new(),
            selected_template: None,
            selected_instance: None,
            save_requested: false,
            next_instance: 1,
            status: "No prefabs yet — save an object as a prefab to start.".into(),
        }
    }
}

/// The Prefabs panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`prefabs_panel`).
#[derive(Debug, Clone, Default)]
pub struct PrefabsPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl PrefabsPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The prefab store (for project save / load).
    pub fn store(&self) -> PrefabStore {
        self.inner.borrow().store.clone()
    }

    /// Replace the store (e.g. on project load).
    pub fn set_store(&self, store: PrefabStore) {
        let mut inner = self.inner.borrow_mut();
        inner.store = store;
        inner.selected_template = None;
        inner.selected_instance = None;
        inner.status = format!("{} prefab template(s) loaded.", inner.store.templates.len());
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Take a pending "save selected object as prefab" request.
    /// The shell drains it with the selected scene object — see
    /// [`PrefabsPanelState::drain_pending`].
    pub fn take_save_request(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        if inner.save_requested {
            inner.save_requested = false;
            true
        } else {
            false
        }
    }

    /// Execute a pending save-as-prefab with the selected scene
    /// object. The template id is `prefab-<n>`; the template keeps
    /// the object's name. Does nothing (and reports it) when no
    /// object is selected.
    pub fn drain_pending(&self, selected: Option<GameObject>) {
        if !self.take_save_request() {
            return;
        }
        let Some(object) = selected else {
            self.inner.borrow_mut().status =
                "Save as prefab needs a selected object in the viewport.".into();
            return;
        };
        let mut inner = self.inner.borrow_mut();
        let id = format!("prefab-{}", inner.store.templates.len() + 1);
        let name = object.name.clone();
        let template = PrefabTemplate::new(&id, &name, object);
        match inner.store.create_template(template) {
            Ok(_) => {
                inner.selected_template = Some(id.clone());
                inner.status = format!("Saved '{name}' as prefab '{id}'.");
            }
            Err(e) => inner.status = format!("Could not save prefab: {e}"),
        }
    }

    /// Instantiate the selected template (a new instance id is
    /// generated). Returns the resolved live object.
    pub fn instantiate_selected(&self) -> Result<GameObject, PrefabError> {
        let template_id = self
            .inner
            .borrow()
            .selected_template
            .clone()
            .ok_or_else(|| PrefabError::UnknownTemplate("(none selected)".into()))?;
        let mut inner = self.inner.borrow_mut();
        let instance_id = format!("inst-{}", inner.next_instance);
        inner.next_instance += 1;
        let name = format!("{} copy", inner.store.templates.get(&template_id).map(|t| t.name.clone()).unwrap_or_default());
        let object = inner.store.instantiate(&template_id, &instance_id, &name)?;
        inner.selected_instance = Some(instance_id.clone());
        inner.status = format!("Instantiated '{template_id}' as '{instance_id}'.");
        Ok(object)
    }

    /// Edit the selected template in place: the new template
    /// object replaces the old one, and every instance resolves
    /// from it on the next read — "edit once, updates
    /// everywhere". Returns `(instance_id, resolved_object)` for
    /// every updated instance.
    pub fn update_selected_template(
        &self,
        new_template: GameObject,
    ) -> Result<Vec<(String, GameObject)>, PrefabError> {
        let template_id = self
            .inner
            .borrow()
            .selected_template
            .clone()
            .ok_or_else(|| PrefabError::UnknownTemplate("(none selected)".into()))?;
        let mut inner = self.inner.borrow_mut();
        let updated = inner.store.update_template(&template_id, new_template)?;
        let count = updated.len();
        inner.status = format!(
            "Template '{template_id}' updated — {count} instance(s) now resolve from it."
        );
        Ok(updated)
    }

    /// Re-resolve every instance of the selected template from the
    /// live template and report the count — the proof that the
    /// "edit once, updates everywhere" link is live.
    pub fn reresolve_selected(&self) -> Result<usize, PrefabError> {
        let template_id = self
            .inner
            .borrow()
            .selected_template
            .clone()
            .ok_or_else(|| PrefabError::UnknownTemplate("(none selected)".into()))?;
        let instance_ids = self.inner.borrow().store.instances_of(&template_id);
        let mut count = 0;
        for id in &instance_ids {
            self.inner.borrow().store.resolve(id)?;
            count += 1;
        }
        self.inner.borrow_mut().status = format!(
            "Re-resolved {count} instance(s) of '{template_id}' from the live template."
        );
        Ok(count)
    }

    /// Clear every override on the selected instance (it then
    /// matches its template exactly again).
    pub fn clear_selected_instance_overrides(&self) -> Result<usize, PrefabError> {
        let instance_id = self
            .inner
            .borrow()
            .selected_instance
            .clone()
            .ok_or_else(|| PrefabError::UnknownInstance("(none selected)".into()))?;
        let keys: Vec<String> = self
            .inner
            .borrow()
            .store
            .overrides_of(&instance_id)?
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        let mut inner = self.inner.borrow_mut();
        let mut cleared = 0;
        for key in &keys {
            if inner.store.clear_override(&instance_id, key) {
                cleared += 1;
            }
        }
        inner.status = format!("Cleared {cleared} override(s) on '{instance_id}'.");
        Ok(cleared)
    }
}

impl Panel for PrefabsPanelState {
    fn title(&self) -> String {
        "Prefabs — edit once, updates everywhere".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Text(
                "Instances keep only a template id + overrides and resolve from the live template on every read.".into(),
            ),
        ];
        if inner.store.templates.is_empty() {
            rows.push(PanelRow::Text("No prefab templates yet.".into()));
        }
        let mut template_ids: Vec<String> = inner.store.templates.keys().cloned().collect();
        template_ids.sort();
        for id in template_ids {
            let template = &inner.store.templates[&id];
            let count = inner.store.instances_of(&id).len();
            rows.push(PanelRow::Select {
                id: format!("template:{id}"),
                label: format!("{} — {count} instance(s)", template.name),
                selected: inner.selected_template.as_deref() == Some(id.as_str()),
            });
            if inner.selected_template.as_deref() == Some(id.as_str()) {
                for instance_id in inner.store.instances_of(&id) {
                    let instance = &inner.store.instances[&instance_id];
                    rows.push(PanelRow::Select {
                        id: format!("instance:{instance_id}"),
                        label: format!(
                            "  ↳ {} ({} override(s))",
                            instance.name,
                            instance.overrides.len()
                        ),
                        selected: inner.selected_instance.as_deref()
                            == Some(instance_id.as_str()),
                    });
                }
            }
        }
        rows.push(PanelRow::Button {
            id: "save-as-prefab".into(),
            label: "Save selected object as prefab".into(),
        });
        rows.push(PanelRow::Button {
            id: "instantiate".into(),
            label: "Instantiate selected template".into(),
        });
        rows.push(PanelRow::Button {
            id: "reresolve".into(),
            label: "Re-resolve all instances from the live template".into(),
        });
        rows.push(PanelRow::Button {
            id: "clear-overrides".into(),
            label: "Clear overrides on selected instance".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(template_id) = id.strip_prefix("template:") {
                    let mut inner = self.inner.borrow_mut();
                    inner.selected_template = Some(template_id.to_string());
                    inner.selected_instance = None;
                } else if let Some(instance_id) = id.strip_prefix("instance:") {
                    self.inner.borrow_mut().selected_instance = Some(instance_id.to_string());
                }
            }
            PanelAction::Press(id) => match id.as_str() {
                "save-as-prefab" => {
                    self.inner.borrow_mut().save_requested = true;
                    self.inner.borrow_mut().status =
                        "Save as prefab requested — the shell saves the selected object.".into();
                }
                "instantiate" => {
                    if let Err(e) = self.instantiate_selected() {
                        self.inner.borrow_mut().status = format!("Could not instantiate: {e}");
                    }
                }
                "reresolve" => {
                    if let Err(e) = self.reresolve_selected() {
                        self.inner.borrow_mut().status = format!("Could not re-resolve: {e}");
                    }
                }
                "clear-overrides" => {
                    if let Err(e) = self.clear_selected_instance_overrides() {
                        self.inner.borrow_mut().status = format!("Could not clear overrides: {e}");
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

/// Render the Prefabs panel (GPUI desktop shell). See the module
/// docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_prefabs_panel(cx: &mut Context<EditorView>, panel: &PrefabsPanelState) -> Stateful<Div> {
    render_panel(cx, "prefabs", panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::GameObject;

    fn object(id: &str, name: &str) -> GameObject {
        GameObject::model_3d(id, name, "")
    }

    #[test]
    fn save_object_as_prefab_and_instantiate() {
        let panel = PrefabsPanelState::new();
        panel.apply(PanelAction::Press("save-as-prefab".into()));
        panel.drain_pending(Some(object("obj-1", "Crate")));
        assert_eq!(panel.store().templates.len(), 1);
        assert!(panel.status_line().contains("Saved 'Crate' as prefab"));
        let live = panel.instantiate_selected().expect("instantiate works");
        assert_eq!(live.name, "Crate copy");
        assert_eq!(panel.store().instances.len(), 1);
    }

    #[test]
    fn save_without_a_selected_object_is_a_clean_status() {
        let panel = PrefabsPanelState::new();
        panel.apply(PanelAction::Press("save-as-prefab".into()));
        panel.drain_pending(None);
        assert!(panel.status_line().contains("needs a selected object"));
        assert!(panel.store().templates.is_empty());
    }

    #[test]
    fn edit_once_updates_every_instance() {
        let panel = PrefabsPanelState::new();
        panel.apply(PanelAction::Press("save-as-prefab".into()));
        panel.drain_pending(Some(object("obj-1", "Crate")));
        panel.instantiate_selected().unwrap();
        panel.instantiate_selected().unwrap();
        assert_eq!(panel.store().instances.len(), 2);
        // Edit the template: move the object inside it. (The
        // template's name does NOT propagate — resolve() keeps
        // each instance's own id and name; the template's content
        // does.)
        let mut edited = object("obj-1", "Crate, painted red");
        edited.position = engine_core::Vec3 { x: 5.0, y: 0.0, z: 0.0 };
        let updated = panel.update_selected_template(edited).expect("update works");
        assert_eq!(updated.len(), 2, "both instances re-resolved");
        assert!(updated.iter().all(|(_, o)| o.position.x == 5.0));
        // Instances keep their own names ("<template> copy").
        assert!(updated.iter().all(|(_, o)| o.name == "Crate copy"));
        // And the proof button agrees.
        assert_eq!(panel.reresolve_selected().unwrap(), 2);
        assert!(panel.status_line().contains("2 instance(s)"));
    }

    #[test]
    fn overrides_can_be_cleared_back_to_the_template() {
        let panel = PrefabsPanelState::new();
        panel.apply(PanelAction::Press("save-as-prefab".into()));
        panel.drain_pending(Some(object("obj-1", "Crate")));
        let live = panel.instantiate_selected().unwrap();
        let instance_id = panel.inner.borrow().selected_instance.clone().unwrap();
        panel
            .inner
            .borrow_mut()
            .store
            .set_override(&instance_id, "position.x", serde_json::json!(5.0))
            .unwrap();
        assert_eq!(live.name, "Crate copy");
        let cleared = panel.clear_selected_instance_overrides().unwrap();
        assert_eq!(cleared, 1);
        assert!(panel
            .store()
            .overrides_of(&instance_id)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn prefab_rows_list_templates_and_instances() {
        let panel = PrefabsPanelState::new();
        panel.apply(PanelAction::Press("save-as-prefab".into()));
        panel.drain_pending(Some(object("obj-1", "Crate")));
        panel.instantiate_selected().unwrap();
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("Crate — 1 instance"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("Crate copy"))));
    }
}
