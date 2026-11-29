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
        let bytes = std::fs::read(&path).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", path.display()))
        })?;
        // A Windows checkout may convert line endings, which must not change what another
        // platform's build of the same commit fingerprints.
        let mut text = Vec::with_capacity(bytes.len());
        for (index, byte) in bytes.iter().enumerate() {
            if *byte != b'\r' || bytes.get(index + 1) != Some(&b'\n') {
                text.push(*byte);
            }
        }
        // Each field is framed by its length, so no two sets of files share a digest by
        // moving text between them.
        for field in [name.as_bytes(), &text] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field);
        }
    }
    let mut digest = String::new();
    for byte in &hash.finalize()[..6] {
        write!(digest, "{byte:02x}").expect("writing to a String");
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::analyzer;

    /// A tree of the inputs, each file holding its own name unless `edit` says otherwise.
    fn tree(root: &Path, edit: &[(&str, &str)]) {
        for name in [
            "build.rs",
            "Cargo.toml",
            "Cargo.lock",
            "skills/token-audit/SKILL.md",
            "src/lib.rs",
            "src/wire.rs",
            "src/skill/audit.md",
        ] {
            let text = edit
                .iter()
                .find(|(edited, _)| *edited == name)
                .map_or(name, |(_, text)| text);
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    fn fingerprint(edit: &[(&str, &str)]) -> String {
        let dir = tempdir();
        tree(&dir, edit);
        let digest = analyzer(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        digest
    }

    fn tempdir() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "token-max-fingerprint-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn any_input_changes_the_fingerprint() {
        let base = fingerprint(&[]);
        assert_eq!(base, fingerprint(&[]));
        assert_eq!(base.len(), 12);
        // Beyond the files the wire carries, `wire.rs` here, so an analyzer change under an
        // unchanged wire still differs.
        for name in [
            "src/lib.rs",
            "src/skill/audit.md",
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "skills/token-audit/SKILL.md",
        ] {
            assert_ne!(base, fingerprint(&[(name, "changed")]), "{name}");
        }
    }

    #[test]
    fn line_endings_and_hidden_files_do_not_change_it() {
        let dir = tempdir();
        tree(&dir, &[("src/lib.rs", "a\nb\n")]);
        let lf = analyzer(&dir).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "a\r\nb\r\n").unwrap();
        std::fs::write(dir.join("src/.DS_Store"), "noise").unwrap();
        assert_eq!(analyzer(&dir).unwrap(), lf);
        // A lone carriage return is text.
        std::fs::write(dir.join("src/lib.rs"), "a\rb\n").unwrap();
        assert_ne!(analyzer(&dir).unwrap(), lf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn text_moved_between_files_is_a_different_build() {
        assert_ne!(
            fingerprint(&[("src/lib.rs", "ab"), ("src/wire.rs", "c")]),
            fingerprint(&[("src/lib.rs", "a"), ("src/wire.rs", "bc")])
        );
    }

    #[test]
    fn a_packaged_crate_matches_its_checkout() {
        let checkout = tempdir();
        tree(&checkout, &[("Cargo.toml", "original")]);
        // `cargo package` rewrites the manifest and keeps the original beside it.
        let packaged = tempdir();
        tree(&packaged, &[("Cargo.toml", "rewritten")]);
        std::fs::write(packaged.join("Cargo.toml.orig"), "original").unwrap();
        assert_eq!(analyzer(&checkout).unwrap(), analyzer(&packaged).unwrap());
        std::fs::write(packaged.join("Cargo.toml.orig"), "edited").unwrap();
        assert_ne!(analyzer(&checkout).unwrap(), analyzer(&packaged).unwrap());
        std::fs::remove_dir_all(&checkout).unwrap();
        std::fs::remove_dir_all(&packaged).unwrap();
    }
}
