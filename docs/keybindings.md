# Keybindings

The first table holds the keys of the terminal UI (`glintdiff`); `?` shows them inside it. The
desktop app (`glintdiff-gui`) has most of them too, under [In the desktop app](#in-the-desktop-app),
with a [table of its own](#the-windows-keys) for its tabs, its strip of open work and its
switcher. Where a key means something else there, that table counts.

| Key | Action |
| --- | --- |
| `j` / `k` (`↓` / `↑`) | Move the cursor of the pane that has the keyboard: the selection in the file navigator, the cursor line in the diff or the Source view, the row in the side panel |
| `h` / `l` (`←` / `→`) | Collapse / expand a group or directory, move focus between panes |
| `gg` / `G` (`Home` / `End`), `Ctrl-d` / `Ctrl-u`, `PageDown` / `PageUp` | Jump to the top / bottom, move half a page, move a page, in the pane that has the keyboard |
| `n` / `p` | Next / previous diff hunk, from any pane |
| `gd` / `Ctrl-]` (in the GUI also `⌘+Click` on macOS, `Ctrl+Click` on Windows and Linux) | Go to definition of the identifier under the cursor. In `glintdiff-gui` also from **Go to Definition** in the code's context menu (macOS and Windows) and in the command palette |
| `K` | Peek definition in a popup (in `glintdiff-gui` also from **Peek Definition** in the code's context menu on macOS and Windows, and in the command palette) |
| `Ctrl-o` / `Ctrl-i` | Jump back / forward in navigation history; the desktop app has two arrows for it left of the tabs |
| `Tab` / `Shift-Tab` | Cycle focus (`Files` → `Diff` → side panel), skipping a pane that is hidden. In `glintdiff-gui` a click in a pane gives it the keyboard too, and the pane that has it is drawn with a ring |
| `Enter` / `Space` | Activate the selected row: open a file, toggle a group or directory, jump to a symbol or comment; in the diff of `glintdiff`, show 20 more lines of the gap under the cursor (`E` in `glintdiff-gui`, where the cursor rests on lines only) |
| `v` / `V` | Toggle file `Reviewed` / cycle status (`Unreviewed` / `Reviewed` / `Flagged` / `Question`) |
| `x` / `X` | Toggle the hunk under the cursor `Reviewed` / flag it |
| `c` | Open the inline review comment composer on the cursor line (a new comment starts on Comment; `Tab` cycles the label: Blocker → Change → Question → Nit → Comment, then the labels of `[comments] labels`; in `glintdiff-gui` a click on a label selects it; typing `nit: ` at the start selects Nit). On a file that shows no lines (binary, over the size cap, a submodule pointer) the comment is about the file |
| `U` | Edit the selected comment in the composer: the one under the cursor in the `Comments` tab while the side panel has the keyboard, and in `glintdiff` also the card the diff cursor is on (`Edit` on a card in `glintdiff-gui`). A comment published to GitHub cannot be edited, nor can a thread from GitHub: the status line says so |
| `Ctrl-B` in the comment composer | Make the comment block, or stop it blocking (`⌘B` too, or a press on `Blocking`, in `glintdiff-gui`) |
| `R` / `o` | Resolve / reopen the selected comment in the `Comments` tab of the side panel, while the side panel has the keyboard (elsewhere `o` in `glintdiff-gui` toggles Diff and Source view). On a thread from GitHub they resolve / reopen it on GitHub after a confirmation (`Enter` or `y` sends, `Esc` or `n` sends nothing); in `glintdiff` also on the thread card the diff cursor is on, in `glintdiff-gui` also with the `Resolve` / `Reopen` button of a thread card. On a comment published to GitHub they resolve / reopen it here and then offer the same for its thread on GitHub, behind the same confirmation; in `glintdiff` also on its card the diff cursor is on |
| `c` on a thread from GitHub, or on a comment published to GitHub | Reply to it on GitHub (a published comment in the thread its copy is in, once a sync has read it): in the `Comments` tab while the side panel has the keyboard, in `glintdiff` also on the comment or thread card the diff cursor is on (`Reply` on the card in `glintdiff-gui`). `Enter` shows the reply in a confirmation, and only `Enter` or `y` there sends it; `Esc` puts the reply aside (it is kept for the thread) or, in the confirmation, goes back to it |
| `z` | Fold or open a comment card in the diff: in `glintdiff` the card the diff cursor is on, in `glintdiff-gui` the cards under the cursor line (a press on a card's chevron folds one); in the `Comments` tab, the comment under the cursor. Resolved and addressed comments start folded, and so do resolved and outdated threads from GitHub |
| `s` | Switch diff view (`Auto` ≥ 120 cols split / `Split` / `Unified`; in the desktop app Split or Unified, where Split [makes its room](features.md#the-changed-files)) |
| `w` / `W` | Hide or show changes of whitespace alone / soft-wrap |
| `E` / `F` | Expand `+20` context lines around the hunk under the cursor / toggle full file |
| `L` | Load a file above the size cap anyway |
| `O` (`o` in GUI) | Toggle the focused file between Diff and read-only Source view |
| `M` | Toggle a previewable file (Markdown, images, SVG in the GUI) between source and rendered preview; a changed Markdown or SVG file needs full-file context (`F`) first |
| `D` in Repo View | Open the file and line in the pane in Review View, at its closest hunk or line. A click on a line's gutter mark does the same in both apps |
| `B` in Repo View | Show the blame gutter beside the Source view: who last changed each line, with an age bar, and the full commit of the cursor line in a strip under it. `B` again hides it. In Review View it does nothing |
| `gb` / `Enter` on a blamed line, or a press on the gutter | Open the commit that last changed the cursor line in the commit inspector |
| `gp` in Repo View | Blame the parent of the cursor line's commit at the path the file had there, to peel back a formatting or refactor commit. `Ctrl-o` returns to the version you were reading |
| `+` / `-` / `0` / `*` (image preview, `glintdiff-gui`) | Zoom in / zoom out / fit to the pane / actual size (a click on the image also switches between fit and actual size) |
| `+` / `-` / `0` (Mermaid diagram, `glintdiff-gui`) | Zoom in / zoom out / return to the fitted size, while the pointer is on the diagram card or the diagram has focus. `⌘` or `Ctrl` with the wheel, or a pinch, zooms about the pointer. Drag pans while zoomed in. A plain wheel still scrolls the document, and at the fitted size a wide diagram still scrolls sideways. The terminal app does not draw diagrams, so it has none of these |
| `I` (preview of a changed image) | Compare the old and the new picture in the next way: 2-up, Swipe, Onion Skin, Difference in `glintdiff-gui`; Side by side, Flip, Difference in `glintdiff` (see [Features](features.md#comparing-a-changed-image)) |
| `<` / `>` (preview of a changed image) | `glintdiff-gui`: move the Swipe divider left / right, or make the new picture less / more opaque in Onion Skin, 5% at a time. `glintdiff`: show the old / the new picture in Flip |
| `t` | Go through the orders of the changed files: groups, folders, largest change first, by path, unreviewed first. The desktop app says the new one in the status bar and has them as a menu too, **Order** above the list; on Commits it goes through those of the files of a commit, without the last |
| `a` | Toggle navigator scope (`Changed` ↔ `All Files`) |
| `u` / `f` | Filter `Unreviewed only` / `Flagged or Stale only` (**Look again** in the desktop app) |
| `b` / `[` | Toggle the file navigator on the left |
| `\` / `gv` | Switch between **Review View** and **Repo View**. Repo View's header shows a `[Review | Repo]` switcher that does the same on a click; in a narrow terminal it falls back to a one-word `Repo` badge rather than disappear. Review View keeps its header unchanged. Each view keeps its own side panel tab, navigator position and last file |
| `gc` | In Repo View, cycle the navigator through `Files`, `Commits` and `Branches` |
| `j` / `k`, `gg` / `G`, `Ctrl-d` / `Ctrl-u`, `PageDown` / `PageUp` in the `Commits` navigator | Move the cursor over the commits (and, at the end, the **Load more commits** row), jump to the first or the last, move half a page or a page. `Enter` opens the commit under the cursor in the inspector, or loads the next page |
| `a` / `f` / `m` / `H` in the `Commits` navigator | Cycle the ref scope (the review's head ↔ every branch) / type into the message and author filter (`Enter` or `Esc` applies it) / show or hide merge commits / show the history of the file in the pane instead of the log (`H` again goes back). These keys belong to the navigator: with the main pane focused they are not taken |
| `j` / `k`, `gg` / `G`, `Ctrl-d` / `Ctrl-u`, `PageDown` / `PageUp` in the `Branches` navigator | Move the cursor over the worktrees, local branches, remote branches and tags, skipping the section headings; jump to the first or last row; move half a page or a page |
| `Enter` / `c` / `v` / `f` in the `Branches` navigator | Browse the selected branch, tag or commit read-only in Repo View (`Browsing <ref> · read-only`; `e` is refused, `Esc` returns to the working tree) / compare it with the review's base in Review View, with no checkout / show its commits in the `Commits` navigator / type into the filter (`Enter` or `Esc` applies it). On a worktree row, `Enter` switches to that worktree and `c` compares with it |
| In the commit inspector | `j` / `k`, `gg` / `G` and the page keys move over its lines while the main pane has the keyboard, whatever the navigator shows, including an inspector opened from `File Info`. `Enter` on **Open commit in Review View** reviews the commit (`DiffTarget::SingleCommit`); `Enter` on a file opens that file's diff from the commit; `Enter` on a parent opens that commit. `Esc` closes the inspector, and so does another view (`\`, `gv`, `D`), `gc` back to `Files`, or another file. `y` (in `glintdiff`) copies the first link in the row under the cursor. References in the message and the trailers are links; a parent row is not |
| In the `File Info` tab | `j` / `k` move over the rows and the recent commits; `Enter` opens the recent commit under the cursor in the inspector, or the **File history** row opens the commits list on the file's history. The tab is read on demand for the file in the pane |
| `i` / `]` | Toggle the side panel on the right / go to the next tab of the view shown. Review View: `Comments` / `AST` / `PR & Jira` / `AI`; Repo View: `AST` / `File Info` / `AI` |
| `1` / `2` / `3` / `4` | Show a side panel tab by its place in the view shown. Review View: `Comments` / `AST` / `PR & Jira` / `AI`; Repo View: `AST` / `File Info` / `AI`, where `4` does nothing. The panel opens when it is hidden, and the keyboard stays in the pane that has it |
| `gt` / `gT` | Show the next / previous tab of the side panel in the view shown, wrapping around, and open the panel when it is hidden. The keyboard stays in the pane that has it. `t` and `T` alone keep their meaning |
| `Enter` / `Space` in the `AST` tab | Jump to the symbol under the cursor: its first line in Source view; in Diff view its line on the new side, or on the old side for a removed symbol. `Ctrl-o` returns to where you were. The symbol you are reading is marked in the list. In `glintdiff-gui` the symbols are in the Outline below the files, with the same keys (see [In the desktop app](#in-the-desktop-app)) |
| `/` in the `AST` tab | Filter the symbol list as you type: fuzzy and case-insensitive on the name, and a kind label with a colon keeps that kind (`fn:`, `struct:parse`). `↓` / `↑` move through the matches, `Enter` jumps to the first match, `Esc` clears the filter. Everywhere else `/` is the fuzzy jump |
| `A` | Ask the review assistant (`Tab` cycles the quick actions of the view and mode on screen; `Esc` stops an answer, `C` clears the conversation) |
| `Enter` / `x` in the `AI` tab (`glintdiff`) | Accept a proposed draft comment or jump to a cited line / dismiss the draft. In `glintdiff-gui` a suggested comment has buttons, in the conversation and in the diff, and a cited line is a link |
| `ga` (both apps) | Switch the `AI` tab between Ask (read-only) and [Code Mode](assistant.md#code-mode), in both views of the checked-out worktree while `[assistant] allow_code_mode` is on. The first time in a worktree it asks whether to trust it (`Enter` or `y` trusts, `Esc`, `n` or `q` cancels). With a backend or agent that has no Code Mode it stays off and the tab says why, with a button that opens **Settings → Assistant** (`,` in `glintdiff`). In `glintdiff-gui` the `[Ask \| Code]` toggle at the top of the tab and **Assistant: Code Mode** in the command palette do the same |
| `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End` in the Code Mode trust question (`j` / `k`, `g` / `G` too in `glintdiff`) | Scroll the question's text when the window or terminal is too small for all of it. The buttons (`Enter: Trust and start Code Mode`, `Esc: Cancel`) stay in view below it; in `glintdiff` the bottom border says when there is more above or below, and the mouse wheel scrolls it in both apps |
| `y` / `Y` / `n` in the `AI` tab, Code Mode | Answer the agent's request while the side panel has the keyboard: allow it once / allow edits of files inside the worktree until you leave it (offered only for such an edit) / reject it. The card's buttons do the same. In `glintdiff` only `n` answers while the terminal is too low to show the request; in `glintdiff-gui` `y` and `Y` answer only once all of the card was in view, at once or by scrolling, and `n` also before that. The card leaves the keyboard where it is, so a key typed into the question box (an overlay in `glintdiff`, the box under the card in `glintdiff-gui`) stays text and never answers it; in `glintdiff-gui` click the card or press `Esc` in the box to answer with the keys. A key, like a button that allows, counts only half a second after the card is first seen, and a key held down never answers it in `glintdiff-gui`; in `glintdiff` a card key that comes within a quarter of a second of the last one is taken for a held key's repeat |
| `gy` (both apps) | Go to the request the Code Mode agent waits with, when the status line says `opencode asks to …` because its card is not on screen: opens the `AI` tab with the keyboard on the card. A click on that line does the same, and so does **Go to the Agent's Request** in the command palette of `glintdiff-gui` |
| `Ctrl-d` / `Ctrl-u`, `PageDown` / `PageUp` in the `AI` tab, Code Mode (`glintdiff`) | While a request waits that does not fit its card: scroll what it is about, a long command as well as a change; the answers stay in place and nothing is answered. The wheel over it does the same. Otherwise they scroll the conversation |
| `Enter` on `N files modified · Review changes →` (`AI` tab, Code Mode) | Show what the agent changed in Review View: the uncommitted changes, or the branch with its working tree when the review was of commits only |
| `T` | Open live theme picker (`glintdiff`) / cycle theme (`glintdiff-gui`) |
| `,` (`⌘,` / `Ctrl+,` in GUI) | Open [Settings](configuration.md#settings-in-the-desktop-app), at General |
| `d` / `u` / `D` / `R` (in Settings, `glintdiff`) | Reset the focused setting to its default / revert it to its saved value / reset the section / reset everything (**Reset** on a row and **Reset these** at the top of a section in `glintdiff-gui`, where a change needs no saving) |
| `Enter` / `←` `→` / `d` (in Settings → Issue Tracker Patterns, `glintdiff`) | Edit the pattern under the cursor, or add one or import from GitHub on the two rows below the patterns / make it numeric or alphanumeric / remove it, after `Enter` on the question (`Edit` and `Remove…` on a row in `glintdiff-gui`) |
| `Enter` / `←` `→` / `b` / `J` `K` / `d` (in Settings → Comment Labels, `glintdiff`) | Rename the custom label under the cursor, or add one on the row below the labels / step its icon / switch whether it blocks / move it down or up / remove it; the built-in labels refuse all of these (`Edit`, `↑` `↓` and `Remove` on a row and **Add** in `glintdiff-gui`) |
| `Enter` / `d` (on a trusted worktree in Settings → Assistant, `glintdiff`) | Stop trusting the worktree for Code Mode, at once (**Stop trusting** on a row in `glintdiff-gui`) |
| `Enter` / `J` `K` / `d` (in Settings → Review Queue, `glintdiff`) | Edit the view under the cursor (its name, then its query), or add one or restore the built-in views on the two rows below the views / move it down or up / remove it (`Edit`, `↑` `↓` and `Remove` on a row, **Add** and **Restore built-in views** in `glintdiff-gui`) |
| `←` `→` `Enter` / `d` (on the queue's switch, Refresh after and Home's Opens on the view in Settings → Review Queue, `glintdiff`) | Turn the queue on or off, step its refresh interval, step the view the desktop app's Home opens on / reset the row to its default instead of removing anything (the switch, the slider and the view picker in `glintdiff-gui`) |
| `m` | Open diff mode switcher (including individual branch commits; in a pull request review it offers the pull request, what changed in it since your last review, and the way back to the checked-out branch) |
| `/` (`⌘K` / `Ctrl-K` in GUI) | Fuzzy jump across files, changed AST symbols, and commands. In Repo View the repository's files come before the changed ones, the view's commands ("Search Repository…", "Find in File…", "Find Textual References", "Filter Files…", "Switch to Review View") come first, and the file in the pane offers its whole AST outline. The desktop app's palette orders repository files and the same Repo View commands first there. Type to filter; `↓` / `↑`, `Tab` / `Shift+Tab` or `Ctrl+N` / `Ctrl+P` move the selection while the search field keeps the keyboard, `Enter` runs the selected row, `Esc` closes |
| `g/` (`⇧⌘F` / `Ctrl+Shift+F` in the GUI, and "Search Repository…" in its command palette) | Search the whole repository: type what to look for, `Enter` searches the files of the active diff target, `Enter` again opens the match under the cursor in Repo View's Source view through the jump history. `Tab` / `Shift-Tab` (and `↑` / `↓`) move the selection, `Alt-r` switches literal / regular expression and `Alt-c` matching case (the desktop app also has a `.*` and an `Aa` chip), `Esc` stops the search and closes it. The list says how many matches there are, in how many files, and when a cap shaped it |
| `gf` (`⌘F` / `Ctrl+F` in the GUI, and "Find in File…" in its command palette) | Find in the file the Source view shows: in `glintdiff` a one-line bar at the bottom of the pane, in `glintdiff-gui` a bar above the pane. Type the query, `Enter` / `Tab` go to the next match and `Shift-Tab` to the previous one, `Alt-r` / `Alt-c` switch the regular expression and matching case (a `.*` and an `Aa` chip in the desktop app), `Esc` closes it. A file loaded whole with `L` is not searched past `2 MiB` |
| `gr` (in both apps, and "Find Textual References" in the GUI's command palette) | The textual references of the symbol under the cursor: the same identifier written in files of the same language family, found with the same scanner. Textual, not semantic; the list names the symbol and is labelled **Textual references (same language family, capped)**. `Enter` opens a reference in Repo View's Source view |
| `gF` (in both apps, and "Filter Files by Name or Folder" in the GUI's command palette) | Filter the list of files. In `glintdiff`, for Repo View's tree: a dialog whose path is typed, whose language is picked with `←` / `→`, whose generated and vendored files are hidden with `Space`, and whose rows `Tab` moves between (`Enter` or `Esc` closes it). In `glintdiff-gui`: the field above the list of Changed or All files, where `↓` goes into the list, `Enter` opens the first match and `Esc` clears the text, then gives the keyboard back to the list (in Commits it is the filter of the commits, as `f`); the command palette also has "Filter Files by Language", "Show or Hide Generated and Vendored Files" and "Show All Files Again" |
| `S` / `P` | Sync GitHub PR & Jira context / open the Publish PR Review confirmation (in `glintdiff-gui`, **Finish review**) |
| `#` | Open a pull request by number or URL and review it without checking it out (`Enter` opens, `Esc` cancels or stops the fetch) |
| `Q` | Open the Review Queue over the review: the open pull requests that wait for you across repositories (see [Features](features.md#the-review-queue-terminal-app)). `glintdiff queue` shows it on the whole screen, with the same keys. |
| `j` / `k` (`↓` / `↑`), `Ctrl-n` / `Ctrl-p`, `Ctrl-d` / `Ctrl-u`, `PageDown` / `PageUp`, `g` / `G` in the Review Queue (`glintdiff`) | Move the cursor a row (`j` / `k`, `Ctrl-n` / `Ctrl-p`), a page of rows (`Ctrl-d` / `Ctrl-u` and `PageDown` / `PageUp` alike), or to the first or the last row (`g` / `G`) |
| `z` / `u` in the Review Queue (`glintdiff`) | Snooze the pull request under the cursor (then `c` until it changes, `t` until tomorrow, or `Tab` / the arrows and `Enter`; `Esc` snoozes nothing) / bring a snoozed one back (in the *Snoozed* view or under an `is:snoozed` filter) |
| `N` | Open the next pull request of the Review Queue: the row after the one last opened from it, in the view it was opened from, skipping rows with no clone here. At the end of the view the status line says so |
| `gw` | Open the Worktree Switcher: the main and linked worktrees of the repository, each with its branch, lock state and review glance (see [Worktrees](features.md#worktrees)). `j` / `k` move, `Enter` switches to the selected worktree, `c` compares its branch with this review's base as a range (nothing is checked out), `y` copies its working tree path, `Esc` closes. Before a switch over unsent text the app asks: `Enter` keeps the text, `y` gives it up and switches |
| `Enter` / `r` / `[` `]` (`Tab` `Shift-Tab`) / `f` or `/` / `Esc` or `q` in the Review Queue (`glintdiff`) | Open the pull request under the cursor in its clone / fetch the view now / previous or next view (`Tab` `Shift-Tab` only while no details show) / filter the rows (`Enter` keeps the filter, `Esc` clears it) / close (in `glintdiff queue`: quit). While the queue is off only `Enter` (turn it on), `Esc` and `q` do anything. Before switching to another repository over unsent text the queue asks; `Tab` or the arrows pick **Stay** or **Discard and open**, `Enter` chooses, `Esc` stays |
| `Tab` / `p` in the Review Queue (`glintdiff`) | Give the details of the pull request under the cursor the keyboard, so `j` / `k`, `Ctrl-d` / `Ctrl-u`, `PageDown` / `PageUp`, `g` / `G` scroll them (`Tab` or `Esc` gives it back to the rows) / hide or show the details. While the details are hidden, or the terminal has no room for them, `Tab` picks the next view |
| `S` / `E` in the Review Queue (`glintdiff`) | Save the view with the filter as a view of its own, after asking for its name (`Enter` saves, `Esc` cancels) / open the views in Settings (in `glintdiff queue`, which has no Settings, it says where views are edited). **Save as view** and **Edit views** next to the filter in `glintdiff-gui` |
| `?` / `Tab` / `↑` `↓` / `Enter` / `Esc` in the filter line of the Review Queue (`glintdiff`) | List every filter where one can start (also from the rows) / complete what is typed, or write what would be right in the place of a mistake / choose in the list while it shows, else move through the rows / take what is chosen, else keep the filter / close the list, then clear the filter. The query of a view in Settings has the same keys, where `Esc` then cancels the edit |
| `j` / `k`, `Ctrl-d` / `Ctrl-u`, `gg` / `G` in the `PR & Jira` tab (`glintdiff`) | Go to the next / previous row the cursor rests on (the pull request, its threads, the issues) while it is in view, and scroll one row otherwise, which is how a long description is read; scroll half a page; jump to the top / bottom (in `glintdiff-gui`: scroll the panel) |
| `j` / `k` in the `Comments` tab | Go to the next / previous comment. In `glintdiff`, scroll one row first while the comment under the cursor goes on below / above the panel, which is how a comment taller than the panel is read; in `glintdiff-gui` the panel scrolls the comment into view |
| `H` in the `Comments` tab | Which comments the tab lists, in turn: all of them, yours (`Mine`), or the threads from GitHub (`GitHub`). Only while the tab is shown and the review has threads from GitHub; without any, the tab lists every comment and `H` does nothing. The choice lasts until the app shows another review. The filter row above the list shows the choice, and a click on one of its labels picks it, in both apps |
| `Enter` / `Space` in the `Comments` tab | Go to the comment or GitHub thread under the cursor: the diff of its file, the cursor on its line (the first line of a range, the first changed line of a hunk) and the comment in view; a comment on a file as a whole shows at the top of its diff. `Ctrl-o` returns. When the file is not among the changes, or the line or hunk is not in the file any more, the status line says so and the cursor does not move. In `glintdiff-gui` a click on a card does the same; its Resolve / Reopen button, its links and a selection of its text do not |
| `Enter` on a thread in the `PR & Jira` tab | Go to the thread's line on its side of the diff, as `Enter` on it in the `Comments` tab does (in `glintdiff-gui`: click the thread). A thread on a file that is not among the changes is not guessed at: the status line says so. One that has no line in the diff (outdated, or its line reads otherwise here) shows its card at the top of its file's diff with the reason |
| `y` on a comment published to GitHub (`glintdiff`) | Copy its link on GitHub: the comment itself once a sync has read it, else the review it went out in (in `glintdiff-gui`: click `published to GitHub` on its card) |
| `Enter` / `y` in the `PR & Jira` tab (`glintdiff`) | Open the pull request or issue under the cursor in the browser / copy its link (in `glintdiff-gui`: click a link, secondary-click for Copy Link) |
| `K` in the `PR & Jira` tab (`glintdiff`) | Show the preview card of the pull request or issue under the cursor; `Esc` or any other key takes it down. A link under the mouse shows its card too, in both apps (in `glintdiff-gui` resting the pointer on any issue or pull request link, `Esc` takes it down); see [Features](features.md#preview-cards-of-issue-and-pull-request-links) |
| `*` / `-` in the `PR & Jira` tab (`glintdiff`) | Pin the issue under the cursor as the review's primary issue (again: deduce it) / say the review has no primary issue (**Make it the issue**, **Unpin** and **Not this issue** under **Issues** on Overview in `glintdiff-gui`) |
| `e` | Open focused file at exact line in `$VISUAL` / `$EDITOR` (not in a pull request review, where the file on disk is another version) |
| `r` | Reload Git refs & working tree (clears `"Changes detected — press r"` banner, and shows what the Code Mode agent changed in the file on screen) |
| `⌘O` (macOS) / `Ctrl+Shift+O` (`glintdiff-gui`) | Open a repository via the folder picker (`File → Open Repository…` on macOS, or the command palette everywhere) |
| `⌘+` / `⌘-` / `⌘0` (`Ctrl` on Linux/Windows) | Enlarge / shrink / reset the code font size (`glintdiff-gui`, for this session; **Keep it** in Settings → Appearance makes it the setting) |
| `⌘C` / `⌘A` (`Ctrl` on Linux/Windows) | Copy the selected text / select all of the text a click went into (`glintdiff-gui`). With nothing selected, `⌘C` in the main pane copies the code of the cursor line. In `glintdiff` the terminal selects and copies (see [Features](features.md#selecting-and-copying-text)) |
| `!` (`glintdiff`) | Show the crash report of the last run, while the banner under the header offers one. In the report: `j` / `k`, `PageDown` / `PageUp`, `gg` / `G` scroll, `y` copies it, `o` opens a new GitHub issue with it, `d` dismisses the notice, `Esc` closes the report (in `glintdiff-gui`: the notice's buttons, and `Esc` closes the report) |
| `?` / `q` | Toggle help overlay / quit. In the help overlay `j` / `k` (`↓` / `↑`), `PageDown` / `PageUp`, `Ctrl-d` / `Ctrl-u`, `g` / `G` and the wheel scroll the key list; a hint says when there is more below or above. `?` or `Esc` closes it |
| `g?` | Open About GlintDiff: the app icon and name, the version and commit, update status, and the About, Credits and Diagnostics tabs. `1` / `2` / `3` and `Tab` / `Shift-Tab` (or `←` / `→`) switch tabs, `u` checks for signed updates, `y` copies the Diagnostics tab as Markdown, `o` opens the available release or repository in the browser, and `Esc` closes it. The desktop app opens the same dialog from **About GlintDiff** in the app menu and in the command palette; there its tabs are pressed or stepped with `←` / `→`, **Check for updates** / **Restart to update** runs update checks or restart handoff, `Copy diagnostics` copies the tab, the version and commit chips copy themselves, `Tab` / `Shift-Tab` stay inside the card, and `Esc` or `Enter` closes it |

A row marked (`glintdiff`) is a key of the terminal UI only.

## The mouse in the terminal UI

`glintdiff` takes the mouse while `[ui] terminal_mouse` is on, which it is unless you turn it
off (Settings → General → Workspace → Mouse, or [Configuration](configuration.md#the-mouse-in-the-terminal-ui)).
Every click does what a key does, and the keys work as before:

- A click in the file navigator, the main pane or the side panel gives that pane the keyboard,
  as `Tab` does.
- A click on a side panel tab (`Comments`, `AST`, `PR & Jira`, `AI`, and in Repo View `File Info`) shows it, as `1`–`4` do.
- A click on a file in the navigator selects it and shows its diff; a click on a group or
  directory opens or closes it, as `Enter` does.
- A click on a line of the diff or the Source view puts the cursor there; a click on a row of
  hidden lines shows 20 more, as `Enter` does. A click on the 1-column overview rail on the far
  right of the diff or Source pane jumps to that place (snapping to the mark in that cell), and
  resting the pointer on a cell with marks names the winning mark and the rest on the status line.
- A click on a row of the side panel (a symbol, a comment, a row of `PR & Jira`, a draft or
  citation of `AI`) puts its cursor there; a click on the selected row of the pane that has the
  keyboard is `Enter` on it. A click on the filter row of the `AST` tab is `/`, and a click on
  a label of the filter row of `Comments` (`All`, `Mine`, `GitHub`) lists those comments, as `H`
  does.
- In the Review Queue a click on a row selects it and a click on the selected row opens it, a
  click on a view's tab shows that view and a click on the filter line starts typing a filter; a
  click on a line of the list under it writes that filter. In
  the terminal app the wheel over the details scrolls them, and over the rows moves the cursor. While
  the queue is off, only a click on the footer's **Enter: turn the queue on** turns it on. On
  the desktop app's Home a click on a row selects it and shows its details (in a narrow window,
  **Details ›** shows them), and a double click (or **Open** in the details) opens it; a click
  on a worktree of Repositories opens it.
- In a dialog with a list (diff modes, themes, the fuzzy jump, definitions, worktrees) a click
  selects an item and a click on the selected one chooses it, as `Enter` does. In Settings a
  click on a section opens it, a click on a row selects it and a click on the selected row is
  `Enter` on it (a switch such as Mouse changes). A click outside a dialog does nothing.
- The keys a dialog or notice names in its frame (`Enter: publish`, `Tab: verdict`,
  `Esc: cancel`, `y Copy`, `d Dismiss`, …) take a click, as does the verdict line of the publish
  dialog. In the header a click on the crash notice opens the report, a click on the
  `Changes detected` banner reloads, a click on `wt:<name>` opens the Worktree Switcher, and a
  click on `b:files` / `i:side panel` shows or hides that pane.
- A click on a link (a pull request, an issue, a web address) opens it in the browser, as
  `Enter` on it does.
- The pointer resting on a link to an issue or a pull request shows its preview card, which
  goes when the pointer moves off the link, on a click, and on `Esc` or any other key.
- The wheel scrolls the pane under the pointer and leaves the keyboard where it is. In the
  file navigator it scrolls the view and leaves the cursor, so the file in the main pane stays;
  the next key that moves the cursor brings it back into view. In the main pane the cursor line
  is taken along at the edge of the view, so a key that acts on it (`x`, `c`, `v`) acts on a
  line you can see. In the side panel, the preview and a dialog it moves as `j` / `k` do.

To select text with the mouse on, hold the terminal's modifier while you drag: `Shift` in most
terminals (Ghostty, kitty, WezTerm, xterm, Windows Terminal), `Option` (`⌥`) in iTerm2 and
Terminal.app. With the setting off the terminal keeps the mouse and selects as it always does.

## In the desktop app

`glintdiff-gui` is driven with the mouse as well. Outside its dialogs it binds the keys below.

### The window's keys

On Linux and Windows `Ctrl` takes the place of `⌘`.

| Key | Action |
| --- | --- |
| `1` | Show **Overview**, where it was scrolled |
| `2` / `3` / `4` | Show **Changed**, **Commits** or **All files**, the sides of the Code tab, each at the file, the line and the scroll position it was left at |
| `Enter` on Overview | Go on with the review: the file the button at the top names. `j` / `k` and the other keys that move scroll the page, and `Tab` / `Shift-Tab` go through its buttons and the cards of threads and comments. What has the keyboard gets `Enter` and `Space` |
| `\` / `gv` | From Changed to the same file and line in All files, and back. From a deleted line it goes to the line that took its place, and back to the deleted line while you have not moved. A line outside the diff opens with the whole file as context. From a file the review does not change it goes back to the changes as you left them. From the diff of a commit it goes to the same line in Changed, from Overview to Changed |
| `Esc` in the Code tab | Back to the changes, at the file, line and scroll position you left them at. In All files it first ends the search that has the keyboard, then puts the commits above the file and an older version away. From the files at a commit it goes to the review they were opened from |
| `]` | In Changed the next file you have not reviewed, starting again at the top after the last one: the file that the row at the end of a diff names. In Commits the next file of the commit, in All files the next one of the list. After a mark took the file out of the list, it goes on from where the file was |
| `m` | In Changed: choose what is shown (all changes, since your last review, uncommitted, committed, one commit). `↓` / `↑` (`j` / `k`) move, `Enter` or `Space` chooses, `Esc` or `m` closes. In Commits it leaves merges out |
| `P` | Open **Finish review** for a pull request, or **Hand off** for work without one, beside the diff |
| `i` | Show or hide the comments beside the changes. In Commits it shows or hides the message of the commit, in All files the panel on the right |
| `A` | Show the assistant beside the changes or the file, with the keyboard in its question box |
| `gt` / `gT` | Next / previous tab of the panel on the right |
| `⌘B` / `b` | Show or hide the list on the left. In Commits only `⌘B` does it. In a window too narrow for both the list and the panel on the right, the list folds away and `b` shows it in the panel's place |
| `⇧⌘B` | Show the names in the strip on the left, or its icons alone. The button at its bottom does the same. In a window without room for the names this is for the moment and not kept |
| `⌥←` / `⌥→` (`Alt`) | Move the line beside the pane that has the keyboard to the left / right: the one of the list, of the panel on the right, of the message in Commits or of the details on Home. From the main pane it is the line of the list, or of the panel while the list is hidden. **Reset Pane Sizes** in the command palette puts them all back |
| `⌥↑` / `⌥↓` (`Alt`) | Move the line between the list and the Outline up / down |
| `gs` | Go to the Outline below the list, on every side of Code. It comes on screen when it is put away or the list is hidden |
| `a` in the Outline | Only the symbols that changed / all symbols of the file |
| `/`, `Esc` in the Outline | Search it as you type: `↓` / `↑` move through the matches, `Enter` goes to the first / take the search away |
| `gc` | To the commits, and from there to all files, with the keyboard in the list |
| `g/` / `⇧⌘F` | Search the repository in the list of All files. `Enter` in the field searches, then opens the match under the cursor; after `g/` on a search that is there it runs it again; `↓` / `↑` show the next / previous match; `Tab` gives the list the keyboard; `Alt-r` and `Alt-c` switch the regular expression and matching case; `Esc` ends the search and shows the files |
| `gr` | The uses of the symbol under the cursor in the list of All files, found by name. The list has the keyboard |
| `j` / `k`, `Enter`, `]`, `Esc` in the matches | Show the next / previous match in the main pane / give the main pane the keyboard / first match of the next file / end the search |
| `H` in All files | Show the commits of the file above it, and put them away again, back on the line you were on |
| `<` / `>` in All files, with the commits above the file | The version before / after the one that shows, on the same line |
| `go` / `gO` in All files, in an older version | Open the commit the version is of / open the files at it |
| `j` / `k`, `Enter`, `h` / `l` in the list of Commits | Next / previous row, where a file of the open commit shows as the cursor gets to it / open the commit, or give its diff the keyboard / fold / unfold its files |
| `b` in Commits | Open the files at the commit |
| `f` / `m` / `a` in Commits | Filter by author or message / leave merges out / the commits of every branch, where the item has none of its own |
| `⌘L` / `gw` | Open the switcher: what is open, pull requests, the worktrees, branches and tags of this repository, and other repositories. The name in the title bar and **+** in the strip open it too |
| `#` | Open the switcher for a pull request number, `owner/repo#123` or a URL |
| `⌘1` – `⌘9` | Go to an open item of the strip, by its place. It comes back at the tab, file, line and scroll position you left |
| `Q` | Show Home, and go back to the review |
| `*` | Actual size, while an image preview shows |

**In the switcher** the field keeps the keyboard: what you type filters the list, `↓` / `↑`
choose a row, `Enter` opens it, and `Esc` or `⌘L` closes the switcher, or stops a fetch that is
on its way. What else a row offers is named below the list, and a right click has all of it:

| Row | `Enter` | `⌘Enter` | `⌘B` | `⇧⌘C` | `⌘E` |
| --- | --- | --- | --- | --- | --- |
| Worktree | Open it | Compare its branch with this review's base | Open the files at its commit | Copy its path | Open its folder in the editor |
| Branch | Compare it with this review's base | Open its files | As `⌘Enter` | Copy its name | |
| Tag | Open its files | Compare it with this review's base | As `Enter` | Copy its name | |
| Fetched pull request | Open it | Open its files | As `⌘Enter` | | |

A number opens that pull request of this repository. With no repository open, `↓` / `↑` choose
the repository a bare number is opened in.

The path of a folder offers the repository it is in. **Open a Folder…** is the last row for
`↓`, and `⌘O` (`Ctrl+Shift+O` on Linux and Windows) shows the folder picker from here too.

An item of the strip is closed with a middle click, from its right-click menu, with `✕` in the
switcher, or with **Close** in the command palette. Tabs and the buttons of the strip and the
title bar take the keyboard from assistive technology, and `Enter` or `Space` presses them.

### Moving, reviewing and reading

- `Tab` / `Shift-Tab` give the keyboard to the next / previous pane that shows, and a click in
  a pane gives it to that pane. The pane that has the keyboard is drawn with a ring. Moving
  the focus scrolls nothing. Inside a dialog `Tab` moves between its controls and stays in the
  dialog, and the keys above do nothing behind it until it closes.
- `j` / `k` and `↓` / `↑`, `Ctrl-d` / `Ctrl-u`, `PageDown` / `PageUp`, `gg` / `G` and `Home` /
  `End` move in the pane that has the keyboard:
  - **Files:** the cursor goes over every row. A file is selected as the cursor reaches it;
    on a group heading or a folder `h` / `←` collapses it, `l` / `→` expands it, and `Enter` /
    `Space` do either. `l`, `→`, `Enter` or `Space` on a file hand the keyboard to the main
    pane.
  - **Outline:** the cursor goes over the symbols and the main pane stays. `Enter` / `Space` go
    to the symbol's line, `h` / `←` go to the symbol it is in, and `l` / `→` hand the keyboard
    to the main pane.
  - **Diff and Source view:** the cursor line moves, and the view scrolls only as far as it
    takes to keep that line in view. The cursor line is marked across its whole row, at half
    strength while another pane has the keyboard. In the Split layout a key puts the cursor
    on the new side of a row that has one; a click, or the Unified layout, reaches the old
    side of a changed line. A rendered Markdown preview is scrolled instead, and so is a
    file that shows no lines (binary, over the size cap, a submodule pointer), whose notice
    and comments have no cursor. `h` / `←` and `l` / `→` go to the pane beside. `Enter` and
    `Space` do nothing here.
  - **Side panel:** `Comments` moves its comment cursor (`Enter` / `Space` go to the
    comment, `R` / `o` resolve / reopen it (a thread from GitHub after a confirmation), `c`
    replies to a thread from GitHub, `U` edits it, `z` folds or opens its card in the diff);
    the other tabs scroll. `h` / `←` goes back to the main pane.
- `D` in All files, or a press on a line's gutter mark, opens that file and line in Changed.
- `o` in All files switches a changed file between its diff and its whole text; in Commits it
  shows the file as the commit has it.
- `B` (or **Blame** in the Source view's header) shows the blame gutter of the Source view in
  All files; `gb` or `Enter` on a blamed line opens its commit, a press on the gutter does too,
  and `gp` blames the parent commit (`Ctrl-o` comes back). The **Blame** row of the facts about
  the file turns the gutter on as `B` does.
- In Commits the list, the diff and the message of the commit are three panes, and `Tab` goes
  through them. In the message `j` / `k` move over its rows, and `Enter` on a parent opens it.
- In All files `j` / `k` in **This file** move over the rows and recent commits, `Enter`
  opens one, and the **File history** row does what `H` does; a press does the same. `gt` / `gT`
  go between the facts and the assistant.
- `n` / `p` go to the next / previous hunk from any pane.
- `x` / `X` mark / flag the hunk the cursor is in, `E` shows 20 more lines of the context
  hidden around it, `F` toggles the whole file, `c` comments on the cursor line, on the
  side of the diff the cursor is on, and `z` folds or opens the comment cards under the
  cursor line.
- `gd` / `Ctrl-]` (or `⌘]` on macOS), `K`, `Ctrl-o` / `Ctrl-i` (and `⌘I` on macOS; `⌘O` opens a
  repository) navigate code from the cursor line, which the keys above, a click or a jump set;
  `⌘+Click` on macOS (`Ctrl+Click` on Windows and Linux) on an identifier, in the diff or the
  Source view, goes to its definition directly; on macOS a Control-click is a secondary click.
  The code's context menu (a right click, which is what a Control-click is on macOS; native
  menus are macOS and Windows only) has **Go to Definition**, **Peek Definition** and
  **Comment on Line**, each naming its key, and **Ask AI About Selection**; a click with `⌘`
  and `Control` together links nothing, because it would open that menu.
  A definition is looked up in the files the review changes and then in the whole repository,
  also from a file the review does not change and from the diff of a commit.
- `e` opens the file at the cursor line. From a deleted line, which the file on disk no longer
  has, the editor opens at the line that follows it there.
- Where the first table says Review View, the desktop app has Changed; where it says Repo View,
  it has Commits and All files, and the branches are in the switcher; its `PR & Jira` tab is
  Overview.
- **In Finish review and Hand off**, `Tab` / `Shift-Tab` go through the parts of the form and
  on to the next pane. In the summary `Enter` starts a new line and sends nothing. `↓` / `↑`
  choose the verdict, or a comment in the list, whose line `Enter` shows. Only the button sends.
  `Esc` puts the form away and keeps what you typed.
- `v`, `s`, `w`, `o`, `M`, `t`, `T`, `S`, `r`, `N`, `/`, `gf`, `gF`, `ga`
  and `gy` do what the first table says (`gy` goes to Changed or All files when the page has no side
  panel), and `y` / `Y` / `n` answer a request of the Code Mode agent while the side panel has the
  keyboard. While the Code Mode trust question is open its text has the keyboard: `↑` / `↓`,
  `PgUp` / `PgDn`, `Home` / `End` scroll it, `Enter` / `y` trust and `Esc` / `n` / `q`
  cancel, and a press on the card gives the text the keyboard back.
- `⌘O` (macOS) / `Ctrl+Shift+O` (Linux and Windows, or `⌘⇧O`), `⌘K` / `Ctrl+K` (command palette),
  `⌘,` / `Ctrl+,` (Settings, where `⌘F` / `Ctrl+F` goes to its search field), `⌘F` / `Ctrl+F` (find in the file the Source view shows; with the bar open and its field blurred it asks for the field back), `⇧⌘F` / `Ctrl+Shift+F` (search the repository), `⌘+` / `⌘-` / `⌘0`
  (code font size), `+` (or `=`) / `-` / `0` / `*` while an image preview shows, and `+` (or `=`) / `-` / `0` while the pointer is on a Mermaid diagram card or that diagram has focus.
- **Overview rail:** open **Focus Overview Rail** from the command palette (`⌘K` / `Ctrl+K`) to
  step through marks by keyboard (`↓` / `↑`, `j` / `k`, `n` / `p` step marks with accessible
  announcements, `Home` / `End` jump to the top or bottom of the file, and `Esc` returns keyboard
  focus to the main pane). Pressing a tick or bar on the rail jumps without moving keyboard focus
  away from the main pane, and dragging moves the viewport continuously.
- `Esc` takes down the preview card the pointer opened over an issue or pull request link, or
  over a row of Home, before it does anything else.
- `I`, `<` and `>` while the preview of a changed image shows, from any pane. Everywhere else
  they do nothing.
- `⌘C` / `Ctrl+C` copies the text selected with the mouse: in the diff and the Source view the
  code of the selected lines, elsewhere the text as it is drawn. With nothing selected it copies
  the code of the cursor line while the main pane has the keyboard, and does nothing in the
  other panes. `⌘A` / `Ctrl+A` after a click in a text selects all of it: the code of the
  whole diff, a Markdown document, a description or a comment, never the whole window.
- **On Home** (when no repository is open, or over an open review with `Q` or the strip's Home
  button): `[` / `]` and `Tab` / `Shift-Tab` go to the view before or after, and to
  **Repositories** after the last one; `j` / `k`, `↓` / `↑`, `Home` / `End` move the selection,
  and `PageDown` / `PageUp` and `Ctrl-d` / `Ctrl-u` move it ten rows. `#` opens the switcher for
  a pull request, `N` the next row after the one last opened, `E` the views in Settings, `T`
  cycles the theme, `⌘K` / `Ctrl+K` opens the command palette and `⌘,` / `Ctrl+,` Settings.
  `⌘\` / `Ctrl+\` (or `⌘B` / `Ctrl+B`) hides or shows the views on the left. `Esc`, `q` and `Q`
  go back to the review when there is one underneath.
- **On a view of Home:** `Enter` / `Space` open the selected pull request and `o` opens it in the
  browser; `f` or `/` goes to the filter line, where `Enter` gives the keyboard back to the rows;
  `r` refreshes; `z` asks how long to snooze (`c` until it changes, `t` until tomorrow, `Tab` /
  `←` / `→` and `Enter`, `Esc` cancels) and `u` brings back; `S` saves the filter as a view. `F`
  (or **Filter Pull Requests…** in the command palette) opens the menu of filters, where the arrows, `j` / `k` and `Tab` move, `Enter` / `Space` pick or
  take out, `c` clears the filter and `Esc` or `F` closes. While the list under the filter line
  shows (the query of a view in Settings has the same one), `↓` / `↑` choose, `Enter` takes what
  is chosen, `Tab` that or the first, and `Esc` closes the list alone; `↓` opens it again. In a
  narrow window, where the rows and the details take turns, `l` / `→` or **Details ›** shows the
  details and `h` / `←`, `Esc` or **‹ Rows** the rows again.
- **On Repositories of Home:** `Enter` / `Space` open the selected worktree, `o` opens the folder
  picker, `x`, `Delete` or `Backspace` removes the repository from the list, `r` looks at the
  repositories again and `/` opens the command palette.
- **In Settings:** `↓` / `↑` and `j` / `k` go through the sections while the keyboard is on their
  list or the page itself, and scroll the settings while it is on them. `Tab` / `Shift-Tab` go
  through everything on the page. `/` or `⌘F` / `Ctrl+F` goes to the search field. A field is
  applied by `Enter` or by leaving it. `Esc` leaves the field, then clears the search or
  **Changed only**, then goes back to what was on screen; `Q` goes to Home, and `gy` to a request
  of the Code Mode agent.
- **In the switcher**, while the Review Queue is on, the rows of its first view are offered under
  what is open and narrowed by what is typed.

A key that acts on the cursor line or its hunk does nothing, and the status bar says why, while
the file in the pane is not the selected one or another version of it has just arrived. `x`,
`X` and `E` also wait when the wheel or the scroll bar has taken the cursor line out of view:
the first press shows the line, the second acts. They do nothing while a rendered preview
covers the diff.

While a text field has the keyboard (the search of the Outline, a dialog, the
assistant's input) these keys are text.

These keys of the table are keys of `glintdiff` only: `V`, `W`, `L`, `u` / `f`, `y`, `*`
and `-` in the `PR & Jira` tab, `C`, `[`, `?`, `q`, and the
keys of its Settings. The desktop app has a button, a menu or a command palette entry for most of
them.

What a terminal needs to draw image previews is described in
[Features](features.md#images-in-the-terminal).
