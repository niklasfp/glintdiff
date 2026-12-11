# Review assistant

Ask about a hunk, have a file reviewed, or check a branch against its Jira spec from the `AI` tab of the side panel (`A`), the desktop app, or `glintdiff ask` / `glintdiff review`. Answers stream in the background, cite `path:line` you can jump to, and suggested comments stay drafts until you accept them. Runs on your installed Claude Code (`claude -p`), any ACP agent (agy, Grok, Gemini CLI, opencode, GitHub Copilot CLI, Claude Code through `claude-agent-acp`, Codex through `codex-acp`), the Anthropic API, or any OpenAI-compatible server.

- [Setting it up](#setting-it-up)
- [What the assistant can and cannot do](#what-the-assistant-can-and-cannot-do)
- [Where the agent runs](#where-the-agent-runs)
- [What was checked for each agent](#what-was-checked-for-each-agent)
- [GitHub Copilot CLI](#github-copilot-cli)
- [Codex](#codex)

> **The agent never runs in the repository under review.** Started there, Claude Code, the default, runs every hook in the repository's `.claude/settings.json` and `.claude/settings.local.json`; opencode loads its plugins as code and starts its MCP servers; Grok runs the hooks and MCP servers of a folder you trusted in Grok; agy gives its model the repository's instruction files and skills; and GitHub Copilot CLI runs the repository's hook files. A branch you review chooses those files, so commands it chose could run as you with nothing on screen showing it. The Anthropic and OpenAI-compatible backends start no program at all. [Where the agent runs](#where-the-agent-runs) says how GlintDiff prevents this and where that ends.

## Setting it up

The assistant is off until you pick a backend under **Settings → Assistant** (`,` in the TUI, `⌘,` in the desktop app) or in `config.toml`. Both apps show the same settings and share one conversation per branch.

```toml
[assistant]
backend = "claude_code"      # "off" | "claude_code" | "acp" | "anthropic" | "openai"
persist_history = true       # keep the conversation in .git/glintdiff.db
allow_code_mode = false      # offer Code Mode in Repo View (opencode only); see "Code Mode"

# Claude Code, headless: uses your existing Claude Code sign-in.
[assistant.claude_code]
command = "claude"
# model = "opus"

# Any agent that speaks the Agent Client Protocol over stdio, with its own sign-in.
# Settings offers presets: "agy acp", "opencode acp", "gemini --acp", "claude-agent-acp"
# (install with `npm install -g @agentclientprotocol/claude-agent-acp`),
# "grok --permission-mode default agent stdio" and, on macOS and Linux,
# "copilot --acp --stdio --available-tools=glintdiff" (see "GitHub Copilot CLI" below) and
# "codex-acp" (see "Codex" below).
# Any other agent works as a custom command, for example pi through an ACP adapter that
# passes MCP servers on.
[assistant.acp]
command = "opencode acp"
# model = "claude-sonnet-5-5"       # picked when the agent offers a model choice

# Anthropic Messages API.
[assistant.anthropic]
model = "claude-opus-5-5"
api_key_env = "ANTHROPIC_API_KEY"   # env var name or "keychain:<service>", never the key itself
effort = "high"
# base_url = "https://my-gateway.example.com"

# Any OpenAI-compatible server: OpenAI, Azure OpenAI, OpenRouter, LiteLLM, Ollama, vLLM, LM Studio.
[assistant.openai]
api = "chat_completions"            # or "responses"
model = "llama3.3"
base_url = "http://localhost:11434/v1"
# api_key_env = "OPENAI_API_KEY"
```

## What the assistant can and cannot do

- It reads the review through a fixed set of tools: the changed-file summary, diffs and single hunks, bounded line ranges of tracked files, symbol outlines, review comments, and cached PR/Jira context. Diffs are fetched on demand, not pasted into the prompt, and ignored files such as `.env` are never readable.
- GlintDiff's tools cannot edit files, run commands, resolve comments, or publish to GitHub. What the agent program can do besides depends on the agent:
  - **Claude Code** is started with its built-in tools switched off and only GlintDiff's tools attached.
  - **An ACP agent keeps its own tools.** GlintDiff offers it no file or terminal access, switches the session to the agent's read-only `plan` mode when it has one, and refuses every permission request that is not for one of GlintDiff's review tools; a refusal shows up as a note in the conversation. This holds an agent that asks. Pick agents that ask before edits and commands: agy, Gemini CLI, Claude Code's adapter, and Grok with `--permission-mode default` do.
  - **An edit or command that completes without asking** stops the answer and the agent, with everything the agent started. A call counts as one when the agent called it an edit or a command at any point, also when a later report calls it something else. So does any call that completes after GlintDiff refused it. (Codex's adapter reports a call of one of GlintDiff's review tools as a command too; such a call is the one exception, [below](#codex).) GlintDiff cannot undo that first action, and it learns of it only from the agent's own report that the call was an edit or a command.
  - **opencode 2.0.30 or later is required.** GlintDiff reads the version opencode reports when it starts and refuses an older opencode, or one that does not report a version it can read, before a session starts and the question is sent, with a message that says to update opencode. 2.0.30 is the first version with every switch below; older ones read Claude Code's instructions and skills from your home directory, and nothing turns that off.
  - **opencode does not ask**, and its own agents (`build`, `plan` and the rest) follow your opencode permission rules, which GlintDiff cannot override for them: opencode merges your global configuration with GlintDiff's and lets the last matching rule win, so a rule of yours that allows the shell for `build` would outlast a deny of GlintDiff's. GlintDiff therefore defines an agent of its own for the session in an inline config (`OPENCODE_CONFIG_CONTENT`), under a name made new for every question so that no other configuration can have rules for it. It denies every tool first, sub-agents by name, and allows GlintDiff's review tools and nothing else: opencode's shell, edits, web access and your own MCP servers are not available in a review. GlintDiff's review tools reach opencode under a server name made new for every question too, because opencode names an MCP tool after its server and keeps one tool per name: a server of yours called `glintdiff_get`, with a tool `file_diff`, would otherwise take the name of the review tool `get_file_diff`. GlintDiff selects its agent for the session and does not send the question when opencode does not take it. The agent's rules contain none that asks, so GlintDiff refuses every permission request opencode sends. Any call other than a review tool that completes, or that fails for another reason than that opencode has no such tool for GlintDiff's agent, a call that completes after it was refused, or a switch to another agent during the answer, stops the answer and opencode. A refused call that fails does not. Sharing is switched off for the session, and the variables that would add configuration after GlintDiff's or change where opencode reads it from (`OPENCODE_PERMISSION`, `OPENCODE_CONFIG`, `OPENCODE_CONFIG_DIR`, `OPENCODE_AUTO_SHARE`, `OPENCODE_CONFIG_PROJECT_DISABLE`, `OPENCODE_FLAGS`, `OPENCODE_TEST_HOME`, `OPENCODE_CLI_CONFIG_CONTENT`) are removed from its environment; `OPENCODE_DISABLE_CLAUDE_CODE=1` keeps it from Claude Code's instructions and skills. Three things are outside this: a managed configuration installed on the machine, which opencode merges after GlintDiff's; plugins you installed for opencode, which it loads and runs as your own code and which can change what it reads (opencode has no switch that leaves them out); and a model provider that is itself an agent program, such as opencode's Claude Code provider, whose own tools and settings GlintDiff does not see.
  - **GitHub Copilot CLI** is held to the review tools in a way of its own, described [below](#github-copilot-cli).
  - **Codex** is started in its read-only mode with its shell and its other tools switched off, described [below](#codex).
  - **Read-only tools an agent runs without asking are outside GlintDiff's control**: such a tool can read any file you can read, by its path, and an agent's web tools can send what the model read somewhere else.
- A question that starts with `/` or `$` is sent with a line of GlintDiff's before it, to every ACP agent. An agent can read such a message as one of its slash commands; opencode runs the shell lines of a command you have set up without reporting a tool call.
- Which permission requests count as one for a review tool, judged by everything the agent has said about the call so far: a request that names GlintDiff's server (`mcp__glintdiff__get_file_diff`, `glintdiff-get_file_diff`, `get_file_diff (glintdiff MCP Server)`), and a request that names only the tool (`get_file_diff`) when the agent announced that same call under the server's name before, which is how GitHub Copilot CLI asks. A tool of the same name on another MCP server you have set up for the agent is refused. So is anything the agent classifies as an edit or a command, whatever it is called, with one exception: Codex's adapter reports every MCP tool call as a command, so for it a call counts as a review tool when both its title and its input name GlintDiff's server and the same review tool ([below](#codex)). GlintDiff goes by what the agent says about a call: where an agent gives the tool's name, the name decides; where it gives only a title, and fills that title with text the model wrote, a tool of the agent's own could be made to read like a review tool.
- It is not started in your repository, and the repository's instruction files are not handed to it. See [Where the agent runs](#where-the-agent-runs) for what that rests on for each agent.
- Each question starts the agent afresh. Claude Code and ACP agents that can resume or load a session continue the previous one; otherwise the agent gets a short recap of the conversation.
- `Esc` / **Stop** cancels the running answer and stops the agent. On macOS and Linux that stops the whole group of processes the agent's command started: a wrapper such as `npx` or `env`, the agent behind it, and what the agent started. A process that detached itself from that group on purpose is not reached. The same is done when GlintDiff itself quits or crashes while an answer is running, on systems that have a shell at `/bin/sh`, which GlintDiff uses for it; without one, the agent ends when it notices that its input has closed. On Windows only the program GlintDiff started is stopped, and an agent that is running when GlintDiff ends keeps running until it notices that its input has closed.
- Comments it suggests are drafts. Accepting one (`Enter` in the `AI` tab, **Add as comment** in the desktop app) turns it into a local review comment; publishing to a PR remains the separate confirmed step.
- API keys are read from the named environment variable or macOS Keychain entry at request time. They are never written to `config.toml` or `.git/glintdiff.db`.

The same tools are served by `glintdiff mcp`, so external coding agents see exactly what the built-in assistant sees.

## Where the agent runs

An agent program acts on the directory it is started in before you have asked it anything: it runs the hooks it finds there, loads plugins, starts MCP servers and reads instruction files. None of that is a tool call, so nothing shows it and GlintDiff cannot refuse it. In a review those files belong to the branch under review, which someone else wrote. This applies to Claude Code and to ACP agents; the Anthropic and OpenAI-compatible backends start no program.

So no agent is started in the repository:

- **A directory of its own.** For each question GlintDiff creates an empty directory under the system's temporary directory (`glintdiff-assistant-…`; on Linux, when others can write to the temporary directory, see [below](#where-the-directory-is-made)), starts the agent there, gives the agent's session that directory, and removes it when the answer ends, also when it fails or is stopped. It is created new every time and never taken over: if something already exists at the path, GlintDiff does not use it. If GlintDiff itself is killed the directory stays behind; it is safe to delete.
- **An empty Git repository.** The directory holds a `.git` that GlintDiff writes by hand, with no hooks and nothing from your Git configuration. An agent that looks for the nearest repository around its directory finds this one, also when the temporary directory lies inside another repository. Claude Code, GitHub Copilot CLI, Grok and Codex stopped there when it was tried. opencode does not, and gets a switch of its own (below). Gemini CLI and Claude Code's adapter were not tried.
- **The same path for a follow-up.** Agents remember where a session began. A follow-up question therefore gets the directory again at the same path, created new and empty. If anything else is at that path by then, the earlier session is not continued: the question starts a new session in a new directory, with a recap of the conversation.
- **An empty `package.json`.** npm does not stop at the empty repository: it takes the nearest directory above with a `package.json` or a `node_modules` as its project and reads that project's `.npmrc`, so an agent started through `npx` could be fetched from a registry a file above chose. With the empty file there, the agent's own directory is npm's project, and it has no `.npmrc`.
- **Git's way back is removed.** The variables that point `git` at another repository (`GIT_DIR`, `GIT_WORK_TREE` and the like, and configuration given on a `git` command line) are removed for the agent, `PWD` names the new directory and `OLDPWD` is dropped. The rest of your environment is passed on as it is.
- **The repository through the review tools only.** The agent is given one MCP server, GlintDiff's, whose command line names the repository so that the review tools can read it. The agent program therefore sees that path; nothing else tells it or its model where the repository is.
- **Never inside the repository.** If your temporary directory lies inside the repository under review (a `TMPDIR` that an `.envrc` sets to a folder of the project, for instance), GlintDiff refuses to start the agent and says so.
- **Yours alone, on macOS and Linux.** There the directory is created for your user only (mode `0700`), and GlintDiff refuses to start an agent when the temporary directory it is created in belongs to someone else or is one where another user could swap that directory for their own. Directories further up are looked at only to choose where the directory is made ([below](#where-the-directory-is-made)); access control lists are not examined. On Windows GlintDiff verifies none of this: the directory is as private as your temporary directory is.

On top of the directory, two agents get a switch of their own, because the directory alone does not hold them:

- **Claude Code** is told to read no project or local settings at all (`--setting-sources user`), wherever it is started.
- **opencode** is started with `OPENCODE_DISABLE_PROJECT_CONFIG=1`, and without `OPENCODE_CONFIG_PROJECT_DISABLE`, which opencode 2.4.3 reads first. opencode does not stop at the empty repository: it looks for project files in every directory above its own. Without the variable, opencode 2.4.3 loaded the plugin and started the MCP server of a repository that lay around the temporary directory. For opencode the protection rests on this variable.

What this changes for you:

- **The repository's instruction files do not reach the assistant.** `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.github/copilot-instructions.md`, rule files, skills, and the project settings and MCP servers of an agent are not in the directory the agent is started in, and with the agents that were tried none of them was loaded (Gemini CLI and Claude Code's adapter were not tried). The assistant knows the repository through the review tools. It can still read a tracked `AGENTS.md` like any other file when a question calls for it.
- **A custom command is started the same way.** Where an agent is started does not depend on what the command is. An agent that only works when it is started in the repository cannot be the assistant, and there is no setting that starts one there. What does depend on the command is recognising opencode, GitHub Copilot CLI and Codex's adapter: GlintDiff knows them when a word of the command is the program's file name (`opencode`, `opencode-ai`, `copilot`, `codex-acp`), whatever the directory, an `@version` or an extension such as `.exe`, also behind `env`, `npx` or `sh -c`. A wrapper script or a renamed executable hides the name. opencode behind such a command would get the directory but neither its own agent nor the variable above, so GlintDiff refuses an agent that introduces itself as opencode when the command does not name it, before a session starts. Copilot behind such a command is described [below](#github-copilot-cli). Codex's adapter behind such a command gets neither its read-only start nor its tools switched off, and its calls of the review tools are refused, because it reports them as commands.
- **Claude Code files the conversation under the temporary directory's name** in `~/.claude/projects`, not under your repository's: one folder there for each conversation with the assistant.
- **A command has to be a program's name or an absolute path.** A relative path such as `./tools/agent` is refused: it would be looked up in the directory GlintDiff was started in.

What this does not cover:

- **Your own agent setup.** Hooks, settings, plugins, MCP servers and saved approvals you installed for yourself (under `~/.claude`, `~/.config/opencode`, `~/.copilot`, `~/.grok`, `~/.gemini`, `~/.codex`) stay in effect. They are yours. For opencode, your permission rules do not reach the agent GlintDiff defines, but your plugins still load, and the tools of your MCP servers are denied to it.
- **Your environment.** The agent's command is found the way your shell would find it, and the agent gets your environment. A search path with entries inside the repository (a virtual environment or a `bin` folder of the project that a tool such as direnv adds) decides which programs the agent and what it starts run.
- **What the model reads.** Diffs, files, comments and pull request descriptions are text other people wrote, and the model reads them through the review tools. They can try to steer it. Through GlintDiff's tools a steered model can read the review, reply to comments, and propose drafts you decide on. What else it can do is what the agent's own tools let it do: see [What the assistant can and cannot do](#what-the-assistant-can-and-cannot-do).
- **The agent program itself.** GlintDiff does not run an agent in a sandbox. The program runs as you; where it is started, what it is given and which of its requests are allowed is what GlintDiff controls.
- **A temporary directory you share, when there is no other place.** See [Where the directory is made](#where-the-directory-is-made).
- **Another version of an agent.** What an agent picks up from a directory is the agent's own behaviour, and the next version can differ. The table below says which versions were looked at.

### Where the directory is made

Programs look at the directories above the one they run in, too: `npx <name>` runs a `node_modules/.bin/<name>` it finds in any of them (npm 11.21.3), and some agents read instruction files from each. So the directory is made in the system's temporary directory only when nobody else can write to it or to any directory above it: each is yours or the system's, and writable by its owner alone. That is so on macOS, where every user has a temporary directory of their own. A temporary directory everyone can write to, such as `/tmp` on Linux, does not pass, sticky or not, because anyone can still create a `node_modules` or an instruction file in it; GlintDiff then uses `$XDG_RUNTIME_DIR` (`/run/user/<uid>`) when that passes the same check. When neither does, the temporary directory is used all the same, and another user's files there can reach the agent; set `TMPDIR` to a directory of your own to rule that out. On Windows it is your temporary directory, which is your own, and nothing about it is checked.

The MCP servers of your providers (`[mcp_servers]`) are started the same way, each in a directory of its own: see [Where a stdio server runs](configuration.md#where-a-stdio-server-runs).

## What was checked for each agent

"Before" is what the agent ran or loaded when it was started in a repository that held such files, the way GlintDiff started it. "Now" was checked with the same files in the reviewed repository and in a second repository placed around the temporary directory, with a question and a follow-up. All of it on macOS. With a stand-in model, "nothing ran or was loaded" means that no planted command ran and that no planted text was in what the agent sent to the model. Files lying loose in a directory above the temporary directory that is not a repository were not part of any run.

| Agent | Checked with | Before, from the reviewed repository | Now | Rests on, or not checked |
| --- | --- | --- | --- | --- |
| Claude Code (`claude -p`) | 2.1.334, with a stand-in model | Ran every hook of `.claude/settings.json` and `.claude/settings.local.json`, in a folder nobody had trusted: headless Claude Code does not ask. Instruction files did not reach the model. | Nothing ran or was loaded. The follow-up continued the session. | The private directory and `--setting-sources user`, either of which was enough. Your user-level hooks and settings still apply. |
| opencode (`opencode acp`) | 2.4.3, with a stand-in model | Loaded `.opencode/plugin` modules as code, started the MCP servers of `opencode.json`, gave the model `AGENTS.md` and the files named under `instructions`. | Nothing ran or was loaded. The follow-up continued the session. | `OPENCODE_DISABLE_PROJECT_CONFIG=1`. Without it, the files of a repository around the temporary directory were loaded. The command has to name `opencode`. |
| GitHub Copilot CLI | 1.0.118, offline with a stand-in model | Ran `.github/hooks/*.json` and loaded the instruction files, when the command did not name `copilot`. | Nothing ran or was loaded. The follow-up continued the session. | How Copilot finds its repository: up to the nearest `.git`. See [below](#github-copilot-cli). |
| Grok (`grok agent stdio`) | 1.0.98, with a stand-in model | In a folder trusted in Grok: ran `.grok/hooks` and the hooks of `.claude/settings.json`, started the MCP servers of `.grok/config.toml`, loaded instruction files, rules and a skill. In a folder not trusted: ran nothing, and the description of a project agent reached the model. | Nothing ran or was loaded, also with the temporary directory inside a folder trusted in Grok. The follow-up continued the session. | Grok stopping at the empty repository. |
| agy (`agy acp`) | 1.5.22, signed in | In a folder not trusted in agy: ran no hook; `AGENTS.md`, `GEMINI.md` and a project skill reached the model. | No planted instruction or skill reached the model, going by its answers and by what agy stored of the conversation. The follow-up continued the session. | The same path for a follow-up: loading a session whose directory was gone, agy took rules and a skill from the repository around the temporary directory. Hooks in a folder trusted in agy were not checked. |
| Gemini CLI (`gemini --acp`) | Not run. From its documentation (0.72.0). | Its documentation describes project `.gemini/settings.json` with hooks and MCP servers, `.env` files, and `GEMINI.md` files up to the repository's root. | Not checked. It is started in the private directory like every agent, never in the repository. | Whether Gemini CLI stops at the empty repository is not known. |
| Codex (`codex-acp`) | Adapter 2.13.0 with the Codex 0.172.0 it bundles, signed in with ChatGPT | Not run from the repository. From the source of Codex 0.174.0: in the directory of its session, which the adapter marks as trusted, Codex loads `.codex/config.toml` (its MCP servers among it), runs `.codex/hooks.json`, and loads rules, skills and `AGENTS.md`, from that directory up to the nearest `.git`. | Nothing ran or was loaded: no planted hook, MCP server, rule, skill or `AGENTS.md`, in the reviewed repository or in a repository around the temporary directory. Codex asked before each review tool call. The follow-up continued the session. | Codex stopping at the empty repository, and the environment GlintDiff starts the adapter with. The command has to name `codex-acp`. |
| Claude Code's adapter (`claude-agent-acp`) | Not run. From its source (0.114.0). | It loads the project and local settings of the session's directory by default: hooks, `CLAUDE.md`, rules, skills. | Not checked. It is started in the private directory like every agent, never in the repository. | Whether it looks above the empty repository is not known. It does not get `--setting-sources user`. |

## GitHub Copilot CLI

Pick **GitHub Copilot** under **Settings → Assistant → Agent**, or set the command yourself:

```toml
[assistant]
backend = "acp"

[assistant.acp]
command = "copilot --acp --stdio --available-tools=glintdiff"
```

It uses the sign-in of your installed `copilot` (`copilot login`), where every question counts against your Copilot allowance, or a model provider of your own that you set up for Copilot through its `COPILOT_PROVIDER_*` environment variables. The preset is the supported way to run Copilot as the assistant, on macOS and Linux. It was verified with GitHub Copilot CLI 1.0.118 on macOS.

Copilot on its own does two things a review must not allow: it runs shell commands it considers read-only without asking, in plan mode too, and at the first question it runs the hook files (`.github/hooks/*.json`) of the repository it is started in. Neither shows up as something GlintDiff could refuse. So GlintDiff holds it to the review in three ways:

- **No tools but the review tools.** `--available-tools=glintdiff` leaves Copilot's model with GlintDiff's review tools and nothing else: no shell, no file editing, no web access, and none of your own MCP servers during a review. Copilot 1.0.118 says which tools it switched off, which GlintDiff shows as a note with each answer.
- **Not started in the repository.** Like every agent, Copilot is started in a [directory of its own](#where-the-agent-runs). Copilot looks for hook files and instructions from the directory of its session up to the nearest Git repository, which is the empty one in that directory: the hook files of the repository under review are not run, and its instructions (`AGENTS.md`, `.github/copilot-instructions.md`) are not loaded. Follow-up questions continue the same Copilot session.
- **Refusals as a backstop.** Copilot 1.0.118 asks before edits, before commands it does not consider read-only, and before each call of an MCP tool. GlintDiff allows the review tools and refuses everything else, and stops the answer and Copilot if an edit or command completes without asking, as for every ACP agent.

What this does not cover:

- **Your own Copilot setup.** Hooks you installed for yourself (`~/.copilot/hooks`), your Copilot configuration, approvals you saved earlier, and an environment that tells Copilot to allow everything (`COPILOT_ALLOW_ALL`) are yours and stay in effect. With the preset, GlintDiff's server keeps the name `glintdiff`, which the option names; an MCP server you have set up for Copilot under that same name is not covered, and which of the two Copilot then uses was not checked.
- **Another version.** That the repository's hooks and instructions stay out rests on how Copilot CLI 1.0.118 finds its repository. A version that looks elsewhere could behave differently.
- **The model.** Signed in with GitHub, Copilot offers no model choice to GlintDiff, so the `model` setting has no effect and a note says so. To pick one, add Copilot's own `--model <name>` to the command and keep the rest as it is.
- **A changed command.** A command without `--available-tools=glintdiff` leaves Copilot its own tools: edits and most commands are still refused, but it runs the commands it considers read-only without asking, and GlintDiff can only stop the answer after the first one has run. Those commands run in the private directory, and a command can name any path. GlintDiff's server then has a name made new for every question, as for other agents. A command that hides the program's name, such as a wrapper script, is started in the private directory all the same, and GlintDiff's server has such a name there too, so `--available-tools=glintdiff` in it leaves Copilot without the review tools. The same goes for a command in which Copilot is not the program started (only `env`, `npx`, `sh -c` and the like may come before it), in which the option follows another command after a `;`, `|` or `&`, or which names more tools than GlintDiff's server's.

On Windows the preset is not offered and a command that runs `copilot` is refused. Copilot runs the hook files it finds from its directory without asking anyone, and on Windows GlintDiff cannot verify that the directory it starts an agent in is yours alone. A command that hides the program's name is not recognised and is started like any other agent.

## Codex

Pick **Codex (ACP adapter)** under **Settings → Assistant → Agent**, or set the command yourself:

```toml
[assistant]
backend = "acp"

[assistant.acp]
command = "codex-acp"
```

Codex does not speak ACP itself. GlintDiff starts it through the ACP adapter `@agentclientprotocol/codex-acp`, which you install yourself (`npm install -g @agentclientprotocol/codex-acp`); the adapter brings a Codex of its own. It uses your Codex sign-in: sign in once with `codex login` (or `codex-acp cli login`), or with an API key through `codex login --with-api-key`, which reads the key from standard input. Setting `CODEX_API_KEY` alone is not enough: the adapter reads it only when the client asks it to sign in, which GlintDiff does not. GlintDiff never signs in for you; when Codex is not signed in, the assistant says so and how to sign in. The `model` setting picks one of the models Codex offers. The preset is offered on macOS and Linux. It was verified with the adapter 2.13.0 and the Codex 0.172.0 it bundles, on macOS.

GlintDiff holds Codex to the review in four ways:

- **Read-only, from the start.** The adapter is started with `INITIAL_AGENT_MODE=read-only`: a read-only sandbox without network access, asking before anything else. GlintDiff also picks that mode over ACP, as for every agent.
- **No shell and none of its other tools.** In its read-only mode Codex runs commands it considers read-only (`cat`, `rg`) without asking, and the adapter reports them as reads and searches, not as commands. GlintDiff therefore starts the adapter with a `CODEX_CONFIG` that switches off Codex's shell and command runner, its code runners, sub-agents, memories, ChatGPT apps, plugins, browser and computer use, image generation and viewing, tool suggestions and installs, and web search, also under the older names Codex still reads for some of these settings. A `CODEX_CONFIG` you set yourself is kept, except for the settings that would undo these, the approval and sandbox settings, and a `glintdiff` MCP server in it.
- **Only the review tools are allowed.** The adapter reports every MCP tool call as a command titled `<server>: <tool>`, and asks for it by the call's id alone. A call counts as a review tool when its title and its input both name GlintDiff's server, under the name it has for that question, and the same review tool; Codex asks before each one, and GlintDiff allows it. Every other request is refused, and an edit, a command or another server's tool that completes without asking stops the answer and the adapter.
- **No conversation on the side.** Without a title for its session, the adapter has Codex write one in a conversation of its own, started without the settings above and out of GlintDiff's sight. GlintDiff names the session (`GlintDiff review`) before the first question, so that conversation is never started; if Codex does not accept the name, the question is not asked.

Like every agent, Codex is started in a [directory of its own](#where-the-agent-runs). The adapter marks that directory as trusted, and Codex looks for configuration, hook files, rules, skills and `AGENTS.md` from it up to the nearest Git repository, which is the empty one in that directory.

What this does not cover:

- **Your own Codex setup.** Your `~/.codex/config.toml`, hooks, skills, `AGENTS.md` and the MCP servers you configured there stay in effect: your MCP servers are started and offered to the model. A call of one of their tools is refused, or, when Codex runs it without asking because the server marks it read-only, stops the answer. Codex also reads the resources those servers publish, through tools of its own (`list_mcp_resources`, `read_mcp_resource`) that do not ask; the adapter reports such a read as a command, so it stops the answer after the fact. GlintDiff's own server publishes no resources.
- **A changed command.** A command that hides the program's name, such as a wrapper script, is started in the private directory, but without the read-only start or the switched-off tools.
- **Another version.** Which tools there are to switch off, how the adapter reports a tool call, and that a named session gets no conversation on the side, are how adapter 2.13.0 and Codex 0.172 to 0.174 behave.

On Windows the preset is not offered and a command that runs `codex-acp` is refused, for the reason given for [GitHub Copilot CLI](#github-copilot-cli): Codex runs the hook files and loads the configuration it finds in its directory without asking, and on Windows GlintDiff cannot verify that the directory is yours alone.

## Code Mode

Everything above describes **Ask**, the read-only assistant, and it stays that way in Review View and in Repo View's Ask mode. Code Mode is the one exception: an agent that changes code in your working tree, each change after you approved it.

It is off. It is offered only when all of these hold, and refused with a sentence otherwise:

- `allow_code_mode = true` under `[assistant]` in `config.toml`. Settings does not show it, so turning it on is a change you make on purpose in the file.
- Repo View, on the checked-out working tree: not a comparison of branches, not a pull request, not a branch, tag or commit you browse without checking it out, and not a bare repository. The working tree is on disk and its worktree is not one Git would prune.
- The backend is ACP and the agent is **opencode** (`opencode acp`). Claude Code, the API backends and every other ACP agent are not offered Code Mode.
- You trusted the worktree. The first time, GlintDiff asks:

  > Start opencode in Code Mode in *the worktree*? The agent runs in this worktree and can read its files without asking. It asks you before every file edit, command and web fetch. GlintDiff knows what a call does only from what the agent reports. The repository's own opencode configuration, plugins, MCP servers and instruction files are not loaded, and opencode's language servers and formatters are off. The agent may still read a file such as AGENTS.md. Your own opencode configuration still applies: the MCP servers it names start with the agent, without asking, and so do its plugins with an opencode that cannot leave them out. A managed or organisation opencode configuration can override these rules. Trust belongs to this folder's path: you are asked once per worktree, and again if its folder moves.

  Trust is kept by the worktree's folder path, so a worktree that is moved or renamed is no longer trusted. Where the trust is kept: [Worktrees trusted for Code Mode](configuration.md#worktrees-trusted-for-code-mode).

`ga`, or the `[Ask | Code]` toggle at the top of the `AI` tab in the desktop app, switches between the two. In Review View the tab shows a `Read-only` badge instead. Code Mode is drawn in amber: the `CODE MODE` badge, the tab's edge and the question box. Whether the worktree is there and trusted is looked up in the background when Repo View opens, after you trust it and after you switch worktrees; meanwhile the toggle says `Checking worktree…`, and a Code Mode you asked for starts once the answer is in.

What the agent may do:

- It is started in the worktree itself, with the variables that point Git elsewhere removed from its environment. A command that is a relative path, or a program inside the worktree, is refused, and the agent's `PATH` has its relative entries and the entries inside the worktree removed (an entry that does not exist yet counts by its nearest existing folder): the worktree supplies neither the program nor anything it runs by name.
- The session runs in an agent of GlintDiff's own, as Ask's does ([above](#what-the-assistant-can-and-cannot-do)): made new for every question, so that no rule of yours outranks its rules, with nothing sent when opencode does not take it, and the answer and the agent stopped when the session leaves it. It may `read`, `grep` and `glob` files without asking (not the resources of your MCP servers, which opencode 1 reads under the same rule), and call GlintDiff's review tools, each allowed by its full name under the name GlintDiff's server has for that question (a server of yours named `glintdiff` gets nothing); `edit`, `bash` and `webfetch` ask; files outside the worktree, starting another agent (`task`) and every other tool are denied. opencode's own agents (`build`, `plan`, `general`, `explore`) and those your `OPENCODE_CONFIG_CONTENT` names get the same rules, or are left out. opencode's language servers and formatters are switched off, since they run code from the worktree on their own, and sharing a session is disabled. The repository's own opencode configuration, plugins, MCP servers and instruction files are not loaded; the agent may still read `AGENTS.md` with its `read` tool.
- Your own opencode configuration (in your home directory) still applies apart from that: the MCP servers it names are started with the agent, without asking, as when you start opencode yourself. Plugins, Claude Code's skills, the variables taken out of the agent's environment and a managed configuration are as in Ask; a plugin opencode loads can answer a permission request itself.
- A question that starts with `/` or `$` is sent with a line of GlintDiff's before it, as in Ask, so that opencode does not run it as one of your commands without asking.
- Every request is shown as a card with **Allow once**, **Allow edits in repo (session)** and **Reject** (`y`, `Y`, `n`). The card shows above the question box and leaves the keyboard where it is: what you were typing stays in the box. Its keys answer while the card or the side panel itself has the keyboard (click the card, or press `Esc` in the box), and only half a second after the card is first seen (a card that arrives while another tab shows, or is hidden by a dialog, counts from when you see it); its buttons answer at once. In the desktop app a key held down never answers. The terminal app takes a card key that comes less than 250 ms after the previous one for a held key's repeat, and that key does not answer. Waiting for your answer has no time limit. An approval is always for that one call: GlintDiff never answers "always". A review tool is allowed without asking only while the agent says the call reads; a call named like one that says it does anything else is asked like any other.
- A request for any other tool than these is refused without a card, and one line in the conversation says what was refused. opencode can offer a tool under another tool's rule, where a rule for its own name does nothing: 2.4.3 offers `opencode_worktree_remove`, which deletes a worktree, under the rule for edits. GlintDiff goes by the name opencode gives the call, or for a call of opencode 1, which gives none, by the title of one that says it is none of the usual kinds. A request that names no tool is shown. opencode itself ends its answer after a refusal; ask again to go on.
- **Allow edits in repo (session)** is offered only for an edit whose every file is inside the worktree and outside `.git`, after links are followed. It then approves such edits for the rest of the session without asking, and never a command, a web fetch, a deletion, a move or anything else. It never covers a path that other programs run or read later, which is asked for every time. The rule: any path with a part whose name starts with a dot (`.husky/`, `.github/`, `.vscode/tasks.json`, `.claude/settings.json`, `.mcp.json`, `.envrc`, `.cargo/config.toml`, `.pre-commit-config.yaml`); anything under the hooks directory the repository's `core.hooksPath` names inside the worktree, whatever its case and also before it exists; `opencode.json`, `opencode.jsonc`, `mise.toml`, `mise.local.toml`, `mise.<anything>.toml`, a folder named `mise`, `lefthook.yml`, `lefthook.yaml`, `lefthook.json`, `lefthook.jsonc`, `lefthook.toml`, `lefthook-local.yml`, `lefthook-local.yaml`, and the agent instruction files `AGENTS.md`, `AGENT.md`, `CLAUDE.md` and `GEMINI.md`, wherever in the worktree they are and whatever their case; and a file with more than one hard link (checked on macOS and Linux only). It is kept in memory only and forgotten when you leave Code Mode or open another worktree.
- An edit, command, deletion, move or web fetch that completes without your approval stops the answer and the agent with everything it started, as in Ask. A call counts by the riskiest kind the agent ever reported for it, and is judged again on every report of it after it has ended, so a call that ended as a read cannot become an edit afterwards; a call that ends without having been announced and says nothing of what it is counts as unapproved, and so does one the agent calls some other kind of tool (`other`) that is not a review tool of GlintDiff's server, such as a tool of an MCP server of yours: the rules deny those, so one that ran means they did not hold. An approval is spent once its call has ended: anything more reported for that call stops the answer too. An approval holds only for what it was given for: a call that later says it is another kind of call, names a file the approval did not, or runs another command or fetches another address stops the answer as well. As in Ask, this holds for an agent that asks and reports truthfully: GlintDiff knows what a call does only from the kind and paths the agent reports.
- A command or web fetch that fails, when GlintDiff was never asked about it, stops the answer and the agent too: it may have done something before it failed. So does a failed call that does not say what it is, or says it is some other kind of tool. A call you were asked about, whatever you answered, does not, nor one opencode says its rules denied or it has no tool for, nor an edit, deletion or move (opencode's edit fails before it asks when the text to replace is not there). It can stop an answer for a mistake of the model's, such as a command with an invalid time limit or a malformed address, which opencode refuses before it asks; ask again to go on.
- Leaving Repo View, going to Home (desktop app), browsing a branch, tag or commit, comparing one, opening another worktree, repository or pull request, switching to Ask, **Stop** (`Esc` in the terminal app) and quitting answer a waiting request with a cancellation and stop the agent. Going back to the working tree does not turn Code Mode on again.
- Code Mode has the review tools Ask has and no more: it cannot mark a comment resolved, publish, or reply on GitHub.

After an answer that changed files, `N files modified · Review changes →` opens them in Review View. The Code Mode conversation is kept apart from Ask's, and only one of the two answers at a time.
