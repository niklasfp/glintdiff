# Installing and starting

The short version is in the [README](../README.md#install). This page holds what each platform
needs beyond that.

- [Release archives](#release-archives)
- [Updates and self-update support](#updates-and-self-update-support)
- [First run on macOS](#first-run-on-macos)
- [Shell environment](#shell-environment)
- [Linux desktop entry and icon](#linux-desktop-entry-and-icon)
- [AVIF images in the desktop app](#avif-images-in-the-desktop-app)
- [When the desktop app's window does not draw](#when-the-desktop-apps-window-does-not-draw)

## Release archives

Every release carries these archives, where `<tag>` is the release tag (such as
`v0.1.0-alpha.7`), and a `SHA256SUMS.txt` to check them against. Get them from the
[latest release](https://github.com/niklasfp/glintdiff/releases/latest), or build from source as the
[README](../README.md#install-from-source) describes.

| Platform | Desktop app | Terminal UI + CLI + MCP server |
| --- | --- | --- |
| macOS, Apple silicon | `glintdiff-gui-<tag>-aarch64-apple-darwin.zip` (holds `GlintDiff.app`) | `glintdiff-<tag>-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | [from source](../README.md#install-from-source) | [from source](../README.md#install-from-source) |
| Linux, x86_64 | `glintdiff-gui-<tag>-x86_64-unknown-linux-gnu.tar.gz` and `.tar.zst` (unpacked self-update) | `glintdiff-<tag>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux, arm64 | [from source](../README.md#install-from-source) | `glintdiff-<tag>-aarch64-unknown-linux-gnu.tar.gz` |
| Windows, x86_64 | `glintdiff-gui-<tag>-x86_64-pc-windows-msvc.zip` | `glintdiff-<tag>-x86_64-pc-windows-msvc.zip` |

- **macOS:** on Apple silicon, `curl -fsSL https://raw.githubusercontent.com/niklasfp/glintdiff/main/packaging/macos/install.sh | sh` downloads the desktop archive, checks it against `SHA256SUMS.txt`, copies `GlintDiff.app` into Applications, and clears the quarantine flag. It follows GitHub's latest release, which skips a prerelease; `GLINTDIFF_VERSION=v0.1.0-alpha.7` selects a tag. A browser download of the same zip is quarantined; [First run on macOS](#first-run-on-macos) shows how to clear that flag by hand. For the terminal UI, unpack the `.tar.gz` and move `glintdiff` to a directory on your `PATH`. The desktop app is not built for Intel Macs.
- **Linux:** unpack the archive and move `glintdiff` or `glintdiff-gui` to a directory on your `PATH`, such as `~/.local/bin/`. [Linux desktop entry and icon](#linux-desktop-entry-and-icon) adds the desktop app to the application menu.
- **Windows:** unzip the archive and run `glintdiff-gui.exe`, or put `glintdiff.exe` in a directory on your `PATH`. The executables are not code-signed, so SmartScreen shows "Windows protected your PC" the first time: choose **More info**, then **Run anyway**.

## Updates and self-update support

Every tagged release publishes an Ed25519-signed canonical `latest.json` manifest alongside `SHA256SUMS.txt`. GlintDiff verifies the manifest signature against its embedded public key(s) and enforces monotonic release `sequence` rollback protection before reporting or staging an update.

### Privacy and opt-in defaults

- **Zero network traffic on startup by default:** `[updates] check = "manual"` is the default. GlintDiff makes no update network calls until you explicitly run `glintdiff update`, press `u` in About (TUI), or click **Check for updates** in About, Settings, or the command palette.
- **Opt-in automatic checks:** set `[updates] check = "auto"` in `config.toml` (or **Settings → General → Updates**) to check automatically in interactive release builds. Automatic checks stay disabled in headless renders, `--mcp`, CI environments, and local debug/source builds.
- **Linux desktop app that can update itself:** a check on the stable channel, automatic or asked for, also downloads and stages the release it finds. It is installed only when you choose **Restart to update**.
- **Channel selection:** `[updates] channel = "stable"` (default) follows GitHub Releases' latest stable manifest directly without hitting GitHub REST API rate limits; `"prerelease"` includes `alpha` / `beta` / `rc` releases alongside newer stable releases. While every release is a prerelease, a check of the stable channel says that there is no stable release yet, which is not an error; set **Release channel** to **Prerelease** in Settings (or run `glintdiff update --channel prerelease`) to get alphas.

### Per-OS support matrix

| Platform / Install type | Signed update check | In-app self-update | Behaviour when newer release is found |
| --- | --- | --- | --- |
| Linux desktop (`glintdiff-gui --install-linux` unpacked user install under `~/.local/lib/glintdiff-gui`, symlinked at `~/.local/bin/glintdiff-gui`) | Yes | **Yes** (via `rune-update`) | Downloads `.tar.zst` off the UI thread, verifies Ed25519 manifest + exact byte size + streaming SHA-256, stages, and swaps atomically on **Restart to update** (with unsaved-draft quit consent). |
| Linux desktop (read-only path, `.deb` / `.rpm`, Snap / Flatpak / Nix, or `cargo` build) | Yes | No | Guided fallback to the verified GitHub Release download link; never modifies the installed executable. |
| macOS desktop (`GlintDiff.app`, ad-hoc signed) | Yes | No (download-only while ad-hoc signed) | Guided fallback to GitHub Releases or `packaging/macos/install.sh`. Gatekeeper and Team ID verification are never bypassed. |
| Windows desktop (`glintdiff-gui.exe`, unsigned portable `.zip`) | Yes | No (download-only while unsigned) | Guided fallback to the verified GitHub Release `.zip` download link. |
| Terminal UI & CLI (`glintdiff` on macOS, Linux, Windows) | Yes (`glintdiff update`, About `u`, Settings) | No | Prints or shows the verified version, release URL, and platform upgrade instructions. |

To set up a self-updating Linux desktop user install from an unpacked release binary:

```bash
./glintdiff-gui --install-linux
# Installs into ~/.local/lib/glintdiff-gui/, links ~/.local/bin/glintdiff-gui,
# and registers the XDG desktop entry and icons. Remove with:
glintdiff-gui --uninstall-linux
```

## First run on macOS

`GlintDiff.app` is signed ad hoc and not notarized by Apple, so macOS refuses to open a downloaded copy the first time. Allow it once, in either way:

- Open GlintDiff, dismiss the warning, then go to **System Settings → Privacy & Security**, scroll down to the message about GlintDiff and choose **Open Anyway**.
- Or remove the download flag in a terminal: `xattr -dr com.apple.quarantine /Applications/GlintDiff.app`

Right-click → Open no longer gets past the warning on macOS 15 and later. A `glintdiff` binary unpacked from an archive that a browser downloaded is held back the same way: `xattr -dr com.apple.quarantine glintdiff`.

Started from Finder or the Dock, the app opens on its start page where you can choose a repository (**Open Repository…**, `⌘O`, or drop a folder onto the window), open a pull request by URL (`#`), or pick a recent repository. The **File** menu carries the same actions plus **Close Repository** to return to the start page. You can also name a repository when starting from a terminal:

```bash
# Review the repository you are in (the path must be absolute)
open -n -a GlintDiff --args --repo "$PWD"

# The same switches as glintdiff-gui follow --args
open -n -a GlintDiff --args --repo ~/src/example-app --base origin/main
```

`-n` starts a new GlintDiff. Without it, `open` only brings an already running GlintDiff to the front and drops the switches.

Started from Finder or the Dock, the app still finds the tools, `$EDITOR` and API keys your shell sets up: see [Shell environment](#shell-environment).

## Shell environment

A desktop session starts apps with its own environment, not your shell's. On macOS that is `PATH=/usr/bin:/bin:/usr/sbin:/sbin` and nothing from `~/.zprofile` or `~/.zshrc`; on Linux, an application-menu start can lack what your shell's startup files add, such as `~/.cargo/bin`.

So when `glintdiff-gui` is started without a terminal (Finder, the Dock, Spotlight, a Linux application menu), it first asks your login shell for its environment and starts over with it. Tools on your shell's `PATH` (`gh`, the assistant's command, stdio MCP servers), `$VISUAL` / `$EDITOR`, and API keys held in environment variables are then found as they are in a terminal.

- **Which shell:** `$SHELL` (`/bin/zsh` on macOS and `/bin/sh` on Linux when it is not set), run as an interactive login shell, so both its login and its interactive startup files are read (csh and tcsh: the interactive ones only).
- **Precedence:** what the shell reports wins over what the desktop session gave the app; variables the shell does not report keep their value.
- **Cost:** the window appears after the shell has answered, which takes as long as opening a new terminal tab does. A shell that has not answered after 5 seconds is stopped; the app then starts with the environment it has and says so in the status bar.
- **Privacy:** the environment goes to the restarted app and nowhere else. It is not logged and not written to `config.toml` or `.git/glintdiff.db`.
- **From a terminal nothing changes:** a start from a terminal, `open` included, uses the environment it is given and runs no shell. The same goes for `--mcp` and the headless renders. Windows is not affected: Explorer starts apps with your user environment.

To turn it off, for example when your shell's startup files misbehave without a terminal, set `GLINTDIFF_LOGIN_ENV=0` where the app is started from:

```bash
# macOS: for apps started from Finder or the Dock, until you log out
launchctl setenv GLINTDIFF_LOGIN_ENV 0

# Linux: in ~/.local/share/applications/glintdiff-gui.desktop
Exec=env GLINTDIFF_LOGIN_ENV=0 glintdiff-gui
```

## Linux desktop entry and icon

A Linux executable cannot carry its own icon. The desktop shows one when it finds a desktop entry named after the window's application ID (`glintdiff-gui`) and an icon of the same name in the icon theme. The Linux `glintdiff-gui` release archive holds both under `share/`, laid out like `~/.local/share`:

| In the archive | Install to |
| --- | --- |
| `glintdiff-gui` | a directory on your `PATH`, such as `~/.local/bin/` |
| `share/applications/glintdiff-gui.desktop` | `~/.local/share/applications/` |
| `share/icons/hicolor/scalable/apps/glintdiff-gui.svg` | `~/.local/share/icons/hicolor/scalable/apps/` |
| `share/icons/hicolor/256x256/apps/glintdiff-gui.png` | `~/.local/share/icons/hicolor/256x256/apps/` |
| `share/icons/hicolor/512x512/apps/glintdiff-gui.png` | `~/.local/share/icons/hicolor/512x512/apps/` |

```bash
# From the unpacked release archive
install -Dm755 glintdiff-gui ~/.local/bin/glintdiff-gui
cp -R share/. ~/.local/share/

# Or from a source checkout, after `cargo install`
install -Dm644 packaging/linux/glintdiff-gui.desktop ~/.local/share/applications/glintdiff-gui.desktop
install -Dm644 assets/glintdiff-icon.svg ~/.local/share/icons/hicolor/scalable/apps/glintdiff-gui.svg
install -Dm644 assets/glintdiff-icon-256.png ~/.local/share/icons/hicolor/256x256/apps/glintdiff-gui.png
```

Use `/usr/local/share` in place of `~/.local/share` to install for every user. Log out and back in if the icon does not appear at once, or if the application menu cannot start GlintDiff: the entry runs `glintdiff-gui` from the desktop session's `PATH`, which may not yet include a `~/.local/bin` that was just created, and does not include `~/.cargo/bin` on every distribution. To avoid depending on `PATH`, put the full path in the entry's `Exec=` line. Started from the application menu, GlintDiff opens on its start page where you can open a repository or a pull request (or pass `--repo` from a terminal).

## AVIF images in the desktop app

The desktop app shows AVIF images with a decoder of the system. Without one, the preview says that the decoder is missing, and every other image format still works.

| Platform | Decoder |
| --- | --- |
| macOS | Part of the system. |
| Linux | `libdav1d.so.7`, or `libheif` with an AV1 decoder. Debian and Ubuntu have the first as `libdav1d7`. |
| Windows | The AV1 Video Extension from the Microsoft Store. |

## When the desktop app's window does not draw

A graphics driver that misbehaves, a virtual machine or a remote session without a usable GPU can leave the window blank or garbled. Start it drawn by the CPU, once, with `glintdiff-gui --renderer cpu`, then choose **CPU** under **Settings → Appearance → Drawing → Renderer** to keep it that way. [How the desktop app draws](configuration.md#how-the-desktop-app-draws) has what each choice does.
