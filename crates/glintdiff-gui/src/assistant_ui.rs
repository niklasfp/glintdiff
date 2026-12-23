//! An answer of the assistant's in the conversation. The panel around it is in
//! `assistant_panel_ui`.

use rune::{El, col, text};
use rune_kit::Kit;

use crate::AppState;
use crate::theme::GuiTheme;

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
