use std::path::Path;

use super::{analyzer, pricing_rules};
use crate::test_support::Workspace;

/// A tree of the inputs, each file holding its own name unless `edit` says otherwise.
fn tree(root: &Path, edit: &[(&str, &str)]) {
    for name in [
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "skills/token-audit/SKILL.md",
        "src/lib.rs",
        "src/prices.rs",
        "src/prices/catalog.rs",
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
    let w = Workspace::new();
    tree(&w.home, edit);
    analyzer(&w.home).unwrap()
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
    let w = Workspace::new();
    let dir = &w.home;
    tree(dir, &[("src/lib.rs", "a\nb\n")]);
    let lf = analyzer(dir).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "a\r\nb\r\n").unwrap();
    std::fs::write(dir.join("src/.DS_Store"), "noise").unwrap();
    assert_eq!(analyzer(dir).unwrap(), lf);
    // A lone carriage return is text.
    std::fs::write(dir.join("src/lib.rs"), "a\rb\n").unwrap();
    assert_ne!(analyzer(dir).unwrap(), lf);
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
    let (checkout, packaged) = (Workspace::new(), Workspace::new());
    let (checkout, packaged) = (&checkout.home, &packaged.home);
    tree(checkout, &[("Cargo.toml", "original")]);
    // `cargo package` rewrites the manifest and keeps the original beside it.
    tree(packaged, &[("Cargo.toml", "rewritten")]);
    std::fs::write(packaged.join("Cargo.toml.orig"), "original").unwrap();
    assert_eq!(analyzer(checkout).unwrap(), analyzer(packaged).unwrap());
    std::fs::write(packaged.join("Cargo.toml.orig"), "edited").unwrap();
    assert_ne!(analyzer(checkout).unwrap(), analyzer(packaged).unwrap());
}

#[test]
fn pricing_rules_follow_only_the_pricing_source() {
    let w = Workspace::new();
    let dir = &w.home;
    tree(dir, &[("src/prices.rs", "rules\n")]);
    let base = pricing_rules(dir).unwrap();
    assert_eq!(base.len(), 16);
    std::fs::write(dir.join("src/lib.rs"), "changed").unwrap();
    std::fs::write(dir.join("src/prices.rs"), "rules\r\n").unwrap();
    assert_eq!(pricing_rules(dir).unwrap(), base);
    for name in ["src/prices.rs", "src/prices/catalog.rs"] {
        let before = pricing_rules(dir).unwrap();
        std::fs::write(dir.join(name), "changed rules\n").unwrap();
        assert_ne!(pricing_rules(dir).unwrap(), before, "{name}");
    }
}
