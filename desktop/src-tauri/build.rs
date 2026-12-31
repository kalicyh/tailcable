use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

/// Deterministic 128-bit streaming hash (dual-lane FNV-1a with length mix)
/// requiring zero external build-dependencies.
fn hash_file_128_hex(path: &Path) -> String {
    let file = File::open(path).unwrap_or_else(|e| {
        panic!(
            "TAILCABLE_EMBED_CLI_BIN: failed to open '{}': {e}",
            path.display()
        )
    });
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut buf = [0u8; 64 * 1024];

    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4 ^ 0x9e37_79b9_7f4a_7c15;
    let mut total_len: u64 = 0;

    loop {
        let n = reader.read(&mut buf).unwrap_or_else(|e| {
            panic!(
                "TAILCABLE_EMBED_CLI_BIN: failed to read '{}': {e}",
                path.display()
            )
        });
        if n == 0 {
            break;
        }
        total_len = total_len.wrapping_add(n as u64);
        for &b in &buf[..n] {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);

            h2 ^= u64::from(b).wrapping_add(0x51);
            h2 = h2.wrapping_mul(0x0000_0100_0000_01b3).rotate_left(7);
        }
    }

    h1 ^= total_len;
    h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
    h2 ^= total_len.rotate_left(19);
    h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);

    format!("{h1:016x}{h2:016x}")
}

fn normalize_canonical_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                if !stripped.starts_with("UNC\\") {
                    return PathBuf::from(stripped);
                }
            }
        }
    }
    path
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(tailcable_embedded_cli)");
    println!("cargo:rerun-if-env-changed=TAILCABLE_EMBED_CLI_BIN");

    if let Ok(raw) = std::env::var("TAILCABLE_EMBED_CLI_BIN") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let input = PathBuf::from(trimmed);
            let canonical = std::fs::canonicalize(&input).unwrap_or_else(|e| {
                panic!(
                    "TAILCABLE_EMBED_CLI_BIN points to missing or unreadable path '{}': {e}",
                    input.display()
                )
            });
            if !canonical.is_file() {
                panic!(
                    "TAILCABLE_EMBED_CLI_BIN path '{}' is not a regular file",
                    canonical.display()
                );
            }
            let abs = normalize_canonical_path(canonical);
            let hash_hex = hash_file_128_hex(&abs);
            println!("cargo:rerun-if-changed={}", abs.display());
            println!("cargo:rustc-cfg=tailcable_embedded_cli");
            println!(
                "cargo:rustc-env=TAILCABLE_EMBEDDED_CLI_PATH={}",
                abs.display()
            );
            println!("cargo:rustc-env=TAILCABLE_EMBEDDED_CLI_HASH={hash_hex}");
        }
    }

    tauri_build::build()
}
