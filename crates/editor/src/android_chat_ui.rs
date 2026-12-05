//! Chat-specific Android layout and dispatch. Kept separate from the
//! general touch UI so the chat controls can consume `ChatSession`
//! without putting its non-cloneable runtime inside `AndroidUiState`.

use super::*;
use crate::chat::ChatSession;

impl AndroidLayout {
    /// Reserve chat-history rows for the review column: as many
    /// as fit in the window above the input once the suggestions
    /// + Apply have their rows (up to three, none when even the
    /// review itself overflows — the scroll offset below then
    /// covers the rest). With no review there is no Apply row to
    /// reserve for, so the plain-chat three rows stand.
    pub fn chat_review_message_row_count(&self, suggestion_count: usize) -> usize {
        if suggestion_count == 0 {
            return 3;
        }
        let row_h = LIST_ROW_DP * self.density;
        let window = (self.chat_input_rect().y - self.content.y).max(0.0);
        let fits = (window / row_h).floor() as usize;
        fits.saturating_sub(suggestion_count.saturating_add(1))
            .clamp(0, 3)
    }

    /// Scroll offset (px) of the review column — history rows +
    /// suggestion rows + Apply, one continuous list. The column
    /// is scrollable: when it is taller than the window above the
    /// input, it scrolls up (whole rows only, so a row is always
    /// fully visible or fully hidden — never half-drawn over the
    /// top bar) just far enough that Apply ends at the input top.
    /// Zero whenever everything fits. The offset is derived, not
    /// user-driven: no scroll gesture is wired yet, so rows
    /// scrolled off the top (history first, then the earliest
    /// suggestions on the smallest screens) cannot be scrolled
    /// back to until a drag gesture lands — Apply and the latest
    /// suggestions are always the visible ones.
    pub fn chat_review_scroll_offset(&self, suggestion_count: usize) -> f32 {
        if suggestion_count == 0 {
            return 0.0;
        }
        let row_h = LIST_ROW_DP * self.density;
        let message_rows = self.chat_review_message_row_count(suggestion_count);
        let total = row_h * (message_rows + suggestion_count + 1) as f32;
        let window = (self.chat_input_rect().y - self.content.y).max(0.0);
        if total <= window {
            return 0.0;
        }
        let offset = ((total - window) / row_h).ceil() * row_h;
        // Never scroll Apply itself above the viewport top.
        offset.min(row_h * (message_rows + suggestion_count) as f32)
    }

    /// History rows for the review column, shifted by the same
    /// scroll offset as the suggestions + Apply so the column
    /// stays one continuous list (see
    /// `chat_review_scroll_offset`).
    pub fn chat_review_message_rows(&self, suggestion_count: usize) -> Vec<PxRect> {
        let offset = self.chat_review_scroll_offset(suggestion_count);
        self.chat_message_rows(self.chat_review_message_row_count(suggestion_count))
            .into_iter()
            .map(|mut row| {
                row.y -= offset;
                row
            })
            .collect()
    }

    /// Balance suggestion rows follow the reserved chat-message rows.
    /// Each suggestion row is a 48dp touch target. The rows are
    /// shifted by the review scroll offset (see
    /// `chat_review_scroll_offset`); on a small screen the earliest
    /// rows scroll above the content top and the draw code skips
    /// them — they are never drawn half-over the top bar.
    pub fn chat_balance_rows(&self, count: usize) -> Vec<PxRect> {
        let row_h = LIST_ROW_DP * self.density;
        let message_rows = self.chat_review_message_row_count(count);
        let offset = self.chat_review_scroll_offset(count);
        let start_y = self.content.y + row_h * message_rows as f32 - offset;
        (0..count)
            .map(|i| PxRect {
                x: self.content.x,
                y: start_y + row_h * i as f32,
                w: self.content.w,
                h: row_h,
            })
            .collect()
    }

    /// Full-width Apply checked tweaks row immediately below the
    /// suggestions. It is absent when there is no review to apply.
    /// The scroll offset keeps it ending at or above the input top
    /// even when the column overflows (see
    /// `chat_review_scroll_offset`).
    pub fn chat_balance_apply_rect(&self, count: usize) -> PxRect {
        let row_h = LIST_ROW_DP * self.density;
        let message_rows = self.chat_review_message_row_count(count);
        let offset = self.chat_review_scroll_offset(count);
        PxRect {
            x: self.content.x,
            y: self.content.y + row_h * (message_rows + count) as f32 - offset,
            w: self.content.w,
            h: row_h,
        }
    }
}

/// Handle a chat-panel touch with the actual session. Suggestion
/// selection is stored on `ChatSession`; applying is delegated to its
/// live-gated application method, never to the model or UI state.
pub fn handle_tap_with_chat(
    ui: &mut AndroidUiState,
    editor: &mut EditorState,
    chat: &mut ChatSession,
    x: f32,
    y: f32,
) -> TapOutcome {
    if ui.panel != AndroidPanel::Chat {
        let result = handle_tap(ui, editor, x, y);
        if matches!(result, TapOutcome::PanelSwitched(_)) {
            ui.chat_input_focused = false;
        }
        return result;
    }

    // Tabs keep their normal priority and leave the chat session alive.
    for (i, tab) in ui.layout.tab_rects.iter().enumerate() {
        if tab.contains(x, y) {
            let panel = AndroidPanel::ALL[i];
            ui.chat_input_focused = false;
            ui.switch_panel(panel);
            sync_editor_tab(editor, panel);
            return TapOutcome::PanelSwitched(panel);
        }
    }
    if ui.layout.top_bar.contains(x, y) {
        return TapOutcome::NoOp;
    }
    if ui.layout.chat_input_rect().contains(x, y) {
        ui.chat_input_focused = true;
        return TapOutcome::ChatInputFocused;
    }
    if ui.layout.chat_send_rect().contains(x, y) {
        ui.chat_input_focused = false;
        return TapOutcome::ChatSendRequested;
    }

    for (index, row) in ui
        .layout
        .chat_balance_rows(chat.balance_suggestions().len())
        .iter()
        .enumerate()
    {
        if !row.contains(x, y) {
            continue;
        }
        let Some(review) = chat.balance_suggestions().get(index) else {
            return TapOutcome::NoOp;
        };
        if review.status.is_some() {
            return TapOutcome::NoOp;
        }
        let accepted = !review.suggestion.accepted;
        if chat.set_balance_suggestion_accepted(index, accepted) {
            return TapOutcome::BalanceSuggestionToggled { index, accepted };
        }
        return TapOutcome::NoOp;
    }

    let count = chat.balance_suggestions().len();
    if count > 0 && ui.layout.chat_balance_apply_rect(count).contains(x, y) {
        return match chat.apply_accepted_balance_suggestions(editor) {
            Ok(summary) => {
                ui.chat_status = summary.clone();
                TapOutcome::BalanceApplied { summary }
            }
            Err(message) => {
                ui.chat_status = message.clone();
                TapOutcome::BalanceApplyFailed { message }
            }
        };
    }
    TapOutcome::NoOp
}

/// Submit the Android chat draft through the shared session. A failed
/// send keeps the draft and keyboard focus so the user can correct or
/// retry; a successful turn clears the input.
pub fn send_chat_with_session(
    ui: &mut AndroidUiState,
    editor: &mut EditorState,
    chat: &mut ChatSession,
) -> TapOutcome {
    let input = ui.chat_input.clone();
    if input.trim().is_empty() {
        let message = "Type a message first.".to_string();
        ui.chat_status = message.clone();
        ui.focus_chat_input();
        return TapOutcome::ChatSendFailed { message };
    }
    ui.chat_status.clear();
    match chat.send(editor, &input) {
        Ok(turn) => {
            ui.clear_chat_input();
            TapOutcome::ChatSent { reply: turn.reply }
        }
        Err(error) => {
            let message = error.to_string();
            ui.chat_status = format!("Send failed: {message}");
            ui.focus_chat_input();
            TapOutcome::ChatSendFailed { message }
        }
    }
}

/// Overlay rectangles plus readable chat labels, recent messages,
/// balance values, rationale, checkbox state and apply outcome.
pub fn ui_overlay_rects_with_chat(
    ui: &AndroidUiState,
    editor: &EditorState,
    chat: Option<&ChatSession>,
) -> Vec<PxRectColour> {
    let mut rects = ui_overlay_rects(ui, editor);
    let density = ui.layout.density;
    for (panel, tab) in AndroidPanel::ALL.iter().zip(ui.layout.tab_rects.iter()) {
        let label = match panel {
            AndroidPanel::Viewport2d => "2D",
            AndroidPanel::Viewport3d => "3D",
            AndroidPanel::Objects => "OBJECTS",
            AndroidPanel::Inspector => "INSP",
            AndroidPanel::Events => "EVENTS",
            AndroidPanel::Mods => "MODS",
            AndroidPanel::Modeling => "MODEL",
            AndroidPanel::Chat => "CHAT",
            AndroidPanel::Bindings => "BIND",
            AndroidPanel::Scripts => "SCRIPTS",
        };
        push_text(
            &mut rects,
            label,
            tab.x + 4.0 * density,
            tab.y + 22.0 * density,
            (tab.w - 8.0 * density).max(0.0),
            density,
            [0.96, 0.97, 1.0, 1.0],
        );
    }
    if ui.panel != AndroidPanel::Chat {
        return rects;
    }

    let suggestions = chat
        .map(|session| session.balance_suggestions())
        .unwrap_or(&[]);
    // Review-column viewport: the window above the input. Rows
    // the scroll offset pushed above it (history first) are
    // dropped here, so neither their background nor their text is
    // ever drawn half-over the top bar — rows are whole-row
    // aligned (see `chat_review_scroll_offset`), so a row is
    // fully inside this window or fully outside it.
    let viewport_top = ui.layout.content.y;
    let viewport_bottom = ui.layout.chat_input_rect().y;
    let rows: Vec<PxRect> = ui
        .layout
        .chat_review_message_rows(suggestions.len())
        .into_iter()
        .filter(|row| row.y + row.h > viewport_top && row.y < viewport_bottom)
        .collect();
    let text_colour = [0.90, 0.92, 0.97, 1.0];
    if ui.chat_status.is_empty() {
        let messages = chat.map(|session| session.messages()).unwrap_or_default();
        let start = messages.len().saturating_sub(3);
        for (row, message) in rows.iter().zip(messages.iter().skip(start)) {
            let label = match message.role {
                crate::chat::ChatRole::User => "YOU: ",
                crate::chat::ChatRole::Assistant => "AI: ",
                crate::chat::ChatRole::Tool => "TOOL: ",
            };
            push_text(
                &mut rects,
                &format!("{label}{}", message.content),
                row.x + 8.0 * density,
                row.y + 17.0 * density,
                (row.w - 16.0 * density).max(0.0),
                density,
                text_colour,
            );
        }
        if messages.is_empty() && !rows.is_empty() {
            push_text(
                &mut rects,
                "CHAT READY",
                rows[0].x + 8.0 * density,
                rows[0].y + 17.0 * density,
                (rows[0].w - 16.0 * density).max(0.0),
                density,
                text_colour,
            );
        }
    } else {
        let messages = chat.map(|session| session.messages()).unwrap_or_default();
        let message_row_count = rows.len().saturating_sub(1);
        let recent = messages
            .iter()
            .rev()
            .take(message_row_count)
            .collect::<Vec<_>>();
        for (row, message) in rows.iter().take(message_row_count).zip(recent.iter().rev()) {
            let label = match message.role {
                crate::chat::ChatRole::User => "YOU: ",
                crate::chat::ChatRole::Assistant => "AI: ",
                crate::chat::ChatRole::Tool => "TOOL: ",
            };
            push_text(
                &mut rects,
                &format!("{label}{}", message.content),
                row.x + 8.0 * density,
                row.y + 17.0 * density,
                (row.w - 16.0 * density).max(0.0),
                density,
                text_colour,
            );
        }
        if let Some(row) = rows.last() {
            push_text(
                &mut rects,
                &ui.chat_status,
                row.x + 8.0 * density,
                row.y + 17.0 * density,
                (row.w - 16.0 * density).max(0.0),
                density,
                text_colour,
            );
        }
    }

    for (index, (row, review)) in ui
        .layout
        .chat_balance_rows(suggestions.len())
        .iter()
        .zip(suggestions.iter())
        .enumerate()
    {
        // Rows the scroll offset pushed above the viewport are
        // not drawn at all (same viewport rule as the message
        // rows above — the index is kept, so the visible rows
        // still pair with their own suggestions).
        if row.y + row.h <= viewport_top || row.y >= viewport_bottom {
            continue;
        }
        rects.push(PxRectColour {
            rect: *row,
            colour: if index % 2 == 0 {
                colours::ROW_EVEN
            } else {
                colours::ROW_ODD
            },
        });
        let title = format!(
            "{} {:.1} > {:.1}",
            review.suggestion.kind.as_str().replace('_', " "),
            review.suggestion.before,
            review.suggestion.after
        );
        let detail = review
            .status
            .as_deref()
            .unwrap_or(&review.suggestion.rationale);
        push_text(
            &mut rects,
            &title,
            row.x + 8.0 * density,
            row.y + 8.0 * density,
            (row.w - 72.0 * density).max(0.0),
            density,
            text_colour,
        );
        push_text(
            &mut rects,
            detail,
            row.x + 8.0 * density,
            row.y + 27.0 * density,
            (row.w - 72.0 * density).max(0.0),
            density,
            [0.72, 0.76, 0.84, 1.0],
        );
        let box_size = MIN_TAP_TARGET_DP * density;
        let checkbox = PxRect {
            x: row.x + row.w - box_size,
            y: row.y + (row.h - box_size) * 0.5,
            w: box_size,
            h: box_size,
        };
        rects.push(PxRectColour {
            rect: checkbox,
            colour: if review.status.is_some() {
                colours::CHECKBOX_OFF
            } else if review.suggestion.accepted {
                colours::CHECKBOX_ON
            } else {
                colours::CHECKBOX_OFF
            },
        });
        if review.suggestion.accepted && review.status.is_none() {
            push_text(
                &mut rects,
                "X",
                checkbox.x + 15.0 * density,
                checkbox.y + 16.0 * density,
                12.0 * density,
                density,
                [1.0, 1.0, 1.0, 1.0],
            );
        }
    }

    if !suggestions.is_empty() {
        let apply = ui.layout.chat_balance_apply_rect(suggestions.len());
        // Apply is kept inside the viewport by the scroll offset
        // (see `chat_balance_apply_rect`); the guard is for
        // absurd screen sizes where even one row cannot fit — the
        // input below still draws.
        if apply.y + apply.h > viewport_top && apply.y < viewport_bottom {
            let has_selection = suggestions
                .iter()
                .any(|review| review.suggestion.accepted && review.status.is_none());
            rects.push(PxRectColour {
                rect: apply,
                colour: if has_selection {
                    colours::TAB_ACTIVE
                } else {
                    colours::PLACEHOLDER
                },
            });
            push_text(
                &mut rects,
                "APPLY CHECKED TWEAKS",
                apply.x + 8.0 * density,
                apply.y + 17.0 * density,
                (apply.w - 16.0 * density).max(0.0),
                density,
                text_colour,
            );
        }
    }

    let input = ui.layout.chat_input_rect();
    push_text(
        &mut rects,
        &format!("> {}", ui.chat_input),
        input.x + 8.0 * density,
        input.y + 17.0 * density,
        (input.w - 16.0 * density).max(0.0),
        density,
        text_colour,
    );
    let send = ui.layout.chat_send_rect();
    push_text(
        &mut rects,
        "SEND",
        send.x + 8.0 * density,
        send.y + 17.0 * density,
        (send.w - 16.0 * density).max(0.0),
        density,
        text_colour,
    );
    rects
}

pub(super) fn push_text(
    rects: &mut Vec<PxRectColour>,
    text: &str,
    x: f32,
    y: f32,
    max_width: f32,
    density: f32,
    colour: [f32; 4],
) {
    let scale = (2.0 * density).max(1.0);
    let advance = 4.0 * scale;
    let max_chars = (max_width / advance).floor().max(0.0) as usize;
    for (index, character) in text.chars().take(max_chars).enumerate() {
        let pattern = glyph_3x5(character);
        for (row, bits) in pattern.iter().enumerate() {
            for column in 0..3 {
                if bits & (1 << (2 - column)) != 0 {
                    rects.push(PxRectColour {
                        rect: PxRect {
                            x: x + advance * index as f32 + scale * column as f32,
                            y: y + scale * row as f32,
                            w: scale,
                            h: scale,
                        },
                        colour,
                    });
                }
            }
        }
    }
}

/// 3×5 pixel glyphs, enough for compact chat labels and review rows.
/// Unknown Unicode is rendered as a visible question-mark glyph.
fn glyph_3x5(character: char) -> [u8; 5] {
    match character.to_ascii_uppercase() {
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b101, 0b111, 0b111, 0b111, 0b101],
        'O' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b010, 0b101, 0b101, 0b111, 0b011],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b110, 0b001, 0b010, 0b100, 0b111],
        '3' => [0b110, 0b001, 0b010, 0b001, 0b110],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b110, 0b001, 0b110],
        '6' => [0b011, 0b100, 0b110, 0b101, 0b010],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b010, 0b101, 0b010, 0b101, 0b010],
        '9' => [0b010, 0b101, 0b011, 0b001, 0b110],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        ',' => [0b000, 0b000, 0b000, 0b010, 0b100],
        ':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        ';' => [0b000, 0b010, 0b000, 0b010, 0b100],
        '>' => [0b100, 0b010, 0b001, 0b010, 0b100],
        '→' => [0b100, 0b010, 0b001, 0b010, 0b100],
        '<' => [0b001, 0b010, 0b100, 0b010, 0b001],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        '_' => [0b000, 0b000, 0b000, 0b000, 0b111],
        '/' => [0b001, 0b001, 0b010, 0b100, 0b100],
        '\\' => [0b100, 0b100, 0b010, 0b001, 0b001],
        '!' => [0b010, 0b010, 0b010, 0b000, 0b010],
        '?' => [0b110, 0b001, 0b010, 0b000, 0b010],
        '+' => [0b000, 0b010, 0b111, 0b010, 0b000],
        '(' => [0b001, 0b010, 0b010, 0b010, 0b001],
        ')' => [0b100, 0b010, 0b010, 0b010, 0b100],
        '=' => [0b000, 0b111, 0b000, 0b111, 0b000],
        ' ' => [0; 5],
        _ => [0b110, 0b001, 0b010, 0b000, 0b010],
    }
}

#[cfg(feature = "android-ui")]
pub fn render_android_frame_with_chat(
    renderer: &renderer::Renderer,
    ui: &AndroidUiState,
    editor: &EditorState,
    chat: Option<&ChatSession>,
) -> anyhow::Result<Vec<u8>> {
    let width = ui.layout.screen_w as u32;
    let height = ui.layout.screen_h as u32;
    let paths = super::script_draw_overlay(
        editor,
        matches!(
            ui.panel,
            AndroidPanel::Viewport2d | AndroidPanel::Viewport3d
        ),
    )?;
    let rects: Vec<renderer::UiRect> = ui_overlay_rects_with_chat(ui, editor, chat)
        .iter()
        .map(|item| {
            renderer::UiRect::new(
                item.rect.x,
                item.rect.y,
                item.rect.w,
                item.rect.h,
                item.colour,
            )
        })
        .collect();
    renderer.render_to_image_with_paths_under_overlay(
        &editor.scene,
        width,
        height,
        &rects,
        &paths,
        &[],
    )
}

#[cfg(feature = "android-ui")]
pub fn present_android_frame_with_chat(
    renderer: &renderer::Renderer,
    presenter: &mut renderer::Presenter,
    ui: &AndroidUiState,
    editor: &EditorState,
    chat: Option<&ChatSession>,
) -> anyhow::Result<bool> {
    let paths = super::script_draw_overlay(
        editor,
        matches!(
            ui.panel,
            AndroidPanel::Viewport2d | AndroidPanel::Viewport3d
        ),
    )?;
    let rects: Vec<renderer::UiRect> = ui_overlay_rects_with_chat(ui, editor, chat)
        .iter()
        .map(|item| {
            renderer::UiRect::new(
                item.rect.x,
                item.rect.y,
                item.rect.w,
                item.rect.h,
                item.colour,
            )
        })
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
    use serde_json::json;

    fn balancing_chat() -> (ChatSession, EditorState) {
        let mut editor = EditorState::new_empty("Android balance review");
        editor.set_ai_enabled(true);
        editor.set_ai_balance_enabled(true);
        editor
            .add_object(engine_core::GameObject::sprite_2d(
                "obj-goblin",
                "Goblin",
                "goblin.png",
            ))
            .expect("balance target must be added");
        let mut assist = editor.ai_assist.clone();
        assist.max_ticks = 1;
        let mut chat = ChatSession::new_without_byok().expect("chat session must start");
        chat.set_ai_assist(&assist);
        chat.call_mcp_tool(
            &mut editor,
            ai_balance::mcp::RUN_TOOL_NAME,
            &json!({"target_id": "obj-goblin", "target_name": "Goblin", "runs": 1}),
        )
        .expect("explicit balance run should generate a review");
        (chat, editor)
    }

    #[test]
    fn review_rows_and_apply_action_are_touchable_and_do_not_overlap_input() {
        for (width, height, density) in [
            (360.0, 480.0, 1.0),
            (360.0, 640.0, 1.0),
            (720.0, 1280.0, 2.0),
        ] {
            let layout = AndroidLayout::compute(width, height, density);
            let suggestions = layout.chat_balance_rows(3);
            assert_eq!(suggestions.len(), 3);
            assert!(suggestions
                .iter()
                .all(|row| row.h >= MIN_TAP_TARGET_DP * density));
            let apply = layout.chat_balance_apply_rect(3);
            assert!(apply.h >= MIN_TAP_TARGET_DP * density);
            assert!(apply.y + apply.h <= layout.chat_input_rect().y);
            assert!(layout.chat_input_rect().h >= MIN_TAP_TARGET_DP * density);
        }
    }

    #[test]
    fn android_review_taps_toggle_only_user_choices_and_apply_through_chat_session() {
        let (mut chat, mut editor) = balancing_chat();
        assert_eq!(chat.balance_suggestions().len(), 3);
        let mut ui = AndroidUiState::new(720.0, 1920.0, 2.0);
        ui.switch_panel(AndroidPanel::Chat);

        let row = ui.layout.chat_balance_rows(3)[0];
        let (x, y) = row.center();
        assert_eq!(
            handle_tap_with_chat(&mut ui, &mut editor, &mut chat, x, y),
            TapOutcome::BalanceSuggestionToggled {
                index: 0,
                accepted: true
            }
        );
        assert!(chat.balance_suggestions()[0].suggestion.accepted);
        assert!(chat.balance_suggestions()[1..]
            .iter()
            .all(|review| !review.suggestion.accepted));

        let apply = ui.layout.chat_balance_apply_rect(3);
        let (x, y) = apply.center();
        let outcome = handle_tap_with_chat(&mut ui, &mut editor, &mut chat, x, y);
        assert!(
            matches!(outcome, TapOutcome::BalanceApplied { .. }),
            "{outcome:?}"
        );
        assert!(ui.chat_status.contains("Applied 1 selected tweak"));
        assert_eq!(
            chat.balance_suggestions()[0].status.as_deref(),
            Some("Applied: enemy.health → 80.00")
        );
        assert!(chat.balance_suggestions()[1..]
            .iter()
            .all(|review| review.status.is_none()));
    }

    #[test]
    fn android_review_apply_rechecks_live_gates_and_does_not_mutate_when_disabled() {
        let (mut chat, mut editor) = balancing_chat();
        let row = AndroidLayout::compute(720.0, 1920.0, 2.0).chat_balance_rows(3)[0];
        let mut ui = AndroidUiState::new(720.0, 1920.0, 2.0);
        ui.switch_panel(AndroidPanel::Chat);
        let (x, y) = row.center();
        handle_tap_with_chat(&mut ui, &mut editor, &mut chat, x, y);
        editor.set_ai_enabled(false);

        let before = serde_json::to_value(&editor.scene).unwrap();
        let apply = ui.layout.chat_balance_apply_rect(3);
        let (x, y) = apply.center();
        let outcome = handle_tap_with_chat(&mut ui, &mut editor, &mut chat, x, y);
        assert!(matches!(
            outcome,
            TapOutcome::BalanceApplyFailed { ref message }
                if message.contains("AI difficulty balancing is disabled")
        ));
        assert_eq!(serde_json::to_value(&editor.scene).unwrap(), before);
        assert!(chat.balance_suggestions()[0].status.is_none());
    }

    #[test]
    fn chat_input_buffer_requires_focus_and_backspaces_unicode_safely() {
        let mut ui = AndroidUiState::new(720.0, 1280.0, 2.0);
        ui.push_chat_input("ignored");
        assert!(ui.chat_input().is_empty());
        ui.chat_input_focused = true;
        ui.push_chat_input("café");
        ui.backspace_chat_input();
        assert_eq!(ui.chat_input(), "caf");
        ui.clear_chat_input();
        assert!(ui.chat_input().is_empty());
        assert!(!ui.chat_input_focused());
    }

    #[test]
    fn android_send_dispatch_uses_the_shared_chat_session_and_preserves_failed_draft() {
        let mut chat = ChatSession::new_without_byok().expect("chat session must start");
        let mut editor = EditorState::new_empty("Android chat send");
        let mut ui = AndroidUiState::new(720.0, 1280.0, 2.0);
        ui.switch_panel(AndroidPanel::Chat);
        ui.focus_chat_input();
        ui.push_chat_input("hello from Android");

        let outcome = send_chat_with_session(&mut ui, &mut editor, &mut chat);
        assert!(matches!(
            outcome,
            TapOutcome::ChatSendFailed { ref message } if message.contains("no BYOK")
        ));
        assert_eq!(ui.chat_input(), "hello from Android");
        assert!(ui.chat_input_focused());
        assert!(ui.chat_status.contains("no BYOK"));
        assert_eq!(chat.messages().len(), 1);
        assert_eq!(chat.messages()[0].content, "hello from Android");
    }

    #[test]
    fn bitmap_chat_font_draws_actual_text_pixels() {
        let mut ui = AndroidUiState::new(720.0, 1280.0, 2.0);
        ui.switch_panel(AndroidPanel::Chat);
        let editor = EditorState::new_empty("Font");
        let rects = ui_overlay_rects_with_chat(&ui, &editor, None);
        assert!(rects.iter().any(|item| {
            item.colour == [0.90, 0.92, 0.97, 1.0] && item.rect.w < 10.0 && item.rect.h < 10.0
        }));
        assert_eq!(glyph_3x5('A'), [0b010, 0b101, 0b111, 0b101, 0b101]);
    }

    #[test]
    fn android_tabs_include_readable_chat_label_even_before_opening_chat() {
        let ui = AndroidUiState::new(360.0, 640.0, 1.0);
        let editor = EditorState::new_empty("Tab labels");
        let rects = ui_overlay_rects_with_chat(&ui, &editor, None);
        let chat_tab = ui.layout.tab_rects[AndroidPanel::ALL
            .iter()
            .position(|panel| *panel == AndroidPanel::Chat)
            .unwrap()];
        assert!(rects.iter().any(|item| {
            item.colour == [0.96, 0.97, 1.0, 1.0]
                && chat_tab.contains(item.rect.x, item.rect.y)
                && item.rect.w < 10.0
                && item.rect.h < 10.0
        }));
    }
}
