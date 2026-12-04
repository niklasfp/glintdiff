//! Windows resources for the GlintDiff executables: the app icon as icon resource 1 and a
//! `VERSIONINFO` block, written as a resource script (`.rc`).
//!
//! `glintdiff-cli` and `glintdiff-gui` live in separate Cargo workspaces, so both build scripts
//! include this file by path instead of depending on a shared crate. It uses only `std`; each
//! build script compiles the generated script itself.

use std::env;
use std::fs;
use std::path::PathBuf;

/// Resource id of the app icon. Explorer shows the lowest-numbered icon of an executable, and the
/// GUI loads its window and taskbar icon from this id.
pub const ICON_RESOURCE_ID: u16 = 1;

pub const PRODUCT_NAME: &str = "GlintDiff";
pub const COMPANY_NAME: &str = "GlintDiff Contributors";
/// The copyright line of `LICENSE`.
pub const LEGAL_COPYRIGHT: &str = "Copyright (c) 2026 GlintDiff Contributors";

/// What one executable's resource script says.
pub struct ExeResources<'a> {
    /// Path of the `.ico` file to embed.
    pub icon_path: &'a str,
    /// File name of the executable, such as `glintdiff.exe`.
    pub exe_name: &'a str,
    /// The description Explorer and Task Manager show in place of the file name.
    pub description: &'a str,
    /// Full version, including any prerelease suffix, such as `0.1.0-alpha.1`.
    pub version: &'a str,
}

/// The version an executable reports: `GLINTDIFF_VERSION` when it is set and not empty, else the
/// crate version. This is the rule behind `glintdiff_core::APP_VERSION`, so the resource agrees
/// with `--version`.
pub fn app_version<'a>(release_version: Option<&'a str>, crate_version: &'a str) -> &'a str {
    match release_version {
        Some(version) if !version.is_empty() => version,
        _ => crate_version,
    }
}

/// The four integers Windows takes for `FILEVERSION` and `PRODUCTVERSION`: `MAJOR.MINOR.PATCH`
/// followed by `0`. A prerelease suffix or build metadata has no numeric form and is dropped, so
/// `0.1.0-alpha.1` gives `[0, 1, 0, 0]`. `None` when the version is not three dot-separated
/// numbers that each fit 16 bits.
pub fn numeric_version(version: &str) -> Option<[u16; 4]> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut numbers = [0u16; 4];
    for slot in numbers.iter_mut().take(3) {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

/// Whether `version` has a SemVer prerelease suffix, as `0.1.0-alpha.1` does. Build metadata
/// after `+` is not one.
pub fn is_prerelease(version: &str) -> bool {
    version.split('+').next().is_some_and(|v| v.contains('-'))
}

/// The resource script for one executable.
pub fn render_rc(exe: &ExeResources<'_>) -> String {
    let [major, minor, patch, build] = numeric_version(exe.version).unwrap_or_default();
    let internal_name = exe.exe_name.strip_suffix(".exe").unwrap_or(exe.exe_name);
    // Resource compilers take forward slashes in file names, which need no escaping.
    let icon_path = exe.icon_path.replace('\\', "/");
    let value =
        |name: &str, text: &str| format!("      VALUE \"{name}\", \"{}\"\n", rc_string(text));

    let mut rc = String::new();
    // The script is UTF-8, so a non-ASCII checkout path still names the icon file.
    rc.push_str("#pragma code_page(65001)\n\n");
    rc.push_str(&format!(
        "{ICON_RESOURCE_ID} ICON \"{}\"\n\n",
        rc_string(&icon_path)
    ));
    rc.push_str("1 VERSIONINFO\n");
    rc.push_str(&format!("FILEVERSION {major},{minor},{patch},{build}\n"));
    rc.push_str(&format!("PRODUCTVERSION {major},{minor},{patch},{build}\n"));
    rc.push_str("FILEFLAGSMASK 0x3fL\n");
    // VS_FF_PRERELEASE marks a prerelease build.
    let file_flags = if is_prerelease(exe.version) { 0x2 } else { 0x0 };
    rc.push_str(&format!("FILEFLAGS {file_flags:#x}L\n"));
    // VOS_NT_WINDOWS32, VFT_APP and VFT2_UNKNOWN, as numbers so no Windows header is needed.
    rc.push_str("FILEOS 0x40004L\n");
    rc.push_str("FILETYPE 0x1L\n");
    rc.push_str("FILESUBTYPE 0x0L\n");
    rc.push_str("BEGIN\n");
    rc.push_str("  BLOCK \"StringFileInfo\"\n");
    rc.push_str("  BEGIN\n");
    // US English, Unicode: the block Explorer's Details tab reads.
    rc.push_str("    BLOCK \"040904b0\"\n");
    rc.push_str("    BEGIN\n");
    rc.push_str(&value("CompanyName", COMPANY_NAME));
    rc.push_str(&value("FileDescription", exe.description));
    rc.push_str(&value("FileVersion", exe.version));
    rc.push_str(&value("InternalName", internal_name));
    rc.push_str(&value("LegalCopyright", LEGAL_COPYRIGHT));
    rc.push_str(&value("OriginalFilename", exe.exe_name));
    rc.push_str(&value("ProductName", PRODUCT_NAME));
    rc.push_str(&value("ProductVersion", exe.version));
    rc.push_str("    END\n");
    rc.push_str("  END\n");
    rc.push_str("  BLOCK \"VarFileInfo\"\n");
    rc.push_str("  BEGIN\n");
    rc.push_str("    VALUE \"Translation\", 0x0409, 0x04b0\n");
    rc.push_str("  END\n");
    rc.push_str("END\n");
    rc
}

/// `text` as the inside of a resource-script string literal.
fn rc_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\"\""),
            '\\' => out.push_str("\\\\"),
            // A literal cannot span lines.
            '\r' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Build-script entry point for the package being built. Tells Cargo what the script depends on
/// and, when the target is Windows, writes the resource script to `OUT_DIR` and returns its path.
/// Returns `None` for every other target.
pub fn prepare(exe_name: &str, description: &str) -> Option<PathBuf> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../packaging/windows/resources.rs");
    println!("cargo:rerun-if-changed=../../assets/glintdiff-icon.ico");
    println!("cargo:rerun-if-env-changed=GLINTDIFF_VERSION");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return None;
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR")?);
    let icon_path = manifest_dir.join("../../assets/glintdiff-icon.ico");
    let release_version = env::var("GLINTDIFF_VERSION").ok();
    let crate_version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = app_version(release_version.as_deref(), &crate_version);
    if numeric_version(version).is_none() {
        println!(
            "cargo:warning=version `{version}` is not MAJOR.MINOR.PATCH; the numeric file version is set to 0.0.0.0"
        );
    }

    let rc = render_rc(&ExeResources {
        icon_path: &icon_path.to_string_lossy(),
        exe_name,
        description,
        version,
    });
    let rc_path = PathBuf::from(env::var_os("OUT_DIR")?).join("glintdiff.rc");
    fs::write(&rc_path, rc).expect("write the Windows resource script");
    Some(rc_path)
}
