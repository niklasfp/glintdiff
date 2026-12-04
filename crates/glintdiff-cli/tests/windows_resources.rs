//! The Windows resource script both build scripts generate (`packaging/windows/resources.rs`).
//! It is plain text, so its content is checked here on every platform; only a Windows build
//! compiles it into the executables.

// `prepare` is the build scripts' entry point and reads Cargo's build-script environment.
#[allow(dead_code)]
#[path = "../../../packaging/windows/resources.rs"]
mod resources;

use resources::{ExeResources, app_version, is_prerelease, numeric_version, render_rc};

fn cli(version: &str) -> String {
    render_rc(&ExeResources {
        icon_path: r"C:\src\glintdiff\crates\glintdiff-cli\../../assets/glintdiff-icon.ico",
        exe_name: "glintdiff.exe",
        description: "GlintDiff CLI",
        version,
    })
}

/// The string values of the `StringFileInfo` block, in file order.
fn string_values(rc: &str) -> Vec<(String, String)> {
    rc.lines()
        .filter_map(|line| line.trim().strip_prefix("VALUE \""))
        .filter_map(|rest| rest.split_once("\", \""))
        .map(|(name, text)| {
            (
                name.to_string(),
                text.strip_suffix('"').unwrap_or(text).to_string(),
            )
        })
        .collect()
}

#[test]
fn release_version_wins_over_the_crate_version_like_app_version() {
    assert_eq!(app_version(Some("0.1.0-alpha.1"), "0.1.0"), "0.1.0-alpha.1");
    assert_eq!(app_version(Some(""), "0.1.0"), "0.1.0");
    assert_eq!(app_version(None, "0.1.0"), "0.1.0");
    // What the build script resolves is what `--version` prints in this build.
    assert_eq!(
        app_version(option_env!("GLINTDIFF_VERSION"), env!("CARGO_PKG_VERSION")),
        glintdiff_core::APP_VERSION
    );
}

#[test]
fn numeric_version_is_major_minor_patch_and_zero() {
    assert_eq!(numeric_version("0.1.0"), Some([0, 1, 0, 0]));
    assert_eq!(numeric_version("12.34.56"), Some([12, 34, 56, 0]));
    assert_eq!(numeric_version("0.1.0-alpha.1"), Some([0, 1, 0, 0]));
    assert_eq!(numeric_version("1.2.3-rc.1+build.7"), Some([1, 2, 3, 0]));
    assert_eq!(numeric_version("1.2.3+build.7"), Some([1, 2, 3, 0]));
    assert_eq!(numeric_version("65535.0.0"), Some([65535, 0, 0, 0]));
}

#[test]
fn numeric_version_rejects_what_windows_cannot_store() {
    for version in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "1.x.3",
        "1..3",
        "v1.2.3",
        "65536.0.0",
        "1.-2.3",
        "+1.2.3",
    ] {
        assert_eq!(numeric_version(version), None, "{version:?}");
    }
}

#[test]
fn prerelease_versions_are_flagged() {
    assert!(is_prerelease("0.1.0-alpha.1"));
    assert!(is_prerelease("1.0.0-rc.1+build.7"));
    assert!(!is_prerelease("0.1.0"));
    assert!(!is_prerelease("1.0.0+build-7"));
    assert!(cli("0.1.0-alpha.1").contains("\nFILEFLAGS 0x2L\n"));
    assert!(cli("0.1.0").contains("\nFILEFLAGS 0x0L\n"));
}

#[test]
fn script_embeds_the_icon_as_resource_one() {
    let rc = cli("0.1.0");
    assert!(
        rc.contains(
            "\n1 ICON \"C:/src/glintdiff/crates/glintdiff-cli/../../assets/glintdiff-icon.ico\"\n"
        ),
        "{rc}"
    );
}

#[test]
fn script_carries_the_version_information_explorer_shows() {
    let rc = cli("0.1.0-alpha.1");
    assert!(rc.contains("\nFILEVERSION 0,1,0,0\n"), "{rc}");
    assert!(rc.contains("\nPRODUCTVERSION 0,1,0,0\n"), "{rc}");
    let expected = [
        ("CompanyName", "GlintDiff Contributors"),
        ("FileDescription", "GlintDiff CLI"),
        ("FileVersion", "0.1.0-alpha.1"),
        ("InternalName", "glintdiff"),
        (
            "LegalCopyright",
            "Copyright (c) 2026 GlintDiff Contributors",
        ),
        ("OriginalFilename", "glintdiff.exe"),
        ("ProductName", "GlintDiff"),
        ("ProductVersion", "0.1.0-alpha.1"),
    ]
    .map(|(name, text)| (name.to_string(), text.to_string()));
    assert_eq!(string_values(&rc), expected);
}

#[test]
fn copyright_matches_the_license_file() {
    let license = include_str!("../../../LICENSE");
    assert!(
        license
            .lines()
            .any(|line| line == resources::LEGAL_COPYRIGHT),
        "LICENSE has no line `{}`",
        resources::LEGAL_COPYRIGHT
    );
}

#[test]
fn unparseable_version_keeps_its_text_and_zeroes_the_numbers() {
    let rc = cli("nightly");
    assert!(rc.contains("\nFILEVERSION 0,0,0,0\n"), "{rc}");
    assert!(
        rc.contains("VALUE \"ProductVersion\", \"nightly\"\n"),
        "{rc}"
    );
}

#[test]
fn quotes_and_backslashes_cannot_break_out_of_a_string() {
    let rc = render_rc(&ExeResources {
        icon_path: "icon.ico",
        exe_name: "glintdiff.exe",
        description: "Say \"hi\" \\ bye\nnext",
        version: "0.1.0",
    });
    assert!(
        rc.contains("VALUE \"FileDescription\", \"Say \"\"hi\"\" \\\\ bye next\"\n"),
        "{rc}"
    );
}
