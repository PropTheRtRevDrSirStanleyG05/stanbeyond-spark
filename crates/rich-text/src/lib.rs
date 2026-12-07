//! Rich text + font system: styled text as data, a font registry,
//! and a headless layout function (no GPU needed).
//!
//! This crate is the model only. It knows nothing about GPUI, wgpu,
//! or any text rasterizer: [`layout`] measures with a deterministic
//! headless width estimate (see below), and the renderer replaces
//! that estimate with real glyph metrics when it draws. Every style
//! value is plain serde data in the project JSON, so the dialogue
//! box, HUD editor, and cutscene timeline all share one text model.
//!
//! ## Headless measurement (honest limit)
//!
//! [`layout`] estimates a glyph's advance as `font_size * 0.6`
//! (bold: `* 0.65`, italic: same as regular). That is a *layout*
//! estimate for tests, wrapping, and the editor's approximate
//! preview — it is NOT real font shaping, kerning, or ligatures.
//! The renderer must re-measure with the real font before drawing;
//! line breaks computed here are the editor's working breaks, and
//! the renderer is free to re-wrap with exact metrics. The estimate
//! is deterministic, so tests pin exact break positions.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RichTextError {
    #[error("font '{0}' is not registered (family '{1}')")]
    FontNotFound(String, String),
    #[error("font file '{0}' has unsupported format '{1}' (expected .ttf or .otf)")]
    UnsupportedFormat(String, String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// RGBA colour, 0.0–1.0 per channel.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }
    pub const WHITE: Rgba = Rgba::new(1.0, 1.0, 1.0, 1.0);
    pub const BLACK: Rgba = Rgba::new(0.0, 0.0, 0.0, 1.0);
    pub const RED: Rgba = Rgba::new(1.0, 0.0, 0.0, 1.0);
    pub const YELLOW: Rgba = Rgba::new(1.0, 1.0, 0.0, 1.0);
}

/// Text outline: a stroke of `width_px` around each glyph.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Outline {
    pub width_px: f32,
    pub color: Rgba,
}

/// Drop shadow: glyphs drawn offset by (`offset_x_px`,
/// `offset_y_px`) in `color` behind the text.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    pub offset_x_px: f32,
    pub offset_y_px: f32,
    pub color: Rgba,
}

/// Style of one run of text. All fields are data; the editor edits
/// them with dropdowns (font family, size) and checkboxes
/// (bold/italic) plus colour pickers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    /// Font family name as registered in [`FontRegistry`].
    #[serde(default = "default_font_family")]
    pub font_family: String,
    #[serde(default = "default_font_size")]
    pub font_size_px: f32,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default = "white")]
    pub color: Rgba,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<Outline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Shadow>,
}

fn default_font_family() -> String {
    "system-fallback".to_string()
}
fn default_font_size() -> f32 {
    16.0
}
fn white() -> Rgba {
    Rgba::WHITE
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_family: default_font_family(),
            font_size_px: 16.0,
            bold: false,
            italic: false,
            color: Rgba::WHITE,
            outline: None,
            shadow: None,
        }
    }
}

impl TextStyle {
    /// Deterministic headless advance width of one character in this
    /// style (see the module docs — an estimate, not real shaping).
    pub fn char_advance_px(&self) -> f32 {
        let base = self.font_size_px * 0.6;
        if self.bold {
            base * 1.0833 // ≈ 0.65 * size
        } else {
            base
        }
    }
    /// Advance width of a whole string in this style.
    pub fn text_width_px(&self, text: &str) -> f32 {
        self.char_advance_px() * text.chars().count() as f32
    }
}

/// One run: text + the style that applies to all of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StyledRun {
    pub text: String,
    pub style: TextStyle,
}

impl StyledRun {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: TextStyle::default(),
        }
    }
    pub fn styled(text: impl Into<String>, style: TextStyle) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

/// Styled text: an ordered list of runs. Rendered by concatenating
/// the runs in order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StyledText {
    #[serde(default)]
    pub runs: Vec<StyledRun>,
}

impl StyledText {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            runs: vec![StyledRun::plain(text)],
        }
    }
    pub fn from_runs(runs: Vec<StyledRun>) -> Self {
        Self { runs }
    }
    /// The plain concatenated text (styles stripped).
    pub fn plain_text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
    pub fn is_empty(&self) -> bool {
        self.runs.iter().all(|r| r.text.is_empty())
    }
}

/// Dialogue seam: a dialogue node's plain line becomes a one-run
/// styled text (speaker colour is the caller's choice; the dialogue
/// crate itself stores plain `String` text — see
/// `crates/dialogue/src/lib.rs`). The editor calls this when a
/// dialogue line is shown in the dialogue box / HUD.
pub fn styled_from_dialogue_text(text: &str, speaker_color: Rgba) -> StyledText {
    let mut style = TextStyle::default();
    style.color = speaker_color;
    StyledText {
        runs: vec![StyledRun::styled(text, style)],
    }
}

// ------------------------------------------------------------ fonts

/// Font file format. Only TTF/OTF are importable in v0.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontFormat {
    Ttf,
    Otf,
}

impl FontFormat {
    pub fn from_file_name(file_name: &str) -> Result<Self, RichTextError> {
        let lower = file_name.to_ascii_lowercase();
        if lower.ends_with(".ttf") {
            Ok(FontFormat::Ttf)
        } else if lower.ends_with(".otf") {
            Ok(FontFormat::Otf)
        } else {
            let format = std::path::Path::new(file_name)
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| format!(".{}", extension.to_ascii_lowercase()))
                .unwrap_or_else(|| "(none)".to_string());
            Err(RichTextError::UnsupportedFormat(
                file_name.to_string(),
                format,
            ))
        }
    }
}

/// One importable font file: a *reference* to a file the user
/// supplied, plus its licence. The crate stores the reference and
/// the licence string only — it never reads font bytes and never
/// bundles a font (see [`FontRegistry`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontImport {
    /// Stable id used by styles (usually the family name, lowercased).
    pub id: String,
    pub family: String,
    /// File name / path as supplied by the user (project-relative).
    pub file_name: String,
    pub format: FontFormat,
    /// Licence of the font as declared by its source, e.g. "OFL-1.1",
    /// "Apache-2.0", "MIT", "proprietary — user-supplied, do not
    /// redistribute". Recorded per font, always.
    pub licence: String,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
}

/// Registry of fonts the user has imported. Ship NO bundled fonts:
///
/// - The only built-in entry is the documented system fallback
///   (`system-fallback`, no file, licence "system font — supplied by
///   the OS, not bundled"), used when a requested family is missing
///   AND the caller asked for fallback. [`FontRegistry::resolve`]
///   without fallback returns [`RichTextError::FontNotFound`] — a
///   missing font is a clean error, never a silent substitution.
/// - Every other font must be imported by the user via
///   [`FontRegistry::register`]; the editor's font-import dropdown
///   lists exactly the registered families.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FontRegistry {
    #[serde(default)]
    pub fonts: Vec<FontImport>,
}

impl FontRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    /// Registry with the documented system fallback available.
    pub fn with_system_fallback() -> Self {
        let mut r = Self::new();
        r.fonts.push(FontImport {
            id: "system-fallback".to_string(),
            family: "system-fallback".to_string(),
            file_name: String::new(),
            format: FontFormat::Ttf,
            licence: "system font — supplied by the OS, not bundled".to_string(),
            bold: false,
            italic: false,
        });
        r
    }
    /// Register a user-supplied font file. The format is derived
    /// from the file name; anything but .ttf/.otf is rejected.
    /// Duplicate ids replace the previous entry.
    pub fn register(&mut self, import: FontImport) -> Result<(), RichTextError> {
        if !import.file_name.is_empty() {
            let inferred = FontFormat::from_file_name(&import.file_name)?;
            if inferred != import.format {
                return Err(RichTextError::UnsupportedFormat(
                    import.file_name,
                    format!(
                        "declared {:?}, filename implies {:?}",
                        import.format, inferred
                    ),
                ));
            }
        }
        if let Some(existing) = self.fonts.iter_mut().find(|f| f.id == import.id) {
            *existing = import;
        } else {
            self.fonts.push(import);
        }
        Ok(())
    }
    /// Resolve a family (+ bold/italic variant) to a registered font.
    /// Exact variant preferred; falls back to the family's regular
    /// face; with `allow_system_fallback` the system fallback is
    /// returned last. Otherwise a missing family is an error.
    pub fn resolve(
        &self,
        family: &str,
        bold: bool,
        italic: bool,
        allow_system_fallback: bool,
    ) -> Result<&FontImport, RichTextError> {
        // Exact variant.
        if let Some(f) = self
            .fonts
            .iter()
            .find(|f| f.family == family && f.bold == bold && f.italic == italic)
        {
            return Ok(f);
        }
        // Regular face of the same family.
        if let Some(f) = self
            .fonts
            .iter()
            .find(|f| f.family == family && !f.bold && !f.italic)
        {
            return Ok(f);
        }
        if allow_system_fallback {
            if let Some(f) = self.fonts.iter().find(|f| f.id == "system-fallback") {
                return Ok(f);
            }
        }
        Err(RichTextError::FontNotFound(
            family.to_string(),
            family.to_string(),
        ))
    }
    pub fn families(&self) -> Vec<String> {
        let mut out: Vec<String> = self.fonts.iter().map(|f| f.family.clone()).collect();
        out.sort();
        out.dedup();
        out
    }
    /// Every licence associated with a family, retaining multiple same-family faces.
    pub fn grouped_licences(&self) -> HashMap<String, Vec<String>> {
        let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
        for font in &self.fonts {
            let licences = grouped.entry(font.family.clone()).or_default();
            if !licences.contains(&font.licence) {
                licences.push(font.licence.clone());
            }
        }
        grouped
    }

    /// Licence strings for every registered font (editor "credits" view).
    /// Kept for compatibility; for families with multiple licences, the last wins.
    pub fn licences(&self) -> HashMap<String, String> {
        self.fonts
            .iter()
            .map(|f| (f.family.clone(), f.licence.clone()))
            .collect()
    }
}

// ------------------------------------------------------------ layout

/// One laid-out line: plain numbers, no GPU.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaidOutLine {
    /// The line's text (plain, styles stripped).
    pub text: String,
    /// Width in px under the headless estimate.
    pub width_px: f32,
    /// Line height in px (max font size on the line * 1.2).
    pub height_px: f32,
    /// Runs on this line, in order (style preserved per run).
    pub runs: Vec<StyledRun>,
}

/// Headless layout: wrap `text` to `max_width_px`, word by word.
/// Returns one [`LaidOutLine`] per line. A single word wider than
/// the box is hard-broken mid-word. Explicit `\n` forces a break.
/// Empty text returns one empty line. Widths use the headless
/// estimate (see module docs) — the renderer re-measures exactly.
pub fn layout(text: &StyledText, max_width_px: f32) -> Vec<LaidOutLine> {
    let max_w = max_width_px.max(1.0);
    #[derive(Debug)]
    enum Token {
        Word(Vec<(char, TextStyle)>),
        Spaces(Vec<(char, TextStyle)>),
        Newline,
    }
    let mut tokens = Vec::new();
    let mut word = Vec::new();
    let mut spaces = Vec::new();
    for run in &text.runs {
        for ch in run.text.chars() {
            match ch {
                '\n' => {
                    if !word.is_empty() {
                        tokens.push(Token::Word(std::mem::take(&mut word)));
                    }
                    if !spaces.is_empty() {
                        tokens.push(Token::Spaces(std::mem::take(&mut spaces)));
                    }
                    tokens.push(Token::Newline);
                }
                ' ' => {
                    if !word.is_empty() {
                        tokens.push(Token::Word(std::mem::take(&mut word)));
                    }
                    spaces.push((ch, run.style.clone()));
                }
                _ => {
                    if !spaces.is_empty() {
                        tokens.push(Token::Spaces(std::mem::take(&mut spaces)));
                    }
                    word.push((ch, run.style.clone()));
                }
            }
        }
    }
    if !word.is_empty() {
        tokens.push(Token::Word(word));
    }
    if !spaces.is_empty() {
        tokens.push(Token::Spaces(spaces));
    }
    let chars_width = |chars: &[(char, TextStyle)]| -> f32 {
        chars.iter().map(|(_, style)| style.char_advance_px()).sum()
    };
    struct Line {
        segments: Vec<(String, TextStyle)>,
        width: f32,
        max_font: f32,
    }
    impl Line {
        fn new() -> Self {
            Self {
                segments: Vec::new(),
                width: 0.0,
                max_font: 0.0,
            }
        }
        fn is_empty(&self) -> bool {
            self.segments.is_empty()
        }
        fn push_chars(&mut self, chars: &[(char, TextStyle)]) {
            for (ch, style) in chars {
                self.width += style.char_advance_px();
                self.max_font = self.max_font.max(style.font_size_px);
                if let Some((text, existing)) = self.segments.last_mut() {
                    if *existing == *style {
                        text.push(*ch);
                        continue;
                    }
                }
                self.segments.push((ch.to_string(), style.clone()));
            }
        }
        fn finish(self) -> LaidOutLine {
            let text: String = self
                .segments
                .iter()
                .map(|(text, _)| text.as_str())
                .collect();
            let runs = self
                .segments
                .into_iter()
                .map(|(text, style)| StyledRun { text, style })
                .collect();
            LaidOutLine {
                text,
                width_px: self.width,
                height_px: if self.max_font > 0.0 {
                    self.max_font * 1.2
                } else {
                    0.0
                },
                runs,
            }
        }
    }
    let mut lines = Vec::new();
    let mut line = Line::new();
    let mut pending_spaces: Vec<(char, TextStyle)> = Vec::new();
    for token in tokens {
        match token {
            Token::Spaces(spaces) => pending_spaces.extend(spaces),
            Token::Newline => {
                line.push_chars(&pending_spaces);
                pending_spaces.clear();
                lines.push(std::mem::replace(&mut line, Line::new()).finish());
            }
            Token::Word(word) => {
                let word_width = chars_width(&word);
                let separator_width = chars_width(&pending_spaces);
                if word_width <= max_w {
                    if !line.is_empty() && line.width + separator_width + word_width > max_w {
                        lines.push(std::mem::replace(&mut line, Line::new()).finish());
                    } else {
                        line.push_chars(&pending_spaces);
                    }
                    pending_spaces.clear();
                    line.push_chars(&word);
                } else {
                    let mut rest = word.as_slice();
                    let mut first_chunk = true;
                    while !rest.is_empty() {
                        let sep = if first_chunk {
                            separator_width
                        } else {
                            0.0
                        };
                        let avail = max_w - line.width - sep;
                        let mut take = 0usize;
                        let mut acc = 0.0;
                        for (i, (_, style)) in rest.iter().enumerate() {
                            let advance = style.char_advance_px();
                            if acc + advance > avail {
                                break;
                            }
                            acc += advance;
                            take = i + 1;
                            if acc >= avail {
                                break;
                            }
                        }
                        if take == 0 && line.is_empty() {
                            take = 1;
                        }
                        if take == 0 {
                            lines.push(std::mem::replace(&mut line, Line::new()).finish());
                            continue;
                        }
                        if first_chunk {
                            line.push_chars(&pending_spaces);
                            pending_spaces.clear();
                        }
                        line.push_chars(&rest[..take]);
                        rest = &rest[take..];
                        first_chunk = false;
                        if !rest.is_empty() {
                            lines.push(std::mem::replace(&mut line, Line::new()).finish());
                        }
                    }
                }
            }
        }
    }
    line.push_chars(&pending_spaces);
    lines.push(line.finish());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_runs_round_trip_through_serde() {
        let mut style = TextStyle::default();
        style.bold = true;
        style.italic = true;
        style.font_size_px = 24.0;
        style.color = Rgba::YELLOW;
        style.outline = Some(Outline {
            width_px: 2.0,
            color: Rgba::BLACK,
        });
        style.shadow = Some(Shadow {
            offset_x_px: 2.0,
            offset_y_px: 2.0,
            color: Rgba::BLACK,
        });
        let text = StyledText {
            runs: vec![
                StyledRun::styled("Hello ", style.clone()),
                StyledRun::plain("world"),
            ],
        };
        let json = serde_json::to_string(&text).unwrap();
        let back: StyledText = serde_json::from_str(&json).unwrap();
        assert_eq!(text, back);
        assert_eq!(back.plain_text(), "Hello world");
    }

    #[test]
    fn layout_wraps_at_the_right_width() {
        // 16px font: char advance 9.6px. "Hello world this is" —
        // max width 60px fits "Hello" (48px) but not "Hello world" (105.6px).
        let text = StyledText::plain("Hello world this is a test");
        let lines = layout(&text, 60.0);
        assert!(
            lines.len() >= 4,
            "expected >=4 lines, got {}: {:?}",
            lines.len(),
            lines
        );
        assert_eq!(lines[0].text, "Hello");
        assert_eq!(lines[1].text, "world");
        assert!(lines
            .iter()
            .all(|l| l.width_px <= 60.0 + 1e-4 || l.text.len() == 1));
        // Full width: one line.
        let one = layout(&text, 1000.0);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].text, "Hello world this is a test");
        assert!((one[0].height_px - 16.0 * 1.2).abs() < 1e-4);
    }

    #[test]
    fn layout_hard_breaks_a_long_word_and_honours_newlines() {
        let text = StyledText::plain("supercalifragilistic");
        let lines = layout(&text, 30.0);
        // 9.6px/char -> 3 chars per line (28.8px).
        assert!(
            lines.len() >= 6,
            "long word must hard-break, got {}",
            lines.len()
        );
        assert_eq!(lines.concat_text(), "supercalifragilistic");
        let nl = StyledText::plain("one\ntwo");
        let lines = layout(&nl, 1000.0);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "one");
        assert_eq!(lines[1].text, "two");
    }

    #[test]
    fn layout_preserves_leading_spaces_before_a_hard_wrapped_word() {
        let input = "  abcdef";
        let lines = layout(&StyledText::plain(input), 40.0);
        let flattened = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("");

        assert_eq!(flattened, input);
        assert!(lines.iter().all(|line| line.width_px <= 40.0 + 1e-4));
    }

    impl LaidOutLine {
        // test helper in the test module only
    }

    #[test]
    fn outline_and_shadow_params_are_preserved() {
        let mut style = TextStyle::default();
        style.outline = Some(Outline {
            width_px: 3.0,
            color: Rgba::RED,
        });
        style.shadow = Some(Shadow {
            offset_x_px: 1.0,
            offset_y_px: 2.0,
            color: Rgba::BLACK,
        });
        let text = StyledText {
            runs: vec![StyledRun::styled("Hi", style)],
        };
        let lines = layout(&text, 1000.0);
        assert_eq!(lines.len(), 1);
        let s = &lines[0].runs[0].style;
        assert_eq!(
            s.outline,
            Some(Outline {
                width_px: 3.0,
                color: Rgba::RED
            })
        );
        assert_eq!(
            s.shadow,
            Some(Shadow {
                offset_x_px: 1.0,
                offset_y_px: 2.0,
                color: Rgba::BLACK
            })
        );
    }

    #[test]
    fn missing_font_returns_clean_error() {
        let reg = FontRegistry::new();
        assert!(matches!(
            reg.resolve("NoSuchFont", false, false, false),
            Err(RichTextError::FontNotFound(_, _))
        ));
        // With the system fallback registered, fallback resolves.
        let reg = FontRegistry::with_system_fallback();
        assert_eq!(
            reg.resolve("NoSuchFont", false, false, true).unwrap().id,
            "system-fallback"
        );
        // But without asking for fallback, still an error.
        assert!(reg.resolve("NoSuchFont", false, false, false).is_err());
    }

    #[test]
    fn missing_variant_does_not_resolve_to_a_differently_styled_face() {
        let mut reg = FontRegistry::new();
        reg.register(FontImport {
            id: "family-bold".into(),
            family: "Family".into(),
            file_name: "Family-Bold.ttf".into(),
            format: FontFormat::Ttf,
            licence: "OFL-1.1".into(),
            bold: true,
            italic: false,
        })
        .unwrap();
        assert!(reg.resolve("Family", false, false, false).is_err());
        let fallback = FontRegistry::with_system_fallback();
        let selected = fallback.resolve("Family", true, true, true).unwrap();
        assert!(!selected.bold && !selected.italic);
    }

    #[test]
    fn register_records_licence_and_rejects_bad_format() {
        let mut reg = FontRegistry::new();
        assert!(reg
            .register(FontImport {
                id: "open-sans".into(),
                family: "Open Sans".into(),
                file_name: "OpenSans-Regular.ttf".into(),
                format: FontFormat::Ttf,
                licence: "OFL-1.1".into(),
                bold: false,
                italic: false,
            })
            .is_ok());
        assert_eq!(reg.licences()["Open Sans"], "OFL-1.1");
        let mut mismatch = FontImport {
            id: "bad-font".into(),
            family: "Bad Font".into(),
            file_name: "BadFont.ttf".into(),
            format: FontFormat::Otf,
            licence: "MIT".into(),
            bold: false,
            italic: false,
        };
        assert!(reg.register(mismatch.clone()).is_err());
        assert!(!reg.fonts.iter().any(|font| font.id == "bad-font"));
        mismatch.file_name = "BadFont.otf".into();
        reg.register(mismatch).unwrap();
        let mut second = reg
            .fonts
            .iter()
            .find(|font| font.id == "bad-font")
            .unwrap()
            .clone();
        second.id = "bad-font-bold".into();
        second.bold = true;
        second.licence = "Apache-2.0".into();
        reg.register(second).unwrap();
        let grouped = reg.grouped_licences();
        assert_eq!(grouped["Bad Font"], vec!["MIT", "Apache-2.0"]);
        assert!(reg.resolve("Open Sans", false, false, false).is_ok());
        // .woff is not importable in v0.1.
        let bad = reg.register(FontImport {
            id: "bad".into(),
            family: "Bad".into(),
            file_name: "bad.woff".into(),
            format: FontFormat::Ttf,
            licence: "OFL-1.1".into(),
            bold: false,
            italic: false,
        });
        assert!(matches!(bad, Err(RichTextError::UnsupportedFormat(_, _))));
        let error = FontFormat::from_file_name("face.woff").unwrap_err();
        assert!(error.to_string().contains("unsupported format '.woff'"));
        assert!(reg.resolve("Bad", false, false, false).is_err());
    }

    #[test]
    fn dialogue_seam_produces_one_styled_run() {
        let st = styled_from_dialogue_text("Welcome, traveller.", Rgba::YELLOW);
        assert_eq!(st.runs.len(), 1);
        assert_eq!(st.plain_text(), "Welcome, traveller.");
        assert_eq!(st.runs[0].style.color, Rgba::YELLOW);
        let json = serde_json::to_string(&st).unwrap();
        let back: StyledText = serde_json::from_str(&json).unwrap();
        assert_eq!(st, back);
    }

    #[test]
    fn layout_preserves_literal_spaces_and_newline_boundaries() {
        for input in ["a  b", "  a", "a  ", "   ", "a  \nb", "a\n  b", "a \n b"] {
            let lines = layout(&StyledText::plain(input), 1000.0);
            assert_eq!(
                lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                input
            );
            for line in &lines {
                assert_eq!(
                    line.runs
                        .iter()
                        .map(|run| run.text.as_str())
                        .collect::<String>(),
                    line.text
                );
            }
        }
    }

    #[test]
    fn empty_text_layouts_to_one_empty_line() {
        let lines = layout(&StyledText::plain(""), 100.0);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "");
        assert_eq!(lines[0].height_px, 0.0);
    }
}

#[cfg(test)]
trait ConcatText {
    fn concat_text(&self) -> String;
}
#[cfg(test)]
impl ConcatText for Vec<LaidOutLine> {
    fn concat_text(&self) -> String {
        self.iter().map(|l| l.text.as_str()).collect()
    }
}
