//! Which profiles each report line covers. A setting gets one line for each file that owns
//! it, covering every profile that file controls, so native Claude Code and a T3 instance
//! that share a home share one line for that home's `settings.json`.

use std::path::Path;

use crate::collections::HashMap;
use crate::model::{Billing, Bucket, Harness, Profile, Ttl};
use crate::owner::{SettingOwner, Site};

/// A setting shared within a harness, or a profile whose setting cannot be shared.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Key<T = SettingOwner> {
    Shared(Harness, T),
    Profile(String),
}

impl<T> Key<T> {
    /// Split a shared line when its other replay inputs differ.
    pub fn with<U>(self, inputs: U) -> Key<(T, U)> {
        match self {
            Key::Shared(harness, owner) => Key::Shared(harness, (owner, inputs)),
            Key::Profile(id) => Key::Profile(id),
        }
    }
}

/// The profiles one line covers; every member's setting has the same owner.
#[derive(Clone, Debug)]
pub struct Group<'a> {
    /// The first member, whose controls the line reports.
    pub lead: &'a Profile,
    /// Every member's id, the lead's first.
    pub ids: Vec<String>,
    /// Every member, in the order of `ids`.
    pub members: Vec<&'a Profile>,
}

impl<'a> Group<'a> {
    /// A line of one profile.
    #[cfg(test)]
    pub fn one(profile: &'a Profile) -> Self {
        Group {
            lead: profile,
            ids: vec![profile.id.clone()],
            members: vec![profile],
        }
    }
    /// Whether a record made under any of these profiles belongs to the line.
    pub fn covers(&self, profiles: &[String]) -> bool {
        profiles.iter().any(|p| self.ids.contains(p))
    }
    /// The member that recorded a record made under `profiles`, else the lead.
    pub fn recorder(&self, profiles: &[String]) -> &'a Profile {
        profiles
            .iter()
            .find_map(|p| self.members.iter().find(|m| &m.id == p))
            .copied()
            .unwrap_or(self.lead)
    }
}

/// Group profiles by the setting and any other inputs their line depends on.
pub fn groups<'a, K: Eq + std::hash::Hash>(
    profiles: impl IntoIterator<Item = &'a Profile>,
    group_key: impl Fn(&'a Profile) -> Key<K>,
) -> Vec<Group<'a>> {
    let mut index: HashMap<Key<K>, usize> = HashMap::default();
    let mut result: Vec<Group<'a>> = vec![];
    for p in profiles {
        let key = group_key(p);
        match index.get(&key) {
            Some(&i) => {
                result[i].ids.push(p.id.clone());
                result[i].members.push(p);
            }
            None => {
                index.insert(key, result.len());
                result.push(Group {
                    lead: p,
                    ids: vec![p.id.clone()],
                    members: vec![p],
                });
            }
        }
    }
    result
}

fn resolved(p: &Profile) -> bool {
    p.t3.as_ref()
        .is_none_or(|t| t.enabled && !t.settings_unresolved)
}

/// A bare file needs a switch to own a row. An inline setting supplies one.
fn setting_file(site: &Site) -> Option<&str> {
    match site {
        Site::Key { file, .. } => Some(&file.path),
        Site::File(_) => None,
        Site::InstanceEnv { file, .. } => Some(file),
        Site::Inline { source, .. } => match source.as_ref() {
            Site::File(file) => Some(&file.path),
            site => setting_file(site),
        },
        Site::Composite { first, other, .. } => {
            setting_file(&first.site).or_else(|| setting_file(&other.site))
        }
        Site::Unknown
        | Site::Environment(_)
        | Site::Thread { .. }
        | Site::Recorded
        | Site::NoSetting(_)
        | Site::Unresolved(_) => None,
    }
}

/// The settings file an owner names when the profile is resolved.
pub fn owner_file<'a>(p: &Profile, owner: &'a SettingOwner) -> Option<&'a str> {
    shared_file(p, setting_file(&owner.site)?)
}

/// The first rooted file-backed owner in a compound key, if the profile can resolve it.
pub fn shared_owner<'a>(
    p: &Profile,
    owners: impl IntoIterator<Item = &'a SettingOwner>,
) -> Option<SettingOwner> {
    owners
        .into_iter()
        .find(|owner| owner_file(p, owner).is_some())
        .map(canonical)
}

/// Group a compound setting through any of its file-backed owners.
pub fn key_with_owners<'a, T>(
    p: &Profile,
    owners: impl IntoIterator<Item = &'a SettingOwner>,
    value: T,
) -> Key<(SettingOwner, T)> {
    match shared_owner(p, owners) {
        Some(owner) => Key::Shared(p.harness, (owner, value)),
        None => Key::Profile(p.id.clone()),
    }
}

/// A rooted file can own a switch unless T3 might replace its settings.
pub fn shared_file<'a>(p: &Profile, file: &'a str) -> Option<&'a str> {
    (resolved(p) && Path::new(file).has_root()).then_some(file)
}

/// A missing file still owns settings under its original name.
pub fn canonical_file(path: &str) -> String {
    crate::discovery::realpath(path).unwrap_or_else(|_| path.to_owned())
}

/// Canonicalize every file path in a typed owner, preserving notes and display structure.
pub fn canonical(owner: &SettingOwner) -> SettingOwner {
    let mut owner = owner.clone();
    fn resolve(site: &mut Site) {
        let path = match site {
            Site::Key { file, .. } | Site::File(file) => &mut file.path,
            Site::InstanceEnv { file, .. } => file,
            Site::Inline { source, .. } => return resolve(source),
            Site::Composite { first, other, .. } => {
                resolve(&mut first.site);
                return resolve(&mut other.site);
            }
            _ => return,
        };
        if Path::new(path).has_root() {
            *path = canonical_file(path);
        }
    }
    if !matches!(owner.site, Site::File(_)) {
        resolve(&mut owner.site);
    }
    owner
}

/// The line a profile's setting belongs to.
pub fn key(p: &Profile, owner: &SettingOwner) -> Key {
    match owner_file(p, owner) {
        Some(_) => Key::Shared(p.harness, canonical(owner)),
        None => Key::Profile(p.id.clone()),
    }
}

/// The line for switches in a specific settings file.
pub fn file_key(p: &Profile, file: &str) -> Key<String> {
    match shared_file(p, file) {
        Some(path) => Key::Shared(p.harness, canonical_file(path)),
        None => Key::Profile(p.id.clone()),
    }
}

/// The line for a profile's tool, skill and MCP switches.
pub fn settings_key(p: &Profile) -> Key<String> {
    file_key(p, &p.settings_file)
}

/// The inputs that change how one cache lifetime replays or compares.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct Lifetime {
    owner: SettingOwner,
    value: Option<Ttl>,
    pinnable: bool,
    varies: bool,
    billing: Option<Billing>,
}

/// TTLs embedded in other rows compare their actual owners, including non-file owners.
pub fn lifetime(p: &Profile, bucket: Bucket) -> Lifetime {
    let ttl = p.ttl.get(bucket).one();
    let value = ttl.value;
    Lifetime {
        owner: canonical(&ttl.owner),
        value,
        pinnable: value.is_none() && ttl.reason == crate::discovery::TTL_BILLING_UNKNOWN,
        varies: ttl.varies,
        billing: (bucket == Bucket::Main).then_some(p.billing).flatten(),
    }
}

/// OpenCode shares only direct settings and ignores notes. Claude compares the full owner.
pub fn ttl_key(p: &Profile, bucket: Bucket) -> Key<Lifetime> {
    ttl_key_for(p, bucket, true)
}

/// The TTL owner used while attributing unsettled T3 requests. It recognizes any rooted
/// file-backed owner, including an inline OpenCode setting, while report rows keep OpenCode's
/// direct-key-only boundary through [`ttl_key`].
pub fn ttl_attribution_key(p: &Profile, bucket: Bucket) -> Key<Lifetime> {
    ttl_key_for(p, bucket, false)
}

fn ttl_key_for(p: &Profile, bucket: Bucket, direct_opencode: bool) -> Key<Lifetime> {
    let mut ttl = lifetime(p, bucket);
    if p.harness == Harness::OpenCode {
        let shared = if direct_opencode {
            ttl.owner.setting().is_some()
        } else {
            owner_file(p, &ttl.owner).is_some()
        };
        if !resolved(p) || !shared {
            return Key::Profile(p.id.clone());
        }
        ttl.owner.notes.clear();
    } else if owner_file(p, &p.ttl.get(bucket).owner).is_none() {
        return Key::Profile(p.id.clone());
    }
    Key::Shared(p.harness, ttl)
}

/// Group cache lifetimes by their typed owner and values.
pub fn ttl_groups<'a>(
    profiles: impl IntoIterator<Item = &'a Profile>,
    bucket: Bucket,
) -> Vec<Group<'a>> {
    groups(profiles, |p| ttl_key(p, bucket))
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct Compaction {
    windows: Vec<SettingOwner>,
    percent: Option<(Option<u64>, Vec<SettingOwner>)>,
    ttls: [Lifetime; 2],
}

/// All window owners, the percentage override and both TTLs applied in a replay.
pub fn compaction(p: &Profile) -> Compaction {
    let c = &p.compaction;
    Compaction {
        windows: std::iter::once(&c.default)
            .chain(c.models.values())
            .map(|w| canonical(&w.owner))
            .collect(),
        percent: c.percent.as_ref().map(|v| {
            (
                v.value.map(f64::to_bits),
                v.owners.iter().map(canonical).collect(),
            )
        }),
        ttls: Bucket::ALL.map(|bucket| lifetime(p, bucket)),
    }
}

/// A compaction line is shared through its default window setting.
pub fn compaction_owner(p: &Profile) -> Key<Compaction> {
    let owners = std::iter::once(&p.compaction.default.owner)
        .chain(p.compaction.models.values().map(|w| &w.owner))
        .chain(p.compaction.percent.iter().flat_map(|v| v.owners.iter()))
        .chain(Bucket::ALL.iter().map(|bucket| &p.ttl.get(*bucket).owner));
    match shared_owner(p, owners) {
        Some(_) => Key::Shared(p.harness, compaction(p)),
        None => Key::Profile(p.id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::{Note, SettingOwner, Site};
    use crate::test_support::{make_profile, make_t3_profile as t3};

    fn ids(groups: &[Group<'_>]) -> Vec<Vec<String>> {
        groups.iter().map(|g| g.ids.clone()).collect()
    }

    fn inline(source: SettingOwner) -> SettingOwner {
        SettingOwner::new(Site::Inline {
            source: Box::new(source.site),
            key: "cache.ttl".into(),
        })
    }

    fn file_owners(file: &str) -> [SettingOwner; 5] {
        file_owners_with_other(file, &format!("{file}.other"))
    }

    fn file_owners_with_other(file: &str, other: &str) -> [SettingOwner; 5] {
        [
            SettingOwner::key(file, "model"),
            SettingOwner::instance_env(file, "agent", "TTL"),
            inline(SettingOwner::file(file)),
            inline(SettingOwner::instance_env(file, "agent", "CONFIG")),
            SettingOwner::new(Site::Composite {
                first: Box::new(SettingOwner::key(file, "use")),
                other: Box::new(SettingOwner::key(other, "generate")),
                join: " and ",
                suffix: "",
            }),
        ]
    }

    #[test]
    fn only_rooted_settings_share_a_row_and_name_a_file() {
        let a = make_profile("a", "/home");
        let b = t3("b", "/home");
        for file in ["/a/settings.json", "/b/opencode.jsonc", "/c/config.toml"] {
            for owner in file_owners(file) {
                assert_eq!(owner_file(&a, &owner), Some(file));
                assert_eq!(key(&a, &owner), key(&b, &owner));
                assert_ne!(key(&a, &owner), key(&b, &owner.with(Note::Default)));
            }
        }
        for owner in [
            SettingOwner::default(),
            SettingOwner::file("/home/settings.json"),
            SettingOwner::key("settings.json", "key"),
            SettingOwner::env("TTL"),
            SettingOwner::thread("agent", "model"),
            inline(SettingOwner::env("CONFIG")),
            SettingOwner::new(Site::Recorded),
            SettingOwner::new(Site::NoSetting("unavailable")),
            SettingOwner::new(Site::Unresolved("/a.json, /b.json".into())),
        ] {
            assert_eq!(owner_file(&a, &owner), None);
            assert_ne!(key(&a, &owner), key(&b, &owner));
        }
        assert_eq!(settings_key(&a), settings_key(&b));
    }

    #[test]
    fn only_opencode_ttl_rows_ignore_notes_and_require_a_direct_key() {
        let mut a = make_profile("a", "/home");
        let mut b = t3("b", "/home");
        b.ttl.main.owner.notes.push(Note::Default);
        assert_eq!(groups([&a, &b], |p| ttl_key(p, Bucket::Main)).len(), 2);
        assert_eq!(groups([&a, &b], compaction_owner).len(), 2);
        a.harness = crate::model::Harness::OpenCode;
        b.harness = a.harness;
        assert_eq!(ttl_groups([&a, &b], Bucket::Main).len(), 1);
        for owner in file_owners("/home/settings.json").into_iter().skip(1) {
            a.ttl.main.owner = owner.clone();
            b.ttl.main.owner = owner;
            assert_eq!(ttl_groups([&a, &b], Bucket::Main).len(), 2);
        }
    }

    #[test]
    fn opencode_ttl_attribution_shares_file_backed_inline_owners() {
        let mut a = make_profile("a", "/home");
        let mut b = t3("b", "/home");
        a.harness = Harness::OpenCode;
        b.harness = Harness::OpenCode;
        let owner = inline(SettingOwner::key("/home/opencode.json", "cache.ttl"));
        a.ttl.main.owner = owner.clone();
        b.ttl.main.owner = owner;
        assert_eq!(ttl_groups([&a, &b], Bucket::Main).len(), 2);
        assert_eq!(
            groups([&a, &b], |p| ttl_attribution_key(p, Bucket::Main)).len(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn aliases_resolve_on_each_compound_row_component() {
        let w = crate::test_support::Workspace::new();
        let mut a = make_profile("a", "/home");
        let mut b = t3("b", "/home");
        for ext in ["json", "jsonc", "toml"] {
            let path = w.home.join(format!("real.{ext}"));
            let alias = w.home.join(format!("alias.{ext}"));
            let other = w.home.join(format!("real-other.{ext}"));
            let other_alias = w.home.join(format!("alias-other.{ext}"));
            std::fs::write(&path, "").unwrap();
            std::fs::write(&other, "").unwrap();
            std::os::unix::fs::symlink(&path, &alias).unwrap();
            std::os::unix::fs::symlink(&other, &other_alias).unwrap();
            let owners = |first: &Path, second: &Path| {
                file_owners_with_other(first.to_str().unwrap(), second.to_str().unwrap())
            };
            for (original, linked) in owners(&path, &other)
                .into_iter()
                .zip(owners(&alias, &other_alias))
            {
                assert_eq!(key(&a, &original), key(&b, &linked));
                a.ttl.subagent.owner = original;
                b.ttl.subagent.owner = linked;
                assert_eq!(groups([&a, &b], compaction_owner).len(), 1);
            }
        }
    }

    #[test]
    fn a_percentage_override_splits_a_shared_window_line() {
        let native = make_profile("native", "/home/.claude");
        let mut agent = t3("agent", "/home/.claude");
        assert_eq!(
            ids(&groups([&native, &agent], compaction_owner)),
            [vec!["native", "agent"]]
        );
        agent.compaction.percent = Some(crate::model::PercentOverride {
            value: Some(50.0),
            owners: vec![SettingOwner::instance_env(
                "/t3/settings.json",
                "agent",
                "X",
            )],
            ..Default::default()
        });
        assert_eq!(
            ids(&groups([&native, &agent], compaction_owner)),
            [["native"], ["agent"]]
        );
    }

    #[test]
    fn a_file_owner_merges_and_any_other_owner_stays_per_profile() {
        let native = make_profile("native", "/home/.claude");
        let agent = t3("agent", "/home/.claude");
        let other = make_profile("other", "/home/.claude-work");
        let profiles = [native, agent, other];
        let by_file = groups(&profiles, |p| key(p, &p.ttl.main.owner));
        assert_eq!(ids(&by_file), [vec!["native", "agent"], vec!["other"]]);
        assert_eq!(by_file[0].lead.id, "native");
        assert!(by_file[0].covers(&["x".into(), "agent".into()]));
        assert!(!by_file[1].covers(&["agent".into()]));
        let variable = groups(&profiles, |p| {
            key(p, &SettingOwner::env("BASH_MAX_TIMEOUT_MS"))
        });
        assert_eq!(ids(&variable), [["native"], ["agent"], ["other"]]);
        let thread = groups(&profiles, |p| {
            if p.t3.is_some() {
                key(p, &SettingOwner::thread("agent", "model selection"))
            } else {
                key(
                    p,
                    &SettingOwner::key("/home/.claude/settings.json", "effortLevel"),
                )
            }
        });
        assert_eq!(ids(&thread), [vec!["native", "other"], vec!["agent"]]);
    }

    #[test]
    fn compound_rows_share_through_any_file_backed_owner() {
        let mut native = make_profile("native", "/home/.claude");
        let mut agent = t3("agent", "/home/.claude");
        native.compaction.default.owner = SettingOwner::env("CLAUDE_CODE_AUTO_COMPACT_WINDOW");
        agent.compaction.default.owner = native.compaction.default.owner.clone();
        assert_eq!(groups([&native, &agent], compaction_owner).len(), 1);

        let file = SettingOwner::key("/home/.claude/settings.json", "model");
        let env = SettingOwner::env("CLAUDE_CODE_EFFORT_LEVEL");
        assert_eq!(
            groups([&native, &agent], |p| {
                key_with_owners(p, [&env, &file], (canonical(&env), canonical(&file)))
            })
            .len(),
            1
        );
    }

    #[test]
    fn replays_share_a_line_only_when_their_ttls_match() {
        let native = make_profile("native", "/home/.claude");
        // Caching off for the instance leaves the file's owner but no TTL to replay.
        let mut off = t3("off", "/home/.claude");
        off.ttl.main.value = None;
        // An environment TTL another owner sets changes the window replay, not its owner.
        let mut env = t3("env", "/home/.claude");
        env.ttl.subagent.owner =
            SettingOwner::thread("env", "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL");
        let profiles = [native, off, env];
        assert_eq!(
            ids(&groups(&profiles, |p| ttl_key(p, Bucket::Main))),
            [vec!["native", "env"], vec!["off"]]
        );
        assert_eq!(
            ids(&groups(&profiles, compaction_owner)),
            [["native"], ["off"], ["env"]]
        );
        // An unset default whose billing is unknown can be pinned; caching off cannot.
        let [mut native, off, _] = profiles;
        native.ttl.main.value = None;
        native.ttl.main.reason = crate::discovery::TTL_BILLING_UNKNOWN.into();
        assert_eq!(
            ids(&ttl_groups([&native, &off], Bucket::Main)),
            [["native"], ["off"]]
        );
        // Projects that set it differently leave no one value, unlike caching off.
        native.ttl.main.value = Some(crate::model::Ttl::OneHour);
        native.ttl.main.varies = true;
        native.ttl.main.reason = crate::discovery::TTL_PROJECTS_DIFFER.into();
        assert_eq!(
            ids(&groups(&[native, off], |p| ttl_key(p, Bucket::Main))),
            [["native"], ["off"]]
        );
        // Roots answered to pay differently compare with different main defaults.
        let plan = crate::model::Profile {
            billing: Some(crate::model::Billing::Plan),
            ..make_profile("plan", "/home/.claude")
        };
        let api = crate::model::Profile {
            billing: Some(crate::model::Billing::Api),
            ..make_profile("api", "/home/.claude")
        };
        let profiles = [plan, api];
        assert_eq!(
            ids(&groups(&profiles, |p| ttl_key(p, Bucket::Main))),
            [["plan"], ["api"]]
        );
        assert_eq!(
            ids(&groups(&profiles, |p| ttl_key(p, Bucket::Subagent))),
            [vec!["plan", "api"]]
        );
    }

    #[test]
    fn an_unresolved_or_disabled_t3_instance_keeps_its_own_line() {
        for unresolve in [
            |t: &mut crate::model::T3Instance| t.settings_unresolved = true,
            |t: &mut crate::model::T3Instance| t.enabled = false,
        ] {
            let mut agent = t3("agent", "/home/.claude");
            unresolve(agent.t3.as_mut().unwrap());
            let profiles = [make_profile("native", "/home/.claude"), agent];
            let agent = &profiles[1];
            assert_eq!(owner_file(agent, &agent.ttl.main.owner), None);
            assert_ne!(settings_key(&profiles[0]), settings_key(agent));
            assert_eq!(ttl_groups(&profiles, Bucket::Main).len(), 2);
            assert_eq!(
                ids(&groups(&profiles, |p| key(p, &p.ttl.main.owner))),
                [["native"], ["agent"]]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn two_names_for_one_settings_file_share_a_line() {
        let w = crate::test_support::Workspace::new();
        let (real, alias) = (w.home.join(".claude"), w.home.join(".claude-alias"));
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&alias).unwrap();
        std::fs::write(real.join("settings.json"), "{}").unwrap();
        std::os::unix::fs::symlink(real.join("settings.json"), alias.join("settings.json"))
            .unwrap();
        let a = make_profile("a", &real.to_string_lossy());
        let b = make_profile("b", &alias.to_string_lossy());
        assert_eq!(settings_key(&a), settings_key(&b));
        // A composite owner resolves every file it names, not just its first.
        assert_eq!(ids(&groups([&a, &b], compaction_owner)), [vec!["a", "b"]]);
        assert_eq!(
            groups([&a, &b], compaction_owner)[0]
                .recorder(&["b".into()])
                .id,
            "b"
        );
        assert_ne!(
            settings_key(&a),
            settings_key(&make_profile(
                "c",
                &w.home.join(".claude-other").to_string_lossy()
            ))
        );
    }

    #[test]
    fn jsonc_file_owners_share_a_line() {
        let native = make_profile("native", "/home/.config/opencode/opencode.jsonc");
        let mut agent = t3("agent", "/home/.config/opencode/opencode.jsonc");
        agent.ttl.main.owner = SettingOwner::key(
            "/home/.config/opencode/opencode.jsonc",
            "providers.anthropic.settings.cache.ttl",
        );
        let mut native = native;
        native.ttl.main.owner = SettingOwner::key(
            "/home/.config/opencode/opencode.jsonc",
            "providers.anthropic.settings.cache.ttl",
        );
        assert_eq!(
            ids(&ttl_groups([&native, &agent], Bucket::Main)),
            [["native".to_string(), "agent".to_string()]]
        );
    }
}
