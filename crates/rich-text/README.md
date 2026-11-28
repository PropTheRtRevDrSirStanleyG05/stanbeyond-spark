# rich-text — rich text + font system

Styled text as data, a font registry, and a headless layout
function. No GPU, no rasterizer: this crate is the model only.

## Model

- `StyledText` = ordered `StyledRun`s; each run is text + a
  `TextStyle` (font family, size, bold/italic, colour, optional
  `Outline` {width, colour}, optional `Shadow` {offset, colour}).
  All serde, so styled text lives in the project JSON.
- `FontRegistry`: importable font files are **references only**
  (`FontImport` {id, family, file name, format, licence, bold,
  italic}). The crate never reads font bytes.
- `layout(text, max_width_px) -> Vec<LaidOutLine>`: word-wrap with
  hard-break of over-long words, `\n` breaks, per-line width /
  height / runs as plain numbers.

## Fonts: no bundled fonts

Only the user-supplied fonts are importable (TTF/OTF only; `.woff`
and anything else is rejected with a clean error). The single
built-in entry is the documented **system fallback**
(`system-fallback`, no file, licence "system font — supplied by
the OS, not bundled"), used only when the caller asks for fallback.
`FontRegistry::resolve` without fallback returns
`RichTextError::FontNotFound` — a missing font is a clean error,
never a silent substitution. Every registered font records its
licence (`FontRegistry::licences()` feeds the editor's credits view).

## Headless measurement — honest limit

`layout` estimates a glyph advance as `font_size * 0.6` (bold
`* 0.65`). That is a deterministic **layout estimate** for tests,
wrapping, and the editor's approximate preview — NOT real shaping,
kerning, or ligatures. The renderer must re-measure with the real
font before drawing; line breaks computed here are the editor's
working breaks.

## Dialogue seam

The dialogue crate (`crates/dialogue`) stores plain `String` text.
`styled_from_dialogue_text(text, speaker_color) -> StyledText`
turns a dialogue node's line into a one-run styled text for the
dialogue box / HUD. The dialogue worker (round-2 item 13) calls
this when showing a line; the HUD editor (round-3A item 22) uses
`StyledText` directly for dialogue boxes, health-bar labels, and
menus.

## Editor seam

- Dialogue box / HUD editor: style runs via dropdowns (font
  family, size) + checkboxes (bold/italic) + colour pickers
  (colour, outline, shadow).
- Font-import dropdown lists `FontRegistry::families()`; import
  goes through `FontRegistry::register` (licence recorded per font).
- Renderer (not this crate): draws `LaidOutLine.runs` with real
  glyph metrics, outline stroke, and shadow offset.

## Tests (8, all in `src/lib.rs`)

Style runs serde round-trip (incl. outline + shadow); layout wraps
at the right width (`"Hello world this is a test"` at 60px →
`Hello` / `world` / `this` / `is a` / `test`); long word
hard-breaks and `\n` breaks; outline/shadow params preserved
through layout; missing font = clean error (fallback resolves only
when asked); licence recorded + `.woff` rejected; dialogue seam
one-run styled text; empty text → one empty line.
