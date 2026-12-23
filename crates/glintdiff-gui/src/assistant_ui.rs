//! An answer of the assistant's, and its section of Settings. The panel is in
//! `assistant_panel_ui`.
//!
//! The setup form comes from `glintdiff_core::assistant_setup`, shared with the TUI; this module
//! only lays it out with Rune.

use std::borrow::Cow;

use glintdiff_core::assistant_setup::{self, AssistantField, FieldKind};
use glintdiff_core::config::SecretStatus;
use rune::{El, Tx, col, row, text};
use rune_kit::{Kit, SegmentedControl, Switch, TextInput};

use glintdiff_core::settings_changes::SettingId;

use crate::AppState;
use crate::settings::trusted::append_trusted_group;
use crate::settings::{
    Marks, secret_badge, setting_row, setting_row_stacked, settings_group, text_edit_from,
};
use crate::theme::GuiTheme;

/// Search keywords for the Assistant settings section.
pub const ASSISTANT_SEARCH_TERMS: &str = "assistant ai review llm backend claude code cli anthropic openai compatible api \
     model base url api key env keychain effort tokens ollama openrouter azure conversation history \
     acp agent client protocol agy opencode gemini command";

/// Search text of one row of the Assistant section.
pub(crate) fn assistant_haystack(field: AssistantField) -> Cow<'static, str> {
    match field {
        AssistantField::AllowCodeMode => Cow::Owned(format!(
            "{ASSISTANT_SEARCH_TERMS} {}",
            assistant_setup::CODE_MODE_SEARCH_TERMS
        )),
        _ => Cow::Borrowed(ASSISTANT_SEARCH_TERMS),
    }
}

/// The most segments a choice has room for beside its title. One with more gets a line of its
/// own.
const MAX_SEGMENTS_BESIDE_TITLE: usize = 4;

/// An answer: Markdown, once it was prepared. While it is written, a mark at its end says that
/// more is coming.
pub(crate) fn render_answer(
    s: &AppState,
    index: usize,
    body: &str,
    streaming: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let mut answer = col()
        .key(format!("assistant-answer-{index}"))
        .w_full()
        .min_w(0.0)
        .px(2.0)
        .gap(10.0);
    let syn = crate::syntax::syntax_theme(theme, kit);
    match s.shown_answers().get(index) {
        Some(prepared) => {
            for (at, piece) in prepared.pieces().iter().enumerate() {
                let key = format!("assistant-answer-{index}-{at}");
                answer = answer.children(crate::description_ui::render_answer_piece(
                    &piece.value,
                    &key,
                    theme,
                    kit,
                    &syn,
                ));
            }
        }
        // It arrived since the last poll: the next frame has it.
        None => {
            answer = answer.child(
                text(body.to_string())
                    .wrap()
                    .font(theme.ui(kit))
                    .color(theme.ink),
            );
        }
    }
    if streaming {
        answer = answer.child(text("▍").font(theme.ui(kit)).color(theme.accent));
    }
    answer.selection_group(true)
}

/// Flips a switch of the section in the Settings draft.
pub(crate) fn toggle_setting(s: &mut AppState, field: AssistantField) {
    let on = !assistant_setup::toggle_value(&s.settings.draft.assistant, field);
    assistant_setup::set_toggle(&mut s.settings.draft.assistant, field, on);
    s.revalidate_settings();
}

/// Appends the Review Assistant settings group, built from the shared setup form.
pub(crate) fn append_assistant_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    let cfg = &s.settings.draft.assistant;
    let mut rows = Vec::new();
    for field in assistant_setup::visible_fields(cfg) {
        let id = SettingId::Assistant(field);
        if !marks.shows(id, query, &assistant_haystack(field)) {
            continue;
        }
        let info = field.info();
        let key = format!("settings-assistant-{}", field.key());
        let mut stacked = false;
        let control = match field.kind() {
            FieldKind::Choice => {
                let labels = assistant_setup::short_choices(field);
                stacked = labels.len() > MAX_SEGMENTS_BESIDE_TITLE;
                let segments =
                    SegmentedControl::new(&labels, Some(assistant_setup::choice_index(cfg, field)))
                        .label(info.label);
                let segments = if stacked {
                    segments.width(None)
                } else {
                    segments.fit()
                };
                segments
                    .on_pick(move |st: &mut AppState, i, _tx: &mut Tx| {
                        assistant_setup::set_choice_index(
                            &mut st.settings.draft.assistant,
                            field,
                            i,
                        );
                        if field == AssistantField::AcpAgent {
                            // A preset rewrites the command: show it in the command input too.
                            let command = assistant_setup::value(
                                &st.settings.draft.assistant,
                                AssistantField::AcpCommand,
                            );
                            st.settings
                                .assistant_edits
                                .insert(AssistantField::AcpCommand, text_edit_from(Some(&command)));
                        }
                        st.revalidate_settings();
                    })
                    .build(kit)
            }
            FieldKind::Toggle => Switch::new(assistant_setup::toggle_value(cfg, field))
                .label(info.label)
                .hide_label()
                .on_toggle(move |st: &mut AppState| toggle_setting(st, field))
                .build(kit),
            FieldKind::Text | FieldKind::Secret => {
                let fallback = rune::TextEdit::default();
                let edit = s.settings.assistant_edits.get(&field).unwrap_or(&fallback);
                let input = TextInput::new(edit)
                    .label(info.label)
                    .placeholder(info.placeholder)
                    .width(Some(260.0))
                    .on_edit(move |st: &mut AppState| {
                        st.settings.assistant_edits.entry(field).or_default()
                    })
                    .on_change(|st: &mut AppState, _| {
                        st.settings.sync_draft_from_text_edits();
                        st.revalidate_settings();
                    })
                    .build(kit);
                if field.kind() == FieldKind::Secret {
                    let status = assistant_setup::secret_status(cfg, field);
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(secret_badge(status, theme, kit))
                        .child(input)
                } else {
                    input
                }
            }
        };
        let description = match field.kind() {
            FieldKind::Secret
                if assistant_setup::secret_status(cfg, field) == SecretStatus::Invalid =>
            {
                "Raw keys are not accepted: enter an env var name or keychain:<service>".to_string()
            }
            // The segmented control uses compact labels; spell out the selection here.
            FieldKind::Choice => assistant_setup::value(cfg, field),
            _ => info.hint.to_string(),
        };
        let row = if stacked {
            setting_row_stacked(key.clone(), info.label, &description, control, theme, kit)
        } else {
            setting_row(key.clone(), info.label, &description, control, theme, kit)
        };
        // A row that has no effect with this assistant says why, and still changes.
        let row = match assistant_setup::note(cfg, field) {
            Some(note) => col().w_full().child(row).child(
                text(note)
                    .key(format!("{key}-note"))
                    .w_full()
                    .px(14.0)
                    .pb(11.0)
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.warn),
            ),
            None => row,
        };
        rows.push(marks.wrap(id, &key, theme, kit, row));
    }
    let has_settings = !rows.is_empty();
    if has_settings {
        body = body.child(settings_group("Review Assistant", rows, theme, kit));
    }
    body = append_trusted_group(s, theme, kit, query, marks, body);
    if !has_settings {
        return body;
    }
    if !marks.shows_extra(query, ASSISTANT_SEARCH_TERMS) {
        return body;
    }

    let mut notes = col()
        .key("settings-assistant-help")
        .w_full()
        .px(4.0)
        .gap(4.0)
        .child(
            text(assistant_setup::help(cfg))
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    if let Some(problem) = assistant_setup::problem(cfg) {
        notes = notes.child(
            text(problem)
                .key("settings-assistant-problem")
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }
    body.child(notes.child(
        text("API keys are read from the named environment variable or macOS Keychain entry; they are never stored.")
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted),
    ))
}

/// Text and secret-reference rows that need a backing text field in the Settings dialog.
pub fn assistant_text_fields() -> [AssistantField; 12] {
    AssistantField::TEXT_FIELDS
}
