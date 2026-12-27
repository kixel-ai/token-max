//! The fingerprint of everything that decides what this build's analysis says, shared by
//! `build.rs`, which embeds it, and the tests, which check what it covers.

use std::fmt::Write;
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Each input of the analyzer, as a name under `root` and where it is read from, sorted by name.
///
/// Every file under `src`, the build script, `Cargo.lock`, the skill stub `skill.rs` includes,
/// and the manifest: `cargo package` rewrites `Cargo.toml` and keeps the original as
/// `Cargo.toml.orig`, which is read in its place so a crates.io build and a checkout of the same
/// release match. Hidden files, such as an editor's, are not inputs.
pub fn inputs(root: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut found = vec![];
    for name in ["build.rs", "Cargo.lock", "skills/token-audit/SKILL.md"] {
        found.push((name.to_string(), root.join(name)));
    }
    let original = root.join("Cargo.toml.orig");
    let manifest = if original.is_file() {
        original
    } else {
        root.join("Cargo.toml")
    };
    found.push(("Cargo.toml".to_string(), manifest));
    walk(root, "src", &mut found)?;
    found.sort();
    Ok(found)
}

fn walk(root: &Path, name: &str, found: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
    for entry in std::fs::read_dir(root.join(name))? {
        let entry = entry?;
        let file = entry.file_name().into_string().map_err(|file| {
            io::Error::new(io::ErrorKind::InvalidData, format!("{file:?} is not UTF-8"))
        })?;
        if file.starts_with('.') {
            continue;
        }
        // Slashes whatever the platform, so every platform names a file alike.
        let name = format!("{name}/{file}");
        if entry.file_type()?.is_dir() {
            walk(root, &name, found)?;
        } else {
            found.push((name.clone(), root.join(&name)));
        }
    }
    Ok(())
}

/// The fingerprint of `root`'s [`inputs`]: twelve hex digits.
pub fn analyzer(root: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    for (name, path) in inputs(root)? {
        // Each field is framed by its length, so no two sets of files share a digest by
        // moving text between them.
        for field in [name.as_bytes(), &text(&path)?] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field);
        }
    }
    Ok(hex(&hash.finalize()[..6]))
}

/// The digest of the rules that read and apply catalog prices, `src/prices.rs` and
/// `src/prices/catalog.rs` under `root`: sixteen hex digits.
pub fn pricing_rules(root: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    for name in ["src/prices.rs", "src/prices/catalog.rs"] {
        let text = text(&root.join(name))?;
        // Framed as in `analyzer`.
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text);
    }
    Ok(hex(&hash.finalize()[..8]))
}

/// The file at `path`, without a Windows checkout's carriage returns, which must not change
/// what another platform's build of the same commit fingerprints.
fn text(path: &Path) -> io::Result<Vec<u8>> {
    let bytes = std::fs::read(path)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
    let mut text = Vec::with_capacity(bytes.len());
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'\r' || bytes.get(index + 1) != Some(&b'\n') {
            text.push(*byte);
        }
    }
    Ok(text)
}

fn hex(bytes: &[u8]) -> String {
    let mut digest = String::new();
    for byte in bytes {
        write!(digest, "{byte:02x}").expect("writing to a String");
    }
    digest
}

// A path, since `build.rs` includes this file from the crate root, where rustfmt would look
// for `test.rs` beside it.
#[cfg(test)]
#[path = "fingerprint/test.rs"]
mod test;
