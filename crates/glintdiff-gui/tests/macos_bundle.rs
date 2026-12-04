//! Runs `packaging/macos/package.sh` on the real `glintdiff-gui` binary and checks the app bundle
//! and the archive it writes. macOS only: the script uses `sips`, `iconutil`, `plutil`,
//! `codesign` and `ditto`, which ship with macOS.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_glintdiff-gui");

/// Runs the packaging script on the test binary, which reports `glintdiff_core::APP_VERSION`.
fn package(out: &Path, version: &str) -> Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/macos/package.sh");
    Command::new(script)
        .args(["--binary", BIN, "--out"])
        .arg(out)
        .env("GLINTDIFF_VERSION", version)
        .output()
        .expect("run packaging/macos/package.sh")
}

fn run(program: &str, args: &[&str], last: &Path) -> Output {
    Command::new(program)
        .args(args)
        .arg(last)
        .output()
        .unwrap_or_else(|e| panic!("run {program}: {e}"))
}

fn plist_value(plist: &Path, key: &str) -> String {
    let out = run("plutil", &["-extract", key, "raw"], plist);
    assert!(
        out.status.success(),
        "{key} missing from {}",
        plist.display()
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn package_script_builds_a_signed_bundle_that_survives_the_zip() {
    let version = glintdiff_core::APP_VERSION;
    let out = tempfile::tempdir().unwrap();
    let result = package(out.path(), version);
    assert!(
        result.status.success(),
        "package.sh failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // The script prints what it wrote: the bundle, then the archive named after version and target.
    let printed: Vec<PathBuf> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(PathBuf::from)
        .collect();
    let [app, archive] = printed.as_slice() else {
        panic!("expected the bundle and the archive, got {printed:?}");
    };
    assert_eq!(app, &out.path().join("GlintDiff.app"));
    let archive_name = archive.file_name().unwrap().to_str().unwrap();
    assert!(
        archive_name.starts_with(&format!("glintdiff-gui-v{version}-"))
            && archive_name.ends_with("-apple-darwin.zip"),
        "{archive_name}"
    );

    // What a user gets is the unzipped archive, so that is what is checked.
    let unzipped = tempfile::tempdir().unwrap();
    let unzip = Command::new("ditto")
        .args(["-x", "-k"])
        .arg(archive)
        .arg(unzipped.path())
        .output()
        .expect("run ditto");
    assert!(unzip.status.success());
    let app = unzipped.path().join("GlintDiff.app");

    let verify = run("codesign", &["--verify", "--deep", "--strict"], &app);
    assert!(
        verify.status.success(),
        "signature lost in the zip: {}",
        String::from_utf8_lossy(&verify.stderr)
    );

    let plist = app.join("Contents/Info.plist");
    assert_eq!(plist_value(&plist, "CFBundleShortVersionString"), version);
    assert_eq!(
        plist_value(&plist, "CFBundleVersion"),
        version.split('-').next().unwrap()
    );
    assert_eq!(
        plist_value(&plist, "CFBundleIdentifier"),
        "dev.niklasfp.glintdiff"
    );

    // The bundled executable is the one that was packaged and still reports the bundle's version.
    let executable = app
        .join("Contents/MacOS")
        .join(plist_value(&plist, "CFBundleExecutable"));
    let reported = Command::new(&executable)
        .arg("--version")
        .output()
        .expect("run the bundled executable");
    assert_eq!(
        String::from_utf8(reported.stdout).unwrap().trim(),
        format!("glintdiff-gui {}", glintdiff_core::app_version_with_sha())
    );

    // The icon file the plist names is a real `.icns`.
    let icon = app
        .join("Contents/Resources")
        .join(format!("{}.icns", plist_value(&plist, "CFBundleIconFile")));
    let icon = std::fs::read(&icon).unwrap_or_else(|e| panic!("read {}: {e}", icon.display()));
    assert!(icon.starts_with(b"icns"));
    assert!(app.join("Contents/Resources/LICENSE").is_file());
}

#[test]
fn package_script_refuses_a_version_the_binary_does_not_report() {
    let out = tempfile::tempdir().unwrap();
    let result = package(out.path(), "999.0.0");
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("reports version") && stderr.contains("expected '999.0.0'"),
        "{stderr}"
    );
    // Nothing is written for a bundle that would claim the wrong version.
    assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
}
