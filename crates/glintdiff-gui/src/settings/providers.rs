//! Providers: how the pull requests and the issues are reached.

use glintdiff_core::config::SecretStatus;
use glintdiff_core::provider_setup::{ProviderKind, SetupField};
use glintdiff_core::settings_changes::SettingId;
use rune::{El, col, row};

use super::apply::RAW_SECRET;
use super::page::{
    Cx, Group, Line, Row, Tone, about, choice, list_notice, note_el, secret_badge, text_field,
};

/// The width of a text field beside its title.
const FIELD_WIDTH: f32 = 270.0;
const METHOD_TITLE: &str = "Connect using";

pub(super) fn groups<'a>(cx: &Cx<'a>) -> Vec<Group<'a>> {
    ProviderKind::ALL
        .into_iter()
        .map(|kind| {
            let words = words(cx, kind);
            let form = cx.s.settings.providers.get(kind);
            let mut rows = Vec::new();
            for field in form.visible_fields() {
                let id = SettingId::Provider(kind, field);
                if field == SetupField::Method {
                    rows.push(Row::setting(id, METHOD_TITLE, &words, move |cx| {
                        method(cx, kind)
                    }));
                    rows.push(Row::note(move |cx| help(cx, kind)));
                } else {
                    let title = form.field_info(field).label;
                    rows.push(Row::setting(id, title, &words, move |cx| {
                        text_row(cx, kind, field)
                    }));
                }
            }
            Group::new(format!("{} — {}", kind.title(), kind.purpose()), rows)
        })
        .collect()
}

/// What a provider is found by: its name, its purpose and every way to connect to it.
fn words(cx: &Cx<'_>, kind: ProviderKind) -> String {
    let form = cx.s.settings.providers.get(kind);
    let mut words = format!(
        "providers {} {} connection connect using mcp token env keychain",
        kind.title(),
        kind.purpose()
    );
    for method in kind.methods() {
        words.push(' ');
        words.push_str(method.label());
    }
    for field in form.visible_fields() {
        let info = form.field_info(field);
        for part in [info.label, info.hint] {
            words.push(' ');
            words.push_str(part);
        }
    }
    words
}

fn method(cx: &Cx<'_>, kind: ProviderKind) -> El {
    let form = cx.s.settings.providers.get(kind);
    let id = SettingId::Provider(kind, SetupField::Method);
    let key = format!("settings-{}-method", kind.key());
    let labels: Vec<&str> = kind.methods().iter().map(|m| m.short_label()).collect();
    let (control, width) = choice(
        cx,
        &format!("{key}-choice"),
        &format!("{} connection", kind.title()),
        &labels,
        Some(form.method_index()),
        move |st, at| {
            st.change_provider(kind, id, |form| form.set_method_index(at));
        },
    );
    Line::new(key, METHOD_TITLE)
        .about(form.method.label())
        .of(id)
        .control(control, width)
        .draw(cx)
}

/// What the chosen way needs, and what of it is missing.
fn help(cx: &Cx<'_>, kind: ProviderKind) -> El {
    let form = cx.s.settings.providers.get(kind);
    let id = kind.key();
    let help = about(&format!("settings-{id}-help"), form.help(), cx);
    let Some(problem) = form.problem() else {
        return help;
    };
    col().w_full().pb(8.0).child(help).child(note_el(
        &format!("settings-{id}-problem"),
        &format!("{problem} The connection from before is used until then."),
        Tone::Warn,
        cx,
    ))
}

/// Key of the field of the MCP server.
pub(super) fn server_input_key(kind: ProviderKind) -> String {
    format!(
        "settings-{}-{}-input",
        kind.key(),
        SetupField::McpServer.key()
    )
}

fn text_row(cx: &Cx<'_>, kind: ProviderKind, field: SetupField) -> El {
    let form = cx.s.settings.providers.get(kind);
    let info = form.field_info(field);
    let id = SettingId::Provider(kind, field);
    let key = format!("settings-{}-{}", kind.key(), field.key());
    let label = format!("{} {}", kind.title(), info.label);
    let input = text_field(cx, id, &key, &label, info.placeholder, Some(FIELD_WIDTH));
    let (control, width) = if field.is_secret() {
        (
            row()
                .gap(8.0)
                .center_y()
                .child(secret_badge(form.secret_status(field), cx))
                .child(input),
            FIELD_WIDTH + 70.0,
        )
    } else {
        (input, FIELD_WIDTH)
    };
    // What a new address of the server took out.
    let notice = list_notice(cx, id, &format!("{key}-notice"), None);
    let mut line = Line::new(key, info.label)
        .about(info.hint)
        .of(id)
        .control(control, width);
    if field.is_secret() && form.secret_status(field) == SecretStatus::Invalid {
        line = line.note("raw", RAW_SECRET, Tone::Problem);
    }
    if let Some(notice) = notice {
        line = line.under(notice);
    }
    line.draw(cx)
}
