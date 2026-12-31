use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Environment variable pointing to a prebuilt static Go `tsnet` archive
/// (`libtsnet_bridge.a` or `tsnet_bridge.lib`). When set and non-empty,
/// `build.rs` copies this archive into `OUT_DIR` and links it directly
/// without invoking the Go toolchain.
const PREBUILT_ARCHIVE_ENV: &str = "TAILCABLE_PREBUILT_TSNET_ARCHIVE";

/// Standard Windows system import libraries required by Go's `runtime/cgo`,
/// Go stdlib (`net`, `os/user`, `crypto/x509`, `syscall`), and `tailscale.com/tsnet`.
///
/// With GNU `ld` (`x86_64-pc-windows-gnu`), unreferenced import libraries emit
/// zero entries in the final PE Import Address Table.
const WINDOWS_SYSTEM_LIBS: &[&str] = &[
    "ws2_32", "iphlpapi", "ntdll", "userenv", "winmm", "bcrypt", "advapi32", "ole32", "crypt32",
    "secur32", "dnsapi", "rpcrt4", "wtsapi32", "powrprof", "psapi", "shell32", "shlwapi",
    "netapi32",
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let go_dir = manifest_dir.join("go");

    // Watch all Go sources and module manifests so Cargo rebuilds on edits.
    emit_rerun_for_go_dir(&go_dir);
    for var in [
        PREBUILT_ARCHIVE_ENV,
        "GO",
        "GOPROXY",
        "CGO_ENABLED",
        "CC",
        "CGO_CFLAGS",
        "CGO_LDFLAGS",
        "GOOS",
        "GOARCH",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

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

    if let Some(prebuilt_src) = prebuilt_archive_from_env() {
        stage_prebuilt_archive(&prebuilt_src, &archive_path);
    } else {
        build_go_archive(
            &go_dir,
            &archive_path,
            &target_os,
            &target_arch,
            &target_env,
        );
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=tsnet_bridge");

    emit_platform_link_flags(&target_os, &target_env);
}

fn prebuilt_archive_from_env() -> Option<PathBuf> {
    let raw = env::var_os(PREBUILT_ARCHIVE_ENV)?;
    if raw.is_empty() {
        return None;
    }
    if let Some(s) = raw.to_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(PathBuf::from(trimmed));
    }
    Some(PathBuf::from(raw))
}

fn stage_prebuilt_archive(src: &Path, archive_path: &Path) {
    let meta = fs::metadata(src).unwrap_or_else(|err| {
        panic!(
            "{PREBUILT_ARCHIVE_ENV} points to a missing or unreadable path {}: {err}",
            src.display()
        )
    });
    if !meta.is_file() {
        panic!(
            "{PREBUILT_ARCHIVE_ENV} must point to a regular file, got {}",
            src.display()
        );
    }
    if meta.len() == 0 {
        panic!(
            "{PREBUILT_ARCHIVE_ENV} points to an empty (0-byte) archive: {}",
            src.display()
        );
    }

    println!("cargo:rerun-if-changed={}", src.display());

    let same_file = fs::canonicalize(src)
        .ok()
        .zip(fs::canonicalize(archive_path).ok())
        .is_some_and(|(a, b)| a == b);

    if !same_file {
        if let Err(err) = fs::remove_file(archive_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                panic!(
                    "failed to remove stale archive at {} before staging {}: {err}",
                    archive_path.display(),
                    src.display()
                );
            }
        }
        fs::copy(src, archive_path).unwrap_or_else(|err| {
            panic!(
                "failed to copy {PREBUILT_ARCHIVE_ENV} from {} to {}: {err}",
                src.display(),
                archive_path.display()
            )
        });
    }
}

fn build_go_archive(
    go_dir: &Path,
    archive_path: &Path,
    target_os: &str,
    target_arch: &str,
    target_env: &str,
) {
    let go_bin = env::var("GO").unwrap_or_else(|_| "go".to_string());
    let mut cmd = Command::new(&go_bin);
    cmd.current_dir(go_dir)
        .env("CGO_ENABLED", "1")
        .args(["build", "-buildmode=c-archive", "-trimpath", "-o"])
        .arg(archive_path)
        .arg(".");

    if let Some(goos) = map_goos(target_os) {
        cmd.env("GOOS", goos);
    }
    if let Some(goarch) = map_goarch(target_arch) {
        cmd.env("GOARCH", goarch);
    }
    if env::var_os("CC").is_none() {
        if let Some(cc) = default_mingw_cc(target_os, target_arch, target_env) {
            cmd.env("CC", cc);
        }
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

/// When targeting `*-pc-windows-gnu` and `CC` is unset, prefer the same
/// MinGW-w64 triplet GCC that `rustc` uses so Go CGO and Rust share one CRT.
fn default_mingw_cc(target_os: &str, target_arch: &str, target_env: &str) -> Option<&'static str> {
    if target_os != "windows" || target_env != "gnu" {
        return None;
    }
    let candidate = match target_arch {
        "x86_64" => "x86_64-w64-mingw32-gcc",
        "x86" => "i686-w64-mingw32-gcc",
        _ => return None,
    };
    Command::new(candidate)
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|_| candidate)
}

fn emit_platform_link_flags(target_os: &str, target_env: &str) {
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
            for lib in WINDOWS_SYSTEM_LIBS {
                println!("cargo:rustc-link-lib={lib}");
            }
            if target_env == "gnu" {
                // Prevent dynamic `libgcc_s_seh-1.dll` and `libwinpthread-1.dll` imports.
                // `static:-bundle` propagates static archive linking to downstream crates
                // (e.g. `tailcable-cli`) without bundling GCC's sysroot archive into the rlib.
                // Downstream binaries should also pass `-C link-arg=-static-libgcc` via
                // RUSTFLAGS because `cargo:rustc-link-arg` only applies to this crate.
                println!("cargo:rustc-link-arg=-static-libgcc");
                println!("cargo:rustc-link-lib=static:-bundle=pthread");
            }
        }
        _ => {}
    }
}
