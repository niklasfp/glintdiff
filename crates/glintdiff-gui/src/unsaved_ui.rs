//! What leaving would lose, and the question about it.
//!
//! [`AppState::unsaved_drafts`] is the one list of what is typed and not saved or sent, and of
//! what is still being written. A quit ([`crate::quit_ui`]) and a switch to other work
//! ([`crate::repository_ui`]) ask about it with the same dialog, which shows a line or two of
//! each text and where it was written, so that nobody has to guess what is about to go.

use std::borrow::Cow;

use glintdiff_core::assistant::code_mode::AssistantMode;
use glintdiff_core::autolink_settings::PatternScope;
use glintdiff_core::review_threads::location_label;
use glintdiff_core::thread_actions::{REPLY_DRAFT, ThreadAction};
use rune::{Cursor, El, Key, ScrollSpec, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::theme::GuiTheme;
use crate::thread_actions_ui::ThreadDialog;

/// The lines of a text the question shows.
const SHOWN_LINES: usize = 2;
/// The characters of a text that are laid out for those lines.
const SHOWN_CHARS: usize = 400;

/// Something that would be lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unsaved {
    /// What it is, as the question names it.
    pub(crate) what: Cow<'static, str>,
    /// Where it was written: a line of a file, a pull request.
    pub(crate) place: Option<String>,
    /// How it starts, in one line. `None` for what has no text to show, and for what is typed in
    /// Settings, which can be a secret.
    pub(crate) text: Option<String>,
}

impl Unsaved {
    /// Something named by `what` alone.
    pub(crate) fn named(what: impl Into<Cow<'static, str>>) -> Self {
        Self {
            what: what.into(),
            place: None,
            text: None,
        }
    }

    pub(crate) fn text(what: &'static str, place: Option<String>, text: &str) -> Self {
        Self {
            place,
            text: Some(start_of(text)),
            ..Self::named(what)
        }
    }
}

/// Compares what it is, not what is written in it.
impl PartialEq<&str> for Unsaved {
    fn eq(&self, what: &&str) -> bool {
        self.what == *what
    }
}

/// The start of `text` in one line.
fn start_of(text: &str) -> String {
    // The spaces between words are made one each; more than this of the text is never read.
    let read: String = text.trim().chars().take(4 * SHOWN_CHARS).collect();
    let line = read.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut start: String = line.chars().take(SHOWN_CHARS).collect();
    if start.len() < line.len() || read.len() < text.trim().len() {
        start.push('…');
    }
    start
}

impl AppState {
    /// What a switch would lose: text the reviewer typed and has not saved or sent, and an
    /// answer that is still being written.
    ///
    /// Looks at the text buffers directly rather than the modal-open flags, so text that was
    /// hidden without being explicitly cancelled is never silently lost.
    pub(crate) fn unsaved_drafts(&self) -> Vec<Unsaved> {
        let typed = |edit: &rune::TextEdit| !edit.text.trim().is_empty();
        let mut drafts = Vec::new();
        if typed(&self.composer_body) {
            drafts.push(Unsaved::text(
                "The comment you are writing",
                Some(self.composer_place()),
                &self.composer_body.text,
            ));
        }
        if typed(&self.publish_summary) {
            drafts.push(Unsaved::text(
                "The review summary you are writing",
                self.summary_is_for(),
                &self.publish_summary.text,
            ));
        }
        drafts.extend(self.changes.finish.unsaved());
        drafts.extend(self.unsaved_replies());
        if typed(&self.assistant_input) {
            drafts.push(Unsaved::text(
                "The question to the assistant you have not sent",
                None,
                &self.assistant_input.text,
            ));
        }
        if self
            .assistant_runners
            .is_busy(AssistantMode::ReviewReadOnly)
        {
            drafts.push(Unsaved::named("The answer the assistant is still writing"));
        }
        if self.assistant_runners.is_busy(AssistantMode::Code) {
            drafts.push(Unsaved::named(
                "The change the Code Mode agent is still making",
            ));
        }
        if self.patterns_ui.writes(PatternScope::Repository) {
            let draft = &self.patterns_ui.form.draft;
            drafts.push(Unsaved::text(
                match draft.editing {
                    Some(_) => "The issue link pattern you are editing",
                    None => "The issue link pattern you are adding",
                },
                None,
                &format!("{} {}", draft.prefix, draft.template),
            ));
        }
        let name = &self.queue.save_view_name;
        if self.queue.save_view.is_some() && typed(name) {
            let what = "The name of the view you are saving";
            drafts.push(Unsaved::text(what, None, &name.text));
        }
        drafts
    }

    /// The replies to threads on GitHub: the one in the dialog, the ones that wait for their
    /// thread's composer to open again, and the one that is being sent.
    fn unsaved_replies(&self) -> Vec<Unsaved> {
        let threads = self.pr_threads();
        let place = |id: &str| {
            let thread = threads.iter().find(|thread| thread.id == id)?;
            Some(location_label(thread))
        };
        let (open, confirmed) = match &self.thread_dialog {
            Some(ThreadDialog::Reply { thread_id }) => (Some(thread_id.as_str()), None),
            Some(ThreadDialog::Confirm { pending, .. }) => match &pending.action {
                ThreadAction::Reply(body) => (Some(pending.thread_id.as_str()), Some(body)),
                _ => (None, None),
            },
            None => (None, None),
        };
        let written = match self.thread_reply.text.trim() {
            "" => confirmed.map(String::as_str),
            typed => Some(typed),
        };
        let mut replies = Vec::new();
        if let Some(written) = written {
            replies.push(Unsaved::text(REPLY_DRAFT, open.and_then(place), written));
        }
        for kept in self.thread_actions.kept_replies(threads) {
            // The text of the open composer is what became of the one that was kept.
            if written.is_none() || open != Some(kept.thread_id) {
                let place = kept.thread.map(location_label);
                replies.push(Unsaved::text(kept.draft(), place, kept.text));
            }
        }
        if self.thread_actions.reply_on_its_way()
            && let Some(sent) = self.thread_actions.running()
            && let ThreadAction::Reply(body) = &sent.action
        {
            replies.push(Unsaved::text(
                "The reply GitHub has not taken yet",
                place(&sent.thread_id),
                body,
            ));
        }
        replies
    }
}

/// Element keys of a question about unsaved text.
pub(crate) struct UnsavedConfirmKeys {
    pub(crate) scrim: &'static str,
    pub(crate) layer: &'static str,
    pub(crate) dialog: &'static str,
    /// The list, which scrolls when the window is too low for it.
    pub(crate) drafts: &'static str,
    pub(crate) discard: &'static str,
    pub(crate) keep: &'static str,
}

/// Scrolls the list `drafts` of a question with `key`. Whether it was a key that scrolls.
pub(crate) fn scroll_key(drafts: &'static str, key: &Key, tx: &mut Tx) -> bool {
    match key {
        Key::Down | Key::PageDown => tx.scroll_page(drafts, 1),
        Key::Up | Key::PageUp => tx.scroll_page(drafts, -1),
        Key::Home => tx.scroll_to_y(drafts, 0.0),
        Key::End => tx.scroll_to_bottom(drafts),
        _ => return false,
    }
    true
}

/// Mounts the question whether `drafts` can go. The filled button is the one `Enter` presses:
/// **Keep editing**, until the other one is chosen.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mount_unsaved_confirm_dialog(
    keys: UnsavedConfirmKeys,
    title: &'static str,
    drafts: &[Unsaved],
    discard_label: &'static str,
    discard_selected: bool,
    on_discard: impl Fn(&mut AppState, &mut Tx) + 'static,
    on_keep: impl Fn(&mut AppState, &mut Tx) + 'static,
    theme: &GuiTheme,
    kit: &Kit,
    overlays: &mut Vec<El>,
) {
    let list = col()
        .key(keys.drafts)
        .role("group")
        .label("What would be lost")
        .w_full()
        .shrink()
        .min_h(0.0)
        .gap(6.0)
        .scroll(ScrollSpec::default())
        .children(drafts.iter().map(|draft| draft_card(draft, theme, kit)));

    let button = |key: &'static str, label: &'static str, selected: bool, danger: bool| {
        let (fill, ink) = match (selected, danger) {
            (true, false) => (theme.accent, theme.on_accent),
            (true, true) => (theme.crit, theme.bg),
            (false, true) => (theme.bg, theme.crit),
            (false, false) => (theme.bg, theme.ink),
        };
        GuiTheme::beside_field(
            row()
                .key(key)
                .role("button")
                .label(label)
                .checked(selected)
                .px(12.0)
                .fill(fill)
                .border(1.0, if selected { fill } else { theme.border })
                .cursor(Cursor::Pointer)
                .child(text(label).font(theme.ui_semibold(kit)).color(ink)),
            kit,
        )
    };

    let dialog = col()
        .key(keys.dialog)
        .role("dialog")
        .label(title)
        .w(520.0)
        .shrink()
        .min_h(0.0)
        .radius(9.0)
        .padding(18.0)
        .gap(12.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(text(title).font(theme.ui_semibold(kit)).color(theme.ink))
                .child(
                    text("This will be lost. Saved comments and review marks are kept.")
                        .wrap()
                        .font(theme.ui(kit))
                        .color(theme.muted),
                ),
        )
        .child(kit.scroll_bar(list))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(el().grow(1.0))
                .child(
                    button(keys.discard, discard_label, discard_selected, true)
                        .on_press(on_discard),
                )
                .child(
                    button(keys.keep, "Keep editing", !discard_selected, false).on_press(on_keep),
                ),
        );

    let layer = col()
        .key(keys.layer)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .pb(24.0)
        .items_center()
        .child(crate::dialog_ui::modal_trap(dialog, keys.dialog));

    overlays.push(crate::dialog_ui::scrim(keys.scrim, theme));
    overlays.push(layer);
}

/// One thing that would be lost: what it is, where it was written and how it starts.
fn draft_card(draft: &Unsaved, theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(3.0)
        .radius(6.0)
        .fill(theme.panel)
        .child(
            text(draft.what.to_string())
                .wrap()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .children(draft.place.as_ref().map(|place| {
            // The end of a path says more than its start.
            text(place.clone())
                .truncate_head()
                .font(theme.mono_small(kit))
                .color(theme.muted)
        }))
        .children(draft.text.as_ref().map(|start| {
            text(start.clone())
                .max_lines(SHOWN_LINES)
                .font(theme.ui(kit))
                .color(theme.ink)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_of_a_text_is_one_line_and_says_when_there_is_more() {
        assert_eq!(start_of("  One\n\ntwo\tthree \n"), "One two three");
        let long = start_of(&"æ".repeat(SHOWN_CHARS + 1));
        assert_eq!(long.chars().count(), SHOWN_CHARS + 1);
        assert!(long.ends_with('…'));
        let whole = "æ".repeat(SHOWN_CHARS);
        assert_eq!(start_of(&whole), whole);
        let words = start_of(&"word ".repeat(1000));
        assert!(words.chars().count() <= SHOWN_CHARS + 1);
        assert!(words.ends_with('…'));
    }
}
