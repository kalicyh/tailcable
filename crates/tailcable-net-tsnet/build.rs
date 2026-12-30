use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let go_dir = manifest_dir.join("go");

    // Watch all Go sources and module manifests so Cargo rebuilds on edits.
    emit_rerun_for_go_dir(&go_dir);
    println!("cargo:rerun-if-env-changed=GO");
    println!("cargo:rerun-if-env-changed=GOPROXY");
    println!("cargo:rerun-if-env-changed=CGO_ENABLED");

    // Skip Go compilation when `tsnet-go` feature is disabled (e.g. `pure-rust-tsnet`).
    if env::var_os("CARGO_FEATURE_TSNET_GO").is_none() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    let lib_filename = if target_os == "windows" && target_env == "msvc" {
        "tsnet_bridge.lib"
    } else {
        "libtsnet_bridge.a"
    };
    let archive_path = out_dir.join(lib_filename);

    let go_bin = env::var("GO").unwrap_or_else(|_| "go".to_string());
    let mut cmd = Command::new(&go_bin);
    cmd.current_dir(&go_dir)
        .env("CGO_ENABLED", "1")
        .args(["build", "-buildmode=c-archive", "-trimpath", "-o"])
        .arg(&archive_path)
        .arg(".");

    if let Some(goos) = map_goos(&target_os) {
        cmd.env("GOOS", goos);
    }
    if let Some(goarch) = map_goarch(&target_arch) {
        cmd.env("GOARCH", goarch);
    }

    let status = cmd.status().unwrap_or_else(|err| {
        panic!(
            "failed to invoke `{go_bin} build -buildmode=c-archive` in {}: {err}",
            go_dir.display()
        )
    });

    if !status.success() {
        panic!(
            "`{go_bin} build -buildmode=c-archive` failed with exit status {status} in {}",
            go_dir.display()
        );
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=tsnet_bridge");

    emit_platform_link_flags(&target_os);
}

fn emit_rerun_for_go_dir(go_dir: &Path) {
    println!("cargo:rerun-if-changed={}", go_dir.join("go.mod").display());
    println!("cargo:rerun-if-changed={}", go_dir.join("go.sum").display());

    if let Ok(entries) = fs::read_dir(go_dir) {
        let mut go_files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.extension().and_then(|ext| ext.to_str()) == Some("go"))
            .collect();
        go_files.sort();
        for file in go_files {
            println!("cargo:rerun-if-changed={}", file.display());
        }
    }
}

fn map_goos(target_os: &str) -> Option<&'static str> {
    match target_os {
        "macos" => Some("darwin"),
        "linux" => Some("linux"),
        "windows" => Some("windows"),
        "freebsd" => Some("freebsd"),
        _ => None,
    }
}

fn map_goarch(target_arch: &str) -> Option<&'static str> {
    match target_arch {
        "aarch64" => Some("arm64"),
        "x86_64" => Some("amd64"),
        "x86" => Some("386"),
        "arm" => Some("arm"),
        _ => None,
    }
}

fn emit_platform_link_flags(target_os: &str) {
    match target_os {
        "macos" => {
            println!("cargo:rustc-link-lib=framework=CoreFoundation");
            println!("cargo:rustc-link-lib=framework=Security");
            println!("cargo:rustc-link-lib=framework=SystemConfiguration");
            println!("cargo:rustc-link-lib=resolv");
        }
        "linux" => {
            println!("cargo:rustc-link-lib=pthread");
            println!("cargo:rustc-link-lib=dl");
            println!("cargo:rustc-link-lib=m");
            println!("cargo:rustc-link-lib=resolv");
        }
        "windows" => {
            println!("cargo:rustc-link-lib=ws2_32");
            println!("cargo:rustc-link-lib=iphlpapi");
            println!("cargo:rustc-link-lib=ntdll");
            println!("cargo:rustc-link-lib=userenv");
            println!("cargo:rustc-link-lib=winmm");
            println!("cargo:rustc-link-lib=bcrypt");
        }
        _ => {}
    }
}
