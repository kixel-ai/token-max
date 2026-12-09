use super::{CLI, Call, History, Inventory, Millis, features, join, user_skill};

#[test]
fn versioned_skill_entries_offer_only_the_selected_version_and_keep_older_uses() {
    let w = crate::test_support::Workspace::new();
    let user_home = w.home.to_string_lossy().into_owned();
    let home = join(&[&user_home, ".gemini"]);
    let root = join(&[&home, CLI]);
    let config_dir = join(&[&home, "config"]);
    let write = |path: &str, body: &str| {
        let file = join(&[&config_dir, path]);
        std::fs::create_dir_all(crate::discovery::dirname(&file)).unwrap();
        std::fs::write(&file, body).unwrap();
        file
    };
    let manifest = write(
        "skills.json",
        r#"{"inherits":[{"path":"team.json", "exclude":["inherited-excluded"]}],"entries":[
            {"path":"store/notes"},
            {"path":"store", "include_only":["format","pinned/2.0.0"]},
            {"path":"store/excluded", "exclude":["10.0.0"]},
                {"path":"store/stable-only/stable"},
                {"path":"store/mixed"},
                {"path":"store/invalid-channel"},
            {"path":"store/plain"}
        ]}"#,
    );
    write(
        "team.json",
        r#"{"entries":[{"path":"store/inherited-excluded"}]}"#,
    );
    let skill = |path: &str, name: &str| {
        write(
            path,
            &format!("---\nname: {name}\n---\nSYNTHETIC_PRIVATE\n"),
        )
    };
    let stable = skill("store/notes/2.0.0/SKILL.md", "notes");
    write("store/notes/channels.json", r#"{"stable":"2.0.0"}"#);
    skill("store/notes/10.0.0/SKILL.md", "inactive-notes");
    let latest = skill("store/format/10.0.0/SKILL.md", "formatter");
    let earlier = skill("store/format/2.0.0/SKILL.md", "old-name");
    skill("store/format/9.0.0/SKILL.md", "lexicographic");
    skill("store/format/10.0.0-rc.10/SKILL.md", "prerelease");
    skill("store/format/v99.0.0/SKILL.md", "missing");
    std::fs::remove_file(join(&[&config_dir, "store/format/v99.0.0/SKILL.md"])).unwrap();
    let pinned = skill("store/pinned/2.0.0/SKILL.md", "pinned");
    skill("store/pinned/10.0.0/SKILL.md", "unpinned");
    let literal_stable = skill("store/stable-only/stable/SKILL.md", "stable-only");
    let mixed_direct = skill("store/mixed/ordinary/SKILL.md", "mixed-ordinary");
    let mixed_2025 = skill("store/mixed/2025/SKILL.md", "mixed-2025");
    let mixed_2026 = skill("store/mixed/2026/SKILL.md", "mixed-2026");
    write("store/invalid-channel/channels.json", "{");
    skill(
        "store/invalid-channel/2.0.0/SKILL.md",
        "invalid-channel-lower",
    );
    let malformed = skill("store/invalid-channel/10.0.0/SKILL.md", "invalid-channel");
    skill("store/excluded/2.0.0/SKILL.md", "excluded-fallback");
    skill("store/excluded/10.0.0/SKILL.md", "excluded");
    skill(
        "store/inherited-excluded/1.0.0/SKILL.md",
        "inherited-excluded",
    );
    let plain = skill("store/plain/SKILL.md", "plain");
    skill("store/plain/10.0.0/SKILL.md", "under-plain");
    let direct = skill("skills/direct/SKILL.md", "direct");
    skill("skills/implicit/10.0.0/SKILL.md", "implicit");

    let at = Inventory {
        root: &root,
        homes: std::slice::from_ref(&home),
        user_home: &user_home,
        profiles: &[],
        since: None,
        defaults: false,
    };
    let read = |file| Call {
        time: Millis::default(),
        tool: "read_file".into(),
        read: Some(file),
    };
    let history = History {
        calls: vec![
            read(latest.clone()),
            read(earlier),
            read(join(&[&config_dir, "store/format/1.0.0/SKILL.md"])),
        ],
        ..History::default()
    };
    let (features, _) = features(&at, &history).unwrap();
    assert_eq!(features.len(), 10, "{features:?}");
    let feature = features.iter().find(|f| f.name == "formatter").unwrap();
    assert_eq!(feature.uses, 3);
    assert_eq!(feature.sources, [manifest]);
    assert_eq!(feature.package_files, std::slice::from_ref(&latest));
    for (name, file) in [
        ("formatter", latest),
        ("notes", stable),
        ("pinned", pinned),
        ("stable-only", literal_stable),
        ("mixed-ordinary", mixed_direct),
        ("mixed-2025", mixed_2025),
        ("mixed-2026", mixed_2026),
        ("invalid-channel", malformed),
        ("plain", plain),
        ("direct", direct),
    ] {
        assert_eq!(user_skill(&at, name).unwrap(), [file]);
    }
}

#[cfg(unix)]
#[test]
fn a_workspace_skill_manifest_confines_version_files() {
    use super::{Kind, Place, listed};

    let w = crate::test_support::Workspace::new();
    let outside = w.home.join("outside-skill.md");
    std::fs::write(&outside, "---\nname: outside\n---\n").unwrap();
    let workspace = w.home.join("repo");
    let lower = workspace.join("store/package/1.0.0");
    let higher = workspace.join("store/package/2.0.0");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::create_dir_all(&higher).unwrap();
    let chosen = lower.join("SKILL.md");
    std::fs::write(&chosen, "---\nname: inside\n---\n").unwrap();
    std::os::unix::fs::symlink(outside, higher.join("SKILL.md")).unwrap();
    let manifest = workspace.join("skills.json");
    std::fs::write(&manifest, r#"{"entries":[{"path":"store/package"}]}"#).unwrap();

    let dir = workspace.to_str().unwrap();
    let bound = workspace.canonicalize().unwrap();
    let place = Place {
        base: dir,
        fallback: None,
        bound: bound.to_str(),
        user_home: w.home.to_str().unwrap(),
    };
    let items = listed(
        Kind::Skill,
        manifest.to_str().unwrap(),
        &place,
        &mut Default::default(),
    )
    .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].file(), chosen.to_str().unwrap());
}
