//! Assistant: who answers, whether it may change code, and the worktrees that are trusted for
//! that.

use glintdiff_core::assistant_setup::{self, AssistantField, FieldKind};
use glintdiff_core::config::{AssistantBackend, SecretStatus};
use glintdiff_core::settings_changes::SettingId;
use rune::{El, col, row};
use rune_kit::Switch;

use super::apply::RAW_SECRET;
use super::page::{
    Cx, Group, Line, Row, Tone, about, chips, choice, list_notice, note_el, secret_badge,
    text_field,
};
use crate::AppState;

const WORDS: &str = "assistant ai review llm backend claude code cli anthropic openai compatible \
     api model base url api key env keychain effort tokens ollama openrouter azure conversation \
     history acp agent client protocol agy opencode gemini command";
/// More options than this are chips on lines of their own.
const MAX_BESIDE_TITLE: usize = 4;
/// The width of a text field beside its title.
const FIELD_WIDTH: f32 = 270.0;
/// Key of what the page says while an agent is being chosen.
const OPEN_AGENT_KEY: &str = "settings-assistant-open-agent";
const KEYS_NOTE: &str = "A key is read from the environment variable or the keychain entry you \
     name, when it is needed. It is never stored.";

pub(super) fn groups<'a>(cx: &Cx<'a>) -> Vec<Group<'a>> {
    let mut answers = Vec::new();
    let mut changes = Vec::new();
    for field in assistant_setup::visible_fields(&cx.config().assistant) {
        let info = field.info();
        let mut words = format!("{WORDS} {}", info.hint);
        let rows = if field == AssistantField::AllowCodeMode {
            words.push(' ');
            words.push_str(assistant_setup::CODE_MODE_SEARCH_TERMS);
            &mut changes
        } else {
            &mut answers
        };
        rows.push(Row::setting(
            SettingId::Assistant(field),
            info.label,
            words,
            move |cx| setting(cx, field),
        ));
        if field == AssistantField::Backend {
            rows.push(Row::note(help));
        }
    }
    let mut groups = vec![
        Group::new("Questions about the review", answers),
        Group::new("Changing code", changes),
    ];
    groups.push(super::trusted::group(cx));
    groups
}

fn row_key(field: AssistantField) -> String {
    format!("settings-assistant-{}", field.key())
}

/// Key of the field of the agent's command.
pub(super) fn command_input_key() -> String {
    format!("{}-input", row_key(AssistantField::AcpCommand))
}

/// What the chosen assistant needs, what of it is missing, and how a key is kept.
fn help(cx: &Cx<'_>) -> El {
    let assistant = &cx.config().assistant;
    let help = about(
        "settings-assistant-help",
        &format!("{} {KEYS_NOTE}", assistant_setup::help(assistant)),
        cx,
    );
    // While an agent is being chosen the row says what is missing, and who answers until then.
    let problem = assistant_setup::problem(assistant).filter(|_| !cx.s.settings.choosing_agent);
    match problem {
        Some(problem) => col().w_full().pb(8.0).child(help).child(note_el(
            "settings-assistant-problem",
            problem,
            Tone::Problem,
            cx,
        )),
        None => help,
    }
}

fn setting(cx: &Cx<'_>, field: AssistantField) -> El {
    let assistant = &cx.config().assistant;
    let info = field.info();
    let id = SettingId::Assistant(field);
    let key = row_key(field);
    let mut line = Line::new(key.clone(), info.label).of(id);
    line = match field.kind() {
        FieldKind::Choice => {
            let labels = assistant_setup::short_choices(field);
            let chosen = assistant_setup::choice_index(assistant, field);
            let pick = move |st: &mut AppState, at: usize| {
                if field == AssistantField::AcpAgent {
                    st.pick_agent(at);
                } else {
                    st.change_assistant(field, |assistant| {
                        assistant_setup::set_choice_index(assistant, field, at);
                    });
                }
            };
            let control_key = format!("{key}-choice");
            // The labels are short ones: the row spells the chosen one out.
            line = line.about(assistant_setup::value(assistant, field));
            if labels.len() > MAX_BESIDE_TITLE {
                line.under(chips(cx, &control_key, info.label, &labels, chosen, pick))
            } else {
                let (control, width) =
                    choice(cx, &control_key, info.label, &labels, Some(chosen), pick);
                line.control(control, width)
            }
        }
        FieldKind::Toggle => {
            let on = assistant_setup::toggle_value(assistant, field);
            let control = Switch::new(on)
                .label(info.label)
                .hide_label()
                .on_toggle(move |st: &mut AppState| {
                    st.change_setting(id, |c| {
                        assistant_setup::set_toggle(&mut c.assistant, field, !on);
                    });
                })
                .build(cx.kit)
                .key(format!("{key}-control"));
            line.about(info.hint).control(control, 44.0)
        }
        FieldKind::Text | FieldKind::Secret => {
            let input = text_field(
                cx,
                id,
                &key,
                info.label,
                info.placeholder,
                Some(FIELD_WIDTH),
            );
            let line = line.about(info.hint);
            if field.kind() == FieldKind::Secret {
                let status = assistant_setup::secret_status(assistant, field);
                let line = if status == SecretStatus::Invalid {
                    line.note("raw", RAW_SECRET, Tone::Problem)
                } else {
                    line
                };
                let control = row()
                    .gap(8.0)
                    .center_y()
                    .child(secret_badge(status, cx))
                    .child(input);
                line.control(control, FIELD_WIDTH + 70.0)
            } else {
                line.control(input, FIELD_WIDTH)
            }
        }
    };
    if field == AssistantField::AcpAgent
        && let Some(notice) = list_notice(cx, id, "settings-assistant-agent-notice", None)
    {
        line = line.under(notice);
    }
    // On the row that was changed: the assistant, or the agent in place of the one in use.
    let in_use = &cx.s.app_config.assistant;
    let open_row = if in_use.backend == AssistantBackend::Acp {
        AssistantField::AcpCommand
    } else {
        AssistantField::Backend
    };
    if cx.s.settings.choosing_agent && field == open_row {
        line = line.under(note_el(
            OPEN_AGENT_KEY,
            &assistant_setup::open_agent_note(in_use),
            Tone::Warn,
            cx,
        ));
    }
    // A row that has no effect with this assistant says why, and still changes.
    if let Some(note) = assistant_setup::note(assistant, field) {
        line = line.note("note", note, Tone::Warn);
    }
    line.draw(cx)
}
