//! Compiles the OpenVPN 3 core (one translation unit, see shim/ovpn_shim.cpp)
//! against static OpenSSL, asio, lz4 and xxhash from vcpkg.
//!
//! Nobody has to remember a setup step:
//! * the core is the `vendor/openvpn3` submodule, and if it has not been
//!   fetched yet this script runs `git submodule update --init` for it;
//! * the libraries come from vcpkg in manifest mode (`vcpkg.json`, pinned by
//!   its `builtin-baseline`). If they are not installed yet and `VCPKG_ROOT`
//!   names a vcpkg checkout, this script installs them.
//!
//! Overrides, for CI and unusual machines:
//! * `VCPKG_INSTALLED_DIR` — an install root that already holds the libraries
//!   (the directory that contains `<triplet>/include` and `<triplet>/lib`).
//! * `VCPKG_TARGET_TRIPLET` — the triplet to use instead of the default below.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    println!("cargo:rerun-if-changed=shim/ovpn_shim.cpp");
    println!("cargo:rerun-if-changed=shim/ovpn_shim.h");
    println!("cargo:rerun-if-changed=vcpkg.json");
    println!("cargo:rerun-if-env-changed=VCPKG_ROOT");
    println!("cargo:rerun-if-env-changed=VCPKG_INSTALLED_DIR");
    println!("cargo:rerun-if-env-changed=VCPKG_TARGET_TRIPLET");

    let core = manifest.join("vendor").join("openvpn3");
    ensure_submodule(&manifest, &core);
    println!(
        "cargo:rerun-if-changed={}",
        core.join("openvpn")
            .join("common")
            .join("version.hpp")
            .display()
    );

    let triplet = env::var("VCPKG_TARGET_TRIPLET").unwrap_or_else(|_| default_triplet(&os, &arch));
    let deps = vcpkg_libraries(&manifest, &triplet);

    let mut b = cc::Build::new();
    b.cpp(true)
        .file("shim/ovpn_shim.cpp")
        // The one out-of-line source the core needs (its findcoredeps.cmake
        // adds it too).
        .file(core.join("openvpn").join("crypto").join("data_epoch.cpp"))
        .include(&core)
        .include(core.join("client"))
        .include(deps.join("include"))
        .define("OPENVPN_EXTERNAL_TUN_FACTORY", None)
        .define("USE_OPENSSL", None)
        .define("USE_ASIO", None)
        .define("ASIO_STANDALONE", None)
        .define("HAVE_LZ4", None);
    if os == "windows" {
        b.define("_WIN32_WINNT", "0x0600")
            .define("_CRT_SECURE_NO_WARNINGS", None)
            .define("ASIO_DISABLE_LOCAL_SOCKETS", None)
            .define("NOMINMAX", None)
            // windows.h must not drag winsock.h in ahead of asio's winsock2.h.
            .define("WIN32_LEAN_AND_MEAN", None)
            .flag("/std:c++17")
            .flag("/EHsc")
            .flag("/bigobj")
            .flag("/permissive-")
            .flag("/utf-8");
    } else {
        b.flag("-std=c++17");
    }
    // The core is third-party code compiled as-is; its warnings are not ours
    // to fix and would bury the shim's.
    b.warnings(false).compile("ovpnshim");

    println!(
        "cargo:rustc-link-search=native={}",
        deps.join("lib").display()
    );
    let (ssl, crypto) = if os == "windows" {
        ("libssl", "libcrypto")
    } else {
        ("ssl", "crypto")
    };
    for lib in [ssl, crypto, "lz4", "xxhash"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    match os.as_str() {
        "windows" => {
            for lib in [
                "ws2_32", "crypt32", "user32", "advapi32", "iphlpapi", "wininet", "setupapi",
                "rpcrt4", "wtsapi32", "fwpuclnt", "bcrypt", "ole32", "shell32", "secur32",
            ] {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
        "macos" => {
            for framework in ["CoreFoundation", "SystemConfiguration", "IOKit", "Security"] {
                println!("cargo:rustc-link-lib=framework={framework}");
            }
        }
        _ => println!("cargo:rustc-link-lib=dl"),
    }
}

fn default_triplet(os: &str, arch: &str) -> String {
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    match os {
        // Static libraries, dynamic CRT: what Rust's MSVC target links against.
        "windows" => format!("{arch}-windows-static-md"),
        "macos" => format!("{arch}-osx"),
        _ => format!("{arch}-linux"),
    }
}

/// Fetch `vendor/openvpn3` if the checkout has not, so a fresh clone builds
/// without anyone remembering `git submodule update --init`.
fn ensure_submodule(manifest: &Path, core: &Path) {
    if core.join("client").join("ovpncli.cpp").exists() {
        return;
    }
    println!("cargo:warning=fetching the vendor/openvpn3 submodule");
    let status = Command::new("git")
        .current_dir(manifest)
        .args([
            "submodule",
            "update",
            "--init",
            "--depth",
            "1",
            "--",
            "vendor/openvpn3",
        ])
        .status();
    match status {
        Ok(s) if s.success() && core.join("client").join("ovpncli.cpp").exists() => {}
        _ => panic!(
            "vendor/openvpn3 is missing and `git submodule update --init` could not fetch it. \
             From the repository root run: git submodule update --init --depth 1 \
             src-tauri/vpn-agent/vendor/openvpn3"
        ),
    }
}

/// The `<install root>/<triplet>` directory holding the libraries, installing
/// them first when it is missing and vcpkg is available.
fn vcpkg_libraries(manifest: &Path, triplet: &str) -> PathBuf {
    let root = env::var("VCPKG_INSTALLED_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("vcpkg_installed"));
    let deps = root.join(triplet);
    if deps.join("include").join("openssl").exists() {
        return deps;
    }
    let Ok(vcpkg_root) = env::var("VCPKG_ROOT") else {
        panic!(
            "the VPN agent's C++ libraries are not installed under {} and VCPKG_ROOT is not set. \
             Point VCPKG_ROOT at a vcpkg checkout (https://github.com/microsoft/vcpkg) and build \
             again; the libraries are installed from vcpkg.json on the first build.",
            deps.display()
        );
    };
    let exe = Path::new(&vcpkg_root).join(if cfg!(windows) { "vcpkg.exe" } else { "vcpkg" });
    println!("cargo:warning=installing the VPN agent's C++ libraries with vcpkg ({triplet}); the first time takes several minutes");
    let status = Command::new(&exe)
        .current_dir(manifest)
        .arg("install")
        .arg(format!("--triplet={triplet}"))
        .arg(format!("--x-manifest-root={}", manifest.display()))
        .arg(format!("--x-install-root={}", root.display()))
        .status()
        .unwrap_or_else(|e| panic!("could not run {}: {e}", exe.display()));
    if !status.success() || !deps.join("include").join("openssl").exists() {
        panic!("vcpkg install failed for {triplet}; see its output above");
    }
    deps
}
