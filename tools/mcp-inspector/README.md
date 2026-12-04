# MCP Inspector AppHost

Optional developer tooling. A TypeScript [Aspire](https://aspire.dev) AppHost that builds
`glintdiff`, starts the [MCP Inspector](https://github.com/modelcontextprotocol/inspector) and
attaches `glintdiff mcp` to it as a stdio server, so the review tools can be listed and called
by hand in a browser.

Nothing here is part of either Cargo workspace, and no Rust build, test or CI job depends on it.

## Prerequisites

| Tool | Needed for | Tested with |
| --- | --- | --- |
| Rust toolchain | building `glintdiff` | stable |
| Aspire CLI 17 | running the AppHost; it also supplies the dashboard | 17.0.0 |
| Node.js `^22.23.4`, `^24.22.1` or `>=26.12.1`, with npm | the AppHost and MCP Inspector | 26.14.0 |

The .NET SDK is not needed. Tested on macOS only. Linux and Windows have not been run.

## Run

From the repository root:

```bash
aspire run --apphost tools/mcp-inspector/apphost.mts
```

or plain `aspire run` from this directory. On the first run the Aspire CLI runs `npm install`
here and generates its TypeScript modules into `.aspire/`; both `node_modules/` and `.aspire/`
are ignored by Git. The AppHost then runs `cargo build --locked -p glintdiff-cli`, starts the
Inspector, and `aspire` prints the dashboard link. Then:

1. Open the dashboard and click the **MCP Inspector** link of the `mcp-inspector` resource. The
   link carries the access token for this run.
2. Switch the `glintdiff` server on. The card shows `Connected` and the protocol version.
3. Open the **Tools** tab, pick a tool, fill in its arguments and press **Execute Tool**.

`Ctrl+C` stops everything. To run it in the background instead:

```bash
aspire start --apphost tools/mcp-inspector/apphost.mts
aspire describe --apphost tools/mcp-inspector/apphost.mts   # prints the MCP Inspector link
aspire stop --apphost tools/mcp-inspector/apphost.mts
```

The Inspector uses the fixed loopback ports 6274, 6275 and 6278, so only one instance runs at
a time.

## Settings

Environment variables read by the AppHost:

| Variable | Meaning | Default |
| --- | --- | --- |
| `GLINTDIFF_REPO` | Repository to review. A relative path resolves against the root of this checkout, wherever `aspire` is started. | this checkout |
| `GLINTDIFF_BASE` | Base ref, passed as `--base` | GlintDiff's base cascade |
| `GLINTDIFF_MODE` | Diff mode, passed as `--mode`: `branch`, `committed`, `uncommitted` or `since-last-review` | `branch` |
| `CARGO_TARGET_DIR` | Cargo's own setting; the AppHost looks for the built binary there | `target` in this checkout |

```bash
GLINTDIFF_REPO=../some-scratch-repo aspire run --apphost tools/mcp-inspector/apphost.mts
```

Not supported, to keep this small: the `commit` mode (it needs `--commit <rev>` as well), a
target directory set through `build.target-dir` in a Cargo config file, and other ports.

## Write tools use the real review database

`propose_review_comment`, `reply_to_comment` and `mark_comment_addressed` write to
`.git/glintdiff.db` of the repository the server is pointed at, and every worktree of that
repository shares the file. Point `GLINTDIFF_REPO` at a scratch repository when trying them.
The server never changes Git state or the working tree, and nothing leaves the machine.

## How it works

- The server speaks stdio only, so the Inspector has to spawn it. The AppHost passes the
  server command line to the Inspector as an ad-hoc stdio target
  (`inspector <glintdiff> -- --repo <path> mcp`). No config file is generated, and the
  Inspector runs a read-only session that stores nothing.
- The Inspector spawns the server in its own working directory, so the AppHost hands it
  absolute paths for the binary and the repository.
- The Inspector is pinned to 2.17.0 in `apphost.mts` and binds `127.0.0.1` only: port 6274 is
  the UI, 6275 and 6278 serve its MCP Apps helpers.
- The access token is generated per run. It exists in the AppHost process, the Inspector's
  environment and the dashboard link, and is never written to disk. Without it the Inspector's
  API answers 401.
- The Inspector asks for protocol `2025-11-25`; the server answers `2025-03-26` and the
  Inspector carries on with that. Leave the server's protocol era at its default (legacy).

## Files

| File | Purpose |
| --- | --- |
| `apphost.mts` | The AppHost: two executable resources, the build and the Inspector |
| `aspire.config.json` | Tells the Aspire CLI where the AppHost is and which SDK version it uses |
| `package.json`, `package-lock.json` | What Aspire's TypeScript AppHost needs to run (`tsx`, `vscode-jsonrpc`), plus `typescript` and `@types/node` for type checking |
| `tsconfig.apphost.json` | The compiler settings the Aspire CLI starts the AppHost with |

`npm run typecheck` checks `apphost.mts` after an edit; it needs one `aspire run` or
`aspire restore` first, because the types come from the generated `.aspire/` modules.

## Design choices

- **TypeScript AppHost.** Node.js is already required for the Inspector, so this flavor adds
  no further toolchain; a C# AppHost would need the .NET SDK as well. The price is the
  package and compiler files listed above.
- **No `CommunityToolkit.Aspire.Hosting.McpInspector`.** It attaches HTTP servers only, and it
  is built for the Inspector 0.x line (two ports, proxy token), which the 2.x line replaced.
  The Inspector is a plain executable resource instead.
- **No HTTP transport in `glintdiff-mcp`.** The stdio route needs no change to the Rust code.
- **`npx` is started by its bare name**, the same way Aspire's own JavaScript integration
  starts `npm`. On Windows that name is a `.cmd` shim, which is the part most likely to need
  attention there.

## Without Aspire

The AppHost adds the build step, the token link and start/stop handling. The Inspector alone
works too, after `cargo build --locked -p glintdiff-cli`:

```bash
npx @modelcontextprotocol/inspector@2.17.0 target/debug/glintdiff -- --repo "$PWD" mcp

# Scriptable check, no browser
npx @modelcontextprotocol/inspector@2.17.0 --cli --method tools/list \
  target/debug/glintdiff -- --repo "$PWD" mcp
```
