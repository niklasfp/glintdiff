# Features

What GlintDiff does, feature by feature. Both apps, `glintdiff` (terminal) and `glintdiff-gui`
(desktop), have every feature here unless a section says otherwise. The keys are listed in
[Keybindings](keybindings.md), the commands in [Command line](cli.md).

- [The two apps](#the-two-apps)
- [Start page, recent repositories and File menu (desktop app)](#start-page-recent-repositories-and-file-menu-desktop-app)
- [Stale-hunk tracking](#stale-hunk-tracking)
- [Since Last Review Pass](#since-last-review-pass)
- [File triage](#file-triage)
- [Diff views and AST outlines](#diff-views-and-ast-outlines)
- [Submodule changes](#submodule-changes)
- [Preview of images and Markdown](#preview-of-images-and-markdown)
- [Issue links and the review's issue](#issue-links-and-the-reviews-issue)
- [Comments and handoff to coding agents](#comments-and-handoff-to-coding-agents)
- [Read-only on Git, safe with worktrees](#read-only-on-git-safe-with-worktrees)

Described on their own pages: the [review assistant](assistant.md), and
[pull requests](pull-requests.md) (reviewing one without checking it out, and its description in
the `PR & Jira` tab).

## The two apps

There are two frontends over the same pure-Rust engine and shared `.git/glintdiff.db` review state. Both are built to stay fast and low on memory on large branches: the per-file statistics of the change list are computed once, in parallel, and kept in `.git/glintdiff.db`, so opening the same review again does not diff every file; diffs and highlighting are computed only for the file in view. The side panel opens on `Comments`, followed by `AST Symbols`, `PR & Jira` and `AI`.

Both open at once, whatever the size of the change. The window or terminal is drawn before anything is listed; the changed files follow, then each file's line counts. A row shows `…` where its counts will be, and no row moves when they arrive.

| App | Interface | Highlights |
| --- | --- | --- |
| **`glintdiff`** | Terminal UI (`ratatui`) + CLI + MCP server | Runs anywhere (including SSH), Vim-native, `summary`, `export`, and `mcp` handoff |
| **`glintdiff-gui`** | Native GPU desktop app (Anomaly Rune) | Hardware-accelerated dark/light UI, 80-language `rune_kit::syntax`, `⌘K` / `Ctrl+K` command palette |

Both can be driven from the keyboard alone. The workspace has three panes (the file navigator, the main pane with the diff, the side panel); `Tab` and `Shift-Tab` give the keyboard to the next one that shows, and the keys that move act on the pane that has it. In the diff and the Source view they move a cursor line, which is the line a comment, a hunk mark or a jump to a definition starts from. In `glintdiff-gui` the pane that has the keyboard is drawn with a ring and the cursor line is marked across its row; a click sets both. The keys are listed in [Keybindings](keybindings.md).

## Start page, recent repositories and File menu (desktop app)

Started outside a Git repository (from Finder, the Dock, an application menu, or a terminal in another directory) — or after **Close Repository** — `glintdiff-gui` opens on its start page:

- **Open Repository…** (`⌘O` on macOS, `Ctrl+Shift+O` on Linux and Windows, or `o` on the start page) opens the system folder picker. Choosing a folder inside a Git repository opens its review in the window without restarting; dropping a folder anywhere on the window does the same. A folder outside any Git repository stays on the start page and says why.
- **Open Pull Request…** (`#`) works without a repository open: a pull request URL or `owner/repo#123` is matched against the Git remotes of recent repositories (most recent first) and opens in the matching clone; a bare number lets you pick one of the recent repositories. If no known repository matches, the prompt names the repository needed and offers **Choose its folder…** (cloning is not done). See [Pull requests](pull-requests.md#reviewing-a-pull-request).
- **Recent repositories:** repositories opened before, most recent first, showing each folder's name, path, current branch and, when its `.git/glintdiff.db` holds a review for that branch, a line of progress (reviewed/flagged files, open comments, cached pull request). Progress is read off the UI thread, read-only, without listing changes or touching the network; a missing repository is shown as missing and can be removed (`x` or **Remove**). Clear the list with **Clear** / **Clear Recent**, or turn remembering off under **Settings → Appearance & UI → Remember recent repositories** (see [Configuration](configuration.md#recent-repositories-state)).
- **File menu and command palette:** macOS carries a native **File** menu (**Open Repository…**, **Open Pull Request…**, **Open Recent ▸** with **Clear Recent**, and **Close Repository**, enabled only when each can act). Windows and Linux have no native menu bar in Rune; the command palette (`⌘K` / `Ctrl+K`) carries every action on all platforms. While a repository is open, the **⌂ Home** button beside the file navigator toggle returns to the start page on every platform; like **Close Repository**, it asks first when a draft would be lost. The palette's **Close Repository** entry does the same (its hint says Home / Start Page) and is found by searching for "close repository", "home" or "start".
- **Switching repositories cleanly:** opening another repository or closing the current one replaces the review in the same window through the background worker, drops late answers from the previous review, moves the file watcher, and resets per-review state. Any unsaved draft (comment composer, publish review summary, assistant input or in-flight answer, unsaved settings, or pattern draft) asks for confirmation before discarding, and switching is refused while a review is being published.

This feature is desktop-only: `glintdiff` (terminal UI) is started from a shell inside a repository or with `--repo`.

## Stale-hunk tracking

Every hunk is keyed by SHA-256 of its normalized diff content (`path + removed + added`), not line numbers. When an agent edits again, untouched files and hunks stay `Reviewed` and only newly modified hunks flip to `Stale` (`3/4 reviewed · 1 stale`).

## Since Last Review Pass

Compressed last-reviewed file snapshots in `.git/glintdiff.db` let you inspect *only what changed since your last review pass*.

## File triage

Automatically groups changed files into `Stale / Flagged`, `Source`, `Tests`, `Config & Build`, `Docs`, and `Generated / Lockfiles / Binary` (collapsed by default, honoring `.gitattributes` `linguist-*` rules). Cycle between **Triage Groups**, **Directory Tree**, and **Flat (Churn / Path / Unreviewed)** with `t`.

## Diff views and AST outlines

Switch freely between **Side-by-Side (`Split`)** and **Unified** diff views (auto-responsive in the TUI at `≥ 120` cols), with `tree-sitter` changed-symbol outlines (`AST Symbols`: `Enter` or a click jumps to a symbol, `/` filters the list), intra-line word diffing, expandable context (`+20` / full file), and whitespace-ignore mode (`-w`).

The terminal colours 26 languages: Rust, TypeScript, TSX, JavaScript, Python, Go, C, C++, Java, C#, Ruby and Bash, plus YAML, HTML, JSON, TOML, CSS, SQL, XML and SVG, Markdown, Dockerfile, Make, PHP, HCL, Protocol Buffers and diff files. The last fourteen have no symbol outline (the `AST Symbols` tab lists code only). The desktop app colours files with `rune_kit::syntax` (80 languages) and resolves the same names and extensions, including `.svg`, `Dockerfile.*`, `Containerfile`, `GNUmakefile` and shell dotfiles. Both apps colour the code blocks of rendered Markdown in the language a fence names.

### What the outline lists

The outline of a whole file (Source view) and the changed symbols (Diff view) list a type's members under it, indented one step for each symbol around them (up to four). A member that is not listed right under its type (in Diff view a removed member is placed by its old line, which can fall among another type's members) is not indented and has its type named before it instead (`Invoice.Total`, `Invoice::send` in Rust, C and C++), and so does every member while a filter narrows the list. A property is one entry from its first accessor to its last, so a change to its setter alone changes it. Kind labels, which also work as filter prefixes (`ctor:`, `prop:Total`): `fn`, `method`, `ctor`, `dtor`, `prop`, `field`, `struct`, `class`, `iface`, `trait`, `impl`, `enum`, `variant`, `mod`, `const`, `type`, `macro`, `test`.

| Language | Members listed under their type | Left out |
| --- | --- | --- |
| C# | constructors (`ctor`), finalizers (`dtor`, `~Invoice`), properties, indexers (`this[int]`, one entry per overload) and events (all `prop`, one entry per property whatever its accessors), methods; in classes, structs, records and interfaces | fields, operators, conversion operators, delegates, the parameters of a record's primary constructor, namespaces as containers. An explicit interface implementation (`int IStore.Count`) next to a property of the same name is one entry with it |
| Java | constructors and the compact constructor of a record (`ctor`), methods; in classes, interfaces, enums, records (`struct`) and annotation types (`iface`, their elements `method`) | fields, enum constants, record components |
| TypeScript, TSX | `constructor` (`ctor`), `get` / `set` accessors (one `prop` for the pair), methods and abstract methods, fields (`field`); in interfaces property signatures (`prop`), method signatures and accessor signatures; abstract classes | index signatures, construct signatures (`new (…)`), call signatures. The properties of a type literal (`opts: { retries: number }`) stay fields: they are part of a type, not members of one. A `static get` and an instance `get` of the same name are one entry |
| JavaScript | `constructor` (`ctor`), `get` / `set` accessors (one `prop` for the pair), methods | class fields |
| C++ | constructors and destructors (`ctor`, `dtor`) declared or defined in the class and defined outside it (`Invoice::Invoice()`, `Invoice::~Invoice()`), member functions declared or defined in the class (`method`, also those returning a reference, operators as `operator==`, and member templates), data members (`field`, also pointers to functions), namespaces (`mod`) with what is in them | conversion operators (`operator bool()`); a member function defined outside its class (`void Invoice::send() {}`) stays a `fn` qualified with `Invoice`, because the grammar cannot tell a class from a namespace there. Go to definition prefers a definition over the declaration in the class |
| Python | `__init__` (`ctor`), `__del__` (`dtor`), `@property` / `@cached_property` with its setter and deleter (one `prop`), methods; only functions in the class's own body | `__new__`, which stays a method; attributes assigned in `__init__`; a function nested in a method stays a method |
| Ruby | `initialize` (`ctor`), `attr_reader` / `attr_writer` / `attr_accessor` (a `prop` for each name, one per name), methods; in classes and modules | `define_method` and other metaprogramming |
| Go | the methods of an interface type; methods with a receiver are qualified with its type, as before | struct fields, embedded interfaces |
| Rust | methods of `impl` and `trait` blocks and struct fields, as before. Rust has no constructors or properties: `new` is a method | |
| C, Bash | functions and structs, as before. No members | |

Both apps draw only what is in view, so a diff of tens of thousands of lines scrolls like a short one. A file is highlighted up to `256 KiB` in the terminal and `128 KiB` in the desktop app, and loaded up to `2 MiB`. A code block in rendered Markdown is coloured up to `64 KiB`, and a YAML, XML or HTML document nested too deeply for its grammar (about 200 levels) is shown plain rather than parsed. An image (a PNG, JPEG, GIF, WebP, BMP, ICO or SVG file, by its name) is read up to the `16 MiB` an image preview decodes, so it previews without loading it by hand and, unless it is SVG text, shows as a binary file; a larger one says that it is too large to preview. A file over `2 MiB` that is not loaded says "Large file not loaded", or "Binary file" when its first bytes on disk show it is one. `L` in `glintdiff`, or "Load anyway" under the notice in the desktop app, loads a larger one, and that holds for the file while the app shows the review: it stays loaded whole through a reload, a comment or a mark, another context width, its Source view and a visit to another file, also when it has grown since. No other file is loaded over the limit, and the choice is forgotten when the file is no longer among the changes, when you switch to another review, and when the app closes. The desktop app draws the first 10,000 characters of a line; a note in the line says how many follow and reads "including changes" when changed text is among them, and the whole line is in your editor (`e`). Recomputing a diff (reload, whitespace, more context) keeps the row you are reading where it is, and another file opens at its top.

| Desktop: the changed symbols of a file in the `AST Symbols` tab, light theme | Desktop: command palette (`⌘K` / `Ctrl+K`) |
| --- | --- |
| ![GlintDiff desktop app in the light theme with the outline of changed symbols in the side panel](../assets/screenshots/gui-symbols-light.png) | ![GlintDiff desktop app with the command palette open](../assets/screenshots/gui-palette-dark.png) |

## Selecting and copying text

In the desktop app text is selected and copied as in a browser: drag across it, double-click a word, triple-click a paragraph, shift-click to extend, then `⌘C` / `Ctrl+C`. A click that is not a drag still does what it did (a link opens, a line becomes the cursor line).

- **Diff and Source view:** the code of each line can be selected, from line to line and on past the rows in view; scrolling keeps the selection, and making one never moves the view or the cursor line. A copy holds the code only: no line numbers, no `+` / `-` signs, no hunk headers, no folded context and no comments. In the Split layout it holds the lines of the side the selection started on, and only that side is drawn selected. A line too long to draw whole is copied whole. `⌘A` after a click in the code selects the whole diff. A copy of more than 10,000 lines that were never drawn, or more than 4 MiB, stops there, and the status bar says how many lines it holds. Another file, the other layout or another review ends the selection. On macOS and Windows a right click on the code opens a menu whose Copy copies the same way. On a line of a file the review changes that menu also has **Go to Definition** and **Peek Definition**, which do what `gd` and `K` do for the identifier under the pointer; a click that lands past the text of the line takes the nearest identifier. While a selection reaches over thousands of lines that are not drawn, every change on screen (a scroll, a new frame of the view) reads it again, up to 10,000 of those lines: on a diff of tens of thousands of lines, `⌘A` makes scrolling noticeably slower until the selection ends.
- **Markdown preview, pull request description, comments:** a document is one selection, across its paragraphs, lists, tables, code blocks and callouts, and in a file the front matter above it. A copy is plain text: the callout's title before its text, a table's cells separated by tabs, none of the Markdown markup. Each comment is a selection of its own.
- **Nothing selected:** `⌘C` copies the code of the cursor line while the main pane has the keyboard.

A copy goes to the clipboard and nowhere else. The other text of the side panel (the pull request's title and threads, the `Comments` and `AST Symbols` lists, the assistant) and of the file navigator cannot be selected.

In `glintdiff` the terminal selects and copies. While `glintdiff` takes the mouse (`[ui] terminal_mouse`, on by default) hold the terminal's modifier while you drag, `Shift` in most terminals and `Option` in iTerm2 and Terminal.app; with the setting off, the terminal selects as it always does. What it copies is what the screen shows, line numbers, signs and both sides of the Split layout included. What a click and the wheel do in `glintdiff` is in [Keybindings](keybindings.md#the-mouse-in-the-terminal-ui).

## Submodule changes

A submodule that was added, removed or moved to another commit is a row of the change list with badge `S`, under `Config & Build`: `submodule bumped abc1234..def5678`. Its body is the path and the two commit ids in full; it can be marked reviewed, goes stale when the pointer moves again, and can carry a comment. Only the pointer the repository records is read (in the working-tree modes, the staged one): GlintDiff never opens, fetches or initialises the submodule's own repository, so the submodule's commits and files are not shown. A path that changes between a file and a submodule stays one row, the file's, and names both: `file deleted, submodule added at abc1234`. `glintdiff summary`, the exports and the review tools list the same rows.

## Preview of images and Markdown

A full-file view (the Source view, or a diff with full-file context) can switch between source and a rendered preview with `M`: Markdown with headings, lists, task lists, tables, quotes, alerts, links and highlighted code blocks ([what is rendered](#what-markdown-is-rendered)), and PNG, JPEG, GIF, WebP, BMP and ICO images as pictures. A changed image shows old and new side by side with the change in pixel size and byte size, and can be [compared in other ways](#comparing-a-changed-image). The desktop app draws images (and SVG) on a zoomable stage with a checkerboard behind transparency; the terminal draws them through the Kitty, iTerm2 or Sixel graphics protocol where it has one, and otherwise shows the format, pixel size and byte size. Previews never fetch from the network and never read outside the repository: a Markdown image is shown when its link names a file of the repository at the reviewed revision, and as its alt text otherwise. In the desktop app an image of the repository in a heading, a table cell, emphasis or a link (a row of badges) is drawn on the text's line, at the line's height; a linked one keeps its link, but pressing the picture does not follow it. Oversized and undecodable files keep the placeholder and say why.

![GlintDiff desktop app showing a Markdown file as a rendered preview](../assets/screenshots/gui-preview-dark.png)

### What Markdown is rendered

A previewed file, a pull request description and the body of a review comment, a reply or a pull request's review thread are read by the same rules and drawn by the same renderer in each app, so what is written the same way looks the same in all of them. This is what becomes of GitHub's Markdown:

| On GitHub | In GlintDiff |
| --- | --- |
| Headings, emphasis, strikethrough, lists, task lists, tables, quotes, rules, fenced code | Rendered, code with syntax highlighting. Task lists are read-only |
| Alerts: `> [!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]` | Callouts with a bar and a title in the colour of their kind; the title has an icon in the desktop app and a mark in the terminal, and its word says the kind where colour cannot. As on GitHub an alert is a quote at the top level of the document whose first line is the marker alone, in upper or lower case, with something under it. Any other quote that starts with `[!…]` (another kind, text after the marker, a marker with nothing under it, a quote inside a list or another quote) is an ordinary quote that shows the line as written. A document's first 128 alerts are callouts |
| Emoji shortcodes: `:rocket:` | About 120 common ones are shown as their emoji. A name that is not among them stays as written, and so does one inside a word, an address, a time (`10:30:45`) or code, and one that is the label of a reference link (`[:rocket:]`) |
| Web addresses written out | Links |
| Issue and pull request references: `#12`, `PROJ-12` | Links in a description and a comment. Text in a file |
| Images | A file shows the images of the repository it links to, a description or a comment shows `[image: alt text]`. Nothing is fetched. An image from a web address is `[image: alt text]` in a file too, a link to the address. In the desktop app an image of the repository that is alone in a link on its own line (a logo) is drawn and follows the link when pressed; an image inside a table cell, a heading or a line of other text or images (a row of badges) is drawn on that line at the line's height, and a linked one keeps its link but pressing the picture does not follow it. The terminal shows every image of a file as `[image: alt text] (path)`, and the picture with Preview when the file itself is an image |
| HTML: `<details>`, `<summary>`, `<kbd>`, `<sub>`, `<sup>` and the rest | Never interpreted. In a description or a comment the tags are removed and their text stays; a summary starts with `▸`, and a `<kbd>` that holds the name of a key is shown as inline code. A file shows HTML as it is written, as text: a `<picture>` or an `<img>` shows its tags and loads no picture |
| `@mentions`, commit ids | Text: without asking the host, a mention cannot be told from `@Override` in a sentence about code |
| Footnotes | Shown as written |
| Line breaks | Two spaces or a backslash at the end of a line break it. A single line break does not; GitHub breaks there in a description and not in a file |
| Heading anchors, math, Mermaid diagrams, colour chips | Not rendered. A Mermaid or math block is shown as its source |

A description and a comment are read the same way: both are text someone else wrote (a comment or reply may come from an agent or from the reviewers on GitHub). A file and those two differ where they are text from somewhere else:

- Front matter is read only at the start of a file. A description or a comment that starts with `---` starts with a rule.
- A relative link opens a file of the repository from a file's preview. In a description or a comment only `http(s)` links are links, so nothing in it can name a file on your machine, and a link opens the browser only when you follow it.
- A file shows its HTML as text; a description or a comment loses its tags.
- References are links only in a description or a comment, where they are about the review.
- A bare `www.` address is a link in the desktop app's file preview only.

A description or a comment over 256 KiB is shown as plain text with a note, and a Markdown file over 1 MiB is not previewed. You write a comment as plain text; it is shown as Markdown once it is stored. Exports, the command line and the review tools hand out Markdown as it was written, never the rendered form.

### Front matter

A Markdown file that opens with front matter (YAML between `---` lines or TOML between `+++` lines, as agent skills and static-site pages do) shows it in the preview as a block of keys and values above the document instead of a stray rule and heading. Lists and one level of nesting are structured; anything deeper or unreadable is shown as it is written, and web addresses in values are links.

### Comparing a changed image

A changed image has an old and a new picture, and its preview compares the two in one of these ways. `I` goes to the next one in both apps, the desktop app also has them as a row of buttons under the picture, and the one you chose is used for the next changed image too. An added or a deleted image has one picture and nothing to choose.

| Mode | Where | What it shows |
| --- | --- | --- |
| **2-up** (`Side by side` in the terminal) | both | Old beside new, each fitted into its half of the pane. This is how a changed image opens. |
| **Swipe** | desktop app | The new picture over the old one with a divider between them: old to its left, new to its right. Drag the divider, or move it 5% at a time with `<` and `>`. |
| **Onion Skin** | desktop app | The new picture over the old one at an opacity you set with the slider, or 5% at a time with `<` and `>`: 0% is the old picture, 100% the new one. |
| **Flip** | terminal | One picture at a time in the same cells: `<` shows the old one, `>` the new one. A terminal draws a picture whole or not at all, so this takes the place of Swipe and Onion Skin there. |
| **Difference** | both | The pixels that differ, in magenta on a faded grey copy of the picture, with how many differ, their share, and the rectangle that holds them all. The comparison is exact, with no tolerance: a change of one step in one colour channel of one pixel counts. |

The two pictures are never scaled against each other. Where they are drawn over one another (every mode but 2-up) each is at its own pixel size, aligned at the top left, on an area as wide as the wider and as tall as the taller one, and that area is what is fitted to the pane and zoomed. When the sizes differ, the desktop app frames each picture in its colour (the old one in the colour of removed lines, the new one in that of added lines), and Difference counts the area only one picture covers as differing and says so next to the count.

In the desktop app Swipe, Onion Skin and Difference share one zoom, so switching between them keeps what you are looking at; 2-up keeps a zoom per side. The row of modes and the note about the file's comments stay where they are in every mode.

Difference is for images made of pixels: SVG has 2-up, Swipe and Onion Skin. It needs both pictures decoded whole, so the two together (the wider width by the taller height) may have at most 24 megapixels; over that the pane says why there is no difference image. Of an animated image the first frame is compared. Difference compares the pixel values the files store, at 8 bits per channel and without applying an embedded colour profile: the same values saved under another profile do not differ, though the desktop app may draw them in other colours, and a change in the lower bits of a 16-bit image is not seen.

Swipe and Onion Skin draw the two pictures 2-up already shows and keep no further copy. The difference image is computed in the background when the mode is chosen and dropped when you leave the mode or the file, or hide the preview. When the file is loaded again (after a comment, or `r`), the desktop app keeps the difference picture and the zoom where they are, and shows the picture it had until the new one is compared.

### Images in the terminal

Image previews in the terminal need a graphics protocol, detected at startup from the environment: Kitty graphics (kitty, Ghostty), iTerm2 inline images (iTerm2, WezTerm, mintty) or Sixel (foot, mlterm, contour, any `TERM` naming `sixel`; Sixel also needs the terminal to report its pixel size, which rules out Windows). Set `GLINTDIFF_IMAGE_PROTOCOL` to `kitty`, `iterm2`, `sixel` or `none` to override the detection. Inside tmux, screen or Zellij no protocol is used. Previews decode at most 16 MiB of image data, 8192 px per side and 24 megapixels, and render Markdown up to 1 MiB.

## Issue links and the review's issue

Give GlintDiff issue tracker patterns the way GitHub's autolink references work (a key prefix plus a URL template, `glintdiff autolink add PROJ- 'https://jira.example.com/browse/PROJ-<num>'`, or copy them from the repository settings with `glintdiff autolink import --github`; both apps also list, add, edit, remove and import them under **Settings → Issue Tracker Patterns**). It then finds the issue a review belongs to from the branch name (`feature/proj-1234-fix-login`), the pull request title and description, and the commit subjects, bodies and trailers (`Fixes #37`, `Refs: PROJ-1234`), keeps where each key was found, and lets you pin or clear the primary issue by hand. GitHub issue and pull request numbers (`#37`, `GH-37`, `owner/repo#37`) link with no configuration. Every reference is a link: clickable in the desktop app, an OSC 8 hyperlink in the terminal (with `Enter` to open and `y` to copy where the terminal has none), a URL in the CLI output and the exports. A key with no pattern and no known address stays plain text; nothing is ever guessed, and nothing but an import of patterns from GitHub (`autolink import --github`, or the import action in Settings) and `sync` talks to a provider.

## Comments and handoff to coding agents

Anchor `blocker`, `change`, `question`, `nit` and plain `comment` comments directly to lines or hunks. Export structured Markdown/AI prompts (`glintdiff export`) or connect coding agents over stdio MCP (`glintdiff mcp`): agents can read notes, post replies, and mark items `Addressed` — **only humans can mark them `Resolved`**.

The comment composer shows every label on one row under its title: the five system labels, then the custom ones in the order of the settings. A new comment starts on Comment, the label of a plain remark. The selected one is marked by more than its colour. In the desktop app each label has an icon of its own shape (an octagon for Blocker, a pencil for Change, a speech bubble for Question, a dotted circle for Nit, a round speech bubble with three dots for Comment, and the icon a custom label is given) and the selected one is filled and outlined; in the terminal the selected word is bold among dim ones. `Tab` cycles them in that order from the comment field, and in the desktop app a click selects a label. Typing a label's prefix at the start of the comment selects it too: `nit:` and the space after it pick Nit and leave the field empty, and `change (blocking): ` picks Change and makes the comment block. Only that counts: a word that is not a label (`note: `) and a prefix after other text stay text, and so does a prefix left over when you delete what followed it (`nit: ` from `nit: typo`), until you type the space after its colon again. A paste into the empty field that starts with a prefix does the same and keeps the text after it (in the terminal a paste arrives as typed keys, so the same rule applies). A comment that blocks says so in words: `Blocking` beside the row in the composer, and on its card, in the `Comments` tab and on an assistant's draft. A comment card and a draft name their label the same way, after its icon in the desktop app and after a `●` in the terminal (`Question (open)`, `Blocker · blocking (open)`). This is how the apps show a label only: it is stored, exported and served over MCP as `question`.

### Comment labels

A tag is a label written in front of the comment, the way [Conventional Comments](https://conventionalcomments.org) does it: `question: why saturate here?`, `nit: trailing space`.

- **The five system labels.** `blocker`, `change`, `question`, `nit` and `comment` are always there, first and in that order, with their icons and their colours from the theme. They cannot be removed, renamed or redefined. `blocker` is the only one that blocks. `comment` is a plain remark: it is what a new comment starts on, and outside the apps it is written without a prefix (`comment (blocking): ` where it blocks).
- **Custom labels.** `[comments] labels` in `config.toml` adds labels after the five ([Configuration](configuration.md#comment-labels)), each with an icon in the desktop app and a colour from the theme.
- **Blocking.** A decoration in parentheses changes whether one comment blocks: `change (blocking): …` blocks, `blocker (non-blocking): …` does not. Only `blocking` and `non-blocking` are understood; a text with any other decoration (`change (security): …`) is a comment with no label taken from it, kept as written.
- **What a label is.** A lowercase word, `[a-z][a-z0-9-]*`, at most 24 characters, then a colon and a space. Anything else before a colon is text: `Note: …`, `https://…`, `fn main():` and a lone `nit:` at the end are never read as a label.
- **What is stored.** The label (without the colon) and whether the comment blocks are stored with the comment, apart from its text, so a later change to the configured labels does not change what a stored comment meant. A label that is not configured (typed in, given by an agent, or removed from the configuration since) is kept as written, shown with the colour the theme gives other labels.
- **Outside the apps.** Exports print the label in front of the comment (`blocker: Avoid unwrap here`), and JSON exports and the MCP tools have `label` and `blocking` fields. A comment's prefix says `(blocking)` or `(non-blocking)` only where it differs from what its label does by default. Exports list the comments of the five system labels first, in their order, then the other labels by name. The review tools take a `label` (and an optional `blocking`) for a draft comment and list the configured labels in their description; the older `tag` with the first four system names still works, and `label` wins when both are given.

![GlintDiff desktop app with the review comments listed in the side panel](../assets/screenshots/gui-comments-dark.png)

In the diff of both apps a comment sits where it is anchored: one on the file above the hunks, one on a line or a range under its first line, and one on a hunk as a whole under that hunk's header. A comment on a hunk names the hunk by its changed lines, so it stays with the hunk when the lines around it move up or down. It is in the diff while one of the diff's hunks has exactly those changed lines. When none has (a line of the hunk was edited since; hiding whitespace changes, an edit close by or `Full File` makes other hunks of the same changes), the comment is not in the diff; it stays in the `Comments` tab and in the exports. Writing a comment on a hunk's header (`c` in the terminal, `Note` in the desktop app) stores it on the hunk's first line.

A file that shows no lines (a binary file such as an image or a font, a file over the 2 MiB cap before it is loaded whole, a submodule pointer) takes comments on the file as a whole, and both apps list every comment it has under its notice, whatever the comment is anchored to. An image in Preview mode shows the picture only: when the file has comments the preview says how many (`2 comments on this file, 1 resolved`), and `M` leads to them, as does a press on that note in the desktop app. The Source view and a rendered Markdown preview show a file without its comments.

In the terminal, `c` on a row that is not a line anchors the comment to the line that row belongs to: the commented line for a comment, the hunk's first line for a hunk header, the nearest line for the row that expands hidden lines, and the file as a whole where there is no such line. In a rendered Markdown preview it is the line at the top of the preview, from whichever pane has the keyboard. The first line of a hunk is a line the hunk shows: in a deleted file that is a line of the old side, in both apps. While the file you selected is still loading and the pane shows the one before, `c` does nothing and the status line says so.

The `Comments` tab of the side panel lists every comment of the review, each under the place it is anchored to: the file (shortened from the left in a narrow panel) and the line or range, `(old)` for the old side, `hunk`, `file comment` or `branch comment`. A comment whose file is not among the review's changes any more is marked `not in this diff`. `Enter` on a comment (a click on its card in the desktop app) goes to it through the same jump as the `AST Symbols` tab, so `Ctrl-o` returns: the diff of its file opens, the cursor goes to its line (the first line of a range, the first changed line of a hunk) and the comment comes into view under it; a comment on the file as a whole is at the top of the diff. Nothing is guessed: a line the file does not have any more, a hunk whose lines changed since, or a file outside the changes is said in the status line, and the cursor stays where it was. The comment's Resolve / Reopen button, its links and a selection of its text keep their own meaning. A thread of the pull request in the `PR & Jira` tab and a line the assistant cited go to their line in the same way, and say so when the local diff does not have it.

### Editing a comment and when it was written

A comment's text and label can be changed after it is saved. `U` opens it in the composer it was written in, on its label and its text: the comment under the cursor of the `Comments` tab while the side panel has the keyboard, in both apps, and in the terminal also the card the diff cursor is on. The desktop app has an **Edit** button on each card as well. `Tab` picks another label, `Ctrl-B` (or a press on `Blocking` in the desktop app) makes the comment block or stop blocking, `Enter` saves and `Esc` leaves the comment as it was. The stored text is never read as a label: a `nit: ` it starts with stays text when you go on typing. What you type at the start from then on follows the rules of a new comment. An edit changes the text, the label and whether the comment blocks; what the comment is anchored to, its state and its replies stay as they were. Comments are edited by the reviewer only: an accepted assistant draft is a comment like any other and can be edited, and agents cannot edit comments.

A comment published to GitHub with its review cannot be edited here: its card says `published to GitHub` where the **Edit** button would be, and `U` on it says why in the status line. Edit it on GitHub instead. In the desktop app `published to GitHub` opens it there (the comment itself once a sync has read it, else the review it went out in); in `glintdiff`, `y` copies that link.

Once a sync has read the thread GitHub keeps the published copy in, the comment is that thread's card: `c` (or its `Reply` button in the desktop app) replies in it on GitHub, and resolving or reopening the comment here offers the same for the thread on GitHub, behind the confirmation every write to GitHub has. Before that sync, `c` says to sync first, and so does resolving it, which then changes it here only; resolve it again after the sync to resolve it on GitHub too. A thread resolved on GitHub does not resolve the comment here.

Every card says when the comment was written, and each reply when it was: `just now`, `5m ago` and `2h ago` within a day, then the date (`Dec 3`, with the year when it is not this year), in local time. An edited comment adds when it was last edited (`Dec 3 · edited 5m ago`); a reply or a change of state is not an edit. The desktop app shows the full date and time on hover. The times are read again each time the app draws, so they move on as you work, and they sit on lines a card always has, so nothing in the pane moves when they change. The Markdown export writes the time each comment and reply was written and, for an edited comment, the time of the edit (`Written 2026-12-03 14:05 · edited 2026-12-04 09:12`), and the JSON export has `created_at` and `edited_at` in ISO 8601 (`edited_at` is `null` for a comment never edited). The AI-prompt export has no times.

### Folding comment cards

A card in the diff can be folded to its heading, so comments you are done with take one line instead of several. The cards of `Resolved` and `Addressed` comments start folded; `Open` ones start open. Any card can be folded or opened by hand, whatever its state: `z` on it (in the terminal on any row of the card, in the desktop app on the line the comments are under, which folds or opens all of that line's comments), or the chevron in front of its label in the desktop app. In the `Comments` tab `z` folds or opens the card of the comment under the cursor. The choice is stored with the comment in the review and holds until the comment's state changes, which puts the card back to what the new state has: a comment that you opened and that an agent then marks `Addressed` folds again.

A folded card keeps its label, its state and when it was written, and adds how many replies it has, `new reply` when a reply you did not write came after the comment's state last changed (an agent answering a comment you resolved, a reply on GitHub), and the first line of its text. The `Comments` tab always shows whole cards. Folding or opening a card, or a card that folds because its state changed, never moves the line you are reading. In the terminal that is the cursor's line: it stays at its height in the pane, and the rows between it and the card move. A cursor on a row of a card that folds rests on its heading, and the rows above the card stay where they are. In the desktop app it is the line at the top of the pane, and the rows below the card move.

Every card has an outline in one colour for all labels, the theme's `comment_border` ([Configuration](configuration.md#comment-card-colours-in-themes)), so it stands apart from the code around it in light and dark themes alike; in the terminal a card is a box with its heading in the top edge.

### Review threads from GitHub

The review threads of a pull request (see [What is read from GitHub](pull-requests.md#what-is-read-from-github)) are shown where your own comments are, in both apps:

- **In the diff.** A thread is a card under the line it is on, after your own cards there, with an outline of its own colour, a `GitHub` chip, its author, `Resolved` and `Outdated` chips, its comments and replies with their times, and a link to it on the pull request's page (`Open on GitHub` in the desktop app; in the terminal the `GitHub` word in its heading is the link, where the terminal shows links). A thread on a file as a whole goes at the top of the file's diff. A thread is put on a line only when the last lines of the diff GitHub showed with it (up to four) read the same here: a thread whose line now reads otherwise, an outdated one whose line is gone, or one on a line the diff does not have, goes at the top of the file's diff instead and says why (`Outdated: the line it was written on has changed since, so it is not shown in the diff.`). Its place is never guessed.
- **Folding.** Resolved and outdated threads start folded to their heading and a line that says how many comments they hold and how the first begins. `z` and the chevron fold and open them as they do your own cards; that choice lasts until the app shows another review and is not stored.
- **In the `Comments` tab.** The threads are listed after your own comments, by file and line, each under the line that says where it is (`src/lib.rs:12`, `src/lib.rs:17 (outdated)`, `src/lib.rs · file comment`). `H`, or the filter row above the list, lists all comments, only yours (`Mine`) or only GitHub's; the row says how many there are (`3 + 5 GitHub`). The row is there only while the review has threads from GitHub, and another review starts with all comments listed. `Enter` on a thread goes to it as it does for a comment.
- **Your published comments are shown once.** A comment you published with [Publish](pull-requests.md#publishing-a-review) comes back from GitHub as a thread. When the thread's first comment came in the review you published, on the same file, line and side, and says what your comment says, your card stands for it: the thread is not shown again, and replies to it on GitHub are shown as a thread of replies. A comment edited on GitHub since says something else and is shown twice.
- **Reply, resolve, reopen.** You can reply to a thread, resolve it or reopen it on GitHub from either app: `c`, `R` and `o` on a thread in the `Comments` tab (in `glintdiff` also on the thread card the diff cursor is on), or the `Reply` and `Resolve` / `Reopen` buttons of a card in the desktop app. Each is a write to the pull request, so each opens a confirmation that says what it does (`Resolve the thread on src/lib.rs:12 on GitHub? It is resolved for everyone on the pull request.`), with the reply shown in full; nothing is sent until you confirm it (`Enter` or `y`; `Esc` or `n` sends nothing, and from a reply's confirmation goes back to its text). Once GitHub has taken it the pull request is read again, so the card shows the reply or its new state. One action is on its way at a time. A reply GitHub did not take is kept, and so is one you put aside with `Esc`: the next reply to that thread starts with it, until the app shows another review. What GitHub does not allow is refused before anything is sent, with the reason: resolving a thread GitHub does not let you resolve, or one that was read without a GitHub login (resolving needs the thread's GraphQL id; sync with `gh` or `GITHUB_TOKEN` first). Resolving and reopening are not sent through the GitHub MCP server; a reply is. Editing a thread's comments is still done on the pull request's page, and `U` on a thread says so. The review assistant and MCP clients cannot do any of this.

## Crash reports

When the terminal UI (`glintdiff`) or the desktop app (`glintdiff-gui`) panics, it still prints Rust's usual message on stderr, and also saves a crash report on this computer (where: [Configuration](configuration.md#crash-reports)). Nothing is sent by itself.

- **What a report holds:** the app and its version, the commit it was built from when the build knows it, the operating system and architecture, the time, the thread, where the panic happened, its message, and a backtrace (taken whether `RUST_BACKTRACE` is set or not). Never file contents, diffs, comments, commit messages, settings or tokens.
- **Redaction:** before a report is saved, the home folder becomes `~`, the paths of repositories opened in that run (and of the recent repositories) `<repo>`, the working directory `<cwd>`, your user name `<user>`, and the value of any environment variable of six characters or more, line by line, `<env:NAME>`. The text the standard library quotes in a message (the string a bad slice was taken from, the bytes of a failed UTF-8 conversion) is left out. The rest of the message is what the code that panicked wrote: a value it put there is redacted when it is one of those, and otherwise kept. Read a report before you share it.
- **The next start:** both apps offer the report under the title bar or the header, on the start page or over the review. The desktop app shows a notice with **View Report** (the text, which can be selected), **Copy Report**, **Report on GitHub…** and **Dismiss**; `Esc` closes the report. The terminal UI shows a banner line; `!` opens the report, where `y` copies it (OSC 52), `o` reports it on GitHub and `d` dismisses the notice. Any of these marks the report as seen, so it is not offered again; the notice stays until you dismiss it.
- **Report on GitHub** opens a new issue in your browser with the report filled in, cut to fit the address. The address carries the report to github.com when the page opens; the issue is posted only when you submit it.
- **Terminal:** when the terminal UI's own thread panics, the terminal is given back (raw mode off, alternate screen left, cursor shown) before the message is printed, so the shell is usable. A panic on another thread is recorded and the session goes on.
- **What is not recorded:** the subcommands (`summary`, `export`, `mcp` and the others) and `glintdiff-gui --mcp` keep no reports; their panics are said on stderr. A run writes at most two reports, and one that ends normally deletes its own, because a panic it survived was caught (a guarded highlighter, a task of an async runtime). Crashes that are not Rust panics (a segmentation fault, an abort, a Windows exception, a GPU driver fault) end the app without a report.

## Read-only on Git, safe with worktrees

Never mutates working-tree files, stages/unstages, or creates commits; the one thing it writes to Git is a fetched pull request, under `refs/glintdiff/`. State lives in `git_common_dir` (`.git/glintdiff.db`) in SQLite `WAL` mode so linked worktrees, `glintdiff`, `glintdiff-gui`, and `glintdiff mcp` run concurrently.
