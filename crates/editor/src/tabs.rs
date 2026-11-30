//! Three top-level editor tabs (Stanley 2026-11-27, binding):
//!
//! 1. **2D game building viewport** — the 2D scene viewport.
//! 2. **3D game building viewport** — the 3D scene viewport.
//! 3. **3D Modeling tab** — the GLB tab: dataset 1 library search
//!    + dataset 2 RAG code-gen, with its own isolated system prompt
//!    + RAG index (never touches the main chat assistant unless the
//!    user is in this tab).
//!
//! The three tabs are SEPARATE: the 2D and 3D viewports share the
//! same ECS / event system and project format underneath (one
//! [`EditorState::scene`](crate::EditorState::scene)), but each
//! viewport tab keeps its own viewport state (2D pan/zoom, 3D orbit
//! camera) and its own selected object, and the Modeling tab keeps
//! its own search / RAG / generation state. Switching tabs never
//! clobbers another tab's state — [`EditorTabs::switch_to`] only
//! changes which tab is active.
//!
//! This module is framework-free (no GPUI, no wgpu): the GPUI
//! desktop shell and the Android wgpu UI both render this state.
//! The live GLB search / RAG / export execution lives in
//! [`crate::modeling`] (feature `gpui`), which fills the plain
//! data structs here from the real `glb-tab` crate — this module
//! never depends on `glb-tab` itself, so tab switching and tab
//! state stay unit-testable without it.

use serde::{Deserialize, Serialize};

/// One of the three top-level editor tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EditorTab {
    /// 2D game building viewport.
    #[default]
    Viewport2d,
    /// 3D game building viewport.
    Viewport3d,
    /// 3D Modeling tab (GLB library search + RAG code-gen).
    Modeling,
}

impl EditorTab {
    /// All three tabs, in bar order.
    pub const ALL: [EditorTab; 3] = [
        EditorTab::Viewport2d,
        EditorTab::Viewport3d,
        EditorTab::Modeling,
    ];

    /// Tab bar label.
    pub fn label(self) -> &'static str {
        match self {
            EditorTab::Viewport2d => "2D Viewport",
            EditorTab::Viewport3d => "3D Viewport",
            EditorTab::Modeling => "3D Modeling",
        }
    }
}

/// Viewport state for the 2D game building tab: pan + zoom + grid.
/// The scene itself is shared; only the view into it is per-tab.
#[derive(Debug, Clone, PartialEq)]
pub struct Viewport2dState {
    /// Pan offset in world units.
    pub pan_x: f32,
    pub pan_y: f32,
    /// Zoom factor (1.0 = 100%).
    pub zoom: f32,
    /// Grid overlay checkbox.
    pub show_grid: bool,
    /// Object selected in THIS tab (None = nothing selected here).
    pub selected_object: Option<String>,
}

impl Default for Viewport2dState {
    fn default() -> Self {
        Self {
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
            show_grid: true,
            selected_object: None,
        }
    }
}

impl Viewport2dState {
    /// Pan by a world-unit delta.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan_x += dx;
        self.pan_y += dy;
    }

    /// Zoom in one step (x1.25, capped at 8x).
    pub fn zoom_in(&mut self) {
        self.zoom = (self.zoom * 1.25).min(8.0);
    }

    /// Zoom out one step (/1.25, floored at 0.125x).
    pub fn zoom_out(&mut self) {
        self.zoom = (self.zoom / 1.25).max(0.125);
    }

    /// Back to the default view.
    pub fn reset_view(&mut self) {
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.zoom = 1.0;
    }
}

/// Viewport state for the 3D game building tab: orbit camera.
#[derive(Debug, Clone, PartialEq)]
pub struct Viewport3dState {
    /// Orbit yaw in degrees.
    pub yaw_deg: f32,
    /// Orbit pitch in degrees (-89..=89).
    pub pitch_deg: f32,
    /// Camera distance from the orbit target.
    pub distance: f32,
    /// Grid overlay checkbox.
    pub show_grid: bool,
    /// Object selected in THIS tab.
    pub selected_object: Option<String>,
}

impl Default for Viewport3dState {
    fn default() -> Self {
        Self {
            yaw_deg: 45.0,
            pitch_deg: 30.0,
            distance: 10.0,
            show_grid: true,
            selected_object: None,
        }
    }
}

impl Viewport3dState {
    /// Orbit the camera by a delta (degrees).
    pub fn orbit_by(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw_deg = (self.yaw_deg + dyaw).rem_euclid(360.0);
        self.pitch_deg = (self.pitch_deg + dpitch).clamp(-89.0, 89.0);
    }

    /// Dolly in/out (distance x0.8 / x1.25, clamped 1..=100).
    pub fn dolly_in(&mut self) {
        self.distance = (self.distance * 0.8).max(1.0);
    }

    pub fn dolly_out(&mut self) {
        self.distance = (self.distance * 1.25).min(100.0);
    }

    /// Back to the default orbit.
    pub fn reset_view(&mut self) {
        *self = Self::default();
    }
}

/// One library-search hit in the 3D Modeling tab (plain data —
///
/// filled in by [`crate::modeling::search`] from the real
/// `glb-tab` index; this struct never holds the index itself).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlbSearchHit {
    pub id: String,
    pub title: String,
    pub domain: String,
    pub score: i64,
    /// Signed download URL (expires — re-resolve before use).
    pub glb_url: Option<String>,
}

/// One retrieved RAG example in the 3D Modeling tab (plain data —
/// a summary, not the full example: the code excerpt is capped so
/// tab state stays small; the full code lives in the generation
/// prompt, never in the main chat).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagExampleSummary {
    pub id: String,
    pub source: String,
    pub title: String,
    pub domain: String,
    pub prompt: String,
    /// First 500 chars of the example's Three.js code.
    pub code_excerpt: String,
    pub score: i64,
}

/// GLB validation outcome for generated code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GlbValidation {
    /// Bytes passed `validate_glb_bytes`.
    Valid { version: u32, total_length: usize },
    /// Validation failed (or export never ran): human reason.
    Invalid(String),
}

/// State of the 3D Modeling tab (GLB tab). Isolated by design:
/// nothing here is copied into the main chat assistant — the tab
/// has its own system prompt + RAG index (see
/// [`crate::modeling::modeling_system_prompt`]), and the main chat
/// never sees `retrieved`, `generated_code` or `results` unless
/// the user is in this tab and explicitly sends them there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelingTabState {
    /// Library search query.
    pub query: String,
    /// Domain filter (None = all domains).
    pub domain_filter: Option<String>,
    /// Last search results, best first (empty until a search runs).
    pub results: Vec<GlbSearchHit>,
    /// Asset id picked from the results (None = none picked).
    pub selected_asset: Option<String>,
    /// True once the real `glb-tab` index loaded; false when the
    /// tab has no search backend (search reports it instead of
    /// pretending to have results).
    pub search_available: bool,
    /// Last search/generation error, if any (shown, not swallowed).
    pub error: Option<String>,
    /// RAG code-gen prompt.
    pub rag_prompt: String,
    /// Retrieved examples for the current RAG prompt (2-3).
    pub retrieved: Vec<RagExampleSummary>,
    /// Three.js code the BYOK LLM generated (None until generated).
    pub generated_code: Option<String>,
    /// Validation outcome for the generated/exported GLB.
    pub validation: Option<GlbValidation>,
    /// Path of the exported GLB file (None until exported).
    pub exported_path: Option<std::path::PathBuf>,
}

impl ModelingTabState {
    /// The selected search hit, if any.
    pub fn selected_hit(&self) -> Option<&GlbSearchHit> {
        self.selected_asset
            .as_ref()
            .and_then(|id| self.results.iter().find(|h| &h.id == id))
    }

    /// True when generated code is waiting to be exported.
    pub fn has_generated_code(&self) -> bool {
        self.generated_code
            .as_ref()
            .map(|c| !c.trim().is_empty())
            .unwrap_or(false)
    }
}

/// All three tabs' state + which tab is active.
#[derive(Debug, Clone, Default)]
pub struct EditorTabs {
    /// The tab currently shown.
    pub active: EditorTab,
    /// 2D viewport state (pan/zoom/grid/selection).
    pub viewport_2d: Viewport2dState,
    /// 3D viewport state (orbit camera/grid/selection).
    pub viewport_3d: Viewport3dState,
    /// 3D Modeling tab state (search / RAG / generation).
    pub modeling: ModelingTabState,
}

impl EditorTabs {
    /// Switch to a tab. Only the active tab changes — every other
    /// tab's state is left exactly as it was.
    pub fn switch_to(&mut self, tab: EditorTab) {
        self.active = tab;
    }

    /// The selected object id of the active viewport tab. The
    /// Modeling tab has no viewport selection of its own, so it
    /// reports the 2D viewport's selection (the primary viewport).
    pub fn active_selection(&self) -> Option<&str> {
        match self.active {
            EditorTab::Viewport2d | EditorTab::Modeling => {
                self.viewport_2d.selected_object.as_deref()
            }
            EditorTab::Viewport3d => self.viewport_3d.selected_object.as_deref(),
        }
    }

    /// Set the selection of the active viewport tab (Modeling
    /// writes through to the 2D viewport, same rule as
    /// [`active_selection`](Self::active_selection)).
    pub fn set_active_selection(&mut self, id: Option<String>) {
        match self.active {
            EditorTab::Viewport2d | EditorTab::Modeling => {
                self.viewport_2d.selected_object = id;
            }
            EditorTab::Viewport3d => self.viewport_3d.selected_object = id,
        }
    }

    /// Clear an object id from BOTH viewport selections (used when
    /// the object is deleted from the scene).
    pub fn clear_selection(&mut self, id: &str) {
        if self.viewport_2d.selected_object.as_deref() == Some(id) {
            self.viewport_2d.selected_object = None;
        }
        if self.viewport_3d.selected_object.as_deref() == Some(id) {
            self.viewport_3d.selected_object = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tab_is_2d_viewport() {
        let tabs = EditorTabs::default();
        assert_eq!(tabs.active, EditorTab::Viewport2d);
        assert_eq!(tabs.viewport_2d.zoom, 1.0);
        assert_eq!(tabs.viewport_3d.yaw_deg, 45.0);
        assert!(!tabs.modeling.search_available);
        assert!(tabs.modeling.results.is_empty());
    }

    #[test]
    fn tab_switching_preserves_each_tabs_state() {
        let mut tabs = EditorTabs::default();
        // Set up distinct state in each tab.
        tabs.viewport_2d.pan_by(10.0, -5.0);
        tabs.viewport_2d.zoom_in();
        tabs.viewport_2d.selected_object = Some("obj-coin".to_string());
        tabs.viewport_3d.orbit_by(30.0, -10.0);
        tabs.viewport_3d.dolly_in();
        tabs.viewport_3d.selected_object = Some("obj-tree".to_string());
        tabs.modeling.query = "goblin".to_string();
        tabs.modeling.rag_prompt = "a goblin enemy".to_string();
        tabs.modeling.results.push(GlbSearchHit {
            id: "goblin-1".to_string(),
            title: "Goblin".to_string(),
            domain: "characters".to_string(),
            score: 100,
            glb_url: None,
        });
        tabs.modeling.selected_asset = Some("goblin-1".to_string());

        // Switch 2D -> 3D -> Modeling -> 2D: nothing is clobbered.
        tabs.switch_to(EditorTab::Viewport3d);
        assert_eq!(tabs.active_selection(), Some("obj-tree"));
        tabs.switch_to(EditorTab::Modeling);
        assert_eq!(tabs.modeling.query, "goblin");
        assert_eq!(tabs.modeling.selected_hit().unwrap().title, "Goblin");
        tabs.switch_to(EditorTab::Viewport2d);
        assert_eq!(tabs.active, EditorTab::Viewport2d);
        assert_eq!(
            (tabs.viewport_2d.pan_x, tabs.viewport_2d.pan_y),
            (10.0, -5.0)
        );
        assert!((tabs.viewport_2d.zoom - 1.25).abs() < 1e-6);
        assert_eq!(tabs.active_selection(), Some("obj-coin"));
        // And the other tabs' state survived the round trip.
        assert_eq!(tabs.viewport_3d.yaw_deg, 75.0);
        assert!((tabs.viewport_3d.distance - 8.0).abs() < 1e-6);
        assert_eq!(
            tabs.viewport_3d.selected_object.as_deref(),
            Some("obj-tree")
        );
        assert_eq!(tabs.modeling.results.len(), 1);
    }

    #[test]
    fn viewport_controls_clamp_and_reset() {
        let mut v2 = Viewport2dState::default();
        for _ in 0..20 {
            v2.zoom_in();
        }
        assert_eq!(v2.zoom, 8.0);
        for _ in 0..40 {
            v2.zoom_out();
        }
        assert_eq!(v2.zoom, 0.125);
        v2.pan_by(3.0, 4.0);
        v2.reset_view();
        assert_eq!((v2.pan_x, v2.pan_y, v2.zoom), (0.0, 0.0, 1.0));

        let mut v3 = Viewport3dState::default();
        v3.orbit_by(400.0, 100.0);
        assert_eq!(v3.yaw_deg, 85.0); // 45 + 400 wraps to 85
        assert_eq!(v3.pitch_deg, 89.0); // clamped
        for _ in 0..20 {
            v3.dolly_in();
        }
        assert_eq!(v3.distance, 1.0); // 10 * 0.8^20 clamps at the 1.0 floor
        v3.reset_view();
        assert_eq!(v3, Viewport3dState::default());
    }

    #[test]
    fn modeling_selection_helpers() {
        let mut m = ModelingTabState::default();
        assert!(m.selected_hit().is_none());
        assert!(!m.has_generated_code());
        m.generated_code = Some("   ".to_string());
        assert!(!m.has_generated_code(), "blank code is not code");
        m.generated_code = Some("export function createScene(THREE) {}".to_string());
        assert!(m.has_generated_code());
    }
}
