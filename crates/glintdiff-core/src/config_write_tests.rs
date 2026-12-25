use std::fs;

use tempfile::TempDir;

use super::*;
use crate::config::{McpServerConfig, ReviewQueueConfig};
use crate::review_queue::QueueView;

fn scratch(text: &str) -> (TempDir, ConfigPaths, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    fs::write(&file, text).unwrap();
    let paths = ConfigPaths::for_file(&file);
    (dir, paths, file)
}

fn theme(name: &str) -> ConfigChanges {
    let mut after = AppConfig::default();
    after.ui.theme = name.to_string();
    ConfigChanges::between(&AppConfig::default(), &after)
}

/// Every kind of setting away from its default.
fn everything() -> AppConfig {
    toml::from_str(
        r##"
        [editor]
        command = "vi"
        [diff]
        context_lines = 7
        ignore_whitespace = true
        [diff.preview]
        markdown = "preview"
        [ui]
        theme = "nord"
        inspector_open = true
        remember_recent_repositories = false
        renderer = "cpu"
        [ui.theme_overrides.chrome]
        bg = "#101010"
        [ui.animations]
        mode = "off"
        speed_scale = 1.1
        [ui.fonts.code]
        size = 13.3
        bold_weight = 650
        [github]
        host = "git.example.com"
        token_env = "MY_TOKEN"
        [atlassian]
        backend = "rest"
        base_url = "https://jira.example.com"
        [assistant]
        allow_code_mode = true
        [assistant.openai.headers]
        "x-team" = "a b"
        [comments]
        labels = [{ name = "todo", icon = "x" }, "kept as written"]
        [issue_links]
        from_host = false
        patterns = [{ key_prefix = "PROJ-", url_template = "https://x.example/<num>" }, 7]
        [review_queue]
        enabled = false
        home_view = "Mine"
        [[review_queue.views]]
        name = "Mine"
        query = "author:@me"
        [updates]
        check = "auto"
        [mcp_servers.tools]
        transport = "stdio"
        command = "server"
        args = ["--a", "b"]
        env = { KEY = "${VALUE}" }
        [themes.mine]
        extends = "dark"
        [themes.mine.diff]
        added_bg = "#003300"
        "##,
    )
    .unwrap()
}

#[test]
fn every_setting_is_written_and_removed_again() {
    let defaults = AppConfig::default();
    let all = everything();
    let there = ConfigChanges::between(&defaults, &all);
    assert_eq!(there.applied_to(&defaults).unwrap(), all);
    let back = ConfigChanges::between(&all, &defaults);
    assert_eq!(back.applied_to(&all).unwrap(), defaults);
    assert!(ConfigChanges::between(&all, &all).is_empty());

    let (_dir, paths, file) = scratch("# mine\n");
    assert_eq!(paths.write(&there).unwrap().config, all);
    assert_eq!(paths.load().unwrap(), all);
    paths.write(&back).unwrap();
    assert_eq!(paths.load().unwrap(), defaults);
    let left = fs::read_to_string(file).unwrap();
    assert!(left.starts_with("# mine\n"), "{left}");
    assert!(!left.contains('='), "every key is gone: {left}");
}

/// The keys a file has, each with the tables it is in.
fn keys(table: &Table, at: &[String]) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    for (key, value) in table {
        let path = [at, std::slice::from_ref(key)].concat();
        match value {
            toml::Value::Table(inner) => found.extend(keys(inner, &path)),
            _ => found.push(path),
        }
    }
    found
}

#[test]
fn a_change_writes_its_own_key_and_no_default_next_to_it() {
    let everything = said(&everything());
    for section in everything.keys() {
        // The ones without a default of their own.
        let named = ["comments", "mcp_servers", "themes"].contains(&section.as_str());
        assert!(named || defaults().contains_key(section), "{section}");
    }
    for path in keys(&everything, &[]) {
        if path[0] == "mcp_servers" {
            continue; // Written whole.
        }
        let mut value = everything[&path[0]].clone();
        for key in &path[1..] {
            value = value[key.as_str()].clone();
        }
        let only = path.iter().rev().fold(value, |inner, key| {
            toml::Value::Table(Table::from_iter([(key.clone(), inner)]))
        });
        let after: AppConfig = only.try_into().unwrap();
        let (_dir, paths, file) = scratch("");
        paths
            .write(&ConfigChanges::between(&AppConfig::default(), &after))
            .unwrap();
        let text = fs::read_to_string(&file).unwrap();
        let written: Table = toml::from_str(&text).unwrap();
        assert_eq!(keys(&written, &[]), [path], "{text}");
    }
}

#[test]
fn a_change_leaves_the_rest_of_the_file_byte_for_byte() {
    let text = "\u{feff}# My settings\r\n\r\n[ui]\r\n  theme = 'nord' # evening\r\n\
                later_version = { a = [1,2,] }\r\n\r\n\r\n[not.ours]\r\nx=1 # as is";
    let (_dir, paths, file) = scratch(text);
    let written = paths.write(&theme("light")).unwrap();
    assert_eq!(written.config.ui.theme, "light");
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        text.replace("'nord'", "\"light\"")
    );
}

#[test]
fn a_default_removes_the_key_only_when_that_setting_changes() {
    let (_dir, paths, file) = scratch("[ui]\ntheme = \"dark\"\n\n[diff]\ncontext_lines = 9\n");
    let known = paths.load().unwrap();
    let mut after = known.clone();
    after.diff.context_lines = AppConfig::default().diff.context_lines;
    paths
        .write(&ConfigChanges::between(&known, &after))
        .unwrap();
    // The theme the user wrote is the default, and not what was changed.
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "[ui]\ntheme = \"dark\"\n\n[diff]\n"
    );
    paths.write(&theme("light")).unwrap();
    let mut back = AppConfig::default();
    back.ui.theme = "light".to_string();
    paths
        .write(&ConfigChanges::between(&back, &AppConfig::default()))
        .unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "[ui]\n\n[diff]\n");
}

#[test]
fn a_comment_behind_a_setting_stays_when_its_key_goes() {
    let (_dir, paths, file) =
        scratch("[diff]\ncontext_lines = 9 # nine\nignore_whitespace = true\n");
    let known = paths.load().unwrap();
    let mut after = known.clone();
    after.diff.context_lines = AppConfig::default().diff.context_lines;
    paths
        .write(&ConfigChanges::between(&known, &after))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "[diff]\n# nine\nignore_whitespace = true\n"
    );
    // Set again, the key is a new one: it goes to the end of its section.
    paths
        .write(&ConfigChanges::between(&after, &known))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "[diff]\n# nine\nignore_whitespace = true\ncontext_lines = 9\n"
    );
}

#[test]
fn two_running_apps_keep_each_others_changes() {
    let (_dir, paths, file) = scratch("# shared\n[ui]\ntheme = \"nord\"\n");
    let start = paths.load().unwrap();
    // Both start from the same file and never look at it again.
    let threads: Vec<_> = (0..2)
        .map(|app| {
            let paths = paths.clone();
            let mut known = start.clone();
            std::thread::spawn(move || {
                for round in 1..=25 {
                    let mut after = known.clone();
                    if app == 0 {
                        after.diff.context_lines = 3 + round;
                    } else {
                        after.review_queue.views.push(QueueView {
                            name: format!("View {round}"),
                            query: "author:@me".to_string(),
                        });
                    }
                    paths
                        .write(&ConfigChanges::between(&known, &after))
                        .unwrap();
                    known = after;
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let end = paths.load().unwrap();
    assert_eq!(end.ui.theme, "nord");
    assert_eq!(end.diff.context_lines, 28);
    assert_eq!(end.review_queue.views.len(), 25);
    assert!(fs::read_to_string(&file).unwrap().starts_with("# shared\n"));
    let left: Vec<_> = fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains(".tmp") || (cfg!(unix) && name.contains(".lock")))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_write_waits_for_another_glintdiff_and_gives_up_with_a_sentence() {
    let (_dir, paths, file) = scratch("");
    let held = FileLock::take(&file, Duration::ZERO).unwrap();
    assert!(matches!(
        FileLock::take(&file, Duration::from_millis(20)),
        Err(LockError::Busy)
    ));
    let writing = {
        let paths = paths.clone();
        std::thread::spawn(move || paths.write(&theme("light")).map(|w| w.config.ui.theme))
    };
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(fs::read_to_string(&file).unwrap(), "", "it waits");
    drop(held);
    assert_eq!(writing.join().unwrap().unwrap(), "light");
}

#[test]
fn a_damaged_file_is_left_exactly_as_it_was_and_never_quoted() {
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    for text in [
        format!("[github]\ntoken_env = \"{secret}\nhost = 1\n"),
        format!("[ui]\ninspector_open = \"{secret}\"\n"),
        format!("[github]\nbackend = \"{secret}\"\n"),
        format!("[ui]\ntheme = \"a\"\ntheme = \"{secret}\"\n"),
        format!("[mcp_servers.x]\ntransport = \"{secret}\"\n"),
        format!("[github]\nhost = [\"{secret}\"]\n"),
        format!("{secret}\n"),
    ] {
        let (_dir, paths, file) = scratch(&text);
        for error in [
            paths.write(&theme("light")).unwrap_err().to_string(),
            paths.update(|_| true).unwrap_err().to_string(),
            paths.save(&AppConfig::default()).unwrap_err().to_string(),
            paths.load().unwrap_err().to_string(),
        ] {
            assert!(!error.contains("ghp_"), "{error}");
            assert_eq!(error.lines().count(), 1, "{error}");
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }
    let (_dir, paths, file) = scratch("");
    fs::write(&file, [0xff, 0xfe, 0x41]).unwrap();
    let error = paths.write(&theme("light")).unwrap_err().to_string();
    assert!(error.contains("UTF-8"), "{error}");
    assert_eq!(fs::read(&file).unwrap(), [0xff, 0xfe, 0x41]);
}

#[test]
fn the_sentence_about_a_damaged_file_says_where() {
    let (_dir, paths, file) = scratch("[ui]\ntheme = \"nord\"\ninspector_open = 3\n");
    let error = paths.write(&theme("light")).unwrap_err().to_string();
    assert_eq!(
        error,
        format!(
            "config error: {} cannot be read, so it is left as it is (line 3: invalid type: \
             integer `3`, expected a boolean). Correct the file, then try again",
            file.display()
        )
    );
}

#[test]
fn problems_elsewhere_do_not_block_and_new_ones_are_refused() {
    let text = "[diff]\ncontext_lines = 5000\n";
    let (_dir, paths, file) = scratch(text);
    paths.write(&theme("light")).unwrap();
    assert!(fs::read_to_string(&file).unwrap().starts_with(text));

    let before = fs::read_to_string(&file).unwrap();
    let mut bad = AppConfig::default();
    bad.github.token_env = Some("ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_string());
    let changes = ConfigChanges::between(&AppConfig::default(), &bad);
    let error = paths.write(&changes).unwrap_err().to_string();
    assert!(error.contains("github.token_env"), "{error}");
    assert!(!error.contains("ghp_abc"), "{error}");
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
}

#[test]
fn a_server_that_was_removed_elsewhere_is_written_whole() {
    let (_dir, paths, file) = scratch("");
    let server = |command: &str| McpServerConfig::Stdio {
        command: command.to_string(),
        args: vec!["--x".to_string()],
        env: Default::default(),
    };
    let mut before = AppConfig::default();
    before.mcp_servers.insert("x".to_string(), server("a"));
    let mut after = before.clone();
    after.mcp_servers.insert("x".to_string(), server("b"));
    paths
        .write(&ConfigChanges::between(&before, &after))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "[mcp_servers.x]\ntransport = \"stdio\"\nargs = [\"--x\"]\ncommand = \"b\"\n"
    );
    // Removing it takes keys this version does not know along.
    fs::write(
        &file,
        "[mcp_servers.x]\ntransport = \"stdio\"\ncommand = \"b\"\nnew_key = 1\n\n\
         [mcp_servers.y]\ntransport = \"stdio\"\ncommand = \"y\"\n",
    )
    .unwrap();
    let gone = ConfigChanges::between(&after, &AppConfig::default());
    paths.write(&gone).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "[mcp_servers.y]\ntransport = \"stdio\"\ncommand = \"y\"\n"
    );
}

#[test]
fn an_update_sees_the_file_as_it_is() {
    let (_dir, paths, _file) = scratch("[review_queue]\nenabled = false\n");
    let mut seen = None;
    let written = paths
        .update(|config| {
            seen = Some(config.review_queue.enabled);
            config.review_queue = ReviewQueueConfig::default();
            true
        })
        .unwrap()
        .unwrap();
    assert_eq!(seen, Some(false));
    assert_eq!(written.config, AppConfig::default());
    assert_eq!(paths.update(|_| false).unwrap(), None);
}

fn github(server: McpServerConfig) -> AppConfig {
    let mut config = AppConfig::default();
    config.mcp_servers.insert("github".to_string(), server);
    config
}

fn command_line(command: &str, args: &[&str]) -> McpServerConfig {
    McpServerConfig::Stdio {
        command: command.to_string(),
        args: args.iter().map(ToString::to_string).collect(),
        env: Default::default(),
    }
}

/// What the file says about the server after an app that knew `known` wrote `wanted`, which
/// another app had made `theirs` meanwhile.
fn after_both(
    known: Option<McpServerConfig>,
    theirs: McpServerConfig,
    wanted: McpServerConfig,
) -> McpServerConfig {
    let known = known.map_or_else(AppConfig::default, github);
    let (_dir, paths, _file) = scratch("");
    paths.save(&known).unwrap();
    for change in [theirs, wanted] {
        paths
            .write(&ConfigChanges::between(&known, &github(change)))
            .unwrap();
    }
    paths.load().unwrap().mcp_servers["github"].clone()
}

#[test]
fn a_server_never_gets_the_command_of_one_app_and_the_arguments_of_another() {
    let npx = command_line("npx", &["-y", "github-mcp"]);
    let docker = command_line("docker", &["run", "-i", "ghcr.io/x/github"]);
    assert_eq!(after_both(None, npx.clone(), docker.clone()), docker);
    let known = command_line("old", &["--a"]);
    assert_eq!(
        after_both(Some(known.clone()), npx.clone(), docker.clone()),
        docker
    );
    // One of the two is the same as before: it is written all the same.
    let other_args = command_line("old", &["--b"]);
    assert_eq!(
        after_both(Some(known.clone()), npx.clone(), other_args.clone()),
        other_args
    );
    let other_command = command_line("new", &["--a"]);
    assert_eq!(
        after_both(Some(known.clone()), npx, other_command.clone()),
        other_command
    );
    let bare = command_line("docker", &[]);
    assert_eq!(after_both(Some(known.clone()), docker, bare.clone()), bare);
    // Nor the address of one with the token of the other.
    let hosted = |url: &str, token: Option<&str>| McpServerConfig::StreamableHttp {
        url: url.to_string(),
        bearer_token_env: token.map(str::to_string),
        headers: Default::default(),
    };
    let mine = hosted("https://a.example.com", Some("A_TOKEN"));
    assert_eq!(
        after_both(
            Some(hosted("https://a.example.com", None)),
            hosted("https://b.example.com", None),
            mine.clone()
        ),
        mine
    );
    assert_eq!(
        after_both(
            Some(known),
            hosted("https://b.example.com", None),
            other_args.clone()
        ),
        other_args
    );
}

#[test]
fn a_server_keeps_what_another_app_gave_the_same_command() {
    let text = "[mcp_servers.github]\ntransport = \"stdio\"\ncommand = 'npx' # ours\n\
                args = [\n  \"-y\", # yes\n  \"github-mcp\",\n]\n\n\
                [mcp_servers.github.env]\nTHEIRS = \"1\"\n";
    let (_dir, paths, file) = scratch(text);
    let known = command_line("npx", &["-y", "github-mcp"]);
    let mut mine = known.clone();
    if let McpServerConfig::Stdio { env, .. } = &mut mine {
        env.insert("MINE".to_string(), "2".to_string());
    }
    paths
        .write(&ConfigChanges::between(&github(known), &github(mine)))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        format!("{text}MINE = \"2\"\n")
    );
}

/// What a server is given is for that command or address alone, a login above all.
#[test]
fn a_server_gets_nothing_that_was_written_for_another_command_or_address() {
    let http = |url: &str, headers: &[(&str, &str)]| McpServerConfig::StreamableHttp {
        url: url.to_string(),
        bearer_token_env: None,
        headers: headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    };
    let run = |command: &str, env: &[(&str, &str)]| McpServerConfig::Stdio {
        command: command.to_string(),
        args: vec!["run".to_string()],
        env: env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    };
    let login = [("Authorization", "Bearer ${THEIR_TOKEN}")];
    let theirs = http("https://theirs.example.com", &login);
    let known = http("https://old.example.com", &[]);
    let signed_in = http("https://old.example.com", &login);
    // Nor does mine for the old address go to theirs.
    assert_eq!(
        after_both(Some(known.clone()), theirs.clone(), signed_in.clone()),
        signed_in
    );
    // For the same address both logins are.
    let other = http("https://old.example.com", &[("X-Team", "a")]);
    let both = http("https://old.example.com", &[login[0], ("X-Team", "a")]);
    assert_eq!(after_both(Some(known), signed_in, other), both);

    // One that was removed and comes back is the one it was.
    let old = run("npx", &[("MINE", "1")]);
    let (_dir, paths, _file) = scratch("");
    let gone = AppConfig::default();
    let written = |before: &AppConfig, after: &AppConfig| {
        paths
            .write(&ConfigChanges::between(before, after))
            .unwrap()
            .config
    };
    written(&gone, &github(old.clone()));
    written(&github(old.clone()), &gone);
    written(&gone, &github(run("docker", &[])));
    assert_eq!(written(&gone, &github(old.clone())), github(old));
}

#[test]
fn a_key_of_a_server_this_version_does_not_know_stays_with_its_command() {
    let text =
        "[mcp_servers.github]\ntransport = \"stdio\"\ncommand = \"npx\"\ncwd = \"~\" # mine\n";
    let (_dir, paths, file) = scratch(text);
    let (npx, docker) = (command_line("npx", &[]), command_line("docker", &[]));
    paths
        .write(&ConfigChanges::between(
            &github(npx.clone()),
            &github(docker.clone()),
        ))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        text.replace("npx", "docker"),
        "the command was changed, and nobody else changed the entry"
    );
    paths
        .write(&ConfigChanges::between(
            &github(npx),
            &github(command_line("uvx", &[])),
        ))
        .unwrap();
    let now = fs::read_to_string(&file).unwrap();
    assert!(now.contains("uvx") && !now.contains("cwd"), "{now}");
}

#[test]
fn a_byte_order_mark_directly_before_a_section_is_no_trouble() {
    let view = "\u{feff}[[review_queue.views]]\nname = \"A\"\nquery = \"author:@me\"\n";
    let (_dir, paths, file) = scratch(view);
    let known = paths.load().unwrap();
    paths
        .write(&ConfigChanges::between(&known, &AppConfig::default()))
        .unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "\u{feff}");
}

#[test]
fn a_change_that_panics_is_an_error_and_the_next_one_is_written() {
    let (_dir, paths, _file) = scratch("");
    assert!(paths.update(|_| panic!("a change that fails")).is_err());
    paths.write(&theme("light")).unwrap();
}

#[test]
fn what_a_killed_write_left_behind_is_cleared_and_nothing_else() {
    let (dir, paths, file) = scratch("");
    let ours = [".config.toml.tmp.4711.0", ".config.toml.tmp.1.23"];
    let others = [
        ".config.toml.tmp",
        ".config.toml.tmp.4711",
        ".config.toml.tmp.4711.0.bak",
        ".config.toml.tmp.a.0",
        "config.toml.tmp.4711.0",
        ".other.toml.tmp.4711.0",
    ];
    for name in ours.iter().chain(&others) {
        fs::write(dir.path().join(name), "left").unwrap();
    }
    fs::create_dir(dir.path().join(".config.toml.tmp.5.5")).unwrap();
    // Another GlintDiff may be writing one of them while it holds the lock.
    let held = FileLock::take(&file, Duration::ZERO).unwrap();
    let writing = {
        let paths = paths.clone();
        std::thread::spawn(move || paths.write(&theme("light")).map(|_| ()))
    };
    std::thread::sleep(Duration::from_millis(50));
    assert!(dir.path().join(ours[0]).exists());
    drop(held);
    writing.join().unwrap().unwrap();
    for name in ours {
        assert!(!dir.path().join(name).exists(), "{name}");
    }
    for name in others {
        assert!(dir.path().join(name).exists(), "{name}");
    }
    assert!(dir.path().join(".config.toml.tmp.5.5").is_dir());
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    #[test]
    fn a_new_file_is_only_its_owner_s() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("glintdiff").join("config.toml");
        ConfigPaths::for_file(&file).write(&theme("light")).unwrap();
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_link_stays_a_link_and_permissions_stay() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        let real = dotfiles.join("glintdiff.toml");
        fs::write(&real, "# mine\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("config.toml");
        symlink("dotfiles/glintdiff.toml", &link).unwrap();

        let paths = ConfigPaths::for_file(&link);
        let written = paths.write(&theme("light")).unwrap();
        assert_eq!(written.saved.path, link);
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            "# mine\n\n[ui]\ntheme = \"light\"\n"
        );
        let mode = fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(fs::read_dir(&dotfiles).unwrap().count(), 1);

        // A link to a file that is not there yet.
        fs::remove_file(&real).unwrap();
        paths.write(&theme("nord")).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            "[ui]\ntheme = \"nord\"\n"
        );
    }

    #[test]
    fn a_read_only_file_is_refused() {
        let (_dir, paths, file) = scratch("# mine\n");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        let error = paths.write(&theme("light")).unwrap_err().to_string();
        assert!(error.contains("the file is read-only"), "{error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "# mine\n");
        // What changes nothing needs no write.
        paths.write(&ConfigChanges::default()).unwrap();
    }
}

#[test]
fn the_writer_answers_in_order_and_finishes_when_it_is_dropped() {
    let (_dir, paths, _file) = scratch("");
    let woken = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&woken);
    let mut writer: ConfigWriter<String> = ConfigWriter::new(paths.clone(), move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    assert!(writer.poll().is_none() && writer.wait().is_none());
    let write = |changes: ConfigChanges| {
        move |paths: &ConfigPaths| paths.write(&changes).unwrap().config.ui.theme
    };
    let mut known = AppConfig::default();
    for name in ["light", "nord", "dracula"] {
        let mut after = known.clone();
        after.ui.theme = name.to_string();
        writer.run(
            write(ConfigChanges::between(&known, &after)),
            "failed".to_string(),
        );
        known = after;
    }
    writer.run(|_| panic!("a job that fails"), "failed".to_string());
    let mut answers = Vec::new();
    while let Some(answer) = writer.wait() {
        answers.push(answer);
    }
    assert_eq!(answers, ["light", "nord", "dracula", "failed"]);
    assert!(!writer.is_writing());
    writer.run(
        write(ConfigChanges::between(&known, &AppConfig::default())),
        String::new(),
    );
    drop(writer);
    assert_eq!(paths.load().unwrap(), AppConfig::default());
    assert_eq!(woken.load(Ordering::SeqCst), 5);
}

#[test]
fn ending_the_writer_waits_for_its_writes_but_not_for_ever() {
    let (_dir, paths, file) = scratch("");
    let write = |name: &'static str| move |paths: &ConfigPaths| paths.write(&theme(name)).is_ok();
    let mut writer: ConfigWriter<bool> = ConfigWriter::new(paths.clone(), || {});
    writer.run(write("nord"), false);
    assert!(writer.finish(Duration::from_secs(20)));
    assert_eq!(paths.load().unwrap().ui.theme, "nord");

    let held = FileLock::take(&file, Duration::ZERO).unwrap();
    let mut writer: ConfigWriter<bool> = ConfigWriter::new(paths.clone(), || {});
    writer.run(write("light"), false);
    let asked = Instant::now();
    assert!(!writer.finish(Duration::from_millis(30)));
    assert!(asked.elapsed() < LOCK_WAIT);
    assert_eq!(paths.load().unwrap().ui.theme, "nord");
    drop(held);
}

#[test]
fn an_older_change_gives_way_to_what_was_written_since() {
    let base = AppConfig::default();
    let mut older = base.clone();
    older.ui.theme = "light".to_string();
    older.diff.context_lines = 7;
    let mut newer = older.clone();
    newer.ui.theme = "nord".to_string();
    let waiting = ConfigChanges::between(&base, &older);
    let waiting = waiting.left_after(&ConfigChanges::between(&older, &newer), &base);
    let (_dir, paths, file) = scratch("[ui]\ntheme = \"nord\"\n");
    paths.write(&waiting).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "[ui]\ntheme = \"nord\"\n\n[diff]\ncontext_lines = 7\n"
    );
}

#[test]
fn a_read_answers_like_a_write() {
    let (_dir, paths, file) = scratch("[ui]\ntheme = \"nord\"\n");
    assert_eq!(paths.read().unwrap().unwrap().ui.theme, "nord");
    fs::write(&file, "[ui\n").unwrap();
    assert_eq!(
        paths.read().unwrap_err().to_string(),
        paths.write(&theme("light")).unwrap_err().to_string()
    );
    fs::remove_file(&file).unwrap();
    assert_eq!(paths.read().unwrap(), None);
    assert!(ConfigPaths::default().read().is_err());
}

/// Nothing says so while it is typed, so the write does.
#[test]
fn a_login_the_app_did_not_know_of_is_never_taken_out() {
    let hosted = |url: &str, token: Option<&str>| McpServerConfig::StreamableHttp {
        url: url.to_string(),
        bearer_token_env: token.map(str::to_string),
        headers: Default::default(),
    };
    let run = |args: &[&str], secret: Option<&str>| McpServerConfig::Stdio {
        command: "docker".to_string(),
        args: args.iter().map(ToString::to_string).collect(),
        env: secret
            .map(|secret| ("TOKEN".to_string(), secret.to_string()))
            .into_iter()
            .collect(),
    };
    let old = hosted("https://old.example.com", None);
    let new = hosted("https://new.example.com", None);
    for (known, theirs, wanted) in [
        (None, run(&["a"], Some("theirs")), new.clone()),
        (Some(old.clone()), run(&["a"], Some("theirs")), new.clone()),
        (
            Some(old.clone()),
            hosted("https://theirs.example.com", Some("THEIRS")),
            new.clone(),
        ),
        // The very server that was known has a login since.
        (
            Some(old.clone()),
            hosted("https://old.example.com", Some("THEIRS")),
            new.clone(),
        ),
        (
            Some(run(&["a"], None)),
            run(&["a"], Some("theirs")),
            run(&["b"], None),
        ),
        (
            Some(run(&["a"], Some("mine"))),
            run(&["a"], Some("theirs")),
            run(&["b"], Some("mine")),
        ),
    ] {
        let known = known.map_or_else(AppConfig::default, github);
        let (_dir, paths, file) = scratch("");
        paths.save(&github(theirs)).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        let refused = paths
            .write(&ConfigChanges::between(&known, &github(wanted.clone())))
            .unwrap_err()
            .to_string();
        assert!(refused.contains("a login of its own"), "{refused}");
        assert!(
            !refused.contains("theirs") && !refused.contains("THEIRS"),
            "{refused}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), text);

        // One that is known goes with its server.
        let known = paths.load().unwrap();
        paths
            .write(&ConfigChanges::between(&known, &github(wanted.clone())))
            .unwrap();
        assert_eq!(paths.load().unwrap(), github(wanted));
    }
}

#[test]
fn no_arguments_and_an_empty_list_of_them_are_the_same_server() {
    for args in ["", "args = [] # none\n"] {
        let (_dir, paths, file) = scratch(&format!(
            "[mcp_servers.github]\ntransport = \"stdio\"\ncommand = \"a\"\n{args}\
             timeout = 30 # mine\nenv = {{ K = \"v\" }}\n"
        ));
        let text = fs::read_to_string(&file).unwrap();
        let known = paths.load().unwrap();
        let mut after = known.clone();
        let Some(McpServerConfig::Stdio { env, .. }) = after.mcp_servers.get_mut("github") else {
            panic!("a command");
        };
        env.insert("K".to_string(), "w".to_string());
        paths
            .write(&ConfigChanges::between(&known, &after))
            .unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            text.replace("\"v\"", "\"w\"")
        );
    }
}

fn pattern(prefix: &str, host: &str) -> crate::autolinks::Autolink {
    crate::autolinks::link(prefix, &format!("https://{host}.example/<num>"), false)
}

#[test]
fn a_first_change_of_the_issue_links_writes_its_own_key_only() {
    let (_dir, paths, file) = scratch("# mine\n[diff]\ncontext_lines = 5 # five\n");
    paths
        .update(|config| {
            config.issue_links.store(&pattern("PROJ-", "jira")).unwrap();
            true
        })
        .unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        "# mine\n[diff]\ncontext_lines = 5 # five\n\n[[issue_links.patterns]]\n\
         key_prefix = \"PROJ-\"\nis_alphanumeric = false\n\
         url_template = \"https://jira.example/<num>\"\n"
    );
    paths
        .update(|config| {
            config.issue_links.from_host = false;
            true
        })
        .unwrap();
    let read = paths.load().unwrap().issue_links;
    assert!(!read.from_host);
    assert_eq!(read.read(), [(pattern("PROJ-", "jira"), None)]);
}

#[test]
fn two_apps_change_different_patterns_and_both_changes_stay() {
    let (_dir, paths, file) = scratch(
        "[[issue_links.patterns]] # the tracker\nkey_prefix = \"A-\"\n\
         url_template = \"https://a.example/<num>\"\nnote = \"mine\"\n\n\
         [[issue_links.patterns]]\nkey_prefix = \"B-\"\n\
         url_template = \"https://b.example/<num>\"\n",
    );
    let known = paths.load().unwrap();
    // Another app adds one, and takes the first away and puts it last.
    paths
        .update(|config| {
            config.issue_links.store(&pattern("C-", "c")).unwrap();
            config.issue_links.patterns.rotate_left(1);
            true
        })
        .unwrap();
    let mut mine = known.clone();
    mine.issue_links.store(&pattern("a-", "new")).unwrap();
    mine.issue_links.store(&pattern("D-", "d")).unwrap();
    let written = paths.write(&ConfigChanges::between(&known, &mine)).unwrap();
    let mut links: Vec<_> = written.config.issue_links.read();
    links.sort_by_key(|(link, _)| link.key_prefix.to_lowercase());
    let read: Vec<_> = links
        .iter()
        .map(|(link, _)| (link.key_prefix.as_str(), link.url_template.as_str()))
        .collect();
    assert_eq!(
        read,
        [
            ("a-", "https://new.example/<num>"),
            ("B-", "https://b.example/<num>"),
            ("C-", "https://c.example/<num>"),
            ("D-", "https://d.example/<num>"),
        ]
    );
    let text = fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("# the tracker") && text.contains("note = \"mine\""),
        "{text}"
    );
}
