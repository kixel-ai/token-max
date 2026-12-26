//! Which profiles each report line covers. A setting gets one line for each file that owns
//! it, covering every profile that file controls, so native Claude Code and a T3 instance
//! that share a home share one line for that home's `settings.json`.

use std::path::Path;

use crate::collections::HashMap;
use crate::model::{Bucket, Profile};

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
    /// The member that recorded a record made under `profiles`, else the lead. Members share
    /// the owning file, but each holds only its own requests' directories and overrides.
    pub fn recorder(&self, profiles: &[String]) -> &'a Profile {
        profiles
            .iter()
            .find_map(|p| self.members.iter().find(|m| &m.id == p))
            .copied()
            .unwrap_or(self.lead)
    }
}

/// Group profiles by the owner `owner` names for each. Profiles whose owner is the same key
/// of the same settings file share a group. Any other owner, such as an environment variable
/// or a T3 thread selection, keeps a group per profile, and so does a T3 instance that is
/// disabled or whose effective settings are unresolved.
pub fn groups<'a>(
    profiles: impl IntoIterator<Item = &'a Profile>,
    owner: impl Fn(&Profile) -> String,
) -> Vec<Group<'a>> {
    groups_by_key(profiles, |p| key(p, &owner(p)))
}

/// Group profiles by keys already resolved by the caller.
pub fn groups_by_key<'a>(
    profiles: impl IntoIterator<Item = &'a Profile>,
    group_key: impl Fn(&Profile) -> String,
) -> Vec<Group<'a>> {
    let mut index: HashMap<String, usize> = HashMap::default();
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

/// The line a profile's setting belongs to: its owner's file and key when a file owns it and
/// the profile's settings are resolved, or else the profile itself.
pub fn key(profile: &Profile, owner: &str) -> String {
    match owner_file(profile, owner) {
        Some(_) => format!("{:?}:{}", profile.harness, canonical(owner)),
        None => format!("profile:{}", profile.id),
    }
}

/// An owner with each line's settings file resolved, so two names for one file, such as a
/// symlink, are one owner, in a composite owner's later lines as well as its first.
pub fn canonical(owner: &str) -> String {
    owner
        .split('\n')
        .map(|line| match file_prefix(line) {
            Some(file) => {
                let real = crate::discovery::realpath(file).unwrap_or_else(|_| file.to_string());
                format!("{real}{}", &line[file.len()..])
            }
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The rooted settings file an owner names in `{file}:{key}`.
fn file_prefix(owner: &str) -> Option<&str> {
    let end = [".json:", ".jsonc:", ".toml:"]
        .iter()
        .filter_map(|ext| owner.find(ext).map(|i| i + ext.len() - 1))
        .min()?;
    let file = &owner[..end];
    Path::new(file).has_root().then_some(file)
}

/// The settings file whose line a profile's setting belongs to, as `owner` names it in
/// `{file}:{key}`; None when the line is the profile's own: another kind of owner, such as an
/// environment variable or a T3 thread selection, or a T3 instance that is disabled or whose
/// effective settings are unresolved.
pub fn owner_file<'o>(profile: &Profile, owner: &'o str) -> Option<&'o str> {
    let resolved = profile
        .t3
        .as_ref()
        .is_none_or(|t| t.enabled && !t.settings_unresolved);
    file_prefix(owner).filter(|_| resolved)
}

/// The line for a profile's tool, skill and MCP switches, which live in its settings file.
pub fn settings_key(profile: &Profile) -> String {
    key(profile, &format!("{}:", profile.settings_file))
}

/// The owners of a profile's compaction windows, its default and each model's, which a
/// line's profiles must all share.
/// A percentage override lowers every trigger, so its value and owners join the windows'.
fn window_owner(profile: &Profile) -> String {
    let c = &profile.compaction;
    let percent = c.percent.as_ref().map(|p| format!("percent {:?}", p.value));
    std::iter::once(c.default.owner.to_string())
        .chain(c.models.values().map(|m| m.owner.to_string()))
        .chain(percent)
        .chain(
            c.percent
                .iter()
                .flat_map(|p| p.owners.iter().map(ToString::to_string)),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

fn ttl_key_with(
    profile: &Profile,
    bucket: Bucket,
    ttl: &crate::model::TtlControl,
    owner: impl std::fmt::Display,
) -> String {
    let pinnable = ttl.value.is_none() && ttl.reason == crate::discovery::TTL_BILLING_UNKNOWN;
    let billing = (bucket == Bucket::Main)
        .then_some(profile.billing)
        .flatten();
    format!(
        "{owner}\n{:?}\n{pinnable}\n{}\n{billing:?}",
        ttl.value, ttl.varies
    )
}

/// The owner and value of a profile's cache TTL for one bucket, whether an unset value
/// is the billing default a change can pin rather than caching turned off, whether its
/// projects set it differently, and, for the main conversation, how the profile was answered
/// to pay. A profile whose TTL another owner sets, that caching is off for, whose projects
/// differ or whose default differs replays or compares differently.
pub fn ttl_owner(profile: &Profile, bucket: Bucket) -> String {
    let ttl = profile.ttl.get(bucket).one();
    ttl_key_with(profile, bucket, &ttl, &ttl.owner)
}

/// The resolved grouping key for a TTL line, independent of its display string or file suffix.
pub fn ttl_group_key(profile: &Profile, bucket: Bucket) -> String {
    let ttl = profile.ttl.get(bucket).one();
    let owner = match ttl.owner.setting() {
        Some((file, key))
            if profile
                .t3
                .as_ref()
                .is_none_or(|t| t.enabled && !t.settings_unresolved) =>
        {
            let file = crate::discovery::realpath(file).unwrap_or_else(|_| file.to_string());
            format!("{:?}:{file}:{key}", profile.harness)
        }
        _ => format!("profile:{}", profile.id),
    };
    ttl_key_with(profile, bucket, &ttl, owner)
}

/// Group TTL lines by their resolved settings file and key.
pub fn ttl_groups<'a>(
    profiles: impl IntoIterator<Item = &'a Profile>,
    bucket: Bucket,
) -> Vec<Group<'a>> {
    groups_by_key(profiles, |p| ttl_group_key(p, bucket))
}

/// The owners of the compaction windows, then of both cache TTLs the window replay
/// applies, which a line's profiles must all share.
pub fn compaction_owner(profile: &Profile) -> String {
    format!(
        "{}\n{}\n{}",
        window_owner(profile),
        ttl_owner(profile, Bucket::Main),
        ttl_owner(profile, Bucket::Subagent)
    )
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
        [
            SettingOwner::key(file, "model"),
            SettingOwner::instance_env(file, "agent", "TTL"),
            inline(SettingOwner::file(file)),
            inline(SettingOwner::instance_env(file, "agent", "CONFIG")),
            SettingOwner::new(Site::Composite(format!(
                "{file}:use and /other.toml:generate"
            ))),
        ]
    }

    #[test]
    fn only_rooted_settings_share_a_row_and_name_a_file() {
        let a = make_profile("a", "/home");
        let b = t3("b", "/home");
        for file in ["/a/settings.json", "/b/opencode.jsonc", "/c/config.toml"] {
            for owner in file_owners(file) {
                let text = owner.to_string();
                assert_eq!(owner_file(&a, &text), Some(file));
                assert_eq!(key(&a, &text), key(&b, &text));
                assert_ne!(
                    key(&a, &text),
                    key(&b, &owner.with(Note::Default).to_string())
                );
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
            SettingOwner::new(Site::Composite("/a.json, /b.json".into())),
        ] {
            let text = owner.to_string();
            assert_eq!(owner_file(&a, &text), None);
            assert_ne!(key(&a, &text), key(&b, &text));
        }
        assert_eq!(settings_key(&a), settings_key(&b));
    }

    #[test]
    fn only_opencode_ttl_rows_ignore_notes_and_require_a_direct_key() {
        let mut a = make_profile("a", "/home");
        let mut b = t3("b", "/home");
        b.ttl.main.owner.notes.push(Note::Default);
        assert_eq!(groups([&a, &b], |p| ttl_owner(p, Bucket::Main)).len(), 2);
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

    #[cfg(unix)]
    #[test]
    fn aliases_resolve_on_each_compound_row_component() {
        let w = crate::test_support::Workspace::new();
        let mut a = make_profile("a", "/home");
        let mut b = t3("b", "/home");
        for ext in ["json", "jsonc", "toml"] {
            let path = w.home.join(format!("real.{ext}"));
            let alias = w.home.join(format!("alias.{ext}"));
            std::fs::write(&path, "").unwrap();
            std::os::unix::fs::symlink(&path, &alias).unwrap();
            let owners = |p: &Path| file_owners(p.to_str().unwrap());
            for (original, linked) in owners(&path).into_iter().zip(owners(&alias)) {
                assert_eq!(key(&a, &original.to_string()), key(&b, &linked.to_string()));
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
        let by_file = groups(&profiles, |p| p.ttl.main.owner.to_string());
        assert_eq!(ids(&by_file), [vec!["native", "agent"], vec!["other"]]);
        assert_eq!(by_file[0].lead.id, "native");
        assert!(by_file[0].covers(&["x".into(), "agent".into()]));
        assert!(!by_file[1].covers(&["agent".into()]));
        let variable = groups(&profiles, |_| "BASH_MAX_TIMEOUT_MS".into());
        assert_eq!(ids(&variable), [["native"], ["agent"], ["other"]]);
        let thread = groups(&profiles, |p| {
            if p.t3.is_some() {
                "T3 instance agent: thread model selection".into()
            } else {
                "/home/.claude/settings.json:effortLevel".into()
            }
        });
        assert_eq!(ids(&thread), [vec!["native", "other"], vec!["agent"]]);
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
            ids(&groups(&profiles, |p| ttl_owner(p, Bucket::Main))),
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
            ids(&groups(&[native.clone(), off.clone()], |p| ttl_owner(
                p,
                Bucket::Main
            ))),
            [["native"], ["off"]]
        );
        // Projects that set it differently leave no one value, unlike caching off.
        native.ttl.main.value = Some(crate::model::Ttl::OneHour);
        native.ttl.main.varies = true;
        native.ttl.main.reason = crate::discovery::TTL_PROJECTS_DIFFER.into();
        assert_eq!(
            ids(&groups(&[native, off], |p| ttl_owner(p, Bucket::Main))),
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
            ids(&groups(&profiles, |p| ttl_owner(p, Bucket::Main))),
            [["plan"], ["api"]]
        );
        assert_eq!(
            ids(&groups(&profiles, |p| ttl_owner(p, Bucket::Subagent))),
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
            assert_eq!(owner_file(agent, &agent.ttl.main.owner.to_string()), None);
            assert_ne!(settings_key(&profiles[0]), settings_key(agent));
            assert_eq!(ttl_groups(&profiles, Bucket::Main).len(), 2);
            assert_eq!(
                ids(&groups(&profiles, |p| p.ttl.main.owner.to_string())),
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
