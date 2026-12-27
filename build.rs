//! Fingerprints every input of the analyzer, and embeds the git commit when the tree is exactly
//! it, so the binary holds digests instead of their text. Encodes the bundled prices too.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "src/prices/catalog.rs"]
mod catalog;
#[path = "src/fingerprint.rs"]
mod fingerprint;
#[path = "src/json.rs"]
mod json;

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    // A new source file changes the directory, which cargo rescans.
    println!("cargo:rerun-if-changed=src");
    for (_, path) in fingerprint::inputs(&root).unwrap_or_else(|error| panic!("{error}")) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let analyzer = fingerprint::analyzer(&root).unwrap_or_else(|error| panic!("{error}"));
    println!("cargo:rustc-env=TOKEN_MAX_ANALYZER={analyzer}");
    let rules = fingerprint::pricing_rules(&root).unwrap_or_else(|error| panic!("{error}"));
    println!("cargo:rustc-env=TOKEN_MAX_PRICING_RULES={rules}");
    let revision = revision(&root).unwrap_or_default();
    println!("cargo:rustc-env=TOKEN_MAX_BUILD_REVISION={revision}");
    write_bundled_prices(&root, &rules);
}

/// Encode `src/prices/models.json` as `prices::decode_bundled` reads it, with its sorted
/// provider names and its revision under `rules` as constants, so no run parses the JSON or
/// hashes its models.
fn write_bundled_prices(root: &Path, rules: &str) {
    let json = std::fs::read_to_string(root.join("src/prices/models.json"))
        .unwrap_or_else(|error| panic!("reading src/prices/models.json: {error}"));
    // Sorted, so the encoding never depends on a hasher.
    let mut models: BTreeMap<String, BTreeMap<String, catalog::ModelPrice>> = BTreeMap::new();
    let parsed = catalog::parse(
        serde_json::Deserializer::from_str(&json),
        |provider, model, price| {
            let models = models.entry(provider.to_string()).or_default();
            models.insert(model, price);
        },
    );
    match parsed {
        Ok(()) => {}
        Err(catalog::Failure::Invalid(error)) => panic!("src/prices/models.json: {error}"),
        Err(catalog::Failure::Io) => unreachable!("reading a string cannot fail"),
    }
    // Every source edit reruns this unoptimized: level 19 would take over a second of each
    // build to save 19 KB.
    let encoded = postcard::to_stdvec(&models).expect("prices serialize");
    let compress = || {
        let mut encoder = zstd::Encoder::new(vec![], 9)?;
        encoder.include_checksum(true)?;
        encoder.write_all(&encoded)?;
        encoder.finish()
    };
    let compressed: std::io::Result<Vec<u8>> = compress();
    let providers: Vec<&String> = models.keys().collect();
    let revision = catalog::revision(rules, None, &models);
    let constants = format!(
        "const BUNDLED_PROVIDERS: &[&str] = &{providers:?};\n\
         const BUNDLED_REVISION: &str = {revision:?};\n"
    );
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let write = |name: &str, bytes: &[u8]| {
        std::fs::write(out.join(name), bytes)
            .unwrap_or_else(|error| panic!("writing {name}: {error}"));
    };
    write(
        "bundled_prices.zst",
        &compressed.expect("compressing in memory"),
    );
    write("bundled_prices.rs", constants.as_bytes());
}

/// The commit whose files are exactly this build's inputs, or none: a modified or untracked
/// input, a tree that is not a git checkout, or git missing or failing all leave none, and
/// never fail the build. A packaged crate names the commit Cargo recorded, unless it was dirty. A build without git, such as Nix's, names its commit in
/// `TOKEN_MAX_REVISION`, which may be empty when it has none.
fn revision(root: &Path) -> Option<String> {
    println!("cargo:rerun-if-env-changed=TOKEN_MAX_REVISION");
    if let Some(given) = std::env::var_os("TOKEN_MAX_REVISION") {
        let given = given.into_string().expect("TOKEN_MAX_REVISION is UTF-8");
        assert!(
            given.is_empty() || commit(&given),
            "TOKEN_MAX_REVISION must be a 40-digit lowercase hex commit, or empty"
        );
        return Some(given).filter(|given| !given.is_empty());
    }
    // A packaged crate has no git, but Cargo recorded the commit it was packaged from, which
    // is this build's unless that tree was modified.
    if let Ok(info) = std::fs::read_to_string(root.join(".cargo_vcs_info.json")) {
        let compact: String = info.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.contains(r#""dirty":true"#) {
            return None;
        }
        let (_, rest) = compact.split_once(r#""sha1":""#)?;
        return rest.get(..40).filter(|sha| commit(sha)).map(String::from);
    }
    let git = |args: &[&str]| -> Option<String> {
        let output = Command::new("git")
            .arg("--no-optional-locks")
            .args(args)
            .current_dir(root)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).ok())?
            .map(|text| text.trim_end().to_string())
    };
    // A crate unpacked inside another repository, such as a registry checkout, is not it.
    let top = git(&["rev-parse", "--show-toplevel"])?;
    if std::fs::canonicalize(top).ok()? != std::fs::canonicalize(root).ok()? {
        return None;
    }
    // Rerun when the commit moves. Only paths that exist: cargo reruns on every build for one
    // that does not.
    let mut paths = vec!["HEAD".to_string(), "packed-refs".to_string()];
    if let Some(head) = git(&["symbolic-ref", "--quiet", "HEAD"]) {
        paths.push(head);
    }
    for path in paths {
        if let Some(path) = git(&["rev-parse", "--git-path", &path]) {
            let path = root.join(path);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
    // Ignored files count, since the fingerprint reads them and the commit does not hold them.
    let status = [
        "status",
        "--porcelain",
        "--ignored",
        "--",
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "skills/token-audit/SKILL.md",
        "src",
    ];
    // Hidden files are not inputs, so an editor's or Finder's do not count.
    let hidden = |line: &str| {
        let path = line.get(3..).unwrap_or(line).trim_end_matches('/');
        path.rsplit('/')
            .next()
            .is_some_and(|name| name.starts_with('.'))
    };
    if git(&status)?.lines().any(|line| !hidden(line)) {
        return None;
    }
    git(&["rev-parse", "HEAD"]).filter(|head| commit(head))
}

/// A full commit ID.
fn commit(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
