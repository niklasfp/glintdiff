//! Review assistant UI for `glintdiff-gui`: the inspector tab and the Settings section.
//!
//! Transcript, quick actions, citations, and the setup form all come from
//! `glintdiff_core::assistant` / `glintdiff_core::assistant_setup`, shared with the TUI; this
//! module only lays them out with Rune.

use std::borrow::Cow;

use glintdiff_core::assistant::{ChatEntry, ToolStatus};
use glintdiff_core::assistant_setup::{self, AssistantField, FieldKind};
use glintdiff_core::comment_labels::display_name;
use glintdiff_core::config::SecretStatus;
use glintdiff_core::store::DiffSide;
use rune::{Cursor, El, Tx, col, el, row, text};
use rune_kit::{Kit, SegmentedControl, Switch, TextInput};

use glintdiff_core::settings_changes::SettingId;

use crate::settings::trusted::append_trusted_group;
use crate::settings::{
    Marks, secret_badge, setting_row, setting_row_stacked, settings_group, text_edit_from,
};
use crate::theme::GuiTheme;
use crate::views::tag_color;
use crate::{ASSISTANT_INPUT_KEY, AppState};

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

fn pill_button<F>(
    key: String,
    label: &str,
    fg: rune::Color,
    theme: &GuiTheme,
    kit: &Kit,
    f: F,
) -> El
where
    F: Fn(&mut AppState) + 'static,
{
    row()
        .key(key)
        .px(8.0)
        .py(3.0)
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .fill(theme.bg)
        .border(1.0, theme.border_subtle)
        .on_press(f)
        .child(text(label).font(theme.small(kit)).color(fg))
}

/// Body of the inspector's Assistant tab: quick actions, transcript, draft comments,
/// citations, and the question box.
pub fn render_assistant_body(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let chat = s.shown_assistant();
    let code = s.code_mode();
    let enabled = s.app_config.assistant.is_enabled();
    let ctx = s.assistant_context();
    let mut stack = col().key("assistant-body").w_full().gap(8.0);
    if s.is_read_only_browse() {
        stack = stack.child(
            text(glintdiff_core::refs::BROWSE_AI_NOTE)
                .key("assistant-browse-note")
                .w_full()
                .wrap()
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }

    // The `[Ask | Code]` toggle, or the `Read-only` badge where Code Mode is not offered.
    if let Some(mode_row) = crate::code_mode_ui::render_mode_row(s, theme, kit) {
        stack = stack.child(mode_row);
    }

    // Why Code Mode cannot run with this agent, once the reviewer asked for it.
    if let Some(note) = crate::code_mode_ui::render_agent_note(s, theme, kit) {
        stack = stack.child(note);
    }

    // Quick actions of this view and mode for what is currently focused, grouped two per row and
    // wrapped when a narrow drawer has no room for both on one line.
    let mut actions = col().key("assistant-quick-actions").w_full().gap(6.0);
    for pair in s.quick_actions().chunks(2) {
        let mut line = row().w_full().gap(6.0).flex_wrap();
        for &action in pair {
            let available = enabled && !chat.busy && action.prompt(&ctx).is_some();
            line = line.child(pill_button(
                format!("assistant-quick-{}", action.key()),
                action.label(),
                match (available, code) {
                    (false, _) => theme.muted,
                    (true, true) => theme.warn,
                    (true, false) => theme.accent,
                },
                theme,
                kit,
                move |st: &mut AppState| st.run_assistant_quick_action(action),
            ));
        }
        actions = actions.child(line);
    }
    stack = stack.child(actions);

    // Transcript.
    if chat.entries.is_empty() {
        let (headline, detail) = if code {
            (
                "Code Mode: ask the agent to change code in this worktree.".to_string(),
                format!(
                    "It reads files without asking, but asks you before opening .env and \
                     Git-ignored files, and before every edit, command and web fetch. Agent: {}",
                    s.app_config.assistant.summary()
                ),
            )
        } else if enabled {
            (
                "Ask the review assistant about this diff.".to_string(),
                format!("Backend: {}", s.app_config.assistant.summary()),
            )
        } else {
            (
                "The review assistant is off.".to_string(),
                "Open Settings → Review Assistant and choose Claude Code, the Anthropic API, or an OpenAI-compatible API.".to_string(),
            )
        };
        stack = stack.child(
            col()
                .key("assistant-empty")
                .w_full()
                .gap(4.0)
                .child(text(headline).wrap().font(theme.ui(kit)).color(theme.ink))
                .child(
                    text(detail)
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        );
    }
    for (idx, entry) in chat.entries.iter().enumerate() {
        stack = stack.child(match entry {
            ChatEntry::User { text: body } => col()
                .key(format!("assistant-user-{idx}"))
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(theme.selected_bg)
                .child(
                    text(body.clone())
                        .wrap()
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                ),
            ChatEntry::Assistant {
                text: body,
                streaming,
            } => render_answer(s, idx, body, *streaming, theme, kit),
            ChatEntry::Tool {
                summary, status, ..
            } => {
                let color = match status {
                    ToolStatus::Running => theme.warn,
                    ToolStatus::Done => theme.muted,
                    ToolStatus::Failed => theme.crit,
                };
                row()
                    .key(format!("assistant-tool-{idx}"))
                    .px(8.0)
                    .py(3.0)
                    .gap(6.0)
                    .radius(10.0)
                    .fill(theme.bg)
                    .border(1.0, theme.border_subtle)
                    .child(
                        text(status.badge())
                            .font(theme.mono_small(kit))
                            .color(color),
                    )
                    .child(
                        col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                            text(summary.clone())
                                .truncate()
                                .font(theme.mono_small(kit))
                                .color(theme.ink_secondary),
                        ),
                    )
            }
            ChatEntry::Notice { text: body } => {
                col().key(format!("assistant-notice-{idx}")).w_full().child(
                    text(body.clone())
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.warn),
                )
            }
            ChatEntry::Error { text: body } => col()
                .key(format!("assistant-error-{idx}"))
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(theme.crit.alpha(0.12))
                .child(
                    text(body.clone())
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.crit),
                ),
            ChatEntry::Permission { prompt, decision } => {
                crate::code_mode_ui::render_permission_entry(idx, prompt, *decision, theme, kit)
            }
            ChatEntry::FilesModified { count } => {
                row().key(format!("code-files-entry-{idx}")).w_full().child(
                    text(format!("◆ {}", files_modified_note(*count)))
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
            }
        });
    }
    // What the last Code Mode turn changed, one press from Review View.
    if let Some(count) = s.code_files_chip() {
        stack = stack.child(crate::code_mode_ui::render_files_chip(count, theme, kit));
    }

    // Jumpable citations from the latest answer.
    let citations = if code {
        Vec::new()
    } else {
        s.assistant_citations()
    };
    if !citations.is_empty() {
        let mut chips = col().key("assistant-citations").w_full().gap(4.0);
        for (idx, citation) in citations.into_iter().enumerate() {
            let label = citation.label();
            chips = chips.child(
                row()
                    .key(format!("assistant-cite-{idx}"))
                    .px(8.0)
                    .py(3.0)
                    .radius(5.0)
                    .cursor(Cursor::Pointer)
                    .fill(theme.bg)
                    .border(1.0, theme.border_subtle)
                    .on_press(move |st: &mut AppState, tx: &mut Tx| {
                        st.navigate_to_target(
                            citation.path.clone(),
                            citation.line,
                            DiffSide::New,
                            true,
                            Some(tx),
                        );
                    })
                    .child(
                        col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                            text(format!("↪ {label}"))
                                .truncate()
                                .font(theme.mono_small(kit))
                                .color(theme.accent),
                        ),
                    ),
            );
        }
        stack = stack.child(chips);
    }

    // Draft comments proposed by agents; nothing is a review comment until accepted.
    if !chat.proposals.is_empty() {
        stack = stack.child(
            text(format!("PROPOSED COMMENTS ({})", chat.proposals.len()))
                .font(theme.section_heading(kit))
                .color(theme.muted),
        );
        for proposal in &chat.proposals {
            let id = proposal.id;
            stack = stack.child(
                col()
                    .key(format!("assistant-proposal-{id}"))
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .gap(6.0)
                    .radius(6.0)
                    .fill(theme.comment_bg)
                    .border(1.0, theme.border)
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(crate::views::tag_icon(
                                s.comment_labels.icon(&proposal.label),
                                tag_color(&proposal.label, theme),
                                theme.ui_semibold(kit).size,
                            ))
                            .child(
                                text(display_name(&proposal.label))
                                    .key(format!("assistant-proposal-tag-{id}"))
                                    .font(theme.ui_semibold(kit))
                                    .color(tag_color(&proposal.label, theme)),
                            )
                            .children(proposal.blocking.then(|| {
                                crate::views::blocking_chip(
                                    format!("assistant-proposal-blocking-{id}"),
                                    theme,
                                    kit,
                                )
                            }))
                            .child(
                                col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                                    text(proposal.location())
                                        .truncate()
                                        .font(theme.mono_small(kit))
                                        .color(theme.accent),
                                ),
                            ),
                    )
                    .child(
                        text(proposal.body.clone())
                            .wrap()
                            .font(theme.ui(kit))
                            .color(theme.ink),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .child(el().grow(1.0))
                            .child(pill_button(
                                format!("assistant-proposal-dismiss-{id}"),
                                "Dismiss",
                                theme.muted,
                                theme,
                                kit,
                                move |st: &mut AppState| st.dismiss_proposal(id),
                            ))
                            .child(pill_button(
                                format!("assistant-proposal-accept-{id}"),
                                "Add as comment",
                                theme.good,
                                theme,
                                kit,
                                move |st: &mut AppState| st.accept_proposal(id),
                            )),
                    ),
            );
        }
    }

    // Activity line and question box.
    if let Some(activity) = chat.activity() {
        stack = stack.child(
            row()
                .key("assistant-activity")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(text(activity).font(theme.small(kit)).color(theme.warn))
                .child(el().grow(1.0))
                .child(pill_button(
                    "assistant-stop".to_string(),
                    "Stop",
                    theme.crit,
                    theme,
                    kit,
                    |st: &mut AppState| st.cancel_assistant(),
                )),
        );
    }
    // A request of the agent that waits shows above the question box, which keeps the
    // keyboard if it has it: a key meant for the box never answers the agent.
    if code && let Some(prompt) = chat.waiting_permission() {
        stack = stack.child(crate::code_mode_ui::render_permission_card(
            s, prompt, theme, kit,
        ));
    }
    let input = TextInput::new(&s.assistant_input)
        .label(if code {
            "Ask the Code Mode agent"
        } else {
            "Ask the review assistant"
        })
        .placeholder(if code {
            glintdiff_core::assistant::code_mode::CODE_MODE_PLACEHOLDER
        } else if enabled {
            "Ask about this diff…"
        } else {
            "Assistant is off — enable it in Settings"
        })
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.assistant_input)
        .on_submit(|st: &mut AppState, _| st.submit_assistant_input())
        .build(kit);
    stack = stack.child(col().key(ASSISTANT_INPUT_KEY).w_full().child(input));
    stack.child(
        row()
            .w_full()
            .gap(6.0)
            .child(pill_button(
                "assistant-clear".to_string(),
                "Clear",
                theme.muted,
                theme,
                kit,
                |st: &mut AppState| st.clear_assistant(),
            ))
            .child(el().grow(1.0))
            .child(pill_button(
                "assistant-send".to_string(),
                "Ask",
                theme.accent,
                theme,
                kit,
                |st: &mut AppState| st.submit_assistant_input(),
            )),
    )
}

/// An answer: Markdown, once it was prepared. While it is written, a mark at its end says that
/// more is coming.
fn render_answer(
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

/// What a turn that changed files leaves in the transcript; the chip under it opens them.
fn files_modified_note(count: usize) -> String {
    if count == 1 {
        "1 file modified".to_string()
    } else {
        format!("{count} files modified")
    }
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
