# Configuration

GlintDiff keeps its configuration in one folder: the settings file `config.toml` and the
custom themes folder `themes/`.

| Platform | Configuration folder |
| --- | --- |
| macOS, Linux | `$XDG_CONFIG_HOME/glintdiff/` when `XDG_CONFIG_HOME` is set to an absolute path, otherwise `~/.config/glintdiff/` |
| Windows | `%APPDATA%\glintdiff\` |

So the settings file is `~/.config/glintdiff/config.toml` on macOS and Linux, and
`%APPDATA%\glintdiff\config.toml` on Windows. A relative `XDG_CONFIG_HOME` is ignored, and
Windows does not read that variable. `GLINTDIFF_CONFIG` names another settings file on every
platform; the themes folder stays where the table says. Settings shows the file it writes: in
its footer in the terminal app, and under **General → About** in the desktop app.

Every key is optional, and both apps edit the same file under **Settings** (`,` in the terminal,
`⌘,` / `Ctrl+,` in the desktop app, and **GlintDiff → Settings…** on macOS or **File →
Settings…** on Linux).

Settings opens at **General**: the update checks and release channel, whether recent
repositories are remembered, and whether the terminal app takes the mouse. **Appearance** holds
how the apps look (theme, side panel, renderer, fonts, motion), and **Review Queue** holds the
queue's switch and refresh interval, the view Home opens on and the views. The rows, the
defaults and the checks are the same in both apps. How a change is made is not: the
[desktop app](#settings-in-the-desktop-app) applies it when you make it, and the
[terminal app](#settings-in-the-terminal-app) collects changes until you save them.

- [Settings in the desktop app](#settings-in-the-desktop-app)
- [Settings in the terminal app](#settings-in-the-terminal-app)
- [How `config.toml` is written](#how-configtoml-is-written)
- [macOS: settings saved by an earlier version](#macos-settings-saved-by-an-earlier-version)
- [`config.toml`](#configtoml)
- [Comment labels](#comment-labels)
- [Comment labels in Settings](#comment-labels-in-settings)
- [Label colours in themes](#label-colours-in-themes)
- [Review Queue](#review-queue)
- [Recent repositories state](#recent-repositories-state)
- [Issue links](#issue-links)
- [Environment variables](#environment-variables)

The `[assistant]` section is described in [Review assistant](assistant.md#setting-it-up). Its `allow_code_mode` key (off by default; **Settings → Assistant → Allow Code Mode**) offers [Code Mode](assistant.md#code-mode) in the checked-out worktree.

## Settings in the desktop app

Settings is a page over what you were looking at: the sections and a search field on the left,
the settings of one section on the right. `Esc` or a press on the gear goes back, and everything
is where you left it. A Code Mode agent goes on behind the page. A pull request, worktree or
repository you asked for before you opened Settings arrives behind the page too: Settings stays
as it is, with what you are typing.

- **A change applies when you make it.** There is no Save and no Cancel. A switch or a choice
  applies at once and is written to `config.toml`; a slider applies while it moves and is
  written when you let go of it. A text applies on `Enter` or when you leave its field. A text
  that cannot be used is not applied: it stays in the field, the row says what is wrong with
  it, and the setting keeps the value it had.
- **What differs from the default** has a **Reset** next to its title, which puts that one row
  back. Each section shows how many of its settings differ, and **Changed only** lists them all.
  **Reset these** at the top of a section resets every setting of it, after a question that
  names the rows.
- **What needs more than one step waits in its row.** Choosing ACP as the assistant asks for an
  agent or its command, and a new way to connect a provider for what it needs. Until that is
  filled in, the row says what is missing, nothing is written, and the assistant or connection
  you had stays in use. It is still there when you leave Settings and come back.
- **Undo** brings back what cannot be typed again in a moment: a removed label, view, MCP server
  or other entry of the file, and a command of your own that a known agent took the place of. It
  is there until the next such change or until you go to another section.
- **A login stays with its server.** The `headers` and the token of an MCP server are for its
  address (scheme, host and port), and the `env` of one that is started is for its program. When
  you type another address or program in place of one that has such a login, nothing is applied
  yet: the row says whose login would be removed, and has **Change and remove the login** and
  **Keep the old server**. Only the first one does it. `Enter`, leaving the field or Settings, and
  closing GlintDiff do not. What you typed is still there when you come back. A token you enter
  after the change is for the new server. Another path on the same address, or other arguments
  for the same program, keep the login and apply at once.
- **The search field** (`⌘F` / `Ctrl+F` or `/`) finds a setting in any section by its name, what
  it does or a related word.
- **The keyboard:** `↑` / `↓` or `j` / `k` go through the sections, `Tab` goes to the settings
  and from one control to the next, and `Esc` leaves a field, then the search, then the page.
- **A switch on the command line wins.** With `glintdiff-gui --theme paper` the row says that
  this start uses that theme. What you pick is written and used from the next start without the
  switch; the switch itself is never written.
- **A setting that waits** says so in its row: the renderer is chosen when the window opens, and
  what only the terminal app uses is read when that starts.
- **Some settings do more than change a value.** Turning the Review Queue off deletes its saved
  list and its snoozes, turning off the list of recent repositories deletes that list, and
  turning **Allow Code Mode** off, or choosing another assistant or agent, stops the agent that
  is running.

**When a change cannot be written,** it is used until GlintDiff is closed, and its row says
"Not saved" and why. Nothing writes it later by itself, and other changes are saved meanwhile:

- **Try again** on the row writes the value GlintDiff uses. When the file has another value by
  then, the row says which one (never for a key or token), and **Use the file's value** takes
  that one instead. A value the row has not told you about yet is not overwritten: the row says
  it first, and the next **Try again** writes yours.
- The top of every page says how many settings are not saved. **Show them** lists them, and
  **Try again** there tries all of them, each on its own.
- Changing the setting once more writes the new value. A change is written by itself: what was
  not saved before stays as it is, with its own **Try again**.
- A view or a comment label is added to the list the file has by then.

A `config.toml` that cannot be read, because of a typing error for example, is never
overwritten: the page says what is wrong and where, and **Read it again** reads the file once you
corrected it.

**Quitting** waits a moment for a change that is still being written. If a setting is not saved,
or a connection, an assistant or a text in Settings is not finished, GlintDiff names it and asks
before it closes. The computer that shuts down or logs out is not held up: what is not saved is
tried once more then, except where the file has another value by now, and what is not finished is
dropped.

## Settings in the terminal app

The terminal app shows a draft: a changed row is marked unsaved, **Save** writes what you
changed and applies it, and **Cancel** drops it. **Revert** puts a row back to what is saved,
**Reset** to its default, **Reset Section** does so for the section it is pressed on, and
**Reset to Defaults** for all of them ([keys](keybindings.md)). When another address or program
for the MCP server of a provider would remove the login that is stored for the old one, the row
says so before you save; **Save** removes it and **Revert** keeps the old server. When the file
cannot be written or read, Settings stays open with your changes, says why, and nothing is
applied.

## How `config.toml` is written

Both apps, and everything else that changes a setting (**Save as view**, turning the queue on),
write the file the same way:

- **Only what you changed is written.** The file is read again right before each write, and only
  the keys of the changed settings are set in it. What another GlintDiff or you in an editor
  changed in the meantime is kept. A change made elsewhere shows in the desktop app with its
  next write.
- **What belongs together is written together.** A list of plain values, such as the `args` of
  an MCP server, is one value. An MCP server with another command or address is another server:
  when two apps change it, the later one wins with all of it, and no `env`, `headers` or
  `bearer_token_env` written for one command or address is ever left with another. A server with
  a login that was written elsewhere meanwhile is not replaced: GlintDiff tells you first.
- **The rest stays byte for byte:** comments, the order of the keys, blank lines, line endings
  and keys GlintDiff does not know.
- **A comment is never removed.** One at the end of a line (`context_lines = 9 # nine`) stays on
  a line of its own when that setting goes back to its default and its key is removed. Setting it
  again adds the key where a new key goes, not back in front of the comment.
- **A setting back at its default is removed from the file.** A key you wrote with the default
  value yourself stays as long as you do not change that setting. An empty `[section]` line
  stays too.
- **Two that write at once wait for each other:** the writer holds a lock on a file beside
  `config.toml` (`.config.toml.lock`, which it removes again, except on Windows). When the lock is not free within a few
  seconds nothing is written, and a message says so.
- The new file takes the old one's place in one step and keeps its permissions, so a crash or a
  full disk never leaves half a file. A `config.toml` that is made new can be read by you alone.
  A temporary file (`.config.toml.tmp.…`) that a killed GlintDiff left behind is removed by the
  next write. When `config.toml` is a symbolic link, the file it leads
  to is replaced and the link stays. A read-only `config.toml` is not written.

## macOS: settings saved by an earlier version

Earlier versions kept the folder in `~/Library/Application Support/glintdiff/` on macOS. What
you saved there keeps working, and GlintDiff never deletes, moves or changes anything in it:

- **`config.toml`:** while the configuration folder has no `config.toml`, the old file is the
  one read. Each start then says where the settings live now: in the status line of the apps,
  and as one `note:` line on stderr for a command that reads the settings (stdout, `--json`
  output included, is unchanged).
- **The first change moves them:** a change in Settings (in the terminal app, its **Save**)
  writes `config.toml` in the configuration folder, with everything the old file says, and
  leaves the old file in place; the status line names both files that one time. From then on
  only the new file is read, and nothing more is said. The new file is never readable by more
  people than the old one was.
- **A file in both places:** the one in the configuration folder is read and the old one is
  ignored.
- **`themes/`:** theme files are loaded from both folders. With a file of the same name in
  both, the one in the configuration folder is used. Put new themes in the configuration
  folder.
- **`GLINTDIFF_CONFIG`:** when it is set, the old `config.toml` is never read.
- **A write that fails** (the folder cannot be created, the home directory is read-only) says
  which file could not be written and leaves no settings file behind; the old file stays the one
  in effect. The terminal app then keeps Settings open with your changes and goes on with the
  settings it had, so a running Code Mode agent is not stopped by a save that did not happen.
  The desktop app uses the change until it is closed and says so in its row.

To move by hand instead, quit the apps and move the files (`-n` keeps a file that is already
in the new folder):

```bash
mkdir -p ~/.config/glintdiff/themes
mv -n ~/Library/Application\ Support/glintdiff/config.toml ~/.config/glintdiff/
mv -n ~/Library/Application\ Support/glintdiff/themes/*.toml ~/.config/glintdiff/themes/   # if you have themes
```

Started from Finder or the Dock, the desktop app resolves the folder after it has taken on
your [shell environment](install.md#shell-environment), so an `XDG_CONFIG_HOME` set in your
shell's startup files applies there too.

## `config.toml`

Optional user configuration (secrets are referenced by environment variable name and never written to `.git/glintdiff.db`):

```toml
[editor]
command = "code --goto {path}:{line}"

[diff]
context_lines = 3
ignore_whitespace = false
soft_wrap = false
side_by_side_min_cols = 120
overview_rail = true

# How each kind of previewable file opens: "source" or "preview". `M` switches per file and
# is remembered for the rest of the session; these are the defaults a session starts with.
[diff.preview]
image = "preview"
svg = "source"       # rendered in glintdiff-gui only
markdown = "source"  # a changed Markdown file always opens as its text diff; also applies to .mmd / .mermaid files (rendered in glintdiff-gui only)
html = "source"      # inert text preview of .html / .htm files (no fetches or scripts)
table = "source"     # .csv / .tsv table preview

[ui]
# Built-in presets: "auto", "dark", "black" (Glint Dark on pure black), "light",
# "high-contrast-dark", "high-contrast-light", "colorblind-dark", "colorblind-light",
# "catppuccin-mocha", "catppuccin-latte", "tokyo-night", "nord", "gruvbox-dark", "dracula",
# "solarized-dark", "solarized-light",
# or a custom theme: themes/<name>.toml in the configuration folder
theme = "dark"
inspector_open = false              # whether the side panel on the right is open at start
remember_recent_repositories = true # remember opened repositories: Home, Open Recent, the Review Queue's clones
terminal_mouse = true               # terminal UI: clicks and the wheel; false leaves the mouse to the terminal
renderer = "auto"                   # desktop app only: how the window draws, "auto", "gpu" or "cpu"; read at start

# Optional inline overrides applied on top of the active theme:
# [ui.theme_overrides.chrome]
# accent = "#88c0d0"
# [ui.theme_overrides.tags]
# praise = "#a6e3a1"

# Desktop app fonts (Settings → Appearance → Fonts). Omit a key, or the whole section, to keep the built-in look.
[ui.fonts.code]            # diffs, source view, line numbers
family = ""                # empty = system monospace; otherwise a family name or list, e.g. "JetBrains Mono, Menlo"
size = 12.0                # points, 8.0..=32.0
line_height = 1.42         # multiplier of size, 1.0..=2.5 (rendered as whole pixels)
letter_spacing = 0.0       # points, -1.0..=3.0
bold_weight = 650          # emphasised code such as Markdown headings, 400..=900

[ui.fonts.interface]       # labels, the lists of files, comments
family = ""                # empty = Inter; otherwise a family name or list
size = 12.5                # points, 9.0..=24.0
line_height = 1.36         # multiplier of size, 1.0..=2.0
letter_spacing = 0.0       # points, -1.0..=3.0

# Desktop app motion (Settings → Appearance → Animations & Motion in glintdiff-gui).
[ui.animations]
mode = "auto"              # "auto" follows the system's reduce-motion setting, "on", "off"
speed_scale = 1.0          # 0.0 instant, 0.5 fast, 1.0 normal, 1.5 relaxed, 2.0 slow
panel_transitions = true   # the list on the left and the side panel open/close
modal_transitions = true   # command palette, theme picker, comment composer
smooth_scroll = true       # wheel glide and jump-to-line
landing_highlight = true   # flash on the line a jump lands on

# Signed release update checks (Settings → General → Updates).
[updates]
check = "manual"           # "manual" (default — zero startup network traffic) or "auto"
channel = "stable"         # "stable" (default) or "prerelease"
```

`[updates]` defaults to `check = "manual"` so GlintDiff never contacts GitHub Releases on startup until you explicitly check or opt into `"auto"`. Automatic checks remain disabled in headless runs, `--mcp`, CI environments, and local debug/source builds. Persisted anti-rollback `sequence` state lives in `updates.json` inside the per-user state directory (next to `recent.json`). See [Updates and self-update support](install.md#updates-and-self-update-support) for the per-OS support matrix.

`[ui.animations]` applies to `glintdiff-gui`, with one exception: the terminal app's activity spinner reads `mode`, and stands still while it is `"off"` (`auto` turns, since a terminal cannot tell whether the system reduces motion). The TUI shows no rows for these keys, and its **Reset Section** (`D`) on Appearance and **Reset to Defaults** (`R`) leave these keys as they are. A file that still has the old `tui_spinners` key loads as before: the key is ignored and stays in the file.

Fonts apply to `glintdiff-gui` only: a terminal chooses its own font, size and ligatures, so the TUI shows and edits `[ui.fonts]` under **Settings → Appearance → Fonts** but draws with your terminal emulator's font. A family that is not installed falls back to the default without an error, and out-of-range numbers are clamped. Code is always drawn without ligatures.

## Comment labels

The five system labels (`blocker`, `change`, `question`, `nit`, `comment`) are not configured: they are always the first five, with their icons. `[comments] labels` adds custom labels after them, in this order ([Comment labels](features.md#comment-labels) says what a label does):

```toml
[comments]
labels = [
  { name = "praise",   icon = "star" },
  { name = "security", icon = "lightbulb", blocking = true },
]
```

- `name` is a lowercase word: a letter `a`-`z`, then letters, digits or `-`, at most 24 characters.
- `icon` is the icon the desktop app draws: `star`, `lightbulb`, `note`, `check`, `bookmark` or `flag`. Without one, the label gets a neutral icon. The terminal draws no icons.
- `blocking = true` makes a comment with the label block unless it says `(non-blocking)`. The default is `false`.
- The config never holds a colour: the theme gives every label its colour ([Label colours in themes](#label-colours-in-themes)).

A missing `[comments]` means the five system labels. An entry that cannot be used is skipped, and a start never fails because of one. Each such entry gets a warning that names it and says why (`comments.labels[2] "praise": unknown icon "sparkle", using the default icon`). The status line of either app shows the first warning at start; a command that uses the labels (`export`, `mcp`, `ask`, `review`, and `glintdiff-gui --mcp`) prints every warning to stderr. An entry is skipped when it is not a table, has no `name` or an invalid one, is named after a system label (it never changes or hides that label) or `custom` (the name of the theme's colour for other labels), repeats an earlier name, or has a `blocking` that is not `true` or `false`. An unknown icon, or one of the system labels' icons (`stop`, `pencil`, `question`, `dot`, `comment`), keeps the entry with the neutral icon and a warning, and so does an unknown key such as `color`, which is ignored.

## Comment labels in Settings

**Settings → Comment Labels** edits `[comments] labels` in both apps. The five built-in labels are listed first, with their icons in the desktop app and whether they block; they have no actions, and asking to remove, rename or move one (`d`, `Enter`, `J` / `K` in the terminal) is refused with the reason. The custom labels follow in their order:

- **Add** a label by its name; a name the rules above refuse (not a lowercase word, a built-in name, `custom`, a name already listed) is refused with the reason, and nothing is added. The desktop app's card also takes the icon and whether it blocks, and shows the label as the composer will and the word a comment with it starts with; in the terminal, `←` / `→` steps the icon of the label under the cursor and `b` switches its blocking.
- **Edit** a label's name, icon and blocking, **move** it up or down, or **remove** it.
- An entry the apps skip is listed with its warning. It can be moved or removed, not edited; correct it in `config.toml`. A change to another label never rewrites it, and a change to a label sets only the keys it is about, so a key Settings does not know stays as written.

The list is one setting, and both apps' composers offer the new labels as soon as it is applied. In the desktop app every action applies at once, and **Undo** brings a removed label back until the list is changed again; **Reset** leaves no custom labels. In the terminal app a change is marked unsaved like any other in the draft. A write puts the entries in the order shown, as `[[comments.labels]]` tables when every entry is a table and as an inline `labels = [...]` list when one is not (an entry kept as written because it cannot be used), and an empty list removes `[comments]` from the file.

## Label colours in themes

A theme gives comment labels their colours under `[tags]`, in a theme file (`themes/<name>.toml`), in `[themes.<name>.tags]` and in `[ui.theme_overrides.tags]`:

```toml
[tags]
blocker = "#e5534b"   # the five system labels
change = "#d4a72c"
question = "#a371f7"
nit = "#539bf5"
comment = "#768390"
custom = "#57ab5a"    # any other label
praise = "#a6e3a1"    # a custom label by its name
```

A label's colour is its own slot for a system label, then the theme's colour for its name, then `custom`. A key named after a system label sets that label's slot only, and a key that is not a label name is ignored; a named colour only colours a label of that name, it never adds a label. Every built-in theme has a `custom` colour apart from its five system ones, and gives `comment` its `muted` colour. A theme that `extends` another inherits that theme's `custom` and `comment`; a theme of its own that sets no `custom` or no `comment` (one written before labels) uses its `muted` colour there.

## Comment card colours in themes

A comment card in the diff has a background and an outline, the same for every label, and a review thread from GitHub has an outline of its own. All three are theme colours under `[diff]`, in a theme file, in `[themes.<name>.diff]` and in `[ui.theme_overrides.diff]`:

```toml
[diff]
comment_bg = "#252438"      # the card's background
comment_border = "#676878"  # the card's outline
github_border = "#4a7bd0"   # the outline of a review thread from GitHub
```

Every built-in theme's `comment_border` and `github_border` have at least 3:1 contrast against the pane's background, so a card stands out in light and dark themes alike. A theme that `extends` another inherits both outlines; a theme of its own that sets no `comment_border` outlines cards in its `[chrome] border` colour, and one that sets no `github_border` outlines GitHub's threads in its `[chrome] accent` colour.

The blame gutter's age bars are theme colours under `[blame]`, in a theme file, in `[themes.<name>.blame]` and in `[ui.theme_overrides.blame]`:

```toml
[blame]
fresh = "#6aa5f8"       # changed today
recent = "#62d0e0"      # within a week
month = "#3fb950"       # within a month
year = "#c792ea"        # within a year
older = "#7e8596"       # older than that
uncommitted = "#e3b341" # a line no commit has yet
```

A built-in theme derives every one of them from its own accent: the four older buckets are steps further towards the pane's background, spaced in contrast and ending at a floor that still has 3:1 against it. A theme that `extends` another inherits the six colours it does not set, and a theme of its own derives the ones it does not name from its own accent.

The colours of the groups of changed files are under `[groups]`, in a theme file, in `[themes.<name>.groups]` and in `[ui.theme_overrides.groups]`. The desktop app shows them in the bar of files, in the list and on the Overview:

```toml
[groups]
source = "#6c80bb"
tests = "#2d7f94"
config = "#986045"      # Config & Build
docs = "#7f6675"
generated = "#868686"   # generated files, lockfiles and binaries
```

Every built-in theme's five colours have at least 3:1 contrast on its surfaces, can be told apart with a colour blindness, and are none of the colours of a review state. A theme that `extends` another inherits the ones it does not set. In a theme of its own the ones it does not set are the built-in colours, moved towards its text colour until they show.

## Review Queue

The Review Queue lists open pull requests that involve you across repositories, filtered by saved views. It is opt-in, and a view can also filter on facts a host's search cannot express (unresolved threads, needs re-review, local review progress). The desktop app shows it on Home ([Features](features.md#home-recent-repositories-and-file-menu-desktop-app)); **Turn on the Review Queue** there saves `enabled = true`. The terminal app shows it over a review with `Q` and on the whole screen with `glintdiff queue` ([Features](features.md#the-review-queue-terminal-app)); `Enter` on its off card turns it on. Turning it on reads `config.toml` again and changes only `enabled`; a file that cannot be read is left as it is, and the queue stays off. In both apps' Settings, **Review Queue** has the on/off switch and the refresh interval first, then the view Home opens on and the views ([Editing views in Settings](#editing-views-in-settings)).

```toml
[review_queue]
enabled = false             # the queue is off until you turn it on
refresh_after_minutes = 5   # 1 to 1440; how long a refresh stays fresh
home_view = "Re-review"     # the view the desktop app's Home opens on; empty: the first view

[[review_queue.views]]
name = "Small and green"
query = "review-requested:@me size:<200 ci:passing"
```

- `enabled` turns the queue on. Turning it off in Settings deletes the saved list (`review_queue.json`, see below); a desktop app that starts with the queue off deletes it too.
- `refresh_after_minutes` is how old the queue may be when it is opened; opening it older than this refreshes it. A host that could not be asked (its request limit is used up, the login is refused, it cannot be reached) is not asked again on its own before this time has passed, or before the time it said its limit lifts; a refresh by hand always asks. A host that is no longer configured leaves the queue at the next refresh.
- `[[review_queue.views]]` are the view tabs, in the order written. A configured view replaces the built-ins; with none configured, the built-ins are *Needs review* (`review-requested:@me`), *Re-review* (`re-review:yes`), *No open threads* (`review-requested:@me threads:resolved`), *Has local drafts* (`in:queue local:drafts`), *Mine* (`author:@me`) and *Snoozed* (`is:snoozed`).
- `home_view` names the view the desktop app's Home opens on: the first time in a window, and again after this setting named another one. Otherwise Home comes back at the view it was left on. Empty (the default), or a name no view has, means the first view; a name no view has is reported at start and blocks nothing. A view renamed in Settings takes `home_view` with it, and removing it there empties `home_view`. The number at Home in the strip is that of the first view, whatever `home_view` names.
- `home_suggestions` and `home_filter`, which older versions had, mean nothing any more. A file that still has them loads without a warning, Settings does not show them, and a save leaves them as they are.
- A view with no name, a name used twice, a query that cannot be read (including one that names nothing to fetch), and a `refresh_after_minutes` outside 1 to 1440 are reported at start, each saying to edit `[review_queue]` in `config.toml`. None of them stops a start, and they never block saving other settings: Settings lists such a view with what is wrong with it, and it stays as written until it is corrected there or in the file.
- The switch and the refresh interval come first in **Settings → Review Queue** in both apps. Resetting the section (**Reset these**, or **Reset Section** and **Reset to Defaults** in the terminal app) turns the queue off, puts the refresh interval back to 5 minutes and removes the configured views, so the built-in ones are shown again; resetting another section leaves the queue alone. In the terminal app `←` / `→` step the interval a minute at a time from 1 to 1440. In the desktop app the interval is chosen from 1, 2, 5, 10, 15, 30, 60, 120, 240, 480 and 1440 minutes; any other value in `config.toml` is kept until the slider is moved.

### Editing views in Settings

**Settings → Review Queue** lists the views in their order, each with its query and whether it is served from the pull requests that involve you (*involvement*) or asks the host a question of its own (*custom search*). While none are configured the list is the built-in views, and the first change keeps them all as your own views, so none disappears. A view is added and edited where it is listed: its name (one line, not used by another view) and its query, which is read as it is typed. While the queue is on, the desktop app also says how many of the pull requests it has the query finds, and names the first. A query that cannot be read says why, with the term it is about marked, and cannot be added; a custom search says so next to it. A view is moved up and down, edited and removed on its row; removing the last view brings the built-in views back, and **Restore built-in views** does so at once.

The list is one setting, written as `[[review_queue.views]]` tables (an empty list leaves them out), and **Reset** brings back the built-in views. In the desktop app every action applies at once, and **Undo** brings back what the last one removed. In the terminal app a change is marked unsaved like any other in the draft, and `Enter` on a view edits it (its name, then its query), `Enter` on the two rows below the views adds one or restores the built-in views, `J` / `K` move the view under the cursor and `d` removes it.

Home has one setting of its own: **Opens on the view** (`home_view`), chosen from *First view* and each usable view by name (a list in the desktop app, `←` / `→` in the terminal app, where `d` resets it). Only the desktop app has a Home; the setting is in both, so a machine reached over SSH can be set up from the terminal.

From the queue, **Edit views** (`E` in the terminal app) opens Settings at the views. **Save as view** (`S`) keeps the chosen view with the filter line as a view of its own, once there is a filter that can be read (the desktop app shows the button only then): it asks for a name, adds the view after the others and selects it with the filter cleared, so its rows are the ones that were on screen. A custom search saved this way starts from the listing of the view it was made from, so GitHub is not asked again until it is older than `refresh_after_minutes`. In the desktop app the name is typed into a card under the filter line, and `Esc` closes it without saving. Only the views are changed in `config.toml`; a file that cannot be read is left as it is, and nothing is added. `glintdiff queue` has no review to open Settings over, so `E` there says where the views are edited.

### View queries

A query is a list of terms separated by spaces and combined with AND. A leading `-` negates a term, and a value with spaces is quoted: `label:"needs review"`. A bare word (without a qualifier) matches a case-insensitive substring of the title, the repository path, the author login or `#number`.

The filter line of the queue and the query of a view in Settings help with it alike: they list what can be typed (at once in the desktop app, `?` in the terminal app), complete it, and say what is wrong and what would be right ([Home](features.md#home-recent-repositories-and-file-menu-desktop-app), [terminal app](features.md#the-review-queue-terminal-app)).

| Qualifier | Matches when |
| --- | --- |
| `review-requested:@me` | a review is requested of you |
| `user-review-requested:@me` | you are a directly requested reviewer |
| `team-review-requested:org/team` | that team is a requested reviewer |
| `reviewed-by:@me` | you have reviewed it |
| `in:queue` | everything requested of you or reviewed by you |
| `author:LOGIN`, `author:@me`, `author:app/NAME` | the author; `app/` also requires a bot |
| `assignee:LOGIN`, `assignee:@me` | an assignee |
| `repo:owner/name`, `org:owner` | the repository, or any repository of an owner |
| `label:NAME` | a label, ignoring case |
| `base:BRANCH` | the base branch |
| `is:draft`, `is:ready`, `is:bot` | draft state, or a bot author |
| `is:snoozed` | you snoozed it on this machine. Every view hides snoozed rows unless its query has `is:snoozed`; `is:snoozed` alone lists the snoozed rows of everything the queue holds and asks the host for nothing |
| `threads:resolved`, `threads:unresolved` | unresolved review threads |
| `re-review:yes`, `re-review:no` | your review is on an older commit than the head, and you are not the author |
| `ci:passing`, `ci:failing`, `ci:pending`, `ci:none` | the CI rollup |
| `size:<N`, `size:>N`, `size:N..M` | additions plus deletions |
| `files:<N`, `files:>N`, `files:N..M` | changed files |
| `why:me`, `why:team`, `why:codeowner` | requested directly, requested through a team, or as a code owner |
| `local:cloned`, `local:started`, `local:drafts`, `local:changed` | a local clone exists, review has started, unpublished drafts exist, or the head moved since you last opened its review here (unknown when you never opened it here) |
| `sort:updated`, `sort:created`, `sort:size`, `sort:repo` with `-asc` or `-desc` | ordering only; without a direction the order is descending, and the default is `updated-desc` |

`-sort:` is an error: a sort term orders the list and is not a filter. A term over a fact that has not been fetched — threads, CI, local state, a missing size, or a review with no commit — is *unknown*, not false. A row that is unknown stays visible with a `?` instead of being hidden, and negating it stays unknown. A query with no term that can select what to fetch (`threads:resolved` alone, for example) is an error that asks for `author:`, `repo:`, `org:` or `review-requested:@me`: qualifiers about what is requested of or reviewed by you are answered from the queue, and every other query is a custom search sent to the host.

### The queue's snapshot

The queue keeps its last listings on disk so it can show them before anything is fetched. Like the recent repositories, this is per-user state, not configuration: it is kept outside `config.toml`, never inside a repository, and `GLINTDIFF_CONFIG` does not move it.

| Platform | Snapshot file |
| --- | --- |
| macOS, Linux | `$XDG_STATE_HOME/glintdiff/review_queue.json` when `XDG_STATE_HOME` is an absolute path, otherwise `~/.local/state/glintdiff/review_queue.json` |
| Windows | `%LOCALAPPDATA%\glintdiff\review_queue.json` |

- It holds, for each host and login, the listings the queue fetched (the involvement listing and one per custom-search view), when each was fetched, whether the host had more rows than were listed, and the pull requests' fields: titles, authors, labels, sizes, unresolved-thread counts and CI. Titles of private repositories are among them.
- It never holds a token, an error, or anything about your clones: local review progress and drafts are read again from each clone's review database, read-only.
- It is written atomically with owner-only permissions on Unix. A file that is missing, damaged or written by another version reads as an empty queue, and the next refresh writes it again.
- The listing of a custom-search view that is no longer configured is dropped from it.
- Turning the queue off in Settings deletes it, in either app. In the terminal app so does any save of its settings while the queue is off, and in the desktop app a start with the queue off. Deleting it by hand is always safe.

### Snoozed pull requests

The rows you snooze (`z` in the queue) are kept in a file of their own next to the snapshot, `review_queue_snoozed.json` (`$XDG_STATE_HOME/glintdiff/` or `~/.local/state/glintdiff/` on macOS and Linux, `%LOCALAPPDATA%\glintdiff\` on Windows). Nothing about a snooze is sent to a host.

- It holds, for each snoozed pull request, its host, repository and number, and when the snooze ends: when the pull request's last update on the host is no longer the one it had when you snoozed it, or at a time (the midnight after you snoozed it, where you are).
- A snooze ends on its own; `u` in the *Snoozed* view ends it by hand. A pull request that a refresh stops listing, and that no other listing holds, loses its snooze.
- It is written only when a snooze is made, ended or taken back, and then only that change is applied to the file as it is: two copies of GlintDiff running at once keep each other's snoozes.
- It is versioned and written atomically with owner-only permissions on Unix. A file that is missing, damaged or written by another version reads as nothing snoozed.
- Turning the queue off deletes it with the snapshot, in the same cases. Deleting it by hand brings every snoozed row back.

## Recent repositories state

Up to 12 recently opened repositories are remembered: for the desktop app's Home, **File → Open Recent** and command palette, and in both apps for finding the clone of a [Review Queue](features.md#the-review-queue-terminal-app) row. Both apps record the repository they open while `remember_recent_repositories` is on. Because this is per-user state rather than configuration, it is kept outside `config.toml` and never inside any repository:

| Platform | State file |
| --- | --- |
| macOS, Linux | `$XDG_STATE_HOME/glintdiff/recent.json` when `XDG_STATE_HOME` is an absolute path, otherwise `~/.local/state/glintdiff/recent.json` |
| Windows | `%LOCALAPPDATA%\glintdiff\recent.json` |

`GLINTDIFF_CONFIG` does not move this file. It stores only absolute working-tree paths and last-opened timestamps (no review content, tokens, or branch names), is written atomically with owner-only permissions on Unix, and is deleted when `[ui] remember_recent_repositories` is turned off under **Settings → General → Workspace** (the TUI also shows and saves the setting, as both apps share `config.toml`).

## The layout of the desktop window

Whether the [Outline](features.md#the-outline-of-the-desktop-app) shows, how high you made it, and whether the [strip](features.md#the-strip-and-the-switcher) shows names, once you chose that, is kept in a state file of its own, next to the recent repositories, and is no setting in `config.toml`:

| Platform | State file |
| --- | --- |
| macOS, Linux | `$XDG_STATE_HOME/glintdiff/window.json` when `XDG_STATE_HOME` is an absolute path, otherwise `~/.local/state/glintdiff/window.json` |
| Windows | `%LOCALAPPDATA%\glintdiff\window.json` |

`GLINTDIFF_CONFIG` does not move this file. With two windows open, the one that changed last is kept. A missing or damaged file shows the Outline at its usual height, and the strip with names where the window has room for them.

## Worktrees trusted for Code Mode

[Code Mode](assistant.md#code-mode) starts in a worktree only after you trusted it, once per worktree. The trust is kept by the worktree's canonical path in a state file of its own, next to the recent repositories, never in `config.toml` or a repository's `.git/glintdiff.db`:

| Platform | State file |
| --- | --- |
| macOS, Linux | `$XDG_STATE_HOME/glintdiff/code_mode_trust.json` when `XDG_STATE_HOME` is an absolute path, otherwise `~/.local/state/glintdiff/code_mode_trust.json` |
| Windows | `%LOCALAPPDATA%\glintdiff\code_mode_trust.json` |

Both apps list these worktrees under **Settings → Assistant → Trusted worktrees**, where **Stop trusting** takes one out of the file. Like the issue link patterns of one repository, the list is not part of `config.toml`: it is read when Settings or the section opens, a change is made at once, and no reset, and no **Save** or **Cancel** of the terminal app, touches it. A missing or damaged file shows an empty list; a change that cannot be written says so and leaves the list as it was.

`GLINTDIFF_CONFIG` does not move it. It is versioned and written atomically with owner-only permissions on Unix; a file that is missing, damaged, too large or written by another version trusts nothing. Every GlintDiff that is running shares it: a change takes a lock on a file of its own beside it (`.code_mode_trust.json.lock`, which can stay), so a worktree one of them stops trusting is not put back by another that writes at the same moment. When the lock is not free within a few seconds, nothing is changed and a message says so. Deleting it, or an entry in it, means you are asked again. Trust belongs to the folder's path, not to the repository: a worktree whose folder is moved or renamed is no longer trusted, and you are asked again there. The file is read, and written when you trust a worktree, on a thread of its own, never while a window or the terminal waits for it.

## The mouse in the terminal UI

`[ui] terminal_mouse` (on by default) lets `glintdiff` take the mouse: a click focuses a pane, shows a side panel tab, selects a file, a line or a row, and the wheel scrolls the pane under the pointer ([Keybindings](keybindings.md#the-mouse-in-the-terminal-ui) has the details). Turn it off under **Settings → General → Workspace → Mouse** in either app, or with `terminal_mouse = false`, to leave the mouse to the terminal, so a plain drag selects text. A change saved in Settings applies at once. The terminal gets the mouse back when `glintdiff` quits, when it crashes, and while `e` has an editor open. The desktop app does not read the setting.

## How the desktop app draws

`[ui] renderer` chooses how `glintdiff-gui` draws its window. It is a desktop app setting: the terminal app has nothing to choose, ignores the key, and shows no row for it, and its **Reset Section** and **Reset to Defaults** leave it as it is.

| Value | What the window does |
| --- | --- |
| `"auto"` (default) | As before this setting existed: the GPU where there is a usable one. On Windows and Linux the window shows its first frame drawn by the CPU and hands over to the GPU once it is ready; where the only GPU is a software one (Windows WARP, Mesa llvmpipe or lavapipe) it stays on the CPU until a frame needs the GPU. A Mac with a Metal device draws on the GPU from the start, and one without (a virtual machine without GPU passthrough) on the CPU |
| `"gpu"` | The GPU, including a software one, as soon as it is ready. Where there is no GPU at all the window still opens, drawn by the CPU. A Mac with a Metal device draws as with `"auto"` |
| `"cpu"` | The CPU: no GPU is started for the app's views. Useful when a graphics driver misbehaves, and in virtual machines and remote sessions without a usable GPU |

Pick it under **Settings → Appearance → Renderer**. The choice is made when the window opens, so a change takes effect the next time GlintDiff starts.

A window drawn by the GPU gives the GPU and its memory back once it has been minimized for 30 seconds, and takes them again when you restore it. On Wayland a window is not told that it is minimized, so it keeps them there.

Two things come before the setting, in this order, and Settings says so under the row when one of them does:

1. The environment variable `RUNE_CPU_FIRST`, read by Rune, the toolkit the desktop app is built with: `only` draws on the CPU, `gpu` (or `prefer-gpu`) and `auto` as above, and `off` (or `0`) opens directly on the GPU and does not fall back to the CPU when there is none. Any other value is ignored.
2. `glintdiff-gui --renderer <auto|gpu|cpu>` ([Command line](cli.md#switches)), for one run: the way in when the window does not draw at all.

What CPU drawing leaves out:

- Purely decorative effects (a blur, a turned layer) are drawn without the effect. The desktop app's own views use none of them.
- Some content only a GPU can draw: a custom shader, for example, or a window larger than the buffer the CPU draws into. On Windows and Linux such a frame still starts the GPU, so `"cpu"` is a strong preference there rather than a guarantee. On macOS there is no handover to the GPU and such a frame is not drawn. None of the desktop app's views needs a GPU.
- A headless render (`--snap`) is drawn as it always was, whatever the setting says.

A value the app does not know, such as `renderer = "vulkan"`, does not stop it from starting: the window draws as with `"auto"`, the status bar says so at start unless another startup warning comes first, and the Settings row names the value until another one is picked. A value that is not text, such as `renderer = 1`, is read the same way. It does not keep other settings from being saved.

## Crash reports

When the terminal UI or the desktop app panics, it writes a crash report into `crashes/` next to `recent.json` in the same state folder (`$XDG_STATE_HOME/glintdiff/crashes/` or `~/.local/state/glintdiff/crashes/` on macOS and Linux, `%LOCALAPPDATA%\glintdiff\crashes\` on Windows). `GLINTDIFF_CONFIG` does not move it. The folder and each report are readable by their owner only on Unix, a report is at most 64 KiB, and only the 10 newest are kept. A report that was seen is renamed to end in `.read.txt` and is not offered again. When no state folder can be found (no home folder), no report is written. There is no setting: nothing is ever sent, and deleting the folder is always safe. What a report holds is in [Features](features.md#crash-reports).

## Issue links

A pattern is a key prefix with a URL template: with `PROJ-` and `https://jira.example.com/browse/PROJ-<num>`, `PROJ-1234` in a branch name, a commit message or a pull request becomes a link ([Issue links and the review's issue](features.md#issue-links-and-the-reviews-issue)). There are patterns from three sources. When several have the same prefix, whatever its case, the first of these counts:

1. **Yours for one repository**, kept in its `.git/glintdiff.db`, which its worktrees, the command line and both apps share.
2. **The host's for the repository**, which on GitHub are the autolink references in the repository's settings. A sync reads them.
3. **Yours for all repositories**, kept in `config.toml`:

```toml
[issue_links]
from_host = true           # a sync also reads the patterns of the repository's host

[[issue_links.patterns]]
key_prefix = "PROJ-"       # 1 to 32 characters, no whitespace
url_template = "https://jira.example.com/browse/PROJ-<num>"  # http(s), with <num> where the reference goes
is_alphanumeric = false    # the reference may have letters; true when left out, as in GitHub's API
```

A key such as `PROJ-1234` is recognised without a pattern too, only without a link. That guess ends once you make a pattern for the repository, because yours then say which prefixes are real there; the patterns of its host and the ones for all repositories leave it on.

Every pattern is checked when it is stored and again when it is read, wherever it comes from. Neither the prefix nor the template may hold an invisible character or one that changes the reading direction. One that cannot be used makes no link and does not stand in the way of another; an entry of the file that cannot be used stays as written, and stops neither a start nor another change.

### Issue links in Settings

**Settings → Issue links** in both apps lists the patterns by where they apply, with an example of what each makes: below every pattern in the desktop app, below the one under the cursor in the terminal app. One that is not used says why: another pattern with its prefix counts, or it cannot be used.

- **All repositories.** Add, edit and remove your patterns for every repository, also with no repository open. They are settings like any other: they apply at once in the desktop app, where **Undo** brings a removed one back, and with **Save** in the terminal app, which says of a change that it is not saved yet.
- **The open repository**, by its name. Your patterns for it are not in `config.toml`, so a change is stored at once in both apps and has no change marker. **Save**, **Cancel** and the resets leave them alone. Removing one asks first, because the pattern belongs to the repository and every worktree of it, and leaves the removed pattern in the form, so adding it again undoes the removal. With no repository open, the desktop app offers to open one.
- **From the host**, marked with its name. These cannot be edited here. The list says when they were read or why there are none, and when the last sync could not read them.

To move a pattern from one repository to all of them, or back, add it there and remove it here. The list is read again when Settings or the section opens and after each change, so a change made elsewhere (`glintdiff autolink add` in a terminal) shows up. In the desktop app a pattern you were typing is still in its card when you leave Settings and come back.

### Patterns from the repository's host

While `from_host` is on, a sync (`S`, `glintdiff sync`) also reads the patterns the repository has on its host. The next sync brings them up to date, and one that is gone there is gone here. Nothing else asks for them: not a start, not opening a repository, and not Settings.

- GitHub shows autolink references to repository admins only. Without admin access a sync goes on as usual and says nothing about it; Settings says why there are no patterns: no login, a token that lacks the permission or is not authorised for the organisation's single sign-on, no admin access or a login that is not allowed to use it, or a repository that was not found. If you had access before, the ones read last stay, with when they were read. A sync that could not reach GitHub leaves them too.
- With `[github] backend = "mcp"` there are none, because the MCP server does not give them.
- They are kept by host and repository, so a remote that leads to another repository does not get those of the one before.
- At most 1000 are kept, and Settings says when the list was cut.
- With the switch off nothing is asked, and what was read before does not count. Nothing is asked either while `config.toml` cannot be read, since the switch may be off there. Settings says so and counts it as no change; the command line says it on stderr.

Patterns you copied from GitHub into a repository before, or copy with `glintdiff autolink import --github`, are your own patterns of that repository: a sync does not change them, and they count before the host's.

## MCP servers of the providers

The GitHub and Atlassian providers can read pull requests and issues through an MCP server instead of `gh` or REST. **Settings → Providers** writes these entries for you; by hand they look like this:

```toml
[github]
backend = "mcp"
mcp_server = "github"            # the name under [mcp_servers]

[atlassian]
backend = "mcp"
mcp_server = "atlassian"

[mcp_servers.github]
transport = "stdio"
command = "npx"                  # a program's name or an absolute path
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_PERSONAL_ACCESS_TOKEN = "${GITHUB_TOKEN}" }   # ${VAR} is read from your environment

[mcp_servers.atlassian]
transport = "streamable_http"
url = "https://mcp.atlassian.com/v1/mcp"
bearer_token_env = "ATLASSIAN_MCP_TOKEN"
```

### Where a stdio server runs

A stdio server is often started through a launcher such as `npx`, `bunx` or `uvx`, and launchers read the directory they run in. In the repository under review, npm 11.21.3 takes its registry from the repository's `.npmrc`, runs code that `.npmrc` names under `node-options`, and runs a program from the repository's `node_modules` instead of the package it was asked for; bun 1.4.5 runs the `preload` of the repository's `bunfig.toml` and loads its `.env`. uvx 0.13.12 reads nothing from it. Other launchers' project files (`.yarnrc`, `.tool-versions`, `.envrc`) have not been tried; they are not in the directory a server starts in either. Those files belong to the branch you are reviewing, so a server is never started there.

- **A directory of its own.** Each connection to a server gets a new, empty directory (`glintdiff-mcp-…`), made the same way as the [assistant's](assistant.md#where-the-agent-runs): created new every time, for your user only on macOS and Linux, holding an empty Git repository and an empty `package.json`, and removed when the connection ends, after the server has been stopped. On macOS and Linux the server leads a process group of its own and the whole group is stopped, so a server that `npx` started as its child goes too; on Windows only the started process is stopped, and the directory can stay behind while something it started still runs in it. If GlintDiff is killed, the directory stays behind; it is safe to delete.
- **An empty `package.json`.** npm does not stop at a Git repository: it takes the nearest directory above with a `package.json` or a `node_modules` as its project and reads that project's `.npmrc`. The empty file makes the server's own directory the project, which has no `.npmrc`.
- **Where the directory is made.** In the system's temporary directory when nobody else can write to it or to any directory above it, which is the case on macOS. Otherwise, as with `/tmp` on Linux, in `$XDG_RUNTIME_DIR` (`/run/user/<uid>`) when that is closed in the same way, because `npx <name>` runs a `node_modules/.bin/<name>` it finds in any directory above the one it runs in, and anyone can create one in `/tmp`. When neither is closed, the temporary directory is used all the same. On Windows it is your temporary directory, which is your own; its owner and permissions are not checked.
- **Never inside the repository.** When that directory lies inside the repository under review (a `TMPDIR` an `.envrc` points into the project), the server is not started and the error says so.
- **Git's way back is removed.** `GIT_DIR`, `GIT_WORK_TREE` and the other variables that point `git` at a repository are removed for the server, also when the server's `env` sets them; `PWD` names the new directory and `OLDPWD` is dropped. The rest of your environment is passed on, with the server's `env` on top.

What this changes for you:

- **The command is a program's name or an absolute path.** A relative path such as `./bin/server` is refused, since there is no repository around it to be relative to. Relative paths in `args` are relative to the server's empty directory, so give files a server needs as absolute paths.
- **A server that needs the repository as its working directory does not work as a provider.** The GitHub and Atlassian servers talk to the hosted services and need nothing from it, and there is no setting that starts a server in the repository.

What this does not cover:

- **Your environment.** It is passed on as it is: your `npm_config_*` and other launcher variables apply, and a search path with entries inside the repository decides which programs run. If GlintDiff itself is started by `npm run` in the repository, npm has already put that repository's `.npmrc` settings into the environment as `npm_config_*`.
- **Your own launcher configuration**, such as `~/.npmrc` or `~/.config/uv/uv.toml`, applies as always.
- **A shared temporary directory without a closed alternative.** When GlintDiff falls back to a `/tmp` others can write to, another user's `/tmp/node_modules/.bin` or `/tmp/package.json` can still reach a server started through `npx`. Set `TMPDIR` to a directory of your own to rule that out.
- **What the server is.** The server runs as you, with whatever access its own configuration and tokens give it.

`glintdiff mcp` is not one of these servers: it is the server other programs start, and where it runs is up to them. Servers reached over HTTP (`transport = "streamable_http"`) are not started by GlintDiff at all.

## Environment variables

These change how GlintDiff behaves. Credentials are not listed: the provider and assistant
settings name the environment variable or Keychain entry that holds each one.

| Variable | Effect |
| --- | --- |
| `GLINTDIFF_CONFIG` | Use a settings file at another path, on every platform. The themes folder does not move with it |
| `XDG_CONFIG_HOME` | macOS and Linux: the folder `glintdiff/` is kept in for configuration, when it is an absolute path (default `~/.config`) |
| `XDG_STATE_HOME` | macOS and Linux: the folder `glintdiff/` is kept in for state (`recent.json`, `review_queue.json`, `review_queue_snoozed.json`, `window.json`, `crashes/`), when it is an absolute path (default `~/.local/state`) |
| `GLINTDIFF_IMAGE_PROTOCOL` | Choose the terminal graphics protocol for image previews, or `none`: see [Images in the terminal](features.md#images-in-the-terminal) |
| `RUNE_CPU_FIRST` | Desktop app: how the window draws, before `--renderer` and `[ui] renderer`: see [How the desktop app draws](#how-the-desktop-app-draws) |
| `GLINTDIFF_LOGIN_ENV` | `0` stops the desktop app from asking the login shell for its environment: see [Shell environment](install.md#shell-environment) |
| `VISUAL`, `EDITOR` | The editor `e` opens the focused file in when `[editor] command` is not set: `$VISUAL`, then `$EDITOR`, then `vi` |
| `TMPDIR` (`TMP` on Windows) | Where the assistant's agents and the providers' stdio MCP servers get their private directories: see [Where a stdio server runs](#where-a-stdio-server-runs) |
| `XDG_RUNTIME_DIR` | Linux: used for those directories instead when the temporary directory is one others can write to |
| `NO_COLOR` | Set to anything but an empty value, the terminal UI draws without colour |
