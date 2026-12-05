//! Android wgpu UI — layout, hit-testing and touch dispatch (v0.1).
//!
//! The Android version of the editor is FULL WGPU: no GPUI on
//! Android (GPUI does not target Android — see `GPUI_STATUS.md`).
//! This module is the Android UI layer. It shares the engine-core /
//! renderer crates with desktop and the same `EditorState`, the
//! same project format, and the same dropdown/checkbox scripting —
//! ONLY the UI layer differs.
//!
//! Split of responsibilities:
//! * This module (always compiled, no wgpu, no GPUI): touch layout
//!   (all interactive targets >= 44dp), hit-testing, and touch
//!   dispatch into `EditorState` actions. Pure logic, headless
//!   testable on any host.
//! * The GPU rendering of the frame (scene via the `renderer`
//!   crate + UI chrome as wgpu overlay rects) lives behind the
//!   `android-ui` cargo feature (`render_android_frame` below), so
//!   desktop builds never pay for it and Android builds never pull
//!   GPUI in. Enable it with:
//!   `cargo test -p editor --features android-ui`.
//!
//! Touch interaction model (v0.1):
//! * Bottom tab bar switches panel: 2D View / 3D View / Objects /
//!   Inspector / Events / Mods / Modeling / Chat / Bindings /
//!   Scripts (10 tabs). The bar wraps to TWO rows on narrow phones
//!   so every tab stays >= 44dp (360dp / 10 = 36dp would break the
//!   minimum — see `AndroidLayout::compute`); wide screens keep
//!   one row. The 2D View / 3D View / Modeling panels mirror the
//!   desktop editor's three top-level tabs (same `EditorState::tabs`
//!   state — switching panels never clobbers another tab's state).
//! * Object list: tap a row to select the object.
//! * Inspector: tap a checkbox to toggle it; tap a dropdown to
//!   cycle to the next option (the full option list sheet is a
//!   later phase — cycling is the v0.1 touch behaviour). Camera
//!   controls include active-camera selection, a projection dropdown,
//!   and a minus/plus stepper for the active projection's numeric value.
//!   The inspector also includes the auto-collider checkbox
//!   + collider override dropdown, lighting-quality dropdown and
//!   frame-gen dropdown (the last two are scene-level).
//! * Event sheet: tap a When / If / Do cell to cycle that field;
//!   tap the enabled checkbox to toggle the row.
//! * Mods: tap a row to toggle enable/disable. Native mods follow
//!   the same trust flow as desktop: enabling one returns
//!   `NeedsNativeConfirmation` instead of toggling.
//! * Chat: message list + input row + Send (44dp). Android's app loop
//!   owns the non-Clone `ChatSession`; this UI keeps only the editable
//!   text buffer. Balance suggestions are rendered as readable,
//!   unchecked review rows with an Apply checked action.
//! * Bindings: action rows; tap a row to select it, tap again (or
//!   the remap cell) to start listening, then tap an available
//!   input chip to capture it. Use `handle_tap_with_bindings`
//!   (the plain `handle_tap` has no bindings state to work with).
//! * Scripts: script list (Lua / Basic / Wasm, from the same
//!   `scripts/` detection the engine uses); tap a row to open it
//!   in the editor buffer, then Run / Save / Close buttons
//!   (>= 44dp). Below them, a debugger row — Debug / Continue /
//!   Step Into / Step Over / Step Out / Stop (six buttons, 60dp
//!   each on a 360dp phone) — and a 48dp breakpoint gutter down
//!   the left of the editor area: tap a line's gutter cell to
//!   toggle its breakpoint (breakpoints persist in the project).
//!   Use `handle_tap_with_scripts` (the plain `handle_tap` has no
//!   script panel state to work with). Text editing itself is the
//!   shell's job (keyboard); the panel reserves the editor area.
//! * Scene view: tap does nothing in v0.1 (object picking by tap
//!   is a later phase).
//!
//! Most panels remain rect-only in v0.1. The chat panel additionally
//! uses a small bitmap font rendered as overlay rects so messages,
//! balance values, rationale, status and input are readable.

use crate::bindings::BindingsMenuState;
use crate::catalog::{
    ACTION_OPTIONS, BEHAVIOUR_OPTIONS, COLLIDER_KIND_OPTIONS, CONDITION_OPTIONS,
    FRAME_GEN_MODE_OPTIONS, KIND_OPTIONS, LIGHT_TYPE_OPTIONS, MATERIAL_KIND_OPTIONS,
    QUALITY_MODE_OPTIONS, WHEN_OPTIONS,
};
use crate::mods_panel::EnableOutcome;
use crate::script_panel::ScriptPanelState;
use crate::state::EditorState;
use engine_core::{CameraProjection, FrameGenMode, MaterialKind, ObjectKind, QualityMode};

#[path = "android_chat_ui.rs"]
mod android_chat_ui;
pub use android_chat_ui::{
    handle_tap_with_chat, send_chat_with_session, ui_overlay_rects_with_chat,
};
#[cfg(feature = "android-ui")]
pub use android_chat_ui::{present_android_frame_with_chat, render_android_frame_with_chat};

/// Minimum touch target size (dp), per platform guidance.
/// All interactive rects in the layout are at least this big.
pub const MIN_TAP_TARGET_DP: f32 = 44.0;

/// Top bar / tab bar height (dp).
pub const CHROME_BAR_DP: f32 = 56.0;

/// Object / mod / event list row height (dp).
pub const LIST_ROW_DP: f32 = 48.0;

/// Panels available in the Android tab bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AndroidPanel {
    /// The 2D game building viewport tab (desktop tab 1).
    Viewport2d,
    /// The 3D game building viewport tab (desktop tab 2).
    Viewport3d,
    Objects,
    Inspector,
    Events,
    Mods,
    /// The 3D Modeling tab (desktop tab 3; was `Glb`).
    Modeling,
    Chat,
    Bindings,
    Scripts,
}

impl AndroidPanel {
    pub const ALL: [AndroidPanel; 10] = [
        AndroidPanel::Viewport2d,
        AndroidPanel::Viewport3d,
        AndroidPanel::Objects,
        AndroidPanel::Inspector,
        AndroidPanel::Events,
        AndroidPanel::Mods,
        AndroidPanel::Modeling,
        AndroidPanel::Chat,
        AndroidPanel::Bindings,
        AndroidPanel::Scripts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AndroidPanel::Viewport2d => "2D View",
            AndroidPanel::Viewport3d => "3D View",
            AndroidPanel::Objects => "Objects",
            AndroidPanel::Inspector => "Inspector",
            AndroidPanel::Events => "Events",
            AndroidPanel::Mods => "Mods",
            AndroidPanel::Modeling => "Modeling",
            AndroidPanel::Chat => "Chat",
            AndroidPanel::Bindings => "Bindings",
            AndroidPanel::Scripts => "Scripts",
        }
    }
}

/// Axis-aligned rectangle in screen pixels (origin top-left).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PxRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl PxRect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

/// Computed touch layout for one screen size + density.
#[derive(Debug, Clone)]
pub struct AndroidLayout {
    pub screen_w: f32,
    pub screen_h: f32,
    pub density: f32,
    pub top_bar: PxRect,
    pub tab_bar: PxRect,
    /// 1 on wide screens, 2 on narrow phones (see `compute`).
    pub tab_rows: usize,
    pub tab_rects: [PxRect; 10],
    /// Area between the top bar and the tab bar.
    pub content: PxRect,
}

impl AndroidLayout {
    /// Compute the layout. `density` is the screen density factor
    /// (px per dp); all chrome is sized in dp so targets stay >=
    /// 44dp on any density.
    ///
    /// Tab bar wrapping: 10 tabs in one row need 10 * 44 = 440dp
    /// of width. A 360dp phone only has 360dp, so the bar wraps to
    /// TWO rows (5 + 5 tabs: 72dp each) and the content area
    /// shrinks by one bar height. Wide screens keep one row.
    pub fn compute(screen_w_px: f32, screen_h_px: f32, density: f32) -> Self {
        let dp = |v: f32| v * density;
        let bar_h = dp(CHROME_BAR_DP);
        let top_bar = PxRect {
            x: 0.0,
            y: 0.0,
            w: screen_w_px,
            h: bar_h,
        };
        let tabs = AndroidPanel::ALL.len();
        let width_dp = screen_w_px / density;
        let tab_rows = if width_dp >= tabs as f32 * MIN_TAP_TARGET_DP {
            1
        } else {
            2
        };
        let tab_bar = PxRect {
            x: 0.0,
            y: screen_h_px - bar_h * tab_rows as f32,
            w: screen_w_px,
            h: bar_h * tab_rows as f32,
        };
        let content = PxRect {
            x: 0.0,
            y: bar_h,
            w: screen_w_px,
            h: (screen_h_px - bar_h - tab_bar.h).max(0.0),
        };
        // Row 0 holds ceil(10 / rows) tabs; row 1 the rest.
        let first_row = tabs.div_ceil(tab_rows);
        let mut tab_rects = [PxRect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        }; 10];
        for (i, r) in tab_rects.iter_mut().enumerate() {
            let (row, col, per_row) = if i < first_row {
                (0, i, first_row)
            } else {
                (1, i - first_row, tabs - first_row)
            };
            let tab_w = screen_w_px / per_row as f32;
            *r = PxRect {
                x: tab_w * col as f32,
                y: tab_bar.y + bar_h * row as f32,
                w: tab_w,
                h: bar_h,
            };
        }
        Self {
            screen_w: screen_w_px,
            screen_h: screen_h_px,
            density,
            top_bar,
            tab_bar,
            tab_rows,
            tab_rects,
            content,
        }
    }

    /// Minimum tap target size in px at this density.
    pub fn min_tap_px(&self) -> f32 {
        MIN_TAP_TARGET_DP * self.density
    }

    /// One row rect per object in the Objects panel, stacked from
    /// the top of the content area. Rows are 48dp tall (>= 44dp).
    pub fn object_rows(&self, count: usize) -> Vec<PxRect> {
        let row_h = LIST_ROW_DP * self.density;
        (0..count)
            .map(|i| PxRect {
                x: self.content.x,
                y: self.content.y + row_h * i as f32,
                w: self.content.w,
                h: row_h,
            })
            .collect()
    }

    /// One row rect per mod in the Mods panel.
    pub fn mod_rows(&self, count: usize) -> Vec<PxRect> {
        self.object_rows(count)
    }

    /// Inspector control rects for the currently selected object.
    /// Each row is 48dp tall: label on the left, control on the
    /// right (checkbox, dropdown, or a two-button stepper).
    pub fn inspector_controls(&self) -> Vec<InspectorControl> {
        self.inspector_controls_for_camera(false)
    }

    /// Inspector controls with camera controls included only when the
    /// selected object is a Camera.
    pub fn inspector_controls_for_camera(&self, selected_is_camera: bool) -> Vec<InspectorControl> {
        let row_h = LIST_ROW_DP * self.density;
        let min = self.min_tap_px();
        let control_w = (self.content.w * 0.5).max(min * 2.0);
        let mk = |i: usize, id: &'static str, kind: ControlKind| InspectorControl {
            id,
            kind,
            rect: PxRect {
                x: self.content.x + self.content.w - control_w - 8.0 * self.density,
                y: self.content.y + row_h * i as f32 + (row_h - min) * 0.5,
                w: control_w,
                h: min,
            },
        };
        let mut controls = vec![
            mk(0, "visible", ControlKind::Checkbox),
            mk(1, "kind", ControlKind::Dropdown),
        ];
        let mut i = 2;
        if selected_is_camera {
            controls.push(mk(i, "active_camera", ControlKind::Checkbox));
            i += 1;
            controls.push(mk(i, "camera_projection", ControlKind::Dropdown));
            i += 1;
            controls.push(mk(i, "camera_projection_value", ControlKind::Stepper));
            i += 1;
        }
        for b in BEHAVIOUR_OPTIONS {
            controls.push(mk(i, behaviour_id(b.value), ControlKind::Checkbox));
            i += 1;
        }
        controls.push(mk(i, "physics_enabled", ControlKind::Checkbox));
        i += 1;
        controls.push(mk(i, "light_type", ControlKind::Dropdown));
        i += 1;
        controls.push(mk(i, "material_kind", ControlKind::Dropdown));
        i += 1;
        // Automatic collision setup: the engine picks the collider
        // on placement; the checkbox turns auto on/off and the
        // dropdown overrides the pick (or "auto" to clear it).
        controls.push(mk(i, "auto_collider", ControlKind::Checkbox));
        i += 1;
        controls.push(mk(i, "collider_kind", ControlKind::Dropdown));
        i += 1;
        // Scene-level lighting quality + frame gen live in the
        // inspector next to the light controls (they need no
        // object selected to change).
        controls.push(mk(i, "lighting_quality", ControlKind::Dropdown));
        i += 1;
        controls.push(mk(i, "frame_gen", ControlKind::Dropdown));
        i += 1;
        // AI-assist gates (Stanley 2026-11-27, binding — ALL AI is
        // optional): master switch + playtester + balancer, all
        // default OFF. Scene-level like lighting quality — they
        // need no object selected to change, and a sub-flag on its
        // own enables nothing (see `handle_inspector_tap`).
        controls.push(mk(i, "ai_enabled", ControlKind::Checkbox));
        i += 1;
        controls.push(mk(i, "ai_playtest", ControlKind::Checkbox));
        i += 1;
        controls.push(mk(i, "ai_balance", ControlKind::Checkbox));
        controls
    }

    /// Split a camera value stepper into left/decrease and right/increase
    /// touch targets. The inspector control is at least two minimum targets
    /// wide, so each half remains >= 44dp.
    pub fn stepper_button_rects(&self, rect: PxRect) -> (PxRect, PxRect) {
        let half = rect.w * 0.5;
        (
            PxRect {
                x: rect.x,
                y: rect.y,
                w: half,
                h: rect.h,
            },
            PxRect {
                x: rect.x + half,
                y: rect.y,
                w: rect.w - half,
                h: rect.h,
            },
        )
    }

    /// Chat message rows (one 48dp row per message, newest last)
    /// plus the input row + Send button at the bottom of the
    /// content area. The input field takes the width left of the
    /// Send button; Send is 56dp wide (>= 44dp).
    pub fn chat_message_rows(&self, count: usize) -> Vec<PxRect> {
        let row_h = LIST_ROW_DP * self.density;
        (0..count)
            .map(|i| PxRect {
                x: self.content.x,
                y: self.content.y + row_h * i as f32,
                w: self.content.w,
                h: row_h,
            })
            .collect()
    }

    /// The chat input field rect (bottom of the content area, left
    /// of the Send button). THREE rows tall (3 × 48dp): a
    /// multi-line draft fits without restructuring the Android
    /// layout — the message rows above start at the top of the
    /// content area, so on a 360x640dp phone (472dp of content)
    /// 3 message rows + 3 input rows (288dp) still leave room.
    /// Note: the glyph text renderer (`android_chat_ui.rs`,
    /// `push_text`) draws one line — a draft with newlines shows
    /// as one clipped line until that renderer wraps text, so
    /// the 3 rows are tap target + room today, not wrapped text.
    pub fn chat_input_rect(&self) -> PxRect {
        let row_h = LIST_ROW_DP * self.density;
        let send_w = 56.0 * self.density;
        PxRect {
            x: self.content.x,
            y: self.content.y + self.content.h - 3.0 * row_h,
            w: (self.content.w - send_w - 8.0 * self.density).max(0.0),
            h: 3.0 * row_h,
        }
    }

    /// The chat Send button rect (bottom-right, >= 44dp). Same
    /// 3-row height as the input field, so the whole input row
    /// stays one tap target.
    pub fn chat_send_rect(&self) -> PxRect {
        let row_h = LIST_ROW_DP * self.density;
        let send_w = 56.0 * self.density;
        PxRect {
            x: self.content.x + self.content.w - send_w,
            y: self.content.y + self.content.h - 3.0 * row_h,
            w: send_w,
            h: 3.0 * row_h,
        }
    }

    /// Bindings action rows (one 48dp row per action).
    pub fn binding_action_rows(&self, count: usize) -> Vec<PxRect> {
        self.object_rows(count)
    }

    /// Available-input chips shown while a remap is listening: a
    /// row of 48dp-tall chips under the action rows, two per row.
    pub fn binding_input_chips(&self, action_count: usize, chip_count: usize) -> Vec<PxRect> {
        let row_h = LIST_ROW_DP * self.density;
        let start_y = self.content.y + row_h * action_count as f32 + 8.0 * self.density;
        let chip_w = self.content.w / 2.0;
        (0..chip_count)
            .map(|i| PxRect {
                x: self.content.x + chip_w * (i % 2) as f32,
                y: start_y + row_h * (i / 2) as f32,
                w: chip_w,
                h: row_h,
            })
            .collect()
    }

    /// Script list rows (one 48dp row per detected script), below
    /// the Run / Save / Close button row AND the debugger row at
    /// the top of the content area.
    pub fn script_rows(&self, count: usize) -> Vec<PxRect> {
        let row_h = LIST_ROW_DP * self.density;
        let start_y = self.content.y + 2.0 * row_h;
        (0..count)
            .map(|i| PxRect {
                x: self.content.x,
                y: start_y + row_h * i as f32,
                w: self.content.w,
                h: row_h,
            })
            .collect()
    }

    /// The Run / Save / Close button row at the top of the Scripts
    /// panel content: three equal buttons, each >= 44dp wide on a
    /// 360dp phone (120dp) and 48dp tall.
    pub fn script_button_row(&self) -> (PxRect, PxRect, PxRect) {
        let row_h = LIST_ROW_DP * self.density;
        let third = self.content.w / 3.0;
        let mk = |i: usize| PxRect {
            x: self.content.x + third * i as f32,
            y: self.content.y,
            w: third,
            h: row_h,
        };
        (mk(0), mk(1), mk(2))
    }

    /// The Run button rect (first third of the button row).
    pub fn script_run_rect(&self) -> PxRect {
        self.script_button_row().0
    }

    /// The Save button rect (middle third of the button row).
    pub fn script_save_rect(&self) -> PxRect {
        self.script_button_row().1
    }

    /// The Close button rect (last third of the button row).
    pub fn script_close_rect(&self) -> PxRect {
        self.script_button_row().2
    }

    /// The debugger button row, below the Run / Save / Close row:
    /// six equal buttons (Debug / Continue / Step Into / Step Over
    /// / Step Out / Stop) — 60dp each on a 360dp phone, so every
    /// one clears the 44dp minimum.
    pub fn script_debug_button_row(&self) -> [PxRect; 6] {
        let row_h = LIST_ROW_DP * self.density;
        let sixth = self.content.w / 6.0;
        let y = self.content.y + row_h;
        std::array::from_fn(|i| PxRect {
            x: self.content.x + sixth * i as f32,
            y,
            w: sixth,
            h: row_h,
        })
    }

    /// The Debug button rect (first sixth of the debugger row).
    pub fn script_debug_rect(&self) -> PxRect {
        self.script_debug_button_row()[0]
    }

    /// The Continue button rect (second sixth).
    pub fn script_continue_rect(&self) -> PxRect {
        self.script_debug_button_row()[1]
    }

    /// The Step Into button rect (third sixth).
    pub fn script_step_into_rect(&self) -> PxRect {
        self.script_debug_button_row()[2]
    }

    /// The Step Over button rect (fourth sixth).
    pub fn script_step_over_rect(&self) -> PxRect {
        self.script_debug_button_row()[3]
    }

    /// The Step Out button rect (fifth sixth).
    pub fn script_step_out_rect(&self) -> PxRect {
        self.script_debug_button_row()[4]
    }

    /// The Stop button rect (last sixth).
    pub fn script_debug_stop_rect(&self) -> PxRect {
        self.script_debug_button_row()[5]
    }

    /// Breakpoint gutter cells for the open script: a 48dp-wide
    /// column down the left of the editor area (below both button
    /// rows), one 48dp cell per source line. Tapping a cell toggles
    /// that line's breakpoint; the rest of the editor area is text
    /// editing (the shell's job).
    pub fn script_breakpoint_gutter(&self, line_count: usize) -> Vec<PxRect> {
        let row_h = LIST_ROW_DP * self.density;
        let start_y = self.content.y + 2.0 * row_h;
        (0..line_count)
            .map(|i| PxRect {
                x: self.content.x,
                y: start_y + row_h * i as f32,
                w: row_h,
                h: row_h,
            })
            .collect()
    }

    /// The script editor area: the content area below the Run /
    /// Save / Close row AND the debugger row. Text editing itself
    /// is the shell's job (keyboard); the layout reserves the
    /// space. The breakpoint gutter overlays its left edge.
    pub fn script_editor_rect(&self) -> PxRect {
        let row_h = LIST_ROW_DP * self.density;
        PxRect {
            x: self.content.x,
            y: self.content.y + 2.0 * row_h,
            w: self.content.w,
            h: (self.content.h - 2.0 * row_h).max(0.0),
        }
    }

    /// Event-row control rects: for each event, four cells in one
    /// 48dp row — When, If, Do (dropdowns) + enabled (checkbox).
    pub fn event_row_cells(&self, count: usize) -> Vec<EventRowCells> {
        let row_h = LIST_ROW_DP * self.density;
        let cell_w = self.content.w / 4.0;
        (0..count)
            .map(|i| {
                let y = self.content.y + row_h * i as f32;
                EventRowCells {
                    when: PxRect {
                        x: 0.0,
                        y,
                        w: cell_w,
                        h: row_h,
                    },
                    condition: PxRect {
                        x: cell_w,
                        y,
                        w: cell_w,
                        h: row_h,
                    },
                    action: PxRect {
                        x: cell_w * 2.0,
                        y,
                        w: cell_w,
                        h: row_h,
                    },
                    enabled: PxRect {
                        x: cell_w * 3.0,
                        y,
                        w: cell_w,
                        h: row_h,
                    },
                }
            })
            .collect()
    }
}

fn behaviour_id(value: &'static str) -> &'static str {
    match value {
        "platformer" => "behaviour_platformer",
        "top_down_movement" => "behaviour_top_down_movement",
        "draggable" => "behaviour_draggable",
        "physics" => "behaviour_physics",
        "tween" => "behaviour_tween",
        "pathfinding" => "behaviour_pathfinding",
        _ => "behaviour_unknown",
    }
}

/// One inspector control (checkbox or dropdown) with its rect.
#[derive(Debug, Clone, Copy)]
pub struct InspectorControl {
    pub id: &'static str,
    pub kind: ControlKind,
    pub rect: PxRect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    Checkbox,
    Dropdown,
    Stepper,
}

/// The four touch cells of one event row.
#[derive(Debug, Clone, Copy)]
pub struct EventRowCells {
    pub when: PxRect,
    pub condition: PxRect,
    pub action: PxRect,
    pub enabled: PxRect,
}

/// Mutable UI state for one Android editor screen.
#[derive(Debug, Clone)]
pub struct AndroidUiState {
    pub panel: AndroidPanel,
    pub layout: AndroidLayout,
    chat_input: String,
    chat_input_focused: bool,
    chat_status: String,
}

impl AndroidUiState {
    pub fn new(screen_w_px: f32, screen_h_px: f32, density: f32) -> Self {
        Self {
            panel: AndroidPanel::Viewport2d,
            layout: AndroidLayout::compute(screen_w_px, screen_h_px, density),
            chat_input: String::new(),
            chat_input_focused: false,
            chat_status: String::new(),
        }
    }

    pub fn switch_panel(&mut self, panel: AndroidPanel) {
        self.panel = panel;
    }

    /// Current Android chat input text.
    pub fn chat_input(&self) -> &str {
        &self.chat_input
    }

    /// Whether the chat input currently owns keyboard input.
    pub fn chat_input_focused(&self) -> bool {
        self.chat_input_focused
    }

    /// Move keyboard focus into the Android chat input.
    pub fn focus_chat_input(&mut self) {
        self.chat_input_focused = true;
    }

    /// Remove keyboard focus without discarding the draft text.
    pub fn blur_chat_input(&mut self) {
        self.chat_input_focused = false;
    }

    /// Add text delivered by the Android keyboard while the chat
    /// input is focused.
    pub fn push_chat_input(&mut self, text: &str) {
        if self.chat_input_focused {
            self.chat_input.push_str(text);
            self.chat_status.clear();
        }
    }

    /// Remove the final Unicode scalar value from the chat input.
    pub fn backspace_chat_input(&mut self) {
        if self.chat_input_focused {
            self.chat_input.pop();
        }
    }

    /// Clear the input after a successfully handled send.
    pub fn clear_chat_input(&mut self) {
        self.chat_input.clear();
        self.chat_input_focused = false;
    }

    /// User-visible status for the chat panel (send/apply outcome).
    pub fn set_chat_status(&mut self, status: impl Into<String>) {
        self.chat_status = status.into();
    }
}

/// What a tap did.
#[derive(Debug, Clone, PartialEq)]
pub enum TapOutcome {
    PanelSwitched(AndroidPanel),
    ObjectSelected(String),
    /// A checkbox/property was toggled: human-readable description.
    Toggled(String),
    /// A dropdown was cycled: field id + the new stored value.
    Cycled {
        field: &'static str,
        value: String,
    },
    /// A camera's active projection value changed through its stepper.
    CameraProjectionValueChanged {
        property: &'static str,
        value: f32,
    },
    /// A native mod needs the trust warning + explicit confirmation
    /// before it can be enabled.
    NeedsNativeConfirmation {
        name: String,
        warning: String,
    },
    /// The chat Send button was tapped; the platform app submits the
    /// draft through its shared ChatSession.
    ChatSendRequested,
    /// The shared chat session accepted the message and produced a
    /// turn. The reply remains available in the message list.
    ChatSent {
        reply: String,
    },
    /// Sending through the shared session failed; the draft remains
    /// available for correction or retry.
    ChatSendFailed {
        message: String,
    },
    /// The Android chat input was focused; the platform app should
    /// show its software keyboard.
    ChatInputFocused,
    /// A user's tap changed one unchecked balance suggestion.
    BalanceSuggestionToggled {
        index: usize,
        accepted: bool,
    },
    /// The user explicitly applied the checked balance suggestions.
    BalanceApplied {
        summary: String,
    },
    /// Applying checked suggestions was blocked or failed.
    BalanceApplyFailed {
        message: String,
    },
    /// A bindings action row was selected.
    BindingSelected(String),
    /// A bindings remap started listening for the next input.
    BindingRemapStarted(String),
    /// A bindings remap captured an input for an action.
    BindingCaptured {
        action: String,
        input: String,
    },
    /// A script row was tapped and opened in the editor buffer.
    ScriptOpened {
        name: String,
    },
    /// The script Run button was tapped: the open buffer ran
    /// (ok + error mirror `ScriptRun`).
    ScriptRan {
        name: String,
        ok: bool,
        error: Option<String>,
    },
    /// The script Save button was tapped and the buffer saved.
    ScriptSaved {
        name: String,
    },
    /// The script Close button was tapped (unsaved changes are
    /// discarded — the shell must check `is_dirty()` first).
    ScriptClosed {
        name: String,
    },
    /// A debugger button was tapped and the panel ran it (Debug /
    /// Continue / Step Into / Step Over / Step Out / Stop): the
    /// human status line from the panel ("Debug paused at line 4",
    /// "Debug finished — hero committed", ...).
    ScriptDebug {
        status: String,
    },
    /// A breakpoint-gutter cell was tapped: the breakpoint on
    /// `line` of script `name` is now set (`set == true`) or
    /// cleared.
    DebugBreakpointToggled {
        name: String,
        line: usize,
        set: bool,
    },
    /// Tap hit nothing interactive.
    NoOp,
}

/// Cycle `current` to the next value in `options` (wraps around).
/// Returns the new value, or `current` if it is not in the list.
fn cycle_option(options: &[&str], current: &str) -> String {
    match options.iter().position(|v| *v == current) {
        Some(i) => options[(i + 1) % options.len()].to_string(),
        None => options.first().map(|v| v.to_string()).unwrap_or_default(),
    }
}

/// Mirror an Android panel switch into the editor's three top-level
/// tabs. The 2D View / 3D View / Modeling panels show the same
/// `EditorState::tabs` state the desktop shell shows, so tapping one
/// switches the editor tab too; every other panel leaves the editor
/// tab alone.
fn sync_editor_tab(editor: &mut EditorState, panel: AndroidPanel) {
    use crate::tabs::EditorTab;
    let tab = match panel {
        AndroidPanel::Viewport2d => Some(EditorTab::Viewport2d),
        AndroidPanel::Viewport3d => Some(EditorTab::Viewport3d),
        AndroidPanel::Modeling => Some(EditorTab::Modeling),
        _ => None,
    };
    if let Some(tab) = tab {
        editor.switch_tab(tab);
    }
}

/// Handle a tap at screen pixel `(x, y)`: hit-test the layout and
/// apply the matching `EditorState` action. Pure logic — no GPU.
pub fn handle_tap(ui: &mut AndroidUiState, editor: &mut EditorState, x: f32, y: f32) -> TapOutcome {
    // Tab bar always wins.
    for (i, tab) in ui.layout.tab_rects.iter().enumerate() {
        if tab.contains(x, y) {
            let panel = AndroidPanel::ALL[i];
            ui.switch_panel(panel);
            sync_editor_tab(editor, panel);
            return TapOutcome::PanelSwitched(panel);
        }
    }
    if ui.layout.top_bar.contains(x, y) {
        return TapOutcome::NoOp;
    }

    match ui.panel {
        AndroidPanel::Viewport2d | AndroidPanel::Viewport3d | AndroidPanel::Modeling => {
            TapOutcome::NoOp
        }
        AndroidPanel::Chat => {
            if ui.layout.chat_send_rect().contains(x, y) {
                TapOutcome::ChatSendRequested
            } else {
                // Message rows + input field: no action in v0.1
                // (scrolling / keyboard is the shell's job).
                TapOutcome::NoOp
            }
        }
        // Bindings needs its menu state — use
        // `handle_tap_with_bindings` instead.
        AndroidPanel::Bindings => TapOutcome::NoOp,
        // Scripts needs its panel state — use
        // `handle_tap_with_scripts` instead.
        AndroidPanel::Scripts => TapOutcome::NoOp,
        AndroidPanel::Objects => {
            let rows = ui.layout.object_rows(editor.scene.objects.len());
            for (i, row) in rows.iter().enumerate() {
                if row.contains(x, y) {
                    let id = editor.scene.objects[i].id.clone();
                    if editor.select_object(Some(&id)).is_err() {
                        return TapOutcome::NoOp;
                    }
                    return TapOutcome::ObjectSelected(id);
                }
            }
            TapOutcome::NoOp
        }
        AndroidPanel::Inspector => handle_inspector_tap(ui, editor, x, y),
        AndroidPanel::Events => {
            let cells = ui.layout.event_row_cells(editor.scene.events.len());
            for (i, c) in cells.iter().enumerate() {
                if c.when.contains(x, y) {
                    return cycle_event_field(editor, i, "when");
                }
                if c.condition.contains(x, y) {
                    return cycle_event_field(editor, i, "condition");
                }
                if c.action.contains(x, y) {
                    return cycle_event_field(editor, i, "action");
                }
                if c.enabled.contains(x, y) {
                    let enabled = !editor.scene.events[i].enabled;
                    if editor.set_event_row_enabled(i, enabled).is_ok() {
                        return TapOutcome::Toggled(format!("event {i} enabled = {enabled}"));
                    }
                    return TapOutcome::NoOp;
                }
            }
            TapOutcome::NoOp
        }
        AndroidPanel::Mods => {
            let rows = ui.layout.mod_rows(editor.mods_panel.registry.entries.len());
            for (i, row) in rows.iter().enumerate() {
                if row.contains(x, y) {
                    let entry = &editor.mods_panel.registry.entries[i];
                    let name = entry.manifest.name.clone();
                    let enabled = !entry.manifest.enabled;
                    match editor.mods_panel.set_enabled(&name, enabled, false) {
                        Ok(EnableOutcome::Applied) => {
                            return TapOutcome::Toggled(format!("mod {name} enabled = {enabled}"));
                        }
                        Ok(EnableOutcome::NeedsConfirmation { warning }) => {
                            return TapOutcome::NeedsNativeConfirmation { name, warning };
                        }
                        Err(_) => return TapOutcome::NoOp,
                    }
                }
            }
            TapOutcome::NoOp
        }
    }
}

/// Like [`handle_tap`], but with a bindings menu state so the
/// Bindings panel works. All other panels behave exactly as in
/// `handle_tap`.
pub fn handle_tap_with_bindings(
    ui: &mut AndroidUiState,
    editor: &mut EditorState,
    bindings: &mut BindingsMenuState,
    x: f32,
    y: f32,
) -> TapOutcome {
    if ui.panel == AndroidPanel::Bindings {
        // Tab bar still wins.
        for (i, tab) in ui.layout.tab_rects.iter().enumerate() {
            if tab.contains(x, y) {
                let panel = AndroidPanel::ALL[i];
                ui.switch_panel(panel);
                sync_editor_tab(editor, panel);
                return TapOutcome::PanelSwitched(panel);
            }
        }
        if ui.layout.top_bar.contains(x, y) {
            return TapOutcome::NoOp;
        }
        return handle_bindings_tap(ui, bindings, x, y);
    }
    handle_tap(ui, editor, x, y)
}

/// Like [`handle_tap`], but with a script panel state so the
/// Scripts panel works. All other panels behave exactly as in
/// `handle_tap`.
pub fn handle_tap_with_scripts(
    ui: &mut AndroidUiState,
    editor: &mut EditorState,
    scripts: &mut ScriptPanelState,
    x: f32,
    y: f32,
) -> TapOutcome {
    if ui.panel == AndroidPanel::Scripts {
        // Tab bar still wins.
        for (i, tab) in ui.layout.tab_rects.iter().enumerate() {
            if tab.contains(x, y) {
                let panel = AndroidPanel::ALL[i];
                ui.switch_panel(panel);
                sync_editor_tab(editor, panel);
                return TapOutcome::PanelSwitched(panel);
            }
        }
        if ui.layout.top_bar.contains(x, y) {
            return TapOutcome::NoOp;
        }
        return handle_scripts_tap(ui, editor, scripts, x, y);
    }
    handle_tap(ui, editor, x, y)
}

fn handle_scripts_tap(
    ui: &AndroidUiState,
    editor: &mut EditorState,
    scripts: &mut ScriptPanelState,
    x: f32,
    y: f32,
) -> TapOutcome {
    // Run / Save / Close buttons are always at the top.
    if ui.layout.script_run_rect().contains(x, y) {
        return match scripts.run_open(editor) {
            Ok(run) => TapOutcome::ScriptRan {
                name: run.name,
                ok: run.ok,
                error: run.error,
            },
            Err(_) => TapOutcome::NoOp,
        };
    }
    if ui.layout.script_save_rect().contains(x, y) {
        return match scripts.save() {
            Ok(path) => TapOutcome::ScriptSaved {
                name: path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
            },
            Err(_) => TapOutcome::NoOp,
        };
    }
    if ui.layout.script_close_rect().contains(x, y) {
        return match scripts.open_script() {
            Some(open) => {
                let name = open.name.clone();
                scripts.close();
                TapOutcome::ScriptClosed { name }
            }
            None => TapOutcome::NoOp,
        };
    }
    // Debugger row (Debug / Continue / Step Into / Step Over /
    // Step Out / Stop). A failed action (no script open, no
    // session paused) is a no-op, not an error.
    let debug_status = |scripts: &ScriptPanelState| {
        scripts
            .debug_message()
            .map(|m| m.to_string())
            .unwrap_or_else(|| "Debug resumed".to_string())
    };
    if ui.layout.script_debug_rect().contains(x, y) {
        return match scripts.debug_start_open(editor) {
            Ok(_) => TapOutcome::ScriptDebug {
                status: debug_status(scripts),
            },
            Err(_) => TapOutcome::NoOp,
        };
    }
    if ui.layout.script_continue_rect().contains(x, y) {
        return match scripts.debug_continue(editor) {
            Ok(_) => TapOutcome::ScriptDebug {
                status: debug_status(scripts),
            },
            Err(_) => TapOutcome::NoOp,
        };
    }
    if ui.layout.script_step_into_rect().contains(x, y) {
        return match scripts.debug_step_into(editor) {
            Ok(_) => TapOutcome::ScriptDebug {
                status: debug_status(scripts),
            },
            Err(_) => TapOutcome::NoOp,
        };
    }
    if ui.layout.script_step_over_rect().contains(x, y) {
        return match scripts.debug_step_over(editor) {
            Ok(_) => TapOutcome::ScriptDebug {
                status: debug_status(scripts),
            },
            Err(_) => TapOutcome::NoOp,
        };
    }
    if ui.layout.script_step_out_rect().contains(x, y) {
        return match scripts.debug_step_out(editor) {
            Ok(_) => TapOutcome::ScriptDebug {
                status: debug_status(scripts),
            },
            Err(_) => TapOutcome::NoOp,
        };
    }
    if ui.layout.script_debug_stop_rect().contains(x, y) {
        if !scripts.debug_active() {
            return TapOutcome::NoOp;
        }
        scripts.debug_stop();
        return TapOutcome::ScriptDebug {
            status: debug_status(scripts),
        };
    }
    // With a script open, the breakpoint gutter owns the left
    // column of the editor area: tap a cell to toggle that line's
    // breakpoint. The rest of the editor area is text editing (the
    // shell's job) — Close returns to the list.
    if let Some(open) = scripts.open_script() {
        let name = open.name.clone();
        let lines = open.contents.lines().count();
        let gutter = ui.layout.script_breakpoint_gutter(lines);
        for (i, cell) in gutter.iter().enumerate() {
            if cell.contains(x, y) {
                let line = i + 1;
                return match scripts.toggle_breakpoint_for_open(line) {
                    Some(set) => TapOutcome::DebugBreakpointToggled { name, line, set },
                    None => TapOutcome::NoOp,
                };
            }
        }
        return TapOutcome::NoOp;
    }
    let rows = ui.layout.script_rows(scripts.entries().len());
    for (i, row) in rows.iter().enumerate() {
        if row.contains(x, y) {
            let path = scripts.entries()[i].path.clone();
            let name = scripts.entries()[i].name.clone();
            return match scripts.open(&path) {
                Ok(()) => TapOutcome::ScriptOpened { name },
                Err(_) => TapOutcome::NoOp,
            };
        }
    }
    TapOutcome::NoOp
}

fn handle_bindings_tap(
    ui: &AndroidUiState,
    bindings: &mut BindingsMenuState,
    x: f32,
    y: f32,
) -> TapOutcome {
    // While listening, the input chips are the targets.
    if bindings.is_listening() {
        let chips = ui
            .layout
            .binding_input_chips(bindings.actions().len(), bindings.available_inputs().len());
        let inputs = bindings.available_inputs();
        for (i, chip) in chips.iter().enumerate() {
            if chip.contains(x, y) {
                if let Some(code) = inputs.get(i) {
                    let action = bindings.remap_action.clone().unwrap_or_default();
                    let done = bindings.capture_input(code.clone());
                    return match done {
                        Some(a) => TapOutcome::BindingCaptured {
                            action: a,
                            input: code.label(),
                        },
                        None => TapOutcome::Toggled(format!("remap cancelled for {action}")),
                    };
                }
            }
        }
        return TapOutcome::NoOp;
    }
    // Otherwise, action rows: tap selects; tapping the selected
    // row again starts listening for the remap.
    let rows = ui.layout.binding_action_rows(bindings.actions().len());
    let actions = bindings.actions();
    for (i, row) in rows.iter().enumerate() {
        if row.contains(x, y) {
            let action = actions[i].clone();
            if bindings.selected_action.as_deref() == Some(action.as_str()) {
                if bindings.start_remap(&action) {
                    return TapOutcome::BindingRemapStarted(action);
                }
                return TapOutcome::NoOp;
            }
            bindings.select_action(&action);
            return TapOutcome::BindingSelected(action);
        }
    }
    TapOutcome::NoOp
}

/// The collider-kind dropdown value for an object: its manual
/// override, or "auto" when the engine is picking.
fn collider_dropdown_value(obj: &engine_core::GameObject) -> &'static str {
    match obj.auto_collider.manual_override {
        None => "auto",
        Some(engine_core::ColliderKind::Box) => "box",
        Some(engine_core::ColliderKind::Sphere) => "sphere",
        Some(engine_core::ColliderKind::Capsule) => "capsule",
        Some(engine_core::ColliderKind::ConvexHull) => "convex_hull",
        Some(engine_core::ColliderKind::Trimesh) => "trimesh",
        Some(engine_core::ColliderKind::Heightfield) => "heightfield",
        Some(engine_core::ColliderKind::Box2d) => "box2d",
        Some(engine_core::ColliderKind::Circle2d) => "circle2d",
        Some(engine_core::ColliderKind::Auto) => "auto",
    }
}

fn quality_mode_value(mode: QualityMode) -> &'static str {
    match mode {
        QualityMode::Auto => "auto",
        QualityMode::Raster => "raster",
        QualityMode::RayTraced => "ray_traced",
        QualityMode::FullPathTracing => "full_path_tracing",
    }
}

fn frame_gen_value(mode: FrameGenMode) -> &'static str {
    match mode {
        FrameGenMode::Off => "off",
        FrameGenMode::Auto => "auto",
        FrameGenMode::Fsr => "fsr",
        FrameGenMode::Dlss => "dlss",
    }
}

fn handle_inspector_tap(
    ui: &AndroidUiState,
    editor: &mut EditorState,
    x: f32,
    y: f32,
) -> TapOutcome {
    // Scene-level controls first: they work with no object selected.
    for control in ui.layout.inspector_controls() {
        if !control.rect.contains(x, y) {
            continue;
        }
        match control.id {
            "lighting_quality" => {
                let values: Vec<&str> = QUALITY_MODE_OPTIONS.iter().map(|o| o.value).collect();
                let next = cycle_option(&values, quality_mode_value(editor.scene.lighting_quality));
                if editor.set_lighting_quality(&next).is_ok() {
                    return TapOutcome::Cycled {
                        field: "lighting_quality",
                        value: next,
                    };
                }
                return TapOutcome::NoOp;
            }
            "frame_gen" => {
                let values: Vec<&str> = FRAME_GEN_MODE_OPTIONS.iter().map(|o| o.value).collect();
                let next = cycle_option(&values, frame_gen_value(editor.scene.frame_gen));
                if editor.set_frame_gen(&next).is_ok() {
                    return TapOutcome::Cycled {
                        field: "frame_gen",
                        value: next,
                    };
                }
                return TapOutcome::NoOp;
            }
            // AI-assist gates: scene-level checkboxes, no selection
            // needed. Flipping a sub-flag on its own enables
            // nothing — the two-gate rule lives in `AiAssist`.
            "ai_enabled" => {
                let v = !editor.ai_assist.ai_enabled;
                editor.set_ai_enabled(v);
                return TapOutcome::Toggled(format!("AI master = {v}"));
            }
            "ai_playtest" => {
                let v = !editor.ai_assist.playtest_enabled;
                editor.set_ai_playtest_enabled(v);
                return TapOutcome::Toggled(format!(
                    "AI playtester = {v} (on only with the master switch)"
                ));
            }
            "ai_balance" => {
                let v = !editor.ai_assist.balance_enabled;
                editor.set_ai_balance_enabled(v);
                return TapOutcome::Toggled(format!(
                    "AI difficulty balancing = {v} (on only with the master switch)"
                ));
            }
            _ => {}
        }
    }
    if editor.selected_object().is_none() {
        return TapOutcome::NoOp;
    }
    let selected_is_camera = editor
        .selected_object()
        .is_some_and(|object| object.kind == ObjectKind::Camera);
    for control in ui.layout.inspector_controls_for_camera(selected_is_camera) {
        if !control.rect.contains(x, y) {
            continue;
        }
        return match control.id {
            "auto_collider" => {
                let v = !editor.selected_object().unwrap().auto_collider.enabled;
                if editor.set_auto_collider_enabled(v).is_ok() {
                    TapOutcome::Toggled(format!("auto collider = {v}"))
                } else {
                    TapOutcome::NoOp
                }
            }
            "collider_kind" => {
                let current = collider_dropdown_value(editor.selected_object().unwrap());
                let values: Vec<&str> = COLLIDER_KIND_OPTIONS.iter().map(|o| o.value).collect();
                let next = cycle_option(&values, current);
                if editor.set_collider_override(&next).is_ok() {
                    TapOutcome::Cycled {
                        field: "collider_kind",
                        value: next,
                    }
                } else {
                    TapOutcome::NoOp
                }
            }
            "visible" => {
                let v = !editor.selected_object().unwrap().visible;
                if editor.set_selected_visible(v).is_ok() {
                    TapOutcome::Toggled(format!("visible = {v}"))
                } else {
                    TapOutcome::NoOp
                }
            }
            "kind" => {
                let current = match editor.selected_object().unwrap().kind {
                    ObjectKind::Sprite2d => "sprite_2d",
                    ObjectKind::Model3d => "model_3d",
                    ObjectKind::Box3d => "box_3d",
                    ObjectKind::Light => "light",
                    ObjectKind::Camera => "camera",
                    ObjectKind::Text => "text",
                };
                let values: Vec<&str> = KIND_OPTIONS.iter().map(|o| o.value).collect();
                let next = cycle_option(&values, current);
                if editor.set_selected_kind(&next).is_ok() {
                    TapOutcome::Cycled {
                        field: "kind",
                        value: next,
                    }
                } else {
                    TapOutcome::NoOp
                }
            }
            "active_camera" => {
                let active = editor.selected_camera_is_active();
                if editor.set_selected_camera_active(!active).is_ok() {
                    TapOutcome::Toggled(format!("active scene camera = {}", !active))
                } else {
                    TapOutcome::NoOp
                }
            }
            "camera_projection" => {
                let current = editor
                    .selected_object()
                    .and_then(|object| object.camera_settings)
                    .unwrap_or_default()
                    .projection;
                let next = match current {
                    CameraProjection::Perspective => "orthographic",
                    CameraProjection::Orthographic => "perspective",
                };
                if editor.set_selected_camera_projection(next).is_ok() {
                    TapOutcome::Cycled {
                        field: "camera_projection",
                        value: next.to_string(),
                    }
                } else {
                    TapOutcome::NoOp
                }
            }
            "camera_projection_value" => {
                let (decrease, increase) = ui.layout.stepper_button_rects(control.rect);
                let increasing = if increase.contains(x, y) {
                    true
                } else if decrease.contains(x, y) {
                    false
                } else {
                    return TapOutcome::NoOp;
                };
                match editor.step_selected_camera_projection_value(increasing) {
                    Ok(value) => {
                        let projection = editor
                            .selected_object()
                            .and_then(|object| object.camera_settings)
                            .unwrap_or_default()
                            .projection;
                        TapOutcome::CameraProjectionValueChanged {
                            property: match projection {
                                CameraProjection::Perspective => "vertical_fov_degrees",
                                CameraProjection::Orthographic => "orthographic_height",
                            },
                            value,
                        }
                    }
                    Err(_) => TapOutcome::NoOp,
                }
            }
            "physics_enabled" => {
                let v = !editor.selected_object().unwrap().physics.enabled;
                if editor.set_physics_flag("enabled", v).is_ok() {
                    TapOutcome::Toggled(format!("physics enabled = {v}"))
                } else {
                    TapOutcome::NoOp
                }
            }
            "light_type" => {
                let current = editor
                    .selected_object()
                    .unwrap()
                    .light
                    .as_ref()
                    .map(|l| match l.light_type {
                        engine_core::LightType::Directional => "directional",
                        engine_core::LightType::Point => "point",
                        engine_core::LightType::Spot => "spot",
                        engine_core::LightType::Ambient => "ambient",
                        engine_core::LightType::Hemisphere => "hemisphere",
                    })
                    .unwrap_or("directional");
                let values: Vec<&str> = LIGHT_TYPE_OPTIONS.iter().map(|o| o.value).collect();
                let next = cycle_option(&values, current);
                if editor.set_light_type(&next).is_ok() {
                    TapOutcome::Cycled {
                        field: "light_type",
                        value: next,
                    }
                } else {
                    TapOutcome::NoOp
                }
            }
            "material_kind" => {
                let current = match editor.selected_object().unwrap().material.kind {
                    MaterialKind::Pbr => "pbr",
                    MaterialKind::Unlit => "unlit",
                    MaterialKind::Emissive => "emissive",
                };
                let values: Vec<&str> = MATERIAL_KIND_OPTIONS.iter().map(|o| o.value).collect();
                let next = cycle_option(&values, current);
                if editor.set_material_kind(&next).is_ok() {
                    TapOutcome::Cycled {
                        field: "material_kind",
                        value: next,
                    }
                } else {
                    TapOutcome::NoOp
                }
            }
            id if id.starts_with("behaviour_") => {
                let name = &id["behaviour_".len()..];
                let obj = editor.selected_object().unwrap();
                let current = match name {
                    "platformer" => obj.behaviours.platformer,
                    "top_down_movement" => obj.behaviours.top_down_movement,
                    "draggable" => obj.behaviours.draggable,
                    "physics" => obj.behaviours.physics,
                    "tween" => obj.behaviours.tween,
                    "pathfinding" => obj.behaviours.pathfinding,
                    _ => return TapOutcome::NoOp,
                };
                if editor.set_behaviour(name, !current).is_ok() {
                    TapOutcome::Toggled(format!("behaviour {name} = {}", !current))
                } else {
                    TapOutcome::NoOp
                }
            }
            _ => TapOutcome::NoOp,
        };
    }
    TapOutcome::NoOp
}

fn cycle_event_field(editor: &mut EditorState, index: usize, field: &'static str) -> TapOutcome {
    let row = match editor.scene.events.get(index) {
        Some(r) => r.clone(),
        None => return TapOutcome::NoOp,
    };
    let (options, current) = match field {
        "when" => (
            WHEN_OPTIONS.iter().map(|o| o.value).collect::<Vec<_>>(),
            row.when.clone(),
        ),
        "condition" => (
            CONDITION_OPTIONS
                .iter()
                .map(|o| o.value)
                .collect::<Vec<_>>(),
            row.condition.clone(),
        ),
        _ => (
            ACTION_OPTIONS.iter().map(|o| o.value).collect::<Vec<_>>(),
            row.action.clone(),
        ),
    };
    let next = cycle_option(&options, &current);
    let mut new_row = row;
    match field {
        "when" => new_row.when = next.clone(),
        "condition" => new_row.condition = next.clone(),
        _ => new_row.action = next.clone(),
    }
    if editor.edit_event_row(index, new_row).is_ok() {
        TapOutcome::Cycled { field, value: next }
    } else {
        TapOutcome::NoOp
    }
}

// ---- GPU rendering (feature-gated) ---------------------------------

/// Colours for the Android UI chrome (linear RGBA).
pub mod colours {
    pub const TOP_BAR: [f32; 4] = [0.09, 0.10, 0.14, 1.0];
    pub const TAB_BAR: [f32; 4] = [0.09, 0.10, 0.14, 1.0];
    pub const TAB_ACTIVE: [f32; 4] = [0.20, 0.35, 0.65, 1.0];
    pub const TAB_INACTIVE: [f32; 4] = [0.13, 0.14, 0.19, 1.0];
    pub const ROW_EVEN: [f32; 4] = [0.12, 0.13, 0.18, 1.0];
    pub const ROW_ODD: [f32; 4] = [0.15, 0.16, 0.22, 1.0];
    pub const ROW_SELECTED: [f32; 4] = [0.20, 0.35, 0.65, 1.0];
    pub const CHECKBOX_ON: [f32; 4] = [0.15, 0.65, 0.35, 1.0];
    pub const CHECKBOX_OFF: [f32; 4] = [0.30, 0.31, 0.36, 1.0];
    pub const DROPDOWN: [f32; 4] = [0.25, 0.30, 0.55, 1.0];
    pub const MOD_ENABLED: [f32; 4] = [0.12, 0.35, 0.20, 1.0];
    pub const MOD_DISABLED: [f32; 4] = [0.20, 0.20, 0.22, 1.0];
    pub const PLACEHOLDER: [f32; 4] = [0.16, 0.16, 0.20, 1.0];
}

/// Build the UI-chrome overlay rects for the current panel.
/// (No text in v0.1 — rects only; see module docs.)
pub fn ui_overlay_rects(ui: &AndroidUiState, editor: &EditorState) -> Vec<PxRectColour> {
    let l = &ui.layout;
    let mut rects: Vec<PxRectColour> = vec![
        PxRectColour {
            rect: l.top_bar,
            colour: colours::TOP_BAR,
        },
        PxRectColour {
            rect: l.tab_bar,
            colour: colours::TAB_BAR,
        },
    ];
    for (i, tab) in l.tab_rects.iter().enumerate() {
        rects.push(PxRectColour {
            rect: *tab,
            colour: if AndroidPanel::ALL[i] == ui.panel {
                colours::TAB_ACTIVE
            } else {
                colours::TAB_INACTIVE
            },
        });
    }
    match ui.panel {
        // Viewport panels: the scene itself is rendered by the
        // renderer crate, not as overlay rects.
        AndroidPanel::Viewport2d | AndroidPanel::Viewport3d => {}
        AndroidPanel::Objects => {
            for (i, row) in l.object_rows(editor.scene.objects.len()).iter().enumerate() {
                let selected = editor
                    .selected_object()
                    .map(|o| o.id == editor.scene.objects[i].id)
                    .unwrap_or(false);
                rects.push(PxRectColour {
                    rect: *row,
                    colour: if selected {
                        colours::ROW_SELECTED
                    } else if i % 2 == 0 {
                        colours::ROW_EVEN
                    } else {
                        colours::ROW_ODD
                    },
                });
            }
        }
        AndroidPanel::Inspector => {
            if let Some(obj) = editor.selected_object() {
                for c in l.inspector_controls_for_camera(obj.kind == ObjectKind::Camera) {
                    let on = match c.id {
                        "visible" => obj.visible,
                        "physics_enabled" => obj.physics.enabled,
                        "auto_collider" => obj.auto_collider.enabled,
                        "active_camera" => editor.selected_camera_is_active(),
                        "behaviour_platformer" => obj.behaviours.platformer,
                        "behaviour_top_down_movement" => obj.behaviours.top_down_movement,
                        "behaviour_draggable" => obj.behaviours.draggable,
                        "behaviour_physics" => obj.behaviours.physics,
                        "behaviour_tween" => obj.behaviours.tween,
                        "behaviour_pathfinding" => obj.behaviours.pathfinding,
                        // AI gates read the editor state, not the object.
                        "ai_enabled" => editor.ai_assist.ai_enabled,
                        "ai_playtest" => editor.ai_assist.playtest_enabled,
                        "ai_balance" => editor.ai_assist.balance_enabled,
                        _ => false,
                    };
                    rects.push(PxRectColour {
                        rect: c.rect,
                        colour: match c.kind {
                            ControlKind::Checkbox => {
                                if on {
                                    colours::CHECKBOX_ON
                                } else {
                                    colours::CHECKBOX_OFF
                                }
                            }
                            ControlKind::Dropdown => colours::DROPDOWN,
                            ControlKind::Stepper => colours::DROPDOWN,
                        },
                    });
                    if c.id == "camera_projection" {
                        let settings = obj.camera_settings.unwrap_or_default();
                        let label = match settings.projection {
                            CameraProjection::Perspective => "PROJ: PERSPECTIVE",
                            CameraProjection::Orthographic => "PROJ: ORTHO",
                        };
                        let density = l.density;
                        android_chat_ui::push_text(
                            &mut rects,
                            label,
                            l.content.x + 8.0 * density,
                            c.rect.y + (c.rect.h - 10.0 * density) * 0.5,
                            (c.rect.x - l.content.x - 16.0 * density).max(0.0),
                            density,
                            [0.90, 0.92, 0.97, 1.0],
                        );
                    }
                    if c.id == "camera_projection_value" {
                        let settings = obj.camera_settings.unwrap_or_default();
                        let label = match settings.projection {
                            CameraProjection::Perspective => {
                                format!("FOV {:.1} DEG", settings.vertical_fov_degrees)
                            }
                            CameraProjection::Orthographic => {
                                format!("HEIGHT {:.2} U", settings.orthographic_height)
                            }
                        };
                        let density = l.density;
                        let (decrease, increase) = l.stepper_button_rects(c.rect);
                        for (button, glyph) in [(decrease, "-"), (increase, "+")] {
                            rects.push(PxRectColour {
                                rect: button,
                                colour: colours::DROPDOWN,
                            });
                            android_chat_ui::push_text(
                                &mut rects,
                                glyph,
                                button.x + (button.w - 6.0 * density) * 0.5,
                                button.y + (button.h - 10.0 * density) * 0.5,
                                button.w,
                                density,
                                [0.96, 0.97, 1.0, 1.0],
                            );
                        }
                        android_chat_ui::push_text(
                            &mut rects,
                            &label,
                            l.content.x + 8.0 * density,
                            c.rect.y + (c.rect.h - 10.0 * density) * 0.5,
                            (c.rect.x - l.content.x - 16.0 * density).max(0.0),
                            density,
                            [0.90, 0.92, 0.97, 1.0],
                        );
                    }
                }
            } else {
                // No selection: still draw the scene-level controls
                // (lighting quality + frame gen dropdowns, AI gate
                // checkboxes) so they stay usable.
                for c in l.inspector_controls() {
                    if c.id == "lighting_quality" || c.id == "frame_gen" {
                        rects.push(PxRectColour {
                            rect: c.rect,
                            colour: colours::DROPDOWN,
                        });
                    }
                    if c.id == "ai_enabled" || c.id == "ai_playtest" || c.id == "ai_balance" {
                        let on = match c.id {
                            "ai_enabled" => editor.ai_assist.ai_enabled,
                            "ai_playtest" => editor.ai_assist.playtest_enabled,
                            _ => editor.ai_assist.balance_enabled,
                        };
                        rects.push(PxRectColour {
                            rect: c.rect,
                            colour: if on {
                                colours::CHECKBOX_ON
                            } else {
                                colours::CHECKBOX_OFF
                            },
                        });
                    }
                }
            }
        }
        AndroidPanel::Events => {
            for (i, cells) in l
                .event_row_cells(editor.scene.events.len())
                .iter()
                .enumerate()
            {
                let enabled = editor.scene.events[i].enabled;
                for cell in [cells.when, cells.condition, cells.action] {
                    rects.push(PxRectColour {
                        rect: cell,
                        colour: colours::DROPDOWN,
                    });
                }
                rects.push(PxRectColour {
                    rect: cells.enabled,
                    colour: if enabled {
                        colours::CHECKBOX_ON
                    } else {
                        colours::CHECKBOX_OFF
                    },
                });
            }
        }
        AndroidPanel::Mods => {
            for (i, row) in l
                .mod_rows(editor.mods_panel.registry.entries.len())
                .iter()
                .enumerate()
            {
                let enabled = editor.mods_panel.registry.entries[i].manifest.enabled;
                rects.push(PxRectColour {
                    rect: *row,
                    colour: if enabled {
                        colours::MOD_ENABLED
                    } else {
                        colours::MOD_DISABLED
                    },
                });
            }
        }
        // Modeling panel: v0.1 draws a placeholder for the
        // content area (the search / RAG controls live in the
        // desktop shell; Android tap handling for them is a later
        // phase — the panel itself switches + syncs today).
        AndroidPanel::Modeling => {
            rects.push(PxRectColour {
                rect: l.content,
                colour: colours::PLACEHOLDER,
            });
        }
        AndroidPanel::Chat => {
            // Message rows (placeholder fills; the real message
            // count comes from the ChatSession, which the shell
            // owns — the layout reserves the rows).
            for row in l.chat_message_rows(3) {
                rects.push(PxRectColour {
                    rect: row,
                    colour: colours::ROW_EVEN,
                });
            }
            rects.push(PxRectColour {
                rect: l.chat_input_rect(),
                colour: colours::ROW_ODD,
            });
            rects.push(PxRectColour {
                rect: l.chat_send_rect(),
                colour: colours::TAB_ACTIVE,
            });
        }
        AndroidPanel::Bindings => {
            // Action rows are drawn by the shell from the
            // BindingsMenuState (not owned here); reserve the rows
            // so the panel is not empty when the state is absent.
            for row in l.binding_action_rows(8) {
                rects.push(PxRectColour {
                    rect: row,
                    colour: colours::ROW_EVEN,
                });
            }
        }
        AndroidPanel::Scripts => {
            // Run / Save / Close buttons are always drawn, then the
            // six debugger buttons.
            let (run, save, close) = l.script_button_row();
            rects.push(PxRectColour {
                rect: run,
                colour: colours::TAB_ACTIVE,
            });
            rects.push(PxRectColour {
                rect: save,
                colour: colours::DROPDOWN,
            });
            rects.push(PxRectColour {
                rect: close,
                colour: colours::ROW_ODD,
            });
            for (i, b) in l.script_debug_button_row().iter().enumerate() {
                rects.push(PxRectColour {
                    rect: *b,
                    colour: if i % 2 == 0 {
                        colours::DROPDOWN
                    } else {
                        colours::TAB_ACTIVE
                    },
                });
            }
            match editor.scripts_panel.open_script() {
                Some(open) => {
                    // A script is open: the editor area + the
                    // breakpoint gutter down its left edge (a set
                    // breakpoint reads as the active colour).
                    rects.push(PxRectColour {
                        rect: l.script_editor_rect(),
                        colour: colours::ROW_ODD,
                    });
                    let key = editor.scripts_panel.open_script_key().unwrap_or_default();
                    for (i, cell) in l
                        .script_breakpoint_gutter(open.contents.lines().count())
                        .iter()
                        .enumerate()
                    {
                        let set = editor.scripts_panel.has_breakpoint(&key, i + 1);
                        rects.push(PxRectColour {
                            rect: *cell,
                            colour: if set {
                                colours::TAB_ACTIVE
                            } else {
                                colours::ROW_EVEN
                            },
                        });
                    }
                }
                None => {
                    // List: one row per detected script; disabled
                    // scripts read as dimmed.
                    for (i, row) in l
                        .script_rows(editor.scripts_panel.entries().len())
                        .iter()
                        .enumerate()
                    {
                        let enabled = editor.scripts_panel.entries()[i].enabled;
                        rects.push(PxRectColour {
                            rect: *row,
                            colour: if enabled {
                                colours::ROW_EVEN
                            } else {
                                colours::MOD_DISABLED
                            },
                        });
                    }
                }
            }
        }
    }
    rects
}

/// One overlay rect with its colour.
#[derive(Debug, Clone, Copy)]
pub struct PxRectColour {
    pub rect: PxRect,
    pub colour: [f32; 4],
}

#[cfg(feature = "android-ui")]
fn script_draw_overlay(
    editor: &EditorState,
    visible: bool,
) -> anyhow::Result<Vec<renderer::vector_path::UiPath>> {
    const CUBIC_BEZIER_SEGMENTS: usize = 64;
    let max_coordinate = scripting::draw::MAX_SCRIPT_DRAW_COORDINATE;
    let clamp_coordinate = |value: f32| value.clamp(-max_coordinate, max_coordinate);
    let sample_cubic =
        |from: [f32; 2], control1: [f32; 2], control2: [f32; 2], to: [f32; 2], t: f32| {
            let u = 1.0 - t;
            let u2 = u * u;
            let t2 = t * t;
            [
                u2 * u * from[0]
                    + 3.0 * u2 * t * control1[0]
                    + 3.0 * u * t2 * control2[0]
                    + t2 * t * to[0],
                u2 * u * from[1]
                    + 3.0 * u2 * t * control1[1]
                    + 3.0 * u * t2 * control2[1]
                    + t2 * t * to[1],
            ]
        };
    let mut paths = Vec::new();
    if !visible {
        return Ok(paths);
    }
    for command in &editor.script_draw_commands {
        match command {
            scripting::ScriptDrawCommand::Rect {
                x,
                y,
                width,
                height,
                colour,
            } => paths.push(
                renderer::vector_path::UiPath::builder(*colour)
                    .move_to(*x, *y)
                    .line_to(*x + *width, *y)
                    .line_to(*x + *width, *y + *height)
                    .line_to(*x, *y + *height)
                    .close()
                    .build()?,
            ),
            scripting::ScriptDrawCommand::Circle {
                x,
                y,
                radius,
                colour,
            } => {
                const CIRCLE_KAPPA: f32 = 0.552_284_8;
                let point_on_circle = |dx: f32, dy: f32| [*x + dx * *radius, *y + dy * *radius];
                paths.push(
                    renderer::vector_path::UiPath::builder(*colour)
                        .move_to(point_on_circle(1.0, 0.0)[0], point_on_circle(1.0, 0.0)[1])
                        .cubic_to(
                            point_on_circle(1.0, CIRCLE_KAPPA),
                            point_on_circle(CIRCLE_KAPPA, 1.0),
                            point_on_circle(0.0, 1.0),
                        )
                        .cubic_to(
                            point_on_circle(-CIRCLE_KAPPA, 1.0),
                            point_on_circle(-1.0, CIRCLE_KAPPA),
                            point_on_circle(-1.0, 0.0),
                        )
                        .cubic_to(
                            point_on_circle(-1.0, -CIRCLE_KAPPA),
                            point_on_circle(-CIRCLE_KAPPA, -1.0),
                            point_on_circle(0.0, -1.0),
                        )
                        .cubic_to(
                            point_on_circle(CIRCLE_KAPPA, -1.0),
                            point_on_circle(1.0, -CIRCLE_KAPPA),
                            point_on_circle(1.0, 0.0),
                        )
                        .close()
                        .build()?,
                );
            }
            scripting::ScriptDrawCommand::Line {
                from,
                to,
                width,
                colour,
            } => {
                // A straight stroke is a filled quad here so rectangles and
                // lines remain in the exact order the script emitted them.
                let dx = to[0] - from[0];
                let dy = to[1] - from[1];
                let scale = dx.abs().max(dy.abs());
                let unit_length = (dx / scale).hypot(dy / scale);
                let half_width = *width * 0.5;
                let normal = [
                    -(dy / scale) / unit_length * half_width,
                    (dx / scale) / unit_length * half_width,
                ];
                let max_coordinate = scripting::draw::MAX_SCRIPT_DRAW_COORDINATE;
                let clamp_coordinate = |value: f32| value.clamp(-max_coordinate, max_coordinate);
                let point = |base: [f32; 2], direction: f32| {
                    [
                        clamp_coordinate(base[0] + normal[0] * direction),
                        clamp_coordinate(base[1] + normal[1] * direction),
                    ]
                };
                let [ax, ay] = point(*from, 1.0);
                let [bx, by] = point(*to, 1.0);
                let [cx, cy] = point(*to, -1.0);
                let [dx, dy] = point(*from, -1.0);
                paths.push(
                    renderer::vector_path::UiPath::builder(*colour)
                        .move_to(ax, ay)
                        .line_to(bx, by)
                        .line_to(cx, cy)
                        .line_to(dx, dy)
                        .close()
                        .build()?,
                );
            }
            scripting::ScriptDrawCommand::CubicBezier {
                from,
                control1,
                control2,
                to,
                width,
                colour,
            } => {
                // Build one filled outline from samples of the cubic stroke.
                // Keeping it in the same UiPath vector as rectangles/lines
                // preserves script emission order on the Android overlay.
                let half_width = *width * 0.5;
                let samples: Vec<[f32; 2]> = (0..=CUBIC_BEZIER_SEGMENTS)
                    .map(|index| {
                        sample_cubic(
                            *from,
                            *control1,
                            *control2,
                            *to,
                            index as f32 / CUBIC_BEZIER_SEGMENTS as f32,
                        )
                    })
                    .collect();
                let mut left = Vec::with_capacity(samples.len());
                let mut right = Vec::with_capacity(samples.len());
                for (index, sample) in samples.iter().enumerate() {
                    let t = index as f32 / CUBIC_BEZIER_SEGMENTS as f32;
                    let u = 1.0 - t;
                    let mut tangent = [
                        3.0 * u * u * (control1[0] - from[0])
                            + 6.0 * u * t * (control2[0] - control1[0])
                            + 3.0 * t * t * (to[0] - control2[0]),
                        3.0 * u * u * (control1[1] - from[1])
                            + 6.0 * u * t * (control2[1] - control1[1])
                            + 3.0 * t * t * (to[1] - control2[1]),
                    ];
                    let mut tangent_length = tangent[0].hypot(tangent[1]);
                    if tangent_length <= f32::EPSILON {
                        let previous = samples[index.saturating_sub(1)];
                        let next = samples[(index + 1).min(samples.len() - 1)];
                        tangent = [next[0] - previous[0], next[1] - previous[1]];
                        tangent_length = tangent[0].hypot(tangent[1]);
                    }
                    if tangent_length <= f32::EPSILON {
                        tangent = [1.0, 0.0];
                        tangent_length = 1.0;
                    }
                    let normal = [
                        -tangent[1] / tangent_length * half_width,
                        tangent[0] / tangent_length * half_width,
                    ];
                    left.push([
                        clamp_coordinate(sample[0] + normal[0]),
                        clamp_coordinate(sample[1] + normal[1]),
                    ]);
                    right.push([
                        clamp_coordinate(sample[0] - normal[0]),
                        clamp_coordinate(sample[1] - normal[1]),
                    ]);
                }
                let mut builder =
                    renderer::vector_path::UiPath::builder(*colour).move_to(left[0][0], left[0][1]);
                for point in left.iter().skip(1) {
                    builder = builder.line_to(point[0], point[1]);
                }
                for point in right.iter().rev() {
                    builder = builder.line_to(point[0], point[1]);
                }
                paths.push(builder.close().build()?);
            }
        }
    }
    Ok(paths)
}

/// Render one Android UI frame headlessly: the scene (wgpu, via the
/// `renderer` crate) with the UI chrome drawn on top as overlay
/// rects. Requires the `android-ui` cargo feature.
///
/// The scene is rendered at the full screen size behind the panels;
/// panel rects are opaque, so the visible scene area is the Scene
/// panel's content rect.
#[cfg(feature = "android-ui")]
pub fn render_android_frame(
    renderer: &renderer::Renderer,
    ui: &AndroidUiState,
    editor: &EditorState,
) -> anyhow::Result<Vec<u8>> {
    let w = ui.layout.screen_w as u32;
    let h = ui.layout.screen_h as u32;
    let paths = script_draw_overlay(
        editor,
        matches!(
            ui.panel,
            AndroidPanel::Viewport2d | AndroidPanel::Viewport3d
        ),
    )?;
    let rects: Vec<renderer::UiRect> = ui_overlay_rects(ui, editor)
        .iter()
        .map(|r| renderer::UiRect::new(r.rect.x, r.rect.y, r.rect.w, r.rect.h, r.colour))
        .collect();
    renderer.render_to_image_with_paths_under_overlay(&editor.scene, w, h, &rects, &paths, &[])
}

/// Present one Android UI frame to a surface: the same scene + UI
/// chrome as [`render_android_frame`], but rendered straight into
/// the presenter's swapchain instead of read back as pixels.
/// Returns `Ok(true)` when a frame was presented (present count
/// advanced by exactly one), `Ok(false)` when the frame was skipped
/// (surface timeout/occluded — retry on the next frame). Requires
/// the `android-ui` cargo feature.
#[cfg(feature = "android-ui")]
pub fn present_android_frame(
    renderer: &renderer::Renderer,
    presenter: &mut renderer::Presenter,
    ui: &AndroidUiState,
    editor: &EditorState,
) -> anyhow::Result<bool> {
    let paths = script_draw_overlay(
        editor,
        matches!(
            ui.panel,
            AndroidPanel::Viewport2d | AndroidPanel::Viewport3d
        ),
    )?;
    let rects: Vec<renderer::UiRect> = ui_overlay_rects(ui, editor)
        .iter()
        .map(|r| renderer::UiRect::new(r.rect.x, r.rect.y, r.rect.w, r.rect.h, r.colour))
        .collect();
    renderer.render_presented_with_paths_under_overlay(
        presenter,
        &editor.scene,
        &rects,
        &paths,
        &[],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::example_scene;

    fn editor() -> EditorState {
        EditorState::new(example_scene())
    }

    fn ui() -> AndroidUiState {
        // 360x640dp phone at density 2.0 (720x1280 px).
        AndroidUiState::new(720.0, 1280.0, 2.0)
    }

    #[test]
    fn all_chrome_and_tabs_meet_44dp_minimum() {
        for (w, h, d) in [
            (720.0, 1280.0, 2.0),
            (1080.0, 2400.0, 3.0),
            (360.0, 640.0, 1.0),
            (1920.0, 1080.0, 1.0),
        ] {
            let l = AndroidLayout::compute(w, h, d);
            assert!(l.top_bar.h >= l.min_tap_px(), "top bar {w}x{h}@{d}");
            assert!(l.tab_bar.h >= l.min_tap_px(), "tab bar {w}x{h}@{d}");
            for tab in l.tab_rects {
                assert!(tab.w >= l.min_tap_px(), "tab width {w}x{h}@{d}");
                assert!(tab.h >= l.min_tap_px(), "tab height {w}x{h}@{d}");
            }
            for row in l.object_rows(3) {
                assert!(row.h >= l.min_tap_px(), "list row {w}x{h}@{d}");
            }
            for c in l.inspector_controls() {
                assert!(c.rect.h >= l.min_tap_px(), "control {} {w}x{h}@{d}", c.id);
                assert!(c.rect.w >= l.min_tap_px(), "control {} {w}x{h}@{d}", c.id);
            }
        }
    }

    #[test]
    fn tab_bar_switches_panels() {
        let mut u = ui();
        let mut ed = editor();
        assert_eq!(u.panel, AndroidPanel::Viewport2d);
        // Tap the Events tab (index 4).
        let (x, y) = u.layout.tab_rects[4].center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::PanelSwitched(AndroidPanel::Events)
        );
        assert_eq!(u.panel, AndroidPanel::Events);
        // Tap the Mods tab (index 5).
        let (x, y) = u.layout.tab_rects[5].center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::PanelSwitched(AndroidPanel::Mods)
        );
    }

    #[test]
    fn tab_bar_syncs_editor_tabs_and_preserves_state() {
        // Tapping a viewport / Modeling tab switches the EDITOR
        // tab too (same EditorState::tabs the desktop shell
        // shows), and each tab keeps its own viewport state.
        let mut u = ui();
        let mut ed = editor();
        assert_eq!(ed.active_tab(), crate::tabs::EditorTab::Viewport2d);
        ed.tabs.viewport_2d.pan_by(30.0, 40.0);
        ed.tabs.viewport_2d.zoom_in();
        // Tap the 3D View tab (index 1).
        let (x, y) = u.layout.tab_rects[1].center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::PanelSwitched(AndroidPanel::Viewport3d)
        );
        assert_eq!(ed.active_tab(), crate::tabs::EditorTab::Viewport3d);
        ed.tabs.viewport_3d.orbit_by(20.0, 10.0);
        // Tap the Modeling tab (index 6).
        let (x, y) = u.layout.tab_rects[6].center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::PanelSwitched(AndroidPanel::Modeling)
        );
        assert_eq!(ed.active_tab(), crate::tabs::EditorTab::Modeling);
        ed.tabs.modeling.query = "goblin".to_string();
        // Back to 2D: pan + zoom are exactly as left.
        let (x, y) = u.layout.tab_rects[0].center();
        handle_tap(&mut u, &mut ed, x, y);
        assert_eq!(ed.active_tab(), crate::tabs::EditorTab::Viewport2d);
        assert_eq!(
            (ed.tabs.viewport_2d.pan_x, ed.tabs.viewport_2d.pan_y),
            (30.0, 40.0)
        );
        assert_eq!(ed.tabs.viewport_2d.zoom, 1.25);
        // And the 3D orbit + Modeling query survived too.
        assert_eq!(ed.tabs.viewport_3d.yaw_deg, 65.0);
        assert_eq!(ed.tabs.modeling.query, "goblin");
    }

    #[test]
    fn tap_object_row_selects_object() {
        let mut u = ui();
        let mut ed = editor();
        u.switch_panel(AndroidPanel::Objects);
        let rows = u.layout.object_rows(ed.scene.objects.len());
        assert_eq!(rows.len(), 2);
        let (x, y) = rows[1].center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::ObjectSelected("obj-tree".to_string())
        );
        assert_eq!(ed.selected_object().unwrap().id, "obj-tree");
    }

    #[test]
    fn tap_inspector_checkbox_toggles_visibility() {
        let mut u = ui();
        let mut ed = editor();
        ed.select_object(Some("obj-coin")).unwrap();
        u.switch_panel(AndroidPanel::Inspector);
        let control = u
            .layout
            .inspector_controls()
            .into_iter()
            .find(|c| c.id == "visible")
            .unwrap();
        let (x, y) = control.rect.center();
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Toggled(_)
        ));
        assert!(!ed.selected_object().unwrap().visible);
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Toggled(_)
        ));
        assert!(ed.selected_object().unwrap().visible);
    }

    #[test]
    fn tap_inspector_dropdown_cycles_kind() {
        let mut u = ui();
        let mut ed = editor();
        ed.select_object(Some("obj-coin")).unwrap();
        u.switch_panel(AndroidPanel::Inspector);
        let control = u
            .layout
            .inspector_controls()
            .into_iter()
            .find(|c| c.id == "kind")
            .unwrap();
        let (x, y) = control.rect.center();
        // Coin starts as sprite_2d; next in KIND_OPTIONS is model_3d.
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "kind",
                value: "model_3d".to_string()
            }
        );
        assert_eq!(ed.selected_object().unwrap().kind, ObjectKind::Model3d);
    }

    #[test]
    fn tap_camera_inspector_selects_and_clears_active_scene_camera() {
        let mut u = ui();
        let mut ed = editor();
        ed.add_object(engine_core::GameObject::camera_object(
            "camera-1", "Camera 1",
        ))
        .unwrap();
        ed.select_object(Some("camera-1")).unwrap();
        u.switch_panel(AndroidPanel::Inspector);

        let control = u
            .layout
            .inspector_controls_for_camera(true)
            .into_iter()
            .find(|control| control.id == "active_camera")
            .unwrap();
        let (x, y) = control.rect.center();
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Toggled(_)
        ));
        assert_eq!(ed.scene.active_camera_id.as_deref(), Some("camera-1"));
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Toggled(_)
        ));
        assert_eq!(ed.scene.active_camera_id, None);
        assert!(!u
            .layout
            .inspector_controls_for_camera(false)
            .iter()
            .any(|control| control.id == "active_camera"));
    }

    #[test]
    fn tap_camera_inspector_cycles_projection_and_hides_control_for_other_objects() {
        let mut u = ui();
        let mut ed = editor();
        ed.add_object(engine_core::GameObject::camera_object(
            "camera-1", "Camera 1",
        ))
        .unwrap();
        ed.select_object(Some("camera-1")).unwrap();
        u.switch_panel(AndroidPanel::Inspector);

        let control = u
            .layout
            .inspector_controls_for_camera(true)
            .into_iter()
            .find(|control| control.id == "camera_projection")
            .unwrap();
        let (x, y) = control.rect.center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "camera_projection",
                value: "orthographic".to_string(),
            }
        );
        assert_eq!(
            ed.selected_object()
                .unwrap()
                .camera_settings
                .unwrap()
                .projection,
            CameraProjection::Orthographic
        );
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "camera_projection",
                value,
            } if value == "perspective"
        ));

        let value_control = u
            .layout
            .inspector_controls_for_camera(true)
            .into_iter()
            .find(|control| control.id == "camera_projection_value")
            .unwrap();
        let (decrease, increase) = u.layout.stepper_button_rects(value_control.rect);
        assert!(decrease.w >= MIN_TAP_TARGET_DP * u.layout.density);
        assert!(increase.w >= MIN_TAP_TARGET_DP * u.layout.density);
        assert!(decrease.h >= MIN_TAP_TARGET_DP * u.layout.density);
        assert!(increase.h >= MIN_TAP_TARGET_DP * u.layout.density);
        let (x, y) = increase.center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::CameraProjectionValueChanged {
                property: "vertical_fov_degrees",
                value: 60.0,
            }
        );
        let (x, y) = decrease.center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::CameraProjectionValueChanged {
                property: "vertical_fov_degrees",
                value: 55.0,
            }
        );

        let projection_control = u
            .layout
            .inspector_controls_for_camera(true)
            .into_iter()
            .find(|control| control.id == "camera_projection")
            .unwrap();
        let (x, y) = projection_control.rect.center();
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "camera_projection",
                value,
            } if value == "orthographic"
        ));
        let (x, y) = increase.center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::CameraProjectionValueChanged {
                property: "orthographic_height",
                value: 11.0,
            }
        );
        let settings = ed.selected_object().unwrap().camera_settings.unwrap();
        assert_eq!(settings.vertical_fov_degrees, 55.0);
        assert_eq!(settings.orthographic_height, 11.0);
        let overlay = ui_overlay_rects(&u, &ed);
        let label_colour = [0.90, 0.92, 0.97, 1.0];
        assert!(overlay.iter().any(|item| {
            item.rect.x >= u.layout.content.x + 8.0 * u.layout.density
                && item.rect.x < value_control.rect.x
                && item.rect.y >= value_control.rect.y
                && item.rect.y < value_control.rect.y + value_control.rect.h
                && item.colour == label_colour
        }));
        for button in [decrease, increase] {
            assert!(overlay.iter().any(|item| {
                item.rect.x == button.x
                    && item.rect.y == button.y
                    && item.rect.w == button.w
                    && item.rect.h == button.h
                    && item.colour == colours::DROPDOWN
            }));
        }

        ed.select_object(Some("obj-coin")).unwrap();
        assert!(!u
            .layout
            .inspector_controls_for_camera(false)
            .iter()
            .any(|control| control.id == "camera_projection"));
        assert!(!u
            .layout
            .inspector_controls_for_camera(false)
            .iter()
            .any(|control| control.id == "camera_projection_value"));
    }

    #[test]
    fn tap_inspector_light_dropdown_attaches_and_cycles() {
        let mut u = ui();
        let mut ed = editor();
        ed.select_object(Some("obj-coin")).unwrap();
        assert!(ed.selected_object().unwrap().light.is_none());
        u.switch_panel(AndroidPanel::Inspector);
        let control = u
            .layout
            .inspector_controls()
            .into_iter()
            .find(|c| c.id == "light_type")
            .unwrap();
        let (x, y) = control.rect.center();
        // No light yet: cycling from the default attaches a directional
        // light, then the next tap cycles to point.
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "light_type",
                value: "point".to_string()
            }
        );
        assert_eq!(
            ed.selected_object()
                .unwrap()
                .light
                .as_ref()
                .unwrap()
                .light_type,
            engine_core::LightType::Point
        );
    }

    #[test]
    fn tap_event_cells_cycle_fields_and_toggle() {
        let mut u = ui();
        let mut ed = editor();
        u.switch_panel(AndroidPanel::Events);
        let cells = u.layout.event_row_cells(ed.scene.events.len());
        assert_eq!(cells.len(), 1);
        // When starts "on_collision" -> next is "on_key_press".
        let (x, y) = cells[0].when.center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "when",
                value: "on_key_press".to_string()
            }
        );
        assert_eq!(ed.scene.events[0].when, "on_key_press");
        // Enabled checkbox toggles.
        let (x, y) = cells[0].enabled.center();
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Toggled(_)
        ));
        assert!(!ed.scene.events[0].enabled);
    }

    #[test]
    fn tap_mods_row_toggles_json_mod() {
        let mut u = ui();
        let mut ed = EditorState::with_mod_roots(example_scene(), vec![]);
        // Inject a JSON mod directly (no folders on disk in this test).
        let manifest = engine_core::mods::ModManifest {
            name: "Coin Pack".to_string(),
            version: "1.0.0".to_string(),
            engine_version: engine_core::mods::ENGINE_VERSION.to_string(),
            kind: engine_core::mods::ModKind::Mod,
            source: engine_core::mods::ModSource::Json,
            entry_point: None,
            library: None,
            permissions: vec![],
            description: String::new(),
            enabled: true,
        };
        ed.mods_panel.registry.add(engine_core::mods::ModEntry {
            manifest,
            folder: "mods".to_string(),
            path: "mods/coin-pack".to_string(),
        });
        u.switch_panel(AndroidPanel::Mods);
        let rows = u.layout.mod_rows(ed.mods_panel.registry.entries.len());
        let (x, y) = rows[0].center();
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Toggled(_)
        ));
        assert!(!ed.mods_panel.registry.entries[0].manifest.enabled);
    }

    #[test]
    fn tap_mods_row_native_mod_needs_confirmation() {
        let mut u = ui();
        let mut ed = EditorState::with_mod_roots(example_scene(), vec![]);
        let manifest = engine_core::mods::ModManifest {
            name: "Cool DLL".to_string(),
            version: "1.0.0".to_string(),
            engine_version: engine_core::mods::ENGINE_VERSION.to_string(),
            kind: engine_core::mods::ModKind::Mod,
            source: engine_core::mods::ModSource::Native,
            entry_point: Some("stanbeyond_register".to_string()),
            library: Some("cool.dll".to_string()),
            permissions: vec![],
            description: String::new(),
            enabled: false,
        };
        ed.mods_panel.registry.add(engine_core::mods::ModEntry {
            manifest,
            folder: "mods".to_string(),
            path: "mods/cool".to_string(),
        });
        u.switch_panel(AndroidPanel::Mods);
        let rows = u.layout.mod_rows(ed.mods_panel.registry.entries.len());
        let (x, y) = rows[0].center();
        match handle_tap(&mut u, &mut ed, x, y) {
            TapOutcome::NeedsNativeConfirmation { name, warning } => {
                assert_eq!(name, "Cool DLL");
                assert!(warning.contains("TRUSTED CODE WARNING"));
            }
            other => panic!("expected NeedsNativeConfirmation, got {other:?}"),
        }
        assert!(!ed.mods_panel.registry.entries[0].manifest.enabled);
    }

    #[test]
    fn tap_on_empty_area_is_noop() {
        let mut u = ui();
        let mut ed = editor();
        u.switch_panel(AndroidPanel::Objects);
        // Below the two object rows, inside content: no-op.
        let y = u.layout.content.y + 500.0;
        assert_eq!(handle_tap(&mut u, &mut ed, 10.0, y), TapOutcome::NoOp);
        // Viewport panel tap is a no-op in v0.1.
        u.switch_panel(AndroidPanel::Viewport2d);
        assert_eq!(handle_tap(&mut u, &mut ed, 360.0, 640.0), TapOutcome::NoOp);
    }

    #[test]
    fn inspector_without_selection_is_noop() {
        let mut u = ui();
        let mut ed = editor();
        u.switch_panel(AndroidPanel::Inspector);
        let control = u
            .layout
            .inspector_controls()
            .into_iter()
            .find(|c| c.id == "visible")
            .unwrap();
        let (x, y) = control.rect.center();
        assert_eq!(handle_tap(&mut u, &mut ed, x, y), TapOutcome::NoOp);
    }

    #[test]
    fn overlay_rects_cover_chrome_and_rows() {
        let mut u = ui();
        let mut ed = editor();
        ed.select_object(Some("obj-coin")).unwrap();
        u.switch_panel(AndroidPanel::Inspector);
        let rects = ui_overlay_rects(&u, &ed);
        // top bar + tab bar + 10 tabs + 18 inspector controls
        // (visible, kind, 6 behaviours, physics, light type,
        // material kind, auto collider, collider kind, lighting
        // quality, frame gen, AI master, AI playtester, AI balancer).
        assert_eq!(rects.len(), 2 + 10 + 18);
        assert!(rects.iter().any(|r| r.colour == colours::TAB_ACTIVE));
        // Objects panel: rows for 2 objects.
        u.switch_panel(AndroidPanel::Objects);
        let rects = ui_overlay_rects(&u, &ed);
        assert_eq!(rects.len(), 2 + 10 + 2);
    }

    #[test]
    fn ten_tabs_still_meet_44dp_minimum() {
        // 10 tabs in one row would be 36dp on a 360dp phone, so the
        // bar wraps to two rows (5 + 5: 72dp each).
        let l = AndroidLayout::compute(360.0, 640.0, 1.0);
        assert_eq!(l.tab_rects.len(), 10);
        assert_eq!(l.tab_rows, 2);
        for tab in l.tab_rects {
            assert!(tab.w >= l.min_tap_px(), "tab width {}", tab.w);
            assert!(tab.h >= l.min_tap_px(), "tab height {}", tab.h);
        }
        assert_eq!(AndroidPanel::ALL.len(), 10);
        // Wide screens keep one row.
        let wide = AndroidLayout::compute(1280.0, 800.0, 1.0);
        assert_eq!(wide.tab_rows, 1);
        for tab in wide.tab_rects {
            assert!(tab.w >= wide.min_tap_px(), "wide tab width {}", tab.w);
        }
    }

    #[test]
    fn inspector_ai_toggles_need_both_gates() {
        // The three AI checkboxes live in the Inspector as
        // scene-level controls (no object selected needed).
        // Flipping the master on alone enables neither feature;
        // flipping a sub-flag on alone enables nothing either.
        let mut u = ui();
        let mut ed = editor();
        assert!(!ed.ai_assist.playtest_on());
        u.switch_panel(AndroidPanel::Inspector);
        let tap = |u: &mut AndroidUiState, ed: &mut EditorState, id: &str| {
            let c = u
                .layout
                .inspector_controls()
                .into_iter()
                .find(|c| c.id == id)
                .unwrap();
            let (x, y) = c.rect.center();
            handle_tap(u, ed, x, y)
        };
        // Playtester checkbox on, master off: still off.
        assert_eq!(
            tap(&mut u, &mut ed, "ai_playtest"),
            TapOutcome::Toggled(
                "AI playtester = true (on only with the master switch)".to_string()
            )
        );
        assert!(ed.ai_assist.playtest_enabled);
        assert!(!ed.ai_assist.playtest_on());
        // Master on: now the playtester is on.
        assert_eq!(
            tap(&mut u, &mut ed, "ai_enabled"),
            TapOutcome::Toggled("AI master = true".to_string())
        );
        assert!(ed.ai_assist.playtest_on());
        assert!(!ed.ai_assist.balance_on());
        // Balancer on too: both features on.
        tap(&mut u, &mut ed, "ai_balance");
        assert!(ed.ai_assist.balance_on());
        // Master off again: everything off, sub-flags remembered.
        tap(&mut u, &mut ed, "ai_enabled");
        assert!(!ed.ai_assist.playtest_on());
        assert!(!ed.ai_assist.balance_on());
    }

    #[test]
    fn tap_chat_send_requests_send() {
        let mut u = ui();
        let mut ed = editor();
        u.switch_panel(AndroidPanel::Chat);
        let (x, y) = u.layout.chat_send_rect().center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::ChatSendRequested
        );
        // Tapping a message row does nothing in v0.1.
        let rows = u.layout.chat_message_rows(3);
        let (x, y) = rows[0].center();
        assert_eq!(handle_tap(&mut u, &mut ed, x, y), TapOutcome::NoOp);
        // The input field is >= 44dp tall.
        assert!(u.layout.chat_input_rect().h >= u.layout.min_tap_px());
        assert!(u.layout.chat_send_rect().h >= u.layout.min_tap_px());
        assert!(u.layout.chat_send_rect().w >= u.layout.min_tap_px());
    }

    #[test]
    fn chat_input_is_three_rows_and_clears_the_message_rows() {
        let u = ui();
        let row_h = LIST_ROW_DP * u.layout.density;
        // 3 rows tall, same height as the Send button, bottomed
        // on the content area.
        assert_eq!(u.layout.chat_input_rect().h, 3.0 * row_h);
        assert_eq!(u.layout.chat_send_rect().h, 3.0 * row_h);
        assert_eq!(u.layout.chat_send_rect().y, u.layout.chat_input_rect().y);
        assert_eq!(
            u.layout.chat_input_rect().y + u.layout.chat_input_rect().h,
            u.layout.content.y + u.layout.content.h
        );
        // The 3 message rows above do not overlap the input: on
        // this 360x640dp phone the content is 472dp, 3 message
        // rows (144dp) + 3 input rows (144dp) = 288dp.
        let rows = u.layout.chat_message_rows(3);
        let last = rows.last().unwrap();
        assert!(last.y + last.h <= u.layout.chat_input_rect().y);
    }

    #[test]
    fn tap_inspector_auto_collider_and_collider_dropdown() {
        // NOTE: 15 inspector rows need 720dp; use a tall phone
        // (360x960dp) so every control sits above the tab bar. On
        // a short 640dp phone the bottom rows overlap the tab bar
        // (which wins the hit-test) — the inspector does not scroll
        // in v0.1; see README.
        let mut u = AndroidUiState::new(720.0, 1920.0, 2.0);
        let mut ed = editor();
        ed.select_object(Some("obj-tree")).unwrap();
        // The tree is a Model3d with no mesh info: the engine picks
        // Box on placement; auto is on by default.
        assert!(ed.selected_object().unwrap().auto_collider.enabled);
        u.switch_panel(AndroidPanel::Inspector);
        let controls = u.layout.inspector_controls();
        let auto = controls.iter().find(|c| c.id == "auto_collider").unwrap();
        let (x, y) = auto.rect.center();
        assert!(matches!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Toggled(_)
        ));
        assert!(!ed.selected_object().unwrap().auto_collider.enabled);
        // Collider dropdown: no override yet, so the first cycle
        // moves "auto" -> "box" and sets the manual override.
        let kind = controls.iter().find(|c| c.id == "collider_kind").unwrap();
        let (x, y) = kind.rect.center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "collider_kind",
                value: "box".to_string()
            }
        );
        assert_eq!(
            ed.selected_object().unwrap().auto_collider.manual_override,
            Some(engine_core::ColliderKind::Box)
        );
        assert_eq!(
            ed.collider_effective(),
            Some(engine_core::ColliderKind::Box)
        );
    }

    #[test]
    fn tap_inspector_quality_and_frame_gen_dropdowns() {
        // Tall phone (see the auto-collider test): the quality /
        // frame-gen rows are 13 and 14 of 15.
        let mut u = AndroidUiState::new(720.0, 1920.0, 2.0);
        let mut ed = editor();
        u.switch_panel(AndroidPanel::Inspector);
        let controls = u.layout.inspector_controls();
        // Scene-level: work with NO object selected.
        assert!(ed.selected_object().is_none());
        let quality = controls
            .iter()
            .find(|c| c.id == "lighting_quality")
            .unwrap();
        let (x, y) = quality.rect.center();
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "lighting_quality",
                value: "raster".to_string()
            }
        );
        assert_eq!(ed.scene.lighting_quality, engine_core::QualityMode::Raster);
        let fg = controls.iter().find(|c| c.id == "frame_gen").unwrap();
        let (x, y) = fg.rect.center();
        // FRAME_GEN_MODE_OPTIONS is [off, auto, fsr, dlss]; the
        // scene default is Auto, so the first cycle lands on FSR.
        assert_eq!(
            handle_tap(&mut u, &mut ed, x, y),
            TapOutcome::Cycled {
                field: "frame_gen",
                value: "fsr".to_string()
            }
        );
        assert_eq!(ed.scene.frame_gen, engine_core::FrameGenMode::Fsr);
    }

    #[test]
    fn bindings_tab_select_remap_capture() {
        use crate::bindings::BindingsMenuState;
        let mut u = ui();
        let mut ed = editor();
        let mut bindings =
            BindingsMenuState::from_project_desktop(&engine_core::Project::new("Test"));
        u.switch_panel(AndroidPanel::Bindings);
        // Plain handle_tap has no bindings state: no-op.
        let rows = u.layout.binding_action_rows(bindings.actions().len());
        let (x, y) = rows[4].center();
        assert_eq!(handle_tap(&mut u, &mut ed, x, y), TapOutcome::NoOp);
        // With bindings: first tap selects "jump" (action index 4).
        assert_eq!(
            handle_tap_with_bindings(&mut u, &mut ed, &mut bindings, x, y),
            TapOutcome::BindingSelected("jump".to_string())
        );
        // Second tap on the same row starts listening.
        assert_eq!(
            handle_tap_with_bindings(&mut u, &mut ed, &mut bindings, x, y),
            TapOutcome::BindingRemapStarted("jump".to_string())
        );
        assert!(bindings.is_listening());
        // Tap the first input chip (W) to capture it.
        let chips = u
            .layout
            .binding_input_chips(bindings.actions().len(), bindings.available_inputs().len());
        let (x, y) = chips[0].center();
        assert_eq!(
            handle_tap_with_bindings(&mut u, &mut ed, &mut bindings, x, y),
            TapOutcome::BindingCaptured {
                action: "jump".to_string(),
                input: "W".to_string()
            }
        );
        assert!(!bindings.is_listening());
        assert_eq!(bindings.bindings_for("jump").len(), 1);
        assert_eq!(
            bindings.bindings_for("jump")[0].input,
            input::InputCode::Key("W".into())
        );
    }

    #[cfg(feature = "android-ui")]
    #[test]
    fn android_frame_renders_with_chrome() {
        let renderer = renderer::Renderer::new().unwrap();
        let mut u = ui();
        let mut ed = editor();
        u.switch_panel(AndroidPanel::Objects);
        let px = render_android_frame(&renderer, &u, &ed).unwrap();
        assert_eq!(px.len(), 720 * 1280 * 4);
        // Top bar is dark slate TOP_BAR [0.09, 0.10, 0.14] linear,
        // which the sRGB target stores as approx (84, 89, 105).
        // It must differ from the scene background (approx (89, 97, 118)).
        let top = [px[0], px[1], px[2]];
        assert!(
            (70..=100).contains(&top[0])
                && (75..=105).contains(&top[1])
                && (90..=120).contains(&top[2]),
            "top bar should be dark slate ~(84, 89, 105), got {top:?}"
        );
        // Bottom tab bar: the bottom row (row 1, tabs 5-9) is at
        // y 1168..1280 on this 2-row phone. Tab 5 (Mods, x 0..144)
        // is inactive here, so the pixel is TAB_INACTIVE
        // [0.13, 0.14, 0.19] linear -> ~(101, 105, 121).
        let i = (1279 * 720 + 10) * 4;
        let bottom = [px[i], px[i + 1], px[i + 2]];
        assert!(
            (90..=115).contains(&bottom[0])
                && (95..=118).contains(&bottom[1])
                && (110..=135).contains(&bottom[2]),
            "inactive tab should be ~(101, 105, 121), got {bottom:?}"
        );
        // The active tab (Objects, index 2, row 0, x 288..432,
        // y 1056..1168 with the 2-row bar) is TAB_ACTIVE
        // [0.20, 0.35, 0.65] linear -> ~(123, 160, 211).
        let j = (1112 * 720 + 360) * 4;
        let active = [px[j], px[j + 1], px[j + 2]];
        assert!(
            (110..=140).contains(&active[0])
                && (145..=175).contains(&active[1])
                && (195..=225).contains(&active[2]),
            "active tab should be ~(123, 160, 211), got {active:?}"
        );
    }

    #[cfg(feature = "android-ui")]
    #[test]
    fn script_draw_overlay_keeps_mixed_command_order_and_hides_outside_viewports() {
        let mut ed = editor();
        ed.script_draw_commands = vec![
            scripting::ScriptDrawCommand::Rect {
                x: 10.0,
                y: 10.0,
                width: 20.0,
                height: 20.0,
                colour: [1.0, 0.0, 0.0, 1.0],
            },
            scripting::ScriptDrawCommand::Circle {
                x: 60.0,
                y: 40.0,
                radius: 12.0,
                colour: [1.0, 0.0, 1.0, 1.0],
            },
            scripting::ScriptDrawCommand::Line {
                from: [0.0, 20.0],
                to: [40.0, 20.0],
                width: 4.0,
                colour: [0.0, 1.0, 0.0, 1.0],
            },
            scripting::ScriptDrawCommand::CubicBezier {
                from: [0.0, 40.0],
                control1: [10.0, 20.0],
                control2: [30.0, 60.0],
                to: [40.0, 40.0],
                width: 3.0,
                colour: [1.0, 1.0, 0.0, 1.0],
            },
            scripting::ScriptDrawCommand::Rect {
                x: 20.0,
                y: 10.0,
                width: 20.0,
                height: 20.0,
                colour: [0.0, 0.0, 1.0, 1.0],
            },
        ];

        let paths = script_draw_overlay(&ed, true).unwrap();
        assert_eq!(
            paths.iter().map(|path| path.colour()).collect::<Vec<_>>(),
            vec![
                [1.0, 0.0, 0.0, 1.0],
                [1.0, 0.0, 1.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [1.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
            ]
        );
        assert!(script_draw_overlay(&ed, false).unwrap().is_empty());
    }

    #[test]
    fn scripts_tab_open_run_save_close() {
        use crate::script_panel::ScriptPanelState;
        // A temp scripts folder with one Lua script that creates
        // an object.
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-android-scripts-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("hero.lua"),
            "create_object(\"Hero\", \"sprite\", 5, 6, 0)\nprint(\"hero made\")\n",
        )
        .unwrap();
        let mut scripts = ScriptPanelState::new(&dir);
        assert_eq!(scripts.entries().len(), 1);
        let mut u = ui();
        let mut ed = EditorState::with_scripts_dir(example_scene(), &dir);
        u.switch_panel(AndroidPanel::Scripts);
        // Plain handle_tap has no scripts state: no-op.
        let rows = u.layout.script_rows(scripts.entries().len());
        let (x, y) = rows[0].center();
        assert_eq!(handle_tap(&mut u, &mut ed, x, y), TapOutcome::NoOp);
        // With scripts: tap the row to open it.
        assert_eq!(
            handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y),
            TapOutcome::ScriptOpened {
                name: "hero".to_string()
            }
        );
        assert_eq!(scripts.open_script().unwrap().name, "hero");
        // Run button: the script runs, the object lands in the scene.
        let (x, y) = u.layout.script_run_rect().center();
        match handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y) {
            TapOutcome::ScriptRan { name, ok, error } => {
                assert_eq!(name, "hero");
                assert!(ok, "run failed: {error:?}");
                assert!(error.is_none());
            }
            other => panic!("expected ScriptRan, got {other:?}"),
        }
        assert!(ed.scene.objects.iter().any(|o| o.name == "Hero"));
        // Save button: writes the buffer (unchanged here) back.
        let (x, y) = u.layout.script_save_rect().center();
        assert_eq!(
            handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y),
            TapOutcome::ScriptSaved {
                name: "hero".to_string()
            }
        );
        // Close button: back to the list.
        let (x, y) = u.layout.script_close_rect().center();
        assert_eq!(
            handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y),
            TapOutcome::ScriptClosed {
                name: "hero".to_string()
            }
        );
        assert!(scripts.open_script().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_buttons_meet_44dp_minimum() {
        let l = AndroidLayout::compute(720.0, 1280.0, 2.0);
        let (run, save, close) = l.script_button_row();
        for (name, r) in [("run", run), ("save", save), ("close", close)] {
            assert!(r.w >= l.min_tap_px(), "{name} width {}", r.w);
            assert!(r.h >= l.min_tap_px(), "{name} height {}", r.h);
        }
        assert!(l.script_editor_rect().h > 0.0);
    }

    #[test]
    fn script_debug_buttons_meet_44dp_minimum() {
        // Six debugger buttons share the 360dp width: 60dp each.
        let l = AndroidLayout::compute(720.0, 1280.0, 2.0);
        for (i, b) in l.script_debug_button_row().iter().enumerate() {
            assert!(b.w >= l.min_tap_px(), "debug button {i} width {}", b.w);
            assert!(b.h >= l.min_tap_px(), "debug button {i} height {}", b.h);
        }
        // The gutter cells are 48dp square.
        let gutter = l.script_breakpoint_gutter(3);
        assert_eq!(gutter.len(), 3);
        for (i, cell) in gutter.iter().enumerate() {
            assert!(cell.w >= l.min_tap_px(), "gutter {i} width {}", cell.w);
            assert!(cell.h >= l.min_tap_px(), "gutter {i} height {}", cell.h);
        }
        // The debugger row sits below Run/Save/Close, and the
        // editor area + list rows start below both rows.
        assert!(l.script_debug_rect().y > l.script_run_rect().y);
        assert!(l.script_editor_rect().y > l.script_debug_rect().y);
        assert_eq!(l.script_rows(1)[0].y, l.content.y + 2.0 * 48.0 * l.density);
    }

    #[test]
    fn scripts_tab_debug_pause_continue_and_breakpoint_gutter() {
        use crate::script_panel::ScriptPanelState;
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-android-debug-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("hero.lua"),
            "local id = create_object(\"Hero\", \"sprite\", 5, 6, 0)\nprint(\"hero made\")\n",
        )
        .unwrap();
        let mut scripts = ScriptPanelState::new(&dir);
        let mut u = ui();
        let mut ed = EditorState::with_scripts_dir(example_scene(), &dir);
        u.switch_panel(AndroidPanel::Scripts);
        // Open the script from the list.
        let rows = u.layout.script_rows(scripts.entries().len());
        let (x, y) = rows[0].center();
        assert_eq!(
            handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y),
            TapOutcome::ScriptOpened {
                name: "hero".to_string()
            }
        );
        // Gutter tap on line 2 sets the breakpoint.
        let gutter = u.layout.script_breakpoint_gutter(2);
        let (x, y) = gutter[1].center();
        assert_eq!(
            handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y),
            TapOutcome::DebugBreakpointToggled {
                name: "hero".to_string(),
                line: 2,
                set: true,
            }
        );
        assert!(scripts.has_breakpoint("hero.lua", 2));
        // Debug button: pauses at the breakpoint, before the
        // print runs — and the object is not yet in the scene.
        let (x, y) = u.layout.script_debug_rect().center();
        match handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y) {
            TapOutcome::ScriptDebug { status } => {
                assert!(status.contains("paused at line 2"), "{status}");
            }
            other => panic!("expected ScriptDebug pause, got {other:?}"),
        }
        assert!(scripts.debug_active());
        assert!(!ed.scene.objects.iter().any(|o| o.name == "Hero"));
        // Continue button: finishes, the scene is committed.
        let (x, y) = u.layout.script_continue_rect().center();
        match handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y) {
            TapOutcome::ScriptDebug { status } => {
                assert!(status.contains("finished"), "{status}");
            }
            other => panic!("expected ScriptDebug finish, got {other:?}"),
        }
        assert!(!scripts.debug_active());
        assert!(ed.scene.objects.iter().any(|o| o.name == "Hero"));
        assert!(scripts.debug_logs().iter().any(|l| l.contains("hero made")));
        // Gutter tap again clears the breakpoint.
        let gutter = u.layout.script_breakpoint_gutter(2);
        let (x, y) = gutter[1].center();
        assert_eq!(
            handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y),
            TapOutcome::DebugBreakpointToggled {
                name: "hero".to_string(),
                line: 2,
                set: false,
            }
        );
        // Stop with no session is a no-op, not an error.
        let (x, y) = u.layout.script_debug_stop_rect().center();
        assert_eq!(
            handle_tap_with_scripts(&mut u, &mut ed, &mut scripts, x, y),
            TapOutcome::NoOp
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
