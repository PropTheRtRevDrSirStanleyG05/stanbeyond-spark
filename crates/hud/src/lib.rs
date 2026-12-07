//! STANBEYOND Spark — UI/HUD editor with live preview
//! (launch-competitiveness item 22)
//!
//! Menus, buttons, health bars and dialogue boxes, dropdown-styled.
//! The editor panel edits [`HudWidget`]s (position/size/anchor as
//! data, style as dropdown-friendly enums) inside a [`Layout`]
//! (widget tree + z-order). The live preview is a HEADLESS render:
//! [`render_preview`] turns a layout + the current bound values into a
//! list of [`DrawRect`]s (rect + text + fill) that the panel draws and
//! that tests can check exactly — no GPU, no window, no wall clock.
//! Data binding hooks ([`HudBinding`]) tie a widget (e.g. a health
//! bar) to a named variable or object property; the runtime resolves
//! the value each frame and hands it to the preview as a plain map.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Anchor point: which corner/edge of the viewport (or parent widget)
/// the widget's position is measured from. A dropdown in the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Anchor {
    pub fn all() -> &'static [Anchor] {
        &[
            Anchor::TopLeft,
            Anchor::TopCenter,
            Anchor::TopRight,
            Anchor::CenterLeft,
            Anchor::Center,
            Anchor::CenterRight,
            Anchor::BottomLeft,
            Anchor::BottomCenter,
            Anchor::BottomRight,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            Anchor::TopLeft => "Top left",
            Anchor::TopCenter => "Top center",
            Anchor::TopRight => "Top right",
            Anchor::CenterLeft => "Center left",
            Anchor::Center => "Center",
            Anchor::CenterRight => "Center right",
            Anchor::BottomLeft => "Bottom left",
            Anchor::BottomCenter => "Bottom center",
            Anchor::BottomRight => "Bottom right",
        }
    }

    /// Top-left corner of a widget of `size` anchored at `offset`
    /// inside a container of `container_size`. Offset (0,0) puts the
    /// widget exactly on its anchor point.
    pub fn resolve(&self, container_size: [f32; 2], offset: [f32; 2], size: [f32; 2]) -> [f32; 2] {
        let (cw, ch) = (container_size[0], container_size[1]);
        let (w, h) = (size[0], size[1]);
        let (ax, ay) = match self {
            Anchor::TopLeft => (0.0, 0.0),
            Anchor::TopCenter => ((cw - w) / 2.0, 0.0),
            Anchor::TopRight => (cw - w, 0.0),
            Anchor::CenterLeft => (0.0, (ch - h) / 2.0),
            Anchor::Center => ((cw - w) / 2.0, (ch - h) / 2.0),
            Anchor::CenterRight => (cw - w, (ch - h) / 2.0),
            Anchor::BottomLeft => (0.0, ch - h),
            Anchor::BottomCenter => ((cw - w) / 2.0, ch - h),
            Anchor::BottomRight => (cw - w, ch - h),
        };
        [ax + offset[0], ay + offset[1]]
    }
}

/// Widget kind. A dropdown in the HUD panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetKind {
    Button,
    Label,
    HealthBar,
    DialogueBox,
    Menu,
}

impl WidgetKind {
    pub fn all() -> &'static [WidgetKind] {
        &[
            WidgetKind::Button,
            WidgetKind::Label,
            WidgetKind::HealthBar,
            WidgetKind::DialogueBox,
            WidgetKind::Menu,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            WidgetKind::Button => "Button",
            WidgetKind::Label => "Label",
            WidgetKind::HealthBar => "Health bar",
            WidgetKind::DialogueBox => "Dialogue box",
            WidgetKind::Menu => "Menu",
        }
    }
}

/// Button visual style. A dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    #[default]
    Primary,
    Secondary,
    Danger,
}

/// Health-bar fill style. A dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BarStyle {
    #[default]
    Solid,
    Segmented,
}

/// Text alignment inside a widget. A dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Data binding: a widget reads a live value instead of a constant.
/// `variable` is the name the runtime looks up (e.g.
/// `player_health`); `object_id` + `property` narrow it to one
/// object's property when set (e.g. object `obj-boss`, property
/// `health`). `min`/`max` define the 0..=1 range for bars.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HudBinding {
    pub variable: String,
    #[serde(default)]
    pub object_id: Option<String>,
    #[serde(default)]
    pub property: String,
    #[serde(default = "default_min")]
    pub min: f32,
    #[serde(default = "default_max")]
    pub max: f32,
}

fn default_min() -> f32 {
    0.0
}

fn default_max() -> f32 {
    100.0
}

impl HudBinding {
    pub fn variable(variable: &str) -> Self {
        Self {
            variable: variable.to_string(),
            object_id: None,
            property: String::new(),
            min: 0.0,
            max: 100.0,
        }
    }

    /// Lookup key the runtime resolves: `object_id.property` when an
    /// object is set, else the bare variable name.
    pub fn lookup_key(&self) -> String {
        match &self.object_id {
            Some(id) if !self.property.is_empty() => format!("{id}.{}", self.property),
            _ => self.variable.clone(),
        }
    }

    /// Normalise a raw value into 0..=1 using min/max.
    pub fn fraction(&self, value: f32) -> f32 {
        if !value.is_finite() || !self.min.is_finite() || !self.max.is_finite() {
            return 0.0;
        }
        if self.max <= self.min {
            return 1.0;
        }
        let value = f64::from(value);
        let min = f64::from(self.min);
        let max = f64::from(self.max);
        ((value - min) / (max - min)).clamp(0.0, 1.0) as f32
    }
}

/// One HUD widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HudWidget {
    pub id: String,
    pub kind: WidgetKind,
    /// Offset in pixels from the anchor point (see [`Anchor`]).
    #[serde(default)]
    pub position: [f32; 2],
    /// Size in pixels [width, height].
    pub size: [f32; 2],
    pub anchor: Anchor,
    /// Draw order: lower draws first (behind). Ties break by tree order.
    #[serde(default)]
    pub z_order: i32,
    /// Text shown (button/label/dialogue/menu title). May contain
    /// `{variable}` placeholders, replaced from bound values at preview.
    #[serde(default)]
    pub text: String,
    /// Checkbox: this widget is drawn at all.
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Parent widget id for nesting (None = top level). A child's
    /// position is relative to its parent's rect.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Menu items (Menu kind only).
    #[serde(default)]
    pub menu_items: Vec<String>,
    /// Button style (Button kind only).
    #[serde(default)]
    pub button_style: ButtonStyle,
    /// Bar style (HealthBar kind only).
    #[serde(default)]
    pub bar_style: BarStyle,
    /// Text alignment.
    #[serde(default)]
    pub text_align: TextAlign,
    /// Font size in pixels (slider, 8..=72).
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    /// Data binding (HealthBar / Label). None = constant widget.
    #[serde(default)]
    pub binding: Option<HudBinding>,
}

fn default_true() -> bool {
    true
}

fn default_font_size() -> f32 {
    16.0
}

impl HudWidget {
    pub fn new(id: &str, kind: WidgetKind, size: [f32; 2]) -> Self {
        Self {
            id: id.to_string(),
            kind,
            position: [0.0, 0.0],
            size,
            anchor: Anchor::TopLeft,
            z_order: 0,
            text: String::new(),
            visible: true,
            parent_id: None,
            menu_items: Vec::new(),
            button_style: ButtonStyle::default(),
            bar_style: BarStyle::default(),
            text_align: TextAlign::default(),
            font_size: 16.0,
            binding: None,
        }
    }

    /// Resolve this widget's top-left corner inside a container of
    /// `container_size` (viewport for top-level widgets, parent rect
    /// for children).
    pub fn resolved_position(&self, container_size: [f32; 2]) -> [f32; 2] {
        self.anchor
            .resolve(container_size, self.position, self.size)
    }
}

/// The whole HUD: a widget tree (flat list + `parent_id` links) and
/// the viewport it is laid out in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Layout {
    pub name: String,
    /// Viewport size in pixels [width, height].
    pub viewport: [f32; 2],
    pub widgets: Vec<HudWidget>,
}

#[derive(Deserialize)]
struct LayoutRaw {
    name: String,
    viewport: [f32; 2],
    widgets: Vec<HudWidget>,
}

impl<'de> Deserialize<'de> for Layout {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = LayoutRaw::deserialize(deserializer)?;
        let mut ids = std::collections::HashSet::new();
        for widget in &raw.widgets {
            if !ids.insert(widget.id.as_str()) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate HUD widget id '{}'",
                    widget.id
                )));
            }
        }
        Ok(Self {
            name: raw.name,
            viewport: raw.viewport,
            widgets: raw.widgets,
        })
    }
}

impl Layout {
    pub fn new(name: &str, viewport: [f32; 2]) -> Self {
        Self {
            name: name.to_string(),
            viewport,
            widgets: Vec::new(),
        }
    }

    /// Add a widget, replacing an existing widget with the same ID.
    pub fn add(&mut self, widget: HudWidget) {
        if let Some(existing) = self
            .widgets
            .iter_mut()
            .find(|existing| existing.id == widget.id)
        {
            *existing = widget;
        } else {
            self.widgets.push(widget);
        }
    }

    pub fn get(&self, id: &str) -> Option<&HudWidget> {
        self.widgets.iter().find(|w| w.id == id)
    }

    pub fn remove(&mut self, id: &str) -> bool {
        if !self.widgets.iter().any(|w| w.id == id) {
            return false;
        }
        let mut removed = std::collections::HashSet::from([id.to_string()]);
        loop {
            let old_len = removed.len();
            for widget in &self.widgets {
                if widget
                    .parent_id
                    .as_ref()
                    .is_some_and(|parent| removed.contains(parent))
                {
                    removed.insert(widget.id.clone());
                }
            }
            if removed.len() == old_len {
                break;
            }
        }
        self.widgets.retain(|w| !removed.contains(&w.id));
        true
    }

    /// Widgets in draw order: z-order ascending, tree order as tiebreak.
    pub fn draw_order(&self) -> Vec<&HudWidget> {
        let mut seen = std::collections::HashSet::new();
        let mut widgets: Vec<&HudWidget> = self
            .widgets
            .iter()
            .filter(|widget| seen.insert(widget.id.as_str()))
            .collect();
        widgets.sort_by_key(|w| w.z_order);
        widgets
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// One headless draw command from the live preview: a filled rect,
/// optionally with text. The panel (GPUI/wgpu) draws these; tests
/// assert on them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawRect {
    pub widget_id: String,
    pub kind: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Fill colour [r, g, b, a] 0.0-1.0.
    pub fill: [f32; 4],
    pub text: String,
    pub z_order: i32,
}

/// Substitute `{variable}` placeholders in `text` from `values`.
fn substitute(text: &str, values: &HashMap<String, f32>) -> String {
    let mut out = text.to_string();
    for (key, value) in values {
        let placeholder = format!("{{{key}}}");
        if out.contains(&placeholder) {
            let rendered = if value.fract() == 0.0 {
                format!("{value:.0}")
            } else {
                format!("{value:.1}")
            };
            out = out.replace(&placeholder, &rendered);
        }
    }
    out
}

fn kind_fill(kind: WidgetKind, style: ButtonStyle) -> [f32; 4] {
    match kind {
        WidgetKind::Button => match style {
            ButtonStyle::Primary => [0.16, 0.45, 0.85, 1.0],
            ButtonStyle::Secondary => [0.35, 0.38, 0.42, 1.0],
            ButtonStyle::Danger => [0.75, 0.15, 0.15, 1.0],
        },
        WidgetKind::Label => [0.0, 0.0, 0.0, 0.0],
        WidgetKind::HealthBar => [0.15, 0.15, 0.15, 1.0],
        WidgetKind::DialogueBox => [0.08, 0.08, 0.12, 0.95],
        WidgetKind::Menu => [0.10, 0.10, 0.14, 0.95],
    }
}

/// Headless live preview: render a layout to draw rects, resolving
/// data bindings from `values` (lookup key -> current value).
/// - Health bar: a background rect (full width) plus a fill rect
///   whose width follows the bound value's fraction. An unbound bar
///   is full. A bound bar with a MISSING value renders EMPTY (0
///   width) — missing data must never look like full health.
/// - Label/button/dialogue/menu text has `{variable}` placeholders
///   replaced from `values`.
/// - Children are positioned relative to their parent's rect.
/// - Hidden widgets (`visible == false`) produce no rects.
/// Output is sorted by z-order ascending (draw order).
pub fn render_preview(layout: &Layout, values: &HashMap<String, f32>) -> Vec<DrawRect> {
    let mut out: Vec<DrawRect> = Vec::new();
    // Resolve geometry recursively, independent of draw order.
    let mut rects: HashMap<String, [f32; 4]> = HashMap::new();
    fn resolve(
        id: &str,
        layout: &Layout,
        rects: &mut HashMap<String, [f32; 4]>,
        visiting: &mut std::collections::HashSet<String>,
    ) {
        if rects.contains_key(id) || !visiting.insert(id.to_string()) {
            return;
        }
        let Some(widget) = layout.get(id) else {
            return;
        };
        let (container, origin) = if let Some(parent) = widget.parent_id.as_deref() {
            resolve(parent, layout, rects, visiting);
            rects
                .get(parent)
                .map(|r| ([r[2], r[3]], [r[0], r[1]]))
                .unwrap_or((layout.viewport, [0.0, 0.0]))
        } else {
            (layout.viewport, [0.0, 0.0])
        };
        let local = widget.resolved_position(container);
        rects.insert(
            id.to_string(),
            [
                origin[0] + local[0],
                origin[1] + local[1],
                widget.size[0],
                widget.size[1],
            ],
        );
        visiting.remove(id);
    }
    for widget in &layout.widgets {
        resolve(
            &widget.id,
            layout,
            &mut rects,
            &mut std::collections::HashSet::new(),
        );
    }
    for widget in layout.draw_order() {
        if !widget.visible {
            continue;
        }
        let (container, container_pos) = match &widget.parent_id {
            Some(parent_id) => match rects.get(parent_id) {
                Some(r) => ([r[2], r[3]], [r[0], r[1]]),
                None => (layout.viewport, [0.0, 0.0]), // orphan: fall back to viewport
            },
            None => (layout.viewport, [0.0, 0.0]),
        };
        let local = widget.resolved_position(container);
        let abs = [
            container_pos[0] + local[0],
            container_pos[1] + local[1],
            widget.size[0],
            widget.size[1],
        ];
        rects.insert(widget.id.clone(), abs);
        let text = substitute(&widget.text, values);
        match widget.kind {
            WidgetKind::HealthBar => {
                // Background (full width), then the fill.
                out.push(DrawRect {
                    widget_id: widget.id.clone(),
                    kind: "health_bar_bg".to_string(),
                    x: abs[0],
                    y: abs[1],
                    width: abs[2],
                    height: abs[3],
                    fill: kind_fill(widget.kind, widget.button_style),
                    text: String::new(),
                    z_order: widget.z_order,
                });
                let fraction = match &widget.binding {
                    Some(b) => match values.get(&b.lookup_key()) {
                        Some(v) => b.fraction(*v),
                        None => 0.0, // missing data renders empty, never full
                    },
                    None => 1.0,
                };
                let fill_width = abs[2] * fraction;
                let fill_colour = if widget.bar_style == BarStyle::Segmented {
                    [0.2, 0.8, 0.2, 1.0]
                } else if fraction > 0.5 {
                    [0.2, 0.8, 0.2, 1.0]
                } else if fraction > 0.25 {
                    [0.9, 0.7, 0.1, 1.0]
                } else {
                    [0.85, 0.15, 0.15, 1.0]
                };
                out.push(DrawRect {
                    widget_id: widget.id.clone(),
                    kind: "health_bar_fill".to_string(),
                    x: abs[0],
                    y: abs[1],
                    width: fill_width,
                    height: abs[3],
                    fill: fill_colour,
                    text: String::new(),
                    z_order: widget.z_order,
                });
            }
            WidgetKind::Menu => {
                out.push(DrawRect {
                    widget_id: widget.id.clone(),
                    kind: "menu".to_string(),
                    x: abs[0],
                    y: abs[1],
                    width: abs[2],
                    height: abs[3],
                    fill: kind_fill(widget.kind, widget.button_style),
                    text,
                    z_order: widget.z_order,
                });
                // One row rect per menu item, stacked from the top.
                let row_h = if widget.menu_items.is_empty() {
                    0.0
                } else {
                    abs[3] / widget.menu_items.len() as f32
                };
                for (i, item) in widget.menu_items.iter().enumerate() {
                    out.push(DrawRect {
                        widget_id: widget.id.clone(),
                        kind: "menu_item".to_string(),
                        x: abs[0],
                        y: abs[1] + row_h * i as f32,
                        width: abs[2],
                        height: row_h,
                        fill: [0.0, 0.0, 0.0, 0.0],
                        text: substitute(item, values),
                        z_order: widget.z_order,
                    });
                }
            }
            _ => {
                out.push(DrawRect {
                    widget_id: widget.id.clone(),
                    kind: format!("{:?}", widget.kind).to_lowercase(),
                    x: abs[0],
                    y: abs[1],
                    width: abs[2],
                    height: abs[3],
                    fill: kind_fill(widget.kind, widget.button_style),
                    text,
                    z_order: widget.z_order,
                });
            }
        }
    }
    out.sort_by_key(|r| r.z_order);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout_800x600() -> Layout {
        Layout::new("Main HUD", [800.0, 600.0])
    }

    #[test]
    fn widget_tree_round_trips_through_serde() {
        let mut layout = layout_800x600();
        let mut button = HudWidget::new("btn-start", WidgetKind::Button, [200.0, 48.0]);
        button.text = "Start".to_string();
        button.anchor = Anchor::Center;
        button.z_order = 2;
        button.button_style = ButtonStyle::Danger;
        layout.add(button);
        let mut bar = HudWidget::new("bar-hp", WidgetKind::HealthBar, [240.0, 20.0]);
        bar.position = [16.0, 16.0];
        bar.binding = Some(HudBinding::variable("player_health"));
        layout.add(bar);
        let json = layout.to_json().unwrap();
        let back = Layout::from_json(&json).unwrap();
        assert_eq!(back, layout);
        assert_eq!(back.widgets.len(), 2);
        assert_eq!(
            back.get("btn-start").unwrap().button_style,
            ButtonStyle::Danger
        );
    }

    #[test]
    fn anchor_math_centers_and_corners() {
        let w = HudWidget::new("x", WidgetKind::Label, [100.0, 40.0]);
        let mut centered = w.clone();
        centered.anchor = Anchor::Center;
        assert_eq!(centered.resolved_position([800.0, 600.0]), [350.0, 280.0]);
        let mut br = w.clone();
        br.anchor = Anchor::BottomRight;
        assert_eq!(br.resolved_position([800.0, 600.0]), [700.0, 560.0]);
        let mut tc = w.clone();
        tc.anchor = Anchor::TopCenter;
        tc.position = [0.0, 10.0];
        assert_eq!(tc.resolved_position([800.0, 600.0]), [350.0, 10.0]);
        let mut tl = w;
        tl.anchor = Anchor::TopLeft;
        tl.position = [5.0, 6.0];
        assert_eq!(tl.resolved_position([800.0, 600.0]), [5.0, 6.0]);
    }

    #[test]
    fn health_bar_width_follows_its_bound_value() {
        let mut layout = layout_800x600();
        let mut bar = HudWidget::new("bar-hp", WidgetKind::HealthBar, [200.0, 20.0]);
        bar.binding = Some(HudBinding::variable("player_health"));
        layout.add(bar);
        let mut values = HashMap::new();
        values.insert("player_health".to_string(), 100.0);
        let rects = render_preview(&layout, &values);
        let fill = rects.iter().find(|r| r.kind == "health_bar_fill").unwrap();
        assert!(
            (fill.width - 200.0).abs() < 0.01,
            "full health = full width"
        );
        values.insert("player_health".to_string(), 50.0);
        let rects = render_preview(&layout, &values);
        let fill = rects.iter().find(|r| r.kind == "health_bar_fill").unwrap();
        assert!(
            (fill.width - 100.0).abs() < 0.01,
            "half health = half width"
        );
        values.insert("player_health".to_string(), 0.0);
        let rects = render_preview(&layout, &values);
        let fill = rects.iter().find(|r| r.kind == "health_bar_fill").unwrap();
        assert!((fill.width - 0.0).abs() < 0.01);
        // Over max clamps; below min clamps.
        values.insert("player_health".to_string(), 250.0);
        let rects = render_preview(&layout, &values);
        assert!(
            (rects
                .iter()
                .find(|r| r.kind == "health_bar_fill")
                .unwrap()
                .width
                - 200.0)
                .abs()
                < 0.01
        );
    }

    #[test]
    fn health_bar_with_missing_binding_value_renders_empty() {
        let mut layout = layout_800x600();
        let mut bar = HudWidget::new("bar-hp", WidgetKind::HealthBar, [200.0, 20.0]);
        bar.binding = Some(HudBinding::variable("player_health"));
        layout.add(bar);
        let values = HashMap::new(); // no value at all
        let rects = render_preview(&layout, &values);
        let fill = rects.iter().find(|r| r.kind == "health_bar_fill").unwrap();
        assert_eq!(
            fill.width, 0.0,
            "missing data must never look like full health"
        );
    }

    #[test]
    fn health_bar_bound_to_object_property_uses_lookup_key() {
        let mut layout = layout_800x600();
        let mut bar = HudWidget::new("bar-boss", WidgetKind::HealthBar, [200.0, 20.0]);
        let mut b = HudBinding::variable("health");
        b.object_id = Some("obj-boss".to_string());
        b.property = "health".to_string();
        bar.binding = Some(b);
        layout.add(bar);
        let mut values = HashMap::new();
        values.insert("obj-boss.health".to_string(), 25.0);
        let rects = render_preview(&layout, &values);
        let fill = rects.iter().find(|r| r.kind == "health_bar_fill").unwrap();
        assert!((fill.width - 50.0).abs() < 0.01, "25/100 of 200px");
    }

    #[test]
    fn preview_rects_match_the_layout_math() {
        let mut layout = layout_800x600();
        let mut button = HudWidget::new("btn", WidgetKind::Button, [200.0, 48.0]);
        button.anchor = Anchor::Center;
        button.text = "Play".to_string();
        layout.add(button);
        let mut label = HudWidget::new("lbl", WidgetKind::Label, [100.0, 24.0]);
        label.anchor = Anchor::TopLeft;
        label.position = [10.0, 20.0];
        label.text = "Score: {score}".to_string();
        layout.add(label);
        let mut values = HashMap::new();
        values.insert("score".to_string(), 42.0);
        let rects = render_preview(&layout, &values);
        assert_eq!(rects.len(), 2);
        let btn = rects.iter().find(|r| r.widget_id == "btn").unwrap();
        assert_eq!(
            (btn.x, btn.y, btn.width, btn.height),
            (300.0, 276.0, 200.0, 48.0)
        );
        assert_eq!(btn.text, "Play");
        let lbl = rects.iter().find(|r| r.widget_id == "lbl").unwrap();
        assert_eq!((lbl.x, lbl.y), (10.0, 20.0));
        assert_eq!(
            lbl.text, "Score: 42",
            "placeholder substituted from bound values"
        );
    }

    #[test]
    fn preview_is_sorted_by_z_order_and_hides_invisible_widgets() {
        let mut layout = layout_800x600();
        let mut back = HudWidget::new("bg", WidgetKind::Label, [800.0, 600.0]);
        back.z_order = 5;
        layout.add(back);
        let mut front = HudWidget::new("fg", WidgetKind::Button, [100.0, 40.0]);
        front.z_order = 1;
        layout.add(front);
        let mut hidden = HudWidget::new("hid", WidgetKind::Label, [50.0, 50.0]);
        hidden.z_order = 0;
        hidden.visible = false;
        layout.add(hidden);
        let rects = render_preview(&layout, &HashMap::new());
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].widget_id, "fg", "lower z draws first");
        assert_eq!(rects[1].widget_id, "bg");
    }

    #[test]
    fn child_widget_is_positioned_relative_to_its_parent() {
        let mut layout = layout_800x600();
        let mut menu = HudWidget::new("menu", WidgetKind::Menu, [300.0, 200.0]);
        menu.anchor = Anchor::Center;
        layout.add(menu);
        let mut item = HudWidget::new("menu-title", WidgetKind::Label, [100.0, 24.0]);
        item.parent_id = Some("menu".to_string());
        item.anchor = Anchor::TopLeft;
        item.position = [10.0, 10.0];
        layout.add(item);
        let rects = render_preview(&layout, &HashMap::new());
        let title = rects.iter().find(|r| r.widget_id == "menu-title").unwrap();
        // Menu is centered: (250, 200); child at +10,+10 inside it.
        assert_eq!((title.x, title.y), (260.0, 210.0));
    }

    #[test]
    fn child_geometry_is_independent_of_z_order() {
        let mut layout = layout_800x600();
        let mut child = HudWidget::new("child", WidgetKind::Label, [10.0, 10.0]);
        child.parent_id = Some("parent".into());
        child.position = [5.0, 6.0];
        child.z_order = -1;
        let mut parent = HudWidget::new("parent", WidgetKind::Menu, [100.0, 80.0]);
        parent.position = [20.0, 30.0];
        parent.z_order = 5;
        layout.add(child);
        layout.add(parent);
        let result = render_preview(&layout, &HashMap::new());
        let child = result.iter().find(|r| r.widget_id == "child").unwrap();
        assert_eq!((child.x, child.y), (25.0, 36.0));
        assert!(
            result.iter().position(|r| r.widget_id == "child")
                < result.iter().position(|r| r.widget_id == "parent")
        );
    }

    #[test]
    fn menu_renders_one_row_per_item() {
        let mut layout = layout_800x600();
        let mut menu = HudWidget::new("menu", WidgetKind::Menu, [200.0, 120.0]);
        menu.text = "Pause".to_string();
        menu.menu_items = vec![
            "Resume".to_string(),
            "Quit".to_string(),
            "Settings".to_string(),
        ];
        layout.add(menu);
        let rects = render_preview(&layout, &HashMap::new());
        let items: Vec<&DrawRect> = rects.iter().filter(|r| r.kind == "menu_item").collect();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].text, "Resume");
        assert!((items[0].height - 40.0).abs() < 0.01, "120px / 3 items");
        assert!(
            (items[1].y - 40.0).abs() < 0.01,
            "second row starts at 40px"
        );
    }

    #[test]
    fn menu_item_text_substitutes_values() {
        let mut layout = layout_800x600();
        let mut menu = HudWidget::new("menu", WidgetKind::Menu, [200.0, 120.0]);
        menu.menu_items = vec!["Score: {score}".to_string()];
        layout.add(menu);
        let values = HashMap::from([("score".to_string(), 42.0)]);

        let rects = render_preview(&layout, &values);
        let item = rects.iter().find(|rect| rect.kind == "menu_item").unwrap();
        assert_eq!(item.text, "Score: 42");
    }

    #[test]
    fn remove_deletes_children_too() {
        let mut layout = layout_800x600();
        layout.add(HudWidget::new("menu", WidgetKind::Menu, [200.0, 120.0]));
        let mut child = HudWidget::new("c", WidgetKind::Label, [10.0, 10.0]);
        child.parent_id = Some("menu".to_string());
        layout.add(child);
        let mut grandchild = HudWidget::new("g", WidgetKind::Label, [5.0, 5.0]);
        grandchild.parent_id = Some("c".to_string());
        layout.widgets.insert(0, grandchild);
        assert!(layout.remove("menu"));
        assert_eq!(layout.widgets.len(), 0, "child removed with its parent");
        assert!(!layout.remove("menu"));
    }

    #[test]
    fn widget_dropdowns_list_all_kinds_and_anchors() {
        assert_eq!(WidgetKind::all().len(), 5);
        assert_eq!(Anchor::all().len(), 9);
        assert_eq!(WidgetKind::HealthBar.label(), "Health bar");
        assert_eq!(Anchor::BottomRight.label(), "Bottom right");
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn non_finite_bound_value_renders_empty_finite_health_bar() {
        let mut layout = Layout::new("test", [800.0, 600.0]);
        let mut bar = HudWidget::new("hp", WidgetKind::HealthBar, [200.0, 20.0]);
        bar.binding = Some(HudBinding::variable("hp"));
        layout.add(bar);
        let values = HashMap::from([("hp".to_string(), f32::NAN)]);
        let fill = render_preview(&layout, &values)
            .into_iter()
            .find(|rect| rect.kind == "health_bar_fill")
            .unwrap();
        assert!(fill.width.is_finite());
        assert_eq!(fill.width, 0.0);
    }
}

#[cfg(test)]
mod duplicate_id_audit_regressions {
    use super::*;

    #[test]
    fn duplicate_ids_do_not_redirect_child_geometry() {
        let mut layout = Layout::new("duplicates", [800.0, 600.0]);
        let mut first_parent = HudWidget::new("parent", WidgetKind::Label, [100.0, 100.0]);
        first_parent.position = [100.0, 100.0];
        layout.widgets.push(first_parent);
        let mut duplicate_parent = HudWidget::new("parent", WidgetKind::Label, [50.0, 50.0]);
        duplicate_parent.position = [300.0, 300.0];
        layout.widgets.push(duplicate_parent);
        let mut child = HudWidget::new("child", WidgetKind::Label, [20.0, 20.0]);
        child.parent_id = Some("parent".into());
        child.position = [10.0, 10.0];
        layout.widgets.push(child);

        let rects = render_preview(&layout, &HashMap::new());
        assert_eq!(
            rects
                .iter()
                .filter(|rect| rect.widget_id == "parent")
                .count(),
            1,
            "duplicate IDs must not produce overlapping identity aliases"
        );
        let child = rects.iter().find(|rect| rect.widget_id == "child").unwrap();
        assert_eq!((child.x, child.y), (110.0, 110.0));

        let mut json = serde_json::to_value(&layout).unwrap();
        json["widgets"][1]["id"] = serde_json::json!("parent");
        assert!(Layout::from_json(&json.to_string()).is_err());
    }
}
