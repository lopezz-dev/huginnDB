fn main() {
    // `tauri_build::build()` declares only `tauri.conf.json` and `capabilities/`
    // as build inputs (`cargo:rerun-if-changed`), and once a build script emits
    // any of those, cargo tracks *only* what was emitted. The icons are not on
    // that list — yet both places the icon ends up are baked in at compile
    // time: the Win32 resource embedded in the executable (what Windows shows
    // in the title bar, the taskbar and Explorer) and the `default_window_icon`
    // in the generated context. So replacing `icons/*` leaves cargo convinced
    // the crate is fresh, and every later `tauri dev` keeps launching a binary
    // with the previous artwork embedded — with no error, no warning, and
    // nothing a frontend rebuild can fix. That cost a full round of "the icon
    // is still the old one" during the brand redesign; the fix is to declare
    // them, so touching an icon is enough to force the relink.
    for icon in [
        "icons/icon.ico",
        "icons/icon.icns",
        "icons/icon.png",
        "icons/32x32.png",
        "icons/128x128.png",
        "icons/128x128@2x.png",
    ] {
        println!("cargo:rerun-if-changed={icon}");
    }
    stage_sidecar_placeholders();
    tauri_build::build()
}

/// The programs `bundle.externalBin` ships next to the app.
const SIDECARS: [&str; 2] = ["huginndb-mcp", "huginndb-vpn"];

/// `tauri_build::build()` refuses to compile the crate at all — a bare `cargo
/// check` included — when a `bundle.externalBin` file for the target triple is
/// not on disk (ADR #22); it checks that the file exists and nothing else.
/// Until 1.41 every clone, worktree and CI job had to create those files by
/// hand before its first build, and nothing said so. An empty file is created
/// here when one is missing, so a build never depends on that step.
///
/// The release puts the real programs there *before* it builds, so this never
/// replaces one, and it checks they are not empty before bundling (ADR #150):
/// an installer can never ship a placeholder. A development run that reaches
/// an empty agent says so (`vpn::agent`).
fn stage_sidecar_placeholders() {
    let target = std::env::var("TARGET").expect("cargo sets TARGET for build scripts");
    let exe = if target.contains("windows") {
        ".exe"
    } else {
        ""
    };
    let dir = std::path::Path::new("binaries");
    for name in SIDECARS {
        let path = dir.join(format!("{name}-{target}{exe}"));
        if path.exists() {
            continue;
        }
        if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, b"")) {
            panic!("cannot create the placeholder {}: {e}", path.display());
        }
    }
}
