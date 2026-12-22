# Pull requests

`glintdiff --pr 123` (or a pull request URL, in either app, or `#` inside them) looks the pull request up, fetches its head into `refs/glintdiff/` and reviews it against its base branch, straight from Git. Your working tree, index, `HEAD` and branches are not touched, so it works on a dirty tree and for pull requests from forks. Title, description, checks and review threads show as for a checked-out pull request branch, and publishing a review goes to that pull request.

- [Reviewing a pull request](#reviewing-a-pull-request)
- [The description in the `PR & Jira` tab](#the-description-in-the-pr--jira-tab)
- [What the Review Queue asks GitHub for](#what-the-review-queue-asks-github-for)

| Terminal: unified diff with the `PR & Jira` tab | Desktop: the same content, light theme |
| --- | --- |
| ![GlintDiff terminal UI with a unified diff and the pull request in the side panel](../assets/screenshots/tui-pr.png) | ![GlintDiff desktop app in the light theme with the pull request, its description, checks and threads in the side panel](../assets/screenshots/gui-pr-light.png) |

## Reviewing a pull request

`--pr` (or `#` in either app) starts a review from a pull request instead of from what is checked out:

```bash
glintdiff --pr 123
glintdiff-gui --pr https://github.com/owner/repo/pull/123
```

- **What it reviews.** `merge-base(base, head) -> head`, where `head` is the pull request's head commit and `base` is the commit of its base branch. `--base <REF>` chooses another base. Every file, in the diff and in the full-file and preview views, is read from the pull request's head commit.
- **What it touches.** Nothing you work with. The pull request is fetched from the matching Git remote as `refs/pull/<N>/head`, so pull requests from forks work, into `refs/glintdiff/pr/<remote>/<N>/`. The working tree, the index, `HEAD`, `FETCH_HEAD`, tags, remote-tracking branches and your own branches stay as they are. A pull request that has not been opened for 30 days has its refs removed the next time one is opened; its review state is kept.
- **Which repository.** A number is a pull request of the repository's `origin` (or its first remote). `owner/repo#123` and a URL must name a repository one of the remotes points to; anything else is refused with both repositories named. GitHub Enterprise hosts work. In `glintdiff-gui`, `#` / **Open Pull Request…** also works from Home or across known repositories: a URL or `owner/repo#123` is matched against the open repository and then recent repositories (most recent first) and opens in the matching clone; if none matches, the switcher names the repository needed and offers **Choose its folder…** (cloning is out of scope). A bare number without an open repository lets you choose one of the recent repositories.
- **Credentials.** The lookup uses the GitHub provider you have configured (`gh` login, `GITHUB_TOKEN`, or the GitHub MCP server). The fetch runs your own `git`, so the credentials, proxies and SSH setup of `git fetch` apply. It never asks for a password: if Git cannot sign in on its own, the fetch fails and says so. It needs Git 2.29 or newer, stops after two minutes, and can be stopped with `Esc` in the apps.
- **Staying current.** Opening a pull request fetches it again, following force-pushes. A sync (`S`) refreshes its title, checks and threads and tells you when it has new commits; inside a pull request review `#` then `Enter` fetches them.
- **Differences from a branch review.** The diff mode is the pull request; the mode switcher (`m` in `glintdiff`, the list of scopes in `glintdiff-gui`) shows [a part of it](#since-your-last-review), and in `glintdiff` it also leads back to the checked-out branch. `e` does not open an editor, because the file on disk is not the reviewed one. A merged or closed pull request can still be reviewed, and says that it is.

The switch itself is described with the others in [Command line](cli.md#switches).

In the terminal app a pull request can also be opened from the [Review Queue](features.md#the-review-queue-terminal-app) (`Q`, or `glintdiff queue`): one of the repository on screen opens as `#` opens it, one of another repository is fetched in its clone and the app switches to that repository. In the desktop app a pull request opens as an item of the [strip](features.md#the-window-of-the-desktop-app) and leaves what you had open in it.

### Since your last review

The mode switcher of `glintdiff` (`m`), the scopes of `glintdiff-gui` and `--mode since-last-review` show only what changed in a pull request since you last reviewed it. The comparison is between two commits: the head you last reviewed and the head there is now.

- **What counts as reviewed.** A head you published a review from in GlintDiff, or one at which you marked every file reviewed. When you never finished one, the comparison starts at the first head you marked a file at, so nothing you skipped is left out. A review you wrote on the website is not known here. Publishing a review of the current head leaves nothing new until the next push.
- **Which files.** The files that differ between the two heads and that the pull request changes now or changed then. After a rebase, files that only its base brought along are left out; a file the pull request does change is shown with whatever the base changed in it too.
- **After a force push.** The old head is compared as long as its commit is still in your repository. Git removes a commit nothing refers to after some time; the app then says that it is gone and shows all changes.
- **Marks.** A mark made here counts for the whole file, in every scope. Marking hunk by hunk completes a file only when the rest of it was reviewed before.
- **Comments.** A comment goes on a line of the current version. Deleted lines are those of the version you last reviewed, which is no place in the pull request: comment on those in all changes, where existing comments on deleted lines are shown as well.

One commit of a pull request can be shown too (`--mode commit --commit <REV>`, or the scopes of `glintdiff-gui`). It takes no marks, because one commit is not a file's whole change, and comments on lines only when it is the newest one.

## What is read from GitHub

Opening a pull request and a sync (`S`) read its discussion, along with its title, description and checks. It is kept with the review, so it is there offline until the next sync.

- **Review threads**, each with its file, its line and side, whether it is resolved, whether it is outdated (newer commits changed the lines it is on) and the line it was written on, and its comments with author, time and link.
- **Review summaries**: what a reviewer wrote with an **Approve**, **Request changes** or **Comment** review. A review that only carried inline comments has no summary.
- **Conversation comments**: the comments on the pull request itself, outside any review.

Reading stops at 1000 review threads, 500 comments per thread, 500 reviews and 500 conversation comments, and over the REST API at 5000 review comments in all. When a pull request has more, `glintdiff sync` and `glintdiff summary` say what was left out (`Showing only the first 1000 review threads; the rest are on the pull request's page.`), and so do the review assistant's tools. A part that could not be read this time (`Could not read the review summaries from GitHub …`) is said the same way, and what an earlier sync read of it is kept.

With a GitHub login (`gh`, `GITHUB_TOKEN`) the discussion is read through GitHub's GraphQL API; the pull request itself, its checks, publishing a review and importing issue patterns use the REST API. Without a login, or when GraphQL fails, the discussion is read over REST as well: it does not say whether a thread is resolved, and a comment whose line is gone counts as outdated. The GitHub MCP server returns the threads in one page and no summaries or conversation comments; when it has more threads than it returns, the review says so.

An outdated thread keeps the line it was written on, never the line that is there now.

Both apps show what was read. The review threads are cards in the diff and entries of the `Comments` tab, next to your own comments ([Review threads from GitHub](features.md#review-threads-from-github)). The `PR & Jira` tab (**Overview** in the desktop app) lists the threads with their place and first comment, then the review summaries and conversation comments in the order they were written, each with its author, what it did (`approved`, `requested changes`, `reviewed`, `commented`), its time and a link to it. What reading left out, or a part that could not be read, is said above the threads in the same words as `glintdiff sync`.

## When GitHub refuses or cannot answer

When GitHub refuses a request or cannot be reached, the app says what kind of failure it was and what to do, rather than reporting every one as a missing login or a broken answer.

- **A rate limit** says when requests are accepted again, in your local time, when GitHub names a usable time: `GitHub's request limit is used up until 14:32. Try again then.` A time on another day names the day, and without a usable time it says `GitHub's request limit is used up. Try again in a few minutes.` The time comes from `Retry-After` (seconds or a date), or from `X-RateLimit-Reset` once `X-RateLimit-Remaining` is `0`; a blocked secondary rate limit waits 60 seconds. Every `429` is a rate limit, as is a `403` that carries one of those headers or a secondary-limit message, and a GraphQL answer with a `RATE_LIMITED` error. Nothing is retried in the background: try again after the time it names.
- **A refused login** is a `401`, or a `403` while no login was found: the message says to run `gh auth login` or set `GITHUB_TOKEN`. A `403` with a login that is not allowed to do what was asked says so instead, and names the token's lack of access.
- **A missing resource** is a `404`: a pull request that does not exist is still reported as not found, not as a failure.
- **A host that cannot answer** is a `5xx` status, a body that is not GitHub's JSON (an HTML page from a proxy, for example), or no connection at all: the message says GitHub could not be reached and to try again later, instead of calling the HTML an invalid answer. A write whose answer never arrives (a timeout, or an answer that could not be read) says that it is not known whether GitHub took it, and to look at the pull request before sending again.

## Publishing a review

`P` opens the publish dialog for the pull request of the review, in the desktop app the **Finish review** form beside the diff; nothing is sent until you confirm it, in the desktop app with the form's button. The open comments go with the review: a comment on a line or a range as an inline comment, one on a file or the branch in the review's summary. Each body starts with its label ([Comment labels](features.md#comment-labels)): `blocker: Avoid unwrap here`, and `change (blocking): …` or `blocker (non-blocking): …` where the comment differs from what its label does by default. A plain `comment` is sent as its text alone.

Once the review is published, every comment it carried is marked as published and can no longer be edited in GlintDiff ([Editing a comment](features.md#editing-a-comment-and-when-it-was-written)): what was sent would otherwise no longer be what the review says. A later review does not send it again, so publishing twice does not repeat a comment on GitHub. A comment edited while its review was on its way is not marked, and the next review sends it as it now reads. The dialog says what it sends (`Sends 2 inline comments and 1 note in the summary.`) and how many open comments it leaves out because they are on GitHub already. When nothing is left to send, it says so, and a review with only its verdict and summary can still be published.

**Finish review** lists each comment that goes with the review and says what is left: files you have not reviewed and suggestions of the assistant you have not looked at. When the comments have changed since it listed them, by another worktree or an agent for example, it shows the new list and sends nothing until you press the button again. A review with nothing in it, no comment, no summary and no approval, is not sent. The form can be put away and keeps what you wrote.

The dialog opens on **Request changes** when a comment it sends blocks, and says how many do (`1 blocking comment`, `3 blocking comments`); otherwise it opens on **Comment**. Resolved and addressed comments are not sent, nor are comments published before, so they do not count. `Tab` (in the desktop app a click on the verdict, or `↓` / `↑` on it) still picks any verdict. While **Approve** is picked over a blocking comment, the dialog warns: `Approving with 1 blocking comment open.` It does not stop you.

## Replying to, resolving and reopening threads

A review thread from GitHub can be replied to, resolved or reopened from either app ([Review threads from GitHub](features.md#review-threads-from-github)). Each goes to the pull request only after a confirmation that says what it does, and is sent as you, with the login the sync uses. A reply goes through the REST API when the thread was read without a login and through GraphQL otherwise; resolving and reopening use GraphQL's `resolveReviewThread` and `unresolveReviewThread` only, so they need a GitHub login (`gh` or `GITHUB_TOKEN`): they are refused for a thread read over REST without one, and they are not sent through the GitHub MCP server. The thread is checked against what the last sync read before anything is sent, so a thread resolved since it was shown is not resolved again. After GitHub has taken it, the pull request is read again.

## The description in the `PR & Jira` tab

The `PR & Jira` tab (**Overview** in the desktop app) shows the description of the review's pull request as the Markdown it is written in: headings, lists, task lists (read-only), tables, quotes, alerts such as `> [!NOTE]` as callouts, rules and highlighted code blocks, in both apps and by the same rules as a previewed file ([what Markdown is rendered](features.md#what-markdown-is-rendered)), for a checked-out pull request branch and for one opened with `--pr`. Issue and pull request references in it are links like everywhere else, next to its own Markdown links and written-out URLs. The description is text from the host and is treated as such: HTML is never interpreted (template comments are hidden, `<details>` and `<summary>` leave their text, a `<kbd>` key is shown as inline code, other tags are dropped), an image is never fetched and shows as `[image: alt text]` linking to its address, and only `http(s)` links stay links, so a relative path, `file:` or `javascript:` link is plain text and nothing in a description can name a file on your machine. A description over 256 KiB is shown as plain text with a note. A table too wide for the panel wraps its cells, and long code lines wrap.

## What the Review Queue asks GitHub for

The Review Queue ([Review Queue settings](configuration.md#review-queue)) lists open pull requests across repositories. It only reads from GitHub; it never writes there. In the desktop app it is a section of Home ([Features](features.md#home-recent-repositories-and-file-menu-desktop-app)): opening Home asks GitHub only while the queue is on and its list is stale, a row opens through **Open Pull Request…** in the clone that has its repository as a remote, and the switcher offers the rows of the first view as suggestions. Nothing is fetched for a row until it is opened, and nothing is cloned.

- **Which hosts.** `github.com` (unless `[github] host` names another host and `gh auth status` answers cleanly without listing `github.com`), the `[github] host` you configured, and every host `gh auth status` lists a login for, each once and in that order. Without `gh`, or when `gh auth status` does not answer within five seconds (it asks every host it knows, and one behind a VPN that is down can keep it waiting), that is `github.com` and the configured host. A host that is not GitHub's (by its name, the configured host, or `gh`) is refused before a login is looked up for it, so a GitHub login is never sent anywhere else.
- **Which login.** Each host gets its own login and no other host's. The configured host (`github.com` when `[github] host` is not set) gets the login every GitHub request uses: `token_env`, then `gh auth token` for that host, then `GITHUB_TOKEN` / `GH_TOKEN`. Every other host gets only the login `gh` has stored for it, read with `gh auth token --hostname` while `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN` and `GITHUB_ENTERPRISE_TOKEN` are taken out of its environment (`gh` would answer with those for any host), so a GitHub Enterprise token is never sent to `github.com`, nor a `github.com` token to an Enterprise host; a host `gh` has no login for has none. The queue is for the account that login belongs to, which GitHub names in answer to `viewer { login }`; with several `gh` accounts on a host, that is the active one. Without a login the configured host says to run `gh auth login` or set `GITHUB_TOKEN`, and another host to run `gh auth login --hostname` with its name; while `[github] backend = "mcp"` the queue says once that it needs the gh CLI / REST connection and asks no host: the GitHub MCP server is not used for the queue. `gh` is only run to find the logins and the hosts; the requests go through GlintDiff's own HTTP client to GitHub's GraphQL API.
- **Listing.** One GraphQL `search` per request for a list, 25 pull requests a page, up to a cap, and the listing says when there were more. The pull requests that involve you are two searches, `is:pr is:open archived:false review-requested:@me` and `is:pr is:open archived:false reviewed-by:@me -author:@me`; a view with a search of its own adds its `repo:`, `org:`, `author:`, `assignee:`, `label:`, `base:`, `draft:` and review qualifiers to `is:pr is:open archived:false`, each value in quotes when it has a space or a quote, so a value cannot add a qualifier of its own. Each pull request comes with its title, author, draft state, dates, base branch, head commit, size, labels, assignees, review decision, requested reviewers and teams (a team GitHub does not show the login is left out), and your own latest review with its commit.
- **Threads and CI.** Asked afterwards, ten pull requests a request: the unresolved review threads (unknown when a pull request has more than 100) and the state of the head commit's checks (passing, failing, pending or none). A fact GitHub refuses to give the login, such as the checks for a token without access to them, stays unknown instead of reading as "none".
- **Request limits.** Every request also asks how much of the hour's GraphQL budget is left. A spent budget stops the queue before its next request, until the time GitHub named for it. A rate limit is reported as described in [When GitHub refuses or cannot answer](#when-github-refuses-or-cannot-answer), with the time the refusal itself names, or none.
