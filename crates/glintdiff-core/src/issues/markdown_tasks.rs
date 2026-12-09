//! What an issue's Markdown description says beyond its prose: its task list (`- [ ]` /
//! `- [x]`) and its acceptance criteria section. Shared by every tracker.

use serde::{Deserialize, Serialize};

/// One entry of a Markdown task list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskItem {
    pub text: String,
    pub done: bool,
}

/// Most task items read out of one description.
pub const MAX_TASKS: usize = 200;

/// The task list items of `markdown`, in order: every line that is a list item (`-`, `*`, `+`
/// or `1.`) starting with `[ ]`, `[x]` or `[X]`. Items inside a fenced code block are not
/// tasks. At most [`MAX_TASKS`].
pub fn parse_tasks(markdown: &str) -> Vec<TaskItem> {
    let mut tasks = Vec::new();
    let mut fence: Option<&str> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        let Some(rest) = list_item_body(trimmed) else {
            continue;
        };
        let (done, text) = if let Some(text) = rest.strip_prefix("[ ]") {
            (false, text)
        } else if let Some(text) = rest
            .strip_prefix("[x]")
            .or_else(|| rest.strip_prefix("[X]"))
        {
            (true, text)
        } else {
            continue;
        };
        // `[ ]` must be followed by whitespace or end the line to be a task.
        if !(text.is_empty() || text.starts_with(char::is_whitespace)) {
            continue;
        }
        tasks.push(TaskItem {
            text: text.trim().to_string(),
            done,
        });
        if tasks.len() == MAX_TASKS {
            break;
        }
    }
    tasks
}

/// What follows the marker of a list item, or `None` for a line that is not one.
fn list_item_body(line: &str) -> Option<&str> {
    if let Some(rest) = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
    {
        return Some(rest.trim_start());
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 9 {
        return None;
    }
    let rest = &line[digits..];
    rest.strip_prefix(". ")
        .or_else(|| rest.strip_prefix(") "))
        .map(str::trim_start)
}

/// The headings that open an acceptance criteria section, compared without case, `#`s or a
/// trailing colon.
const CRITERIA_HEADINGS: [&str; 3] = ["acceptance criteria", "ac", "definition of done"];

/// The body of the description's "Acceptance criteria" (or "AC", or "Definition of done")
/// section: the lines after that heading up to the next Markdown heading. `None` when there
/// is no such section or it is empty.
pub fn extract_acceptance_criteria_section(desc: &str) -> Option<String> {
    let mut collecting = false;
    let mut lines = Vec::new();
    for line in desc.lines() {
        let lower = line.trim().to_ascii_lowercase();
        let clean_heading = lower
            .trim_start_matches('#')
            .trim_end_matches(':')
            .trim()
            .trim_matches('*')
            .trim_end_matches(':')
            .trim();
        if CRITERIA_HEADINGS.contains(&clean_heading) {
            if collecting && !lines.is_empty() {
                break;
            }
            collecting = true;
            continue;
        }
        if collecting {
            if line.trim_start().starts_with('#') && !lines.is_empty() {
                break;
            }
            lines.push(line);
        }
    }
    let joined = lines.join("\n").trim().to_string();
    (!joined.is_empty()).then_some(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_items_are_read_with_their_state_and_code_blocks_are_skipped() {
        let md = "Intro\n\n- [ ] write the parser\n- [x] add tests\n  * [X] nested done\n\
                  1. [ ] numbered\n- [link](x)\n- [ ]no space is no task\n- plain item\n\
                  ```\n- [ ] in code\n```\n+ [ ]\n";
        assert_eq!(
            parse_tasks(md),
            vec![
                TaskItem {
                    text: "write the parser".into(),
                    done: false
                },
                TaskItem {
                    text: "add tests".into(),
                    done: true
                },
                TaskItem {
                    text: "nested done".into(),
                    done: true
                },
                TaskItem {
                    text: "numbered".into(),
                    done: false
                },
                TaskItem {
                    text: String::new(),
                    done: false
                },
            ]
        );
    }

    #[test]
    fn task_items_are_capped() {
        let md = "- [ ] task\n".repeat(MAX_TASKS + 50);
        assert_eq!(parse_tasks(&md).len(), MAX_TASKS);
    }

    #[test]
    fn the_acceptance_criteria_section_is_found_under_each_of_its_names() {
        for heading in [
            "## Acceptance criteria",
            "AC:",
            "### Definition of Done",
            "**Acceptance Criteria:**",
        ] {
            let desc = format!("Intro text\n\n{heading}\n- one\n- two\n\n## Notes\nlater");
            assert_eq!(
                extract_acceptance_criteria_section(&desc).as_deref(),
                Some("- one\n- two"),
                "{heading}"
            );
        }
        assert_eq!(extract_acceptance_criteria_section("No section here"), None);
        assert_eq!(
            extract_acceptance_criteria_section("## Acceptance criteria\n\n## Next"),
            None
        );
    }
}
