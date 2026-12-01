//! `token-max doctor`'s changes: the settings edit behind each recommendation, offered one
//! at a time on a terminal and written to a user settings file only after a yes.
//!
//! Only a profile's own `settings.json` or `config.toml` is edited. A change some other
//! owner would still override, such as a shell variable, a project or managed settings file
//! or T3, is a step to take by hand that names that owner.

use std::fs;
use std::io::{self, BufRead, ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::collections::{IndexMap, IndexSet};
use crate::context::{json_value, setting_text, toml_value, typed_only};
use crate::mcp::{Definition, Entry, Lock};
use crate::model::{
    BackgroundFeature, BashCap, Billing, Bucket, CheckResult, CompactionCheck, ContextKind,
    Control, EffortControl, Harness, Margin, Profile, Reowned, Report, RetentionControl, Setting,
    Verdict,
};
use crate::report::{
    AT_LEAST, Choice, Listing, Origin, Recommendation, Source, UP_TO, about, approx, capitalize,
    list, plural, recommendations, share_text,
};
use crate::safe::{FailureKind, ScanError, terminal_text};
use crate::terminal::{BOLD, BRAND, DIM, GREEN, RED, WrapOptions, YELLOW, paint, wrap_escaped};
use crate::totals::{Portion, Rate};
use crate::version::Needs;

/// Whose spend a share is of, for a host's own changes.
const THIS_HOST: &str = "this host's";

/// Real measured visual breakdown attached to a change for the interactive TUI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Proof {
    /// Replayed 30-day cache cost at 5m vs 1h across `requests`.
    CacheTtl {
        five_m_usd: f64,
        one_h_usd: f64,
        requests: u64,
    },
    /// Feature cost per recorded use vs the configured threshold.
    CostPerUse {
        cost_per_use_usd: f64,
        threshold_usd: f64,
        uses: u64,
        requests: u64,
    },
    /// Feature carried on `requests` with zero recorded uses.
    Unused { requests: u64, tokens: Option<i64> },
}

/// One recommendation and how to carry it out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fix {
    /// The report line's name, such as "Main-agent prompt cache TTL".
    pub name: String,
    /// The current value and the one to change to, such as "5m -> 1h".
    pub value: String,
    /// Worth considering, rather than a recommended change.
    pub suggested: bool,
    /// What it saves every 30 days, when measured.
    pub saving: Option<f64>,
    /// How far `saving` may be off when extrapolated over unpriced requests.
    pub margin: Option<Margin>,
    /// How the saving reads, such as "saves up to".
    #[serde(deserialize_with = "known")]
    pub verb: Known,
    /// The saving's share of this host's spend every 30 days.
    pub share: Option<Portion>,
    /// What the setting or feature does, from the report line.
    pub what: String,
    /// What was measured and why the change makes sense, from the report line's evidence.
    pub evidence: String,
    pub how: How,
    /// The report lines it comes from: the first, and any other line making the same edit.
    pub origins: Vec<Origin>,
    /// The section it is offered and listed in, with the changes of its kind and reason.
    pub section: Section,
    /// The settings file or profile its report line names, when several profiles were read;
    /// empty otherwise.
    pub profile: String,
    /// Where a never-used MCP server it turns off is configured, which the walk offers to
    /// remove after a yes; empty for any other change.
    pub removal: Vec<Definition>,
    /// Structured measured numbers behind this change, used for ASCII proof charts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Proof>,
}

/// A saving verb. Named apart from `&'static str`, which serde would borrow from the input
/// it reads.
pub type Known = &'static str;

/// A saving verb read back from another host, which must be one this build prints.
fn known<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<&'static str, D::Error> {
    const KNOWN: [&str; 3] = ["saves", UP_TO, AT_LEAST];
    let text = String::deserialize(deserializer)?;
    KNOWN
        .into_iter()
        .find(|k| *k == text)
        .ok_or_else(|| serde::de::Error::custom("unknown saving verb"))
}

/// The section a change joins, which the walk asks as one question and the report lists as
/// one row: features of one kind changed for one reason, such as never-used MCP servers
/// turned off, both prompt cache TTLs, or one setting across profiles, such as auto memory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub kind: Kind,
    /// The section's heading, such as "Never-used MCP servers".
    pub label: String,
    /// This member's name in the section's list, such as the server's name, or "main" for the
    /// main agent's cache TTL.
    pub member: String,
    /// Where the member was found, such as a skill's SKILL.md, which tells apart two
    /// members with one name.
    pub location: Option<String>,
}

/// What joins changes into a section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Tools, skills or MCP servers changed for one reason.
    Feature(ContextKind, Reason),
    /// The main-agent and subagent prompt cache TTLs, which may move to different values.
    CacheTtl,
    /// One setting with no kind, such as auto memory, across profiles.
    Setting,
}

impl Fix {
    /// What this change's section has in common: the same kind, reason and heading, the same
    /// offered effect and, for a setting, the same verdict, and measured or not alike. The
    /// cache TTLs may move to different values, which the section names each. Changes on
    /// several hosts with the same joint are one section.
    pub(crate) fn joint(&self) -> Joint {
        let s = &self.section;
        Joint {
            kind: s.kind,
            label: s.label.clone(),
            target: (s.kind != Kind::CacheTtl).then(|| target(&self.value).to_string()),
            // A setting recommended off, such as never-used auto memory, is asked apart from
            // one only worth considering, such as auto memory used at a high cost.
            suggested: (s.kind == Kind::Setting).then_some(self.suggested),
            measured: self.saving.is_some(),
        }
    }

    /// Whether `other` joins this change's section.
    pub(crate) fn joins(&self, other: &Fix) -> bool {
        self.joint() == other.joint()
    }
}

/// What the changes of one section share, on any host; see [`Fix::joint`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Joint {
    pub(crate) kind: Kind,
    pub(crate) label: String,
    pub(crate) target: Option<String>,
    pub(crate) suggested: Option<bool>,
    pub(crate) measured: bool,
}

/// The value a change offers, such as "off" in "on -> off".
pub(crate) fn target(value: &str) -> &str {
    [" → ", " -> "]
        .iter()
        .filter_map(|arrow| value.rsplit_once(arrow))
        .map(|(_, to)| to)
        .next()
        .unwrap_or(value)
}

/// A section's values as one: its member count and offered value, such as "19 -> typed only",
/// or each cache TTL's own change, such as "main 5m -> 1h, subagent 1h -> 5m". `members`
/// gives each change's section, profile and value, a change listed once.
pub(crate) fn section_value<'a>(
    members: impl IntoIterator<Item = (&'a Section, &'a str, &'a str)>,
    arrow: &str,
) -> String {
    let members: Vec<(&Section, &str, &str)> = members.into_iter().collect();
    match members.as_slice() {
        [] => String::new(),
        [(_, _, value)] => (*value).to_string(),
        [(first, _, _), ..] if first.kind == Kind::CacheTtl => {
            // A section spanning several profiles names each change's profile.
            let profiles: IndexSet<&str> = members.iter().map(|(_, p, _)| *p).collect();
            let spans = profiles.len() > 1;
            members
                .iter()
                .map(|(s, profile, v)| {
                    if spans && !profile.is_empty() {
                        format!("{} ({profile}) {v}", s.member)
                    } else {
                        format!("{} {v}", s.member)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
        [(_, _, value), ..] => format!("{} {arrow} {}", members.len(), target(value)),
    }
}

/// A section member's tag on the host `label`, None for this host, as a report of several
/// hosts tags its line, such as `devbox` or `devbox:work`.
pub(crate) fn hosted_tag(label: Option<&str>, profile: &str) -> String {
    match (label, profile) {
        (Some(host), "") => host.into(),
        (Some(host), profile) => format!("{host}:{profile}"),
        (None, "") => "this host".into(),
        (None, profile) => profile.into(),
    }
}

/// Why a feature is offered off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    /// Never used across a window that would have recorded a use.
    Unused,
    /// No use recorded, but the window cannot rule one out.
    Unrecorded,
    /// Used, but it cost more than `--max-cost-per-use` per use.
    Costly,
    /// A redundant copy of a catalog skill whose most-used copy stays, used or not.
    Duplicate,
}

/// Whether the doctor can make a change, and what it is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum How {
    /// Edits to a profile's own settings file.
    Edit(Patch),
    /// A change only the person can make: what to do, and why the doctor cannot.
    Manual { step: String, reason: String },
}

/// Edits to one settings file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub file: String,
    /// Claude's `settings.json` is JSON; Codex's `config.toml` is TOML.
    pub harness: Harness,
    pub edits: Vec<Edit>,
}

/// Set `path` to `value`, add `value` to the list at `path`, or remove `path`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edit {
    pub path: Vec<String>,
    /// Null for a removal.
    pub value: Value,
    pub op: Op,
}

/// What an edit does to its setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    Set,
    /// Add the value to the list, once.
    Append,
    Remove,
}

impl From<&Control> for Edit {
    fn from(control: &Control) -> Self {
        Edit {
            path: control.path.clone(),
            value: json_value(&control.value),
            op: if control.append { Op::Append } else { Op::Set },
        }
    }
}

impl Edit {
    fn set(path: &str, value: impl Into<Value>) -> Self {
        Edit {
            path: path.split('.').map(String::from).collect(),
            value: value.into(),
            op: Op::Set,
        }
    }

    /// Remove `path`, given split on dots.
    fn remove(path: &[&str]) -> Self {
        Edit {
            path: path.iter().map(|p| p.to_string()).collect(),
            value: Value::Null,
            op: Op::Remove,
        }
    }

    /// The edit as a settings fragment, such as `"promptCacheTtl": "1h"`.
    pub fn text(&self, harness: Harness) -> String {
        match self.op {
            Op::Set => setting_text(&self.path, self.value.clone(), false, harness),
            Op::Append => format!(
                "{} (added to the list)",
                setting_text(&self.path, self.value.clone(), true, harness)
            ),
            Op::Remove => format!(
                "remove {}",
                self.path
                    .iter()
                    .map(|k| crate::context::toml_key(k))
                    .collect::<Vec<_>>()
                    .join(".")
            ),
        }
    }
}

/// The edit adding the MCP server `name` to Claude Code's `deniedMcpServers`.
fn deny(name: &str) -> Edit {
    Edit {
        path: vec!["deniedMcpServers".into()],
        value: serde_json::json!({ "serverName": name }),
        op: Op::Append,
    }
}

/// Every change the report recommends or suggests, biggest saving first, each with its
/// edit or the step to take by hand. An edit another line already makes is listed once,
/// naming both lines. Each fix's description and evidence are empty until `explain` fills them
/// from the report.
pub fn fixes(report: &Report, unicode: bool) -> Vec<Fix> {
    fixes_from(
        recommendations(report, unicode)
            .into_iter()
            .map(|line| fix(report, line))
            .collect(),
    )
}

/// Drop repeated edits, and leave the second of two values for one setting by hand.
pub(crate) fn fixes_from(all: Vec<Fix>) -> Vec<Fix> {
    let mut fixes: Vec<Fix> = vec![];
    for mut fix in all {
        let listed: Vec<&How> = fixes.iter().map(|f| &f.how).collect();
        let placed = place(&listed, &fix.how);
        if let Placed::Same(at) = placed {
            let origins = std::mem::take(&mut fix.origins);
            fixes[at].origins.extend(origins);
            continue;
        }
        if let (Placed::Conflicts(at), How::Edit(patch)) = (placed, &fix.how) {
            fix.how = How::Manual {
                step: steps(patch),
                reason: format!(
                    "{} wants a different value for the same setting",
                    fixes[at].name
                ),
            };
        }
        fixes.push(fix);
    }
    fixes
}

/// Where a change carried out as `how` goes among the changes `listed` before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placed {
    /// The change at this index makes the same edit, so the two are listed once.
    Same(usize),
    /// The change at this index sets the same setting to another value, so this one is left
    /// to do by hand, still listed.
    Conflicts(usize),
    New,
}

/// Where the walk lists a change carried out as `how`, after those `listed` already: an edit
/// one of them makes is listed once, and one that wants a setting at another value, such as
/// checks for two projects that share the user file, leaves the choice to the person.
pub(crate) fn place(listed: &[&How], how: &How) -> Placed {
    let How::Edit(patch) = how else {
        return Placed::New;
    };
    if let Some(at) = listed.iter().position(|l| *l == how) {
        return Placed::Same(at);
    }
    match listed.iter().position(|l| conflicts(l, patch)) {
        Some(at) => Placed::Conflicts(at),
        None => Placed::New,
    }
}

/// Whether `how` sets a setting `patch` also sets, to another value, in the same file or
/// one a symlink makes the same.
fn conflicts(how: &How, patch: &Patch) -> bool {
    let How::Edit(other) = how else { return false };
    // The edits first, since they rarely meet, and resolving a file asks the filesystem.
    other.edits.iter().any(|a| {
        patch.edits.iter().any(|b| {
            a.op != Op::Append
                && b.op != Op::Append
                && a.path == b.path
                && (a.op != b.op || a.value != b.value)
        })
    }) && (other.file == patch.file
        || identity(Path::new(&other.file)) == identity(Path::new(&patch.file)))
}

/// The edits as steps to take by hand.
fn steps(patch: &Patch) -> String {
    steps_in(patch, &patch.file)
}

/// The edits as steps to take by hand in `file`, such as the end of a symlink.
fn steps_in(patch: &Patch, file: &str) -> String {
    let (removals, sets): (Vec<&Edit>, Vec<&Edit>) =
        patch.edits.iter().partition(|e| e.op == Op::Remove);
    let text = |edits: Vec<&Edit>| -> Vec<String> {
        edits.iter().map(|e| e.text(patch.harness)).collect()
    };
    let mut steps = vec![];
    if !sets.is_empty() {
        steps.push(format!("set {}", text(sets).join(" and ")));
    }
    steps.extend(text(removals));
    format!("in {file}, {}", steps.join(", and "))
}

/// A path as the filesystem resolves it, so two names for one file compare equal; a file
/// that does not exist yet resolves through its directory.
fn identity(path: &Path) -> PathBuf {
    if let Ok(path) = fs::canonicalize(path) {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) if !dir.as_os_str().is_empty() => {
            fs::canonicalize(dir).map_or_else(|_| path.to_path_buf(), |dir| dir.join(name))
        }
        _ => path.to_path_buf(),
    }
}

/// The profiles on a line by id, the one whose controls it reports first, and those of them
/// still selected among `profiles`.
fn members<'r, 's>(
    profiles: &'r [Profile],
    source: &'s Source<'_>,
) -> (Vec<&'s str>, Vec<&'r Profile>) {
    let ids: Vec<&str> = match source {
        Source::Check(result) => {
            let (lead, all) = check_profiles(result);
            std::iter::once(lead)
                .chain(all.iter().map(String::as_str).filter(|id| *id != lead))
                .collect()
        }
        Source::Piece(c) => c.profiles.iter().map(String::as_str).collect(),
    };
    let members = ids
        .iter()
        .filter_map(|id| profiles.iter().find(|p| p.id == *id))
        .collect();
    (ids, members)
}

/// How a line's change is carried out among `profiles`: the edit the walk offers, or the
/// step to take by hand. `defaults` is whether every setting is pretended at its default.
pub(crate) fn how(profiles: &[Profile], source: &Source<'_>, defaults: bool) -> How {
    let (ids, members) = members(profiles, source);
    match (members.first(), source) {
        (None, _) => How::Manual {
            step: format!(
                "change it where {} is configured",
                ids.first().copied().unwrap_or_default()
            ),
            reason: "its profile is no longer selected".into(),
        },
        (Some(profile), Source::Check(result)) => check_how(result, profile),
        (Some(_), Source::Piece(c)) => match &c.control {
            Some(control) => switch(&members, control.into(), defaults),
            None => How::Manual {
                step: "disable it in config.toml with [[skills.config]]".into(),
                reason: "the recorded catalog does not give its SKILL.md path".into(),
            },
        },
    }
}

/// Build a visual proof payload from real measured check numbers when available.
fn proof(report: &Report, line: &Recommendation<'_>) -> Option<Proof> {
    match &line.source {
        Source::Check(CheckResult::Ttl(t)) => {
            let five = t
                .comparison_estimate
                .five_minutes
                .map(|e| e.usd)
                .or_else(|| t.comparison_cost.five_minutes.total_usd.map(|u| u.to_f64()))?;
            let one = t
                .comparison_estimate
                .one_hour
                .map(|e| e.usd)
                .or_else(|| t.comparison_cost.one_hour.total_usd.map(|u| u.to_f64()))?;
            let since = t.base.since;
            let until = t.base.until;
            Some(Proof::CacheTtl {
                five_m_usd: crate::report::monthly(five, since, until),
                one_h_usd: crate::report::monthly(one, since, until),
                requests: t.base.requests,
            })
        }
        Source::Check(CheckResult::Memory(m)) => {
            let uses = m.reads + m.writes;
            if uses == 0 {
                return Some(Proof::Unused {
                    requests: m.base.requests,
                    tokens: None,
                });
            }
            let total_usd = m.base.savings_usd?;
            Some(Proof::CostPerUse {
                cost_per_use_usd: total_usd / uses as f64,
                threshold_usd: report.max_cost_per_use_usd,
                uses,
                requests: m.base.requests,
            })
        }
        // A Codex skill's catalog shows only some uses, so none seen is not "0 uses": its
        // evidence says what was observed instead.
        Source::Piece(c) => match (c.calls, c.cost_per_use_usd) {
            (Some(0), _) if c.skill.is_none() => Some(Proof::Unused {
                requests: c.requests,
                tokens: c.tokens,
            }),
            (Some(uses), Some(cpu)) if uses > 0 => Some(Proof::CostPerUse {
                cost_per_use_usd: cpu,
                threshold_usd: report.max_cost_per_use_usd,
                uses,
                requests: c.requests,
            }),
            _ => None,
        },
        _ => None,
    }
}

fn fix(report: &Report, line: Recommendation<'_>) -> Fix {
    let section = section(report, &line);
    let proof = proof(report, &line);
    let how = how(&report.scan.profiles, &line.source, report.scan.defaults);
    let unused = section.kind == Kind::Feature(ContextKind::McpServer, Reason::Unused);
    let mut removal = vec![];
    if let (Source::Piece(c), How::Edit(patch)) = (&line.source, &how)
        && let Some(control) = &c.control
        && unused
    {
        let (_, members) = members(&report.scan.profiles, &line.source);
        let whole = ends_at(&c.name, c.details.iter().map(|d| d.name.as_str()));
        let own = holds_its_tools(&c.name);
        removal = crate::mcp::definitions(&c.name, control, &members)
            .into_iter()
            .map(|d| match d {
                Definition::Entry(entry) if !own => Definition::Manual {
                    step: format!("remove {} from {}", entry.text(), entry.file),
                    reason: SHORTER.into(),
                },
                Definition::Deny(deny) if !own => deny.by_hand(SHORTER),
                Definition::Deny(deny) if !whole => {
                    deny.by_hand("its tools' names do not show where its name ends")
                }
                d => gate(
                    d,
                    &members,
                    crate::version::history(&report.scan),
                    &report.scan.sessions,
                    &patch.file,
                ),
            })
            .collect();
    }
    Fix {
        name: line.name,
        value: line.value,
        suggested: line.suggested,
        saving: line.saving,
        margin: line.margin,
        verb: line.verb,
        share: line.share,
        what: String::new(),
        evidence: String::new(),
        how,
        origins: vec![line.origin],
        section,
        profile: String::new(),
        removal,
        proof,
    }
}

/// Whether a tool family's recorded `tools` end its name at `server`. The family's name
/// stops at its tools' first `__`, so a tool holding another, or starting with `_`, may
/// belong to a longer name, such as `mcp__docs__v2__read` to `docs__v2` or
/// `mcp__docs___read` to `docs_`.
fn ends_at<'a>(server: &str, mut tools: impl Iterator<Item = &'a str>) -> bool {
    let family = format!("mcp__{server}__");
    !tools.any(|tool| {
        tool.strip_prefix(&family)
            .is_some_and(|tool| tool.contains("__") || tool.starts_with('_'))
    })
}

/// Why a server named with `__`, or ending in `_`, is not shown unused.
const SHORTER: &str =
    "its tools are counted under a shorter name, so no use of it shows on this line";

/// Whether a server's own tools would be counted on its line: the line of a tool stops at
/// its name's first `__`, so `docs__v2`'s tools count toward `docs`, and `docs_`'s
/// (`mcp__docs___read`) too.
fn holds_its_tools(server: &str) -> bool {
    !server.contains("__") && !server.ends_with('_')
}

/// A `deniedMcpServers` entry where the latest Claude Code of every one of `members` matches
/// it by name, else its step by hand, or an upgrade and the entry to add to `file` after it.
fn gate<'a>(
    definition: Definition,
    members: &[&'a Profile],
    requests: impl IntoIterator<Item = &'a crate::model::Request>,
    sessions: &crate::sessions::Sessions,
    file: &str,
) -> Definition {
    let Definition::Deny(deny) = definition else {
        return definition;
    };
    let (minor, patch) = deny.since;
    let gate =
        Needs::claude(minor, patch).gate(&crate::version::installs(members, requests, sessions));
    let Some(upgrade) = gate.held else {
        return Definition::Deny(deny);
    };
    // Only an old interactive install is worth upgrading; an SDK app pins its own.
    let advice = gate.advice;
    let what = "blocking just this server by name with a deniedMcpServers entry";
    let Some(upgrade) = advice else {
        return deny.by_hand(&upgrade.why(what));
    };
    let why = upgrade.why(what);
    // A rerun would not offer the entry, since the walk's switch already turned it off.
    let step = format!(
        "{}, or {} and add {} to deniedMcpServers in {file}",
        deny.step,
        upgrade.step(),
        serde_json::json!({ "serverName": deny.name })
    );
    crate::mcp::Deny { step, ..deny }.by_hand(&why)
}

/// The plural a section of features of `kind` names them by, such as "MCP servers"; None
/// for a kind that is a setting of its own, such as auto memory.
pub(crate) fn feature_noun(kind: ContextKind) -> Option<&'static str> {
    match kind {
        ContextKind::Tool => Some("tools"),
        ContextKind::McpServer => Some("MCP servers"),
        ContextKind::McpTool => Some("MCP tools"),
        ContextKind::McpDiscovery => Some("MCP discovery listings"),
        ContextKind::Skill => Some("skills"),
        ContextKind::ToolOutput => Some("tool outputs"),
        ContextKind::Instructions
        | ContextKind::System
        | ContextKind::Memory
        | ContextKind::Other => None,
    }
}

/// The section a line's change joins: a feature's kind and why it is offered, as its verdict
/// says; both cache TTLs; or, for any other setting, that setting across profiles.
fn section(report: &Report, line: &Recommendation<'_>) -> Section {
    let own = |kind, label: &str, member: &str| Section {
        kind,
        label: label.into(),
        member: member.into(),
        location: None,
    };
    let c = match line.source {
        Source::Check(CheckResult::Ttl(t)) => {
            let member = match t.bucket {
                Bucket::Main => "main",
                Bucket::Subagent => "subagent",
            };
            return own(Kind::CacheTtl, "Prompt cache TTL", member);
        }
        Source::Check(_) => return own(Kind::Setting, &line.name, &line.name),
        Source::Piece(c) => c,
    };
    let Some(kind) = feature_noun(c.kind) else {
        return own(Kind::Setting, &line.name, &line.name);
    };
    let duplicate = c
        .skill
        .as_ref()
        .is_some_and(|s| s.retained_path.is_some() && s.path != s.retained_path);
    let reason = match (c.verdict, c.calls) {
        (Some(Verdict::Off), _) if duplicate => Reason::Duplicate,
        (Some(Verdict::Off), _) => Reason::Unused,
        (Some(Verdict::Consider), Some(0)) => Reason::Unrecorded,
        (Some(Verdict::Consider), Some(_)) => Reason::Costly,
        _ => return own(Kind::Setting, &line.name, &line.name),
    };
    let what = match reason {
        // A skill left typeable counts only the model's uses.
        Reason::Unused if typed_only(c.control.as_ref()) => {
            format!("{} the model never used", capitalize(kind))
        }
        Reason::Unused => format!("Never-used {kind}"),
        Reason::Unrecorded => format!("{} with no recorded use", capitalize(kind)),
        Reason::Costly => format!(
            "{} over {} per use",
            capitalize(kind),
            about(report.max_cost_per_use_usd)
        ),
        Reason::Duplicate => format!("Duplicate copies of {kind}"),
    };
    Section {
        kind: Kind::Feature(c.kind, reason),
        label: what,
        member: c.name.clone(),
        location: c.skill.as_ref().and_then(|s| s.path.clone()),
    }
}

/// Fill each fix's description, evidence and profile from the report lines it comes from.
pub fn explain(fixes: &mut [Fix], listing: &Listing) {
    for fix in fixes {
        fix.what = listing.what(fix.origins[0]);
        fix.evidence = listing.evidence(fix.origins[0]);
        fix.profile = listing.profile(fix.origins[0]);
    }
}

/// A tool, skill or MCP switch in the line's settings file, unless a file that outranks it
/// for some of its profiles' sessions sets the same switch, which would keep it on there. A
/// line whose shared history spans several settings files is switched off in each by hand.
/// Under `defaults`, the user's own files set nothing, so only policy can outrank them.
fn switch(members: &[&Profile], edit: Edit, defaults: bool) -> How {
    let profile = members[0];
    let file = &profile.settings_file;
    // Two names a symlink makes one file are one file.
    let mut files: IndexMap<String, &str> = IndexMap::default();
    for m in members {
        files
            .entry(
                crate::discovery::realpath(&m.settings_file)
                    .unwrap_or_else(|_| m.settings_file.clone()),
            )
            .or_insert(m.settings_file.as_str());
    }
    let patch = Patch {
        file: file.clone(),
        harness: profile.harness,
        edits: vec![edit],
    };
    let owners = members
        .iter()
        .map(|m| outranking(m, &patch.edits[0], defaults))
        .collect::<Result<Vec<_>, _>>()
        .map(|all| all.into_iter().flatten().collect::<IndexSet<String>>());
    if files.len() > 1 {
        let all: Vec<&str> = files.into_values().collect();
        let also = match &owners {
            Ok(o) if o.is_empty() => String::new(),
            Ok(o) => format!(
                ", and in {} where it is set",
                o.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
            ),
            Err(_) => ", and in any file that outranks them".into(),
        };
        return How::Manual {
            step: format!(
                "in {}{also}, set {}",
                all.join(" and "),
                patch.edits[0].text(profile.harness)
            ),
            reason: "its requests were copied into the histories of several profiles, so which one made them is unknown".into(),
        };
    }
    match owners.map(|o| o.into_iter().collect::<Vec<_>>()) {
        Ok(owners) if owners.is_empty() => How::Edit(patch),
        Ok(owners) => {
            let text = patch.edits[0].text(profile.harness);
            let them = owners.join(", ");
            let verb = if owners.len() == 1 { "sets" } else { "set" };
            How::Manual {
                step: format!("in {file}, and in {them} where it is set, set {text}"),
                reason: format!("{them} {verb} it too, which outranks {file}"),
            }
        }
        Err(e) => {
            let at = e
                .location
                .map_or_else(String::new, |l| format!(" {}", l.file));
            How::Manual {
                step: steps(&patch),
                reason: format!(
                    "{}{at}, so whether it overrides {file} is unknown",
                    e.message
                ),
            }
        }
    }
}

/// The files, or legacy Codex profile tables, that outrank the profile's settings file and
/// set what `edit` sets. Claude's `permissions.deny` rules from every file apply together,
/// so a rule added to the user file is never outranked.
fn outranking(profile: &Profile, edit: &Edit, defaults: bool) -> Result<Vec<String>, ScanError> {
    if profile.harness == Harness::Claude && edit.op == Op::Append {
        return Ok(vec![]);
    }
    let mut owners = vec![];
    for file in &profile.outranking_files {
        if sets(&crate::discovery::settings(file, profile.harness)?, edit) {
            owners.push(file.clone());
        }
    }
    if profile.harness == Harness::Codex && !defaults {
        let user = crate::discovery::settings(&profile.settings_file, Harness::Codex)?;
        for (name, table) in crate::controls::members(user.get("profiles")) {
            if sets(crate::controls::members(Some(table)), edit) {
                owners.push(format!("{}:profiles.{name}", profile.settings_file));
            }
        }
    }
    Ok(owners)
}

/// Whether a file that outranks the profile's own sets the switch `control` flips, or
/// whether that can't be read.
///
/// Any such file counts, even one that a higher file overrides back: the maintainer chose
/// to keep offering the switch in that case rather than resolve each chain here.
pub(crate) fn outranked(profile: &Profile, control: &Control) -> bool {
    let edit = Edit::from(control);
    // Claude's deny rules from every file apply together.
    if profile.harness == Harness::Claude && edit.op == Op::Append {
        return false;
    }
    let differs = |config: &Map<String, Value>| sets(config, &edit) && !sets_to(config, &edit);
    for file in &profile.outranking_files {
        match crate::discovery::settings(file, profile.harness) {
            Ok(config) if !differs(&config) => {}
            _ => return true,
        }
    }
    if profile.harness == Harness::Codex {
        let Ok(user) = crate::discovery::settings(&profile.settings_file, Harness::Codex) else {
            return true;
        };
        for (_, table) in crate::controls::members(user.get("profiles")) {
            if differs(crate::controls::members(Some(table))) {
                return true;
            }
        }
    }
    false
}

/// Whether `config` sets what `edit` sets to the same value: the key's value, or for a Codex
/// `[[skills.config]]` entry the one with the same `path`.
fn sets_to(config: &Map<String, Value>, edit: &Edit) -> bool {
    let mut value = config.get(&edit.path[0]);
    for key in &edit.path[1..] {
        value = value.and_then(|v| v.get(key));
    }
    match (edit.op == Op::Append, value) {
        (true, Some(Value::Array(items))) => items.iter().any(|i| match edit.value.get("path") {
            Some(path) => {
                i.get("path") == Some(path) && i.get("enabled") == edit.value.get("enabled")
            }
            None => *i == edit.value,
        }),
        (false, Some(value)) => *value == edit.value,
        _ => false,
    }
}

/// Whether `config` sets what `edit` sets: the same key, or for a list a Codex
/// `[[skills.config]]` entry with the same `path`.
fn sets(config: &Map<String, Value>, edit: &Edit) -> bool {
    let Some((last, parents)) = edit.path.split_last() else {
        return false;
    };
    let mut table = config;
    for key in parents {
        match table.get(key) {
            Some(Value::Object(next)) => table = next,
            _ => return false,
        }
    }
    let Some(value) = table.get(last) else {
        return false;
    };
    // A Codex skill entry is matched by its `path`; any other list a file sets replaces the
    // user's.
    match (edit.op == Op::Append, edit.value.get("path"), value) {
        (true, Some(key), Value::Array(items)) => items.iter().any(|i| i.get("path") == Some(key)),
        (true, Some(_), _) => false,
        _ => true,
    }
}

/// The profile whose controls a check reports, and every profile its line covers.
fn check_profiles(result: &CheckResult) -> (&str, &[String]) {
    match result {
        CheckResult::Ttl(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::Compaction(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::TurnEnd(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::Idle(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::T3Idle(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::Speed(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::Background(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::Keepalive(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::Memory(c) => (&c.base.profile, &c.base.profiles),
        CheckResult::Effort(c) => (&c.base.profile, &c.base.profiles),
    }
}

/// Whether `owner` is `key` in `file`, as `{file}:{key}`, maybe followed by a note such as
/// ` (default)`. Owners name the setting that decides the current value, so editing it is
/// enough: nothing of higher precedence sets it.
fn names(owner: &str, file: &str, key: &str) -> bool {
    owner
        .strip_prefix(file)
        .and_then(|rest| rest.strip_prefix(':'))
        .and_then(|rest| rest.strip_prefix(key))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(" ("))
}

/// The edits for the first `(key, edits)` whose key owns the setting, or else a step by hand.
fn owned(
    owner: &str,
    profile: &Profile,
    candidates: Vec<(String, Vec<Edit>)>,
    step: String,
) -> How {
    let file = &profile.settings_file;
    for (key, edits) in candidates {
        if names(owner, file, &key) {
            return How::Edit(Patch {
                file: file.clone(),
                harness: profile.harness,
                edits,
            });
        }
    }
    manual(owner, profile, step)
}

/// A change the owner's precedence keeps out of the profile's settings file.
fn manual(owner: &str, profile: &Profile, step: String) -> How {
    let file = &profile.settings_file;
    let variable = owner.split(" (").next().unwrap_or(owner);
    let reason = if !variable.is_empty()
        && variable
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        format!(
            "the {variable} environment variable sets it and outranks {file}; change it where it is exported"
        )
    } else if profile.t3.is_some() && !owner.starts_with(&format!("{file}:")) {
        format!("T3 sets it ({owner}), and token-max does not edit T3 settings")
    } else if owner.starts_with(&format!("{file}:")) {
        format!("token-max does not know how to edit {owner}")
    } else {
        format!("{owner} sets it; token-max edits only {file}")
    };
    How::Manual { step, reason }
}

/// How to set `advisorModel` to `model` where `owner` names it, in `profile`'s settings.
pub(crate) fn advisor_how(owner: &str, model: &str, profile: &Profile) -> How {
    let key = "advisorModel";
    owned(
        owner,
        profile,
        vec![(key.into(), vec![Edit::set(key, model)])],
        format!("set \"{key}\": \"{model}\""),
    )
}

/// How to move a Bash timeout cap to the one suggested, in `profile`'s settings; None when
/// it suggests no other cap.
pub(crate) fn bash_how(cap: &BashCap, profile: &Profile) -> Option<How> {
    let to = cap.suggested.filter(|to| *to != cap.current)?.to_string();
    let file = profile.settings_file.as_str();
    let step = format!("set {}", cap.replacement);
    let max = "BASH_MAX_TIMEOUT_MS";
    let mut how = owned(
        &cap.owner,
        profile,
        vec![(format!("env.{max}"), vec![env(max, &to)])],
        step.clone(),
    );
    // A default above the cap raises the cap again, so it comes down too, in the one edit.
    let default = "BASH_DEFAULT_TIMEOUT_MS";
    if let (How::Edit(patch), Some(control)) = (&mut how, &profile.bash)
        && cap.replacement.contains(default)
    {
        if !names(&control.default_owner, file, &format!("env.{default}")) {
            return Some(manual(&control.default_owner, profile, step));
        }
        patch.edits.push(env(default, &to));
    }
    Some(how)
}

/// How to raise a Claude profile's `cleanupPeriodDays` to `days`, in its settings file.
pub(crate) fn retention_how(control: &RetentionControl, days: u64, profile: &Profile) -> How {
    owned(
        &control.owner,
        profile,
        vec![(
            "cleanupPeriodDays".into(),
            vec![Edit::set("cleanupPeriodDays", days)],
        )],
        format!("set cleanupPeriodDays to {days}"),
    )
}

/// How to move a main-session default to Kixel's pick in `profile`'s settings,
/// the model and the effort in one edit; None when the default is the pick or one Kixel accepts.
pub(crate) fn default_how(control: &EffortControl, profile: &Profile) -> Option<How> {
    if crate::effort::accepted(control, profile.harness) {
        return None;
    }
    let ((model, effort), _) = crate::effort::pick(profile.harness)?;
    let file = profile.settings_file.as_str();
    // Each change: the setting that decides it, its edit when it is in `file`, and its step.
    let mut changes: Vec<(&str, Option<Edit>, String)> = vec![];
    // The pick's model may take its level from another setting than the current model's.
    let target = control.picked.as_deref().unwrap_or(control);
    // A Claude pick is unresolved only when a setting only it reads is invalid, and that
    // setting would decide its level, so it is fixed first. A Codex pick's unknown default
    // does not matter, as the edit names the level.
    if let Some(why) = target
        .unresolved
        .as_ref()
        .filter(|_| profile.harness == Harness::Claude)
    {
        return Some(How::Manual {
            step: format!(
                "fix {}, then set the default to {model} at {effort}",
                target.owner
            ),
            reason: why.clone(),
        });
    }
    if control.model.as_deref() != Some(model) {
        // As the settings will name it, which keeps a `[1m]` context window.
        let model = target.model.as_deref().unwrap_or(model);
        let owner = control.model_owner.as_str();
        let named = owner
            .strip_suffix(crate::effort::NULL_MODEL)
            .unwrap_or(owner);
        let (setting, edit) = if owner == crate::effort::RECORDED {
            (format!("{file}:model"), Some(Edit::set("model", model)))
        } else if names(owner, file, "model") {
            (named.to_string(), Some(Edit::set("model", model)))
        } else if profile.harness == Harness::Claude && names(owner, file, "env.ANTHROPIC_MODEL") {
            (owner.to_string(), Some(env("ANTHROPIC_MODEL", model)))
        } else {
            (named.to_string(), None)
        };
        let step = match &control.provider {
            // A cloud provider names its models its own way, which token-max does not write.
            Some(provider) => {
                format!("set {setting} to {model}, in {provider}'s spelling of that model")
            }
            None => format!("set {setting} to {model}"),
        };
        // The setting as a by-hand reason names it, without the null-model note.
        changes.push((named, edit, step));
    }
    if target.level.as_deref() != Some(effort) {
        let owner = target.owner.as_str();
        let setting = owner
            .strip_suffix(crate::effort::MODEL_DEFAULT)
            .unwrap_or(owner);
        let edit = setting
            .strip_prefix(file)
            .and_then(|rest| rest.strip_prefix(':'))
            .and_then(|key| effort_edit(profile.harness, key, effort));
        changes.push((owner, edit, format!("set {setting} to {effort}")));
    }
    // A cap below the pick's level would lower it again, and caps are raised by hand.
    for cap in &target.caps {
        if crate::effort::below(&cap.value, effort) {
            changes.push((
                cap.owner.as_str(),
                None,
                format!("raise {} to {effort}", cap.owner),
            ));
        }
    }
    let step = changes
        .iter()
        .map(|(_, _, step)| step.as_str())
        .collect::<Vec<_>>()
        .join(" and ");
    if let Some(provider) = &control.provider
        && control.model.as_deref() != Some(model)
    {
        return Some(How::Manual {
            step,
            reason: format!(
                "the profile runs on {provider}, whose model IDs token-max does not write"
            ),
        });
    }
    let mut edits = vec![];
    for (owner, edit, _) in changes {
        match edit {
            Some(edit) => edits.push(edit),
            None => return Some(manual(owner, profile, step)),
        }
    }
    Some(How::Edit(Patch {
        file: file.into(),
        harness: profile.harness,
        edits,
    }))
}

/// How to set the default subagent effort to `level` where `owner` sets it now: the
/// profile's own file is edited, any other owner is a step by hand.
pub(crate) fn subagent_effort_how(owner: &str, profile: &Profile, level: &str) -> How {
    let (key, edit) = match profile.harness {
        Harness::Claude => (
            "env.CLAUDE_CODE_SUBAGENT_EFFORT",
            env("CLAUDE_CODE_SUBAGENT_EFFORT", level),
        ),
        Harness::Codex => (
            "agents.default_subagent_reasoning_effort",
            Edit::set("agents.default_subagent_reasoning_effort", level),
        ),
        Harness::OpenCode | Harness::Antigravity => {
            unreachable!("OpenCode and Antigravity have no subagent effort control")
        }
    };
    // T3 keeps an instance's variables as entries named in a list.
    let step = match owner.rsplit_once(".environment.") {
        Some((list, key)) if list.contains(":providerInstances.") => {
            format!("set the {key} entry in {list}.environment to {level}")
        }
        _ => format!("set {owner} to {level}"),
    };
    owned(owner, profile, vec![(key.into(), vec![edit])], step)
}

/// The edit that sets a main-session default level at `key` in the profile's own file, or
/// None for a key token-max does not write.
fn effort_edit(harness: Harness, key: &str, level: &str) -> Option<Edit> {
    let set = |path: Vec<String>| Edit {
        path,
        value: level.into(),
        op: Op::Set,
    };
    match harness {
        // The user file's top-level `effortLevel` never decides the level of a current
        // model, which is all the pick names.
        Harness::Claude => {
            if key == "env.CLAUDE_CODE_EFFORT_LEVEL" {
                return Some(env("CLAUDE_CODE_EFFORT_LEVEL", level));
            }
            // A model's key can hold dots, such as a Bedrock ID, so it is not split.
            let model = key
                .strip_prefix("modelSettings.")?
                .strip_suffix(".effortLevel")?;
            Some(set(vec![
                "modelSettings".into(),
                model.into(),
                "effortLevel".into(),
            ]))
        }
        Harness::Codex => (key == "model_reasoning_effort").then(|| set(vec![key.into()])),
        Harness::OpenCode | Harness::Antigravity => None,
    }
}

/// The edit or step that makes a check's change in `profile`'s settings.
pub(crate) fn check_how(result: &CheckResult, profile: &Profile) -> How {
    let file = profile.settings_file.as_str();
    match result {
        CheckResult::Ttl(t) => {
            let Some(ttl) = t.base.recommended else {
                return unknown(&t.base.owner);
            };
            if t.harness == Harness::OpenCode {
                let key = crate::opencode::TTL_KEY;
                return owned(
                    &t.base.owner,
                    profile,
                    vec![(key.into(), vec![Edit::set(key, ttl.as_str())])],
                    format!("set {} to {}", t.base.owner, ttl.as_str()),
                );
            }
            let (key, variable) = match t.bucket {
                Bucket::Main => ("promptCacheTtl", "CLAUDE_CODE_PROMPT_CACHE_TTL"),
                Bucket::Subagent => (
                    "subagentPromptCacheTtl",
                    "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL",
                ),
            };
            let set = vec![Edit::set(key, ttl.as_str())];
            owned(
                &t.base.owner,
                profile,
                vec![
                    (key.into(), set.clone()),
                    // The setting outranks this variable, so setting it is enough.
                    ("env.ENABLE_PROMPT_CACHING_1H".into(), set),
                    (format!("env.{variable}"), vec![env(variable, ttl.as_str())]),
                ],
                format!("set {} to {}", t.base.owner, ttl.as_str()),
            )
        }
        CheckResult::Compaction(c) => match c.base.recommended {
            Some(window) => window_change(c, c.reowned.as_ref(), window, profile),
            None => unknown(&c.base.owner),
        },
        CheckResult::TurnEnd(c) => {
            let Some(percent) = c.base.recommended else {
                return unknown(&c.base.owner);
            };
            let key = crate::controls::TURN_END_KEY;
            owned(
                &c.base.owner,
                profile,
                vec![(key.into(), vec![Edit::set(key, percent)])],
                format!("set {} to {percent}", c.base.owner),
            )
        }
        CheckResult::Idle(c) => {
            let Some(on) = c.base.recommended else {
                return unknown(&c.base.owner);
            };
            owned(
                &c.base.owner,
                profile,
                vec![(
                    "idleCompaction".into(),
                    vec![Edit::set("idleCompaction", on)],
                )],
                format!("set {} to {on}", c.base.owner),
            )
        }
        CheckResult::T3Idle(c) => {
            let mode = c.base.recommended.map_or("unknown", |m| m.as_str());
            How::Manual {
                step: format!("set {} to {mode}", c.base.owner),
                reason: "token-max does not edit T3 settings".into(),
            }
        }
        CheckResult::Speed(s) => {
            let candidates = match profile.harness {
                Harness::Claude => vec![("fastMode".into(), vec![Edit::set("fastMode", false)])],
                Harness::Codex => vec![(
                    "service_tier".into(),
                    vec![Edit::set("service_tier", "default")],
                )],
                Harness::OpenCode | Harness::Antigravity => {
                    unreachable!("OpenCode and Antigravity have no speed control")
                }
            };
            owned(&s.base.owner, profile, candidates, s.replacement.clone())
        }
        CheckResult::Background(b) => {
            let (key, variable, off) = match b.feature {
                BackgroundFeature::PromptSuggestions => (
                    Some("promptSuggestionEnabled"),
                    "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION",
                    "false",
                ),
                BackgroundFeature::SessionRecaps => (
                    Some("awaySummaryEnabled"),
                    "CLAUDE_CODE_ENABLE_AWAY_SUMMARY",
                    "0",
                ),
                BackgroundFeature::GoalCheckIns => (None, "CLAUDE_CODE_GOAL_CHECKIN_MINUTES", "0"),
                BackgroundFeature::AutoRecaps => (Some("tui.auto_recap"), "", ""),
            };
            let owner = &b.base.owner;
            // Nothing sets this variable, so the profile's settings env can.
            if owner == &format!("{variable} (default)") {
                return How::Edit(Patch {
                    file: file.into(),
                    harness: profile.harness,
                    edits: vec![env(variable, off)],
                });
            }
            let mut candidates: Vec<(String, Vec<Edit>)> = key
                .map(|key| (key.to_string(), vec![Edit::set(key, false)]))
                .into_iter()
                .collect();
            if !variable.is_empty() {
                candidates.push((format!("env.{variable}"), vec![env(variable, off)]));
            }
            owned(
                owner,
                profile,
                candidates,
                off_step(&b.off, b.off_file.as_deref()),
            )
        }
        CheckResult::Memory(m) => {
            // Another file may set memories for some runs, such as a named profile or a
            // project whose trust is unrecorded: the user file alone may not turn it off.
            if m.unresolved.is_some() || !m.overrides.is_empty() {
                let mut step = off_step(&m.off, m.off_file.as_deref());
                if !m.overrides.is_empty() {
                    step = format!(
                        "{step}, and in {} where it sets memories",
                        m.overrides.join(", ")
                    );
                }
                let reason = match &m.unresolved {
                    Some(why) => why.clone(),
                    None => format!("{} may set memories too", m.overrides.join(", ")),
                };
                return How::Manual { step, reason };
            }
            let candidates = match m.harness {
                Harness::Claude => vec![
                    (
                        "autoMemoryEnabled".into(),
                        vec![Edit::set("autoMemoryEnabled", false)],
                    ),
                    (
                        "env.CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(),
                        vec![env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")],
                    ),
                ],
                Harness::Codex => vec![(
                    "features.memories".into(),
                    vec![Edit::set("features.memories", false)],
                )],
                Harness::OpenCode | Harness::Antigravity => {
                    unreachable!("OpenCode and Antigravity have no memory control")
                }
            };
            owned(
                &m.base.owner,
                profile,
                candidates,
                off_step(&m.off, m.off_file.as_deref()),
            )
        }
        CheckResult::Keepalive(k) => unknown(&k.base.owner),
        // Effort lines give no verdict, so they are never offered.
        CheckResult::Effort(e) => unknown(&e.base.owner),
    }
}

/// How to move a compaction line's window to `window`: where its owner holds it, or through
/// `reowned`, the plan for that window when `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` lowers it. A plan
/// that would move another model's trigger is left by hand.
pub(crate) fn window_change(
    c: &CompactionCheck,
    reowned: Option<&Reowned>,
    window: i64,
    profile: &Profile,
) -> How {
    let Some(reowned) = reowned.filter(|_| c.base.current != Some(window)) else {
        return window_how(c, window, profile);
    };
    let how = reown(reowned, profile);
    if reowned.unkept.is_empty() {
        return how;
    }
    let unkept = format!(
        "changing this window removes {}, and {}",
        crate::controls::PERCENT_KEY,
        reowned.unkept.join("; ")
    );
    match how {
        How::Edit(patch) => How::Manual {
            step: steps(&patch),
            reason: unkept,
        },
        // A step already by hand still warns that it moves another model's trigger.
        How::Manual { step, reason } => How::Manual {
            step,
            reason: format!("{reason}; {unkept}"),
        },
    }
}

/// The window change as steps by hand, for a window no edit is known to hold, keeping the
/// plan that removes the percentage override so the trigger lands on `window`.
pub(crate) fn window_by_hand(
    c: &CompactionCheck,
    reowned: Option<&Reowned>,
    window: i64,
    profile: &Profile,
    reason: &str,
) -> How {
    if profile.harness == Harness::Antigravity
        && let How::Manual { step, .. } = agy_window(profile, window)
    {
        return How::Manual {
            step,
            reason: reason.into(),
        };
    }
    if reowned.is_none() || c.base.current == Some(window) {
        return How::Manual {
            step: format!("set {} to {window}", c.base.owner),
            reason: reason.into(),
        };
    }
    match window_change(c, reowned, window, profile) {
        How::Edit(patch) => How::Manual {
            step: steps(&patch),
            reason: reason.into(),
        },
        How::Manual { step, reason: why } => How::Manual {
            step,
            reason: format!("{reason}; {why}"),
        },
    }
}

/// Antigravity's threshold moved to `window`, always by hand: only the environment holds it,
/// a T3 instance's own or the shell's that starts agy, and token-max edits neither.
fn agy_window(profile: &Profile, window: i64) -> How {
    let key = crate::antigravity::OVERRIDE;
    match &profile.t3 {
        Some(t3) => How::Manual {
            step: format!(
                "set the {key} entry's value in {}.environment to the string \"{window}\"",
                t3.idle_owner
            ),
            reason: "T3 holds the instance's environment, whose values are strings, and token-max does not edit T3 settings"
                .into(),
        },
        None => How::Manual {
            step: format!("export {key}={window} in the shell that starts agy"),
            reason: "only the environment sets Antigravity's threshold, and token-max does not edit a shell profile"
                .into(),
        },
    }
}

/// The edit that sets a compaction window where its owner holds it.
fn window_how(c: &CompactionCheck, window: i64, profile: &Profile) -> How {
    let file = profile.settings_file.as_str();
    let owner = &c.base.owner;

    let step = format!("set {owner} to {window}");
    if profile.harness == Harness::Antigravity {
        return agy_window(profile, window);
    }
    if profile.harness == Harness::Codex {
        let key = "model_auto_compact_token_limit";
        return owned(
            owner,
            profile,
            vec![(key.into(), vec![Edit::set(key, window)])],
            step,
        );
    }
    let mut candidates = vec![
        (
            "autoCompactWindow".into(),
            vec![Edit::set("autoCompactWindow", window)],
        ),
        (
            "env.CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(),
            vec![env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", &window.to_string())],
        ),
    ];
    // A model's own row, which owners name whole; model IDs may hold dots.
    let row = owner
        .strip_prefix(&format!("{file}:modelSettings."))
        .map(|rest| rest.split(" (").next().unwrap_or(rest))
        .and_then(|rest| rest.strip_suffix(".autoCompactWindow"));
    if let Some(model) = row {
        candidates.push((
            format!("modelSettings.{model}.autoCompactWindow"),
            vec![Edit {
                path: vec![
                    "modelSettings".into(),
                    model.into(),
                    "autoCompactWindow".into(),
                ],
                value: window.into(),
                op: Op::Set,
            }],
        ));
    }
    owned(owner, profile, candidates, step)
}

/// The edits that change a window under `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` so one setting owns
/// every trigger: each change the plan checked, as an edit to the profile's settings file, or a
/// step by hand for any other owner, which leaves the whole change by hand.
fn reown(reowned: &Reowned, profile: &Profile) -> How {
    let file = profile.settings_file.as_str();
    let mut foreign: Vec<(String, String)> = vec![];
    let mut edits = vec![];
    for change in &reowned.changes {
        let owner = change.owner();
        let mine = matches!(&change.source, crate::model::Source::File(f) if f == file);
        if !mine {
            let step = match (&change.source, &change.setting, change.value) {
                // T3 keeps an instance's variables as entries named in a list.
                (crate::model::Source::Instance { file, id }, Setting::Env(key), value) => {
                    let list = format!("{file}:providerInstances.{id}.environment");
                    match value {
                        Some(value) => format!("set the {key} entry in {list} to {value}"),
                        None => format!("remove the {key} entry from {list}"),
                    }
                }
                (_, _, Some(value)) => format!("set {owner} to {value}"),
                (_, _, None) => format!("remove {owner}"),
            };
            foreign.push((owner, step));
            continue;
        }
        let path: Vec<String> = match &change.setting {
            Setting::Window => vec!["autoCompactWindow".into()],
            Setting::Row(model) => vec![
                "modelSettings".into(),
                model.to_string(),
                "autoCompactWindow".into(),
            ],
            Setting::Env(key) => vec!["env".into(), key.clone()],
        };
        edits.push(match (change.value, &change.setting) {
            (None, _) => Edit::remove(&path.iter().map(String::as_str).collect::<Vec<_>>()),
            // A Claude settings file's `env` block holds strings.
            (Some(value), Setting::Env(_)) => Edit {
                path,
                value: value.to_string().into(),
                op: Op::Set,
            },
            (Some(value), _) => Edit {
                path,
                value: value.into(),
                op: Op::Set,
            },
        });
    }
    let patch = Patch {
        file: file.into(),
        harness: profile.harness,
        edits,
    };
    let Some((first, _)) = foreign.first() else {
        return How::Edit(patch);
    };
    let mut steps: Vec<String> = foreign.iter().map(|(_, step)| step.clone()).collect();
    if !patch.edits.is_empty() {
        steps.insert(0, self::steps(&patch));
    }
    let step = steps.join("; ");
    match manual(first, profile, String::new()) {
        How::Manual { reason, .. } => How::Manual { step, reason },
        How::Edit(_) => unreachable!("manual is never an edit"),
    }
}

/// A variable in a Claude settings file's `env` block, which holds strings.
fn env(variable: &str, value: &str) -> Edit {
    Edit {
        path: vec!["env".into(), variable.into()],
        value: value.into(),
        op: Op::Set,
    }
}

/// The step that turns a feature off, from the setting and the file it belongs in.
fn off_step(off: &str, file: Option<&str>) -> String {
    match file {
        Some(file) => format!("set {off} in {file}"),
        None => format!("set {off} where the environment is configured"),
    }
}

/// A recommendation without a value to set, which no current check produces.
fn unknown(owner: &str) -> How {
    How::Manual {
        step: format!("change {owner}"),
        reason: "the recommended value is unknown".into(),
    }
}

/// A fix as lines of text: a heading, then its edit or its step by hand.
#[cfg(test)]
pub struct Described {
    pub head: String,
    /// Each line, and whether it is a settings fragment that must not wrap.
    pub body: Vec<(String, bool)>,
}

/// How a fix reads as text, with paths under `home` shown from `~`.
#[cfg(test)]
pub fn describe(fix: &Fix, home: Option<&str>) -> Described {
    let kind = if fix.suggested {
        "worth considering"
    } else {
        "recommended"
    };
    let head = format!("{}: {} ({kind})", fix.name, fix.value);
    let body = match &fix.how {
        How::Edit(patch) => {
            let mut body = vec![(
                format!("In {}:", crate::report::home_path(home, &patch.file)),
                false,
            )];
            body.extend(
                patch
                    .edits
                    .iter()
                    .map(|e| (format!("  {}", e.text(patch.harness)), true)),
            );
            body
        }
        How::Manual { step, reason } => {
            vec![(
                home_in(&format!("By hand, since {reason}: {step}."), home),
                false,
            )]
        }
    };
    Described { head, body }
}

/// The name the closing steps give removing servers that are off already by hand.
const CLEANUP: &str = "MCP servers that are off";

/// The settings-file edits and steps by hand left to make, which a report or walk lists once,
/// at its end: each file's edits, then the steps.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Remaining {
    /// The SSH destination whose these are, which names the steps; none for this host's.
    host: Option<String>,
    files: Vec<Unmade>,
    /// Each change made by hand: its name, the step, and why the doctor cannot take it.
    steps: Vec<(String, String, String)>,
}

/// One file's edits left to make.
#[derive(Debug, Serialize, Deserialize)]
struct Unmade {
    /// As shown, such as `devbox:~/.claude/settings.json`.
    file: String,
    harness: Harness,
    /// Each edit once.
    edits: Vec<Edit>,
    /// Each MCP server entry to remove, as a person finds it in the file.
    removals: Vec<String>,
}

impl Remaining {
    /// The edits and steps of `fixes`, their files named as `style` names them.
    pub fn of<'a>(fixes: impl IntoIterator<Item = &'a Fix>, style: &Style) -> Self {
        let mut remaining = Remaining {
            host: style.host.clone(),
            ..Remaining::default()
        };
        for fix in fixes {
            match &fix.how {
                How::Edit(patch) => {
                    let unmade = remaining.file(&style.file(&patch.file), patch.harness);
                    for edit in &patch.edits {
                        if !unmade.edits.contains(edit) {
                            unmade.edits.push(edit.clone());
                        }
                    }
                }
                How::Manual { step, reason } => remaining.step(&fix.name, step, reason, style),
            }
        }
        remaining
    }

    /// Each of `fixes`' edits or step apart, with the report lines it comes from, by which
    /// `--check` selects it.
    pub fn each(fixes: &[Fix], style: &Style) -> Vec<(Vec<Origin>, Remaining)> {
        fixes
            .iter()
            .map(|fix| (fix.origins.clone(), Remaining::of([fix], style)))
            .collect()
    }

    /// Add `other`'s edits and steps after these, each edit once, as [`Remaining::of`]
    /// would list both's changes.
    pub fn merge(&mut self, other: &Remaining) {
        if self.host.is_none() {
            self.host.clone_from(&other.host);
        }
        for theirs in &other.files {
            let unmade = self.file(&theirs.file, theirs.harness);
            for edit in &theirs.edits {
                if !unmade.edits.contains(edit) {
                    unmade.edits.push(edit.clone());
                }
            }
            for removal in &theirs.removals {
                if !unmade.removals.contains(removal) {
                    unmade.removals.push(removal.clone());
                }
            }
        }
        self.steps.extend(other.steps.iter().cloned());
    }

    /// Add the step by hand `name` takes, and why the doctor cannot take it.
    fn step(&mut self, name: &str, step: &str, reason: &str, style: &Style) {
        self.steps.push((
            name.into(),
            home_in(step, style.home.as_deref()),
            home_in(reason, style.home.as_deref()),
        ));
    }

    /// The edits left in `file`, empty until one is added.
    fn file(&mut self, file: &str, harness: Harness) -> &mut Unmade {
        let at = match self.files.iter().position(|u| u.file == file) {
            Some(at) => at,
            None => {
                self.files.push(Unmade {
                    file: file.into(),
                    harness,
                    edits: vec![],
                    removals: vec![],
                });
                self.files.len() - 1
            }
        };
        &mut self.files[at]
    }

    /// Add removing an MCP server's `entry`, its file named as `style` names it.
    fn remove(&mut self, entry: &Entry, style: &Style) {
        let text = format!("remove {}", entry.text());
        let unmade = self.file(&style.file(&entry.file), entry.harness);
        if !unmade.removals.contains(&text) {
            unmade.removals.push(text);
        }
    }

    /// Each file with its lines: one per key, or each edit's exact JSON or TOML under
    /// `details`, then its removals.
    pub(crate) fn files(&self, details: bool) -> impl Iterator<Item = (&str, Vec<String>)> {
        self.files.iter().map(move |u| {
            let mut lines = match details {
                true => u.edits.iter().map(|e| e.text(u.harness)).collect(),
                false => keys(u.harness, &u.edits),
            };
            lines.extend(u.removals.iter().cloned());
            (u.file.as_str(), lines)
        })
    }

    /// Each change made by hand: its name, the step, and why the doctor cannot take it.
    pub(crate) fn steps(&self) -> &[(String, String, String)] {
        &self.steps
    }

    /// The SSH destination whose steps these are; none for this host's.
    pub(crate) fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }
}

/// One line per key a file's edits touch: a list's added members on one line, and settings
/// under one parent set to one value, such as skills turned off, together.
fn keys(harness: Harness, edits: &[Edit]) -> Vec<String> {
    enum Key<'a> {
        /// The list's path and the members added to it.
        List(&'a [String], Vec<&'a Value>),
        /// The parent's path, the value, and each child's name set to it.
        Set(&'a [String], &'a Value, Vec<&'a str>),
        Remove(&'a [String]),
    }
    let mut keys: Vec<Key> = vec![];
    for edit in edits {
        match edit.op {
            Op::Append => {
                let list = keys.iter_mut().find_map(|k| {
                    matches!(k, Key::List(p, _) if *p == edit.path.as_slice()).then_some(k)
                });
                match list {
                    Some(Key::List(_, members)) => members.push(&edit.value),
                    _ => keys.push(Key::List(&edit.path, vec![&edit.value])),
                }
            }
            Op::Set => {
                let Some((name, parent)) = edit.path.split_last() else {
                    continue;
                };
                // Top-level settings stay apart, since they share no parent to name.
                let siblings = keys.iter_mut().find(|k| {
                    matches!(k, Key::Set(p, v, _)
                        if !parent.is_empty() && *p == parent && **v == edit.value)
                });
                match siblings {
                    Some(Key::Set(_, _, names)) => names.push(name),
                    _ => keys.push(Key::Set(parent, &edit.value, vec![name])),
                }
            }
            Op::Remove => keys.push(Key::Remove(&edit.path)),
        }
    }
    // A key that is not bare, such as a model name with a dot, is quoted so it reads as one.
    let path = |path: &[String]| -> String {
        path.iter()
            .map(|k| crate::context::toml_key(k))
            .collect::<Vec<_>>()
            .join(".")
    };
    let value = |value: &Value| -> String {
        match harness {
            Harness::Claude | Harness::OpenCode | Harness::Antigravity => value.to_string(),
            Harness::Codex => toml_value(value).to_string(),
        }
    };
    // A string member reads as its text; any other keeps its shape, such as a denied server's
    // `{"serverName": ...}`, so a person adding it by hand adds what the setting expects.
    let member = |m: &Value| match m {
        Value::String(s) => s.clone(),
        _ => value(m),
    };
    let count = |n: usize| {
        if n > 1 {
            format!(" ({n})")
        } else {
            String::new()
        }
    };
    keys.into_iter()
        .map(|key| match key {
            Key::List(p, members) => format!(
                "{} += {}{}",
                path(p),
                members
                    .iter()
                    .map(|m| member(m))
                    .collect::<Vec<_>>()
                    .join(", "),
                count(members.len())
            ),
            Key::Set(parent, v, names) => {
                let names: Vec<String> = names.iter().map(|n| path(&[n.to_string()])).collect();
                let child = match names.as_slice() {
                    [one] => one.clone(),
                    many => format!("{{{}}}", many.join(", ")),
                };
                let key = match parent {
                    [] => child,
                    parent => format!("{}.{child}", path(parent)),
                };
                format!("{key} = {}{}", value(v), count(names.len()))
            }
            Key::Remove(p) => format!("remove {}", path(p)),
        })
        .collect()
}

/// How the walk prints.
#[derive(Clone)]
pub struct Style {
    pub color: bool,
    /// Use Unicode decorations such as arrows.
    pub unicode: bool,
    pub width: Option<usize>,
    /// The home directory, which paths are shown from as `~`.
    pub home: Option<String>,
    /// The SSH destination whose files these are, which names them; none for this host's.
    pub host: Option<String>,
}

/// Cells every line of the walk is indented by, as the report's are.
const MARGIN: usize = crate::report::MARGIN;
/// A card's figure is aligned to the right of this many cells, or of a narrower terminal,
/// and its paragraphs wrap there.
const CARD_CELLS: usize = 88;

/// A question of the walk as a card: a heading with its figure at the right, the change,
/// then labeled paragraphs.
pub(crate) struct Card<'a> {
    /// Such as "[1/4]".
    pub(crate) counter: String,
    pub(crate) name: &'a str,
    /// What it saves, such as "saves $206/mo", and its share of this host's spend.
    pub(crate) saving: Option<(String, String)>,
    /// Shown instead of a saving, such as "saving not measured".
    pub(crate) no_saving: &'a str,
    /// The current value and the offered one, such as "on → off"; empty with none to offer.
    pub(crate) value: String,
    pub(crate) standing: Standing,
    /// Labeled paragraphs, such as ("What", ...) and ("Why", ...).
    pub(crate) rows: Vec<(&'a str, String)>,
}

/// How strongly a card's change is put.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Measured to save.
    Recommended,
    /// Measured, with a cost only the person can weigh.
    Considered,
    /// `vibes`' advice, which nothing measured backs: no verdict.
    Advice,
}

impl Standing {
    fn of(suggested: bool) -> Self {
        if suggested {
            Standing::Considered
        } else {
            Standing::Recommended
        }
    }
}

/// A prompt: its question, and whether it offers to split a section into its changes.
pub(crate) struct Prompt {
    text: String,
    split: bool,
}

impl Style {
    /// Spans wrapped `indent` cells in, rows after the first at `continuation` when given,
    /// each styled on a color terminal, ending with a line break.
    pub(crate) fn spans<T: AsRef<str>>(
        &self,
        spans: &[(T, &str)],
        width: Option<usize>,
        indent: usize,
        continuation: Option<usize>,
    ) -> String {
        let options = WrapOptions {
            width,
            indent,
            continuation,
        };
        format!("{}\n", wrap_escaped(spans, options, self.color))
    }

    /// A line of the walk, inside its margin.
    pub(crate) fn line(&self, text: &str) -> String {
        self.spans(&[(text, "")], self.width, MARGIN, None)
    }

    /// Secondary text, such as what the walk left out.
    pub(crate) fn dim(&self, text: &str) -> String {
        self.spans(&[(text, DIM)], self.width, MARGIN, None)
    }

    /// A raw line, such as a settings fragment, that stays whole so it can be copied.
    fn raw(&self, text: &str, indent: usize, style: &str) -> String {
        let text = paint(&terminal_text(text), style, self.color);
        format!("{}{text}\n", " ".repeat(indent))
    }

    /// The walk's heading: how many questions about how many changes, then that nothing is
    /// written before the confirm, with a blank line around it.
    pub(crate) fn headline(&self, text: &str) -> String {
        format!(
            "\n{}{}",
            self.spans(&[(text, BOLD)], self.width, MARGIN, None),
            self.dim("Nothing is written until you confirm the list at the end.")
        )
    }

    /// A question, bold, then its answers, dim.
    pub(crate) fn prompt(&self, question: &str, split: bool) -> Prompt {
        let options = if split {
            "[y]es, [n]o, [s]plit, [q]uit"
        } else {
            "[y]es, [n]o, [q]uit"
        };
        Prompt {
            text: self.ask(question, options),
            split,
        }
    }

    /// `question` and its `options` as the walk asks them, ready for an answer on the line.
    pub(crate) fn ask(&self, question: &str, options: &str) -> String {
        let text = self.spans(
            &[(question, BOLD), (" ", ""), (options, DIM), (":", "")],
            self.width,
            MARGIN,
            None,
        );
        format!("{} ", text.trim_end_matches('\n'))
    }

    fn arrow(&self) -> &'static str {
        if self.unicode { "→" } else { "->" }
    }

    /// The cells a card lays out in.
    fn card_width(&self) -> Option<usize> {
        self.width.map(|w| w.min(CARD_CELLS))
    }

    /// A card: the counter and name with the saving at the right, then the change with its
    /// colored verdict, then each labeled paragraph hanging under its label.
    pub(crate) fn card(&self, card: &Card<'_>) -> String {
        let width = self.card_width();
        let body = MARGIN + crate::terminal::cells(&card.counter) + 1;
        let (figure, share) = match &card.saving {
            Some((figure, share)) => (figure.as_str(), share.as_str()),
            None => (card.no_saving, ""),
        };
        let share = if share.is_empty() {
            String::new()
        } else {
            format!("  {share}")
        };
        let used = body
            + crate::terminal::cells(card.name)
            + crate::terminal::cells(figure)
            + crate::terminal::cells(&share);
        // Right-aligned when it fits; otherwise two spaces after the name.
        let gap = " ".repeat(width.map_or(2, |w| w.saturating_sub(used).max(2)));
        let figure_style = if card.saving.is_some() { GREEN } else { DIM };
        let counter = format!("{} ", card.counter);
        let mut text = self.spans(
            &[
                (counter.as_str(), DIM),
                (card.name, BOLD),
                (gap.as_str(), ""),
                (figure, figure_style),
                (share.as_str(), DIM),
            ],
            width,
            MARGIN,
            Some(body),
        );
        let (verdict, color) = match card.standing {
            Standing::Recommended => ("Recommended", RED),
            Standing::Considered => ("Worth considering", YELLOW),
            Standing::Advice => ("", ""),
        };
        let value = match (card.value.as_str(), verdict) {
            (value, "") => value.to_string(),
            (value, _) => format!("{value}  "),
        };
        if !value.is_empty() {
            text += &self.spans(&[(value.as_str(), ""), (verdict, color)], width, body, None);
        }
        let label = card
            .rows
            .iter()
            .map(|(l, _)| crate::terminal::cells(l))
            .max()
            .unwrap_or(0)
            + 2;
        for (name, row) in &card.rows {
            let name = format!("{name:<label$}");
            text += &self.spans(&[(&name, DIM), (row, "")], width, body, Some(body + label));
        }
        text
    }

    /// A change as the walk offers it, its counter `counter`: what it does and the evidence
    /// behind it, or the step to take by hand when it cannot be made here.
    fn entry(&self, fix: &Fix, counter: &str, host: Option<&str>) -> String {
        let mut rows = vec![];
        if let Some(host) = host {
            rows.push(("Host", host.to_string()));
        }
        if !fix.profile.is_empty() {
            rows.push(("Profile", fix.profile.clone()));
        }
        if !fix.what.is_empty() {
            rows.push(("What", fix.what.clone()));
        }
        let why = why(&fix.evidence);
        if !why.is_empty() {
            rows.push(("Why", home_in(why, self.home.as_deref())));
        }
        self.card(&Card {
            counter: counter.into(),
            name: &fix.name,
            saving: saving(fix.verb, fix.saving, fix.margin, fix.share),
            no_saving: "saving not measured",
            value: fix.value.clone(),
            standing: Standing::of(fix.suggested),
            rows,
        })
    }

    /// A file as the person knows it, from `~`.
    fn path(&self, path: &str) -> String {
        crate::report::home_path(self.home.as_deref(), path)
    }

    /// A file to write, from `~` and after its host's name as `scp` names it, such as
    /// `devbox:~/.claude/settings.json`.
    pub(crate) fn file(&self, path: &str) -> String {
        match &self.host {
            Some(host) => format!("{host}:{}", self.path(path)),
            None => self.path(path),
        }
    }
}

/// What a change saves, such as ("saves $12/mo", "3%"), or none when it was not measured.
fn saving(
    verb: &str,
    usd: Option<f64>,
    margin: Option<Margin>,
    share: Option<Portion>,
) -> Option<(String, String)> {
    usd.map(|usd| {
        (
            format!("{verb} {}", approx(usd, margin, "/mo")),
            share.and_then(share_text).unwrap_or_default(),
        )
    })
}

/// Evidence without its closing sentence naming the setting, such as "Set in
/// ~/.claude/settings.json:promptCacheTtl.", which the edit shown after it already names.
pub(crate) fn why(evidence: &str) -> &str {
    ["Set ", "Turn off: ", "Hide it from the model: "]
        .iter()
        .filter_map(|lead| evidence.rfind(&format!(" {lead}")))
        .max()
        .filter(|&at| {
            let last = &evidence[at + 1..];
            last.ends_with('.') && !last[..last.len() - 1].contains(". ")
        })
        .map_or(evidence, |at| &evidence[..at])
}

/// `text` with every path under `home` shown from `~`.
pub(crate) fn home_in(text: &str, home: Option<&str>) -> String {
    match home {
        Some(dir) => text
            .replace(&format!("{dir}/"), "~/")
            .replace(&format!("{dir}\\"), "~\\"),
        None => text.to_string(),
    }
}

/// ", 3% of this host's spend", or nothing when the spend is unknown; `whose` names the
/// host or hosts, such as "this host's".
fn share_of(share: Option<Portion>, whose: &str) -> String {
    share
        .and_then(share_text)
        .map_or_else(String::new, |s| format!(", {s} of {whose} spend"))
}

/// A settings file the walk may write.
#[derive(Clone, Debug)]
struct Target {
    /// The file as its profile names it.
    file: String,
    /// Where an edit lands: the file, or the end of its symlinks.
    resolved: PathBuf,
    /// The file as the filesystem resolves it, shared by every name for it.
    identity: PathBuf,
    harness: Harness,
    /// Its text when the walk began; None when it did not exist.
    before: Option<String>,
    /// Whether it is a profile's Claude Code state file: read up to
    /// [`crate::safe::MAX_STATE_BYTES`] and written under Claude Code's lock, re-read
    /// first, since Claude Code rewrites it while it runs.
    lock: bool,
}

/// Why the doctor cannot write a settings file, and the file to edit by hand instead.
#[derive(Debug)]
struct Refused {
    reason: String,
    /// The end of the file's symlinks when they resolve, else the file as named.
    file: String,
}

impl Target {
    /// The file as it is now, or why the doctor cannot write it. `state` says whether it
    /// is a profile's Claude Code state file, which its MCP server entries name.
    fn open(file: &str, harness: Harness, state: bool) -> Result<Target, Refused> {
        let path = Path::new(file);
        let link = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        let resolved = if link {
            fs::canonicalize(path).map_err(|e| Refused {
                reason: match e.kind() {
                    ErrorKind::NotFound => format!("{file} is a symlink to a missing file"),
                    _ => format!("{file} cannot be resolved ({e})"),
                },
                file: file.into(),
            })?
        } else {
            path.to_path_buf()
        };
        let shown = resolved.display().to_string();
        let refused = |reason: String| Refused {
            reason,
            file: shown.clone(),
        };
        let before = match crate::safe::read_regular_capped(&resolved, Self::budget(state)) {
            Ok(bytes) => Some(
                String::from_utf8(bytes)
                    .map_err(|_| refused(format!("{shown} is not UTF-8 text")))?,
            ),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(refused(format!("{shown} cannot be read ({e})"))),
        };
        let directory = resolved.parent().filter(|d| !d.as_os_str().is_empty());
        let directory = directory.unwrap_or(Path::new("."));
        if !writable(directory) || (before.is_some() && !writable(&resolved)) {
            return Err(refused(format!("{shown} is read-only")));
        }
        Ok(Target {
            file: file.into(),
            identity: identity(&resolved),
            resolved,
            harness,
            before,
            lock: state,
        })
    }

    /// Read the file again, as it is now.
    fn reread(&mut self) -> io::Result<()> {
        self.before =
            match crate::safe::read_regular_capped(&self.resolved, Self::budget(self.lock)) {
                Ok(bytes) => Some(
                    String::from_utf8(bytes)
                        .map_err(|_| io::Error::other("it is not UTF-8 text"))?,
                ),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
        Ok(())
    }

    /// Whether the file is still as the walk found it.
    fn unchanged(&self) -> io::Result<bool> {
        let now = match crate::safe::read_regular_capped(&self.resolved, Self::budget(self.lock)) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(now.as_deref() == self.before.as_deref().map(str::as_bytes))
    }

    /// The most of the file the doctor reads: a profile's Claude Code state file may grow
    /// far past any settings file.
    fn budget(state: bool) -> u64 {
        if state {
            crate::safe::MAX_STATE_BYTES
        } else {
            crate::safe::MAX_CONFIG_BYTES
        }
    }

    /// Where the backup of this file goes, when doctor is to make one: beside the file
    /// itself, as it was before the change. A file that does not exist yet has nothing to
    /// keep. Even a file git keeps is backed up: asking git would run whatever the
    /// repository configures, such as `core.fsmonitor`, before the person said yes.
    fn backup(&self) -> Option<PathBuf> {
        self.before.as_ref()?;
        let mut name = self.resolved.file_name()?.to_os_string();
        name.push(".token-max.bak");
        Some(self.resolved.with_file_name(name))
    }

    /// Copy the file as the walk read it to a temporary sibling, to become its backup once
    /// the write commits.
    fn stage_backup(&self) -> io::Result<Option<Staged>> {
        let (Some(bak), Some(before)) = (self.backup(), &self.before) else {
            return Ok(None);
        };
        let name = bak.file_name().unwrap_or_default().to_string_lossy();
        let temp = bak.with_file_name(format!(".{name}-{}", crate::safe::unique()));
        let existing = fs::metadata(&self.resolved).ok();
        create_copy(&temp, existing.as_ref(), before.as_bytes(), Purpose::Backup)?;
        Ok(Some(Staged {
            temp,
            bak,
            keep: false,
        }))
    }

    /// Replace the file with `text` atomically, keeping its permissions and any symlink,
    /// while `lock`, when given, is still held.
    fn write(&self, text: &str, lock: Option<&Lock>) -> io::Result<()> {
        let name = self
            .resolved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let temp = self
            .resolved
            .with_file_name(format!(".{name}.token-max-{}", crate::safe::unique()));
        let existing = fs::metadata(&self.resolved).ok();
        create_copy(
            &temp,
            existing.as_ref(),
            text.as_bytes(),
            Purpose::Replacement,
        )?;
        let result = (|| {
            // Check again just before replacing it, so a write by another tool since the
            // walk's check is kept rather than overwritten.
            if !self.unchanged()? {
                return Err(io::Error::other("it changed while token-max was writing"));
            }
            if lock.is_some_and(|l| !l.held()) {
                return Err(io::Error::other(
                    "another program took over its lock while token-max was writing",
                ));
            }
            fs::rename(&temp, &self.resolved)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

/// A backup written beside its file, waiting for the file's own write to commit; dropped
/// uncommitted, it leaves the earlier backup as it was.
#[derive(Debug)]
struct Staged {
    temp: PathBuf,
    bak: PathBuf,
    /// Set when the commit failed after its file was written, so the copy is the only
    /// record of the file as it was.
    keep: bool,
}

impl Staged {
    /// Replace the earlier backup with this one; the drop then finds nothing left to remove.
    /// A failure keeps the staged copy, which the caller names.
    fn commit(mut self) -> io::Result<()> {
        let result = fs::rename(&self.temp, &self.bak);
        self.keep = result.is_err();
        result
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// What a copy [`create_copy`] makes is for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Purpose {
    /// The file's new contents, which take its permissions.
    Replacement,
    /// The file as it was, which only its owner may read or write, since nothing else needs
    /// a stale copy of what may hold credentials.
    Backup,
}

/// Create `temp`, which must not exist, holding `bytes`, with the owner and permissions of
/// `existing` when given. A failure leaves no `temp` that this call made.
/// Settings can hold credentials, so the copy starts readable by its owner alone and takes
/// the replaced file's owner and group before its permissions: group bits copied onto
/// another group would widen who can read it.
fn create_copy(
    temp: &Path,
    existing: Option<&fs::Metadata>,
    bytes: &[u8],
    purpose: Purpose,
) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(temp)?;
    fill(file, existing, bytes, purpose).inspect_err(|_| {
        let _ = fs::remove_file(temp);
    })
}

/// Give `file` its owner and permissions, then its contents.
fn fill(
    mut file: fs::File,
    existing: Option<&fs::Metadata>,
    bytes: &[u8],
    purpose: Purpose,
) -> io::Result<()> {
    if let Some(metadata) = existing {
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mut permissions = metadata.permissions();
            let made = file.metadata()?;
            if (made.uid(), made.gid()) != (metadata.uid(), metadata.gid()) {
                std::os::unix::fs::fchown(&file, Some(metadata.uid()), Some(metadata.gid()))
                    .map_err(|e| {
                        io::Error::new(e.kind(), format!("cannot keep its owner and group: {e}"))
                    })?;
            }
            if purpose == Purpose::Backup {
                permissions.set_mode(permissions.mode() & 0o600);
            }
            permissions
        };
        #[cfg(not(unix))]
        let permissions = {
            let _ = purpose;
            metadata.permissions()
        };
        file.set_permissions(permissions)?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

/// Whether this process may write `path`.
#[cfg(unix)]
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

/// Whether this process may write `path`; Windows marks read-only files, and ignores the
/// mark on directories.
#[cfg(not(unix))]
fn writable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_dir() || !m.permissions().readonly())
}

/// Minimum saving every 30 days to ask a question or unfold a checklist entry by default.
pub(crate) const ASKED_USD: f64 = 1.0;

/// Whether the walk offers `fix` as an edit: a member whose file refuses its edit becomes a
/// step by hand, outside its section's question.
pub(crate) fn offered(fix: &Fix) -> bool {
    match &fix.how {
        How::Edit(patch) => Target::open(&patch.file, patch.harness, false)
            .is_ok_and(|target| apply(&target, &patch.edits, &[]).is_ok()),
        How::Manual { .. } => false,
    }
}

/// What `fix`'s section of `fixes` saves together, when the walk offers `fix` as an edit:
/// `fix` and the other edits in `fixes` it joins whose files take them, as `Owner::new`
/// checks each offer. None for a step by hand, which joins no section.
pub(crate) fn section_total(fix: &Fix, fixes: &[Fix]) -> Option<Total> {
    if !offered(fix) {
        return None;
    }
    let section: Vec<Fix> = std::iter::once(fix)
        .chain(
            fixes
                .iter()
                .filter(|f| *f != fix && f.joins(fix) && offered(f)),
        )
        .cloned()
        .collect();
    Some(Total::of(&section))
}

/// A file's accepted changes: settings to set, and MCP server entries to remove.
#[derive(Debug)]
struct Pending {
    /// The target's index among the host's, which a failed write names.
    index: usize,
    target: Target,
    edits: Vec<Edit>,
    removals: Vec<Entry>,
}

impl Pending {
    /// Each removal, and each edit not under one: a server's removal deletes the table its
    /// own `enabled = false` edit lands in, so the two write as one change.
    fn changes(&self) -> usize {
        let removed = |e: &&Edit| self.removals.iter().any(|r| e.path.starts_with(&r.path));
        self.edits.iter().filter(|e| !removed(e)).count() + self.removals.len()
    }
}

/// What the person accepted in the walk, and the files to write once they confirm.
#[derive(Debug)]
pub struct Plan {
    /// Each file with accepted changes, in the order first accepted.
    files: Vec<Pending>,
    /// What became of each change, by the report lines it came from.
    choices: Vec<(Origin, Choice)>,
}

impl Plan {
    /// What became of each change, by the report lines it came from.
    pub fn choices(&self) -> &[(Origin, Choice)] {
        &self.choices
    }

    /// How many files the plan writes.
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// How many settings the plan sets and entries it removes, as the write counts them.
    pub fn change_count(&self) -> usize {
        self.files.iter().map(Pending::changes).sum()
    }

    /// The lines whose changes the plan writes.
    pub fn accepted(&self) -> Vec<Origin> {
        self.choices
            .iter()
            .filter(|(_, c)| *c == Choice::Accepted)
            .map(|(o, _)| *o)
            .collect()
    }
}

/// The accepted changes' own savings: those measured, summed apart from those that hold only
/// when a default would be the other value, and how many were not measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Total {
    /// Savings measured whatever the defaults, in full or as the part that was priced.
    measured: Sum,
    /// How many of `measured` leave part of their cost unmeasured, so save at least their figure.
    partial: usize,
    /// Savings that hold only when an unset default would otherwise be the other value.
    up_to: Sum,
    unmeasured: usize,
}

/// Monthly savings added up, with their share of this host's spend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Sum {
    changes: usize,
    usd: f64,
    /// How far `usd` may be off, from the changes extrapolated over unpriced requests.
    margin: Option<Margin>,
    share: Portion,
    /// Whether some change's share of the host's spend is unknown.
    unknown_share: bool,
}

impl Sum {
    fn add(&mut self, usd: f64, margin: Option<Margin>, share: Option<Portion>) {
        self.changes += 1;
        self.usd += usd;
        self.margin = Margin::plus(self.margin, margin);
        match share {
            Some(share) => self.share = self.share + share,
            None => self.unknown_share = true,
        }
    }

    /// Another host's sum added to this one. Hosts are separate samples, so their margins
    /// combine in quadrature, and the share is set again once the hosts' spend is added.
    fn merge(&mut self, other: &Sum) {
        self.changes += other.changes;
        self.usd += other.usd;
        self.margin = Margin::independent(self.margin, other.margin);
    }

    /// Such as "$40/mo, 9% of this host's spend", or "~$40/mo ± $6" when extrapolated.
    fn text(&self, whose: &str) -> String {
        let share = share_of((!self.unknown_share).then_some(self.share), whose);
        format!("{}{share}", approx(self.usd, self.margin, "/mo"))
    }
}

/// One change's saving as a [`Total`] counts it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Saved {
    /// What it saves every 30 days, when measured.
    pub saving: Option<f64>,
    /// How far `saving` may be off when extrapolated over unpriced requests.
    pub margin: Option<Margin>,
    /// How the saving reads, such as "saves up to".
    pub verb: Known,
}

/// "1 change" or "2 changes".
fn changes(n: usize) -> String {
    plural(n, "change")
}

impl Total {
    /// What every change in `fixes` saves together.
    pub(crate) fn of(fixes: &[Fix]) -> Self {
        let mut total = Total::default();
        for fix in fixes {
            total.add(fix);
        }
        total
    }

    /// Another host's savings added to these.
    pub(crate) fn merge(&mut self, other: &Total) {
        self.measured.merge(&other.measured);
        self.up_to.merge(&other.up_to);
        self.partial += other.partial;
        self.unmeasured += other.unmeasured;
    }

    /// Set each saving's share to its part of `monthly`, the spend every 30 days of the hosts
    /// merged; unknown when it is none.
    pub(crate) fn set_share(&mut self, monthly: Rate) {
        for sum in [&mut self.measured, &mut self.up_to] {
            let share = monthly.share(sum.usd);
            sum.unknown_share = share.is_none();
            sum.share = share.unwrap_or_default();
        }
    }

    /// What the changes save every 30 days, a saving that depends on a default included;
    /// none when one was not measured.
    pub(crate) fn usd(&self) -> Option<f64> {
        (self.unmeasured == 0).then_some(self.measured.usd + self.up_to.usd)
    }

    /// Whether the walk asks about these changes as one question: they save at least
    /// `ASKED_USD` together, or one's saving was not measured.
    pub(crate) fn asked(&self) -> bool {
        self.usd().is_none_or(|usd| usd >= ASKED_USD)
    }

    fn add(&mut self, fix: &Fix) {
        let found = Saved {
            saving: fix.saving,
            margin: fix.margin,
            verb: fix.verb,
        };
        self.put(&found, fix.share);
    }

    /// A change found while checking, before the spend its share is of is known.
    pub fn count(&mut self, found: &Saved) {
        self.put(found, None);
    }

    fn put(&mut self, found: &Saved, share: Option<Portion>) {
        let Some(usd) = found.saving else {
            self.unmeasured += 1;
            return;
        };
        if found.verb == UP_TO {
            self.up_to.add(usd, found.margin, share);
            return;
        }
        self.measured.add(usd, found.margin, share);
        self.partial += usize::from(found.verb == AT_LEAST);
    }

    /// The changes' savings as a progress line tallies them: those measured, those that
    /// depend on the default they replace, and how many were not measured, each kept apart as
    /// the line under the headline keeps them; the count not measured joins the measured
    /// figure when there is one. `more` says they come on top of what the
    /// settings save already.
    pub(crate) fn tally(&self, more: bool) -> crate::totals::Tallied {
        let more = if more { " more" } else { "" };
        // Said with the measured figure, so a row too narrow for it drops both.
        let unmeasured = match self.unmeasured {
            0 => String::new(),
            n => format!(", {n} more not measured"),
        };
        let measured = (self.measured.changes > 0).then(|| {
            let partial = match self.partial {
                0 => String::new(),
                n => format!(", {n} priced in part"),
            };
            format!(
                "found {}{more}{partial}{unmeasured}",
                approx(self.measured.usd, self.measured.margin, "/mo")
            )
        });
        let up_to = (self.up_to.changes > 0).then(|| {
            format!(
                "found up to {}{more}{}",
                approx(self.up_to.usd, self.up_to.margin, "/mo"),
                crate::totals::BILLING
            )
        });
        let unmeasured = (self.unmeasured > 0 && measured.is_none())
            .then(|| format!("found {} not measured", changes(self.unmeasured)));
        crate::totals::Tallied {
            measured,
            up_to: up_to.into_iter().collect(),
            unmeasured,
        }
    }

    /// The measured savings and those that depend on the default they replace, each as a
    /// figure with its margin, such as `~$343/mo ± $12`; None where there are none.
    pub(crate) fn figures(&self) -> (Option<String>, Option<String>) {
        let figure = |s: &Sum| (s.changes > 0).then(|| approx(s.usd, s.margin, "/mo"));
        (figure(&self.measured), figure(&self.up_to))
    }

    /// How many changes were accepted.
    pub(crate) fn changes(&self) -> usize {
        self.measured.changes + self.up_to.changes + self.unmeasured
    }

    /// Such as "about $40/mo, 9% of this host's spend; overlapping changes may save less".
    fn amount(&self, whose: &str) -> String {
        let mut parts = vec![];
        if self.measured.changes > 0 {
            let usd = self.measured.text(whose);
            let mut text = if usd.starts_with(['<', '~']) {
                usd
            } else {
                format!("about {usd}")
            };
            if self.partial > 0 {
                let was = if self.partial == 1 { "was" } else { "were" };
                text += &format!(
                    ", more where {} {was} priced only in part",
                    changes(self.partial)
                );
            }
            parts.push(text);
        }
        if self.up_to.changes > 0 {
            parts.push(format!(
                "up to {}, from {} whose saving depends on the default it replaces",
                self.up_to.text(whose),
                changes(self.up_to.changes)
            ));
        }
        if self.unmeasured > 0 {
            let whose = if self.unmeasured == 1 {
                "whose saving was"
            } else {
                "whose savings were"
            };
            parts.push(format!("{} {whose} not measured", changes(self.unmeasured)));
        }
        // Each saving holds every other setting constant, so two may count the same requests.
        let overlap = if self.measured.changes + self.up_to.changes > 1 {
            "; overlapping changes may save less"
        } else {
            ""
        };
        format!("{}{overlap}", parts.join(", plus "))
    }

    /// The amount after `label`, as a sentence; empty when nothing was added.
    pub(crate) fn text(&self, label: &str, whose: &str) -> String {
        let amount = self.amount(whose);
        if amount.is_empty() {
            return amount;
        }
        format!("{label}: {amount}.")
    }
}

/// What the changes of `total` save together, as the line under the report's headline,
/// each percent of the spend of `whose`, counted from the defaults in a `--defaults` report;
/// empty when there is none.
pub fn total(total: &Total, defaults: bool, whose: &str) -> String {
    let lead = if defaults {
        "From the defaults, these"
    } else {
        "Together, these"
    };
    if total.changes() == 0 {
        String::new()
    } else if total.measured.changes + total.up_to.changes == 0 {
        if defaults {
            "From the defaults, no change's saving was measured.".into()
        } else {
            "No change's saving was measured.".into()
        }
    } else {
        format!("{lead} changes save {}.", total.amount(whose))
    }
}

/// One person's answer at a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Yes,
    No,
    Quit,
    /// Split a section, asking about each of its changes.
    Split,
}

/// Ask `prompt` until it gets an answer it takes; end of input is a quit.
pub(crate) fn answer(
    prompt: &Prompt,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<Answer> {
    loop {
        write!(output, "{}", prompt.text)?;
        output.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            writeln!(output)?;
            return Ok(Answer::Quit);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(Answer::Yes),
            "n" | "no" => return Ok(Answer::No),
            "q" | "quit" => return Ok(Answer::Quit),
            "s" | "split" if prompt.split => return Ok(Answer::Split),
            _ => {}
        }
    }
}

/// One profile root's transcripts, as the opening lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub harness: Harness,
    pub root: String,
    pub files: u64,
    pub bytes: u64,
}

impl Found {
    /// Each profile root's transcripts in `discovery`, a file shared by several profiles
    /// counted once, under the first; roots with no transcript are left out.
    pub fn list(discovery: &crate::discovery::Discovery) -> Vec<Found> {
        let roots: IndexMap<&str, (Harness, &str)> = discovery
            .profiles
            .iter()
            .map(|p| (p.id.as_str(), (p.harness, p.root.as_str())))
            .collect();
        let mut found: IndexMap<(Harness, &str), (u64, u64)> = IndexMap::default();
        for snapshot in &discovery.snapshots {
            let Some(&key) = snapshot
                .profiles
                .first()
                .and_then(|id| roots.get(id.as_str()))
            else {
                continue;
            };
            let (files, bytes) = found.entry(key).or_default();
            *files += 1;
            *bytes += snapshot.bytes;
        }
        found
            .into_iter()
            .map(|((harness, root), (files, bytes))| Found {
                harness,
                root: root.to_string(),
                files,
                bytes,
            })
            .collect()
    }
}

/// The wordmark's two rows: `token` in bold, `-max` in the logo's purple.
const WORDMARK: [(&str, &str); 2] = [
    ("▀█▀ █▀█ █▄▀ █▀▀ █▄ █ ", "▄▄ █▀▄▀█ ▄▀█ ▀▄▀"),
    (" █  █▄█ █ █ ██▄ █ ▀█ ", "   █ ▀ █ █▀█ █ █"),
];

/// What doctor shows on a terminal before it asks anything: its name, what it is about to
/// do, the transcripts it found on this host, and the SSH destinations it adds, or how to
/// add one.
pub fn opening(found: &[Found], destinations: &[String], style: &Style) -> String {
    let version = crate::build_info::VERSION;
    let mut out = String::from("\n");
    let art = crate::terminal::cells(WORDMARK[0].0) + crate::terminal::cells(WORDMARK[0].1);
    let fits = style
        .width
        .is_none_or(|w| w >= MARGIN + art + 3 + version.len());
    if style.unicode && fits {
        let tails = [("●", GREEN), (version, DIM)];
        for ((token, max), (tail, tail_style)) in WORDMARK.iter().zip(tails) {
            let spans = [
                (*token, BOLD),
                (*max, BRAND),
                ("  ", ""),
                (tail, tail_style),
            ];
            out.push_str(&style.spans(&spans, None, MARGIN, None));
        }
    } else {
        let spans = [("token", BOLD), ("-max", BRAND), (" ", ""), (version, DIM)];
        out.push_str(&style.spans(&spans, style.width, MARGIN, None));
    }
    out.push('\n');
    out.push_str(
        &style
            .line("About to scan this host's Claude Code and Codex transcripts for cost savings."),
    );
    out.push_str(&style.dim("Replays them at public API prices; prints no prompt or reply text."));
    out.push('\n');
    if found.is_empty() {
        out.push_str(&style.dim("No transcripts found on this host."));
    }
    let roots: Vec<String> = found
        .iter()
        .map(|f| home_in(&f.root, style.home.as_deref()))
        .collect();
    let counts: Vec<String> = found
        .iter()
        .map(|f| crate::report::count(f.files))
        .collect();
    let sizes: Vec<String> = found.iter().map(|f| crate::report::size(f.bytes)).collect();
    let widest = |column: &[String]| column.iter().map(|c| crate::terminal::cells(c)).max();
    let name_cells = found
        .iter()
        .map(|f| f.harness.product().len())
        .max()
        .unwrap_or(0);
    let root_cells = widest(&roots).unwrap_or(0);
    let count_cells = widest(&counts).unwrap_or(0);
    let size_cells = widest(&sizes).unwrap_or(0);
    let mark = if style.unicode { "✓ " } else { "" };
    let indent = MARGIN + crate::terminal::cells(mark);
    // "transcripts" is 11 cells, between a space and two.
    let table = indent + name_cells + 2 + root_cells + 2 + count_cells + 14 + size_cells;
    // A table wider than the terminal puts each root's figures on the line below it.
    let stacked = style.width.is_some_and(|w| table > w);
    for (((f, root), files), bytes) in found.iter().zip(&roots).zip(&counts).zip(&sizes) {
        let lead = format!("{:<name_cells$}  {}", f.harness.product(), root);
        let noun = if f.files == 1 {
            "transcript "
        } else {
            "transcripts"
        };
        let figures = format!("{files:>count_cells$} {noun}  {bytes:>size_cells$}");
        if stacked {
            let spans = [(mark, GREEN), (lead.as_str(), "")];
            out.push_str(&style.spans(&spans, style.width, MARGIN, Some(indent)));
            out.push_str(&style.spans(&[(figures.as_str(), BOLD)], None, indent, None));
        } else {
            let pad = " ".repeat(root_cells - crate::terminal::cells(root));
            let figures = format!("{pad}  {figures}");
            let spans = [(mark, GREEN), (lead.as_str(), ""), (figures.as_str(), BOLD)];
            out.push_str(&style.spans(&spans, None, MARGIN, None));
        }
    }
    if destinations.is_empty() {
        out.push_str(&style.spans(
            &[
                ("+ other machines: ", DIM),
                ("token-max doctor --ssh <host>", ""),
            ],
            style.width,
            MARGIN,
            None,
        ));
    }
    for destination in destinations {
        out.push_str(&style.spans(
            &[("+ ", DIM), (destination, ""), (" over SSH", DIM)],
            style.width,
            MARGIN,
            None,
        ));
    }
    out.push('\n');
    out
}

/// Asks how each Claude profile pays, one at a time across hosts, before the report, so its
/// main conversation's cache TTL is priced against the one default that applies. A skip
/// leaves a profile naming both defaults, and end of input skips the rest, on every host.
/// Nothing is stored: the next run asks again.
#[derive(Debug, Default)]
pub struct BillingQuestions {
    asked: bool,
    ended: bool,
}

impl BillingQuestions {
    /// Ask how the profile at `root` pays, shown from `style`'s home and after its host's
    /// name; none for a skip, or once input has ended.
    pub fn ask(
        &mut self,
        root: &str,
        style: &Style,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<Option<Billing>> {
        if self.ended {
            return Ok(None);
        }
        self.asked = true;
        // A destination's root is its own text.
        let profile = crate::safe::terminal_text(&style.file(root));
        let question = format!("How is {profile} paid for?");
        let prompt = style.ask(&question, "[p]lan, [a]PI key or usage credits, [s]kip");
        loop {
            write!(output, "{prompt}")?;
            output.flush()?;
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                writeln!(output)?;
                self.ended = true;
                return Ok(None);
            }
            match line.trim().to_ascii_lowercase().as_str() {
                "p" | "plan" => return Ok(Some(Billing::Plan)),
                "a" | "api" | "api key" | "usage credits" => return Ok(Some(Billing::Api)),
                "s" | "skip" => return Ok(None),
                _ => {}
            }
        }
    }

    /// Count a question asked outside [`BillingQuestions::ask`], so the report still follows
    /// as its own section.
    pub fn asked(&mut self) {
        self.asked = true;
    }

    /// Whether input ended, which skips every later question, on every host.
    pub fn is_ended(&self) -> bool {
        self.ended
    }

    /// Record that input ended at a question asked outside [`BillingQuestions::ask`].
    pub fn end(&mut self) {
        self.ended = true;
    }

    /// End the questions, so the report follows as its own section.
    pub fn finish(self, output: &mut impl Write) -> io::Result<()> {
        if self.asked {
            writeln!(output)?;
        }
        Ok(())
    }
}

/// One answer in the walk, by its place in a host's [`Offers`], so the host that owns the
/// files can replay the walk and make exactly the changes it offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Event {
    /// An offered change, answered yes or no.
    Choose { offer: usize, yes: bool },
    /// After a yes, also remove one of the entries the offer named.
    Remove { offer: usize, entry: usize },
    /// After a yes, also add one of the offer's `deniedMcpServers` entries.
    Deny { offer: usize, name: usize },
    /// Remove the configuration of an MCP server that is off already.
    Cleanup { entry: usize },
}

/// What one host's walk accepted so far, and the answers that accepted it.
#[derive(Debug, Default)]
pub struct Selection {
    /// Each target with accepted changes, by its index among the host's targets.
    accepted: Vec<(usize, Vec<Edit>, Vec<Entry>)>,
    choices: Vec<(Origin, Choice)>,
    total: Total,
    events: Vec<Event>,
    /// The offers answered yes, whose entries a removal may name.
    yes: Vec<usize>,
    /// How many `deniedMcpServers` entries were accepted.
    denials: usize,
}

impl Selection {
    /// The answers, in the order given.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// The accepted changes for `target`, empty until one is accepted.
    fn at(&mut self, target: usize) -> &mut (usize, Vec<Edit>, Vec<Entry>) {
        let found = self.accepted.iter().position(|(i, _, _)| *i == target);
        let at = found.unwrap_or_else(|| {
            self.accepted.push((target, vec![], vec![]));
            self.accepted.len() - 1
        });
        &mut self.accepted[at]
    }

    /// Record `event`, one of `offers`' changes, or why it names none.
    pub(crate) fn apply(&mut self, offers: &Offers, event: Event) -> Result<(), String> {
        let missing = || format!("the walk answered a change it was not offered ({event:?})");
        match event {
            Event::Choose { offer: index, yes } => {
                let offer = offers.offers.get(index).ok_or_else(missing)?;
                if yes {
                    self.yes.push(index);
                }
                let choice = if yes {
                    Choice::Accepted
                } else {
                    Choice::Declined
                };
                self.choices
                    .extend(offer.fix.origins.iter().map(|o| (*o, choice.clone())));
                if yes {
                    self.total.add(&offer.fix);
                    let How::Edit(patch) = &offer.fix.how else {
                        unreachable!("offers are edits")
                    };
                    self.at(offer.target).1.extend(patch.edits.iter().cloned());
                }
            }
            Event::Remove { offer, entry } => {
                if !self.yes.contains(&offer) {
                    return Err(format!(
                        "the walk removed an entry of a change it did not accept ({event:?})"
                    ));
                }
                let (target, entry) = offers
                    .offers
                    .get(offer)
                    .and_then(|o| o.entries.get(entry))
                    .ok_or_else(missing)?;
                self.remove(*target, entry);
            }
            Event::Deny { offer, name } => {
                if !self.yes.contains(&offer) {
                    return Err(format!(
                        "the walk blocked a server of a change it did not accept ({event:?})"
                    ));
                }
                let offer = offers.offers.get(offer).ok_or_else(missing)?;
                let name = offer.denials.get(name).ok_or_else(missing)?;
                let edits = &mut self.at(offer.target).1;
                let edit = deny(name);
                if !edits.contains(&edit) {
                    edits.push(edit);
                    self.denials += 1;
                }
            }
            Event::Cleanup { entry } => {
                let (target, entry) = offers.cleanup.get(entry).ok_or_else(missing)?;
                self.remove(*target, entry);
            }
        }
        self.events.push(event);
        Ok(())
    }

    fn remove(&mut self, target: usize, entry: &Entry) {
        let removals = &mut self.at(target).2;
        if !removals.contains(entry) {
            removals.push(entry.clone());
        }
    }

    /// Each target with accepted changes, by its index among the host's targets.
    pub fn targets(&self) -> Vec<usize> {
        self.accepted.iter().map(|(t, _, _)| *t).collect()
    }

    /// The edits and steps the walk left to make on the host whose changes are `offers`:
    /// each offer not accepted, each accepted one in a target `landed` names neither written
    /// nor unknown, and each step by hand.
    pub fn unwritten(&self, offers: &Offers, landed: &Landed, style: &Style) -> Remaining {
        let mut remaining = Remaining::of(&offers.by_hand, style);
        // What the walk wrote to a target, or may have, if anything.
        let written = |target: usize| {
            self.accepted
                .iter()
                .find(|(t, _, _)| *t == target && landed.touched(target))
                .map(|(_, edits, removals)| (edits, removals))
        };
        // Each edit not written, leaving out one a declined change shares with a written one.
        for offer in &offers.offers {
            let How::Edit(patch) = &offer.fix.how else {
                unreachable!("offers are edits")
            };
            let unmade = remaining.file(&style.file(&patch.file), patch.harness);
            for edit in &patch.edits {
                let made = written(offer.target).is_some_and(|(edits, _)| edits.contains(edit));
                if !made && !unmade.edits.contains(edit) {
                    unmade.edits.push(edit.clone());
                }
            }
        }
        remaining.files.retain(|u| !u.edits.is_empty());
        // An entry is removed when its target lost its key, under whichever name for the file
        // the removal used, such as another profile's symlink.
        let removed =
            |removals: &Vec<Entry>, entry: &Entry| removals.iter().any(|r| r.path == entry.path);
        // An accepted change's own removals and blocks, and the cleanup of servers off
        // already; a declined change's are moot.
        for (index, offer) in offers.offers.iter().enumerate() {
            if !self.yes.contains(&index) {
                continue;
            }
            let How::Edit(patch) = &offer.fix.how else {
                unreachable!("offers are edits")
            };
            for name in &offer.denials {
                let edit = deny(name);
                if !written(offer.target).is_some_and(|(edits, _)| edits.contains(&edit)) {
                    let unmade = remaining.file(&style.file(&patch.file), patch.harness);
                    if !unmade.edits.contains(&edit) {
                        unmade.edits.push(edit);
                    }
                }
            }
            for (target, entry) in &offer.entries {
                if !written(*target).is_some_and(|(_, removals)| removed(removals, entry)) {
                    remaining.remove(entry, style);
                }
            }
            for (step, reason) in &offer.manual {
                remaining.step(&offer.fix.name, step, reason, style);
            }
        }
        for (target, entry) in &offers.cleanup {
            if !written(*target).is_some_and(|(_, removals)| removed(removals, entry)) {
                remaining.remove(entry, style);
            }
        }
        for (step, reason) in &offers.cleanup_by_hand {
            remaining.step(CLEANUP, step, reason, style);
        }
        remaining
    }

    /// The accepted edits and removals on the host whose changes are `offers` in each target
    /// `landed` names unknown, which a failed write may or may not have made.
    pub fn unconfirmed(&self, offers: &Offers, landed: &Landed, style: &Style) -> Remaining {
        let mut remaining = Remaining {
            host: style.host.clone(),
            ..Remaining::default()
        };
        for (target, edits, removals) in &self.accepted {
            if !landed.unknown.contains(target) {
                continue;
            }
            // An edit lands in its offer's own target, so one of its offers names the file.
            let patch = offers.offers.iter().find_map(|o| match &o.fix.how {
                How::Edit(patch) if o.target == *target => Some(patch),
                _ => None,
            });
            // A removal deletes the table an edit under it lands in, so only it is named.
            let made: Vec<&Edit> = edits
                .iter()
                .filter(|e| !removals.iter().any(|r| e.path.starts_with(&r.path)))
                .collect();
            if let Some(patch) = patch.filter(|_| !made.is_empty()) {
                let unmade = remaining.file(&style.file(&patch.file), patch.harness);
                for edit in made {
                    if !unmade.edits.contains(edit) {
                        unmade.edits.push(edit.clone());
                    }
                }
            }
            for entry in removals {
                remaining.remove(entry, style);
            }
        }
        remaining
    }

    /// What became of each change on the host whose changes are `offers`, by the report
    /// lines it came from: each answer, then each step by hand.
    pub fn choices(&self, offers: &Offers) -> Vec<(Origin, Choice)> {
        let mut choices = self.choices.clone();
        choices.extend(offers.steps.iter().cloned());
        choices
    }

    /// What the walk came to on the host whose changes are `offers`.
    pub fn summary(&self, offers: &Offers) -> Summary {
        Summary {
            answered: !self.choices.is_empty()
                || !offers.steps.is_empty()
                || !offers.cleanup_by_hand.is_empty()
                || offers.offered() > 0,
            offered: offers.offered(),
            files: self
                .accepted
                .iter()
                .map(|(target, _, _)| offers.files[*target].clone())
                .collect(),
            changes: self.total.changes(),
            removals: self.accepted.iter().map(|(_, _, r)| r.len()).sum(),
            denials: self.denials,
        }
    }
}

/// What one host's walk came to, as the confirm and the closing lines name it.
#[derive(Debug)]
pub struct Summary {
    /// Whether the report had any change to offer or make by hand.
    answered: bool,
    /// How many changes the walk offered.
    offered: usize,
    /// Each file with accepted changes, as its profile names it, in the order first accepted.
    files: Vec<String>,
    /// How many changes were accepted.
    changes: usize,
    /// How many MCP server entries are to be removed.
    removals: usize,
    /// How many MCP servers are to be added to `deniedMcpServers`.
    denials: usize,
}

impl Summary {
    /// Whether the walk had any change to offer or make by hand.
    pub fn answered(&self) -> bool {
        self.answered
    }

    /// Whether anything is to be written.
    pub fn accepted(&self) -> bool {
        !self.files.is_empty()
    }
}

/// What a host's write came to, by its targets' indices: those it wrote, and those it may
/// have, such as a destination's whose reply was lost. Every other target is unwritten.
#[derive(Debug, Default)]
pub struct Landed {
    pub written: Vec<usize>,
    pub unknown: Vec<usize>,
}

impl Landed {
    /// Whether the write made `target`'s changes, or may have.
    fn touched(&self, target: usize) -> bool {
        self.written.contains(&target) || self.unknown.contains(&target)
    }
}

/// The files the walk may write: each as a profile names it, and its target. Names that
/// resolve to one file, such as two profiles' symlinks to one dotfile, share a target, so
/// each accepted edit lands in the one text written.
#[derive(Default)]
struct Targets {
    all: Vec<Result<Target, Refused>>,
    files: Vec<(String, usize)>,
}

impl Targets {
    /// The index of `file`'s target, opening it the first time, as a Claude Code state file
    /// when `state`.
    fn open(&mut self, file: &str, harness: Harness, state: bool) -> usize {
        if let Some((_, index)) = self.files.iter().find(|(f, _)| f == file) {
            return *index;
        }
        let target = Target::open(file, harness, state);
        let shared = target.as_ref().ok().and_then(|t| {
            self.all.iter().position(|o| {
                o.as_ref()
                    .is_ok_and(|o| o.identity == t.identity && o.harness == t.harness)
            })
        });
        let index = shared.unwrap_or_else(|| {
            self.all.push(target);
            self.all.len() - 1
        });
        self.files.push((file.into(), index));
        index
    }

    /// The target of an MCP server's entry, or the step by hand when the doctor cannot
    /// remove it there.
    fn entry(&mut self, entry: &Entry) -> Result<usize, Definition> {
        let index = self.open(&entry.file, entry.harness, entry.live());
        let refused = match &mut self.all[index] {
            Err(refused) => Some((refused.reason.clone(), refused.file.clone())),
            Ok(target) => {
                // One a settings edit opened first is still Claude Code's to rewrite.
                target.lock |= entry.live();
                apply(target, &[], std::slice::from_ref(entry))
                    .err()
                    .map(|reason| (reason, target.resolved.display().to_string()))
            }
        };
        match refused {
            None => Ok(index),
            Some((reason, file)) => Err(Definition::Manual {
                step: format!("remove {} from {file}", entry.text()),
                reason,
            }),
        }
    }
}

/// An offered change, with the MCP server entries it may also remove, and the servers it
/// may also add to `deniedMcpServers` in its own file.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Offer {
    pub(crate) target: usize,
    pub(crate) fix: Fix,
    /// Each entry with its target.
    pub(crate) entries: Vec<(usize, Entry)>,
    /// Each name to deny, once.
    pub(crate) denials: Vec<String>,
    /// Removals to make by hand: the step, and why.
    pub(crate) manual: Vec<(String, String)>,
}

/// One host's changes as its walk offers them, checked against its own files, so the walk
/// reads no file and may run on another host.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offers {
    pub(crate) offers: Vec<Offer>,
    /// What became of each change that is a step by hand.
    steps: Vec<(Origin, Choice)>,
    /// Each change that is a step by hand, which the walk lists once it ends.
    pub(crate) by_hand: Vec<Fix>,
    /// The entries of MCP servers that are off already, each with its target, which the
    /// walk's last question offers to remove.
    pub(crate) cleanup: Vec<(usize, Entry)>,
    /// How to look for servers that are off by hand: the step, and why.
    pub(crate) cleanup_by_hand: Vec<(String, String)>,
    /// Each target's file as a profile names it, by index.
    pub(crate) files: Vec<String>,
    /// The host's home directory, which its paths are shown from as `~`.
    pub home: Option<String>,
    /// The host's spend every 30 days, which a share of several hosts' spend adds up.
    pub(crate) monthly: Rate,
}

/// What a host's walk does about one line: offers its edit, or names the step by hand.
pub(crate) enum Change<'a> {
    /// The offer's index among the host's, and the change.
    Offer(usize, &'a Fix),
    /// As the list reads it, such as "by hand, since ...: ...".
    ByHand(&'a str),
}

impl Offers {
    /// What the walk does about the line at `origin`, if it names a change.
    pub(crate) fn change(&self, origin: Origin) -> Option<Change<'_>> {
        let offer = self
            .offers
            .iter()
            .position(|o| o.fix.origins.contains(&origin));
        if let Some(index) = offer {
            return Some(Change::Offer(index, &self.offers[index].fix));
        }
        self.steps.iter().find_map(|(o, choice)| match choice {
            Choice::Manual(step) if *o == origin => Some(Change::ByHand(step)),
            _ => None,
        })
    }

    /// How many changes the walk offers.
    pub(crate) fn offered(&self) -> usize {
        self.offers.len() + self.cleanup.len()
    }

    /// Check offers another host sent: each is an edit, and names one of its targets.
    pub fn check(&self) -> Result<(), String> {
        let targets = self
            .offers
            .iter()
            .flat_map(|o| std::iter::once(o.target).chain(o.entries.iter().map(|(t, _)| *t)))
            .chain(self.cleanup.iter().map(|(t, _)| *t));
        let edits = self
            .offers
            .iter()
            .all(|o| matches!(o.fix.how, How::Edit(_)));
        match targets.max() {
            _ if !edits => Err("offered a change it cannot make".into()),
            Some(max) if max >= self.files.len() => Err("offered a change to no file".into()),
            _ => Ok(()),
        }
    }
}

/// The host whose files the walk's changes are for: its targets, read once, and the
/// changes it offers.
pub struct Owner {
    targets: Vec<Result<Target, Refused>>,
    offers: Offers,
}

impl Owner {
    /// Check each change in `fixes` against its file, turning any the doctor cannot make
    /// into a step by hand, and find where each MCP server in `turned_off`, whose tools are
    /// off already, can be removed. `home` and `monthly` are this host's.
    pub fn new(
        fixes: Vec<Fix>,
        turned_off: Vec<Definition>,
        home: Option<String>,
        monthly: Rate,
    ) -> Owner {
        let mut targets = Targets::default();
        let mut offers = vec![];
        let by_hand = |step: &str, reason: &str| {
            Choice::Manual(home_in(
                &format!("by hand, since {reason}: {step}"),
                home.as_deref(),
            ))
        };
        let manual = |fix: &Fix| {
            let How::Manual { step, reason } = &fix.how else {
                unreachable!("only steps by hand")
            };
            let step = by_hand(step, reason);
            fix.origins
                .iter()
                .map(|o| (*o, step.clone()))
                .collect::<Vec<_>>()
        };
        let mut steps = vec![];
        let mut manual_fixes = vec![];
        // Every entry a never-used server's question may remove, so the last question leaves
        // them out.
        let mut offered_entries: Vec<Entry> = vec![];
        for mut fix in fixes {
            let How::Edit(patch) = &fix.how else {
                steps.extend(manual(&fix));
                manual_fixes.push(fix);
                continue;
            };
            let index = targets.open(&patch.file, patch.harness, false);
            // Check the edit applies before offering it.
            let refused = match &targets.all[index] {
                Err(refused) => Some((refused.reason.clone(), refused.file.clone())),
                Ok(target) => apply(target, &patch.edits, &[])
                    .err()
                    .map(|reason| (reason, target.resolved.display().to_string())),
            };
            if let Some((reason, file)) = refused {
                fix.how = How::Manual {
                    step: steps_in(patch, &file),
                    reason,
                };
                steps.extend(manual(&fix));
                manual_fixes.push(fix);
                continue;
            }
            let mut entries = vec![];
            let mut denials: Vec<String> = vec![];
            let mut named: Vec<&str> = vec![];
            let mut by_hand = vec![];
            for definition in &fix.removal {
                let definition = match definition {
                    Definition::Deny(d) if named.contains(&d.name.as_str()) => continue,
                    Definition::Deny(d) => {
                        named.push(&d.name);
                        let Ok(target) = &targets.all[index] else {
                            unreachable!("the change's target opened")
                        };
                        let edits = [patch.edits.as_slice(), &[deny(&d.name)]].concat();
                        match apply(target, &edits, &[]) {
                            // Denied already.
                            Ok(text) if Ok(&text) == apply(target, &patch.edits, &[]).as_ref() => {
                                continue;
                            }
                            Ok(_) => {
                                denials.push(d.name.clone());
                                continue;
                            }
                            Err(reason) => d.clone().by_hand(&reason),
                        }
                    }
                    Definition::Entry(entry) => {
                        offered_entries.push(entry.clone());
                        match targets.entry(entry) {
                            Ok(target) => {
                                entries.push((target, entry.clone()));
                                continue;
                            }
                            Err(manual) => manual,
                        }
                    }
                    manual => manual.clone(),
                };
                if let Definition::Manual { step, reason } = definition {
                    by_hand.push((step, reason));
                }
            }
            offers.push(Offer {
                target: index,
                fix,
                entries,
                denials,
                manual: by_hand,
            });
        }
        // Servers that are off already, apart from those a question above may remove.
        let mut cleanup = vec![];
        let mut cleanup_by_hand = vec![];
        for definition in turned_off {
            let definition = match definition {
                Definition::Entry(entry) if offered_entries.contains(&entry) => continue,
                Definition::Entry(entry) => match targets.entry(&entry) {
                    Ok(target) => {
                        cleanup.push((target, entry));
                        continue;
                    }
                    Err(manual) => manual,
                },
                manual => manual,
            };
            if let Definition::Manual { step, reason } = definition {
                cleanup_by_hand.push((step, reason));
            }
        }
        let mut files = vec![String::new(); targets.all.len()];
        // Each target under the first name that opened it.
        for (file, index) in targets.files.iter().rev() {
            files[*index] = file.clone();
        }
        Owner {
            targets: targets.all,
            offers: Offers {
                offers,
                steps,
                by_hand: manual_fixes,
                cleanup,
                cleanup_by_hand,
                files,
                home,
                monthly,
            },
        }
    }

    /// The changes this host offers.
    pub fn offers(&self) -> &Offers {
        &self.offers
    }

    /// The plan the walk's `events` make of this host's changes, the files as they were read
    /// when the changes were offered.
    pub fn plan(&self, events: &[Event]) -> Result<Plan, ScanError> {
        let mut selection = Selection::default();
        for event in events {
            selection
                .apply(&self.offers, *event)
                .map_err(|e| ScanError::new(format!("{e}; no settings were changed")))?;
        }
        let choices = selection.choices(&self.offers);
        let Selection { accepted, .. } = selection;
        let files = accepted
            .into_iter()
            .map(|(index, edits, removals)| {
                // Only a target that opened has an offer or an entry to accept.
                let target = self.targets[index]
                    .as_ref()
                    .expect("offered targets opened");
                Pending {
                    index,
                    target: target.clone(),
                    edits,
                    removals,
                }
            })
            .collect();
        Ok(Plan { files, choices })
    }
}

/// One host's changes in the walk.
pub struct Walking<'a> {
    /// The host's name, when the walk covers another host than this one.
    pub label: Option<&'a str>,
    pub offers: &'a Offers,
    /// How the host's changes print: its paths from its own home.
    pub style: &'a Style,
}

/// An offered change, with the host it is for.
struct Member<'a> {
    host: usize,
    index: usize,
    offer: &'a Offer,
}

/// One question of the walk: a change, or a section of changes on any host.
struct Question<'a> {
    members: Vec<Member<'a>>,
    /// Every host's spend every 30 days together, which a walk of several hosts' percents
    /// are of; None for one host's, whose changes carry their own.
    monthly: Option<Rate>,
}

impl Question<'_> {
    /// The members' savings summed as the running total sums them: each host's apart, then
    /// the hosts' together, whose margins combine as separate samples'.
    fn together(&self) -> Total {
        let mut hosts: Vec<(usize, Total)> = vec![];
        for member in &self.members {
            match hosts.iter_mut().find(|(h, _)| *h == member.host) {
                Some((_, total)) => total.add(&member.offer.fix),
                None => {
                    let mut total = Total::default();
                    total.add(&member.offer.fix);
                    hosts.push((member.host, total));
                }
            }
        }
        // One host's keeps its own shares, which a merge leaves to `set_share`.
        let mut total = match hosts.len() {
            1 => hosts.remove(0).1,
            _ => hosts.iter().fold(Total::default(), |mut total, (_, host)| {
                total.merge(host);
                total
            }),
        };
        if let Some(monthly) = self.monthly {
            total.set_share(monthly);
        }
        total
    }

    /// A member's change as its card shows it, its share of every host's spend together in a
    /// walk of several hosts.
    fn fix(&self, member: &Member<'_>) -> Fix {
        let mut fix = member.offer.fix.clone();
        if let Some(monthly) = self.monthly {
            fix.share = fix.saving.and_then(|usd| monthly.share(usd));
        }
        fix
    }

    /// What the members save every 30 days, a saving that depends on a default included;
    /// none when it was not measured.
    pub(crate) fn usd(&self) -> Option<f64> {
        self.together().usd()
    }

    /// What the members save together, such as ("saves $9.40/mo", "2%"): at least that
    /// when one was measured in part, and a saving that depends on a default apart, as up to
    /// that, such as "saves $3/mo + up to $9/mo".
    fn saving(&self) -> Option<(String, String)> {
        let total = self.together();
        let usd = self.usd()?;
        let verb = if total.partial > 0 { AT_LEAST } else { "saves" };
        let unknown = total.measured.unknown_share || total.up_to.unknown_share;
        let share = (!unknown).then_some(total.measured.share + total.up_to.share);
        let (measured, up_to) = (&total.measured, &total.up_to);
        match (measured.changes, up_to.changes) {
            (_, 0) => saving(verb, Some(usd), measured.margin, share),
            (0, _) => saving(UP_TO, Some(usd), up_to.margin, share),
            _ => Some((
                format!(
                    "{verb} {} + up to {}",
                    approx(measured.usd, measured.margin, "/mo"),
                    approx(up_to.usd, up_to.margin, "/mo")
                ),
                share.and_then(share_text).unwrap_or_default(),
            )),
        }
    }

    /// A section as the walk offers it, its counter `counter`: what its kind of change is,
    /// then how many members and the largest of them by name, on `hosts` when the walk
    /// covers another host than this one. Each member says what it does when the person
    /// splits the section.
    fn card(&self, counter: &str, hosts: &[Walking<'_>], style: &Style) -> String {
        let fixes: Vec<(&Fix, Option<&str>, &Style)> = self
            .members
            .iter()
            .map(|m| (&m.offer.fix, hosts[m.host].label, hosts[m.host].style))
            .collect();
        let first = fixes[0].0;
        let mut rows = vec![];
        let labels: IndexSet<&str> = self
            .members
            .iter()
            .filter_map(|m| hosts[m.host].label)
            .collect();
        if !labels.is_empty() {
            let name = if labels.len() == 1 { "Host" } else { "Hosts" };
            rows.push((name, labels.into_iter().collect::<Vec<_>>().join(", ")));
        }
        rows.push(("What", section_what(&first.section, &first.what)));
        rows.push(("Which", which(&fixes)));
        // Members on several hosts name their host, as a report of several hosts tags lines.
        let spans = fixes
            .iter()
            .map(|(_, h, _)| *h)
            .collect::<IndexSet<_>>()
            .len()
            > 1;
        let tags: Vec<String> = fixes
            .iter()
            .map(|(f, host, _)| match spans {
                true => hosted_tag(*host, &f.profile),
                false => f.profile.clone(),
            })
            .collect();
        let fixes: Vec<&Fix> = fixes.into_iter().map(|(f, ..)| f).collect();
        let value = section_value(
            fixes
                .iter()
                .zip(&tags)
                .map(|(f, tag)| (&f.section, tag.as_str(), f.value.as_str())),
            style.arrow(),
        );
        style.card(&Card {
            counter: counter.into(),
            name: &first.section.label,
            saving: self.saving(),
            no_saving: "savings not measured",
            value,
            standing: Standing::of(fixes.iter().all(|f| f.suggested)),
            rows,
        })
    }
}

/// How many members a section card names before counting the rest.
const NAMED: usize = 3;

/// A section's members by name, largest saving first: every one when there are few, else
/// the largest few and how many more, such as "dataviz, code-review, run and 16 more". Each
/// comes with the host it is on, None for this host or a walk of this host alone, and that
/// host's style, which prints its locations from its own home.
fn which(fixes: &[(&Fix, Option<&str>, &Style)]) -> String {
    let mut fixes = fixes.to_vec();
    // Members on several hosts name their host when two share a name.
    let hosts: IndexSet<Option<&str>> = fixes.iter().map(|(_, h, _)| *h).collect();
    let spans = hosts.len() > 1;
    // A stable sort keeps the report's order among equal and unmeasured savings.
    fixes.sort_by(|(a, ..), (b, ..)| crate::report::by_saving(a.saving, b.saving));
    let names: Vec<String> = fixes
        .iter()
        .map(|&(f, host, style)| {
            let s = &f.section;
            // A name two members share, such as a duplicate skill's, is followed by its
            // location when the copies' locations differ, and by its profile when the
            // location alone repeats, as two profiles' copies of one skill do; a setting's
            // name is its profile. Members on several hosts compare within their own.
            let peers = |same: &dyn Fn(&Fix) -> bool| {
                fixes
                    .iter()
                    .filter(|(o, h, _)| *h == host && same(o))
                    .count()
                    > 1
            };
            let shared = peers(&|o| o.section.member == s.member);
            let placed =
                !peers(&|o| o.section.member == s.member && o.section.location == s.location);
            let moved = fixes.iter().any(|(o, h, _)| {
                *h == host && o.section.member == s.member && o.section.location != s.location
            });
            let name = match (&s.location, s.kind, f.profile.as_str()) {
                (Some(at), Kind::Feature(..), profile) if shared && moved => {
                    if placed || profile.is_empty() {
                        format!("{} ({})", s.member, style.path(at))
                    } else {
                        format!("{} ({}, {profile})", s.member, style.path(at))
                    }
                }
                (_, Kind::Setting, "") if spans => String::new(),
                (_, _, "") => s.member.clone(),
                (_, Kind::Setting, profile) => profile.to_string(),
                (_, _, profile) if shared => format!("{} ({profile})", s.member),
                _ => s.member.clone(),
            };
            // A member another host also has names its own host.
            let elsewhere = fixes
                .iter()
                .any(|(o, h, _)| *h != host && o.section.member == s.member);
            let host = host.unwrap_or("this host");
            match (name.is_empty(), spans && elsewhere) {
                (true, _) => host.to_string(),
                (false, true) => format!("{name} on {host}"),
                (false, false) => name,
            }
        })
        .collect();
    let named = if names.len() > NAMED + 1 {
        NAMED
    } else {
        names.len()
    };
    let mut text = names[..named].join(", ");
    match names.len() - named {
        0 => {}
        rest => text += &format!(" and {rest} more"),
    }
    text + "."
}

/// What a section's kind of change does, in one sentence; for a section of one setting, that
/// setting's own sentence, `what`.
pub(crate) fn section_what(section: &Section, what: &str) -> String {
    match section.kind {
        Kind::Feature(kind, _) => crate::descriptions::kind(kind).into(),
        Kind::CacheTtl => crate::descriptions::CACHE_TTLS.into(),
        Kind::Setting => what.into(),
    }
}

/// What the walk has accepted on every host so far.
struct Walk<'a, 'b> {
    hosts: &'a [Walking<'b>],
    selections: Vec<Selection>,
}

impl Walk<'_, '_> {
    /// Record `event` for host `host`.
    fn record(&mut self, host: usize, event: Event) {
        self.selections[host]
            .apply(self.hosts[host].offers, event)
            .expect("the walk answers only what it offers");
    }

    fn choose(&mut self, member: &Member<'_>, yes: bool) {
        let offer = member.index;
        self.record(member.host, Event::Choose { offer, yes });
    }

    /// The accepted changes' summed saving across hosts after `label`.
    fn total(&self, label: &str) -> String {
        let hosts: Vec<(&Selection, &Offers)> = self
            .selections
            .iter()
            .zip(self.hosts.iter().map(|h| h.offers))
            .collect();
        accepted(&hosts, label)
    }

    /// Record `answer` to `member`, printing the running total after a yes; whether the walk
    /// goes on.
    fn take(
        &mut self,
        member: &Member<'_>,
        answer: Answer,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        self.choose(member, answer == Answer::Yes);
        if answer == Answer::Yes {
            let style = self.hosts[member.host].style;
            write!(output, "{}", style.dim(&self.total("Accepted so far")))?;
        }
        Ok(answer != Answer::Quit)
    }

    /// After a yes to turning never-used MCP servers off, offer to remove their configuration
    /// and block the servers token-max cannot remove with `deniedMcpServers`, which the
    /// confirm then lists; whether the walk goes on. Removals only by hand are named without
    /// a question.
    fn offer_removal(
        &mut self,
        members: &[&Member<'_>],
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        let style = self.hosts[members[0].host].style;
        let entries: Vec<(&Member<'_>, usize, &Entry)> = members
            .iter()
            .flat_map(|m| {
                m.offer
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(i, (_, e))| (*m, i, e))
            })
            .collect();
        let denials: Vec<(&Member<'_>, usize, &String)> = members
            .iter()
            .flat_map(|m| m.offer.denials.iter().enumerate().map(|(i, n)| (*m, i, n)))
            .collect();
        let count = entries.len() + denials.len();
        let mut text = String::new();
        if count > 0 {
            let stays = if members.len() == 1 {
                "It stays"
            } else {
                "They stay"
            };
            text += &style.line(&format!("{stays} configured; token-max can also:"));
            // Each file named as the confirm names it, after its host under --ssh.
            for (member, _, entry) in &entries {
                let theirs = self.hosts[member.host].style;
                let place = format!("remove {} in {}", entry.text(), theirs.file(&entry.file));
                text += &style.raw(&place, MARGIN + 2, DIM);
            }
            for (member, _, name) in &denials {
                let host = &self.hosts[member.host];
                let file = &host.offers.files[member.offer.target];
                let block = format!(
                    "add {} to deniedMcpServers in {}",
                    serde_json::json!({ "serverName": name }),
                    host.style.file(file)
                );
                text += &style.raw(&block, MARGIN + 2, DIM);
            }
            if !denials.is_empty() {
                text += &style.dim(
                    "Claude Code then connects no server by that name, wherever it is configured.",
                );
            }
        }
        for member in members {
            // A section's step names its server, and its host when the walk covers several.
            let it = match members.len() {
                2.. => member.offer.fix.section.member.as_str(),
                _ => "it",
            };
            let host = &self.hosts[member.host];
            let on = host
                .label
                .map_or_else(String::new, |label| format!(" on {label}"));
            for (step, reason) in &member.offer.manual {
                text += &style.line(&home_in(
                    &format!("To remove {it}{on} by hand, since {reason}: {step}."),
                    host.style.home.as_deref(),
                ));
            }
        }
        write!(output, "{text}")?;
        if count == 0 {
            return Ok(true);
        }
        let verb = match (entries.is_empty(), denials.is_empty()) {
            (false, true) => "Remove",
            (true, false) => "Block",
            _ => "Do",
        };
        let question = if count == 1 {
            format!("{verb} it too?")
        } else {
            format!("{verb} all {count} too?")
        };
        let answer = answer(&style.prompt(&question, false), input, output)?;
        if answer == Answer::Yes {
            for (member, entry, _) in entries {
                let offer = member.index;
                self.record(member.host, Event::Remove { offer, entry });
            }
            for (member, name, _) in denials {
                let offer = member.index;
                self.record(member.host, Event::Deny { offer, name });
            }
        }
        Ok(answer != Answer::Quit)
    }

    /// The last question: remove the configuration of MCP servers that are off already,
    /// `cleanups` by host and entry, all at once or, split, one at a time; whether the walk
    /// goes on.
    fn ask_cleanup(
        &mut self,
        cleanups: &[(usize, usize)],
        counter: &str,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        let entry = |(host, index): (usize, usize)| &self.hosts[host].offers.cleanup[index].1;
        // Each named as the confirm names its file, after its host under --ssh.
        let place = |at: (usize, usize)| {
            let style = self.hosts[at.0].style;
            format!("{} in {}", entry(at).text(), style.file(&entry(at).file))
        };
        let labels: IndexSet<&str> = cleanups
            .iter()
            .filter_map(|(h, _)| self.hosts[*h].label)
            .collect();
        let style = self.hosts[cleanups[0].0].style;
        let card = |counter: String, name: &str, why: &str, places: Vec<String>, hosts: &[&str]| {
            let mut rows = vec![];
            if !hosts.is_empty() {
                let label = if hosts.len() == 1 { "Host" } else { "Hosts" };
                rows.push((label, hosts.join(", ")));
            }
            if !why.is_empty() {
                rows.push(("Why", why.to_string()));
            }
            rows.push(("Where", places.join(", ")));
            style.card(&Card {
                counter,
                name,
                saving: None,
                no_saving: "saves nothing",
                value: format!("off {} removed", style.arrow()),
                standing: Standing::Considered,
                rows,
            })
        };
        let host_of = |at: (usize, usize)| self.hosts[at.0].label.into_iter().collect::<Vec<_>>();
        let why = "Their tools are off already, so no session uses this configuration.";
        let size = cleanups.len();
        if let [at] = cleanups {
            let name = format!("MCP server {}", entry(*at).server);
            let text = card(
                format!("[{counter}]"),
                &name,
                &why.replace("Their tools are", "Its tools are"),
                vec![place(*at)],
                &host_of(*at),
            );
            write!(output, "\n{text}")?;
            let answer = answer(&style.prompt("Remove it?", false), input, output)?;
            if answer == Answer::Yes {
                self.record(at.0, Event::Cleanup { entry: at.1 });
            }
            return Ok(answer != Answer::Quit);
        }
        let places = cleanups.iter().map(|at| place(*at)).collect();
        let labels: Vec<&str> = labels.into_iter().collect();
        let text = card(
            format!("[{counter}]"),
            "Turned-off MCP servers",
            why,
            places,
            &labels,
        );
        write!(output, "\n{text}")?;
        let prompt = style.prompt(&format!("Remove all {size}?"), true);
        match answer(&prompt, input, output)? {
            Answer::Split => {
                for (i, at) in cleanups.iter().enumerate() {
                    let name = format!("MCP server {}", entry(*at).server);
                    let text = card(
                        format!("[{counter}, {}/{size}]", i + 1),
                        &name,
                        "",
                        vec![place(*at)],
                        &host_of(*at),
                    );
                    write!(output, "\n{text}")?;
                    match answer(&style.prompt("Remove it?", false), input, output)? {
                        Answer::Yes => self.record(at.0, Event::Cleanup { entry: at.1 }),
                        Answer::Quit => return Ok(false),
                        _ => {}
                    }
                }
                Ok(true)
            }
            Answer::Yes => {
                for at in cleanups {
                    self.record(at.0, Event::Cleanup { entry: at.1 });
                }
                Ok(true)
            }
            other => Ok(other != Answer::Quit),
        }
    }
}

/// What the changes `hosts` accepted save together after `label`, such as "Accepted", each
/// percent of every host's spend together; empty when nothing was accepted.
pub fn accepted(hosts: &[(&Selection, &Offers)], label: &str) -> String {
    if let [(selection, _)] = hosts {
        return selection.total.text(label, THIS_HOST);
    }
    let mut total = Total::default();
    let mut monthly = Rate::default();
    for (selection, offers) in hosts {
        total.merge(&selection.total);
        monthly = monthly + offers.monthly;
    }
    total.set_share(monthly);
    total.text(label, "these hosts'")
}

/// Walk through each host's changes, biggest saving first across hosts, and return what the
/// person accepted on each, in the order of `hosts`. Changes are offered in sections of one
/// host's changes of one kind and reason across its profiles, which the person can split to
/// answer each, and a question saving under $1/mo in total is not asked. A yes to turning a never-used MCP
/// server off is followed by an offer to remove its configuration, and each host's last
/// question offers to remove the servers that are off already. Nothing is read or written
/// here; end of input is a quit, which leaves the rest unaccepted.
pub fn ask(
    hosts: &[Walking<'_>],
    style: &Style,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<Vec<Selection>> {
    // A change joins the others of its section on any host, whatever it saves, measured apart
    // from unmeasured; the person can split a section to answer each.
    let monthly = (hosts.len() > 1).then(|| hosts.iter().map(|h| h.offers.monthly).sum());
    let mut questions: Vec<Question> = vec![];
    for (host, walking) in hosts.iter().enumerate() {
        for (index, offer) in walking.offers.offers.iter().enumerate() {
            let fix = &offer.fix;
            let joins = |q: &Question| q.members[0].offer.fix.joins(fix);
            let member = Member { host, index, offer };
            match questions.iter_mut().find(|q| joins(q)) {
                Some(question) => question.members.push(member),
                None => questions.push(Question {
                    members: vec![member],
                    monthly,
                }),
            }
        }
    }
    // A section spanning hosts lists its members by saving, as each host's report does.
    for question in &mut questions {
        question.members.sort_by(|a, b| {
            let (a, b) = (a.offer.fix.saving, b.offer.fix.saving);
            b.unwrap_or(0.0).total_cmp(&a.unwrap_or(0.0))
        });
    }
    // Biggest saving first, then those whose saving was not measured, in the report's order.
    questions.sort_by(|a, b| crate::report::by_saving(a.usd(), b.usd()));
    let (questions, skipped): (Vec<_>, Vec<_>) =
        questions.into_iter().partition(|q| q.together().asked());
    // Every host's servers that are off already, as one last question.
    let cleanups: Vec<(usize, usize)> = hosts
        .iter()
        .enumerate()
        .flat_map(|(h, w)| (0..w.offers.cleanup.len()).map(move |e| (h, e)))
        .collect();
    let count = questions.len() + usize::from(!cleanups.is_empty());
    if count > 0 {
        let asked: usize =
            questions.iter().map(|q| q.members.len()).sum::<usize>() + cleanups.len();
        let about = if asked == count {
            String::new()
        } else {
            format!(" about {}", self::changes(asked))
        };
        write!(
            output,
            "{}",
            style.headline(&format!(
                "{}{about}, biggest saving first.",
                plural(count, "question"),
            ))
        )?;
    }
    let mut walk = Walk {
        hosts,
        selections: hosts.iter().map(|_| Selection::default()).collect(),
    };
    let mut going = true;
    for (n, question) in questions.iter().enumerate() {
        if !going {
            for member in &question.members {
                walk.choose(member, false);
            }
            continue;
        }
        let host = &hosts[question.members[0].host];
        let style = host.style;
        if let [member] = question.members.as_slice() {
            write!(
                output,
                "\n{}",
                style.entry(
                    &question.fix(member),
                    &format!("[{}/{count}]", n + 1),
                    host.label
                )
            )?;
            let answer = answer(&style.prompt("Accept?", false), input, output)?;
            going = walk.take(member, answer, output)?;
            if answer == Answer::Yes {
                going = walk.offer_removal(&[member], input, output)?;
            }
            continue;
        }
        write!(
            output,
            "\n{}",
            question.card(&format!("[{}/{count}]", n + 1), hosts, style)
        )?;
        let size = question.members.len();
        let prompt = style.prompt(&format!("Accept all {size}?"), true);
        match answer(&prompt, input, output)? {
            Answer::Split => {
                for (i, member) in question.members.iter().enumerate() {
                    if !going {
                        walk.choose(member, false);
                        continue;
                    }
                    let counter = format!("[{}/{count}, {}/{size}]", n + 1, i + 1);
                    let host = &hosts[member.host];
                    write!(
                        output,
                        "\n{}",
                        host.style
                            .entry(&question.fix(member), &counter, host.label)
                    )?;
                    let answer = answer(&style.prompt("Accept?", false), input, output)?;
                    going = walk.take(member, answer, output)?;
                    if answer == Answer::Yes {
                        going = walk.offer_removal(&[member], input, output)?;
                    }
                }
            }
            batch => {
                for member in &question.members {
                    walk.choose(member, batch == Answer::Yes);
                }
                if batch == Answer::Yes {
                    write!(output, "{}", style.dim(&walk.total("Accepted so far")))?;
                    let all: Vec<&Member> = question.members.iter().collect();
                    going = walk.offer_removal(&all, input, output)?;
                } else {
                    going = batch != Answer::Quit;
                }
            }
        }
    }
    // Removing servers that are off saves nothing, so it is asked after every saving.
    if going && !cleanups.is_empty() {
        walk.ask_cleanup(&cleanups, &format!("{count}/{count}"), input, output)?;
    }
    for walking in hosts {
        for (step, reason) in &walking.offers.cleanup_by_hand {
            let look =
                format!("look for MCP servers that are off by hand, since {reason}: {step}.");
            // Its step names a path on that host.
            let look = match walking.label {
                Some(host) => format!("On {host}, to {look}"),
                None => format!("To {look}"),
            };
            let text = home_in(&look, walking.style.home.as_deref());
            write!(output, "\n{}", walking.style.dim(&text))?;
        }
    }
    // Not accepted, so the list shows them with the changes answered no.
    for member in skipped.iter().flat_map(|q| &q.members) {
        walk.choose(member, false);
    }
    let left: usize = skipped.iter().map(|q| q.members.len()).sum();
    if left > 0 {
        let more = if count > 0 { " more" } else { "" };
        let (was, they) = if left == 1 {
            ("was", "it's")
        } else {
            ("were", "they're")
        };
        let text = format!(
            "{left}{more} change{} in sections saving under {}/mo {was} not asked; {they} in the list below.",
            if left == 1 { "" } else { "s" },
            about(ASKED_USD)
        );
        write!(output, "\n{}", style.dim(&text))?;
    }
    Ok(walk.selections)
}

/// Each file's text as `plan` would change it, then where each is backed up first, for the
/// confirm to show before anything is written.
pub fn preview(plan: &Plan, style: &Style) -> String {
    let mut text = changed(plan, style, "");
    // Each file's backup, so nothing is written that the person wasn't told would be.
    let mut kept = String::new();
    for pending in &plan.files {
        let target = &pending.target;
        let Some(bak) = target.backup() else {
            continue;
        };
        let line = format!(
            "Backs up {} to {} first.",
            style.file(&target.file),
            style.file(&bak.display().to_string())
        );
        kept += &style.line(&line);
    }
    if !kept.is_empty() {
        text += &format!("\n{kept}");
    }
    text
}

/// Each file's text as `plan` would change it, as `doctor --diff` ends its report: a section
/// for each file, as the report's edits have, which nothing will write.
pub fn diffs(plan: &Plan, style: &Style) -> String {
    changed(plan, style, "DIFF  ")
}

/// Each file's text as `plan` would change it, after `title` and the file's name.
fn changed(plan: &Plan, style: &Style, title: &str) -> String {
    let mut text = String::new();
    for pending in &plan.files {
        // Every accepted edit was checked to apply when it was offered.
        let after = apply(&pending.target, &pending.edits, &pending.removals)
            .expect("accepted changes apply");
        text += &diff(pending, &after, style, title);
    }
    text
}

/// What the confirm asks to write: every host's previews, and what each host's walk came to.
pub struct Confirm<'a> {
    /// Every host's [`preview`], in order.
    pub preview: &'a str,
    /// Each host's summary, with the style that names its files.
    pub hosts: Vec<(&'a Summary, &'a Style)>,
}

/// Ask once whether to write the accepted changes, after showing each file's text as it
/// would change; end of input is a no. With nothing accepted, there is nothing to ask.
pub fn confirm(
    confirm: &Confirm<'_>,
    style: &Style,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<bool> {
    let names: Vec<String> = confirm
        .hosts
        .iter()
        .flat_map(|(summary, style)| summary.files.iter().map(|f| style.file(f)))
        .collect();
    if names.is_empty() {
        return Ok(false);
    }
    write!(output, "{}", confirm.preview)?;
    let files = list(&names);
    let mut what = vec![];
    let changes: usize = confirm.hosts.iter().map(|(s, _)| s.changes).sum();
    if changes > 0 {
        what.push(plural(changes, "accepted change"));
    }
    let removals: usize = confirm.hosts.iter().map(|(s, _)| s.removals).sum();
    if removals > 0 {
        what.push(plural(removals, "removal"));
    }
    let denials: usize = confirm.hosts.iter().map(|(s, _)| s.denials).sum();
    if denials > 0 {
        what.push(format!(
            "{denials} deniedMcpServers entr{}",
            if denials == 1 { "y" } else { "ies" }
        ));
    }
    let what = list(&what);
    let question = format!("Write the {what} to {files}?");
    yes_or_no(&question, style, input, output)
}

/// Ask `question` after a blank line until the answer is a yes or a no; end of input is a no.
pub fn yes_or_no(
    question: &str,
    style: &Style,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<bool> {
    let prompt = style.ask(question, "[y]es, [n]o");
    loop {
        write!(output, "\n{prompt}")?;
        output.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            writeln!(output)?;
            return Ok(false);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => {}
        }
    }
}

/// The settings whose values the confirm shows unmasked: those an edit sets. A removed value
/// is not one the person chose, so it stays masked.
fn shown(edits: &[Edit]) -> Vec<&[String]> {
    edits
        .iter()
        .filter(|e| e.op != Op::Remove)
        .map(|e| e.path.as_slice())
        .collect()
}

/// How `target`'s text would change to `after`: its name, then each changed line with a
/// line of context on either side, removed lines red and added ones green.
/// Secret values show masked, as `mask` describes.
fn diff(pending: &Pending, after: &str, style: &Style, title: &str) -> String {
    let target = &pending.target;
    let mask = if style.unicode {
        "••••"
    } else {
        "****"
    };
    let edited = shown(&pending.edits);
    let hide = |text: &str| match target.harness {
        Harness::Claude => mask_json(text, mask, |path| secret_json(path, &edited)),
        Harness::OpenCode => mask_json(text, mask, secret_opencode),
        Harness::Codex => mask_toml(text, mask),
        Harness::Antigravity => unreachable!("Antigravity takes no edit"),
    };
    let (before, after) = (hide(target.before.as_deref().unwrap_or("")), hide(after));
    let path = format!("{title}{}", style.file(&target.file));
    let mut text = format!(
        "\n{}",
        style.spans(&[(&path, BOLD)], style.width, MARGIN, None)
    );
    let diff = similar::TextDiff::from_lines(&before, &after);
    for hunk in diff.unified_diff().context_radius(1).iter_hunks() {
        text += &style.raw(&hunk.header().to_string(), MARGIN, DIM);
        for change in hunk.iter_changes() {
            let (sign, color) = match change.tag() {
                similar::ChangeTag::Delete => ("-", RED),
                similar::ChangeTag::Insert => ("+", GREEN),
                similar::ChangeTag::Equal => (" ", DIM),
            };
            let line = change
                .value()
                .trim_end_matches(['\n', '\r'])
                .replace('\t', "    ");
            text += &style.raw(format!("{sign} {line}").trim_end(), MARGIN, color);
        }
    }
    text
}

/// Whether the JSON value at `path` may hold a secret, so the confirm masks it: a variable
/// or header of an MCP server, a credential helper or the signed-in account, or a variable
/// in a settings file's `env` block that no edit in `edited` sets.
fn secret_json(path: &[Option<&str>], edited: &[&[String]]) -> bool {
    match path {
        // A helper's command line may hold a credential inline.
        [
            Some(
                "apiKeyHelper"
                | "oauthAccount"
                | "otelHeadersHelper"
                | "awsAuthRefresh"
                | "awsCredentialExport"
                | "gcpAuthRefresh",
            ),
            ..,
        ] => true,
        [
            ..,
            Some("mcpServers"),
            Some(_),
            Some("env" | "headers"),
            Some(_),
        ] => true,
        // A server's launch arguments may carry a credential inline.
        [.., Some("mcpServers"), Some(_), Some("args"), None] => true,
        [Some("env"), Some(key)] => !edited
            .iter()
            .any(|p| matches!(p, [env, k] if env == "env" && k == key)),
        _ => false,
    }
}

/// Whether the OpenCode config value at `path` may hold a secret: anything under a key
/// that holds variables, headers, OAuth settings or an API key, wherever it sits, such as
/// an MCP server's, a provider's or an agent's request headers, and each part of an MCP
/// server's command line, under `mcp` or OpenCode 2's `mcp.servers`.
fn secret_opencode(path: &[Option<&str>]) -> bool {
    path.iter().any(|key| {
        matches!(
            key,
            Some("environment" | "env" | "headers" | "oauth" | "apiKey" | "api_key")
        )
    }) || matches!(path, [.., Some("command"), None]) && path.contains(&Some("mcp"))
}

/// `text` with each scalar value that `secret` names by its path replaced by `mask` in
/// quotes, keeping every other byte, comments included, so lines and their numbers stay as
/// they are.
fn mask_json(text: &str, mask: &str, secret: impl Fn(&[Option<&str>]) -> bool) -> String {
    let b = text.as_bytes();
    // Each open container: whether it is an object, and its current key.
    let mut stack: Vec<(bool, Option<String>)> = vec![];
    let mut want_key = false;
    let (mut out, mut copied, mut i) = (String::with_capacity(text.len()), 0, 0);
    while i < b.len() {
        let start = i;
        match b[i] {
            b'{' | b'[' => {
                stack.push((b[i] == b'{', None));
                want_key = b[i] == b'{';
                i += 1;
                continue;
            }
            b'}' | b']' => {
                stack.pop();
                want_key = false;
                i += 1;
                continue;
            }
            b',' => {
                want_key = matches!(stack.last(), Some((true, _)));
                i += 1;
                continue;
            }
            // A JSONC comment, which may quote anything.
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(b.len());
                continue;
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                if want_key {
                    let key = serde_json::from_str::<String>(&text[start..i]).ok();
                    if let Some(top) = stack.last_mut() {
                        top.1 = key;
                    }
                    want_key = false;
                    continue;
                }
            }
            c if c == b'-' || c.is_ascii_alphanumeric() => {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b"+-.".contains(&b[i])) {
                    i += 1;
                }
            }
            _ => {
                i += 1;
                continue;
            }
        }
        // A scalar value spans start..i.
        let path: Vec<Option<&str>> = stack
            .iter()
            .map(|(object, key)| if *object { key.as_deref() } else { None })
            .collect();
        if secret(&path) {
            out.push_str(&text[copied..start]);
            out.push_str(&format!("\"{mask}\""));
            copied = i;
        } else if b[start] == b'"'
            && let Ok(value) = serde_json::from_str::<String>(&text[start..i])
            && let Some(masked) = mask_urls(&value, mask)
        {
            out.push_str(&text[copied..start]);
            out.push_str(&serde_json::to_string(&masked).expect("strings serialize"));
            copied = i;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// `text` with each URL in it losing its userinfo, each query parameter's value and its
/// fragment to `mask`, since any of them can carry a token, such as a remote MCP server's
/// `?api_key=`; None when it holds no URL with any of them. A URL runs to the next
/// whitespace, and one that can't be split safely (see [`crate::safe::url_parts`]) or runs
/// into another is masked whole after its scheme.
fn mask_urls(text: &str, mask: &str) -> Option<String> {
    let scheme = |c: char| c.is_ascii_alphanumeric() || "+-.".contains(c);
    let mut out = String::with_capacity(text.len());
    let (mut rest, mut changed) = (text, false);
    while let Some(at) = rest.find("://") {
        let start = rest[..at].trim_end_matches(scheme).len();
        let end = rest[at + 3..]
            .find(char::is_whitespace)
            .map_or(rest.len(), |e| at + 3 + e);
        out.push_str(&rest[..at + 3]);
        let url = &rest[at + 3..end];
        rest = &rest[end..];
        if start == at {
            // No scheme, so no URL.
            out.push_str(url);
            continue;
        }
        // Another URL run on without a space, as in a compact JSON list, leaves no telling
        // where either ends.
        let Some(parts) = crate::safe::url_parts(url).filter(|_| !url.contains("://")) else {
            out.push_str(mask);
            changed = true;
            continue;
        };
        if parts.userinfo {
            out.push_str(&format!("{mask}@"));
        }
        out.push_str(parts.path);
        if let Some(query) = parts.query {
            let query: Vec<String> = query
                .split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((name, _)) => format!("{name}={mask}"),
                    // A bare parameter may be the token itself.
                    None => mask.to_string(),
                })
                .collect();
            out.push_str(&format!("?{}", query.join("&")));
        }
        if parts.fragment.is_some() {
            out.push_str(&format!("#{mask}"));
        }
        changed |= parts.userinfo || parts.query.is_some() || parts.fragment.is_some();
    }
    out.push_str(rest);
    changed.then_some(out)
}

/// A config.toml with each MCP server's `env` and `http_headers` values, a profile's
/// servers' too, each model provider's `http_headers` and `query_params`, and each variable
/// `shell_environment_policy.set` sets, replaced by `mask`, and every URL masked as
/// [`mask_urls`] does, keeping the rest as written. A file that does not parse shows each
/// line masked, since what holds a secret in it can't be told.
fn mask_toml(text: &str, mask: &str) -> String {
    use toml_edit::{DocumentMut, Item, TableLike, Value};
    fn table(item: Option<&mut Item>) -> Option<&mut dyn TableLike> {
        item.and_then(Item::as_table_like_mut)
    }
    /// Replace `value` with `masked`, or with `mask` alone when it spans lines: a value over
    /// several lines keeps its line breaks in a multi-line literal, so the lines after it
    /// keep their numbers.
    fn replace(value: &mut Value, masked: &str, mask: &str) {
        let decor = value.decor().clone();
        let mut bare = value.clone();
        bare.decor_mut().clear();
        let breaks = bare.to_string().matches('\n').count();
        *value = if breaks == 0 {
            masked.into()
        } else {
            format!("'''{mask}{}'''", "\n".repeat(breaks))
                .parse()
                .unwrap_or_else(|_| mask.into())
        };
        *value.decor_mut() = decor;
    }
    fn urls(value: &mut Value, mask: &str) {
        match value {
            Value::String(text) => {
                if let Some(masked) = mask_urls(text.value(), mask) {
                    replace(value, &masked, mask);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| urls(v, mask)),
            Value::InlineTable(t) => t.iter_mut().for_each(|(_, v)| urls(v, mask)),
            _ => {}
        }
    }
    fn every_url(item: &mut Item, mask: &str) {
        match item {
            Item::Value(value) => urls(value, mask),
            Item::Table(t) => t.iter_mut().for_each(|(_, i)| every_url(i, mask)),
            Item::ArrayOfTables(tables) => tables
                .iter_mut()
                .flat_map(|t| t.iter_mut())
                .for_each(|(_, i)| every_url(i, mask)),
            Item::None => {}
        }
    }
    let Ok(mut doc) = text.parse::<DocumentMut>() else {
        return text
            .split_inclusive('\n')
            .map(|line| match line.strip_suffix('\n') {
                Some(_) => format!("{mask}\n"),
                None => mask.to_string(),
            })
            .collect();
    };
    let hide = |table: Option<&mut dyn TableLike>| {
        for (_, item) in table.into_iter().flat_map(|t| t.iter_mut()) {
            if let Some(value) = item.as_value_mut() {
                replace(value, mask, mask);
            }
        }
    };
    // `table.*.key` for each `key`, under `parent` when it is a table: each value of a
    // table, or the value itself.
    let each = |parent: Option<&mut dyn TableLike>, keys: &[&str]| {
        for (_, entry) in parent.into_iter().flat_map(|t| t.iter_mut()) {
            if let Some(entry) = entry.as_table_like_mut() {
                for key in keys {
                    match entry.get_mut(key) {
                        Some(Item::Value(value)) if !value.is_inline_table() => {
                            replace(value, mask, mask);
                        }
                        item => hide(table(item)),
                    }
                }
            }
        }
    };
    // A server's launch arguments may carry a credential inline, as its command line can.
    let servers = ["env", "http_headers", "bearer_token", "args"];
    each(table(doc.get_mut("mcp_servers")), &servers);
    for (_, profile) in table(doc.get_mut("profiles"))
        .into_iter()
        .flat_map(|t| t.iter_mut())
    {
        if let Some(profile) = profile.as_table_like_mut() {
            each(table(profile.get_mut("mcp_servers")), &servers);
        }
    }
    each(
        table(doc.get_mut("model_providers")),
        &["http_headers", "query_params", "experimental_bearer_token"],
    );
    if let Some(policy) = table(doc.get_mut("shell_environment_policy")) {
        hide(table(policy.get_mut("set")));
    }
    every_url(doc.as_item_mut(), mask);
    doc.to_string()
}

/// A file the doctor wrote.
#[derive(Debug, Serialize, Deserialize)]
pub struct Written {
    pub file: String,
    /// Where the edits landed, when the file is a symlink.
    pub resolved: Option<String>,
    /// The copy of the file as it was, when doctor kept one.
    pub backup: Option<String>,
    pub edits: usize,
}

/// The file's text with `edits` applied and `removals` deleted, or why they do not apply.
fn apply(target: &Target, edits: &[Edit], removals: &[Entry]) -> Result<String, String> {
    let shown = target.resolved.display();
    let text = target.before.as_deref().unwrap_or("");
    match target.harness {
        Harness::Claude | Harness::Codex => {
            let removals: Vec<_> = removals
                .iter()
                .map(|entry| Edit {
                    path: entry.path.clone(),
                    value: Value::Null,
                    op: Op::Remove,
                })
                .collect();
            let edits = edits.iter().chain(&removals);
            if target.harness == Harness::Claude {
                apply_json(text, edits)
            } else {
                apply_toml(text, edits)
            }
        }
        Harness::OpenCode => {
            let paths: Vec<&[String]> = removals.iter().map(|e| e.path.as_slice()).collect();
            crate::opencode::edit(text, edits, &paths)
        }
        Harness::Antigravity => unreachable!("Antigravity takes no edit"),
    }
    .map_err(|reason| format!("{reason} in {shown}"))
}

/// Whether each entry in `removals` holds in `now` what it held in `walked`, the file the
/// confirm's diff was made from, so a removal never deletes what the person did not see.
/// Other keys may change, and an entry already gone leaves nothing to remove.
fn removals_unchanged(walked: &Target, now: &Target, removals: &[Entry]) -> bool {
    if removals.is_empty() {
        return true;
    }
    let parse = |t: &Target| -> Option<Value> {
        let text = t.before.as_deref()?;
        match t.harness {
            Harness::OpenCode => crate::opencode::parse_config(text),
            _ => serde_json::from_str(text).ok(),
        }
    };
    let (walked, now) = (parse(walked), parse(now));
    let at = |root: &Option<Value>, path: &[String]| {
        path.iter()
            .try_fold(root.as_ref()?, |node, key| node.get(key))
            .cloned()
    };
    removals.iter().all(|e| match at(&now, &e.path) {
        None => true,
        found => found == at(&walked, &e.path),
    })
}

/// A file's checked change, ready to write.
struct Step<'a> {
    target: Target,
    text: String,
    pending: &'a Pending,
    /// Claude Code's lock on the file, held from when it was read until it is written.
    lock: Option<Lock>,
    staged: Option<Staged>,
}

/// Write each file's accepted changes, after copying each as it was to its backup. Every
/// file is checked first, so a file that changed while the person was answering stops the
/// run before anything is written. A file Claude Code rewrites while it runs is instead
/// locked and read again first, so its removals are made to what it holds then, and stays
/// locked until it is written. Every backup is staged beside its file before any file is
/// written, so a failure to back one up writes nothing; each replaces its earlier backup
/// only once its own file is written. A failure names the files written before it, which
/// stay written.
pub fn write(plan: &Plan) -> Result<Vec<Written>, Failed> {
    let mut written: Vec<Written> = vec![];
    let mut targets = vec![];
    for step in prepare(plan)? {
        let index = step.pending.index;
        let (wrote, error) = commit(step, &written);
        if let Some(wrote) = wrote {
            written.push(wrote);
            targets.push(index);
        }
        if let Some(error) = error {
            return Err(Failed {
                error,
                written,
                targets: Some(targets),
            });
        }
    }
    Ok(written)
}

/// A write that failed after writing the files it names.
#[derive(Debug)]
pub struct Failed {
    pub error: ScanError,
    /// Each file written before the failure, which stays written.
    pub written: Vec<Written>,
    /// Their targets' indices among the host's, every other target left unwritten; None when
    /// the write may have made any change it was asked to, such as one cut short.
    pub targets: Option<Vec<usize>>,
}

impl Failed {
    /// A write cut short, which may have made any change it was asked to.
    pub fn unknown(error: ScanError) -> Self {
        Failed {
            error,
            written: vec![],
            targets: None,
        }
    }
}

/// A failure that wrote nothing.
impl From<ScanError> for Failed {
    fn from(error: ScanError) -> Self {
        Failed {
            error,
            written: vec![],
            targets: Some(vec![]),
        }
    }
}

/// Each file of `plan` checked, locked when Claude Code rewrites it, and its backup staged,
/// ready to write; nothing is written yet.
fn prepare(plan: &Plan) -> Result<Vec<Step<'_>>, ScanError> {
    let mut checked = vec![];
    for pending in &plan.files {
        let mut target = pending.target.clone();
        let shown = target.resolved.display().to_string();
        let read = if target.lock {
            target
                .reread()
                .map(|()| removals_unchanged(&pending.target, &target, &pending.removals))
        } else {
            target.unchanged()
        };
        match read {
            Ok(true) => {}
            Ok(false) => {
                return Err(ScanError::new(format!(
                    "{shown} changed while token-max was running; nothing was written, so run it again"
                ))
                .with_kind(FailureKind::SettingsChanged));
            }
            Err(e) => {
                return Err(ScanError::new(format!(
                    "cannot read {shown} ({e}); nothing was written"
                )));
            }
        }
        let text = apply(&target, &pending.edits, &pending.removals).map_err(ScanError::new)?;
        checked.push((target, text, pending));
    }
    // A lock another program holds then stops the run before anything is written.
    checked.sort_by_key(|(target, _, _)| !target.lock);
    let mut steps: Vec<Step> = vec![];
    for (mut target, mut text, pending) in checked {
        let shown = target.resolved.display().to_string();
        let lock = if target.lock {
            let lock = Lock::take(Path::new(&target.file), crate::mcp::WAIT).map_err(|e| {
                ScanError::new(format!("cannot lock {shown} ({e}); nothing was written"))
            })?;
            target.reread().map_err(|e| {
                ScanError::new(format!("cannot read {shown} ({e}); nothing was written"))
            })?;
            if !removals_unchanged(&pending.target, &target, &pending.removals) {
                return Err(ScanError::new(format!(
                    "{shown} changed while token-max was running; nothing was written, so run it again"
                ))
                .with_kind(FailureKind::SettingsChanged));
            }
            text = apply(&target, &pending.edits, &pending.removals)
                .map_err(|e| ScanError::new(format!("{e}; nothing was written")))?;
            Some(lock)
        } else {
            None
        };
        steps.push(Step {
            target,
            text,
            pending,
            lock,
            staged: None,
        });
    }
    for step in &mut steps {
        step.staged = step.target.stage_backup().map_err(|e| {
            let shown = step.target.resolved.display();
            ScanError::new(format!(
                "cannot back up {shown} ({e}); nothing was written, and no earlier backup was replaced"
            ))
        })?;
    }
    Ok(steps)
}

/// Write one prepared file, after the files `written` before it: the file, if it was
/// written, and the failure, if any. A backup that cannot replace the earlier one fails
/// after its file is written, which then names the copy kept instead.
fn commit(step: Step<'_>, written: &[Written]) -> (Option<Written>, Option<ScanError>) {
    let Step {
        target,
        text,
        pending,
        lock,
        staged,
    } = step;
    let done = || {
        let done: Vec<&str> = written.iter().map(|w| w.file.as_str()).collect();
        if done.is_empty() {
            "nothing else was written".to_string()
        } else {
            format!("already wrote {}", done.join(", "))
        }
    };
    let shown = target.resolved.display().to_string();
    if let Err(e) = target.write(&text, lock.as_ref()) {
        let error = format!("cannot write {shown} ({e}); {}", done());
        return (None, Some(ScanError::new(error)));
    }
    let mut backup = staged.as_ref().map(|s| s.bak.display().to_string());
    let mut error = None;
    if let Some(staged) = staged {
        let temp = staged.temp.display().to_string();
        if let Err(e) = staged.commit() {
            let bak = backup.replace(temp.clone()).unwrap_or_default();
            error = Some(ScanError::new(format!(
                "wrote {shown}, but cannot replace its backup {bak} ({e}); its previous text is kept in {temp}; {}",
                done()
            )));
        }
    }
    // Held through the backup's commit too, so a run that waited for the lock never has
    // its backup replaced by an earlier run's older copy.
    drop(lock);
    let wrote = Written {
        file: target.file.clone(),
        resolved: (shown != target.file).then_some(shown),
        backup,
        edits: pending.changes(),
    };
    (Some(wrote), error)
}

/// The closing lines for one host: each file it wrote.
pub fn wrote(written: &[Written], style: &Style) -> String {
    let mut text = String::new();
    for w in written {
        let landed = w.resolved.as_ref().map_or_else(String::new, |r| {
            format!(", through its symlink to {}", style.file(r))
        });
        let kept = w.backup.as_ref().map_or_else(String::new, |b| {
            format!(" Backed up the old file to {}.", style.file(b))
        });
        let wrote = format!(
            "Wrote {} to {}{landed}.{kept}",
            plural(w.edits, "edit"),
            style.file(&w.file)
        );
        text += &style.spans(&[(&wrote, GREEN)], style.width, MARGIN, None);
    }
    text
}

/// What the doctor did on every host in `hosts`, each with what it wrote: the files, or
/// that it wrote nothing.
pub fn finish(hosts: &[(&Summary, &[Written], &Style)], style: &Style) -> String {
    let mut text = String::from("\n");
    for (_, written, style) in hosts {
        text += &wrote(written, style);
    }
    if hosts.iter().any(|(_, written, _)| !written.is_empty()) {
        return text;
    }
    let summaries = || hosts.iter().map(|(summary, _, _)| summary);
    text += &style.line(if !summaries().any(|s| s.answered) {
        if hosts.len() > 1 {
            "Nothing to change on these hosts."
        } else {
            "Nothing to change on this host."
        }
    } else if summaries().all(|s| s.offered == 0) {
        "token-max cannot make these changes; take the steps by hand it names."
    } else if summaries().all(|s| s.files.is_empty()) {
        "Nothing was accepted, so nothing was written."
    } else {
        "Nothing was written."
    });
    text
}

/// A settings.json with `edits` applied, keeping its key order and indentation.
fn apply_json<'a>(text: &str, edits: impl IntoIterator<Item = &'a Edit>) -> Result<String, String> {
    let mut root = if text.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str(text).map_err(|_| "the file is not valid JSON".to_string())?
    };
    let Value::Object(map) = &mut root else {
        return Err("the file does not hold a JSON object".into());
    };
    for edit in edits {
        let (last, parents) = edit.path.split_last().expect("edits name a setting");
        if edit.op == Op::Remove {
            let mut node = Some(&mut *map);
            for key in parents {
                node = node.and_then(|n| n.get_mut(key)?.as_object_mut());
            }
            if let Some(node) = node {
                node.shift_remove(last);
            }
            continue;
        }
        let mut node = &mut *map;
        for (i, key) in parents.iter().enumerate() {
            let child = node
                .entry(key.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            node = child
                .as_object_mut()
                .ok_or_else(|| format!("{} is not an object", edit.path[..=i].join(".")))?;
        }
        if edit.op == Op::Set {
            node.insert(last.clone(), edit.value.clone());
            continue;
        }
        let list = node
            .entry(last.clone())
            .or_insert_with(|| Value::Array(vec![]))
            .as_array_mut()
            .ok_or_else(|| format!("{} is not a list", edit.path.join(".")))?;
        if !list.contains(&edit.value) {
            list.push(edit.value.clone());
        }
    }
    let indent = indentation(text);
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    root.serialize(&mut serde_json::Serializer::with_formatter(
        &mut out, formatter,
    ))
    .expect("JSON values serialize");
    let mut out = String::from_utf8(out).expect("JSON is UTF-8");
    if text.ends_with('\n') || text.trim().is_empty() {
        out.push('\n');
    }
    Ok(out)
}

/// The indentation of a JSON file's first indented line; two spaces when it has none.
fn indentation(text: &str) -> String {
    for line in text.lines().skip(1) {
        let indent: String = line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        if indent.starts_with('\t') {
            return "\t".into();
        }
        if !indent.is_empty() {
            return indent;
        }
    }
    "  ".into()
}

/// A config.toml with `edits` applied, keeping its comments, order and formatting.
pub(crate) fn apply_toml<'a>(
    text: &str,
    edits: impl IntoIterator<Item = &'a Edit>,
) -> Result<String, String> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, TableLike};
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|_| "the file is not valid TOML".to_string())?;
    for edit in edits {
        let (last, parents) = edit.path.split_last().expect("edits name a setting");
        if edit.op == Op::Remove {
            let mut table: Option<&mut dyn TableLike> = Some(doc.as_table_mut());
            for key in parents {
                table = table.and_then(|t| t.get_mut(key)?.as_table_like_mut());
            }
            if let Some(table) = table {
                table.remove(last);
            }
            continue;
        }
        let mut table: &mut dyn TableLike = doc.as_table_mut();
        for (i, key) in parents.iter().enumerate() {
            let item = table.entry(key).or_insert_with(|| {
                let mut new = Table::new();
                new.set_implicit(true);
                Item::Table(new)
            });
            table = item
                .as_table_like_mut()
                .ok_or_else(|| format!("{} is not a table", edit.path[..=i].join(".")))?;
        }
        let path = edit.path.join(".");
        let value = toml_value(&edit.value);
        if edit.op == Op::Set {
            match table.get_mut(last) {
                Some(Item::Value(old)) => {
                    let decor = old.decor().clone();
                    *old = value;
                    *old.decor_mut() = decor;
                }
                Some(_) => return Err(format!("{path} is a table")),
                None => {
                    table.insert(last, Item::Value(value));
                }
            }
            continue;
        }
        // A table joins a list of tables; one with the same path, as a skill's entry has,
        // is updated in place instead.
        if let Value::Object(fields) = &edit.value {
            let matches = |t: &dyn TableLike| {
                fields.get("path").is_some_and(|p| {
                    t.get("path")
                        .and_then(Item::as_value)
                        .is_some_and(|v| same(v, p))
                })
            };
            let update = |t: &mut dyn TableLike| {
                for (key, v) in fields {
                    match t.get_mut(key) {
                        Some(Item::Value(old)) => {
                            let decor = old.decor().clone();
                            *old = toml_value(v);
                            *old.decor_mut() = decor;
                        }
                        _ => {
                            t.insert(key, Item::Value(toml_value(v)));
                        }
                    }
                }
            };
            match table.get_mut(last) {
                None => {
                    let mut list = ArrayOfTables::new();
                    let mut new = Table::new();
                    update(&mut new);
                    list.push(new);
                    table.insert(last, Item::ArrayOfTables(list));
                }
                Some(Item::ArrayOfTables(list)) => {
                    let found = list.iter().position(|t| matches(t));
                    match found {
                        Some(i) => update(list.get_mut(i).expect("found above")),
                        None => {
                            let mut new = Table::new();
                            update(&mut new);
                            list.push(new);
                        }
                    }
                }
                Some(Item::Value(toml_edit::Value::Array(list))) => {
                    let found = list
                        .iter_mut()
                        .find_map(|v| v.as_inline_table_mut().filter(|t| matches(&**t)));
                    match found {
                        Some(t) => update(t),
                        None => list.push(value),
                    }
                }
                Some(_) => return Err(format!("{path} is not a list")),
            }
            continue;
        }
        match table.get_mut(last) {
            None => {
                let mut list = toml_edit::Array::new();
                list.push(value);
                table.insert(last, Item::Value(toml_edit::Value::Array(list)));
            }
            Some(Item::Value(toml_edit::Value::Array(list))) => {
                if !list.iter().any(|v| same(v, &edit.value)) {
                    list.push(value);
                }
            }
            Some(_) => return Err(format!("{path} is not a list")),
        }
    }
    Ok(doc.to_string())
}

/// Whether a TOML scalar equals a JSON one.
fn same(toml: &toml_edit::Value, json: &Value) -> bool {
    match (toml, json) {
        (toml_edit::Value::String(a), Value::String(b)) => a.value() == b,
        (toml_edit::Value::Boolean(a), Value::Bool(b)) => a.value() == b,
        (toml_edit::Value::Integer(a), Value::Number(b)) => b.as_i64() == Some(*a.value()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Workspace;

    fn edit(path: &str, value: impl Into<Value>, append: bool) -> Edit {
        let op = if append { Op::Append } else { Op::Set };
        Edit {
            path: path.split('.').map(String::from).collect(),
            value: value.into(),
            op,
        }
    }

    #[test]
    fn retention_is_edited_in_the_settings_file_that_owns_it_and_else_left_by_hand() {
        let profile = crate::test_support::make_profile("native", "/synthetic/.claude");
        let file = profile.settings_file.clone();
        let control = |owner: String| RetentionControl {
            days: Some(30),
            owner,
        };
        for owner in [
            format!("{file}:cleanupPeriodDays"),
            format!("{file}:cleanupPeriodDays (default)"),
        ] {
            let How::Edit(patch) = retention_how(&control(owner), 365, &profile) else {
                panic!("the file owns the setting");
            };
            assert_eq!(patch.file, file);
            assert_eq!(patch.edits, [Edit::set("cleanupPeriodDays", 365)]);
        }
        // A managed file outranks the user's, so editing the user's changes nothing.
        let How::Manual { step, reason } = retention_how(
            &control("/etc/claude-code/managed-settings.json:cleanupPeriodDays".into()),
            365,
            &profile,
        ) else {
            panic!("another file owns the setting");
        };
        assert_eq!(step, "set cleanupPeriodDays to 365");
        assert!(reason.contains("sets it; token-max edits only"), "{reason}");
    }

    #[test]
    fn a_switch_is_one_edit_per_settings_file_its_line_covers() {
        use crate::test_support::{make_profile, make_t3_profile};
        let native = make_profile("native", "/synthetic/.claude");
        let t3 = make_t3_profile("agent", "/synthetic/.claude");
        let work = make_profile("work", "/synthetic/.claude-work");
        let deny = || edit("permissions.deny", "Agent", true);
        // Native Claude Code and a T3 instance sharing ~/.claude get one edit there.
        let How::Edit(patch) = switch(&[&native, &t3], deny(), false) else {
            panic!("one shared settings file is one edit")
        };
        assert_eq!(patch.file, "/synthetic/.claude/settings.json");
        // Requests copied into two homes' histories could have come from either.
        let How::Manual { step, reason } = switch(&[&native, &work], deny(), false) else {
            panic!("two settings files are a step by hand")
        };
        assert!(
            step.starts_with(
                "in /synthetic/.claude/settings.json and /synthetic/.claude-work/settings.json, set "
            ),
            "{step}"
        );
        assert!(reason.contains("several profiles"), "{reason}");
    }

    #[cfg(unix)]
    #[test]
    fn a_switch_across_homes_names_outranking_files_and_one_linked_file_is_one_edit() {
        use crate::test_support::make_profile;
        let w = Workspace::new();
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let project = w.home.join("repo/.claude/settings.json");
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(&project, r#"{"enableArtifact": true}"#).unwrap();
        let mut native = make_profile("native", &text(&w.claude));
        native.outranking_files = vec![text(&project)];
        let work = make_profile("work", &text(&w.home.join(".claude-work")));
        let off = || edit("enableArtifact", false, false);
        // A project that turns it back on is named, since the homes' edits would not hold.
        let How::Manual { step, .. } = switch(&[&native, &work], off(), false) else {
            panic!("two homes are a step by hand")
        };
        assert!(
            step.contains(&format!("and in {} where it is set", text(&project))),
            "{step}"
        );
        // Two homes whose settings.json links one dotfile take one edit to it.
        std::fs::write(w.claude.join("settings.json"), "{}").unwrap();
        let alias = w.home.join(".claude-alias");
        std::fs::create_dir_all(&alias).unwrap();
        std::os::unix::fs::symlink(w.claude.join("settings.json"), alias.join("settings.json"))
            .unwrap();
        let linked = make_profile("linked", &text(&alias));
        native.outranking_files.clear();
        assert!(matches!(
            switch(&[&native, &linked], off(), false),
            How::Edit(_)
        ));
    }

    /// A change saving $10/mo, 10% of the host's spend; its report line is its name's
    /// first byte.
    fn change(name: &str, file: &Path, harness: Harness, edits: Vec<Edit>) -> Fix {
        Fix {
            name: name.into(),
            value: "on -> off".into(),
            suggested: false,
            saving: Some(10.0),
            margin: None,
            verb: "saves",
            share: Some(0.1.into()),
            what: String::new(),
            evidence: String::new(),
            origins: vec![Origin::Check(usize::from(name.as_bytes()[0]))],
            section: crate::doctor::Section {
                kind: crate::doctor::Kind::Setting,
                label: name.into(),
                member: name.into(),
                location: None,
            },
            profile: String::new(),
            removal: vec![],
            proof: None,
            how: How::Edit(Patch {
                file: file.to_string_lossy().into_owned(),
                harness,
                edits,
            }),
        }
    }

    #[test]
    fn edits_left_to_make_take_one_line_per_key_and_their_exact_text_under_details() {
        let settings = Path::new("/synthetic/home/.claude/settings.json");
        let config = Path::new("/synthetic/home/.codex/config.toml");
        // A removal's model name holds a dot, so its key is quoted to read as one.
        let old = Edit {
            path: vec![
                "modelSettings".into(),
                "claude-opus-4.6".into(),
                "autoCompactWindow".into(),
            ],
            value: Value::Null,
            op: Op::Remove,
        };
        let fixes = [
            change(
                "A",
                settings,
                Harness::Claude,
                vec![
                    edit("permissions.deny", "X", true),
                    edit("skillOverrides.a", "off", false),
                ],
            ),
            change(
                "B",
                settings,
                Harness::Claude,
                vec![
                    edit("permissions.deny", "Y", true),
                    edit("skillOverrides.b", "off", false),
                    edit("fastMode", false, false),
                    edit(
                        "deniedMcpServers",
                        serde_json::json!({ "serverName": "docs" }),
                        true,
                    ),
                ],
            ),
            // An edit two changes make is listed once.
            change(
                "C",
                settings,
                Harness::Claude,
                vec![
                    edit("permissions.deny", "X", true),
                    edit("autoMemoryEnabled", false, false),
                    old,
                ],
            ),
            change(
                "D",
                config,
                Harness::Codex,
                vec![Edit {
                    path: vec!["mcp_servers".into(), "my.server".into(), "enabled".into()],
                    value: false.into(),
                    op: Op::Set,
                }],
            ),
            Fix {
                how: How::Manual {
                    step: "uninstall the plugin in /synthetic/home/.claude".into(),
                    reason: "token-max does not uninstall plugins".into(),
                },
                ..change("Plugin", settings, Harness::Claude, vec![])
            },
        ];
        let style = Style {
            color: false,
            unicode: false,
            width: None,
            home: Some("/synthetic/home".into()),
            host: Some("devbox".into()),
        };
        let remaining = Remaining::of(&fixes, &style);
        let files: Vec<(&str, Vec<String>)> = remaining.files(false).collect();
        assert_eq!(
            files,
            [
                (
                    "devbox:~/.claude/settings.json",
                    vec![
                        "permissions.deny += X, Y (2)".to_string(),
                        r#"skillOverrides.{a, b} = "off" (2)"#.into(),
                        // Top-level settings share no parent, so they stay apart.
                        "fastMode = false".into(),
                        r#"deniedMcpServers += {"serverName":"docs"}"#.into(),
                        "autoMemoryEnabled = false".into(),
                        r#"remove modelSettings."claude-opus-4.6".autoCompactWindow"#.into(),
                    ]
                ),
                (
                    "devbox:~/.codex/config.toml",
                    vec![r#"mcp_servers."my.server".enabled = false"#.to_string()]
                ),
            ]
        );
        let exact: Vec<(&str, Vec<String>)> = remaining.files(true).collect();
        assert_eq!(
            exact[0].1[..2],
            [
                r#""permissions": {"deny": ["X"]} (added to the list)"#,
                r#""skillOverrides": {"a": "off"}"#,
            ]
        );
        assert_eq!(exact[0].1.len(), 8);
        assert_eq!(
            exact[0].1[7],
            r#"remove modelSettings."claude-opus-4.6".autoCompactWindow"#
        );
        assert_eq!(
            remaining.steps(),
            [(
                "Plugin".to_string(),
                // slash ok: the step's text passes through, its home shortened
                "uninstall the plugin in ~/.claude".to_string(),
                "token-max does not uninstall plugins".to_string()
            )]
        );
        // Each file is its own section, its lines wrapping under it, then the steps.
        let text = crate::report::closing(
            &remaining,
            "EDITS",
            crate::report::ReportOptions {
                width: Some(40),
                ..Default::default()
            },
        );
        assert!(
            text.starts_with(
                "\n  EDITS  devbox:~/.claude/settings.json\n    permissions.deny += X, Y (2)\n"
            ),
            "{text}"
        );
        // slash ok: the step's text passes through, its home shortened
        let steps = "\n  STEPS BY HAND  devbox\n    Plugin: uninstall the plugin in\n      ~/.claude (since token-max does\n      not uninstall plugins)\n";
        assert!(text.ends_with(steps), "{text}");
        assert_eq!(
            crate::report::closing(&Remaining::default(), "EDITS", Default::default()),
            ""
        );
    }

    #[test]
    fn the_walk_leaves_listed_every_edit_it_did_not_write() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        std::fs::write(&settings, "{}\n").unwrap();
        let fixes = vec![
            change(
                "A",
                &settings,
                Harness::Claude,
                vec![edit("a", false, false)],
            ),
            // B shares A's edit, which writing A makes.
            change(
                "B",
                &settings,
                Harness::Claude,
                vec![edit("a", false, false), edit("b", false, false)],
            ),
            Fix {
                how: How::Manual {
                    step: "unset C".into(),
                    reason: "the environment sets it".into(),
                },
                ..change("C", &settings, Harness::Claude, vec![])
            },
        ];
        let owner = Owner::new(fixes, vec![], None, 0.0.into());
        let mut selection = Selection::default();
        // A is accepted, B declined.
        for (offer, yes) in [(0, true), (1, false)] {
            selection
                .apply(owner.offers(), Event::Choose { offer, yes })
                .unwrap();
        }
        let style = style(&w);
        let left = |wrote| {
            let remaining = selection.unwritten(owner.offers(), &landed(&selection, wrote), &style);
            let lines: Vec<String> = remaining.files(false).flat_map(|(_, l)| l).collect();
            let steps: Vec<String> = remaining
                .steps()
                .iter()
                .map(|(n, _, _)| n.clone())
                .collect();
            (lines, steps)
        };
        // Once A is written, B and the step are left; a no at the confirm leaves A too.
        assert_eq!(left(true), (vec!["b = false".into()], vec!["C".into()]));
        assert_eq!(
            left(false),
            (
                vec!["a = false".into(), "b = false".into()],
                vec!["C".into()]
            )
        );
    }

    #[test]
    fn the_walk_leaves_listed_the_mcp_removals_and_blocks_it_did_not_write() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let state = w.home.join(".claude.json");
        let config = w.codex.join("config.toml");
        std::fs::write(&settings, "{}\n").unwrap();
        std::fs::write(&state, "{\n  \"mcpServers\": {\"A\": {}, \"B\": {}}\n}\n").unwrap();
        std::fs::write(&config, "[mcp_servers.off]\nenabled = false\n").unwrap();
        let a = entry(&state, Harness::Claude, &["mcpServers", "A"]);
        let b = entry(&state, Harness::Claude, &["mcpServers", "B"]);
        let gmail = Definition::Deny(crate::mcp::Deny {
            name: "Gmail".into(),
            since: (1, 330),
            step: "disconnect it at claude.ai".into(),
            reason: "it is a claude.ai connector".into(),
        });
        let plugin = |name: &str| Definition::Manual {
            step: format!("uninstall plugin {name}"),
            reason: "token-max does not uninstall plugins".into(),
        };
        let fixes = vec![
            server(
                "A",
                6.0,
                &settings,
                vec![Definition::Entry(a), gmail, plugin("a")],
            ),
            server("B", 2.0, &settings, vec![Definition::Entry(b), plugin("b")]),
        ];
        let off = entry(&config, Harness::Codex, &["mcp_servers", "off"]);
        let owner = Owner::new(
            fixes,
            vec![Definition::Entry(off), plugin("off")],
            None,
            0.0.into(),
        );
        let mut selection = Selection::default();
        // A and the removal of its entry are accepted, not its block; B is declined, and so
        // is the cleanup of the server off already.
        for event in [
            Event::Choose {
                offer: 0,
                yes: true,
            },
            Event::Remove { offer: 0, entry: 0 },
            Event::Choose {
                offer: 1,
                yes: false,
            },
        ] {
            selection.apply(owner.offers(), event).unwrap();
        }
        let style = style(&w);
        let left = |wrote| -> Vec<Vec<String>> {
            selection
                .unwritten(owner.offers(), &landed(&selection, wrote), &style)
                .files(false)
                .map(|(_, lines)| lines)
                .collect()
        };
        // Once written, A's block is left, and B's removal is moot since B stays on.
        assert_eq!(
            left(true),
            [
                vec![
                    "permissions.deny += mcp__B".to_string(),
                    r#"deniedMcpServers += {"serverName":"Gmail"}"#.into()
                ],
                vec!["remove [mcp_servers.off]".into()],
            ]
        );
        // A no at the confirm leaves A's removal too.
        assert_eq!(
            left(false),
            [
                vec![
                    "permissions.deny += mcp__A, mcp__B (2)".to_string(),
                    r#"deniedMcpServers += {"serverName":"Gmail"}"#.into()
                ],
                vec!["remove mcpServers.A".into()],
                vec!["remove [mcp_servers.off]".into()],
            ]
        );
        // The plan writes the settings file the block lands in and the state file the removal
        // edits: two files, though the walk's answers are one yes and one removal.
        let plan = owner.plan(selection.events()).unwrap();
        assert_eq!(plan.file_count(), 2);
        // Its changes are the setting A's yes sets and the entry removed.
        assert_eq!(plan.change_count(), 2);
        // The accepted change's step by hand and the cleanup's are left; the declined B's is
        // moot.
        let steps: Vec<(String, String)> = selection
            .unwritten(owner.offers(), &landed(&selection, true), &style)
            .steps()
            .iter()
            .map(|(name, step, _)| (name.clone(), step.clone()))
            .collect();
        assert_eq!(
            steps,
            [
                ("A".to_string(), "uninstall plugin a".to_string()),
                (CLEANUP.into(), "uninstall plugin off".into()),
            ]
        );
        // A write that failed after the settings file, and lost word of the state file,
        // leaves A's own setting written and its removal unknown, so neither reads as unwritten.
        let targets = selection.targets();
        let files = |remaining: Remaining| -> Vec<Vec<String>> {
            remaining.files(false).map(|(_, lines)| lines).collect()
        };
        let partial = Landed {
            written: vec![targets[0]],
            unknown: vec![targets[1]],
        };
        assert_eq!(
            files(selection.unwritten(owner.offers(), &partial, &style)),
            left(true)
        );
        assert_eq!(
            files(selection.unconfirmed(owner.offers(), &partial, &style)),
            [vec!["remove mcpServers.A".to_string()]]
        );
        // The settings file alone unknown names A's own setting, not the block it declined.
        let partial = Landed {
            written: vec![targets[1]],
            unknown: vec![targets[0]],
        };
        assert_eq!(
            files(selection.unconfirmed(owner.offers(), &partial, &style)),
            [vec!["permissions.deny += mcp__A".to_string()]]
        );
        assert_eq!(
            files(selection.unwritten(owner.offers(), &partial, &style))[0],
            [
                "permissions.deny += mcp__B".to_string(),
                r#"deniedMcpServers += {"serverName":"Gmail"}"#.into()
            ]
        );
    }

    /// What a write of every target `selection` accepted changes in came to: all written
    /// when `wrote`, else none.
    fn landed(selection: &Selection, wrote: bool) -> Landed {
        Landed {
            written: if wrote { selection.targets() } else { vec![] },
            unknown: vec![],
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_written_through_one_symlink_is_not_left_under_another() {
        let w = Workspace::new();
        let config = w.codex.join("config.toml");
        let link = w.home.join("linked.toml");
        std::fs::write(&config, "[mcp_servers.off]\nenabled = false\n").unwrap();
        std::os::unix::fs::symlink(&config, &link).unwrap();
        let turned_off = [&config, &link]
            .map(|f| Definition::Entry(entry(f, Harness::Codex, &["mcp_servers", "off"])));
        let owner = Owner::new(vec![], turned_off.to_vec(), None, 0.0.into());
        let mut selection = Selection::default();
        selection
            .apply(owner.offers(), Event::Cleanup { entry: 0 })
            .unwrap();
        let left = |wrote| {
            selection
                .unwritten(owner.offers(), &landed(&selection, wrote), &style(&w))
                .files(false)
                .count()
        };
        // One file under two names: removing the table under one removes it under both.
        assert_eq!(left(true), 0);
        assert_eq!(left(false), 2);
    }

    #[test]
    fn a_codex_server_turned_off_and_removed_counts_as_one_change() {
        let w = Workspace::new();
        let config = w.codex.join("config.toml");
        std::fs::write(
            &config,
            "model = \"m\"\n\n[mcp_servers.x]\ncommand = \"x\"\n",
        )
        .unwrap();
        let fix = Fix {
            removal: vec![Definition::Entry(entry(
                &config,
                Harness::Codex,
                &["mcp_servers", "x"],
            ))],
            ..change(
                "X",
                &config,
                Harness::Codex,
                vec![edit("mcp_servers.x.enabled", false, false)],
            )
        };
        let owner = Owner::new(vec![fix], vec![], None, 0.0.into());
        let events = [
            Event::Choose {
                offer: 0,
                yes: true,
            },
            Event::Remove { offer: 0, entry: 0 },
        ];
        let plan = owner.plan(&events).unwrap();
        // The removal deletes the table the edit sets `enabled` in: one change to the file.
        assert_eq!(plan.change_count(), 1);
        // A write whose result was lost names only the removal to check.
        let mut selection = Selection::default();
        for event in events {
            selection.apply(owner.offers(), event).unwrap();
        }
        let unknown = Landed {
            written: vec![],
            unknown: selection.targets(),
        };
        let style = style(&w);
        let unconfirmed = selection.unconfirmed(owner.offers(), &unknown, &style);
        let lines: Vec<Vec<String>> = unconfirmed.files(false).map(|(_, l)| l).collect();
        assert_eq!(lines, [vec!["remove [mcp_servers.x]".to_string()]]);
        let written = write(&plan).unwrap();
        assert_eq!(written[0].edits, 1);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "model = \"m\"\n");
    }

    /// What became of the change named `name`.
    fn choice<'a>(plan: &'a Plan, name: &str) -> &'a Choice {
        let origin = Origin::Check(usize::from(name.as_bytes()[0]));
        &plan.choices.iter().find(|(o, _)| *o == origin).unwrap().1
    }

    /// The step by hand the change named `name` became.
    fn by_hand<'a>(plan: &'a Plan, name: &str) -> &'a str {
        match choice(plan, name) {
            Choice::Manual(step) => step,
            other => panic!("{name} is {other:?}, not by hand"),
        }
    }

    fn style(w: &Workspace) -> Style {
        Style {
            color: false,
            unicode: false,
            width: None,
            home: Some(w.home.to_string_lossy().into_owned()),
            host: None,
        }
    }

    /// Walk this host's `fixes` and `turned_off` servers as `doctor` does, returning its plan.
    fn ask(
        fixes: Vec<Fix>,
        turned_off: Vec<Definition>,
        style: &Style,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<Asked> {
        let owner = Owner::new(fixes, turned_off, style.home.clone(), 100.0.into());
        let hosts = [Walking {
            label: None,
            offers: owner.offers(),
            style,
        }];
        let selections = super::ask(&hosts, style, input, output)?;
        Ok(Asked {
            plan: owner.plan(selections[0].events()).unwrap(),
            summary: selections[0].summary(owner.offers()),
            total: super::accepted(&[(&selections[0], owner.offers())], "Accepted"),
        })
    }

    /// One host's plan and its summary, as `doctor` makes both from the walk.
    struct Asked {
        plan: Plan,
        summary: Summary,
        /// What the accepted changes save together, as the report after the walk says.
        total: String,
    }

    impl std::ops::Deref for Asked {
        type Target = Plan;

        fn deref(&self) -> &Plan {
            &self.plan
        }
    }

    /// Confirm one host's plan as `doctor` does.
    fn confirm(
        plan: &Asked,
        style: &Style,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        let preview = preview(plan, style);
        let request = Confirm {
            preview: &preview,
            hosts: vec![(&plan.summary, style)],
        };
        super::confirm(&request, style, input, output)
    }

    /// The closing lines for one host.
    fn finish(plan: &Asked, written: &[Written], style: &Style) -> String {
        super::finish(&[(&plan.summary, written, style)], style)
    }

    /// Walk `fixes` answering with `answers`, returning the plan and what was printed.
    fn walk(fixes: Vec<Fix>, w: &Workspace, answers: &str) -> (Asked, String) {
        let mut printed = vec![];
        let plan = ask(
            fixes,
            vec![],
            &style(w),
            &mut answers.as_bytes(),
            &mut printed,
        )
        .unwrap();
        (plan, String::from_utf8(printed).unwrap())
    }

    #[test]
    fn billing_is_asked_per_root_until_answered_and_end_of_input_skips_every_host() {
        let w = Workspace::new();
        let home = w.home.to_string_lossy().into_owned();
        let mut printed = vec![];
        let mut questions = BillingQuestions::default();
        let mut ask = |root: &str, style: &Style, input: &str| {
            questions
                .ask(root, style, &mut input.as_bytes(), &mut printed)
                .unwrap()
        };
        // An unrecognized answer asks the same profile again.
        let local = format!("{home}/.claude-a");
        assert_eq!(ask(&local, &style(&w), "maybe\nP\n"), Some(Billing::Plan));
        assert_eq!(ask(&local, &style(&w), "skip\n"), None);
        assert_eq!(ask(&local, &style(&w), "api\n"), Some(Billing::Api));
        // A destination's roots are shown from its home, after its name, and escaped.
        let remote = Style {
            home: Some("/home/dev".into()),
            host: Some("devbox".into()),
            ..style(&w)
        };
        assert_eq!(ask("/home/dev/.claude", &remote, "a\n"), Some(Billing::Api));
        // Input ends on this one, so no later question is asked.
        assert_eq!(ask("/srv/\u{1b}[2J", &remote, ""), None);
        assert_eq!(ask("/home/dev/.claude", &remote, "p\n"), None);
        questions.finish(&mut printed).unwrap();
        let printed = String::from_utf8(printed).unwrap();
        // slash ok: the home is abbreviated in the string it was given
        assert_eq!(printed.matches("How is ~/.claude-a paid for?").count(), 4);
        assert!(
            printed.contains("How is devbox:~/.claude paid for?"),
            "{printed}"
        );
        assert!(
            printed.contains("How is devbox:/srv/\\u001b[2J paid for?"),
            "{printed}"
        );
        assert_eq!(printed.matches("paid for?").count(), 6, "{printed}");
        assert!(
            printed.ends_with("\n\n"),
            "the report follows as its own section"
        );
        let mut printed = vec![];
        BillingQuestions::default().finish(&mut printed).unwrap();
        assert!(printed.is_empty(), "nothing to ask prints nothing");
    }

    #[test]
    fn the_opening_counts_each_file_once_under_its_first_root() {
        use crate::test_support::{make_profile, make_snapshot, make_t3_profile};
        let snapshot = |profiles: &[&str], bytes| crate::model::Snapshot {
            profiles: profiles.iter().map(|p| p.to_string()).collect(),
            bytes,
            ..make_snapshot("", &[], 0)
        };
        let mut codex = make_profile("codex", "/home/u/.codex");
        codex.harness = Harness::Codex;
        let discovery = crate::discovery::Discovery {
            roots: vec![],
            // T3's instance shares the native root, and so its files.
            profiles: vec![
                make_profile("claude", "/home/u/.claude"),
                make_t3_profile("t3", "/home/u/.claude"),
                codex,
            ],
            snapshots: vec![
                snapshot(&["claude", "t3"], 1_500_000_000),
                snapshot(&["t3"], 500),
                snapshot(&["codex"], 1),
            ],
            t3: vec![],
        };
        let found = Found::list(&discovery);
        let claude = Found {
            harness: Harness::Claude,
            root: "/home/u/.claude".into(),
            files: 2,
            bytes: 1_500_000_500,
        };
        let codex = Found {
            harness: Harness::Codex,
            root: "/home/u/.codex".into(),
            files: 1,
            bytes: 1,
        };
        assert_eq!(found, [claude, codex]);

        let style = |unicode, width| Style {
            color: false,
            unicode,
            width,
            home: Some("/home/u".into()),
            host: None,
        };
        let text = opening(&found, &[], &style(true, Some(100)));
        assert!(text.contains("  ▀█▀ █▀█"), "{text}");
        assert!(
            // slash ok: the fake /home/u root is abbreviated as given
            text.contains("\n  ✓ Claude Code  ~/.claude  2 transcripts  1.5 GB\n"),
            "{text}"
        );
        assert!(
            // slash ok: the fake /home/u root is abbreviated as given
            text.contains("\n  ✓ Codex        ~/.codex   1 transcript      1 B\n"),
            "{text}"
        );
        assert!(text.contains("token-max doctor --ssh <host>"), "{text}");
        // A narrow or plain terminal gets the name as text, and SSH destinations replace the hint.
        let devbox = ["devbox".to_string()];
        for narrow in [style(true, Some(40)), style(false, None)] {
            let text = opening(&found, &devbox, &narrow);
            assert!(text.starts_with("\n  token-max "), "{text}");
            assert!(!text.contains("█") && !text.contains("<host>"), "{text}");
            assert!(text.contains("\n  + devbox over SSH\n"), "{text}");
        }
        // A table wider than the terminal puts each root's figures below it.
        let text = opening(&found, &devbox, &style(true, Some(40)));
        assert!(text.lines().all(|l| l.chars().count() <= 40), "{text}");
        assert!(
            // slash ok: the fake /home/u root is abbreviated as given
            text.contains("\n  ✓ Claude Code  ~/.claude\n    2 transcripts  1.5 GB\n"),
            "{text}"
        );
        assert!(
            // slash ok: the fake /home/u root is abbreviated as given
            text.contains("\n  ✓ Codex        ~/.codex\n    1 transcript      1 B\n"),
            "{text}"
        );
        assert!(opening(&[], &[], &style(false, None)).contains("No transcripts found"));
    }

    #[test]
    fn json_edits_keep_key_order_and_indentation_and_add_to_lists_once() {
        let text = "{\n    \"z\": 1,\n    \"permissions\": {\n        \"deny\": [\"Read\"]\n    },\n    \"a\": true\n}\n";
        let edited = apply_json(
            text,
            &[
                edit("permissions.deny", "Agent", true),
                edit("permissions.deny", "Read", true),
                edit("a", false, false),
                edit("env.X", "1", false),
                edit("z", 2, false),
            ],
        )
        .unwrap();
        assert_eq!(
            edited,
            "{\n    \"z\": 2,\n    \"permissions\": {\n        \"deny\": [\n            \"Read\",\n            \"Agent\"\n        ]\n    },\n    \"a\": false,\n    \"env\": {\n        \"X\": \"1\"\n    }\n}\n"
        );
        assert_eq!(
            apply_json("{\n\t\"a\": 1\n}", &[edit("a", 2, false)]).unwrap(),
            "{\n\t\"a\": 2\n}"
        );
        assert_eq!(
            apply_json("", &[edit("a", 1, false)]).unwrap(),
            "{\n  \"a\": 1\n}\n"
        );
        // A removal deletes the key, keeping its parent, and is a no-op where nothing is set.
        let remove = |path: &[&str]| Edit::remove(path);
        assert_eq!(
            apply_json(
                "{\n  \"env\": {\n    \"A\": \"50\",\n    \"B\": \"1\"\n  }\n}\n",
                &[
                    remove(&["env", "A"]),
                    remove(&["env", "C"]),
                    remove(&["x", "y"])
                ],
            )
            .unwrap(),
            "{\n  \"env\": {\n    \"B\": \"1\"\n  }\n}\n"
        );
        assert_eq!(
            apply_toml(
                "a = 1 # keep\nb = 2\n",
                &[remove(&["b"]), remove(&["c", "d"])]
            )
            .unwrap(),
            "a = 1 # keep\n"
        );
        for (text, error) in [
            (r#"{"permissions": "x"}"#, "permissions is not an object"),
            (
                r#"{"permissions": {"deny": "x"}}"#,
                "permissions.deny is not a list",
            ),
            ("[]", "the file does not hold a JSON object"),
        ] {
            assert_eq!(
                apply_json(text, &[edit("permissions.deny", "Agent", true)]),
                Err(error.into())
            );
        }
    }

    #[test]
    fn toml_edits_keep_comments_and_update_a_skill_entry_in_place() {
        let text = "# mine\nmodel = \"gpt\" # keep\n\n[features]\napps = true # apps\n\n[[skills.config]]\npath = \"/a/SKILL.md\"\nenabled = true\n";
        let skill = |path: &str| serde_json::json!({ "path": path, "enabled": false });
        let edited = apply_toml(
            text,
            &[
                edit("features.apps", false, false),
                edit("features.memories", false, false),
                edit("tui.auto_recap", false, false),
                edit("model_auto_compact_token_limit", 200_000, false),
                edit("mcp_servers.docs.disabled_tools", "write", true),
                edit("mcp_servers.docs.disabled_tools", "write", true),
                edit("skills.config", skill("/a/SKILL.md"), true),
                edit("skills.config", skill("/b/SKILL.md"), true),
            ],
        )
        .unwrap();
        for kept in [
            "# mine\n",
            "model = \"gpt\" # keep\n",
            "apps = false # apps\n",
        ] {
            assert!(edited.contains(kept), "{kept:?} in {edited}");
        }
        let parsed = crate::discovery::parse_toml(&edited).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({
                "model": "gpt",
                "model_auto_compact_token_limit": 200_000,
                "features": { "apps": false, "memories": false },
                "skills": { "config": [skill("/a/SKILL.md"), skill("/b/SKILL.md")] },
                "tui": { "auto_recap": false },
                "mcp_servers": { "docs": { "disabled_tools": ["write"] } },
            })
        );
        assert_eq!(
            apply_toml("features = 1\n", &[edit("features.apps", false, false)]),
            Err("features is not a table".into())
        );
        assert_eq!(
            apply_toml("[tui]\n", &[edit("tui", false, false)]),
            Err("tui is a table".into())
        );
    }

    #[test]
    fn a_host_replays_only_answers_to_the_changes_it_offered() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        std::fs::write(&settings, "{}\n").unwrap();
        let fix = change(
            "A",
            &settings,
            Harness::Claude,
            vec![edit("a", true, false)],
        );
        let owner = Owner::new(vec![fix.clone()], vec![], None, 0.0.into());
        // As another host's walk reads them.
        let json = serde_json::to_string(owner.offers()).unwrap();
        let offers: Offers = serde_json::from_str(&json).unwrap();
        assert_eq!(offers.offers[0].fix, fix);
        assert_eq!(offers.files, [settings.to_string_lossy()]);
        let choose = |offer, yes| Event::Choose { offer, yes };
        let remove = Event::Remove { offer: 0, entry: 0 };
        for (events, refused) in [
            (vec![choose(1, true)], "not offered"),
            (vec![Event::Cleanup { entry: 0 }], "not offered"),
            // A removal follows only a yes to its change, and names one of its entries.
            (vec![remove], "did not accept"),
            (vec![choose(0, false), remove], "did not accept"),
            (vec![choose(0, true), remove], "not offered"),
        ] {
            let error = owner.plan(&events).unwrap_err().message;
            assert!(error.contains(refused), "{events:?}: {error}");
        }
        let plan = owner
            .plan(&[Event::Choose {
                offer: 0,
                yes: true,
            }])
            .unwrap();
        assert_eq!(
            plan.files
                .iter()
                .map(|p| &p.target.file)
                .collect::<Vec<_>>(),
            [&settings.to_string_lossy()]
        );
        assert_eq!(*choice(&plan, "A"), Choice::Accepted);
        assert_eq!(offers.check(), Ok(()));
        let mut stray = offers.clone();
        stray.offers[0].target = 1;
        assert!(stray.check().is_err());
        let mut manual = offers.clone();
        manual.offers[0].fix.how = How::Manual {
            step: "edit it".into(),
            reason: "why".into(),
        };
        assert!(manual.check().is_err());
        // A saving verb this build never prints is refused.
        assert!(json.contains("\"saves\""));
        let forged = json.replace("\"saves\"", "\"proves\"");
        assert!(serde_json::from_str::<Offers>(&forged).is_err());
    }

    #[test]
    fn the_walk_writes_each_file_once_with_its_accepted_edits() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let config = w.codex.join("config.toml");
        std::fs::write(&settings, "{\n  \"keep\": 1\n}\n").unwrap();
        let fixes = vec![
            change(
                "A",
                &settings,
                Harness::Claude,
                vec![edit("a", true, false)],
            ),
            change(
                "B",
                &settings,
                Harness::Claude,
                vec![edit("b", true, false)],
            ),
            change(
                "C",
                &settings,
                Harness::Claude,
                vec![edit("c", true, false)],
            ),
            change("D", &config, Harness::Codex, vec![edit("d", true, false)]),
            change("E", &config, Harness::Codex, vec![edit("e", true, false)]),
            Fix {
                how: How::Manual {
                    step: "set X=1 where it is exported".into(),
                    reason: "the X environment variable sets it".into(),
                },
                ..change("F", &config, Harness::Codex, vec![])
            },
        ];
        // Anything but an answer asks again; a quit leaves the rest unaccepted.
        let (plan, printed) = walk(fixes, &w, "y\nmaybe\nn\nyes\nq\n");
        assert_eq!(printed.matches("Accept? [y]es, [n]o, [q]uit: ").count(), 5);
        assert!(printed.starts_with("\n  5 questions, biggest saving first.\n  Nothing is written until you confirm the list at the end.\n"));
        // A card shows the change, not the edit, which the confirm shows once as a diff.
        assert!(printed.contains(
            "\n  [1/5] A  saves $10/mo  10%\n        on -> off  Recommended\n  Accept? [y]es, [n]o, [q]uit:   Accepted so far: about $10/mo, 10% of this host's spend.\n"
        ), "{printed}");
        assert!(printed.contains(
            "  Accepted so far: about $20/mo, 20% of this host's spend; overlapping changes may save less.\n"
        ));
        for (name, want) in [
            ("A", Choice::Accepted),
            ("B", Choice::Declined),
            ("C", Choice::Accepted),
            ("D", Choice::Declined),
            ("E", Choice::Declined),
        ] {
            assert_eq!(choice(&plan, name), &want, "{name}");
        }
        assert_eq!(
            by_hand(&plan, "F"),
            "by hand, since the X environment variable sets it: set X=1 where it is exported"
        );
        assert_eq!(
            plan.total,
            "Accepted: about $20/mo, 20% of this host's spend; overlapping changes may save less."
        );
        // The confirm shows each file's diff, names each file, and asks again until it gets
        // an answer.
        let mut printed = vec![];
        assert!(confirm(&plan, &style(&w), &mut "sure\ny\n".as_bytes(), &mut printed).unwrap());
        let printed = String::from_utf8(printed).unwrap();
        let shown = format!("~{0}.claude{0}settings.json", std::path::MAIN_SEPARATOR);
        assert!(printed.starts_with(&format!(
            "\n  {shown}\n  @@ -1,3 +1,5 @@\n    {{\n  -   \"keep\": 1\n  +   \"keep\": 1,\n  +   \"a\": true,\n  +   \"c\": true\n    }}\n\n  Backs up {shown} to {shown}.token-max.bak first.\n\n  Write"
        )), "{printed}");
        assert_eq!(
            printed
                .matches(&format!(
                    "\n  Write the 2 accepted changes to {shown}? [y]es, [n]o: "
                ))
                .count(),
            2
        );
        let written = write(&plan).unwrap();
        assert_eq!(
            std::fs::read_to_string(&settings).unwrap(),
            "{\n  \"keep\": 1,\n  \"a\": true,\n  \"c\": true\n}\n"
        );
        assert!(!config.exists());
        assert_eq!(
            finish(&plan, &written, &style(&w)),
            format!(
                "\n  Wrote 2 edits to {shown}. Backed up the old file to {shown}.token-max.bak.\n"
            )
        );
        assert_eq!(
            std::fs::read_to_string(settings.with_extension("json.token-max.bak")).unwrap(),
            "{\n  \"keep\": 1\n}\n"
        );
        // End of input is a quit in the walk and a no at the confirm.
        let z = || {
            vec![change(
                "A",
                &settings,
                Harness::Claude,
                vec![edit("z", 1, false)],
            )]
        };
        let (plan, _) = walk(z(), &w, "");
        assert_eq!(choice(&plan, "A"), &Choice::Declined);
        assert!(!confirm(&plan, &style(&w), &mut "".as_bytes(), &mut vec![]).unwrap());
        assert_eq!(
            finish(&plan, &[], &style(&w)),
            "\n  Nothing was accepted, so nothing was written.\n"
        );
        let (plan, _) = walk(z(), &w, "y\n");
        let mut printed = vec![];
        assert!(!confirm(&plan, &style(&w), &mut "".as_bytes(), &mut printed).unwrap());
        assert!(
            String::from_utf8(printed)
                .unwrap()
                .ends_with("[y]es, [n]o: \n")
        );
        assert_eq!(finish(&plan, &[], &style(&w)), "\n  Nothing was written.\n");
        assert!(
            !std::fs::read_to_string(&settings)
                .unwrap()
                .contains("\"z\"")
        );
        assert_eq!(
            finish(&walk(vec![], &w, "").0, &[], &style(&w)),
            "\n  Nothing to change on this host.\n"
        );
    }

    #[test]
    fn the_walk_groups_small_changes_by_kind_and_reason_and_skips_groups_under_a_dollar() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let fix = |name: &str, saving: Option<f64>| Fix {
            saving,
            share: saving.map(|usd| (usd / 100.0).into()),
            ..change(name, &settings, Harness::Claude, vec![edit(name, 1, false)])
        };
        let member = |name: &str, saving, reason, label: &str| Fix {
            section: Section {
                kind: Kind::Feature(ContextKind::Skill, reason),
                label: label.into(),
                member: name.to_lowercase(),
                location: None,
            },
            ..fix(name, saving)
        };
        let unused = "Never-used skills";
        // In the report's order: measured savings, largest first, then unmeasured.
        let fixes = || {
            vec![
                fix("A", Some(50.0)),
                member("B", Some(6.0), Reason::Unused, unused),
                member("S", Some(3.0), Reason::Unused, unused),
                member("M", Some(2.0), Reason::Costly, "Skills over $1 per use"),
                member("T", Some(1.5), Reason::Unused, unused),
                member(
                    "P",
                    Some(0.4),
                    Reason::Unrecorded,
                    "Skills with no recorded use",
                ),
                fix("C", Some(0.3)),
                Fix {
                    suggested: true,
                    ..fix("U", None)
                },
                member("K", None, Reason::Unused, unused),
                member("L", None, Reason::Unused, unused),
            ]
        };
        // Split the measured group, declining B, and the unmeasured one, accepting K.
        let (plan, printed) = walk(fixes(), &w, "y\ns\nn\ny\ny\ny\nn\ns\ny\nn\n");
        let heads: Vec<&str> = printed
            .lines()
            .filter_map(|l| l.strip_prefix("  ").filter(|l| l.starts_with('[')))
            .collect();
        // A change of $5/mo or more joins its group too, the groups rank by their sum, and
        // the unmeasured come last, grouped apart from the measured.
        assert_eq!(
            heads,
            [
                "[1/5] A  saves $50/mo  50%",
                "[2/5] Never-used skills  saves $11/mo  11%",
                "[2/5, 1/3] B  saves $6/mo  6%",
                "[2/5, 2/3] S  saves $3/mo  3%",
                "[2/5, 3/3] T  saves $1.50/mo  2%",
                "[3/5] M  saves $2/mo  2%",
                "[4/5] U  saving not measured",
                "[5/5] Never-used skills  savings not measured",
                "[5/5, 1/2] K  saving not measured",
                "[5/5, 2/2] L  saving not measured",
            ]
        );
        assert!(printed.contains("\n  5 questions about 8 changes, biggest saving first.\n"));
        assert!(printed.contains(
            "\n  [2/5] Never-used skills  saves $11/mo  11%\n        3 -> off  Recommended\n        What   Skills are packaged instructions the model can load when a task calls for one; each is listed by name and description in every request.\n        Which  b, s, t.\n  Accept all 3? [y]es, [n]o, [s]plit, [q]uit: "
        ), "{printed}");
        assert!(printed.contains(
            "\n  [5/5] Never-used skills  savings not measured\n        2 -> off  Recommended\n        What   Skills are packaged instructions the model can load when a task calls for one; each is listed by name and description in every request.\n        Which  k, l.\n"
        ), "{printed}");
        assert!(printed.ends_with(
            "\n  2 more changes in sections saving under $1/mo were not asked; they're in the list below.\n"
        ), "{printed}");
        for (name, want) in [
            ("A", Some(Choice::Accepted)),
            ("B", Some(Choice::Declined)),
            ("S", Some(Choice::Accepted)),
            ("T", Some(Choice::Accepted)),
            ("M", Some(Choice::Accepted)),
            ("U", Some(Choice::Declined)),
            ("K", Some(Choice::Accepted)),
            ("L", Some(Choice::Declined)),
            // Never asked, so not accepted.
            ("P", Some(Choice::Declined)),
            ("C", Some(Choice::Declined)),
        ] {
            let origin = Origin::Check(usize::from(name.as_bytes()[0]));
            let got = plan
                .choices
                .iter()
                .find(|(o, _)| *o == origin)
                .map(|c| &c.1);
            assert_eq!(got, want.as_ref(), "{name}");
        }
        assert_eq!(
            plan.total,
            "Accepted: about $57/mo, 57% of this host's spend, plus 1 change whose saving was not measured; overlapping changes may save less."
        );
        // A quit at a group leaves it and the rest unaccepted.
        let (plan, printed) = walk(fixes(), &w, "n\nq\n");
        assert!(!printed.contains("[3/5]"));
        for name in ["S", "T", "M", "K"] {
            assert_eq!(choice(&plan, name), &Choice::Declined, "{name}");
        }
        // With nothing worth asking, the walk only says what it left out.
        let (plan, printed) = walk(vec![fix("C", Some(0.3))], &w, "");
        assert_eq!(
            printed,
            "\n  1 change in sections saving under $1/mo was not asked; it's in the list below.\n"
        );
        assert_eq!(choice(&plan, "C"), &Choice::Declined);
        assert_eq!(
            finish(&plan, &[], &style(&w)),
            "\n  Nothing was accepted, so nothing was written.\n"
        );
    }

    #[test]
    fn a_members_location_reads_from_its_own_hosts_home() {
        let w = Workspace::new();
        let skill = |at: &str, usd: f64| Fix {
            saving: Some(usd),
            section: Section {
                kind: Kind::Feature(ContextKind::Skill, Reason::Unused),
                label: "Never-used skills".into(),
                member: "dataviz".into(),
                location: Some(at.into()),
            },
            ..change(
                "dataviz",
                &w.claude.join("settings.json"),
                Harness::Claude,
                vec![],
            )
        };
        let home = |home: &str, host: Option<&str>| Style {
            home: Some(home.into()),
            host: host.map(Into::into),
            ..style(&w)
        };
        let (here, there) = (home("/srv/shared", None), home("/home/dev", Some("devbox")));
        let (local, a, b) = (
            skill("/srv/shared/x/SKILL.md", 0.9),
            skill("/srv/shared/a/SKILL.md", 0.5),
            skill("/home/dev/b/SKILL.md", 0.4),
        );
        // The first member is on this host, whose home is not devbox's.
        assert_eq!(
            which(&[
                (&local, None, &here),
                (&a, Some("devbox"), &there),
                (&b, Some("devbox"), &there),
            ]),
            // slash ok: home_path keeps the location's own separators after `~`.
            "dataviz on this host, dataviz (/srv/shared/a/SKILL.md) on devbox, dataviz (~/b/SKILL.md) on devbox."
        );
    }

    #[test]
    fn a_section_spanning_hosts_is_asked_once_and_split_names_each_hosts_members() {
        // Each host alone saves under $1 in the section, so only together is it asked.
        let here = Workspace::new();
        let there = Workspace::new();
        let skill = |w: &Workspace, name: &str, usd: f64| Fix {
            saving: Some(usd),
            share: Some((usd / 100.0).into()),
            section: Section {
                kind: Kind::Feature(ContextKind::Skill, Reason::Unused),
                label: "Never-used skills".into(),
                member: name.into(),
                location: None,
            },
            ..change(
                name,
                &w.claude.join("settings.json"),
                Harness::Claude,
                vec![edit(&format!("skillOverrides.{name}"), "off", false)],
            )
        };
        let owners = [
            Owner::new(
                vec![skill(&here, "dataviz", 0.6), skill(&here, "run", 0.2)],
                vec![],
                style(&here).home,
                100.0.into(),
            ),
            Owner::new(
                vec![skill(&there, "dataviz", 0.5)],
                vec![],
                style(&there).home,
                100.0.into(),
            ),
        ];
        let styles = [
            style(&here),
            Style {
                host: Some("devbox".into()),
                ..style(&there)
            },
        ];
        let hosts = [
            Walking {
                label: Some("this host"),
                offers: owners[0].offers(),
                style: &styles[0],
            },
            Walking {
                label: Some("devbox"),
                offers: owners[1].offers(),
                style: &styles[1],
            },
        ];
        let mut printed = vec![];
        let selections = super::ask(
            &hosts,
            &styles[0],
            &mut "s\ny\ny\nn\n".as_bytes(),
            &mut printed,
        )
        .unwrap();
        let printed = String::from_utf8(printed).unwrap();
        let heads: Vec<&str> = printed
            .lines()
            .filter_map(|l| l.strip_prefix("  ").filter(|l| l.starts_with('[')))
            .collect();
        // Percents are of both hosts' spend together, $200 every 30 days.
        assert_eq!(
            heads,
            [
                "[1/1] Never-used skills  saves $1.30/mo  1%",
                "[1/1, 1/3] dataviz  saves $0.60/mo  <1%",
                "[1/1, 2/3] dataviz  saves $0.50/mo  <1%",
                "[1/1, 3/3] run  saves $0.20/mo  <1%",
            ],
            "{printed}"
        );
        assert!(
            printed.contains("\n        Hosts  this host, devbox\n"),
            "{printed}"
        );
        assert!(
            printed.contains("\n        Which  dataviz on this host, dataviz on devbox, run.\n"),
            "{printed}"
        );
        // Split, each member names its own host.
        assert!(
            printed.contains(
                "[1/1, 2/3] dataviz  saves $0.50/mo  <1%\n             on -> off  Recommended\n             Host  devbox\n"
            ),
            "{printed}"
        );
        // Each host gets the answers to its own members.
        let accepted = |host: usize| {
            owners[host]
                .plan(selections[host].events())
                .unwrap()
                .accepted()
                .len()
        };
        assert_eq!((accepted(0), accepted(1)), (1, 1));
        assert_eq!(
            super::accepted(
                &[
                    (&selections[0], owners[0].offers()),
                    (&selections[1], owners[1].offers())
                ],
                "Accepted"
            ),
            "Accepted: about $1.10/mo, 1% of these hosts' spend; overlapping changes may save less."
        );
    }

    #[test]
    fn a_cache_ttl_section_spanning_hosts_names_each_changes_host() {
        let (here, there) = (Workspace::new(), Workspace::new());
        // Each host has one profile, which its fixes leave untagged.
        let ttl = |w: &Workspace, value: &str| Fix {
            value: value.into(),
            section: Section {
                kind: Kind::CacheTtl,
                label: "Prompt cache TTL".into(),
                member: "main".into(),
                location: None,
            },
            ..change(
                "M",
                &w.claude.join("settings.json"),
                Harness::Claude,
                vec![edit("promptCacheTtl", "1h", false)],
            )
        };
        let owners = [(&here, "5m (default) -> 1h"), (&there, "unset -> 1h")]
            .map(|(w, value)| Owner::new(vec![ttl(w, value)], vec![], style(w).home, 100.0.into()));
        let styles = [
            style(&here),
            Style {
                host: Some("devbox".into()),
                ..style(&there)
            },
        ];
        let labels = [None, Some("devbox")];
        let hosts: Vec<Walking> = (0..2)
            .map(|i| Walking {
                label: labels[i],
                offers: owners[i].offers(),
                style: &styles[i],
            })
            .collect();
        let mut printed = vec![];
        super::ask(&hosts, &styles[0], &mut "n\n".as_bytes(), &mut printed).unwrap();
        let printed = String::from_utf8(printed).unwrap();
        assert!(
            printed.contains(
                "\n        main (this host) 5m (default) -> 1h, main (devbox) unset -> 1h  Recommended\n"
            ),
            "{printed}"
        );
    }

    #[test]
    fn a_group_names_the_location_of_members_that_share_a_name() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let home = w.home.to_string_lossy().into_owned();
        let copy = |line: &str, member: &str, at: Option<&str>| Fix {
            saving: Some(2.0),
            section: Section {
                kind: Kind::Feature(ContextKind::Skill, Reason::Duplicate),
                label: "Duplicate copies of skills".into(),
                member: member.into(),
                location: at.map(|at| format!("{home}/{at}/SKILL.md")),
            },
            ..change(line, &settings, Harness::Claude, vec![edit(line, 1, false)])
        };
        let (_, printed) = walk(
            vec![
                copy("A", "review", Some("a")),
                copy("B", "review", Some("b")),
                copy("C", "lint", Some("c")),
            ],
            &w,
            "n\n",
        );
        assert!(
            // slash ok: the locations are formatted with / and abbreviated as given
            printed.contains("  Which  review (~/a/SKILL.md), review (~/b/SKILL.md), lint.\n"),
            "{printed}"
        );
        // Two profiles' copies of one skill at one path name their profiles instead.
        let profiled = |line: &str, profile: &str| Fix {
            profile: profile.into(),
            ..copy(line, "review", Some("a"))
        };
        let (_, printed) = walk(
            vec![profiled("A", "work"), profiled("B", "home")],
            &w,
            "n\n",
        );
        assert!(
            printed.contains("  Which  review (work), review (home).\n"),
            "{printed}"
        );
        // Two profiles each holding the same two copies name both the path and the profile.
        let at = |line: &str, profile: &str, dir: &str| Fix {
            profile: profile.into(),
            ..copy(line, "review", Some(dir))
        };
        let (_, printed) = walk(
            vec![
                at("A", "work", "a"),
                at("B", "work", "b"),
                at("C", "home", "a"),
                at("D", "home", "b"),
            ],
            &w,
            "n\n",
        );
        // slash ok: the locations are formatted with / and abbreviated as given
        let a = "~/a/SKILL.md";
        // slash ok: as above
        let b = "~/b/SKILL.md";
        let expected = format!(
            "  Which  review ({a}, work), review ({b}, work), review ({a}, home), \
             review ({b}, home).\n"
        );
        assert!(printed.contains(&expected), "{printed}");
    }

    #[test]
    fn a_section_card_names_its_largest_members_and_each_cache_ttl_its_own_change() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let skill = |line: &str, saving: f64| Fix {
            saving: Some(saving),
            section: Section {
                kind: Kind::Feature(ContextKind::Skill, Reason::Unused),
                label: "Never-used skills".into(),
                member: line.to_lowercase(),
                location: None,
            },
            ..change(line, &settings, Harness::Claude, vec![edit(line, 1, false)])
        };
        let skills = ["A", "B", "C", "D", "E"]
            .iter()
            .zip([1.0, 5.0, 4.0, 3.0, 2.0])
            .map(|(line, saving)| skill(line, saving))
            .collect();
        let (_, printed) = walk(
            skills, &w, "n
",
        );
        assert!(
            printed.contains("        5 -> off  Recommended\n"),
            "{printed}"
        );
        assert!(
            printed.contains("  Which  b, c, d and 2 more.\n"),
            "{printed}"
        );
        // The main agent's TTL moves up and the subagents' down; the unset main TTL's saving
        // depends on the default, so it is counted apart. Split, each member names its profile.
        let ttl = |line: &str, member: &str, value: &str, verb, suggested| Fix {
            value: value.into(),
            verb,
            suggested,
            profile: "~/.claude/settings.json".into(),
            section: Section {
                kind: Kind::CacheTtl,
                label: "Prompt cache TTL".into(),
                member: member.into(),
                location: None,
            },
            ..change(line, &settings, Harness::Claude, vec![edit(line, 1, false)])
        };
        let (plan, printed) = walk(
            vec![
                ttl("M", "main", "unset -> 1h", UP_TO, false),
                ttl("S", "subagent", "1h -> 5m", "saves", true),
            ],
            &w,
            "s\ny\nn\n",
        );
        assert!(
            printed.contains(
                "  [1/1] Prompt cache TTL  saves $10/mo + up to $10/mo  20%\n        main unset -> 1h, subagent 1h -> 5m  Recommended\n"
            ),
            "{printed}"
        );
        assert!(
            // slash ok: the profile is the report's tag, passed through as given
            printed.contains("  Profile  ~/.claude/settings.json\n"),
            "{printed}"
        );
        assert_eq!(choice(&plan, "M"), &Choice::Accepted);
        assert_eq!(choice(&plan, "S"), &Choice::Declined);
    }

    #[test]
    fn a_cache_ttl_changed_in_several_profiles_names_each_profile() {
        let ttl = |member: &str| Section {
            kind: Kind::CacheTtl,
            label: "Prompt cache TTL".into(),
            member: member.into(),
            location: None,
        };
        let (main, sub) = (ttl("main"), ttl("subagent"));
        assert_eq!(
            section_value(
                [
                    (&main, "a", "5m -> 1h"),
                    (&main, "b", "5m -> 1h"),
                    (&main, "c", "1h -> 5m"),
                    (&sub, "a", "1h -> 5m"),
                ],
                "->"
            ),
            "main (a) 5m -> 1h, main (b) 5m -> 1h, main (c) 1h -> 5m, subagent (a) 1h -> 5m"
        );
    }

    #[test]
    fn a_change_is_taken_up_when_its_section_saves_enough_to_ask() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let elsewhere = w.home.join("other").join("settings.json");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        let memory = |line: &str, settings: &Path| Fix {
            saving: Some(0.6),
            section: Section {
                kind: Kind::Setting,
                label: "Auto memory".into(),
                member: "Auto memory".into(),
                location: None,
            },
            ..change(line, settings, Harness::Claude, vec![edit(line, 1, false)])
        };
        // Whether the walk takes up a change: it names a step by hand whatever it saves, and
        // asks about an edit only when its section saves enough to ask.
        let takes_up =
            |fix: &Fix, fixes: &[Fix]| section_total(fix, fixes).is_none_or(|t| t.asked());
        let (a, b) = (memory("A", &settings), memory("B", &elsewhere));
        assert!(!takes_up(&a, std::slice::from_ref(&a)));
        assert!(takes_up(&a, &[a.clone(), b.clone()]));
        // Another member whose file refuses its edit becomes a step by hand, so it adds
        // nothing to the section's question.
        let refused = memory("R", Path::new("/nonexistent/token-max/settings.json"));
        assert!(!takes_up(&a, &[a.clone(), refused.clone()]));
        // The refused edit itself is a step by hand the walk names, whatever it saves.
        assert!(takes_up(&refused, &[a.clone(), refused.clone()]));
        // One only worth considering, such as memory used at a high cost, is its own section.
        let considered = Fix {
            suggested: true,
            ..b
        };
        assert!(!a.joins(&considered));
        assert!(!takes_up(&a, &[a.clone(), considered]));
    }

    #[test]
    fn a_report_line_whose_edit_another_makes_is_offered_once_with_both_lines() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let same = || vec![edit("a", 1, false)];
        let fixes = fixes_from(vec![
            change("A", &settings, Harness::Claude, same()),
            change("B", &settings, Harness::Claude, same()),
        ]);
        assert_eq!(fixes.len(), 1);
        let (plan, _) = walk(fixes, &w, "y\n");
        assert_eq!(choice(&plan, "A"), &Choice::Accepted);
        assert_eq!(choice(&plan, "B"), &Choice::Accepted);
        assert_eq!(
            plan.total,
            "Accepted: about $10/mo, 10% of this host's spend."
        );
    }

    #[test]
    fn savings_across_hosts_add_with_independent_margins_and_a_share_of_all_their_spend() {
        let file = Path::new("/synthetic/settings.json");
        let fix = |usd: Option<f64>, margin| Fix {
            saving: usd,
            margin,
            ..change("A", file, Harness::Claude, vec![])
        };
        // Each host's own changes add their margins, since they may share requests.
        let host = |fixes: &[Fix], monthly: f64| {
            let mut total = Total::of(fixes);
            total.set_share(monthly.into());
            total
        };
        let mut total = host(
            &[
                fix(Some(30.0), Some(Margin::Usd(3.0))),
                fix(Some(10.0), Some(Margin::Usd(1.0))),
            ],
            400.0,
        );
        total.merge(&host(
            &[fix(Some(60.0), Some(Margin::Usd(3.0))), fix(None, None)],
            600.0,
        ));
        total.set_share(1000.0.into());
        // 4 and 3 combine in quadrature; the share is of both hosts' spend together.
        assert_eq!(
            total.text("Changes offered", "these hosts'"),
            "Changes offered: ~$100/mo ± $5, 10% of these hosts' spend, plus 1 change whose saving was not measured; overlapping changes may save less."
        );
        assert_eq!(total.changes(), 4);
    }

    #[test]
    fn the_total_keeps_savings_that_depend_on_a_default_or_were_priced_in_part_qualified() {
        let file = Path::new("/synthetic/settings.json");
        let fix = |verb: &'static str, usd: f64| Fix {
            verb,
            saving: Some(usd),
            share: Some((usd / 100.0).into()),
            ..change("A", file, Harness::Claude, vec![])
        };
        let total = |fixes: &[Fix]| {
            let mut total = Total::default();
            for fix in fixes {
                total.add(fix);
            }
            total.text("Accepted", THIS_HOST)
        };
        // An unset TTL's gap may save nothing, so it is never summed as a sure saving.
        assert_eq!(
            total(&[fix(UP_TO, 30.0)]),
            "Accepted: up to $30/mo, 30% of this host's spend, from 1 change whose saving depends on the default it replaces."
        );
        assert_eq!(
            total(&[fix("saves", 10.0), fix(AT_LEAST, 5.0), fix(UP_TO, 30.0)]),
            "Accepted: about $15/mo, 15% of this host's spend, more where 1 change was priced only in part, plus up to $30/mo, 30% of this host's spend, from 1 change whose saving depends on the default it replaces; overlapping changes may save less."
        );
        let unmeasured = Fix {
            saving: None,
            ..fix("saves", 0.0)
        };
        assert_eq!(
            total(&[unmeasured.clone(), unmeasured]),
            "Accepted: 2 changes whose savings were not measured."
        );
        assert_eq!(total(&[]), "");
        // Extrapolated savings carry a ~, their margins added since they may share requests,
        // and one with no spread to measure leaves the total's margin unknown.
        let extrapolated = |usd, margin| Fix {
            margin: Some(margin),
            ..fix("saves", usd)
        };
        assert_eq!(
            total(&[
                fix("saves", 10.0),
                extrapolated(20.0, Margin::Usd(2.0)),
                extrapolated(5.0, Margin::Usd(1.0))
            ]),
            "Accepted: ~$35/mo ± $3, 35% of this host's spend; overlapping changes may save less."
        );
        assert_eq!(
            total(&[
                extrapolated(20.0, Margin::Usd(2.0)),
                extrapolated(5.0, Margin::Unmeasured)
            ]),
            "Accepted: ~$25/mo, margin unknown, 25% of this host's spend; overlapping changes may save less."
        );
        // A section's heading sums its members the same way, the "up to" part apart.
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let small = |name: &str, verb, usd| Fix {
            verb,
            saving: Some(usd),
            share: Some((usd / 100.0).into()),
            section: Section {
                kind: Kind::Feature(ContextKind::Tool, Reason::Unused),
                label: "Never-used tools".into(),
                member: name.into(),
                location: None,
            },
            ..change(name, &settings, Harness::Claude, vec![edit(name, 1, false)])
        };
        let (_, printed) = walk(
            vec![small("A", "saves", 1.0), small("B", UP_TO, 3.0)],
            &w,
            "y\n",
        );
        assert!(
            printed.contains("  [1/1] Never-used tools  saves $1/mo + up to $3/mo  4%\n"),
            "{printed}"
        );
        assert!(printed.contains(
            "  Accepted so far: about $1/mo, 1% of this host's spend, plus up to $3/mo, 3% of this host's spend, from 1 change whose saving depends on the default it replaces; overlapping changes may save less.\n"
        ), "{printed}");
    }

    #[test]
    fn a_card_puts_its_saving_at_the_right_and_hangs_its_paragraphs() {
        let style = |width, color| Style {
            color,
            unicode: true,
            width,
            home: None,
            host: None,
        };
        let card = Card {
            counter: "[1/4]".into(),
            name: "WebSearch tool",
            saving: Some(("saves $206/mo".into(), "39%".into())),
            no_saving: "saving not measured",
            value: "on → off".into(),
            standing: Standing::Recommended,
            rows: vec![
                (
                    "What",
                    "Lets Claude search the web and read the results.".into(),
                ),
                ("Why", "Never used; it cost $99 over the window.".into()),
            ],
        };
        assert_eq!(
            style(Some(50), false).card(&card),
            "  [1/4] WebSearch tool          saves $206/mo  39%\n        on → off  Recommended\n        What  Lets Claude search the web and read\n              the results.\n        Why   Never used; it cost $99 over the\n              window.\n"
        );
        // A wide terminal still aligns the saving at the card's width.
        let wide = style(Some(200), false).card(&card);
        let head = wide.lines().next().unwrap();
        assert_eq!(crate::terminal::cells(head), CARD_CELLS);
        // Color carries the verdict and the saving; the words stay the same.
        let colored = style(Some(50), true).card(&card);
        assert!(colored.contains("\x1b[31mRecommended\x1b[0m"), "{colored}");
        assert!(
            colored.contains("\x1b[32msaves $206/mo\x1b[0m"),
            "{colored}"
        );
        // Without room for the saving at the right, it follows the name.
        let narrow = style(Some(30), false).card(&card);
        assert!(
            narrow.starts_with("  [1/4] WebSearch tool  saves\n"),
            "{narrow}"
        );
    }

    #[test]
    fn the_walk_leaves_out_the_sentence_naming_the_setting_its_edit_shows() {
        assert_eq!(
            why(
                "Replayed at 5m and 1h; 1h costs less. Set in ~/.claude/settings.json:promptCacheTtl."
            ),
            "Replayed at 5m and 1h; 1h costs less."
        );
        assert_eq!(
            why(
                "Never used; it cost $3 over the window. Turn off: \"permissions\": {\"deny\": [\"X\"]}."
            ),
            "Never used; it cost $3 over the window."
        );
        // A setting named mid-evidence stays.
        let kept = "Set it lower. Commands past the cap keep running.";
        assert_eq!(why(kept), kept);
    }

    #[test]
    fn a_file_that_changed_or_cannot_take_the_edit_is_not_written() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        std::fs::write(&settings, r#"{"permissions": "all"}"#).unwrap();
        let deny = change(
            "Agent tool",
            &settings,
            Harness::Claude,
            vec![edit("permissions.deny", "Agent", true)],
        );
        let (plan, printed) = walk(vec![deny.clone()], &w, "");
        assert!(!printed.contains("Apply?"));
        let shown = home_in(&settings.display().to_string(), style(&w).home.as_deref());
        assert_eq!(
            by_hand(&plan, "A"),
            format!(
                "by hand, since permissions is not an object in {shown}: in {shown}, set \"permissions\": {{\"deny\": [\"Agent\"]}} (added to the list)"
            )
        );
        assert_eq!(
            finish(&plan, &[], &style(&w)),
            "\n  token-max cannot make these changes; take the steps by hand it names.\n"
        );
        std::fs::write(&settings, "{}").unwrap();
        let (plan, _) = walk(vec![deny], &w, "y\n");
        std::fs::write(&settings, r#"{"theirs": 1}"#).unwrap();
        let error = write(&plan).unwrap_err().error.message;
        assert!(
            error.contains("changed while token-max was running"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(&settings).unwrap(),
            r#"{"theirs": 1}"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_written_through_unless_their_target_is_read_only() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let w = Workspace::new();
        let dotfiles = w.home.join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        let target = dotfiles.join("settings.json");
        std::fs::write(&target, "{}\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        let settings = w.claude.join("settings.json");
        symlink(&target, &settings).unwrap();
        let fix = change("A", &settings, Harness::Claude, vec![edit("a", 1, false)]);
        let (plan, _) = walk(vec![fix.clone()], &w, "y\n");
        let written = write(&plan).unwrap();
        assert!(
            std::fs::symlink_metadata(&settings)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "{\n  \"a\": 1\n}\n"
        );
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert!(finish(&plan, &written, &style(&w)).starts_with(
            "\n  Wrote 1 edit to ~/.claude/settings.json, through its symlink to ~/dotfiles/settings.json. Backed up the old file to ~/dotfiles/settings.json.token-max.bak.\n"
        ));
        // The backup sits beside the target, readable by its owner alone, and not beside the link.
        let bak = dotfiles.join("settings.json.token-max.bak");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "{}\n");
        assert_eq!(
            std::fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!w.claude.join("settings.json.token-max.bak").exists());
        // Root can write anything, so only another user sees a read-only target.
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
            let (plan, printed) = walk(vec![fix], &w, "");
            assert!(!printed.contains("Apply?"));
            let shown = home_in(&target.display().to_string(), style(&w).home.as_deref());
            assert_eq!(
                by_hand(&plan, "A"),
                format!("by hand, since {shown} is read-only: in {shown}, set \"a\": 1")
            );
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        // Two profiles that link one dotfile write it once, with both accepted edits.
        let work = w.home.join(".claude-work");
        std::fs::create_dir_all(&work).unwrap();
        let other = work.join("settings.json");
        symlink(&target, &other).unwrap();
        let (plan, _) = walk(
            vec![
                change("A", &settings, Harness::Claude, vec![edit("b", 2, false)]),
                change("B", &other, Harness::Claude, vec![edit("c", 3, false)]),
            ],
            &w,
            "y\ny\n",
        );
        assert_eq!(plan.files.len(), 1);
        write(&plan).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}\n"
        );
        // So do two lines that set one setting through either name: the second is by hand.
        let fixes = super::fixes_from(vec![
            change("A", &settings, Harness::Claude, vec![edit("b", 4, false)]),
            change("B", &other, Harness::Claude, vec![edit("b", 5, false)]),
        ]);
        assert!(matches!(fixes[1].how, How::Manual { .. }), "{fixes:?}");
        // A new file is readable only by its owner.
        let fresh = w.home.join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        let created = fresh.join("settings.json");
        let (plan, _) = walk(
            vec![change(
                "A",
                &created,
                Harness::Claude,
                vec![edit("a", 1, false)],
            )],
            &w,
            "y\n",
        );
        write(&plan).unwrap();
        let mode = std::fs::metadata(&created).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let dangling = w.claude.join("dangling.json");
        symlink(w.home.join("missing.json"), &dangling).unwrap();
        let (plan, _) = walk(
            vec![change(
                "A",
                &dangling,
                Harness::Claude,
                vec![edit("a", 1, false)],
            )],
            &w,
            "",
        );
        let step = by_hand(&plan, "A");
        assert!(step.contains("is a symlink to a missing file: "), "{step}");
    }

    /// A never-used MCP server's change saving `usd`, turned off in `settings`, whose
    /// configuration is `removal`.
    fn server(name: &str, usd: f64, settings: &Path, removal: Vec<Definition>) -> Fix {
        Fix {
            saving: Some(usd),
            share: Some((usd / 100.0).into()),
            section: Section {
                kind: Kind::Feature(ContextKind::McpServer, Reason::Unused),
                label: "Never-used MCP servers".into(),
                member: name.to_lowercase(),
                location: None,
            },
            removal,
            ..change(
                name,
                settings,
                Harness::Claude,
                vec![edit("permissions.deny", format!("mcp__{name}"), true)],
            )
        }
    }

    fn entry(file: &Path, harness: Harness, path: &[&str]) -> Entry {
        Entry {
            server: path.last().unwrap().to_string(),
            file: file.to_string_lossy().into_owned(),
            harness,
            path: path.iter().map(|p| p.to_string()).collect(),
        }
    }

    #[test]
    fn a_yes_to_never_used_mcp_servers_offers_to_remove_their_configuration() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let state = w.home.join(".claude.json");
        let config = w.codex.join("config.toml");
        std::fs::write(
            &state,
            "{\n  \"numStartups\": 3,\n  \"mcpServers\": {\n    \"A\": {},\n    \"B\": {},\n    \"keep\": {\n      \"env\": {\n        \"K\": \"s3cret\"\n      }\n    }\n  },\n  \"projects\": {\n    \"/p\": {\n      \"mcpServers\": {\n        \"B\": {\n          \"headers\": {\n            \"Authorization\": \"Bearer s3cret\"\n          }\n        }\n      }\n    }\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            &config,
            "model = \"m\" # mine\n\n[mcp_servers.off]\nenabled = false\n[mcp_servers.off.env]\nX = \"1\"\n\n[mcp_servers.on]\ncommand = \"x\"\n",
        )
        .unwrap();
        let a = entry(&state, Harness::Claude, &["mcpServers", "A"]);
        let b = entry(&state, Harness::Claude, &["mcpServers", "B"]);
        let b_local = entry(
            &state,
            Harness::Claude,
            &["projects", "/p", "mcpServers", "B"],
        );
        let plugin = Definition::Manual {
            step: "uninstall or disable the plugin that provides it".into(),
            reason: "a plugin adds it".into(),
        };
        let fixes = || {
            vec![
                // Offered for another reason, so asked alone, and its removal too.
                Fix {
                    section: Section {
                        kind: Kind::Feature(ContextKind::McpServer, Reason::Costly),
                        label: "MCP servers over $1 per use".into(),
                        member: "a".into(),
                        location: None,
                    },
                    ..server("A", 6.0, &settings, vec![Definition::Entry(a.clone())])
                },
                server(
                    "B",
                    2.0,
                    &settings,
                    vec![
                        Definition::Entry(b.clone()),
                        Definition::Entry(b_local.clone()),
                    ],
                ),
                server(
                    "C",
                    1.0,
                    &settings,
                    vec![
                        plugin.clone(),
                        Definition::Deny(crate::mcp::Deny {
                            name: "claude.ai Gmail".into(),
                            since: (1, 330),
                            step: "disconnect it at claude.ai".into(),
                            reason: "it is a claude.ai connector".into(),
                        }),
                    ],
                ),
            ]
        };
        let off = entry(&config, Harness::Codex, &["mcp_servers", "off"]);
        // A server a question above offers is not offered again as off already.
        let turned_off = vec![Definition::Entry(off.clone()), Definition::Entry(b.clone())];
        let mut printed = vec![];
        let plan = ask(
            fixes(),
            turned_off.clone(),
            &style(&w),
            &mut "y\nn\ny\ny\ny\n".as_bytes(),
            &mut printed,
        )
        .unwrap();
        let printed = String::from_utf8(printed).unwrap();
        assert!(
            printed.starts_with("\n  3 questions about 4 changes,"),
            "{printed}"
        );
        let sep = std::path::MAIN_SEPARATOR;
        assert!(printed.contains(&format!(
            "  It stays configured; token-max can also:\n    remove mcpServers.A in ~{sep}.claude.json\n  Remove it too? [y]es, [n]o, [q]uit: "
        )), "{printed}");
        // A group's removal is one question, with the servers it can only block, naming what
        // only a person can remove.
        assert!(printed.contains(&format!(
            "  They stay configured; token-max can also:\n    remove mcpServers.B in ~{sep}.claude.json\n    remove mcpServers.B of project /p in ~{sep}.claude.json\n    add {{\"serverName\":\"claude.ai Gmail\"}} to deniedMcpServers in ~{sep}.claude{sep}settings.json\n  Claude Code then connects no server by that name, wherever it is configured.\n  To remove c by hand, since a plugin adds it: uninstall or disable the plugin that provides it.\n  Do all 3 too? [y]es, [n]o, [q]uit: "
        )), "{printed}");
        assert!(printed.contains(&format!(
            "\n  [3/3] MCP server off  saves nothing\n        off -> removed  Worth considering\n        Why    Its tools are off already, so no session uses this configuration.\n        Where  [mcp_servers.off] in ~{sep}.codex{sep}config.toml\n  Remove it? [y]es, [n]o, [q]uit: "
        )), "{printed}");
        for name in ["A", "B", "C"] {
            assert_eq!(choice(&plan, name), &Choice::Accepted, "{name}");
        }
        let mut shown = vec![];
        assert!(confirm(&plan, &style(&w), &mut "y\n".as_bytes(), &mut shown).unwrap());
        let shown = String::from_utf8(shown).unwrap();
        // Removals show as the lines they delete, with a line of context.
        assert!(shown.contains(&format!(
            "\n  ~{sep}.claude.json\n  @@ -4,3 +4,2 @@\n        \"A\": {{}},\n  -     \"B\": {{}},\n        \"keep\": {{\n"
        )), "{shown}");
        assert!(shown.contains(
            "\n  - [mcp_servers.off]\n  - enabled = false\n  - [mcp_servers.off.env]\n  - X = \"****\"\n  -\n    [mcp_servers.on]\n"
        ), "{shown}");
        assert!(
            shown.contains("\n  -             \"Authorization\": \"****\"\n"),
            "{shown}"
        );
        // A removal names each variable and header but never prints a value.
        assert!(
            !shown.contains("s3cret") && !shown.contains("\"1\""),
            "{shown}"
        );
        assert!(
            shown.contains(
                "Write the 3 accepted changes, 3 removals and 1 deniedMcpServers entry to "
            ),
            "{shown}"
        );
        // An entry it would remove changed during the walk: nothing is written, since the
        // diff showed another version.
        let walked = std::fs::read_to_string(&state).unwrap();
        std::fs::write(
            &state,
            walked.replace(
                "\"B\": {},\n    \"keep",
                "\"B\": {\"command\": \"b\"},\n    \"keep",
            ),
        )
        .unwrap();
        let err = write(&plan).unwrap_err().error.to_string();
        assert!(
            err.contains("changed while token-max was running; nothing was written"),
            "{err}"
        );
        let bak = |file: &Path| PathBuf::from(format!("{}.token-max.bak", file.display()));
        assert!(!bak(&state).exists() && !bak(&config).exists());
        let before_config = std::fs::read_to_string(&config).unwrap();
        assert!(
            std::fs::read_to_string(&config)
                .unwrap()
                .contains("[mcp_servers.off]")
        );
        // Claude Code saved its state file during the walk: the removal applies to what it
        // holds now rather than refusing it.
        std::fs::write(
            &state,
            "{\n  \"numStartups\": 4,\n  \"mcpServers\": {\n    \"A\": {},\n    \"B\": {},\n    \"keep\": {\n      \"env\": {\n        \"K\": \"s3cret\"\n      }\n    }\n  },\n  \"projects\": {\n    \"/p\": {\n      \"mcpServers\": {\n        \"B\": {\n          \"headers\": {\n            \"Authorization\": \"Bearer s3cret\"\n          }\n        }\n      }\n    }\n  }\n}\n",
        )
        .unwrap();
        let reread = std::fs::read_to_string(&state).unwrap();
        let written = write(&plan).unwrap();
        // The state file's backup holds what the locked re-read returned, not what the
        // walk read.
        assert_eq!(std::fs::read_to_string(bak(&state)).unwrap(), reread);
        assert_eq!(
            std::fs::read_to_string(bak(&config)).unwrap(),
            before_config
        );
        assert_eq!(
            std::fs::read_to_string(&state).unwrap(),
            "{\n  \"numStartups\": 4,\n  \"mcpServers\": {\n    \"A\": {},\n    \"keep\": {\n      \"env\": {\n        \"K\": \"s3cret\"\n      }\n    }\n  },\n  \"projects\": {\n    \"/p\": {\n      \"mcpServers\": {}\n    }\n  }\n}\n"
        );
        assert!(!w.home.join(".claude.json.lock").exists());
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "model = \"m\" # mine\n\n[mcp_servers.on]\ncommand = \"x\"\n"
        );
        assert_eq!(written.iter().map(|w| w.edits).sum::<usize>(), 7);
        let blocked: Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(
            blocked["deniedMcpServers"],
            serde_json::json!([{ "serverName": "claude.ai Gmail" }])
        );

        // A no to the removal keeps the change; a no to the change asks nothing more.
        let mut printed = vec![];
        let plan = ask(
            fixes(),
            vec![],
            &style(&w),
            &mut "y\nn\nn\n".as_bytes(),
            &mut printed,
        )
        .unwrap();
        let printed = String::from_utf8(printed).unwrap();
        assert_eq!(printed.matches("too? ").count(), 1, "{printed}");
        assert_eq!(choice(&plan, "A"), &Choice::Accepted);
        assert!(plan.files.iter().all(|p| p.removals.is_empty()));
    }

    #[test]
    fn a_server_is_blocked_only_where_its_entry_is_new_and_its_claude_code_matches_it() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let blocked = |name: &str| {
            Definition::Deny(crate::mcp::Deny {
                name: name.into(),
                since: (1, 182),
                step: "uninstall the plugin".into(),
                reason: "a plugin adds it".into(),
            })
        };
        let mut native = crate::test_support::make_profile("native", "/n");
        native.updater = Some("claude update");
        let other = crate::test_support::make_profile("other", "/o");
        // Each (profile, client, version) is one request, in time order.
        let ran = |sent: &[(&str, &str, Option<&str>)]| -> Vec<crate::model::Request> {
            sent.iter()
                .enumerate()
                .map(|(i, &(profile, client, version))| {
                    let mut r = crate::test_support::make_request();
                    r.time = i as i64;
                    r.profiles = vec![profile.into()].into();
                    r.client = Some(client.into());
                    r.version = version.map(Into::into);
                    r
                })
                .collect()
        };
        let both = [&native, &other];
        let none = crate::sessions::Sessions::default();
        // Every profile's latest Claude Code must match it by name.
        let new = ran(&[
            ("native", "cli", Some("2.1.182")),
            ("other", "cli", Some("2.1.331")),
        ]);
        assert_eq!(
            gate(blocked("p"), &both, &new, &none, "s.json"),
            blocked("p")
        );
        let Definition::Manual { step, reason } = gate(
            blocked("p"),
            &both,
            &ran(&[("native", "cli", Some("2.1.90")), ("other", "cli", None)]),
            &none,
            "s.json",
        ) else {
            panic!("an older Claude Code is a step by hand")
        };
        // The unrecorded version may already match it, so no upgrade is advised.
        assert_eq!(step, "uninstall the plugin");
        assert_eq!(
            reason,
            "a plugin adds it, and blocking just this server by name with a deniedMcpServers entry needs Claude Code 2.1.182 or later, but its latest session ran 2.1.90"
        );
        // A command is named only when it reaches every install that is too old.
        let Definition::Manual { step, .. } = gate(
            blocked("p"),
            &[&other, &native],
            &ran(&[
                ("other", "cli", Some("2.1.331")),
                ("native", "cli", Some("2.1.90")),
            ]),
            &none,
            "s.json",
        ) else {
            panic!("an older Claude Code is a step by hand")
        };
        assert!(
            step.contains("upgrade Claude Code with `claude update` and add"),
            "{step}"
        );
        // The reason names the version that failed, even when another was recorded, and
        // advises no upgrade for a version it doesn't know.
        let Definition::Manual { step, reason } = gate(
            blocked("p"),
            &both,
            &ran(&[("native", "cli", Some("2.1.331")), ("other", "cli", None)]),
            &none,
            "s.json",
        ) else {
            panic!("an unrecorded Claude Code is a step by hand")
        };
        assert_eq!(step, "uninstall the plugin");
        assert!(
            reason.ends_with("but its latest session ran an unrecorded version"),
            "{reason}"
        );
        assert!(matches!(
            gate(blocked("p"), &both, &[], &none, "s.json"),
            Definition::Manual { .. }
        ));
        // An Agent SDK app pinned to an old Claude Code on the same file holds the entry back,
        // and names no upgrade, whether it ran before or after the interactive install, and
        // both when the install already matches it and when it is old too, since upgrading
        // the install alone would still hold the entry back.
        for (cli, ends) in [
            (
                "2.1.331",
                "but a client that pins its own Claude Code, such as an Agent SDK app, last ran 2.1.90",
            ),
            ("2.1.90", "but its latest session ran 2.1.90"),
        ] {
            let cli = ("native", "cli", Some(cli));
            let sdk = ("native", "sdk-ts", Some("2.1.90"));
            for order in [[cli, sdk], [sdk, cli]] {
                let Definition::Manual { step, reason } =
                    gate(blocked("p"), &[&native], &ran(&order), &none, "s.json")
                else {
                    panic!("an older SDK's Claude Code is a step by hand")
                };
                assert_eq!(step, "uninstall the plugin");
                assert!(reason.ends_with(ends), "{reason}");
            }
        }
        // When only the interactive install is old, upgrading it unlocks the entry.
        let Definition::Manual { step, .. } = gate(
            blocked("p"),
            &[&native],
            &ran(&[
                ("native", "sdk-ts", Some("2.1.331")),
                ("native", "cli", Some("2.1.90")),
            ]),
            &none,
            "s.json",
        ) else {
            panic!("an older Claude Code is a step by hand")
        };
        assert!(step.contains("with `claude update` and add"), "{step}");

        // A tool family whose tools may belong to a longer name is not denied by its own.
        assert!(ends_at(
            "docs",
            ["mcp__docs__read", "mcp__docs__write", "discovery"].into_iter()
        ));
        assert!(!ends_at(
            "docs",
            ["mcp__docs__read", "mcp__docs__v2__read"].into_iter()
        ));
        assert!(!ends_at("docs", ["mcp__docs___read"].into_iter()));
        // A line named by its instructions alone may not hold its own tools.
        assert!(holds_its_tools("docs") && holds_its_tools("_docs"));
        assert!(!holds_its_tools("docs__v2") && !holds_its_tools("docs_"));

        // A name the file denies already is not offered again, one name twice is offered
        // once, and a denylist that is not a list leaves it by hand.
        std::fs::write(
            &settings,
            r#"{"deniedMcpServers": [{"serverName": "old"}]}"#,
        )
        .unwrap();
        let fix = server(
            "A",
            5.0,
            &settings,
            vec![blocked("old"), blocked("new"), blocked("new")],
        );
        let owner = Owner::new(vec![fix.clone()], vec![], None, 0.0.into());
        let offer = &owner.offers().offers[0];
        assert_eq!(offer.denials, ["new"]);
        assert!(offer.manual.is_empty());
        std::fs::write(&settings, r#"{"deniedMcpServers": {}}"#).unwrap();
        let owner = Owner::new(vec![fix], vec![], None, 0.0.into());
        let offer = &owner.offers().offers[0];
        assert!(offer.denials.is_empty());
        assert_eq!(offer.manual.len(), 2);
        assert!(
            offer.manual[0]
                .1
                .starts_with("a plugin adds it, and deniedMcpServers is not a list"),
            "{:?}",
            offer.manual
        );
    }

    /// A change adding `key` to `file`, as the walk accepts it.
    fn accepted(w: &Workspace, files: &[(&Path, Harness)]) -> Asked {
        let fixes = files
            .iter()
            .enumerate()
            .map(|(i, (file, harness))| {
                let name = ["A", "B", "C"][i];
                change(name, file, *harness, vec![edit("key", 1, false)])
            })
            .collect();
        walk(fixes, w, "y\ny\ny\n").0
    }

    #[test]
    fn each_write_replaces_the_one_backup_with_the_file_as_it_was() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let bak = w.claude.join("settings.json.token-max.bak");
        std::fs::write(&settings, "{}\n").unwrap();
        write(&accepted(&w, &[(&settings, Harness::Claude)])).unwrap();
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "{}\n");
        let first = std::fs::read_to_string(&settings).unwrap();
        // Only the latest change is undone by copying the backup back.
        std::fs::write(&settings, format!("{first}\n")).unwrap();
        let (plan, _) = walk(
            vec![change(
                "A",
                &settings,
                Harness::Claude,
                vec![edit("other", 2, false)],
            )],
            &w,
            "y\n",
        );
        write(&plan).unwrap();
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), format!("{first}\n"));
        // A file that does not exist yet has nothing to keep.
        let fresh = w.codex.join("config.toml");
        let printed = {
            let plan = accepted(&w, &[(&fresh, Harness::Codex)]);
            let mut printed = vec![];
            confirm(&plan, &style(&w), &mut "y\n".as_bytes(), &mut printed).unwrap();
            write(&plan).unwrap();
            String::from_utf8(printed).unwrap()
        };
        assert!(
            !printed.contains("Backs up") && !printed.contains("Git"),
            "{printed}"
        );
        assert!(!w.codex.join("config.toml.token-max.bak").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_backup_that_cannot_be_staged_writes_nothing_and_keeps_every_earlier_backup() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let config = w.codex.join("config.toml");
        std::fs::write(&settings, "{}\n").unwrap();
        std::fs::write(&config, "a = 1\n").unwrap();
        std::fs::write(w.claude.join("settings.json.token-max.bak"), "older\n").unwrap();
        let plan = accepted(
            &w,
            &[(&settings, Harness::Claude), (&config, Harness::Codex)],
        );
        // Something already sits where the second file's backup is staged.
        crate::safe::UNIQUE.set(Some("staged".into()));
        let blocker = w.codex.join(".config.toml.token-max.bak-staged");
        std::fs::write(&blocker, "theirs").unwrap();
        let failed = write(&plan).unwrap_err();
        assert!(failed.written.is_empty() && failed.targets == Some(vec![]));
        let error = failed.error.message;
        assert!(
            error.contains("cannot back up") && error.contains("nothing was written"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{}\n");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "a = 1\n");
        assert_eq!(
            std::fs::read_to_string(w.claude.join("settings.json.token-max.bak")).unwrap(),
            "older\n"
        );
        // The first file's staged copy is cleaned up, and the blocker is not ours to remove.
        let left: Vec<_> = std::fs::read_dir(&w.claude)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(blocker.exists());
        std::fs::remove_file(&blocker).unwrap();

        // A backup that cannot replace its earlier one is reported, after its file's write.
        let bak = w.codex.join("config.toml.token-max.bak");
        std::fs::create_dir(&bak).unwrap();
        std::fs::write(bak.join("x"), "").unwrap();
        let failed = write(&plan).unwrap_err();
        // Both files are written, the second naming the copy kept in place of its backup.
        assert_eq!(
            failed.targets,
            Some(plan.files.iter().map(|p| p.index).collect())
        );
        let backups: Vec<_> = failed.written.iter().map(|w| w.backup.clone()).collect();
        let error = failed.error.message;
        assert!(
            error.contains("cannot replace its backup") && error.contains("already wrote"),
            "{error}"
        );
        // The file as it was survives in the staged copy the error names.
        let kept = w.codex.join(".config.toml.token-max.bak-staged");
        assert!(error.contains(&kept.display().to_string()), "{error}");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "a = 1\n");
        assert_eq!(backups[1], Some(kept.display().to_string()));
        assert_eq!(
            std::fs::read_to_string(w.claude.join("settings.json.token-max.bak")).unwrap(),
            "{}\n"
        );
        assert!(std::fs::read_to_string(&config).unwrap().contains("key"));
    }

    #[test]
    fn a_write_that_fails_after_another_names_the_file_already_written() {
        let w = Workspace::new();
        let settings = w.claude.join("settings.json");
        let config = w.codex.join("config.toml");
        let bak = w.codex.join("config.toml.token-max.bak");
        std::fs::write(&settings, "{}\n").unwrap();
        std::fs::write(&config, "a = 1\n").unwrap();
        std::fs::write(&bak, "older\n").unwrap();
        let plan = accepted(
            &w,
            &[(&settings, Harness::Claude), (&config, Harness::Codex)],
        );
        // Something already sits where the second file's new text is staged.
        crate::safe::UNIQUE.set(Some("staged".into()));
        let blocker = w.codex.join(".config.toml.token-max-staged");
        std::fs::write(&blocker, "theirs").unwrap();
        let failed = write(&plan).unwrap_err();
        // Only the first file stays written, and the failure names it.
        assert_eq!(failed.targets, Some(vec![plan.files[0].index]));
        assert_eq!(failed.written.len(), 1);
        assert_eq!(failed.written[0].file, settings.display().to_string());
        let error = failed.error.message;
        let shown = |file: &Path| file.display().to_string();
        assert!(
            error.starts_with(&format!("cannot write {} (", shown(&config)))
                && error.ends_with(&format!("; already wrote {}", shown(&settings))),
            "{error}"
        );
        assert!(std::fs::read_to_string(&settings).unwrap().contains("key"));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "a = 1\n");
        // The second file's earlier backup stays, its staged one is cleaned up, and the
        // blocker is not ours to remove.
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "older\n");
        let mut left: Vec<_> = std::fs::read_dir(&w.codex)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let blocker = blocker.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            left,
            [
                blocker.as_str(),
                "config.toml",
                "config.toml.token-max.bak",
                "sessions"
            ]
        );
    }

    #[test]
    fn turned_off_mcp_servers_are_removed_together_or_one_by_one() {
        let w = Workspace::new();
        let config = w.codex.join("config.toml");
        let text = "[mcp_servers.a]\nenabled = false\n\n[mcp_servers.b]\nenabled = false\n\n[mcp_servers.c]\nenabled = false\n\n[mcp_servers.on]\ncommand = \"x\"\n";
        let off =
            |name: &str| Definition::Entry(entry(&config, Harness::Codex, &["mcp_servers", name]));
        let run = |answers: &str| {
            std::fs::write(&config, text).unwrap();
            let mut printed = vec![];
            let plan = ask(
                vec![],
                vec![off("a"), off("b"), off("c")],
                &style(&w),
                &mut answers.as_bytes(),
                &mut printed,
            )
            .unwrap();
            write(&plan).unwrap();
            (
                std::fs::read_to_string(&config).unwrap(),
                String::from_utf8(printed).unwrap(),
            )
        };
        // The servers left configured.
        let servers = |text: &str| -> Vec<String> {
            let table = crate::discovery::parse_toml(text).unwrap();
            table["mcp_servers"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        };
        let (after, printed) = run("y\n");
        assert!(
            printed.ends_with("  Remove all 3? [y]es, [n]o, [s]plit, [q]uit: "),
            "{printed}"
        );
        assert_eq!(servers(&after), ["on"]);
        assert_eq!(run("n\n").0, text);
        // A split asks each server alone, numbered within the batch.
        let (after, printed) = run("s\nn\ny\nn\n");
        let sep = std::path::MAIN_SEPARATOR;
        assert!(printed.contains(&format!(
            "\n  [1/1, 2/3] MCP server b  saves nothing\n             off -> removed  Worth considering\n             Where  [mcp_servers.b] in ~{sep}.codex{sep}config.toml\n  Remove it? [y]es, [n]o, [q]uit: "
        )), "{printed}");
        assert_eq!(printed.matches("Remove it?").count(), 3, "{printed}");
        assert_eq!(servers(&after), ["a", "c", "on"]);
        // A quit asks nothing more and keeps the removals already accepted.
        let (after, printed) = run("s\ny\nq\n");
        assert!(!printed.contains("3/3"), "{printed}");
        assert_eq!(servers(&after), ["b", "c", "on"]);
    }

    #[test]
    fn the_confirm_keeps_a_removed_value_masked() {
        let edits = [
            Edit::set("env.DISABLE_X", "1"),
            Edit::remove(&["env", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"]),
        ];
        let text = "{\n  \"env\": {\"DISABLE_X\": \"1\", \"CLAUDE_CODE_AUTO_COMPACT_WINDOW\": \"sk-pasted\"}\n}\n";
        assert_eq!(
            mask_json(text, "****", |path| secret_json(path, &shown(&edits))),
            "{\n  \"env\": {\"DISABLE_X\": \"1\", \"CLAUDE_CODE_AUTO_COMPACT_WINDOW\": \"****\"}\n}\n"
        );
    }

    #[test]
    fn the_confirm_masks_secret_json_values_and_keeps_the_lines() {
        let text = "{\n  \"env\": {\"API_KEY\": \"sk-\\\"x\", \"DISABLE_X\": \"1\"},\n  \"mcpServers\": {\n    \"gh\": {\n      \"command\": \"gh\", \"args\": [\"a\"],\n      \"env\": {\"GITHUB_TOKEN\": \"ghp_1\", \"N\": 3}\n    }\n  },\n  \"projects\": {\"/p\": {\"mcpServers\": {\"web\": {\"headers\": {\"Authorization\": \"Bearer t\"}, \"url\": \"https://x\"}}}}\n}\n";
        let edited = [vec!["env".to_string(), "DISABLE_X".to_string()]];
        let edited: Vec<&[String]> = edited.iter().map(Vec::as_slice).collect();
        assert_eq!(
            mask_json(text, "****", |path| secret_json(path, &edited)),
            "{\n  \"env\": {\"API_KEY\": \"****\", \"DISABLE_X\": \"1\"},\n  \"mcpServers\": {\n    \"gh\": {\n      \"command\": \"gh\", \"args\": [\"****\"],\n      \"env\": {\"GITHUB_TOKEN\": \"****\", \"N\": \"****\"}\n    }\n  },\n  \"projects\": {\"/p\": {\"mcpServers\": {\"web\": {\"headers\": {\"Authorization\": \"****\"}, \"url\": \"https://x\"}}}}\n}\n"
        );
    }

    #[test]
    fn the_confirm_masks_opencode_credentials_past_its_comments() {
        let text = "{\n  // a \"quoted\" \"mcp\": {\n  \"mcp\": {\"servers\": {\"gh\": {\"headers\": {\"Authorization\": \"Bearer t\"}, \"oauth\": {\"client_secret\": \"s\"}, \"environment\": {\"T\": \"1\"}, /* x\" */ \"url\": \"https://x\"}}},\n  \"provider\": {\"p\": {\"options\": {\"apiKey\": \"k\", \"baseURL\": \"u\"}}},\n  \"model\": \"m\"\n}\n";
        assert_eq!(
            mask_json(text, "****", secret_opencode),
            "{\n  // a \"quoted\" \"mcp\": {\n  \"mcp\": {\"servers\": {\"gh\": {\"headers\": {\"Authorization\": \"****\"}, \"oauth\": {\"client_secret\": \"****\"}, \"environment\": {\"T\": \"****\"}, /* x\" */ \"url\": \"https://x\"}}},\n  \"provider\": {\"p\": {\"options\": {\"apiKey\": \"****\", \"baseURL\": \"u\"}}},\n  \"model\": \"m\"\n}\n"
        );
    }

    #[test]
    fn the_confirm_masks_secret_toml_values_and_keeps_the_rest() {
        let text = "model = \"m\" # mine\n\n[mcp_servers.gh]\ncommand = \"gh\"\nenv = { GITHUB_TOKEN = \"ghp_1\" }\n\n[mcp_servers.web]\nurl = \"https://x\"\n[mcp_servers.web.http_headers]\nAuthorization = \"Bearer t\"  # theirs\nCookie = \"\"\"\na\nb\"\"\"\nX = [\n  \"c\",\n]\n\n[shell_environment_policy.set]\nKEY = \"v\"\n";
        let masked = mask_toml(text, "****");
        assert_eq!(
            masked,
            "model = \"m\" # mine\n\n[mcp_servers.gh]\ncommand = \"gh\"\nenv = { GITHUB_TOKEN = \"****\" }\n\n[mcp_servers.web]\nurl = \"https://x\"\n[mcp_servers.web.http_headers]\nAuthorization = \"****\"  # theirs\nCookie = '''****\n\n'''\nX = '''****\n\n'''\n\n[shell_environment_policy.set]\nKEY = \"****\"\n"
        );
        // A value over several lines keeps them, so the diff's line numbers match the file.
        assert_eq!(masked.lines().count(), text.lines().count());

        // A profile's servers, a provider's headers and query, and every URL's credentials.
        let text = "[profiles.p.mcp_servers.s]\nenv = { K = \"v\" }\nhttp_headers = { A = \"b\" }\n\n[model_providers.m]\nbase_url = \"https://u:p@host/v1?key=k&x\"\nhttp_headers = { A = \"b\" }\nquery_params = { \"api-version\" = \"1\" }\nexperimental_bearer_token = \"sk\"\n\n[mcp_servers.r]\nurl = \"https://host/mcp#t\" # kept\nbearer_token = \"t\"\nargs = [\"--to\", \"see https://host/a?token=t now\"]\n";
        assert_eq!(
            mask_toml(text, "****"),
            "[profiles.p.mcp_servers.s]\nenv = { K = \"****\" }\nhttp_headers = { A = \"****\" }\n\n[model_providers.m]\nbase_url = \"https://****@host/v1?key=****&****\"\nhttp_headers = { A = \"****\" }\nquery_params = { \"api-version\" = \"****\" }\nexperimental_bearer_token = \"****\"\n\n[mcp_servers.r]\nurl = \"https://host/mcp#****\" # kept\nbearer_token = \"****\"\nargs = \"****\"\n"
        );
        // A file that does not parse can't say where its secrets are, so none of it shows.
        assert_eq!(mask_toml("a = \"sk\"\n[b\nc", "****"), "****\n****\n****");
    }

    #[test]
    fn the_confirm_masks_credential_helpers_the_account_and_url_tokens() {
        let text = "{\n  \"apiKeyHelper\": \"echo sk-1\",\n  \"awsAuthRefresh\": \"x\", \"awsCredentialExport\": \"x\", \"gcpAuthRefresh\": \"x\", \"otelHeadersHelper\": \"x\",\n  \"oauthAccount\": {\"emailAddress\": \"a@b\", \"orgs\": [\"o\"]},\n  \"mcpServers\": {\"web\": {\"type\": \"http\", \"url\": \"https://user:pw@mcp.host/v1?api_key=k#f\"}},\n  \"model\": \"https://not-a-secret/plain\"\n}\n";
        let masked = "{\n  \"apiKeyHelper\": \"****\",\n  \"awsAuthRefresh\": \"****\", \"awsCredentialExport\": \"****\", \"gcpAuthRefresh\": \"****\", \"otelHeadersHelper\": \"****\",\n  \"oauthAccount\": {\"emailAddress\": \"****\", \"orgs\": [\"****\"]},\n  \"mcpServers\": {\"web\": {\"type\": \"http\", \"url\": \"https://****@mcp.host/v1?api_key=****#****\"}},\n  \"model\": \"https://not-a-secret/plain\"\n}\n"; // slash ok: URLs, not file paths
        assert_eq!(
            mask_json(text, "****", |path| secret_json(path, &[])),
            masked
        );
        // An OpenCode local server's command line may carry a credential, as an argument.
        assert_eq!(
            mask_json(
                r#"{"mcp": {"l": {"command": ["npx", "--key", "k"]}, "servers": {"n": {"command": ["k2"]}}}, "command": {"c": {"template": "t"}}}"#,
                "****",
                secret_opencode
            ),
            r#"{"mcp": {"l": {"command": ["****", "****", "****"]}, "servers": {"n": {"command": ["****"]}}}, "command": {"c": {"template": "t"}}}"#
        );
        // OpenCode's remote servers take the same URL masking.
        let text =
            "{ \"mcp\": { \"r\": { \"type\": \"remote\", \"url\": \"https://h/mcp?token=t\" } } }";
        assert_eq!(
            mask_json(text, "****", secret_opencode),
            "{ \"mcp\": { \"r\": { \"type\": \"remote\", \"url\": \"https://h/mcp?token=****\" } } }"
        );
        // Text that only looks like part of a URL is kept.
        assert_eq!(mask_urls("a://b", "*"), None);
        assert_eq!(mask_urls("://x?y=1", "*"), None);
        assert_eq!(mask_urls("ftp://h/p", "*"), None);
        // An `@` past a `?` before the path could end a password, so the URL is hidden whole.
        assert_eq!(
            mask_urls("at https://h?x=a@b/p 'q'", "*").as_deref(),
            Some("at https://* 'q'")
        );
        // A URL run into another hides the second's credentials, so both are masked whole.
        assert_eq!(
            mask_urls(r#"["https://a/b","https://u:p@h/c"]"#, "*").as_deref(),
            Some(r#"["https://*"#)
        );
    }

    /// The main-session default `file` gives on `harness`, resolved as discovery does.
    fn default_in(file: &str, harness: Harness, env: &[(&str, &str)]) -> EffortControl {
        let config = crate::discovery::settings(file, harness).unwrap();
        let scopes = [crate::controls::SettingsScope {
            config: &config,
            file,
        }];
        let env = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let catalog: IndexMap<String, crate::effort::CodexModel> = [(
            "gpt-6.2-sol".to_string(),
            crate::effort::CodexModel {
                default: "low".into(),
            },
        )]
        .into_iter()
        .collect();
        match harness {
            Harness::Claude => crate::effort::claude_effort(&scopes, file, &env, None),
            Harness::Codex => crate::effort::codex_effort(&scopes, file, Some(&catalog), None),
            Harness::OpenCode | Harness::Antigravity => {
                unreachable!("OpenCode and Antigravity have no effort control")
            }
        }
        .unwrap()
    }

    /// Accept `how` as a `vibes` card's one edit and write it.
    fn accept(how: How) {
        let item = crate::vibes::Item {
            name: "Main-session default".into(),
            value: String::new(),
            what: String::new(),
            text: String::new(),
            sources: vec![],
            how: Some(how),
            quiet: false,
            after: vec![],
            defers: None,
        };
        let owner = crate::vibes::owner(&[item], None, 100.0.into());
        let plan = owner
            .plan(&[Event::Choose {
                offer: 0,
                yes: true,
            }])
            .unwrap();
        assert_eq!(write(&plan).unwrap().len(), 1);
    }

    #[test]
    fn the_default_moves_to_the_pick_in_one_edit_and_resolves_to_it_after() {
        use crate::test_support::make_profile;
        let w = Workspace::new();
        let claude = make_profile("claude", &w.claude.to_string_lossy());
        let file = claude.settings_file.clone();
        // The model and the level its variable sets, both in the user file: one edit of two keys.
        std::fs::write(
            &file,
            r#"{"model": "claude-fable-5-2", "env": {"CLAUDE_CODE_EFFORT_LEVEL": "xhigh"}}"#,
        )
        .unwrap();
        let control = default_in(&file, Harness::Claude, &[]);
        let Some(How::Edit(patch)) = default_how(&control, &claude) else {
            panic!("both settings are in the user file")
        };
        assert_eq!(
            patch.edits,
            [
                Edit::set("model", "claude-opus-5-5"),
                env("CLAUDE_CODE_EFFORT_LEVEL", "medium")
            ]
        );
        accept(How::Edit(patch));
        // Read again, the settings give the pick, which has nothing more to change.
        let after = default_in(&file, Harness::Claude, &[]);
        assert_eq!(
            (after.model.as_deref(), after.effective.as_deref()),
            (Some("claude-opus-5-5"), Some("medium"))
        );
        assert!(crate::effort::accepted(&after, Harness::Claude));
        assert_eq!(default_how(&after, &claude), None);
        // Only the level: the pick's model's own entry, keyed as the file spells it.
        std::fs::write(
            &file,
            r#"{"model": "claude-opus-5-5", "modelSettings": {"claude-opus-5-5[1m]": {"effortLevel": "low"}}}"#,
        )
        .unwrap();
        let control = default_in(&file, Harness::Claude, &[]);
        let Some(How::Edit(patch)) = default_how(&control, &claude) else {
            panic!("the level is in the user file")
        };
        let path: Vec<&str> = patch.edits[0].path.iter().map(String::as_str).collect();
        assert_eq!(
            path,
            ["modelSettings", "claude-opus-5-5[1m]", "effortLevel"]
        );
        assert_eq!(patch.edits.len(), 1);
        // A shell variable outranks the file, so the whole change is by hand, naming each step.
        std::fs::write(&file, r#"{"model": "claude-fable-5-2"}"#).unwrap();
        let control = default_in(
            &file,
            Harness::Claude,
            &[("CLAUDE_CODE_EFFORT_LEVEL", "max")],
        );
        let Some(How::Manual { step, reason }) = default_how(&control, &claude) else {
            panic!("a shell variable is set by hand")
        };
        assert_eq!(
            step,
            format!(
                "set {file}:model to claude-opus-5-5 and set CLAUDE_CODE_EFFORT_LEVEL to medium"
            )
        );
        assert!(
            reason.contains("CLAUDE_CODE_EFFORT_LEVEL environment variable"),
            "{reason}"
        );
        // A cap below the pick's level is raised by hand too.
        std::fs::write(&file, r#"{"maxEffortLevel": "low"}"#).unwrap();
        let control = default_in(
            &file,
            Harness::Claude,
            &[("ANTHROPIC_MODEL", "claude-opus-5-5")],
        );
        let Some(How::Manual { step, .. }) = default_how(&control, &claude) else {
            panic!("a cap is raised by hand")
        };
        assert!(
            step.ends_with(&format!("raise {file}:maxEffortLevel to medium")),
            "{step}"
        );
        // A `[1m]` context window carries over to the pick.
        std::fs::write(&file, r#"{"model": "claude-fable-5-2[1M]"}"#).unwrap();
        let control = default_in(&file, Harness::Claude, &[]);
        let Some(How::Edit(patch)) = default_how(&control, &claude) else {
            panic!("the model is in the user file")
        };
        assert_eq!(patch.edits, [Edit::set("model", "claude-opus-5-5[1m]")]);
        // A cloud provider spells its models its own way, so the model is changed by hand,
        // and the step names the level too.
        std::fs::write(
            &file,
            r#"{"model": "claude-fable-5-2", "env": {"CLAUDE_CODE_EFFORT_LEVEL": "max"}}"#,
        )
        .unwrap();
        let control = default_in(&file, Harness::Claude, &[("CLAUDE_CODE_USE_BEDROCK", "1")]);
        let Some(How::Manual { step, reason }) = default_how(&control, &claude) else {
            panic!("a provider's model is set by hand")
        };
        assert!(
            step.contains("in amazon-bedrock's spelling of that model")
                && step.ends_with("to medium"),
            "{step}"
        );
        assert!(reason.contains("amazon-bedrock"), "{reason}");
        // A null model in a file above the user file outranks the edit, so it is by hand.
        std::fs::write(&file, r#"{"model": "claude-fable-5-2"}"#).unwrap();
        let user = crate::discovery::settings(&file, Harness::Claude).unwrap();
        let project: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(r#"{"model": null}"#).unwrap();
        let scopes = [
            crate::controls::SettingsScope {
                config: &user,
                file: &file,
            },
            crate::controls::SettingsScope {
                config: &project,
                file: "/repo/.claude/settings.json",
            },
        ];
        let control = crate::effort::claude_effort(
            &scopes,
            &file,
            &Default::default(),
            Some("claude-fable-5-2"),
        )
        .unwrap();
        let Some(How::Manual { step, reason }) = default_how(&control, &claude) else {
            panic!("a null model above the user file is changed by hand")
        };
        assert!(step.contains("/repo/.claude/settings.json:model"), "{step}");
        assert_eq!(
            reason,
            format!("/repo/.claude/settings.json:model sets it; token-max edits only {file}")
        );
        // An invalid level in the pick's own row is fixed by hand before the switch.
        std::fs::write(
            &file,
            r#"{"model": "claude-fable-5-2", "modelSettings": {"claude-opus-5-5": {"effortLevel": "max"}}}"#,
        )
        .unwrap();
        let control = default_in(&file, Harness::Claude, &[]);
        let Some(How::Manual { step, reason }) = default_how(&control, &claude) else {
            panic!("an invalid level the pick reads is fixed by hand")
        };
        assert!(step.starts_with(&format!("fix {file}, then")), "{step}");
        assert!(
            reason.starts_with("invalid modelSettings effortLevel"),
            "{reason}"
        );
        // A home whose path holds " (" still takes the edit.
        let odd = w.home.join("a (b)");
        std::fs::create_dir_all(&odd).unwrap();
        let odd = make_profile("odd", &odd.to_string_lossy());
        std::fs::write(
            &odd.settings_file,
            r#"{"model": "claude-opus-5-5", "env": {"CLAUDE_CODE_EFFORT_LEVEL": "xhigh"}}"#,
        )
        .unwrap();
        let control = default_in(&odd.settings_file, Harness::Claude, &[]);
        assert!(matches!(default_how(&control, &odd), Some(How::Edit(_))));

        // Codex: no model set, so the user file takes both, and the pick's level is not its default.
        let mut codex = make_profile("codex", &w.codex.to_string_lossy());
        codex.harness = Harness::Codex;
        codex.settings_file = format!("{}/config.toml", w.codex.to_string_lossy());
        let file = codex.settings_file.clone();
        std::fs::write(&file, "model_reasoning_effort = \"ultra\"\n").unwrap();
        let control = default_in(&file, Harness::Codex, &[]);
        assert_eq!(control.model_owner, crate::effort::RECORDED);
        let how = default_how(&control, &codex).expect("ultra is off the pick");
        accept(how);
        let after = default_in(&file, Harness::Codex, &[]);
        assert_eq!(
            (after.model.as_deref(), after.effective.as_deref()),
            (Some("gpt-6.2-sol"), Some("high"))
        );
        assert_eq!(default_how(&after, &codex), None);
        // Codex's built-in OpenAI provider, named, still takes the edit; another is by hand.
        for (provider, edited) in [("openai", true), ("azure", false)] {
            std::fs::write(
                &file,
                format!("model_provider = \"{provider}\"\nmodel = \"gpt-6.1-sol\"\n"),
            )
            .unwrap();
            let control = default_in(&file, Harness::Codex, &[]);
            let how = default_how(&control, &codex).expect("off the pick");
            assert_eq!(matches!(how, How::Edit(_)), edited, "{provider}");
        }
    }
}
