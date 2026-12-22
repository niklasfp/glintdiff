//! The `glintdiff-gui` command line.
//!
//! Three kinds of argument arrive on it: the switches shared with `glintdiff` (defined once in
//! `glintdiff_core::cli_args`), the GUI's own `--mcp` and `--renderer`, and Rune's flags (`--snap`, `--scene`,
//! `--size`, ...), which this app does not define and hands to Rune untouched.

use std::ffi::OsString;
use std::sync::LazyLock;

use clap::{Command, CommandFactory, Parser};
use glintdiff_core::cli_args::{self, ReviewArgs, ReviewSelection};
use glintdiff_core::config::Renderer;

static VERSION: LazyLock<String> = LazyLock::new(glintdiff_core::app_version_with_sha);

const RUNE_HELP: &str = "\
Headless tooling (passed to Rune, only in a build with its `tooling` feature):
      --snap <FILE.png>  Render a headless PNG screenshot
      --scene <NAME>     Scene to render (see --list-scenes)
      --list-scenes      Print the scene names
      --size <WxH>       Logical viewport size (e.g. 1320x820)
      --scale <N>        Device pixel scale (e.g. 2)";

#[derive(Parser, Debug)]
#[command(
    name = "glintdiff-gui",
    version = VERSION.as_str(),
    about = "Native GPU-rendered GlintDiff desktop app (Rune)",
    override_usage = "glintdiff-gui [OPTIONS] [RUNE FLAGS]",
    after_help = RUNE_HELP
)]
pub struct GuiCli {
    /// The switches shared with `glintdiff`; they are defined once, in `cli_args`.
    #[command(flatten)]
    pub review: ReviewArgs,

    /// Serve the review tools over stdio (MCP) instead of opening a window.
    #[arg(long)]
    pub mcp: bool,

    /// How the window draws for this run, before the `[ui] renderer` setting: auto (the
    /// default), gpu or cpu. RUNE_CPU_FIRST, when set, comes before both.
    #[arg(long, value_name = "RENDERER", value_parser = parse_renderer)]
    pub renderer: Option<Renderer>,
}

/// Reads `--renderer`'s value, with the choices in the message when it is none of them.
fn parse_renderer(value: &str) -> Result<Renderer, String> {
    Renderer::parse(value).ok_or_else(|| {
        let choices: Vec<&str> = Renderer::ALL.iter().map(|r| r.key()).collect();
        format!("expected one of: {}", choices.join(", "))
    })
}

/// A parsed `glintdiff-gui` command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    /// What the shared switches select.
    pub selection: ReviewSelection,
    /// `--mcp`: serve the review tools over stdio and never open a window.
    pub mcp: bool,
    /// `--renderer`: how the window draws for this run.
    pub renderer: Option<Renderer>,
    /// Everything this app does not define, in order, for Rune.
    pub rune_args: Vec<String>,
}

/// Parses the arguments after the program name.
///
/// An error is a clap error: `--help` and `--version` come back as errors too, and
/// [`clap::Error::exit`] prints either kind and exits with the right code.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Invocation, clap::Error> {
    let mut command = GuiCli::command();
    // Building adds the generated `--help` and `--version` to the arguments the split looks at.
    command.build();
    let (own, rune_args) = split_rune_args(&command, args);
    let argv = std::iter::once(OsString::from("glintdiff-gui")).chain(own);
    let (cli, selection) = cli_args::parse_from(argv, |cli: &GuiCli| &cli.review)?;
    if cli.mcp && cli.review.view.is_some() {
        return Err(GuiCli::command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "'--view <VIEW>' cannot be used with '--mcp': the MCP server is not an app view",
        ));
    }
    if cli.mcp && cli.renderer.is_some() {
        return Err(GuiCli::command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "'--renderer <RENDERER>' cannot be used with '--mcp': the MCP server opens no window",
        ));
    }
    Ok(Invocation {
        selection,
        mcp: cli.mcp,
        renderer: cli.renderer,
        rune_args,
    })
}

/// Separates the arguments `command` defines from the ones meant for Rune.
///
/// A switch `command` defines is kept with its value, in any spelling clap accepts for it
/// (`--mode commit`, `--mode=commit`, an alias, a short flag), so clap sees exactly what it
/// would have seen without the Rune flags around it. A following argument that is itself a flag
/// is not taken as the value, as in clap, so a switch with its value missing is reported as such
/// instead of swallowing a Rune flag. Everything else, and everything after a bare `--`, goes to
/// Rune in its original order.
fn split_rune_args(
    command: &Command,
    args: impl IntoIterator<Item = OsString>,
) -> (Vec<OsString>, Vec<String>) {
    let mut own = Vec::new();
    let mut rune = Vec::new();
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        // Switch names are ASCII, so a lossy copy is enough to recognise one; clap gets the
        // original, which keeps a non-UTF-8 value such as a `--repo` path intact.
        let text = arg.to_string_lossy().into_owned();
        if text == "--" {
            rune.push(text);
            rune.extend(args.map(|rest| rest.to_string_lossy().into_owned()));
            break;
        }
        match own_switch(command, &text) {
            Some(value_follows) => {
                own.push(arg);
                if value_follows
                    && let Some(value) = args.next_if(|next| !is_flag(&next.to_string_lossy()))
                {
                    own.push(value);
                }
            }
            None => rune.push(text),
        }
    }
    (own, rune)
}

/// Whether `arg` is a switch `command` defines and, if so, whether its value is the next
/// argument (`--mode commit`, `-m commit`) instead of part of this one (`--mode=commit`).
fn own_switch(command: &Command, arg: &str) -> Option<bool> {
    if let Some(long) = arg.strip_prefix("--") {
        let (name, inline_value) = match long.split_once('=') {
            Some((name, _)) => (name, true),
            None => (long, false),
        };
        let switch = command.get_arguments().find(|switch| {
            switch.get_long() == Some(name)
                || switch
                    .get_all_aliases()
                    .is_some_and(|aliases| aliases.contains(&name))
        })?;
        return Some(switch.get_action().takes_values() && !inline_value);
    }

    let mut rest = arg.strip_prefix('-')?.chars();
    let short = rest.next()?;
    let switch = command.get_arguments().find(|switch| {
        switch.get_short() == Some(short)
            || switch
                .get_all_short_aliases()
                .is_some_and(|aliases| aliases.contains(&short))
    })?;
    let attached = !rest.as_str().is_empty();
    if switch.get_action().takes_values() {
        // `-m commit` takes the next argument; `-mcommit` and `-m=commit` carry the value.
        Some(!attached)
    } else {
        // Only the flag on its own. A longer argument that merely starts with the same letter
        // (`-hello`) is not a cluster of this app's flags, so it stays with Rune.
        (!attached).then_some(false)
    }
}

/// Whether clap would read `arg` as a flag instead of a value: `-x` or `--name`, but not `-`.
fn is_flag(arg: &str) -> bool {
    arg.len() > 1 && arg.starts_with('-')
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::error::ErrorKind;
    use glintdiff_core::cli_args::conformance;
    use glintdiff_core::git::DiffTarget;

    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Invocation, clap::Error> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn shared_switches_conform_to_the_shared_definition() {
        conformance::check(&GuiCli::command(), |args| {
            let invocation = parse_strs(args)?;
            assert!(
                invocation.rune_args.is_empty(),
                "a shared switch leaked to Rune: {args:?}"
            );
            Ok(invocation.selection)
        });
    }

    #[test]
    fn shared_switches_mean_the_same_among_rune_flags() {
        conformance::check(&GuiCli::command(), |args| {
            let mut argv = vec!["--snap", "/tmp/out.png", "--scene", "diff"];
            argv.extend(args);
            argv.extend(["--size", "1320x820", "--list-scenes"]);
            let invocation = parse_strs(&argv)?;
            assert_eq!(
                invocation.rune_args,
                [
                    "--snap",
                    "/tmp/out.png",
                    "--scene",
                    "diff",
                    "--size",
                    "1320x820",
                    "--list-scenes"
                ],
                "{args:?}"
            );
            Ok(invocation.selection)
        });
    }

    #[test]
    fn commit_mode_selects_a_single_commit() {
        let invocation = parse_strs(&[
            "--repo",
            "/work/repo",
            "--mode",
            "commit",
            "--commit",
            "HEAD~1",
        ])
        .unwrap();
        assert_eq!(
            invocation.selection.target,
            DiffTarget::SingleCommit {
                rev: "HEAD~1".into()
            }
        );
        assert_eq!(invocation.selection.repo, Some(PathBuf::from("/work/repo")));
        assert!(!invocation.mcp);
    }

    #[test]
    fn renderer_is_a_gui_switch_and_not_passed_to_rune() {
        assert_eq!(parse_strs(&[]).unwrap().renderer, None);
        for (args, expected) in [
            (&["--renderer", "cpu"][..], Renderer::Cpu),
            (&["--renderer=gpu"][..], Renderer::Gpu),
            (
                &["--snap", "/tmp/out.png", "--renderer", "AUTO"][..],
                Renderer::Auto,
            ),
        ] {
            let invocation = parse_strs(args).unwrap();
            assert_eq!(invocation.renderer, Some(expected), "{args:?}");
            assert!(
                invocation
                    .rune_args
                    .iter()
                    .all(|arg| !arg.contains("renderer")),
                "{args:?}"
            );
        }
        let err = parse_strs(&["--renderer", "vulkan"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ValueValidation);
        assert!(err.to_string().contains("auto, gpu, cpu"), "{err}");
        let err = parse_strs(&["--mcp", "--renderer", "cpu"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ArgumentConflict);
    }

    #[test]
    fn mcp_is_a_gui_switch_and_not_passed_to_rune() {
        let invocation = parse_strs(&["--mcp", "--mode", "committed"]).unwrap();
        assert!(invocation.mcp);
        assert!(invocation.rune_args.is_empty());
        assert_eq!(invocation.selection.target, DiffTarget::CommittedOnly);
    }

    #[test]
    fn unknown_arguments_and_everything_after_a_double_dash_go_to_rune() {
        let invocation = parse_strs(&[
            "--trace",
            "positional",
            "-x",
            "--scale=2",
            "--",
            "--mode",
            "bogus",
        ])
        .unwrap();
        assert_eq!(
            invocation.rune_args,
            [
                "--trace",
                "positional",
                "-x",
                "--scale=2",
                "--",
                "--mode",
                "bogus"
            ]
        );
        assert_eq!(
            invocation.selection.target,
            DiffTarget::BranchAndWorkingTree
        );
    }

    #[test]
    fn a_switch_missing_its_value_does_not_swallow_the_next_rune_flag() {
        let err = parse_strs(&["--mode", "--snap", "out.png"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidValue);
        assert!(
            err.to_string()
                .contains("a value is required for '--mode <MODE>'"),
            "{err}"
        );
    }

    #[test]
    fn every_spelling_of_a_switch_stays_with_this_app() {
        use clap::{Arg, ArgAction};

        // No shared switch has a short flag or an alias today; one that gains either must
        // still reach clap and not Rune.
        let mut command = Command::new("app")
            .version("1.0")
            .arg(
                Arg::new("repo")
                    .long("repo")
                    .short('r')
                    .alias("repository")
                    .short_alias('R')
                    .action(ArgAction::Set),
            )
            .arg(
                Arg::new("mcp")
                    .long("mcp")
                    .short('m')
                    .action(ArgAction::SetTrue),
            );
        command.build();
        let split = |args: &[&str]| {
            let (own, rune) = split_rune_args(&command, args.iter().map(OsString::from));
            let own: Vec<String> = own
                .into_iter()
                .map(|arg| arg.into_string().unwrap())
                .collect();
            (own, rune)
        };

        for spelling in [
            &["--repo", "/x"][..],
            &["--repo=/x"],
            &["--repository", "/x"],
            &["--repository=/x"],
            &["-r", "/x"],
            &["-r/x"],
            &["-r=/x"],
            &["-R", "/x"],
            &["-m"],
            &["-h"],
            &["-V"],
        ] {
            let mut args = vec!["--snap", "out.png"];
            args.extend(spelling);
            args.push("--tree");
            let (own, rune) = split(&args);
            assert_eq!(own, spelling, "{spelling:?}");
            assert_eq!(rune, ["--snap", "out.png", "--tree"], "{spelling:?}");
        }

        // Not this app's: an unknown short flag, and a longer argument that only starts like one.
        let (own, rune) = split(&["-x", "-mx", "-hello", "-"]);
        assert!(own.is_empty(), "{own:?}");
        assert_eq!(rune, ["-x", "-mx", "-hello", "-"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_repo_path_reaches_the_selection_intact() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let path = OsString::from_vec(b"/work/caf\xe9".to_vec());
        let invocation = parse([OsString::from("--repo"), path.clone()]).unwrap();
        let repo = invocation.selection.repo.unwrap();
        assert_eq!(repo.as_os_str().as_bytes(), path.as_bytes());
    }

    #[test]
    fn help_and_version_are_answered_by_this_app() {
        for flag in ["--help", "-h"] {
            let err = parse_strs(&["--snap", "out.png", flag]).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::DisplayHelp, "{flag}");
        }
        for flag in ["--version", "-V"] {
            let err = parse_strs(&[flag]).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::DisplayVersion, "{flag}");
            assert_eq!(
                err.render().to_string(),
                format!("glintdiff-gui {}\n", glintdiff_core::app_version_with_sha())
            );
        }
    }

    #[test]
    fn help_lists_the_shared_switches_the_gui_switch_and_the_rune_flags() {
        let help = GuiCli::command().render_help().to_string();
        for needle in [
            "Usage: glintdiff-gui [OPTIONS] [RUNE FLAGS]",
            "--repo <PATH>",
            "--base <REF>",
            "--mode <MODE>",
            "--commit <REV>",
            "--theme <THEME>",
            "--mcp",
            "Headless tooling (passed to Rune, only in a build with its `tooling` feature):",
            "--snap <FILE.png>",
        ] {
            assert!(help.contains(needle), "{needle:?} missing from:\n{help}");
        }
    }

    #[test]
    fn the_mcp_server_takes_no_view() {
        let err = parse_strs(&["--view", "repo", "--mcp"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ArgumentConflict);
        assert!(
            err.render()
                .to_string()
                .contains("'--view <VIEW>' cannot be used with '--mcp'")
        );
    }
}
