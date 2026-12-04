//! Embeds the app icon and version information into `glintdiff-gui.exe`. Does nothing for other targets.
#![forbid(unsafe_code)]

#[path = "../../packaging/windows/resources.rs"]
mod resources;

fn main() {
    let Some(rc) = resources::prepare("glintdiff-gui.exe", "GlintDiff") else {
        return;
    };
    // The resource compiler dependency is only built on Windows hosts.
    #[cfg(windows)]
    match embed_resource::compile(&rc, embed_resource::NONE) {
        embed_resource::CompilationResult::NotAttempted(why) => println!(
            "cargo:warning=no resource compiler found, so the icon and version information are left out: {why}"
        ),
        embed_resource::CompilationResult::Failed(why) => {
            panic!("compiling {} failed: {why}", rc.display())
        }
        _ => {}
    }
    #[cfg(not(windows))]
    println!(
        "cargo:warning=the icon and version information are only embedded when building on Windows; skipped {}",
        rc.display()
    );
}
