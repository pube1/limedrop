use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Written by the app at runtime; never embedded from the source tree.
const BUILD_ID_FILE: &str = "build_id.txt";

fn main() {
    embed_extension_files();
    tauri_build::build();
}

/// Embeds every file of `../extension` (except its tests) into the desktop binary,
/// so the app can unpack the Chrome/Edge extension to a stable folder by itself.
fn embed_extension_files() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ext_dir = manifest_dir.join("..").join("extension");
    println!("cargo:rerun-if-changed={}", ext_dir.display());

    let mut files = Vec::new();
    collect_files(&ext_dir, &ext_dir, &mut files);
    files.sort();

    // A fingerprint of every embedded file. The app writes it next to the unpacked
    // extension as `build_id.txt`; the running extension compares it with its own
    // copy and reloads itself when the app shipped a newer version.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a 64
    for (rel, abs) in &files {
        let bytes = std::fs::read(abs).expect("failed to read extension file");
        for b in rel.as_bytes().iter().chain([0u8].iter()).chain(bytes.iter()) {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }

    let mut out = format!("pub const EXTENSION_BUILD_ID: &str = \"{hash:016x}\";\n\n");
    out.push_str("pub static EXTENSION_FILES: &[(&str, &[u8])] = &[\n");
    for (rel, abs) in &files {
        println!("cargo:rerun-if-changed={}", abs.display());
        let _ = writeln!(out, "    ({rel:?}, include_bytes!({:?})),", abs.display().to_string());
    }
    out.push_str("];\n");

    let out_path = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("extension_files.rs");
    std::fs::write(out_path, out).expect("failed to write embedded extension file list");
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || (dir == root && name == BUILD_ID_FILE) {
            continue;
        }
        if path.is_dir() {
            if dir == root && name == "tests" {
                continue;
            }
            collect_files(root, &path, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, path));
        }
    }
}
