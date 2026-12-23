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

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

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
fn an_older_change_gives_way_to_what_was_written_since() {
    let base = AppConfig::default();
    let mut older = base.clone();
    older.ui.theme = "light".to_string();
    older.diff.context_lines = 7;
    let mut newer = older.clone();
    newer.ui.theme = "nord".to_string();
    let mut waiting = ConfigChanges::between(&base, &older);
    waiting.give_way_to(&ConfigChanges::between(&older, &newer));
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
