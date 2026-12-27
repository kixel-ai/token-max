//! What each piece of always-sent context cost, and the setting that turns it off.

use crate::collections::{HashMap, HashSet, IndexMap, IndexSet};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::exposure::{MEMORY_OUTPUT, NAMESPACE_DESCRIPTION, UNMAPPED_DELTA, codex_server, cohort};
use crate::model::{
    Calibration, Category, Component, ContextCost, ContextKind, Control, ControlValue,
    ExposureScan, Harness, Invocation, InvocationKind, InvocationStatus, Linkage, Millis, Profile,
    ProjectReset, Request, ResultTotals, Snapshot, Text, Usage, Usd, Verdict, Via,
};
use crate::prices::{Catalog, Sample, conditional_tier, prefix_spans, pricing_assumptions};
use crate::rows::Key;
use crate::safe::identity;

/// The settings fragment for one control: settings.json's `"enableArtifact": false`,
/// or config.toml's `features.apps = false`.
pub fn control_text(control: &Control, harness: Harness) -> String {
    setting_text(
        &control.path,
        json_value(&control.value),
        control.append,
        harness,
    )
}

/// The settings fragment that sets `path` to `value`, or adds it to the list there.
pub fn setting_text(path: &[String], value: Value, append: bool, harness: Harness) -> String {
    let mut value = if append {
        Value::Array(vec![value])
    } else {
        value
    };
    if harness == Harness::Codex {
        let path: Vec<String> = path.iter().map(|key| toml_key(key)).collect();
        let value = toml_value(&value);
        return format!("{} = {value}", path.join("."));
    }
    for key in path.iter().skip(1).rev() {
        let mut map = Map::new();
        map.insert(key.clone(), value);
        value = Value::Object(map);
    }
    let mut pretty = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut pretty,
            formatter,
        ))
        .expect("JSON values serialize");
    let pretty = String::from_utf8(pretty).expect("JSON is UTF-8");
    // One line: each newline and its indentation become a single space, then
    // brackets close up. This also applies inside strings, which only affects display.
    let mut flat = String::with_capacity(pretty.len());
    let mut chars = pretty.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            while chars.next_if(|c| c.is_whitespace()).is_some() {}
            flat.push(' ');
        } else {
            flat.push(c);
        }
    }
    let flat = flat
        .replace("[ ", "[")
        .replace(" ]", "]")
        .replace("{ ", "{")
        .replace(" }", "}");
    format!(
        "{}: {flat}",
        serde_json::to_string(&path[0]).expect("strings serialize")
    )
}

/// A TOML key, quoted unless it is bare.
pub(crate) fn toml_key(key: &str) -> String {
    toml_edit::Key::new(key).to_string()
}

/// A JSON setting value as TOML.
pub(crate) fn toml_value(value: &Value) -> toml_edit::Value {
    match value {
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().unwrap_or(f64::NAN).into(),
        },
        Value::String(s) => s.as_str().into(),
        Value::Array(items) => toml_edit::Value::Array(items.iter().map(toml_value).collect()),
        Value::Object(fields) => {
            let mut table = toml_edit::InlineTable::new();
            for (key, v) in fields {
                table.insert(key, toml_value(v));
            }
            toml_edit::Value::InlineTable(table)
        }
        Value::Null => "".into(),
    }
}

pub(crate) fn json_value(value: &ControlValue) -> Value {
    match value {
        ControlValue::Text(text) => Value::String(text.clone()),
        ControlValue::Bool(b) => Value::Bool(*b),
        ControlValue::Skill { path, enabled } => {
            serde_json::json!({ "path": path, "enabled": enabled })
        }
        ControlValue::Rule {
            action,
            resource,
            effect,
        } => serde_json::json!({ "action": action, "resource": resource, "effect": effect }),
    }
}

/// Inputs for pricing every piece of recurring context.
pub struct ContextInput<'a> {
    /// The recorded request shapes and uses.
    pub scan: &'a ExposureScan,
    /// The selected requests whose usage prices those shapes.
    pub requests: &'a [Request],
    /// Tokens per character of each cohort's text, from [`crate::exposure::calibrate`] over `requests`.
    pub calibration: &'a [Calibration],
    /// The selected profiles, whose settings files name the switches.
    pub profiles: &'a [Profile],
    /// Public prices.
    pub catalog: &'a Catalog,
    /// The transcripts read, whose unreadable or unfinished lines could hold a use.
    pub snapshots: &'a [Snapshot],
    /// Suggest turning a used piece off when it cost more than this per use.
    pub max_cost_per_use_usd: f64,
}

/// Why a row's transcripts could hold a use of it that no parsed record shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Hidden {
    /// A transcript was still being written, and its unfinished last line could hold a call.
    Unfinished,
    /// An unreadable line may be a record a crash cut off, since a tool result in its
    /// transcript matches no parsed call; the cut could hide the call's name.
    Cut,
    /// A line too long to read or search could hold a call.
    Unsearched,
    /// An unreadable line mentions the feature by name.
    Named,
}

/// The strongest reason the transcripts a row covers could hide a use of it, if any.
///
/// A line that cannot name the feature hides no use of it, so unreadable lines that
/// neither mention it nor sit beside a result with no call leave its nonuse proven. The
/// one accepted miss is a call cut inside its name whose client died before writing its
/// result: it counts as unused, though it may have run.
pub fn hidden_use(
    c: &ContextCost,
    snapshots: &[Snapshot],
    scan: &ExposureScan,
    profiles: &[Profile],
) -> Option<Hidden> {
    // The synced-skills row stands for many skills, which calls name by namespace or as
    // `/pdf`, never by the row's label.
    let synced = c.kind == ContextKind::Skill && c.name == SYNCED_SKILLS;
    covering(c, snapshots, profiles)
        .filter_map(|s| {
            let named = if synced {
                s.unreadable.mentions(c.kind, SYNCED_NAMESPACE)
                    || scan
                        .synced_short_names
                        .iter()
                        .any(|n| s.unreadable.mentions(c.kind, n))
            } else {
                // autoMemoryDirectory can move memory anywhere.
                s.unreadable.mentions(c.kind, &c.name)
                    || (c.kind == ContextKind::Memory
                        && scan
                            .memory_directories
                            .iter()
                            .any(|d| s.unreadable.names_every(d)))
            };
            if s.unreadable.unsearched_line() {
                Some(Hidden::Unsearched)
            } else if s.skipped_lines > 0 && named {
                Some(Hidden::Named)
            } else if s.skipped_lines > 0 && s.unreadable.unmatched_results > 0 {
                Some(Hidden::Cut)
            } else {
                (s.deferred_bytes > 0).then_some(Hidden::Unfinished)
            }
        })
        .max()
}

/// The unreadable lines in the transcripts a row covers, whatever they could hold.
pub fn unreadable_lines(c: &ContextCost, snapshots: &[Snapshot], profiles: &[Profile]) -> u64 {
    covering(c, snapshots, profiles)
        .map(|s| s.skipped_lines)
        .sum()
}

/// The transcripts that could record a row's requests: those of its profiles, and of every
/// other profile whose switches live in the row's settings files.
fn covering<'a>(
    c: &'a ContextCost,
    snapshots: &'a [Snapshot],
    profiles: &[Profile],
) -> impl Iterator<Item = &'a Snapshot> {
    let files: HashSet<_> = profiles
        .iter()
        .filter(|p| c.profiles.contains(&p.id))
        .map(crate::rows::settings_key)
        .collect();
    let row: HashSet<String> = profiles
        .iter()
        .filter(|p| files.contains(&crate::rows::settings_key(p)))
        .map(|p| p.id.clone())
        .collect();
    snapshots.iter().filter(move |s| {
        s.harness == c.harness
            && s.profiles
                .iter()
                .any(|p| c.profiles.contains(p) || row.contains(p))
    })
}

/// Whether `doctor --defaults` has `c` on: off when policy turns it off, whatever the
/// latest request carried; on when only a user, project or local file turns it off; None
/// when neither applies, so what the requests carried decides. Always None outside
/// `--defaults`, whose profiles carry no such switches.
fn default_state(c: &ContextCost, profiles: &[Profile]) -> Option<bool> {
    let mine = || profiles.iter().filter(|p| c.profiles.contains(&p.id));
    if c.harness == Harness::OpenCode
        && matches!(c.kind, ContextKind::McpServer | ContextKind::Skill)
        && mine().any(|p| {
            p.unresolved_settings
                .contains_key(crate::opencode::MANAGED_UNRESOLVED)
        })
    {
        return None;
    }
    let control = c.control.as_ref()?;
    let covered = |switch: &Control| crate::defaults::covers(switch, control);
    if mine()
        .flat_map(|p| {
            p.policy_off
                .iter()
                .map(move |(file, switch)| (p, file, switch))
        })
        .any(|(p, file, switch)| {
            covered(switch)
                && (!p.harness.eq(&Harness::OpenCode)
                    || switch.path.first().is_none_or(|key| key != "policies")
                    || crate::opencode::policy_file_covers(file, switch, c.name.as_str()))
        })
    {
        return Some(false);
    }
    // A project file's switch is lower than managed policy, so it is only a default when no
    // managed source keeps the feature unresolved or off.
    if c.setting_file.is_some() {
        return Some(true);
    }
    // Restoring a server does not establish whether policy allows each of its tools.
    if mine().flat_map(|p| &p.cached_denials).any(covered) {
        return None;
    }
    mine()
        .flat_map(|p| p.pretended_on.iter().map(|(_, switch)| switch))
        .any(covered)
        .then_some(true)
}

/// Under `doctor --defaults`, the one OpenCode project file switch that turns off the
/// server or skill on line `c` in every directory `directories` its requests ran in, with
/// the directories that file reaches among the line's profiles' sessions. A line with a
/// request outside such a directory, or two files that each qualify, keeps its own setting,
/// and each file's switch is listed apart.
fn project_reset<'a>(
    c: &ContextCost,
    directories: &IndexSet<Option<Text>>,
    profiles: &'a [Profile],
) -> Option<(&'a ProjectReset, IndexSet<&'a str>)> {
    if c.harness != Harness::OpenCode || directories.is_empty() {
        return None;
    }
    let resets: Vec<&ProjectReset> = profiles
        .iter()
        .filter(|p| c.profiles.contains(&p.id))
        .flat_map(|p| &p.project_resets)
        .filter(|r| crate::opencode::feature(&r.control) == Some((c.kind, c.name.as_str())))
        .collect();
    let same = |a: &ProjectReset, b: &ProjectReset| {
        a.file == b.file && crate::defaults::same_switch(&a.control, &b.control)
    };
    let mut found: Vec<&ProjectReset> = vec![];
    for &r in &resets {
        let everywhere = || {
            directories.iter().all(|d| {
                d.as_deref()
                    .is_some_and(|d| resets.iter().any(|o| same(o, r) && o.directory == d))
            })
        };
        if !found.iter().any(|f| same(f, r)) && everywhere() {
            found.push(r);
        }
    }
    let [one] = found[..] else {
        return None;
    };
    let reached = resets
        .iter()
        .filter(|o| same(o, one))
        .map(|o| o.directory.as_str())
        .collect();
    Some((one, reached))
}

/// What scales `c`'s cost over the window under `doctor --defaults`: every request on its
/// line per request that carried it when it was restored, else 1.
fn restored_scale(c: &ContextCost) -> f64 {
    match c.pretended_requests {
        Some(all) if c.requests > 0 => all as f64 / c.requests as f64,
        _ => 1.0,
    }
}

/// Under `doctor --defaults`, scale each restored piece of a server, and the server's
/// own part, on its own carriage, and rebuild the server's total from them, so the server
/// always costs its own part plus its tools. Verdicts and costs per use stay those of the
/// requests that carried each piece.
fn restore_totals(c: &mut ContextCost) {
    let restored = |c: &ContextCost| c.pretended_requests.is_some();
    if !restored(c) && !c.details.iter().any(restored) {
        return;
    }
    // A server's discovery has no switch of its own: it comes back with its server, on each
    // of the line's requests.
    if let Some(all) = c.pretended_requests {
        for d in c
            .details
            .iter_mut()
            .filter(|d| d.kind == ContextKind::McpDiscovery)
        {
            d.pretended_requests = (all > d.requests).then_some(all);
        }
    }
    let total = c.estimated_usd;
    let mut own = total;
    let mut tools = 0.0;
    for d in &mut c.details {
        let Some(usd) = d.estimated_usd else { continue };
        own = own.map(|o| o - usd);
        let scale = restored_scale(d);
        d.estimated_usd = Some(usd * scale);
        d.margin = d.margin.map(|m| m.scale(scale));
        tools += usd * scale;
    }
    c.estimated_usd = own.map(|o| o.max(0.0) * restored_scale(c) + tools);
    // The tools are priced in the server's own requests, so the server keeps the margin of
    // its own total, scaled as that total was.
    if let (Some(before), Some(after)) = (total, c.estimated_usd)
        && before > 0.0
    {
        c.margin = c.margin.map(|m| m.scale(after / before));
    }
}

/// Context setting rows whose controls are not covered by a server recommendation.
pub fn setting_rows(costs: &[ContextCost]) -> impl Iterator<Item = &ContextCost> {
    costs.iter().flat_map(|c| {
        std::iter::once(c).chain(c.details.iter().filter(|_| c.verdict != Some(Verdict::Off)))
    })
}

/// The setting rows' stable report indexes, and the server row that covers a detail row.
/// Details use the same flattened index space as [`setting_rows`], so their parent identity
/// remains unambiguous even when two harnesses have servers with the same name.
pub fn setting_rows_with_parent(
    costs: &[ContextCost],
) -> impl Iterator<Item = (usize, &ContextCost, Option<usize>)> {
    let mut index = 0;
    costs.iter().flat_map(move |c| {
        let parent = index;
        let details = c.details.iter().filter(|_| c.verdict != Some(Verdict::Off));
        let count = c
            .details
            .iter()
            .filter(|_| c.verdict != Some(Verdict::Off))
            .count();
        index += count + 1;
        std::iter::once((parent, c, None)).chain(
            details
                .enumerate()
                .map(move |(offset, detail)| (parent + offset + 1, detail, Some(parent))),
        )
    })
}

/// OpenAI's rule of thumb for English text, used where no request records the
/// complete text to calibrate against, as with every Codex request.
/// <https://help.openai.com/en/articles/4936856-what-are-tokens-and-how-to-count-them>
pub const CODEX_TOKENS_PER_CHARACTER: f64 = 0.25;

/// What a piece is, shared by every revision that produces it.
struct Kind {
    kind: ContextKind,
    name: String,
    control: Option<Control>,
    parent: Option<usize>,
    mcp_server: Option<String>,
}

/// Where a piece's history says it sits in the request.
#[derive(Clone, Copy)]
enum History<'a> {
    /// A component revision, carried when the session's previous request had the same one.
    Revision(&'a str),
    /// Tool output the previous request already held.
    Carried,
    /// Tool output returned since the previous request.
    New,
}

/// A piece as it appears in one request.
struct Placed<'a> {
    /// Index into the interned piece keys.
    key: usize,
    characters: i64,
    /// Tools and the system prompt lead the request in recorded order; everything else rides in messages.
    prefix: bool,
    history: History<'a>,
    /// Images or other input whose tokens characters cannot measure.
    opaque: bool,
    /// Keep the aggregate catalog's placement bounds when allocating its charge to entries.
    extent: Option<i64>,
    /// A tool's output, which any request prices, rather than context only a recorded shape shows.
    output: bool,
}

/// Pieces by key, interned so each request compares indices rather than strings.
#[derive(Default)]
struct Pieces<'a> {
    ids: HashMap<String, usize>,
    kinds: Vec<Kind>,
    /// By component and owning profile set, since a Codex server's switch
    /// depends on the profiles that declare it.
    of: HashMap<(&'a str, usize, String), Vec<Split>>,
    /// The rows a skill invocation counts for, by hashed `skill:<name>` target: one, or for an
    /// OpenCode skill one per switch its profiles take. The scan already resolved a short
    /// name to the synced skill it reached.
    skills: HashMap<String, Vec<usize>>,
    /// Codex members are keyed by path, with name-only members left unswitchable.
    catalog: HashMap<usize, Option<String>>,
    /// The descriptions a component ships, by component and owning profile set, for the
    /// pieces it describes.
    described: HashMap<(&'a str, usize, String), Vec<Described>>,
    /// Descriptions found while splitting the component being interned.
    pending: Vec<Described>,
}

/// A piece, and the description a record ships for it, or None when it ships none.
type Described = (usize, Option<String>);

/// One component's share of a piece: its characters, or None when only its
/// identity is recorded.
type Split = (usize, Option<i64>);

impl Pieces<'_> {
    /// Note the description a component ships for one of its pieces, or that it ships none.
    /// Only a record that would carry one counts: a measured tool definition, a listed
    /// skill or a Codex namespace, not an opaque identity, a Claude deferred-tool name line
    /// or other context.
    fn describe(&mut self, key: usize, component: &Component) {
        let carries = match component.category {
            Category::ToolSchema | Category::McpSchema => component.size.characters.is_some(),
            Category::SkillListing => component.scope == crate::model::Scope::Component,
            Category::McpDiscovery => &*component.provenance == NAMESPACE_DESCRIPTION,
            _ => false,
        };
        if carries {
            self.pending.push((key, component.description.clone()));
        }
    }

    fn intern(
        &mut self,
        key: String,
        kind: ContextKind,
        name: String,
        control: Option<Control>,
    ) -> usize {
        let next = self.kinds.len();
        *self.ids.entry(key).or_insert_with(|| {
            self.kinds.push(Kind {
                kind,
                name,
                control,
                parent: None,
                mcp_server: None,
            });
            next
        })
    }
}

// Claude Code cannot do its basic work without these, so they have no off switch here.
const CORE_TOOLS: [&str; 7] = [
    "Bash",
    "Read",
    "Edit",
    "Write",
    "Skill",
    "ToolSearch",
    "DeferredToolPlaceholder",
];

/// The MCP server whose tools Codex lists as ChatGPT apps, all switched by `features.apps`.
const CODEX_APPS: &str = "codex_apps";

fn deny(rule: String) -> Option<Control> {
    Some(Control {
        path: vec!["permissions".into(), "deny".into()],
        value: ControlValue::Text(rule),
        append: true,
    })
}

fn disable(path: &[&str]) -> Option<Control> {
    Some(Control {
        path: path.iter().map(|p| p.to_string()).collect(),
        value: ControlValue::Bool(false),
        append: false,
    })
}

/// The report name for skills switched together by `syncClaudeAiSkills`.
pub const SYNCED_SKILLS: &str = "claude.ai synced skills";

const SYNCED_NAMESPACE: &str = "anthropic-skills";
const SYNCED_SKILLS_KEY: &str = "setting:syncClaudeAiSkills";

/// The row and setting for one skill listing entry. `skillOverrides` hides a local or
/// bundled skill from the model and keeps `/name` working, but it does not apply to
/// plugin skills, and synced skills only turn off together through `syncClaudeAiSkills`.
/// An MCP server skill is identified by the server recorded in the same session, rather
/// than by the shape of its name, since plugin and added-directory skills may be namespaced.
/// The effect of Claude Code's deny rules on an MCP skill's model-visible listing is unmeasured,
/// so the classified row deliberately has no control or server parent until a switch is proven.
fn skill(member: &str, servers: &[String]) -> (String, String, Option<Control>) {
    if synced_short(member).is_some() {
        return (
            SYNCED_SKILLS_KEY.into(),
            SYNCED_SKILLS.into(),
            disable(&["syncClaudeAiSkills"]),
        );
    }
    let key = format!("skill:{member}");
    if let Some((server, _)) = member.split_once(':') {
        if servers.iter().any(|name| name == server) {
            return (format!("skill:mcp:{server}:{member}"), member.into(), None);
        }
        // Keep a namespaced plugin or added-directory skill separate from an MCP skill with
        // the same display name in another session or settings owner.
        return (format!("skill:unresolved:{member}"), member.into(), None);
    }
    // A plugin's skill, or an added directory's same-named one: no settings key turns
    // off just that skill.
    let control = Control {
        path: vec!["skillOverrides".into(), member.into()],
        value: ControlValue::Text("user-invocable-only".into()),
        append: false,
    };
    (key, member.into(), Some(control))
}

/// The short name of a skill synced from claude.ai, such as `pdf` for `anthropic-skills:pdf`.
pub fn synced_short(name: &str) -> Option<&str> {
    name.strip_prefix(SYNCED_NAMESPACE)?.strip_prefix(':')
}

/// Whether a control hides a skill from the model only, leaving typed uses working.
pub fn typed_only(control: Option<&Control>) -> bool {
    control.is_some_and(|c| c.path.first().is_some_and(|p| p == "skillOverrides"))
}

/// The MCP server a tool belongs to: the text between the first and second `__`.
fn mcp_server(name: &str) -> &str {
    name.split("__").nth(1).unwrap_or(name)
}

/// The setting that owns a Claude tool, grouping a tool family under one switch.
fn tool(name: &str) -> (String, ContextKind, String, Option<Control>) {
    if name.starts_with("mcp__") {
        let server = mcp_server(name);
        return (
            format!("mcp:{server}"),
            ContextKind::McpServer,
            server.to_string(),
            deny(format!("mcp__{server}")),
        );
    }
    // The Artifact tool's helpers (ArtifactComments, ArtifactData) go with it.
    if name.starts_with("Artifact") {
        return (
            "tool:Artifact".into(),
            ContextKind::Tool,
            "Artifact".into(),
            disable(&["enableArtifact"]),
        );
    }
    if name == "Workflow" {
        return (
            "tool:Workflow".into(),
            ContextKind::Tool,
            name.into(),
            disable(&["enableWorkflows"]),
        );
    }
    let control = if CORE_TOOLS.contains(&name) {
        None
    } else {
        deny(name.to_string())
    };
    (
        format!("tool:{name}"),
        ContextKind::Tool,
        name.into(),
        control,
    )
}

/// The config.toml switch that owns a Codex tool. Built-in tools have none; an MCP
/// server has one only where a selected config.toml declares it, since a server
/// a plugin or launcher adds is switched where it is added. Ids that differ only
/// in punctuation expose the same server name, so the piece is keyed by the
/// declaring id. A request copied into several profiles gets a switch only when
/// each of them declares the server under the same single id.
fn codex_tool(name: &str, servers: &[&[String]]) -> (String, ContextKind, String, Option<Control>) {
    let Some(rest) = name.strip_prefix("mcp__") else {
        return (
            format!("codex:tool:{name}"),
            ContextKind::Tool,
            name.into(),
            None,
        );
    };
    let server = rest.split("__").next().unwrap_or(rest);
    let mut key = format!("codex:mcp:{server}");
    let control = if server == CODEX_APPS {
        disable(&["features", "apps"])
    } else {
        let declared: Vec<Vec<&String>> = servers
            .iter()
            .map(|ids| ids.iter().filter(|id| codex_server(id) == server).collect())
            .collect();
        match declared.first().map(Vec::as_slice) {
            Some(&[id]) if declared.iter().all(|d| d[..] == [id]) => {
                key = format!("{key}@{id}");
                disable(&["mcp_servers", id, "enabled"])
            }
            _ => None,
        }
    };
    (key, ContextKind::McpServer, server.into(), control)
}

/// Split one Claude component into the pieces a user can switch separately.
fn pieces(
    component: &Component,
    components: &HashMap<&str, &Component>,
    servers: &[String],
    interned: &mut Pieces<'_>,
) -> Vec<(usize, i64)> {
    let Some(characters) = component.size.characters else {
        return vec![];
    };
    let name = component.name.as_str();
    let mut one = |key: String, kind: ContextKind, name: String, control: Option<Control>| {
        vec![(interned.intern(key, kind, name, control), characters)]
    };
    // An unpaired tool or MCP instructions delta is named by its kind and line, not a
    // tool or server, so no setting switches it; it is still sent with every request.
    if &*component.provenance == UNMAPPED_DELTA && component.category != Category::Agents {
        return one(
            "other:unmapped-delta".into(),
            ContextKind::Other,
            "Unpaired listing changes".into(),
            None,
        );
    }
    match component.category {
        Category::ToolSchema | Category::McpSchema | Category::McpDiscovery => {
            let (key, kind, name, control) = tool(name);
            one(key, kind, name, control)
        }
        Category::SkillListing => {
            let members: Vec<(&Component, i64)> = component
                .members
                .iter()
                .filter_map(|id| {
                    let m = components
                        .get(id.as_str())
                        .expect("listing members are recorded components");
                    Some((*m, m.size.characters?))
                })
                .collect();
            let listed: i64 = members.iter().map(|(_, n)| n).sum();
            let mut result: Vec<(usize, i64)> = members
                .into_iter()
                .map(|(m, n)| {
                    let member = m.name.as_str();
                    let (key, name, control) = skill(member, servers);
                    let id = interned.intern(key, ContextKind::Skill, name, control);
                    if let Some(server) = servers.iter().find(|server| {
                        member
                            .strip_prefix(server.as_str())
                            .is_some_and(|rest| rest.starts_with(':'))
                    }) {
                        interned.kinds[id].mcp_server = Some(server.clone());
                    }
                    // Synced skills share one line, which no one skill's description fits.
                    if synced_short(member).is_none() {
                        interned.describe(id, m);
                    }
                    let keys = interned
                        .skills
                        .entry(identity(&format!("skill:{member}")))
                        .or_default();
                    if !keys.contains(&id) {
                        keys.push(id);
                    }
                    (id, n)
                })
                .collect();
            let framing = interned.intern(
                "other:skill-list".into(),
                ContextKind::Other,
                "Skill list framing".into(),
                None,
            );
            result.push((framing, (characters - listed).max(0)));
            result
        }
        Category::Instructions => one(
            format!("instructions:{name}"),
            ContextKind::Instructions,
            name.into(),
            None,
        ),
        Category::PluginInstructions => {
            let server = crate::mcp::tool_name(name);
            one(
                format!("mcp:{server}"),
                ContextKind::McpServer,
                server.clone(),
                deny(format!("mcp__{server}")),
            )
        }
        Category::Memory => vec![(memory_piece(Harness::Claude, interned), characters)],
        Category::Agents => one(
            "other:agents".into(),
            ContextKind::Other,
            "Subagent list".into(),
            None,
        ),
        // Other attachments are one-off conversation content, not recurring context.
        // A prompt snapshot repeats the system prompt the request shape already gives.
        Category::Other if name == "wire-system" => one(
            "system".into(),
            ContextKind::System,
            "Claude Code system prompt".into(),
            None,
        ),
        Category::Other => vec![],
        // Loaded on use, so they are the cost of using a feature, not of having it on.
        Category::SkillBody | Category::McpResult => vec![],
        category => one(
            format!("other:{}", category.as_str()),
            ContextKind::Other,
            category.as_str().into(),
            None,
        ),
    }
}

/// Split one Codex world-state or provided-tool component into switchable pieces.
fn codex_pieces(
    component: &Component,
    servers: &[&[String]],
    components: &HashMap<&str, &Component>,
    interned: &mut Pieces<'_>,
) -> Vec<Split> {
    let characters = component.size.characters;
    let (key, kind, name, control) = match component.category {
        Category::ToolSchema | Category::McpSchema | Category::McpDiscovery => {
            codex_tool(&component.name, servers)
        }
        Category::SkillListing if characters.is_some() && !component.members.is_empty() => {
            let mut result = vec![];
            let mut listed = 0;
            for member in &component.members {
                let m = components[member.as_str()];
                let n = m
                    .size
                    .characters
                    .expect("rendered catalog members have sizes");
                listed += n;
                let path = m.skill_path.clone();
                let control = path.as_ref().map(|path| Control {
                    path: vec!["skills".into(), "config".into()],
                    value: ControlValue::Skill {
                        path: path.clone(),
                        enabled: false,
                    },
                    append: true,
                });
                let key = interned.intern(
                    format!("codex:skill:{}@{path:?}", m.name),
                    ContextKind::Skill,
                    m.name.clone(),
                    control,
                );
                interned.catalog.insert(key, path);
                interned.describe(key, m);
                result.push((key, Some(n)));
            }
            assert!(
                listed <= characters.unwrap(),
                "entry spans are subsets of their catalog"
            );
            let framing = interned.intern(
                "codex:other:skill-list-framing".into(),
                ContextKind::Other,
                "Skill list framing".into(),
                None,
            );
            result.push((framing, Some(characters.unwrap() - listed)));
            return result;
        }
        Category::SkillListing => (
            "codex:other:skill-list".into(),
            ContextKind::Other,
            "Skill list".into(),
            None,
        ),
        Category::Instructions => (
            "codex:instructions".into(),
            ContextKind::Instructions,
            "AGENTS.md".into(),
            None,
        ),
        Category::ManagedInstructions => (
            "codex:other:managed".into(),
            ContextKind::Other,
            "Managed developer instructions".into(),
            None,
        ),
        Category::Memory => return vec![(memory_piece(Harness::Codex, interned), characters)],
        _ => return vec![],
    };
    vec![(interned.intern(key, kind, name, control), characters)]
}

/// How an OpenCode request's profiles order skill permissions.
#[derive(Clone, Copy)]
enum Rules {
    /// OpenCode 1's `permission` object alone.
    Legacy,
    /// An ordered `permissions` list, where an appended rule wins.
    Ordered,
    /// A rule read after any appended one could allow the skill again.
    Reallowed,
}

/// Split one OpenCode context record into switchable pieces: each instruction file, each
/// listed skill, which its `skill` permission hides, and each Code Mode namespace, which
/// is an MCP server's when a profile's config declares it or T3 gives it.
fn opencode_pieces(
    component: &Component,
    servers: &[&[String]],
    rules: Rules,
    components: &HashMap<&str, &Component>,
    interned: &mut Pieces<'_>,
) -> Vec<Split> {
    let characters = component.size.characters;
    let name = component.name.as_str();
    let (key, kind, name, control) = match component.category {
        Category::Instructions => (
            format!("opencode:instructions:{name}"),
            ContextKind::Instructions,
            name.to_string(),
            None,
        ),
        Category::SkillListing if !component.members.is_empty() => {
            let mut result = vec![];
            let mut listed = 0;
            for member in &component.members {
                let m = components[member.as_str()];
                let n = m.size.characters.unwrap_or(0);
                listed += n;
                // The switch depends on how the request's profiles order permissions, so
                // profiles that differ get rows of their own.
                let (shape, control) = match rules {
                    Rules::Reallowed => ("manual", None),
                    Rules::Ordered => ("rules", Some(crate::opencode::skill_off(&m.name, true))),
                    Rules::Legacy => ("legacy", Some(crate::opencode::skill_off(&m.name, false))),
                };
                let parent = control
                    .as_ref()
                    .and_then(|_| m.name.split_once(':'))
                    .and_then(|(server, _)| {
                        let declared: Vec<Option<crate::opencode::Server>> = servers
                            .iter()
                            .map(|entries| {
                                crate::opencode::declared(entries)
                                    .into_iter()
                                    .find(|s| s.name == server)
                            })
                            .collect();
                        match declared.first() {
                            Some(Some(first))
                                if declared.iter().all(|s| s.as_ref() == Some(first)) =>
                            {
                                let server_control = crate::opencode::server_off(first);
                                let shape = server_control.path.join(".");
                                Some(interned.intern(
                                    format!("opencode:mcp:{server}:{shape}"),
                                    ContextKind::McpServer,
                                    server.into(),
                                    Some(server_control),
                                ))
                            }
                            _ => None,
                        }
                    });
                let expected_control = control.clone();
                let parent_shape = parent.map_or_else(String::new, |parent| {
                    format!(
                        ":parent:{}:{}",
                        interned.kinds[parent].name,
                        interned.kinds[parent]
                            .control
                            .as_ref()
                            .map_or_else(String::new, |control| control.path.join("."))
                    )
                });
                let key = interned.intern(
                    format!("opencode:skill:{shape}{parent_shape}:{}", m.name),
                    ContextKind::Skill,
                    m.name.clone(),
                    control,
                );
                if let Some(parent) = parent {
                    if interned.kinds[key].parent.is_none()
                        && interned.kinds[key].control == expected_control
                    {
                        interned.kinds[key].parent = Some(parent);
                    } else if interned.kinds[key].parent != Some(parent)
                        || interned.kinds[key].control != expected_control
                    {
                        interned.kinds[key].parent = None;
                        interned.kinds[key].control = None;
                    }
                } else if interned.kinds[key].parent.is_some() {
                    interned.kinds[key].parent = None;
                }
                let keys = interned
                    .skills
                    .entry(identity(&format!("opencode-skill:{}", m.name)))
                    .or_default();
                if !keys.contains(&key) {
                    keys.push(key);
                }
                result.push((key, Some(n)));
            }
            let framing = interned.intern(
                "opencode:other:skill-list-framing".into(),
                ContextKind::Other,
                "Skill list framing".into(),
                None,
            );
            result.push((framing, characters.map(|c| (c - listed).max(0))));
            return result;
        }
        Category::McpSchema => {
            // Every profile the request belongs to must declare the server alike to share
            // one switch.
            let declared: Vec<Option<crate::opencode::Server>> = servers
                .iter()
                .map(|entries| {
                    crate::opencode::declared(entries)
                        .into_iter()
                        .find(|s| s.name == name)
                })
                .collect();
            let control = match declared.first() {
                Some(Some(first)) if declared.iter().all(|d| d.as_ref() == Some(first)) => {
                    Some(crate::opencode::server_off(first))
                }
                _ => None,
            };
            if crate::opencode::BUILT_IN.contains(&name) {
                (
                    format!("opencode:tool:{name}"),
                    ContextKind::Tool,
                    format!("{name} tools"),
                    None,
                )
            } else {
                // A server no profile's global config declares alike, such as a project's,
                // has no switch of its own. Each switch is a row of its own.
                let shape = control.as_ref().map_or(String::new(), |c| c.path.join("."));
                (
                    format!("opencode:mcp:{name}:{shape}"),
                    ContextKind::McpServer,
                    name.to_string(),
                    control,
                )
            }
        }
        Category::AppInstructions => (
            format!("opencode:other:{name}"),
            ContextKind::Other,
            name.to_string(),
            None,
        ),
        _ => return vec![],
    };
    vec![(interned.intern(key, kind, name, control), characters)]
}

/// The report name for Claude's auto memory.
pub const CLAUDE_MEMORY: &str = "Auto memory";

/// The report name for Codex's memories.
pub const CODEX_MEMORY: &str = "Codex memories";

/// The piece for everything auto memory adds: its loaded context and the files read back.
fn memory_piece(harness: Harness, interned: &mut Pieces<'_>) -> usize {
    if harness == Harness::Codex {
        interned.intern(
            "codex:memory".into(),
            ContextKind::Memory,
            CODEX_MEMORY.into(),
            disable(&["features", "memories"]),
        )
    } else {
        interned.intern(
            "memory".into(),
            ContextKind::Memory,
            CLAUDE_MEMORY.into(),
            disable(&["autoMemoryEnabled"]),
        )
    }
}

/// The piece for one tool's output, filed under the tool, or its MCP server.
fn output_piece(owner: &str, harness: Harness, interned: &mut Pieces<'_>) -> usize {
    if owner == MEMORY_OUTPUT {
        return memory_piece(harness, interned);
    }
    let prefix = if harness == Harness::Codex {
        "codex:"
    } else {
        ""
    };
    interned.intern(
        format!("{prefix}output:{owner}"),
        ContextKind::ToolOutput,
        owner.into(),
        None,
    )
}

/// Price a schema once at its actual position, crediting its server total too.
fn mcp_detail(component: &Component, parent: usize, interned: &mut Pieces<'_>) -> usize {
    let server = &interned.kinds[parent];
    if server.kind != ContextKind::McpServer {
        return parent;
    }
    let (kind, name, control) = if component.category == Category::McpDiscovery {
        (ContextKind::McpDiscovery, component.name.clone(), None)
    } else if matches!(
        component.category,
        Category::ToolSchema | Category::McpSchema
    ) && let Some((_, tool)) = component
        .name
        .strip_prefix("mcp__")
        .and_then(|n| n.split_once("__"))
        && !tool.is_empty()
    {
        let control = match server.control.as_ref() {
            Some(c) if c.path.first().is_some_and(|p| p == "mcp_servers") => Some(Control {
                path: vec![
                    "mcp_servers".into(),
                    c.path[1].clone(),
                    "disabled_tools".into(),
                ],
                value: ControlValue::Text(tool.into()),
                append: true,
            }),
            Some(c) if c.path.first().is_some_and(|p| p == "permissions") => {
                deny(component.name.clone())
            }
            _ => None,
        };
        (ContextKind::McpTool, component.name.clone(), control)
    } else {
        return parent;
    };
    let key = interned.intern(
        format!("detail:{parent}:{kind:?}:{name}"),
        kind,
        name,
        control,
    );
    interned.kinds[key].parent = Some(parent);
    key
}

/// The previous request of a session, which bounds where its attachments sit in the next one.
struct Prior<'a> {
    input: Option<i64>,
    /// Where the content it carried ends.
    content_end: Option<i64>,
    /// Reply tokens a later turn keeps ahead of new attachments (`Usage::retained_reply`).
    reply: i64,
    /// Reply tokens a same-turn tool result follows (`Usage::same_turn_reply`).
    same_turn: i64,
    keys: HashSet<(&'a str, usize)>,
    /// The tokenizer and the leading tools and system prompt by revision.
    prefix: (String, Vec<&'a Text>),
    results: Option<&'a ResultTotals>,
}

struct Row {
    cost: ContextCost,
    /// Requests and what each priced one cost, by the index of the profiles that recorded them.
    shares: IndexMap<usize, crate::model::ProfileShare>,
    /// What each priced request cost.
    sample: Sample,
    assumptions: IndexSet<String>,
    owner: usize,
    key: usize,
    time: Millis,
    /// By the index of the profiles that recorded it, whether their first shaped request
    /// carried it, so their whole window could have recorded a use. One no source sent
    /// from its first request stays advisory when unused; another source sending it
    /// only sometimes, as native Claude Code does a deferred tool, adds evidence instead.
    from_start: IndexMap<usize, bool>,
    /// For instructions, what each priced request paid for it divided by the lines its own
    /// revision held, so a line is priced at the revision that sent it.
    per_hundred: Sample,
    /// The working directories of an OpenCode line's requests, which decide the project
    /// files that reach it.
    directories: IndexSet<Option<Text>>,
    /// Whether a request carried a revision of these instructions whose size is unknown.
    size_unknown: bool,
}

/// Evidence credited through the same profile and last-used rules for every harness.
struct ObservedUse<'a> {
    profiles: &'a [String],
    time: Millis,
    calls: u64,
    invocation: Option<&'a Invocation>,
    ambiguous: bool,
    fallback: bool,
}

/// Price each piece of context in every selected request that recorded its
/// shape. A piece is charged at the cache state of its position in the prompt:
/// Claude's tools and system prompt lead in recorded order. Message attachments,
/// Codex's context and tool output have no recorded offset, so each takes the
/// latest position its history allows: the end of the session's previous request
/// when that request carried it too, else the end of this request, where newly
/// added content goes.
pub fn context_costs(input: &ContextInput<'_>) -> Vec<ContextCost> {
    let ContextInput { scan, catalog, .. } = *input;
    let calibration: HashMap<&str, f64> = input
        .calibration
        .iter()
        .map(|c| (&*c.cohort, c.tokens_per_character))
        .collect();
    let requests: HashMap<&str, &Request> = input.requests.iter().map(|r| (&*r.id, r)).collect();
    let components: HashMap<&str, &Component> =
        scan.components.iter().map(|c| (&*c.id, c)).collect();
    let mut interned = Pieces::default();
    // A line covers every request whose profiles' switches live in the same settings files,
    // so profiles sharing a file share its lines, and each request counts on one line.
    let files: HashMap<&str, _> = input
        .profiles
        .iter()
        .map(|p| (p.id.as_str(), crate::rows::settings_key(p)))
        .collect();
    let mut sources: IndexSet<Vec<&str>> = IndexSet::default();
    let mut owners: HashMap<(Vec<&Key<String>>, Vec<&str>), usize> = HashMap::default();
    let mut owner_files = vec![];
    let mut owner_profiles: Vec<IndexSet<&str>> = vec![];
    let mut rows: IndexMap<(usize, usize), Row> = IndexMap::default();
    let mut latest_catalogs: HashMap<usize, Vec<&Text>> = HashMap::default();
    // Each line's latest and first shaped request from each set of profiles, since profiles
    // sharing a file can still send different pieces, such as a T3-only MCP server.
    let mut latest: HashMap<(usize, usize), (Millis, Vec<usize>)> = HashMap::default();
    let mut previous: HashMap<&str, Prior<'_>> = HashMap::default();
    // Skill listing revisions available in each Claude session. Invocation attribution uses
    // the latest listing at or before the invocation when a name has separate source rows.
    let mut session_skills: HashMap<Text, HashMap<String, Vec<(Millis, usize)>>> =
        HashMap::default();
    let mut skill_targets: HashMap<usize, String> = HashMap::default();
    let mut first_shaped: HashMap<(usize, usize), &str> = HashMap::default();
    // Each line's requests whose context was recorded, which a restored piece is scaled to.
    let mut shaped_requests: Vec<u64> = vec![];
    // Those by each OpenCode session directory, which a project file's switch reaches.
    let mut shaped_directories: HashMap<(usize, &str), u64> = HashMap::default();
    let mut ordered: Vec<_> = scan
        .requests
        .iter()
        .filter_map(|exposure| Some((exposure, *requests.get(&*exposure.request)?)))
        .collect();
    ordered.sort_by_key(|(_, r)| r.time);
    // A request no selected profile owns, such as a removed T3 instance's, has no setting to change.
    ordered.retain(|(_, r)| r.profiles.iter().any(|p| files.contains_key(p.as_str())));
    // Claude's MCP skills use the server prefix in their names, but plugin and added-directory
    // skills can use the same shape. A server is evidence only when the same session recorded
    // its tools or plugin instruction block. Keep that evidence for the whole session because
    // deferred-tool deltas can remove the server while its existing skill listing remains.
    let mut session_servers: HashMap<Text, IndexSet<String>> = HashMap::default();
    for (exposure, r) in &ordered {
        if r.harness != Harness::Claude {
            continue;
        }
        for id in exposure
            .view
            .components
            .iter()
            .chain(exposure.view.candidates.iter())
        {
            let component = components
                .get(&**id)
                .expect("exposures reference recorded components");
            let server = match component.category {
                Category::ToolSchema | Category::McpSchema | Category::McpDiscovery
                    if component.name.starts_with("mcp__") =>
                {
                    Some(mcp_server(&component.name).to_string())
                }
                Category::PluginInstructions if &*component.provenance != UNMAPPED_DELTA => {
                    Some(crate::mcp::tool_name(&component.name))
                }
                _ => None,
            };
            if let Some(server) = server {
                session_servers
                    .entry(r.session.clone())
                    .or_default()
                    .insert(server);
            }
        }
    }
    // Resolve each request's settings owner before splitting any component. A component id can
    // recur in several sessions, so a namespaced skill is classified from the server evidence
    // recorded in its session rather than from another session.
    let mut request_owners: HashMap<&str, usize> = HashMap::default();
    for (_, r) in &ordered {
        let mut source: Vec<&str> = r
            .profiles
            .iter()
            .map(String::as_str)
            .filter(|p| files.contains_key(p))
            .collect();
        source.sort_unstable();
        let mut keys: Vec<_> = source.iter().map(|p| &files[p]).collect();
        keys.sort_unstable();
        keys.dedup();
        let mut switches: Vec<&str> = vec![];
        if r.harness == Harness::OpenCode {
            let own = input
                .profiles
                .iter()
                .filter(|p| p.harness == Harness::OpenCode && r.profiles.contains(&p.id));
            for p in own {
                switches.extend(p.settings.keys().map(String::as_str));
                switches.extend(p.mcp_servers.iter().map(String::as_str));
            }
            switches.sort_unstable();
            switches.dedup();
        }
        let owner = match owners.get(&(keys.clone(), switches.clone())) {
            Some(&id) => id,
            None => {
                let id = owner_files.len();
                owners.insert((keys.clone(), switches), id);
                owner_files.push(keys);
                owner_profiles.push(IndexSet::default());
                shaped_requests.push(0);
                id
            }
        };
        request_owners.insert(&*r.id, owner);
    }
    // OpenCode's system prompt leads its context pieces at a length it does not record. Its
    // agent and model choose it, so the prompt and the pieces fit in the smallest window any
    // of the session's requests from that agent on that model filled, which bounds it. A
    // request with neither recorded is bounded by its own input.
    let prompt = |r: &Request| -> Option<(Text, Text, Text)> {
        Some((r.session.clone(), r.mode.clone()?, r.model.clone()?))
    };
    let mut smallest: HashMap<(Text, Text, Text), i64> = HashMap::default();
    for (_, r) in &ordered {
        if r.harness == Harness::OpenCode
            && r.source.is_none()
            && let Some(key) = prompt(r)
            && let [part] = r.parts.as_slice()
            && let Some(input) = part.usage.window()
        {
            let n = smallest.entry(key).or_insert(input);
            *n = (*n).min(input);
        }
    }
    for (exposure, r) in ordered {
        let mut source: Vec<&str> = r
            .profiles
            .iter()
            .map(String::as_str)
            .filter(|p| files.contains_key(p))
            .collect();
        source.sort_unstable();
        let owner = request_owners[&*r.id];
        owner_profiles[owner].extend(source.iter().copied());
        let share = sources.insert_full(source).0;
        let view = &exposure.view;
        let codex = r.harness == Harness::Codex;
        // Codex, OpenCode and Antigravity record no request's shape, so nothing is known to
        // lead it.
        let chronological = match r.harness {
            Harness::Claude => false,
            Harness::Codex | Harness::OpenCode | Harness::Antigravity => true,
        };
        // Claude's recorded request shapes are exact. Codex records each change to
        // the context it sends, so its chronological state is what the model saw.
        // OpenCode keeps each session's latest context, taken as every request's.
        // Antigravity records no context, so its requests show none.
        // Any other request still prices its tool output, but cannot say what else it sent.
        let (shown, shaped): (Vec<&Text>, bool) = match (r.harness, view.linkage) {
            (Harness::Claude, Linkage::Wire) => (view.components.iter().collect(), true),
            (Harness::Codex | Harness::OpenCode, Linkage::Chronological) => {
                (view.candidates.iter().collect(), true)
            }
            _ => (vec![], false),
        };
        if shaped {
            first_shaped.entry((owner, share)).or_insert(&*r.id);
            shaped_requests[owner] += 1;
            if r.harness == Harness::OpenCode
                && let Some(cwd) = r.cwd.as_deref()
            {
                *shaped_directories.entry((owner, cwd)).or_default() += 1;
            }
        }
        let first = first_shaped.get(&(owner, share)) == Some(&&*r.id);
        // The pieces at the start of the input: Claude's tools and system prompt. Codex
        // records changes as they are appended. OpenCode renders its context records when
        // a session starts, after its own system prompt, so they lead its messages.
        let leading = match r.harness {
            Harness::Claude => view.prefix,
            Harness::Codex | Harness::Antigravity => 0,
            Harness::OpenCode => shown.len(),
        };
        // The MCP servers each of this request's own Codex profiles declares.
        let servers: Vec<&[String]> = input
            .profiles
            .iter()
            .filter(|p| p.harness == r.harness && r.profiles.contains(&p.id))
            .map(|p| p.mcp_servers.as_slice())
            .collect();
        // How this request's OpenCode profiles order skill permissions, which decides the
        // switch a skill takes.
        let own = || {
            input
                .profiles
                .iter()
                .filter(|p| p.harness == Harness::OpenCode && r.profiles.contains(&p.id))
        };
        let rules = if own().any(|p| p.settings.contains_key(crate::opencode::REALLOWED)) {
            Rules::Reallowed
        } else if own().any(|p| p.settings.contains_key(crate::opencode::RULES)) {
            Rules::Ordered
        } else {
            Rules::Legacy
        };
        let component = |id: &str| {
            *components
                .get(id)
                .expect("exposures reference recorded components")
        };
        let mcp_skill_servers: Vec<String> = session_servers
            .get(&r.session)
            .map(|servers| servers.iter().cloned().collect())
            .unwrap_or_default();
        // Codex names its top-level tools by an opaque identity; a provided
        // schema of the same tool already measures it.
        let measured: HashSet<&str> = shown
            .iter()
            .map(|id| component(id))
            .filter(|c| {
                c.size.characters.is_some()
                    && matches!(c.category, Category::ToolSchema | Category::McpSchema)
            })
            .map(|c| c.name.as_str())
            .collect();
        let mut parts: Vec<Placed<'_>> = vec![];
        for (index, id) in shown.iter().enumerate() {
            let id: &str = id;
            let component = component(id);
            let component_source =
                if r.harness == Harness::Claude && component.category == Category::SkillListing {
                    let mut servers = mcp_skill_servers.clone();
                    servers.sort_unstable();
                    servers.join("\u{1f}")
                } else {
                    String::new()
                };
            if codex
                && component.size.characters.is_none()
                && measured.contains(component.name.as_str())
            {
                continue;
            }
            if !interned
                .of
                .contains_key(&(id, owner, component_source.clone()))
            {
                let mut split = match r.harness {
                    Harness::Codex => codex_pieces(component, &servers, &components, &mut interned),
                    Harness::OpenCode => {
                        opencode_pieces(component, &servers, rules, &components, &mut interned)
                    }
                    Harness::Antigravity => unreachable!("Antigravity records no context"),
                    Harness::Claude => {
                        pieces(component, &components, &mcp_skill_servers, &mut interned)
                            .into_iter()
                            .map(|(key, characters)| (key, Some(characters)))
                            .collect()
                    }
                };
                for (key, _) in &mut split {
                    *key = mcp_detail(component, *key, &mut interned);
                }
                // A tool's description is its own; a Codex namespace's describes its server.
                if let [(key, _)] = split[..] {
                    let key = match component.category {
                        Category::McpDiscovery => interned.kinds[key].parent.unwrap_or(key),
                        _ => key,
                    };
                    interned.describe(key, component);
                }
                let described = std::mem::take(&mut interned.pending);
                interned
                    .described
                    .insert((id, owner, component_source.clone()), described);
                interned
                    .of
                    .insert((id, owner, component_source.clone()), split);
            }
            if r.harness == Harness::Claude && component.category == Category::SkillListing {
                for &(key, _) in &interned.of[&(id, owner, component_source.clone())] {
                    if interned.kinds[key].kind != ContextKind::Skill {
                        continue;
                    }
                    let target = skill_targets
                        .entry(key)
                        .or_insert_with(|| identity(&format!("skill:{}", interned.kinds[key].name)))
                        .clone();
                    let revisions = session_skills
                        .entry(r.session.clone())
                        .or_default()
                        .entry(target)
                        .or_default();
                    if revisions
                        .last()
                        .is_none_or(|(_, previous)| *previous != key)
                    {
                        revisions.push((r.time, key));
                    }
                }
            }
            let prefix = index < leading;
            parts.extend(interned.of[&(id, owner, component_source)].iter().map(
                |&(key, characters)| {
                    Placed {
                        key,
                        characters: characters.unwrap_or(0),
                        prefix,
                        history: History::Revision(id),
                        opaque: characters.is_none(),
                        extent: (codex && component.category == Category::SkillListing)
                            .then_some(component.size.characters)
                            .flatten(),
                        output: false,
                    }
                },
            ));
        }
        let prior_results = previous
            .get(&*r.session)
            .and_then(|p| p.results)
            .filter(|p| {
                exposure
                    .results
                    .as_ref()
                    .is_some_and(|r| r.epoch == p.epoch)
            });
        for (owner_name, characters, opaque) in exposure.results.iter().flat_map(|r| &r.tools) {
            let key = output_piece(owner_name, r.harness, &mut interned);
            let carried = prior_results
                .and_then(|p| p.tools.iter().find(|(t, _, _)| t == owner_name))
                .map_or(0, |(_, n, _)| (*n).min(*characters));
            for (history, characters) in [
                (History::Carried, carried),
                (History::New, characters - carried),
            ] {
                parts.push(Placed {
                    key,
                    characters,
                    prefix: false,
                    history,
                    opaque: *opaque,
                    extent: None,
                    output: true,
                });
            }
        }
        let p = if r.parts.len() == 1 {
            Some(&r.parts[0])
        } else {
            None
        };
        let u = p.map(|p| &p.usage);
        let tokenizer = cohort(r);
        let ratio = calibration
            .get(tokenizer.as_str())
            .copied()
            .or(chronological.then_some(CODEX_TOKENS_PER_CHARACTER));
        let spans = p
            .filter(|_| ratio.is_some())
            .and_then(|p| prefix_spans(catalog, r, p));
        let size = |piece: &Placed<'_>| piece.characters as f64 * ratio.unwrap_or(0.0);
        let total: f64 = parts.iter().map(size).sum();
        // A calibration that overshoots the recorded input cannot place these pieces.
        let end = u.and_then(|u| u.input);
        let placed = spans.filter(|_| end.is_some_and(|end| total <= end as f64));
        let assumptions = p
            .filter(|_| placed.is_some())
            .map_or_else(Vec::new, |p| pricing_assumptions(catalog, r, p));
        let mut unique: Vec<usize> = vec![];
        {
            let mut seen = HashSet::default();
            for piece in &parts {
                for key in std::iter::once(piece.key).chain(interned.kinds[piece.key].parent) {
                    if seen.insert(key) {
                        unique.push(key);
                    }
                }
            }
        }
        for &key in &unique {
            let row = rows.entry((owner, key)).or_insert_with(|| {
                let kind = &interned.kinds[key];
                Row {
                    cost: ContextCost {
                        harness: r.harness,
                        profiles: vec![],
                        kind: kind.kind,
                        name: kind.name.clone(),
                        control: kind.control.clone(),
                        requests: 0,
                        priced: 0,
                        conditional_requests: 0,
                        tier_unknown_requests: 0,
                        assumptions: vec![],
                        tokens: None,
                        cost_usd: Usd::ZERO,
                        estimated_usd: None,
                        margin: None,
                        calls: None,
                        last_used: None,
                        current: false,
                        cost_per_use_usd: None,
                        verdict: None,
                        largest_characters: None,
                        skill: interned
                            .catalog
                            .get(&key)
                            .map(|path| crate::model::CatalogSkill {
                                path: path.clone(),
                                duplicate_entries: 1,
                                ..Default::default()
                            }),
                        mcp_server: kind.mcp_server.clone(),
                        details: vec![],
                        instruction_size: None,
                        hundred_lines: None,
                        description: None,
                        shares: vec![],
                        pretended_requests: None,
                        setting_file: None,
                    },
                    shares: IndexMap::default(),
                    sample: Sample::default(),
                    owner,
                    key,
                    time: Millis::MIN,
                    assumptions: IndexSet::default(),
                    from_start: IndexMap::default(),
                    per_hundred: Sample::default(),
                    directories: IndexSet::default(),
                    size_unknown: false,
                }
            });
            if r.harness == Harness::OpenCode {
                row.directories.insert(r.cwd.clone());
            }
            *row.from_start.entry(share).or_default() |= first;
            row.cost.requests += 1;
            let counts = row.shares.entry(share).or_default();
            counts.requests += 1;
            counts.recorded_requests += u64::from(shaped);
            row.cost.tier_unknown_requests += u64::from(p.is_some_and(|p| conditional_tier(r, p)));
            row.assumptions.extend(assumptions.iter().cloned());
        }
        // The lines of instructions this request carried, by row; None when a revision's
        // size is unknown.
        let mut lines: IndexMap<usize, Option<usize>> = IndexMap::default();
        for piece in &parts {
            if let History::Revision(revision) = piece.history
                && interned.kinds[piece.key].kind == ContextKind::Instructions
            {
                let row = rows.get_mut(&(owner, piece.key)).expect("piece has a row");
                let size = component(revision).instruction_size;
                row.cost.instruction_size = size;
                row.size_unknown |= size.is_none_or(|s| s.lines == 0);
                let here = lines.entry(piece.key).or_insert(Some(0));
                *here = here.zip(size).map(|(n, s)| n + s.lines);
            }
        }
        // Each request's records describe this owner's lines, so the latest request decides:
        // a description any of its records ships, else none.
        let mut described: IndexMap<usize, Option<&String>> = IndexMap::default();
        for id in &shown {
            let component = component(id);
            let source =
                if r.harness == Harness::Claude && component.category == Category::SkillListing {
                    let mut servers = mcp_skill_servers.clone();
                    servers.sort_unstable();
                    servers.join("\u{1f}")
                } else {
                    String::new()
                };
            let records = interned.described.get(&(&***id, owner, source));
            for (key, description) in records.into_iter().flatten() {
                let latest = described.entry(*key).or_default();
                *latest = description.as_ref().or(*latest);
            }
        }
        for (key, description) in described {
            if let Some(row) = rows.get_mut(&(owner, key)) {
                row.cost.description = description.cloned();
            }
        }
        // The leading tools and system prompt by revision, and the tokenizer that
        // counted them: when either changes, the previous input no longer bounds
        // where messages start in this request's tokens.
        let prefix = (tokenizer, shown.iter().take(leading).copied().collect());
        // Claude Code marks the last message for caching, so only a few framing
        // tokens follow a request's cached prefix, unless the pieces measured in
        // it do not fit there. Elsewhere content can run to the end of the input.
        let content_end = u
            .filter(|_| !chronological)
            .and_then(|u| u.cached_prefix())
            .filter(|&cached| cached > 0 && total <= cached as f64)
            .or(end);
        let prior = previous.insert(
            &*r.session,
            Prior {
                input: end,
                content_end,
                reply: u.map_or(0, Usage::retained_reply),
                same_turn: u.map_or(0, Usage::same_turn_reply),
                keys: parts
                    .iter()
                    .filter_map(|x| match x.history {
                        History::Revision(revision) if !x.prefix => Some((revision, x.key)),
                        _ => None,
                    })
                    .collect(),
                prefix: prefix.clone(),
                results: exposure.results.as_deref(),
            },
        );
        if let (Some(slots), Some(end)) = (placed, end) {
            let charge = |start: f64, tokens: f64| {
                let mut cost = 0.0;
                let mut floor = 0.0;
                for &(length, price) in &slots {
                    cost +=
                        0f64.max((floor + length).min(start + tokens) - floor.max(start)) * price;
                    floor += length;
                }
                cost
            };
            // Tools and the system prompt sit at known offsets. An attachment's offset
            // is unknown, but its history bounds it: one the previous request carried
            // lies inside that request's input, and a new one was appended after it.
            // It is priced only when every offset in those bounds pays the same rate.
            let slot = |position: f64| {
                let mut floor = 0.0;
                for (index, (length, _)) in slots.iter().enumerate() {
                    if position < floor + length {
                        return index;
                    }
                    floor += length;
                }
                slots.len() - 1
            };
            let prefix_end: f64 = parts.iter().filter(|x| x.prefix).map(size).sum();
            // How far an unrecorded system prompt may push the leading pieces.
            let slack = (r.harness == Harness::OpenCode).then(|| {
                let bound = prompt(r)
                    .filter(|_| r.source.is_none())
                    .and_then(|key| smallest.get(&key).copied())
                    .unwrap_or(end);
                bound as f64 - prefix_end
            });
            let known = prior
                .as_ref()
                .filter(|prior| prior.prefix == prefix)
                .and_then(|prior| {
                    prior
                        .input
                        .filter(|&input| input <= end)
                        .map(|i| (i, prior))
                });
            // Tokens, cost, whether any part is unpriced, and the cost of tool output.
            let mut charged: IndexMap<usize, (f64, f64, bool, f64)> = IndexMap::default();
            let mut offset = 0.0;
            for piece in &parts {
                let tokens = size(piece);
                let entry = charged.entry(piece.key).or_insert((0.0, 0.0, false, 0.0));
                entry.0 += tokens;
                if piece.opaque {
                    entry.2 = true;
                    continue;
                }
                if piece.prefix {
                    match slack {
                        None => entry.1 += charge(offset, tokens),
                        // Priced only when every start the slack allows pays one rate.
                        Some(slack) => {
                            let first = slot(offset);
                            if slack >= 0.0 && first == slot(offset + slack + tokens - 1e-9) {
                                entry.1 += tokens * slots[first].1;
                            } else {
                                entry.2 = true;
                            }
                        }
                    }
                    offset += tokens;
                    continue;
                }
                if tokens == 0.0 {
                    continue;
                }
                let carried = known.filter(|(_, prior)| match piece.history {
                    History::Revision(revision) => prior.keys.contains(&(revision, piece.key)),
                    History::Carried => true,
                    History::New => false,
                });
                let from = match (known, carried) {
                    // New content follows the previous request and its reply; a new tool
                    // result returns within the caller's turn, after its whole output.
                    (Some((input, prior)), None) => {
                        let reply = if piece.output {
                            prior.same_turn
                        } else {
                            prior.reply
                        };
                        (input + reply) as f64
                    }
                    _ => prefix_end,
                };
                let extent = piece
                    .extent
                    .map_or(tokens, |n| n as f64 * ratio.unwrap_or(0.0));
                let to = match carried {
                    Some((input, prior)) => prior.content_end.unwrap_or(input) as f64,
                    None => content_end.unwrap_or(end) as f64,
                } - extent;
                let first = slot(from);
                if to >= from && first == slot(to + extent - 1e-9) {
                    entry.1 += tokens * slots[first].1;
                    if piece.output {
                        entry.3 += tokens * slots[first].1;
                    }
                } else {
                    entry.2 = true;
                }
            }
            let parents: Vec<_> = charged
                .iter()
                .filter_map(|(&key, &value)| Some((interned.kinds[key].parent?, value)))
                .collect();
            for (parent, (tokens, cost, missing, output)) in parents {
                let entry = charged.entry(parent).or_insert((0.0, 0.0, false, 0.0));
                entry.0 += tokens;
                entry.1 += cost;
                entry.2 |= missing;
                entry.3 += output;
            }
            for (key, (tokens, cost, missing, output)) in charged {
                // A row with any piece of unknown cost in this request stays unpriced
                // for it, so a subtotal is never shown as the whole.
                if missing {
                    continue;
                }
                let row = &mut rows[&(owner, key)];
                let cost = Usd::from_f64(cost);
                row.cost.priced += 1;
                row.cost.cost_usd += cost;
                row.sample.add(cost);
                if let Some(&Some(n)) = lines.get(&key)
                    && n > 0
                {
                    // 100 lines of a shorter revision are all of it.
                    let share = (100.0 / n as f64).min(1.0);
                    row.per_hundred.add(Usd::from_f64(cost.to_f64() * share));
                }
                let counts = row.shares.entry(share).or_default();
                counts.sample.add(cost);
                if shaped {
                    counts.recorded.add(cost);
                    counts.loaded.add(cost - Usd::from_f64(output));
                } else {
                    counts.unrecorded.add(cost);
                }
                if let Some(p) = p {
                    row.cost.conditional_requests += u64::from(conditional_tier(r, p));
                }
                if r.time >= row.time {
                    row.time = r.time;
                    row.cost.tokens = Some(tokens.round() as i64);
                }
            }
        }
        match latest.get(&(owner, share)) {
            _ if !shaped => {}
            Some((time, _)) if r.time < *time => {}
            _ => {
                if codex {
                    latest_catalogs.insert(owner, shown);
                }
                latest.insert((owner, share), (r.time, unique));
            }
        }
    }
    let owner_profiles: Vec<Vec<String>> = owner_profiles
        .into_iter()
        .map(|set| {
            let mut ids: Vec<String> = set.into_iter().map(String::from).collect();
            ids.sort();
            ids
        })
        .collect();
    for row in rows.values_mut() {
        row.cost.profiles = owner_profiles[row.owner].clone();
    }
    // A use counts on each line that shares a settings file with the profiles that recorded
    // it: a copy cannot say which of several profiles made a call, and a line's switch goes
    // in each of its files, so no line offers to turn off what one of its files used. A line
    // none of whose files they reach could not have made it.
    let reaches = |owner: usize, profiles: &[String]| {
        let theirs: HashSet<_> = profiles
            .iter()
            .filter_map(|p| files.get(p.as_str()))
            .collect();
        owner_files[owner].iter().any(|f| theirs.contains(f))
    };
    // Copied histories can leave a call and the requests around it with different
    // profile sets, and a copy cannot say which profile made the call, so it
    // counts for every row of its tool that shares a profile with it.
    let mut families: HashMap<(ContextKind, &str), Vec<usize>> = HashMap::default();
    let mut skill_families: HashMap<usize, Vec<usize>> = HashMap::default();
    for (index, row) in rows.values_mut().enumerate() {
        let kind = row.cost.kind;
        if !matches!(
            kind,
            ContextKind::Tool
                | ContextKind::McpServer
                | ContextKind::McpTool
                | ContextKind::Skill
                | ContextKind::ToolOutput
                | ContextKind::Memory
        ) {
            continue;
        }
        row.cost.calls = Some(0);
        if kind == ContextKind::Skill {
            skill_families.entry(row.key).or_default().push(index);
        } else {
            let name = interned.kinds[row.key].name.as_str();
            families.entry((kind, name)).or_default().push(index);
        }
    }
    let mut targets: HashMap<String, Vec<usize>> = HashMap::default();
    let mut ambiguous_targets = HashSet::default();
    let mut fallback_targets = HashSet::default();
    for (index, row) in rows.values().enumerate() {
        let Some(skill) = &row.cost.skill else {
            continue;
        };
        if let Some(path) = &skill.path {
            targets
                .entry(identity(&format!("skill:{path}")))
                .or_default()
                .push(index);
        } else {
            targets
                .entry(identity(&format!("skill-unresolved:{}", row.cost.name)))
                .or_default()
                .push(index);
        }
        // Without an active catalog, a name is usable only when the matching
        // history has one path identity. Never guess between multiple copies.
        let fallback = identity(&format!("skill:{}", row.cost.name));
        targets.entry(fallback.clone()).or_default().push(index);
        fallback_targets.insert(fallback);
        let ambiguous = identity(&format!("skill-ambiguous:{}", row.cost.name));
        targets.entry(ambiguous.clone()).or_default().push(index);
        ambiguous_targets.insert(ambiguous);
    }
    let mut last: HashMap<usize, Millis> = HashMap::default();
    let mut turns = HashSet::default();
    let mut credit = |indices: Option<&Vec<usize>>, observed: ObservedUse<'_>| {
        let ambiguous = observed.ambiguous
            || (observed.fallback
                && indices
                    .into_iter()
                    .flatten()
                    .filter_map(|&index| {
                        let row = &rows[index];
                        reaches(row.owner, observed.profiles)
                            .then(|| row.cost.skill.as_ref().unwrap().path.as_deref())
                    })
                    .collect::<HashSet<_>>()
                    .len()
                    > 1);
        for &index in indices.into_iter().flatten() {
            if !reaches(rows[index].owner, observed.profiles) {
                continue;
            }
            let c = &mut rows[index].cost;
            let mut calls = observed.calls;
            if let Some(i) = observed.invocation {
                let skill = c.skill.as_mut().unwrap();
                match i.kind {
                    InvocationKind::SkillRequest
                        if i.status == InvocationStatus::Requested && ambiguous =>
                    {
                        skill.ambiguous_requests += 1;
                        continue;
                    }
                    InvocationKind::SkillRequest if i.status == InvocationStatus::Requested => {
                        skill.requested += 1
                    }
                    InvocationKind::SkillLoad if i.status == InvocationStatus::Completed => {
                        skill.loaded += 1
                    }
                    _ => continue,
                }
                // Request/load evidence in one user turn describes one use. With
                // no recorded boundary, coalesce the session's evidence.
                calls = u64::from(turns.insert((index, i.session.clone(), i.turn.clone())));
            }
            *c.calls.as_mut().expect("family rows count calls") += calls;
            let entry = last.entry(index).or_insert(Millis::MIN);
            *entry = (*entry).max(observed.time);
        }
    };
    for c in &scan.tool_calls {
        let family = if c.name.starts_with("mcp__") {
            (ContextKind::McpServer, mcp_server(&c.name))
        } else if c.name.starts_with("Artifact") {
            (ContextKind::Tool, "Artifact")
        } else {
            (ContextKind::Tool, c.name.as_str())
        };
        for family in std::iter::once(family).chain(
            c.name
                .starts_with("mcp__")
                .then_some((ContextKind::McpTool, c.name.as_str())),
        ) {
            credit(
                families.get(&family),
                ObservedUse {
                    profiles: &c.profiles,
                    time: c.last_used,
                    calls: c.calls,
                    invocation: None,
                    ambiguous: false,
                    fallback: false,
                },
            );
        }
    }
    for m in &scan.memory {
        let name = if m.harness == Harness::Codex {
            CODEX_MEMORY
        } else {
            CLAUDE_MEMORY
        };
        credit(
            families.get(&(ContextKind::Memory, name)),
            ObservedUse {
                profiles: &m.profiles,
                time: m.time,
                calls: 1,
                invocation: None,
                ambiguous: false,
                fallback: false,
            },
        );
    }
    let synced_group = identity(&format!("plugin:{SYNCED_NAMESPACE}"));
    let mut gathered: Vec<usize>;
    for i in &scan.invocations {
        let indices = if i.harness == Harness::Codex {
            targets.get(&i.target)
        } else {
            let session_keys = session_skills
                .get(i.session.as_str())
                .and_then(|skills| skills.get(&i.target))
                .and_then(|revisions| {
                    revisions
                        .iter()
                        .filter(|(time, _)| *time <= i.time)
                        .max_by_key(|(time, _)| *time)
                        .or_else(|| revisions.iter().min_by_key(|(time, _)| *time))
                        .map(|(_, key)| std::slice::from_ref(key))
                });
            // A namespace switch also removes uses of unmeasured members.
            let keys: Vec<usize> = if i.group.as_ref() == Some(&synced_group) {
                interned
                    .ids
                    .get(SYNCED_SKILLS_KEY)
                    .into_iter()
                    .copied()
                    .collect()
            } else {
                session_keys
                    .map(|keys| keys.to_vec())
                    .or_else(|| interned.skills.get(&i.target).cloned())
                    .unwrap_or_default()
            };
            // Typed requests still work when only the model listing is hidden.
            let counts = |key: &usize| match i.kind {
                InvocationKind::SkillCall => i.status != InvocationStatus::Reference,
                InvocationKind::SkillRequest => !typed_only(interned.kinds[*key].control.as_ref()),
                _ => false,
            };
            gathered = keys
                .iter()
                .filter(|key| counts(key))
                .flat_map(|key| skill_families.get(key).into_iter().flatten().copied())
                .collect();
            if gathered.is_empty() {
                continue;
            }
            Some(&gathered)
        };
        credit(
            indices,
            ObservedUse {
                profiles: &i.profiles,
                time: i.time,
                calls: 1,
                invocation: (i.harness == Harness::Codex).then_some(i),
                // Claude targets can share a Codex skill's name identity, but only Codex
                // targets resolve through the catalog's ambiguous and fallback rows.
                ambiguous: i.harness == Harness::Codex && ambiguous_targets.contains(&i.target),
                fallback: i.harness == Harness::Codex && fallback_targets.contains(&i.target),
            },
        );
    }
    // Results count as their tool's uses, and the largest one sizes its output cap.
    let mut largest: HashMap<usize, i64> = HashMap::default();
    for t in &scan.tool_results {
        for &index in families
            .get(&(ContextKind::ToolOutput, t.name.as_str()))
            .into_iter()
            .flatten()
        {
            if !reaches(rows[index].owner, &t.profiles) {
                continue;
            }
            let row = &mut rows[index].cost;
            *row.calls.as_mut().expect("family rows count calls") += t.results;
            let entry = largest.entry(index).or_insert(0);
            *entry = (*entry).max(t.largest_characters);
        }
    }
    // A piece is current while the latest request from any of its line's sources carried it.
    let mut current: HashMap<usize, HashSet<usize>> = HashMap::default();
    for ((owner, _), (_, keys)) in latest {
        current.entry(owner).or_default().extend(keys);
    }
    let mut details: HashMap<(usize, usize), Vec<ContextCost>> = HashMap::default();
    // OpenCode MCP skills are part of their server's switch and cost. Their calls also count as
    // uses of that parent, so an otherwise idle server is not recommended off while one of its
    // skills is being used. Claude MCP skills have no measured switch and remain standalone.
    let skill_calls: HashMap<(usize, usize), u64> = rows
        .values()
        .filter_map(|row| {
            (row.cost.kind == ContextKind::Skill)
                .then(|| row.cost.calls.zip(interned.kinds[row.key].parent))
                .flatten()
                .map(|(calls, parent)| ((row.owner, parent), calls))
        })
        .fold(HashMap::default(), |mut calls, (key, n)| {
            *calls.entry(key).or_default() += n;
            calls
        });
    // Claude MCP skill rows stay standalone for pricing, but their observed invocations still
    // count as uses of the classified server. Keep the last use alongside the call count.
    let mut skill_server_uses: HashMap<(usize, String), (u64, Option<Millis>)> = HashMap::default();
    for indices in skill_families.values() {
        for &index in indices {
            let row = &rows[index];
            let Some(server) = row.cost.mcp_server.as_ref() else {
                continue;
            };
            let Some(calls) = row.cost.calls else {
                continue;
            };
            let entry = skill_server_uses
                .entry((row.owner, server.clone()))
                .or_insert((0, None));
            entry.0 += calls;
            if let Some(last) = last.get(&index) {
                entry.1 = Some(entry.1.unwrap_or(Millis::MIN).max(*last));
            }
        }
    }
    // Native MCP completions name the raw server and tool. Model-facing names
    // can be sanitized or shortened and cannot safely supply a deny-list entry.
    let raw_tools: HashSet<(&str, &str)> = scan
        .invocations
        .iter()
        .filter(|i| {
            i.harness == Harness::Codex
                && i.kind == InvocationKind::McpCall
                && i.via == Via::Completion
                && matches!(
                    i.status,
                    InvocationStatus::Completed | InvocationStatus::Failed
                )
        })
        .flat_map(|i| i.profiles.iter().map(|p| (i.target.as_str(), p.as_str())))
        .collect();
    let mut result: Vec<(usize, usize, ContextCost)> = rows
        .into_values()
        .enumerate()
        .filter_map(|(index, row)| {
            let mut c = row.cost;
            c.assumptions = row.assumptions.into_iter().collect();
            c.shares = row
                .shares
                .into_iter()
                .map(|(index, share)| crate::model::ProfileShare {
                    profiles: sources[index].iter().map(|p| p.to_string()).collect(),
                    ..share
                })
                .collect();
            c.current = current
                .get(&row.owner)
                .is_some_and(|keys| keys.contains(&row.key));
            let reset = project_reset(&c, &row.directories, input.profiles);
            if let Some((r, _)) = &reset {
                c.control = Some(r.control.clone());
                c.setting_file = Some(r.file.clone());
            }
            // Under --defaults, policy keeps a feature off whatever the latest request
            // carried, and a feature only the user's files turn off is on, as though every
            // request on its line carried it.
            match default_state(&c, input.profiles) {
                Some(false) => c.current = false,
                Some(true) => {
                    c.current = true;
                    // A project file's switch reaches only the sessions under it.
                    let all = match &reset {
                        Some((_, reached)) => reached
                            .iter()
                            .filter_map(|d| shaped_directories.get(&(row.owner, *d)))
                            .sum(),
                        None => shaped_requests[row.owner],
                    };
                    c.pretended_requests = (all > c.requests).then_some(all);
                }
                None => {}
            }
            c.hundred_lines = (c.kind == ContextKind::Instructions && !row.size_unknown)
                .then(|| row.per_hundred.estimate(c.requests))
                .flatten();
            let estimate = row.sample.estimate(c.requests);
            c.estimated_usd = estimate.map(|e| e.usd);
            c.margin = estimate.and_then(|e| e.margin);
            c.last_used = last.get(&index).copied();
            c.largest_characters = largest.get(&index).copied();
            if c.harness == Harness::Codex
                && c.kind == ContextKind::McpTool
                && let Some(control) = &c.control
                && let ControlValue::Text(tool) = &control.value
            {
                // Profiles that share a file read one declaration, so one proof serves them.
                let raw = identity(&format!("mcp:mcp__{}__{tool}", control.path[1]));
                let proven = |file: &&Key<String>| {
                    c.profiles.iter().any(|p| {
                        files.get(p.as_str()) == Some(*file)
                            && raw_tools.contains(&(raw.as_str(), p.as_str()))
                    })
                };
                if !owner_files[row.owner].iter().all(proven) {
                    c.control = None;
                }
            }
            c.cost_per_use_usd = c
                .estimated_usd
                .zip(c.calls.filter(|&calls| calls > 0))
                .map(|(usd, calls)| usd / calls as f64);
            if c.kind == ContextKind::McpServer {
                c.calls = c.calls.map(|calls| {
                    calls + skill_calls.get(&(row.owner, row.key)).copied().unwrap_or(0)
                });
                if let Some((calls, last)) = skill_server_uses.get(&(row.owner, c.name.clone())) {
                    c.calls = c.calls.map(|own| own + calls).or(Some(*calls));
                    if let Some(last) = last {
                        c.last_used = Some(c.last_used.unwrap_or(Millis::MIN).max(*last));
                    }
                }
                c.cost_per_use_usd = c
                    .estimated_usd
                    .zip(c.calls.filter(|&calls| calls > 0))
                    .map(|(usd, calls)| usd / calls as f64);
            }
            // Auto memory's own check judges it by its reads and writes.
            if let (Some(_), true, Some(usd), Some(calls)) =
                (&c.control, c.current, c.estimated_usd, c.calls)
                && c.tier_unknown_requests == 0
                && c.kind != ContextKind::Memory
            {
                // Codex catalog skill uses are only partly recorded, and a line that could
                // hold a call leaves nonuse unproven.
                let visible = row.from_start.values().any(|&first| first)
                    && c.skill.is_none()
                    && hidden_use(&c, input.snapshots, input.scan, input.profiles).is_none();
                c.verdict = Some(match calls {
                    _ if usd <= 0.0 => Verdict::Keep,
                    0 if visible => Verdict::Off,
                    0 => Verdict::Consider,
                    _ if usd / calls as f64 > input.max_cost_per_use_usd => Verdict::Consider,
                    _ => Verdict::Keep,
                });
            }
            if c.harness == Harness::OpenCode
                && matches!(c.kind, ContextKind::McpServer | ContextKind::Skill)
                && c.profiles.iter().any(|id| {
                    input
                        .profiles
                        .iter()
                        .find(|p| p.id == *id)
                        .is_some_and(|p| {
                            p.unresolved_settings
                                .contains_key(crate::opencode::MANAGED_UNRESOLVED)
                        })
                })
            {
                c.verdict = None;
            }
            if let Some(parent) = interned.kinds[row.key].parent {
                details.entry((row.owner, parent)).or_default().push(c);
                None
            } else {
                Some((row.owner, row.key, c))
            }
        })
        .collect();
    for (owner, key, c) in &mut result {
        c.details = details.remove(&(*owner, *key)).unwrap_or_default();
        c.details.sort_by(|a, b| a.name.cmp(&b.name));
        restore_totals(c);
        if let Some(last) = c.details.iter().filter_map(|d| d.last_used).max() {
            c.last_used = Some(c.last_used.unwrap_or(Millis::MIN).max(last));
        }
        if c.verdict == Some(Verdict::Off) {
            for detail in &mut c.details {
                detail.verdict = None;
            }
        }
    }
    let row_indices: HashMap<_, _> = result
        .iter()
        .enumerate()
        .map(|(index, (owner, key, _))| ((*owner, *key), index))
        .collect();
    let mut result: Vec<_> = result.into_iter().map(|(_, _, c)| c).collect();
    for (owner, shown) in latest_catalogs {
        let mut duplicates: HashMap<&str, Vec<usize>> = HashMap::default();
        for id in shown {
            let c = components[&**id];
            if c.category != Category::SkillListing {
                continue;
            }
            for (member, (key, _)) in c
                .members
                .iter()
                .zip(&interned.of[&(&**id, owner, String::new())])
            {
                duplicates
                    .entry(&components[member.as_str()].name)
                    .or_default()
                    .push(*key);
            }
        }
        for keys in duplicates.into_values().filter(|v| v.len() > 1) {
            let indices: Vec<_> = keys
                .iter()
                .filter_map(|key| row_indices.get(&(owner, *key)).copied())
                .collect();
            // Retain the most-used identifiable copy, breaking ties by listing order.
            let retained = indices
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, i)| result[i].control.is_some())
                .max_by_key(|&(order, i)| (result[i].calls.unwrap_or(0), std::cmp::Reverse(order)))
                .and_then(|(_, i)| result[i].skill.as_ref().unwrap().path.clone());
            for index in indices {
                let c = &mut result[index];
                let skill = c.skill.as_mut().unwrap();
                skill.duplicate_entries = keys.len() as u64;
                skill.retained_path = retained.clone();
                if retained.is_some() && c.control.is_some() && skill.path != retained {
                    c.verdict = Some(Verdict::Off);
                }
            }
        }
    }
    let order = |c: &ContextCost| c.estimated_usd.unwrap_or(-1.0);
    result.sort_by(|a, b| {
        order(b)
            .partial_cmp(&order(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    result
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::exposure::calibrate;
    use crate::model::{
        Exposure, ExposureView, Ids, Invocation, Margin, Scope, Size, TextCoverage, ToolCalls,
        ToolResults, Via,
    };
    use crate::test_support::{make_request, make_snapshot, prices};

    fn ids(values: &[&str]) -> Ids {
        values.iter().map(|v| Text::from(*v)).collect()
    }

    fn component(
        id: &str,
        category: Category,
        name: &str,
        characters: i64,
        members: &[&str],
    ) -> Component {
        Component {
            instruction_size: None,
            size: Size {
                characters: Some(characters),
                fingerprint: id.into(),
            },
            id: id.into(),
            key: format!("{}:{name}", category.as_str()).into(),
            name: name.into(),
            category,
            group: None,
            provenance: "synthetic".into(),
            scope: if members.is_empty() {
                Scope::Component
            } else {
                Scope::Aggregate
            },
            members: members.iter().map(|m| m.to_string()).collect(),
            skill_path: None,
            description: None,
            targets: vec![],
        }
    }

    /// A wire exposure whose complete text has `characters` characters.
    fn exposure(request: &str, components: &[&str], prefix: usize, characters: i64) -> Exposure {
        Exposure {
            request: request.into(),
            view: Arc::new(ExposureView {
                components: ids(components),
                candidates: ids(&[]),
                linkage: Linkage::Wire,
                coverage: TextCoverage::CompleteText,
                references: None,
                complete_characters: Some(characters),
                prefix,
                wire_model: Some("claude-opus-5-5".into()),
            }),
            results: None,
        }
    }

    /// A Claude Opus request with 1h writes and `ordinary` uncached input tokens.
    fn request(id: &str, time: Millis, read: i64, write1h: i64, ordinary: i64) -> Request {
        let mut r = make_request();
        r.id = id.into();
        r.time = time;
        r.parts[0].usage = Usage {
            input: Some(read + write1h + ordinary),
            read: Some(read),
            write: Some(write1h),
            write1h: Some(write1h),
            write5m: Some(0),
            ..r.parts[0].usage
        };
        r
    }

    /// The context rows of `requests`, each of whose profiles is a synthetic one.
    fn costs(scan: &ExposureScan, requests: &[Request], limit: f64) -> Vec<ContextCost> {
        let ids: HashSet<&str> = requests
            .iter()
            .flat_map(|r| r.profiles.iter().map(String::as_str))
            .collect();
        let profiles: Vec<Profile> = ids
            .into_iter()
            .map(|id| crate::test_support::make_profile(id, "/synthetic"))
            .collect();
        costs_of(scan, requests, &profiles, limit)
    }

    fn costs_of(
        scan: &ExposureScan,
        requests: &[Request],
        profiles: &[Profile],
        limit: f64,
    ) -> Vec<ContextCost> {
        context_costs(&ContextInput {
            scan,
            requests,
            calibration: &calibrate(scan, requests),
            profiles,
            catalog: &prices(),
            snapshots: &[],
            max_cost_per_use_usd: limit,
        })
    }

    fn row<'a>(rows: &'a [ContextCost], name: &str) -> &'a ContextCost {
        rows.iter().find(|c| c.name == name).expect(name)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-12 * b.abs().max(1e-6)
    }

    const READ: f64 = 0.2e-6;
    const WRITE1H: f64 = 8e-6;
    const ORDINARY: f64 = 4e-6;

    /// Tools and the system prompt lead the request, then a skill listing in messages.
    fn shaped() -> (ExposureScan, Vec<Request>) {
        let scan = ExposureScan {
            components: vec![
                component("artifact", Category::ToolSchema, "Artifact", 4000, &[]),
                component("bash", Category::ToolSchema, "Bash", 1000, &[]),
                component("docs", Category::McpSchema, "mcp__docs__read", 500, &[]),
                component("system", Category::Other, "wire-system", 2000, &[]),
                component("review", Category::SkillListing, "review", 300, &[]),
                component(
                    "listing",
                    Category::SkillListing,
                    "skills",
                    350,
                    &["review"],
                ),
            ],
            // The pooled calibration is 3000 tokens over 10,000 characters.
            requests: vec![exposure(
                "r1",
                &["artifact", "bash", "docs", "system", "listing"],
                4,
                10_000,
            )],
            tool_calls: vec![
                ToolCalls {
                    name: "Bash".into(),
                    profiles: vec!["profile".into()],
                    calls: 1,
                    last_used: 5,
                },
                ToolCalls {
                    name: "mcp__docs__read".into(),
                    profiles: vec!["profile".into()],
                    calls: 2,
                    last_used: 7,
                },
            ],
            ..ExposureScan::default()
        };
        (scan, vec![request("r1", 1, 2000, 200, 800)])
    }

    #[test]
    fn prefix_pieces_take_their_recorded_cache_position() {
        let (scan, requests) = shaped();
        let rows = costs(&scan, &requests, 1.0);
        // Tools at 0.3 tokens per character: Artifact 1200, Bash 300, docs 150, then
        // the system prompt's 600 span the last 350 cached reads, all 200 1h writes
        // and 50 ordinary input tokens.
        let artifact = row(&rows, "Artifact");
        assert!(close(artifact.cost_usd.to_f64(), 1200.0 * READ));
        assert_eq!(artifact.tokens, Some(1200));
        assert_eq!(artifact.calls, Some(0));
        assert_eq!(artifact.verdict, Some(Verdict::Off));
        let system = row(&rows, "Claude Code system prompt");
        assert!(close(
            system.cost_usd.to_f64(),
            350.0 * READ + 200.0 * WRITE1H + 50.0 * ORDINARY
        ));
        assert_eq!(
            (system.control.as_ref(), system.calls, system.verdict),
            (None, None, None)
        );
        // The listing has no earlier request; past the 2,250-token prefix every
        // possible offset is ordinary input, so it is priced.
        let review = row(&rows, "review");
        assert_eq!(review.kind, ContextKind::Skill);
        assert!(close(review.cost_usd.to_f64(), 90.0 * ORDINARY));
        assert!(close(
            row(&rows, "Skill list framing").cost_usd.to_f64(),
            15.0 * ORDINARY
        ));
        let docs = row(&rows, "docs");
        assert_eq!(
            (docs.kind, docs.calls, docs.last_used),
            (ContextKind::McpServer, Some(2), Some(7))
        );
        let bash = row(&rows, "Bash");
        assert_eq!(
            (bash.control.as_ref(), bash.calls, bash.verdict),
            (None, Some(1), None)
        );
        // Most expensive first.
        assert!(
            rows.windows(2)
                .all(|w| w[0].estimated_usd >= w[1].estimated_usd)
        );
    }

    #[test]
    fn verdicts_turn_off_unused_pieces_and_weigh_used_ones_per_use() {
        let (mut scan, mut requests) = shaped();
        // Never used across the window: off, however little it cost.
        let rows = costs(&scan, &requests, 1.0);
        let artifact = row(&rows, "Artifact");
        assert_eq!(
            (artifact.verdict, artifact.cost_per_use_usd),
            (Some(Verdict::Off), None)
        );
        // Two calls halve the docs server's 150-token read cost.
        let docs = 150.0 * READ / 2.0;
        assert!(close(row(&rows, "docs").cost_per_use_usd.unwrap(), docs));
        assert_eq!(row(&rows, "docs").verdict, Some(Verdict::Keep));
        assert_eq!(row(&rows, "Bash").verdict, None);
        // Used, but above the limit per use: advisory.
        let rows = costs(&scan, &requests, docs / 2.0);
        assert_eq!(row(&rows, "docs").verdict, Some(Verdict::Consider));
        // Unreadable lines that cannot hold a call leave nonuse proven; any that could,
        // or an unfinished line, make it advisory.
        let profiles = [crate::test_support::make_profile("profile", "/synthetic")];
        let artifact_with = |snapshots: &[Snapshot]| {
            let rows = context_costs(&ContextInput {
                scan: &scan,
                requests: &requests,
                calibration: &calibrate(&scan, &requests),
                profiles: &profiles,
                catalog: &prices(),
                snapshots,
                max_cost_per_use_usd: 1.0,
            });
            row(&rows, "Artifact").verdict
        };
        let plain = make_snapshot("profile", &[r#"{"type":"text","text":"x"#], 0);
        assert_eq!(artifact_with(&[plain]), Some(Verdict::Off));
        // A line that names it, as the call records it, even escaped.
        let named = make_snapshot("profile", &[r#"{"name":"\u0041rtifactData"}"#], 0);
        assert_eq!(
            artifact_with(std::slice::from_ref(&named)),
            Some(Verdict::Consider)
        );
        assert_eq!(
            hidden_use(
                &row(&costs(&scan, &requests, 1.0), "Artifact").clone(),
                &[named],
                &scan,
                &[]
            ),
            Some(Hidden::Named)
        );
        // A cut record could hold its call only where a result has no parsed call.
        let cut = make_snapshot("profile", &[r#"{"name":"Artif"#], 1);
        assert_eq!(artifact_with(&[cut]), Some(Verdict::Consider));
        // Another profile's transcripts say nothing about it.
        let other = make_snapshot("other", &[r#"{"name":"Artifact"}"#], 1);
        assert_eq!(
            artifact_with(std::slice::from_ref(&other)),
            Some(Verdict::Off)
        );
        // Unless that profile's switches live in the row's settings file: then its
        // transcripts could hold a use the row counts, though it recorded none of its requests.
        let artifact_row = row(&costs(&scan, &requests, 1.0), "Artifact").clone();
        let shared = [
            crate::test_support::make_profile("profile", "/home/.claude"),
            crate::test_support::make_profile("other", "/home/.claude"),
        ];
        assert_eq!(
            hidden_use(&artifact_row, std::slice::from_ref(&other), &scan, &shared),
            Some(Hidden::Named)
        );
        assert_eq!(
            hidden_use(&artifact_row, &[other], &scan, &shared[..1]),
            None
        );
        let mut unfinished = make_snapshot("profile", &[], 0);
        unfinished.deferred_bytes = 9;
        assert_eq!(artifact_with(&[unfinished]), Some(Verdict::Consider));
        // First sent after the window's first request, so the window cannot rule out a use.
        scan.requests.insert(
            0,
            exposure("r0", &["bash", "docs", "system", "listing"], 3, 6000),
        );
        requests.insert(0, request("r0", 0, 1200, 120, 480));
        let rows = costs(&scan, &requests, 1.0);
        let artifact = row(&rows, "Artifact");
        assert!(artifact.estimated_usd.is_some());
        assert_eq!(artifact.verdict, Some(Verdict::Consider));
        assert_eq!(row(&rows, "docs").verdict, Some(Verdict::Keep));
    }

    /// One token per character: each request's complete text equals its input.
    fn attachments() -> (ExposureScan, Vec<Request>) {
        let scan = ExposureScan {
            components: vec![
                component("tool", Category::ToolSchema, "Search", 1000, &[]),
                component("file", Category::Instructions, "/repo/CLAUDE.md", 500, &[]),
                component(
                    "new",
                    Category::Instructions,
                    "/repo/sub/CLAUDE.md",
                    300,
                    &[],
                ),
            ],
            requests: vec![
                exposure("r1", &["tool", "file"], 1, 1500),
                exposure("r2", &["tool", "file", "new"], 1, 1800),
                exposure("r3", &["tool", "file", "new"], 1, 1800),
            ],
            ..ExposureScan::default()
        };
        let requests = vec![
            // New in the first request: appended after the prefix, inside the 1h writes.
            request("r1", 1, 0, 1500, 0),
            // Carried, so it lies within the previous 1,500 input tokens, all cached reads;
            // the new file follows them, inside the 1h writes.
            request("r2", 2, 1500, 300, 0),
            // Fewer cached reads than the previous input: the carried file could sit
            // in the reads or the writes, so this request leaves it unpriced.
            request("r3", 3, 1200, 600, 0),
        ];
        (scan, requests)
    }

    #[test]
    fn attachments_take_the_latest_position_their_history_allows() {
        let (scan, requests) = attachments();
        let rows = costs(&scan, &requests, 1.0);
        let file = row(&rows, "/repo/CLAUDE.md");
        assert_eq!((file.requests, file.priced), (3, 2));
        assert!(close(
            file.cost_usd.to_f64(),
            500.0 * WRITE1H + 500.0 * READ
        ));
        assert!(close(
            file.estimated_usd.unwrap(),
            file.cost_usd.to_f64() * 3.0 / 2.0
        ));
        // Extrapolated over the unpriced request, with a margin from the two priced ones'
        // spread; one priced request leaves none to measure.
        assert!(matches!(file.margin, Some(Margin::Usd(m)) if m > 0.0));
        let new = row(&rows, "/repo/sub/CLAUDE.md");
        assert_eq!((new.requests, new.priced), (2, 1));
        assert!(close(new.cost_usd.to_f64(), 300.0 * WRITE1H));
        assert_eq!(new.margin, Some(Margin::Unmeasured));
        assert!(file.current && new.current);
        let fixed = row(&rows, "Search");
        assert_eq!((fixed.requests, fixed.priced, fixed.margin), (3, 3, None));
    }

    #[test]
    fn sources_sharing_a_settings_file_share_a_row_and_its_uses() {
        let scan = ExposureScan {
            components: vec![
                component("agent", Category::ToolSchema, "Agent", 1000, &[]),
                component("system", Category::Other, "wire-system", 1000, &[]),
            ],
            requests: ["native", "t3", "work", "copy"]
                .iter()
                .map(|r| exposure(r, &["agent", "system"], 2, 2000))
                .collect(),
            // Only the T3 instance called the tool.
            tool_calls: vec![ToolCalls {
                name: "Agent".into(),
                profiles: vec!["agent".into()],
                calls: 3,
                last_used: 5,
            }],
            ..ExposureScan::default()
        };
        let requests: Vec<Request> = [
            ("native", &["native"][..]),
            ("t3", &["agent"]),
            ("work", &["work"]),
            // Copied into both homes' histories, so either could have made it.
            ("copy", &["native", "work"]),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (id, profiles))| {
            let mut r = request(id, i as Millis + 1, 0, 600, 0);
            r.profiles = profiles.iter().map(|p| p.to_string()).collect();
            r
        })
        .collect();
        let profiles = [
            crate::test_support::make_profile("native", "/synthetic/.claude"),
            crate::test_support::make_t3_profile("agent", "/synthetic/.claude"),
            crate::test_support::make_profile("work", "/synthetic/.claude-work"),
        ];
        let rows = costs_of(&scan, &requests, &profiles, 1.0);
        let agent: Vec<&ContextCost> = rows.iter().filter(|c| c.name == "Agent").collect();
        assert_eq!(agent.len(), 3);
        // Native Claude Code and T3 share ~/.claude's row, so the T3 calls keep it on.
        let shared = agent[0];
        assert_eq!(shared.profiles, ["agent", "native"]);
        assert_eq!((shared.requests, shared.calls), (2, Some(3)));
        assert!(!matches!(
            shared.verdict,
            Some(Verdict::Off | Verdict::Consider)
        ));
        let shares: Vec<(&[String], u64)> = shared
            .shares
            .iter()
            .map(|s| (s.profiles.as_slice(), s.requests))
            .collect();
        assert_eq!(
            shares,
            [
                (&["native".to_string()][..], 1),
                (&["agent".to_string()][..], 1)
            ]
        );
        assert_eq!(
            shared.shares.iter().map(|s| s.sample.sum()).sum::<Usd>(),
            shared.cost_usd
        );
        // A check whose own switch only the T3 instance shares takes only its requests.
        let t3 = shared.shares_within(|p| p.iter().any(|p| p == "agent"));
        assert_eq!(
            t3.iter()
                .map(|s| (s.profiles.clone(), s.requests))
                .collect::<Vec<_>>(),
            [(vec!["agent".to_string()], 1)]
        );
        let whole = shared.shares_within(|p| p.iter().any(|p| p == "agent" || p == "native"));
        assert_eq!((whole.len(), whole[0].requests), (1, 2));
        // Another home's settings file keeps its own row, never credited with those calls.
        let work = agent[1];
        assert_eq!(work.profiles, ["work"]);
        assert_eq!((work.requests, work.calls), (1, Some(0)));
        assert_eq!(work.verdict, Some(Verdict::Off));
        // A copy either home could have made shares ~/.claude, whose calls keep it on too.
        let copy = agent[2];
        assert_eq!(copy.profiles, ["native", "work"]);
        assert_eq!((copy.requests, copy.calls), (1, Some(3)));
        assert_ne!(copy.verdict, Some(Verdict::Off));
    }

    #[test]
    fn one_source_sending_a_piece_from_its_first_request_proves_its_shared_rows_nonuse() {
        let scan = ExposureScan {
            components: vec![
                component("tool", Category::ToolSchema, "EnterWorktree", 1000, &[]),
                component("added", Category::ToolSchema, "Artifact", 1000, &[]),
                component("system", Category::Other, "wire-system", 1000, &[]),
            ],
            requests: vec![
                // Native Claude Code defers the tool, so its first request leaves it out.
                exposure("native-1", &["system"], 1, 1000),
                exposure("t3-1", &["tool", "system"], 2, 2000),
                exposure("native-2", &["tool", "added", "system"], 3, 3000),
                exposure("t3-2", &["tool", "added", "system"], 3, 3000),
            ],
            ..ExposureScan::default()
        };
        // Each its own session, at the same 0.3 tokens per character.
        let requests: Vec<Request> = [
            ("native-1", "native", 300),
            ("t3-1", "agent", 600),
            ("native-2", "native", 900),
            ("t3-2", "agent", 900),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (id, profile, tokens))| {
            let mut r = request(id, i as Millis + 1, 0, tokens, 0);
            r.session = id.into();
            r.profiles = vec![profile.into()].into();
            r
        })
        .collect();
        let profiles = [
            crate::test_support::make_profile("native", "/synthetic/.claude"),
            crate::test_support::make_t3_profile("agent", "/synthetic/.claude"),
        ];
        let rows = costs_of(&scan, &requests, &profiles, 1.0);
        // T3 carried it through its whole history with no call on the row, which proves
        // nonuse whatever native sent first.
        let tool = row(&rows, "EnterWorktree");
        assert_eq!(tool.profiles, ["agent", "native"]);
        assert_eq!((tool.requests, tool.calls), (3, Some(0)));
        assert_eq!(tool.verdict, Some(Verdict::Off));
        // Added to the shared file mid-window, so no source sent it from its first request.
        let added = row(&rows, "Artifact");
        assert_eq!((added.requests, added.calls), (2, Some(0)));
        assert_eq!(added.verdict, Some(Verdict::Consider));
    }

    #[test]
    fn requests_no_selected_profile_owns_price_no_context() {
        let (scan, mut requests) = attachments();
        let profile = crate::test_support::make_profile("profile", "/synthetic");
        requests[0].profiles = vec!["t3:/state:removed".into()].into();
        let rows = costs_of(&scan, &requests, std::slice::from_ref(&profile), 1.0);
        assert_eq!(row(&rows, "/repo/CLAUDE.md").requests, 2);
        assert!(rows.iter().all(|c| c.profiles == ["profile"]));
    }

    fn overshoot() -> (ExposureScan, Vec<Request>) {
        let scan = ExposureScan {
            components: vec![
                component("system", Category::Other, "wire-system", 1800, &[]),
                component("file", Category::Instructions, "/repo/CLAUDE.md", 200, &[]),
            ],
            requests: vec![
                exposure("low", &["system"], 1, 1800),
                exposure("high", &["system", "file"], 1, 1800),
            ],
            ..ExposureScan::default()
        };
        // The pooled ratio puts the low request's pieces above its recorded input.
        let requests = vec![
            request("low", 1, 0, 0, 10),
            request("high", 2, 0, 0, 10_000),
        ];
        (scan, requests)
    }

    #[test]
    fn an_overshooting_calibration_leaves_that_request_unpriced() {
        let (scan, requests) = overshoot();
        let rows = costs(&scan, &requests, 1.0);
        let system = row(&rows, "Claude Code system prompt");
        assert_eq!((system.requests, system.priced), (2, 1));
        // The unpriced request is scaled from the priced one, never counted as free.
        assert_eq!(system.estimated_usd, Some(system.cost_usd.to_f64() * 2.0));
        // The file is new in the high request, after a prior whose input fits.
        assert_eq!(row(&rows, "/repo/CLAUDE.md").priced, 1);
    }

    fn copied() -> (ExposureScan, Vec<Request>) {
        let scan = ExposureScan {
            components: vec![
                component(
                    "artifact",
                    Category::ToolSchema,
                    "ArtifactComments",
                    100,
                    &[],
                ),
                component("review", Category::SkillListing, "review", 100, &[]),
                component(
                    "listing",
                    Category::SkillListing,
                    "skills",
                    100,
                    &["review"],
                ),
                component(
                    "plugin",
                    Category::PluginInstructions,
                    "my plugin/é",
                    100,
                    &[],
                ),
            ],
            requests: vec![
                exposure("r1", &["artifact", "listing", "plugin"], 1, 300),
                exposure("r2", &["listing"], 0, 100),
            ],
            tool_calls: vec![ToolCalls {
                name: "Artifact".into(),
                profiles: vec!["a".into()],
                calls: 3,
                last_used: 9,
            }],
            invocations: [
                (InvocationKind::SkillCall, InvocationStatus::Called, 4),
                (InvocationKind::SkillCall, InvocationStatus::Reference, 5),
                (InvocationKind::SkillRequest, InvocationStatus::Requested, 6),
            ]
            .into_iter()
            .map(|(kind, status, time)| Invocation {
                id: format!("i{time}"),
                target: identity("skill:review"),
                group: None,
                kind,
                status,
                via: Via::Tool,
                session: "session".into(),
                turn: None,
                harness: Harness::Claude,
                time,
                profiles: vec!["b".into()],
            })
            .collect(),
            ..ExposureScan::default()
        };
        let mut r1 = request("r1", 1, 0, 0, 300);
        r1.profiles = vec!["b".into(), "a".into()].into();
        let mut r2 = request("r2", 2, 0, 0, 100);
        r2.profiles = vec!["a".into(), "b".into()].into();
        (scan, vec![r1, r2])
    }

    #[test]
    fn mcp_details_share_placement_without_double_counting_input() {
        let scan = ExposureScan {
            components: vec![
                component("read", Category::McpSchema, "mcp__docs__read", 400, &[]),
                component("write", Category::McpSchema, "mcp__docs__write", 100, &[]),
                component("discovery", Category::McpDiscovery, "mcp__docs", 100, &[]),
            ],
            requests: vec![exposure("r1", &["read", "write", "discovery"], 3, 600)],
            tool_calls: vec![ToolCalls {
                name: "mcp__docs__read".into(),
                profiles: vec!["profile".into()],
                calls: 3,
                last_used: 5,
            }],
            ..ExposureScan::default()
        };
        let requests = [request("r1", 1, 0, 600, 0)];
        let rows = costs(&scan, &requests, 1.0);
        let server = row(&rows, "docs");
        assert_eq!(
            (server.tokens, server.priced, server.calls),
            (Some(600), 1, Some(3))
        );
        assert_eq!(server.details.len(), 3);
        assert!(close(
            server.cost_usd.to_f64(),
            server.details.iter().map(|c| c.cost_usd.to_f64()).sum()
        ));
        let read = row(&server.details, "mcp__docs__read");
        assert_eq!((read.tokens, read.calls), (Some(400), Some(3)));
        assert_eq!(
            control_text(read.control.as_ref().unwrap(), Harness::Claude),
            r#""permissions": {"deny": ["mcp__docs__read"]}"#
        );
        let unused = ExposureScan {
            tool_calls: vec![],
            ..scan.clone()
        };
        let off = costs(&unused, &requests, 1.0);
        let off = row(&off, "docs");
        assert_eq!(off.verdict, Some(Verdict::Off));
        assert!(off.details.iter().all(|d| d.verdict.is_none()));
        assert!(off.details.iter().any(|d| d.control.is_some()));
        let discovery = row(&server.details, "mcp__docs");
        assert_eq!(
            (discovery.kind, discovery.tokens, discovery.calls),
            (ContextKind::McpDiscovery, Some(100), None)
        );
    }

    #[test]
    fn opencode_mcp_skills_share_their_server_switch() {
        let member = component(
            "skill-member",
            Category::SkillListing,
            "docs:deploy",
            100,
            &[],
        );
        let listing = component(
            "listing",
            Category::SkillListing,
            "skills",
            100,
            &["skill-member"],
        );
        let mut components = HashMap::default();
        components.insert(&*member.id, &member);
        let entries = vec![r#"["mcp","docs"]"#.to_string()];
        let servers = vec![entries.as_slice()];
        let mut interned = Pieces::default();
        let parts = opencode_pieces(
            &listing,
            &servers,
            Rules::Legacy,
            &components,
            &mut interned,
        );
        let skill = parts
            .iter()
            .map(|(key, _)| *key)
            .find(|key| interned.kinds[*key].kind == ContextKind::Skill)
            .expect("OpenCode skill");
        let parent = interned.kinds[skill].parent.expect("server parent");
        assert_eq!(interned.kinds[parent].kind, ContextKind::McpServer);
        assert_eq!(interned.kinds[parent].name, "docs");
        assert!(crate::defaults::covers(
            interned.kinds[parent].control.as_ref().unwrap(),
            interned.kinds[skill].control.as_ref().unwrap()
        ));

        // A second owner with the same skill name but no matching declaration keeps its own
        // permission control and cannot clear the first owner's server parent.
        let mut second = Pieces::default();
        let first = opencode_pieces(&listing, &servers, Rules::Legacy, &components, &mut second);
        let no_server: Vec<&[String]> = vec![];
        let unowned = opencode_pieces(
            &listing,
            &no_server,
            Rules::Legacy,
            &components,
            &mut second,
        );
        let first_skill = first
            .iter()
            .find(|(key, _)| second.kinds[*key].kind == ContextKind::Skill)
            .map(|(key, _)| *key)
            .unwrap();
        let unowned_skill = unowned
            .iter()
            .find(|(key, _)| second.kinds[*key].kind == ContextKind::Skill)
            .map(|(key, _)| *key)
            .unwrap();
        assert_ne!(first_skill, unowned_skill);
        assert!(second.kinds[first_skill].parent.is_some());
        assert!(second.kinds[unowned_skill].parent.is_none());
        assert!(second.kinds[unowned_skill].control.is_some());
    }

    #[test]
    fn codex_tool_controls_require_an_unambiguous_server_id() {
        let schema = component(
            "schema",
            Category::McpSchema,
            "mcp__docs_server__read",
            400,
            &[],
        );
        for (declared, expected) in [
            (vec![vec!["docs-server".to_string()]], Some("docs-server")),
            (
                vec![vec!["docs-server".to_string(), "docs_server".to_string()]],
                None,
            ),
            (
                vec![
                    vec!["docs-server".to_string()],
                    vec!["docs_server".to_string()],
                ],
                None,
            ),
        ] {
            let servers: Vec<&[String]> = declared.iter().map(Vec::as_slice).collect();
            let mut interned = Pieces::default();
            let parts = codex_pieces(&schema, &servers, &HashMap::default(), &mut interned);
            let key = mcp_detail(&schema, parts[0].0, &mut interned);
            let tool = &interned.kinds[key];
            assert_eq!(tool.kind, ContextKind::McpTool);
            assert_eq!(
                tool.control
                    .as_ref()
                    .map(|c| control_text(c, Harness::Codex)),
                expected.map(|id| format!("mcp_servers.{id}.disabled_tools = [\"read\"]"))
            );
        }
        // Discovery with the same exposed name must not consume the schema's identity.
        let mut interned = Pieces::default();
        let (key, kind, name, control) = tool(&schema.name);
        let parent = interned.intern(key, kind, name, control);
        let mut discovery = schema.clone();
        discovery.category = Category::McpDiscovery;
        let found = mcp_detail(&discovery, parent, &mut interned);
        let loaded = mcp_detail(&schema, parent, &mut interned);
        assert_ne!(found, loaded);
        assert_eq!(interned.kinds[found].kind, ContextKind::McpDiscovery);
        assert_eq!(interned.kinds[loaded].kind, ContextKind::McpTool);
    }

    #[test]
    fn codex_blocks_require_native_raw_tool_identity() {
        for (exposed, raw, status) in [
            ("read", Some("read"), InvocationStatus::Completed),
            ("read", Some("read"), InvocationStatus::Failed),
            ("read", None, InvocationStatus::Completed),
            ("read_file", Some("read-file"), InvocationStatus::Completed),
            ("read_file", Some("read.file"), InvocationStatus::Completed),
        ] {
            let mut scan = ExposureScan {
                components: vec![component(
                    "schema",
                    Category::McpSchema,
                    &format!("mcp__docs_server__{exposed}"),
                    400,
                    &[],
                )],
                requests: vec![Exposure {
                    request: "r1".into(),
                    view: Arc::new(ExposureView {
                        components: ids(&[]),
                        candidates: ids(&["schema"]),
                        linkage: Linkage::Chronological,
                        ..(*exposure("r1", &[], 0, 0).view).clone()
                    }),
                    results: None,
                }],
                // A used tool keeps its own verdict, rather than one an unused server's off covers.
                tool_calls: vec![ToolCalls {
                    name: format!("mcp__docs_server__{exposed}"),
                    profiles: vec!["profile".into()],
                    calls: 1,
                    last_used: 2,
                }],
                ..ExposureScan::default()
            };
            if let Some(raw) = raw {
                let mut invocation = skill_use(InvocationKind::McpCall, "unused", 2);
                invocation.harness = Harness::Codex;
                invocation.via = Via::Completion;
                invocation.status = status;
                invocation.target = identity(&format!("mcp:mcp__docs-server__{raw}"));
                scan.invocations.push(invocation);
            }
            let mut r = make_request();
            r.id = "r1".into();
            r.harness = Harness::Codex;
            r.provider = Some("openai".into());
            r.model = Some("gpt-5.4".into());
            r.api = crate::model::Api::Responses;
            r.parts[0].model = r.model.clone();
            r.parts[0].tier = Some("standard".into());
            r.parts[0].usage = Usage {
                input: Some(4000),
                read: Some(0),
                write: None,
                write5m: None,
                write1h: None,
                ..r.parts[0].usage
            };
            let mut profile = crate::test_support::make_profile("profile", "/codex");
            profile.harness = Harness::Codex;
            profile.mcp_servers = vec!["docs-server".into()];
            for conditional in [false, true] {
                if conditional {
                    r.parts[0].tier = None;
                    r.parts[0].speed = None;
                }
                let costs = costs_of(
                    &scan,
                    std::slice::from_ref(&r),
                    std::slice::from_ref(&profile),
                    1.0,
                );
                let server = &costs[0];
                let tool = &server.details[0];
                assert_eq!(tool.control.is_some(), raw == Some(exposed));
                assert_eq!(tool.verdict.is_some(), raw == Some(exposed) && !conditional);
                for row in [server, tool] {
                    assert!(row.estimated_usd.is_some());
                    assert_eq!(row.conditional_requests, u64::from(conditional));
                    assert_eq!(row.tier_unknown_requests, u64::from(conditional));
                    if conditional {
                        assert_eq!(row.verdict, None);
                        assert!(!row.assumptions.is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn descriptions_follow_each_owners_latest_revision() {
        let tool = |id: &str, description: Option<&str>| {
            let mut c = component(id, Category::ToolSchema, "Mystery", 1000, &[]);
            c.description = description.map(str::to_string);
            c
        };
        // An opaque identity of the same tool records no text, so it says nothing either way.
        let mut opaque = tool("opaque", None);
        opaque.size.characters = None;
        // Nor does a Claude deferred-tool line, which names the tool without describing it.
        let line = component("line", Category::McpDiscovery, "Mystery", 10, &[]);
        let scan = ExposureScan {
            components: vec![
                tool("a", Some("First.")),
                tool("b", Some("Second.")),
                tool("bare", None),
                opaque,
                line,
            ],
            requests: [
                // Native sends A, then B, then A again; work sends only B.
                ("n1", "a"),
                ("n2", "b"),
                ("n3", "a"),
                ("w1", "b"),
                // A later revision that ships no description has none.
                ("b1", "a"),
                ("b2", "bare"),
                ("o1", "a"),
                ("o2", "opaque"),
                ("d1", "a"),
                ("d2", "line"),
            ]
            .iter()
            .map(|(r, c)| exposure(r, &[c], 1, 1000))
            .collect(),
            ..ExposureScan::default()
        };
        let homes = [
            ("n", "native"),
            ("w", "work"),
            ("b", "bare"),
            ("o", "opaque"),
            ("d", "deferred"),
        ];
        let requests: Vec<Request> = scan
            .requests
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let mut r = request(&e.request, i as Millis + 1, 0, 600, 0);
                let home = homes
                    .iter()
                    .find(|(p, _)| e.request.starts_with(p))
                    .unwrap();
                r.profiles = vec![home.1.to_string()].into();
                r
            })
            .collect();
        let profiles = homes.map(|(_, home)| {
            crate::test_support::make_profile(home, &format!("/synthetic/.claude-{home}"))
        });
        let rows = costs_of(&scan, &requests, &profiles, 1.0);
        let mut described: Vec<(&str, Option<&str>)> = rows
            .iter()
            .filter(|c| c.name == "Mystery")
            .map(|c| (c.profiles[0].as_str(), c.description.as_deref()))
            .collect();
        described.sort_unstable();
        assert_eq!(
            described,
            [
                ("bare", None),
                ("deferred", Some("First.")),
                ("native", Some("First.")),
                ("opaque", Some("First.")),
                ("work", Some("Second.")),
            ]
        );
    }

    #[test]
    fn instruction_sizes_follow_the_recorded_revision() {
        let mut claude = component(
            "claude",
            Category::Instructions,
            "/repo/CLAUDE.md",
            200,
            &[],
        );
        claude.instruction_size = Some(crate::model::InstructionSize {
            bytes: 401,
            lines: 200,
        });
        let scan = ExposureScan {
            components: vec![claude],
            requests: vec![exposure("r1", &["claude"], 0, 300)],
            ..ExposureScan::default()
        };
        let rows = costs(&scan, &[request("r1", 1, 0, 300, 0)], 1.0);
        let c = row(&rows, "/repo/CLAUDE.md");
        assert_eq!(
            c.instruction_size,
            Some(crate::model::InstructionSize {
                bytes: 401,
                lines: 200
            })
        );
        let whole = c.estimated_usd.unwrap();
        assert!(whole > 0.0);
        assert!((c.hundred_lines.unwrap().usd - whole / 2.0).abs() < 1e-12);
        // Shortened to 50 lines for a second request: the latest size is shown, and 100
        // lines are priced at each request's own revision, at most all of it, not over the
        // latest length.
        let mut shorter = component(
            "shorter",
            Category::Instructions,
            "/repo/CLAUDE.md",
            100,
            &[],
        );
        shorter.instruction_size = Some(crate::model::InstructionSize {
            bytes: 201,
            lines: 50,
        });
        let scan = ExposureScan {
            components: vec![scan.components[0].clone(), shorter],
            requests: vec![
                exposure("r1", &["claude"], 1, 300),
                exposure("r2", &["shorter"], 1, 300),
            ],
            ..ExposureScan::default()
        };
        // The second request reads its prefix from the cache, so it pays another rate.
        let requests = [request("r1", 1, 0, 300, 0), request("r2", 2, 300, 0, 0)];
        let rows = costs(&scan, &requests, 1.0);
        let c = row(&rows, "/repo/CLAUDE.md");
        assert_eq!(c.instruction_size.map(|s| s.lines), Some(50));
        assert_eq!(c.priced, 2);
        // The first request costs what it did alone; the second the rest.
        let total = c.estimated_usd.unwrap();
        let second = total - whole;
        let hundred = c.hundred_lines.unwrap().usd;
        assert!(
            (hundred - (whole / 2.0 + second)).abs() < 1e-12,
            "{hundred} {whole} {second}"
        );
        // Neither the mean length nor the latest one prices it so, and it never exceeds
        // the whole file.
        assert!(
            (hundred - total * 100.0 / 125.0).abs() > 1e-9,
            "{hundred} {total}"
        );
        assert!(hundred < total, "{hundred} {total}");
        // A revision whose size was not recorded leaves a line unpriced.
        let mut scan = scan;
        scan.components[1].instruction_size = None;
        let c = row(&costs(&scan, &requests, 1.0), "/repo/CLAUDE.md").clone();
        assert_eq!(c.hundred_lines, None);
    }

    #[test]
    fn copied_calls_and_model_skill_calls_count_as_uses() {
        let (scan, requests) = copied();
        let rows = costs(&scan, &requests, 1.0);
        // The copied call names only profile a, and still counts for the shared row.
        let artifact = row(&rows, "Artifact");
        assert_eq!(artifact.profiles, ["a", "b"]);
        assert_eq!((artifact.calls, artifact.last_used), (Some(3), Some(9)));
        assert_eq!(
            control_text(artifact.control.as_ref().unwrap(), Harness::Claude),
            r#""enableArtifact": false"#
        );
        // Only the model's own call counts; references and typed requests do not.
        let review = row(&rows, "review");
        assert_eq!((review.calls, review.last_used), (Some(1), Some(4)));
        assert!(review.current);
        // Each UTF-16 unit outside the server-name set becomes one underscore.
        let plugin = row(&rows, "my_plugin__");
        assert_eq!(plugin.kind, ContextKind::McpServer);
        // The latest request dropped the tool and plugin, so neither gets a verdict.
        assert!(!artifact.current && artifact.verdict.is_none());
        assert!(!plugin.current);
    }

    #[test]
    fn claude_skill_uses_ignore_a_codex_skill_of_the_same_name() {
        let (mut scan, mut requests) = copied();
        let mut skill = component("codex-review", Category::SkillListing, "review", 50, &[]);
        skill.skill_path = Some("/skills/review/SKILL.md".into());
        scan.components.extend([
            skill,
            component(
                "codex-listing",
                Category::SkillListing,
                "skills",
                100,
                &["codex-review"],
            ),
        ]);
        let mut e = exposure("r3", &[], 0, 100);
        let view = Arc::make_mut(&mut e.view);
        view.candidates = ids(&["codex-listing"]);
        view.linkage = Linkage::Chronological;
        scan.requests.push(e);
        let mut r3 = request("r3", 3, 0, 0, 100);
        r3.harness = Harness::Codex;
        r3.profiles = vec!["b".into()].into();
        requests.push(r3);
        let rows = costs(&scan, &requests, 1.0);
        let claude = rows
            .iter()
            .find(|c| c.name == "review" && c.skill.is_none())
            .unwrap();
        assert_eq!(claude.calls, Some(1));
    }

    /// Tool output a conversation holds, as `(tool, characters, opaque)`.
    fn held(epoch: u64, tools: &[(&str, i64, bool)]) -> Option<Arc<ResultTotals>> {
        Some(Arc::new(ResultTotals {
            epoch,
            tools: tools.iter().map(|&(t, n, o)| (t.into(), n, o)).collect(),
        }))
    }

    #[test]
    fn tool_output_is_carried_until_compaction() {
        // One token per character: each request's complete text equals its input.
        let mut exposures = vec![
            exposure("r1", &[], 0, 1500),
            exposure("r2", &[], 0, 1810),
            exposure("r3", &[], 0, 500),
            exposure("r4", &[], 0, 600),
        ];
        let results = [
            held(1, &[("Bash", 1000, false)]),
            // 1,000 carried characters, then 300 new ones.
            held(1, &[("Bash", 1300, false)]),
            // A compaction started a new conversation.
            held(2, &[("Bash", 200, false)]),
            held(2, &[("Bash", 200, false), ("Read", 100, true)]),
        ];
        for (e, r) in exposures.iter_mut().zip(results) {
            e.results = r;
        }
        let scan = ExposureScan {
            requests: exposures,
            tool_results: vec![ToolResults {
                name: "Bash".into(),
                profiles: vec!["profile".into()],
                results: 3,
                largest_characters: 1000,
            }],
            ..ExposureScan::default()
        };
        let requests = vec![
            // New output follows the empty prefix, all inside the 1h writes.
            request("r1", 1, 0, 1500, 0),
            // Carried output lies within the previous 1,500 tokens, all cached reads;
            // the new output follows them and r1's 10-token reply, inside the 1h writes.
            request("r2", 2, 1500, 310, 0),
            // After a compaction the previous input no longer bounds anything, but
            // every position is ordinary input.
            request("r3", 3, 0, 0, 500),
            // An image has no measurable size, so Read stays unpriced.
            request("r4", 4, 500, 0, 100),
        ];
        let rows = costs(&scan, &requests, 1.0);
        let bash = row(&rows, "Bash");
        assert_eq!(bash.kind, ContextKind::ToolOutput);
        assert_eq!((bash.requests, bash.priced), (4, 4));
        assert!(close(
            bash.cost_usd.to_f64(),
            1000.0 * WRITE1H + (1000.0 * READ + 300.0 * WRITE1H) + 200.0 * ORDINARY + 200.0 * READ
        ));
        assert_eq!(
            (bash.calls, bash.largest_characters, bash.verdict),
            (Some(3), Some(1000), None)
        );
        let read = row(&rows, "Read");
        assert_eq!(
            (read.requests, read.priced, read.estimated_usd),
            (1, 0, None)
        );
    }

    #[test]
    fn a_new_claude_tool_result_follows_its_callers_whole_reply() {
        // One token per character. The caller's 100 output tokens (Claude counts no
        // reasoning apart) stay in the next prompt, so the new 300 sit at 1,600 to
        // 1,900, wholly in the 1h writes; after the input alone they would straddle
        // the cached reads and stay unpriced.
        let mut exposures = vec![exposure("r1", &[], 0, 1500), exposure("r2", &[], 0, 1900)];
        exposures[0].results = held(1, &[("Bash", 1000, false)]);
        exposures[1].results = held(1, &[("Bash", 1300, false)]);
        let scan = ExposureScan {
            requests: exposures,
            ..ExposureScan::default()
        };
        let mut caller = request("r1", 1, 0, 1500, 0);
        caller.parts[0].usage.output = Some(100);
        let requests = vec![caller, request("r2", 2, 1600, 300, 0)];
        let bash = row(&costs(&scan, &requests, 1.0), "Bash").clone();
        assert_eq!((bash.requests, bash.priced), (2, 2), "{bash:?}");
        assert!(close(
            bash.cost_usd.to_f64(),
            1000.0 * WRITE1H + 1000.0 * READ + 300.0 * WRITE1H
        ));
    }

    #[test]
    fn a_new_codex_tool_result_follows_its_callers_reasoning() {
        // A quarter token per character: 300 tokens of new output. The caller's 100
        // output tokens, 60 of them in-turn reasoning, stay in the next prompt, so the
        // result starts at 1,100, past the 1,080 cached reads. Output less reasoning
        // would start it at 1,040, straddling the reads and leaving it unpriced.
        let mut result = chronological("r2", &[]);
        result.results = held(1, &[("exec", 1200, false)]);
        let scan = ExposureScan {
            requests: vec![chronological("r1", &[]), result],
            ..ExposureScan::default()
        };
        let at = |id, time, input, read| Request {
            time,
            ..codex(id, "gpt-6.1-sol", input, read, Some(0))
        };
        let requests = [at("r1", 1, 1000, 0), at("r2", 2, 1500, 1080)];
        let exec = row(&costs(&scan, &requests, 1.0), "exec").clone();
        assert_eq!((exec.requests, exec.priced), (1, 1), "{exec:?}");
        assert!(close(exec.cost_usd.to_f64(), 300.0 * 2e-6));
    }

    /// A standard-tier Codex request on `model` that read `read` of its `input` tokens.
    fn codex(id: &str, model: &str, input: i64, read: i64, write: Option<i64>) -> Request {
        let mut r = make_request();
        r.id = id.into();
        r.harness = Harness::Codex;
        r.provider = Some("openai".into());
        r.model = Some(model.into());
        r.api = crate::model::Api::Responses;
        r.parts[0].model = r.model.clone();
        r.parts[0].tier = Some("standard".into());
        r.parts[0].usage = Usage {
            input: Some(input),
            output: Some(100),
            read: Some(read),
            write,
            write5m: None,
            write1h: None,
            reasoning: Some(60),
            ..r.parts[0].usage
        };
        r
    }

    /// A request whose exposure is linked only by time, with `state` as its candidates.
    fn chronological(id: &str, state: &[&str]) -> Exposure {
        Exposure {
            view: Arc::new(ExposureView {
                components: ids(&[]),
                candidates: ids(state),
                linkage: Linkage::Chronological,
                coverage: TextCoverage::Partial,
                complete_characters: None,
                prefix: 0,
                wire_model: None,
                ..(*exposure(id, &[], 0, 0).view).clone()
            }),
            ..exposure(id, &[], 0, 0)
        }
    }

    #[test]
    fn codex_context_uses_config_switches() {
        let state = ["apps", "docs", "agents", "skills"];
        let scan = ExposureScan {
            components: vec![
                component(
                    "apps",
                    Category::McpDiscovery,
                    "mcp__codex_apps__github",
                    400,
                    &[],
                ),
                component("docs", Category::McpDiscovery, "mcp__docs_server", 800, &[]),
                component("agents", Category::Instructions, "agents_md", 2000, &[]),
                component("skills", Category::SkillListing, "host_skills", 4000, &[]),
            ],
            requests: vec![chronological("r1", &state), chronological("r2", &state)],
            tool_calls: vec![ToolCalls {
                name: "mcp__codex_apps__github.fetch".into(),
                profiles: vec!["profile".into()],
                calls: 2,
                last_used: 5,
            }],
            ..ExposureScan::default()
        };
        let mut profile = crate::test_support::make_profile("profile", "/codex");
        profile.harness = Harness::Codex;
        profile.mcp_servers = vec!["docs-server".into(), "unused".into()];
        let at = |id, time, input, read| Request {
            time,
            ..codex(id, "gpt-6.1-sol", input, read, Some(0))
        };
        let requests = [at("r1", 1, 4000, 0), at("r2", 2, 5000, 4100)];
        let rows = costs_of(&scan, &requests, std::slice::from_ref(&profile), 1.0);
        // A quarter token per character. The first request read nothing from cache;
        // the second read past everything the first one sent.
        let (input, read) = (2e-6, 0.1e-6);
        let apps = row(&rows, "codex_apps");
        assert_eq!(
            (apps.harness, apps.kind),
            (Harness::Codex, ContextKind::McpServer)
        );
        assert!(close(apps.cost_usd.to_f64(), 100.0 * input + 100.0 * read));
        assert_eq!(
            control_text(apps.control.as_ref().unwrap(), Harness::Codex),
            "features.apps = false"
        );
        assert_eq!((apps.calls, apps.verdict), (Some(2), Some(Verdict::Keep)));
        // The model sees `docs-server` as `docs_server`.
        let docs = row(&rows, "docs_server");
        assert_eq!(
            control_text(docs.control.as_ref().unwrap(), Harness::Codex),
            "mcp_servers.docs-server.enabled = false"
        );
        assert_eq!(docs.verdict, Some(Verdict::Off));
        let agents = row(&rows, "AGENTS.md");
        assert_eq!(
            (agents.kind, agents.control.as_ref()),
            (ContextKind::Instructions, None)
        );
        assert!(close(
            agents.cost_usd.to_f64(),
            500.0 * input + 500.0 * read
        ));
        // A catalog without parsed member spans remains one piece with no per-skill control.
        assert_eq!(row(&rows, "Skill list").control, None);
        assert!(rows.iter().all(|c| c.kind != ContextKind::Skill));
        for mode in ["conditional", "unsupported", "conflicting", "multipart"] {
            let mut requests = requests.clone();
            if mode == "multipart" {
                let mut summary = requests[1].parts[0].clone();
                summary.kind = crate::model::PartKind::Compaction;
                summary.tier = None;
                requests[1].parts.push(summary);
            } else if mode != "conflicting" {
                requests[1].parts[0].tier = None;
            } else {
                requests[1]
                    .issues
                    .push("conflicting effective service tiers".into());
            }
            requests[1].parts[0].speed = None;
            if mode == "unsupported" {
                requests[1].requested_speed = Some(crate::model::RequestedSpeed {
                    tier: Some("flex".into()),
                    speed: None,
                });
            }
            let rows = costs_of(&scan, &requests, std::slice::from_ref(&profile), 1.0);
            let apps = row(&rows, "codex_apps");
            assert_eq!(apps.priced, if mode == "conditional" { 2 } else { 1 });
            assert_eq!(apps.conditional_requests, u64::from(mode == "conditional"));
            assert_eq!(apps.tier_unknown_requests, u64::from(mode != "multipart"));
            assert!(apps.estimated_usd.is_some());
            assert_eq!(apps.verdict, (mode == "multipart").then_some(Verdict::Keep));
        }
    }

    #[test]
    fn codex_opaque_pieces_and_switches_per_profile() {
        // gpt-5.4 bills no cache writes, so its usage may omit them.
        let at = |id: &str, profiles: &[&str]| {
            let mut r = codex(id, "gpt-5.4", 4000, 0, None);
            r.session = id.into();
            r.profiles = profiles.iter().map(|p| p.to_string()).collect();
            r
        };
        let opaque = |id: &str, category: Category, name: &str| {
            let mut c = component(id, category, name, 0, &[]);
            c.size.characters = None;
            c
        };
        let scan = ExposureScan {
            components: vec![
                component("docs", Category::McpDiscovery, "mcp__docs_server", 800, &[]),
                opaque("top", Category::McpSchema, "functions"),
                component("provided", Category::ToolSchema, "functions", 400, &[]),
                opaque("agents", Category::Instructions, "agents_md"),
                opaque("search", Category::McpSchema, "mcp__other__search"),
                component("read", Category::ToolSchema, "mcp__other__read", 400, &[]),
            ],
            requests: vec![
                chronological(
                    "r1",
                    &["docs", "top", "provided", "agents", "search", "read"],
                ),
                chronological("r2", &["docs", "top"]),
                chronological("r3", &["docs"]),
            ],
            ..ExposureScan::default()
        };
        // Both ids expose the server as `docs_server`.
        let profile = |id: &str, server: &str| {
            let mut p = crate::test_support::make_profile(id, &format!("/{id}"));
            p.harness = Harness::Codex;
            p.mcp_servers = vec![server.into()];
            p
        };
        let requests = [at("r1", &["a"]), at("r2", &["b"]), at("r3", &["a", "b"])];
        let rows = costs_of(
            &scan,
            &requests,
            &[profile("a", "docs-server"), profile("b", "docs_server")],
            1.0,
        );
        let of = |name: &str, profile: &str| {
            rows.iter()
                .find(|c| c.name == name && c.profiles.join("+") == profile)
                .expect(name)
        };
        for (profile, id) in [("a", "docs-server"), ("b", "docs_server")] {
            let docs = of("docs_server", profile);
            assert_eq!(
                control_text(docs.control.as_ref().unwrap(), Harness::Codex),
                format!("mcp_servers.{id}.enabled = false")
            );
            // Unrecorded writes on a model that bills none leave the input ordinary.
            assert_eq!(docs.priced, 1);
        }
        // A provided schema measures the opaque top-level identity beside it;
        // without one, the tools' size is unknown.
        assert_eq!(of("functions", "a").priced, 1);
        assert_eq!(of("functions", "b").priced, 0);
        // Another tool's schema of the same server does not measure it.
        assert_eq!(of("other", "a").priced, 0);
        let other = of("other", "a");
        assert_eq!(row(&other.details, "mcp__other__read").priced, 1);
        assert_eq!(
            row(&other.details, "mcp__other__search").estimated_usd,
            None
        );
        assert_eq!(other.estimated_usd, None);
        // A request copied into profiles that declare the server differently
        // gets no switch.
        assert_eq!(of("docs_server", "a+b").control, None);
        // Metadata-only instructions stay visible, unpriced.
        let agents = of("AGENTS.md", "a");
        assert_eq!((agents.requests, agents.priced), (1, 0));
    }

    fn skill_use(kind: InvocationKind, target: &str, time: Millis) -> Invocation {
        Invocation {
            id: format!("i{time}"),
            target: identity(&format!("skill:{target}")),
            group: target
                .split_once(':')
                .map(|(namespace, _)| identity(&format!("plugin:{namespace}"))),
            kind,
            status: if kind == InvocationKind::SkillCall {
                InvocationStatus::Called
            } else {
                InvocationStatus::Requested
            },
            via: Via::Tool,
            session: "session".into(),
            turn: None,
            harness: Harness::Claude,
            time,
            profiles: vec!["profile".into()],
        }
    }

    #[test]
    fn skills_take_the_setting_their_source_supports() {
        let members = [
            "review",
            "pdf",
            "anthropic-skills:pdf",
            "anthropic-skills:xlsx",
            "tools:deploy",
            "docs:deploy",
        ];
        let mut components: Vec<Component> = members
            .iter()
            .map(|m| component(m, Category::SkillListing, m, 100, &[]))
            .collect();
        components.push(component(
            "docs-server",
            Category::McpSchema,
            "mcp__docs__read",
            100,
            &[],
        ));
        components.push(component(
            "listing",
            Category::SkillListing,
            "skills",
            500,
            &members,
        ));
        let scan = ExposureScan {
            components,
            synced_short_names: HashSet::from_iter(["pdf".into(), "xlsx".into()]),
            requests: vec![exposure("r1", &["listing", "docs-server"], 0, 700)],
            invocations: vec![
                // The scan resolved this short name to the local skill that owns it.
                skill_use(InvocationKind::SkillRequest, "pdf", 1),
                skill_use(InvocationKind::SkillRequest, "anthropic-skills:xlsx", 2),
                skill_use(InvocationKind::SkillCall, "anthropic-skills:pdf", 3),
                skill_use(InvocationKind::SkillRequest, "tools:deploy", 4),
                // Uses of the shared switch count even when that member's listing is absent.
                skill_use(InvocationKind::SkillCall, "anthropic-skills:slides", 5),
                skill_use(InvocationKind::SkillRequest, "anthropic-skills:slides", 6),
                skill_use(InvocationKind::SkillReference, "anthropic-skills:other", 7),
                skill_use(InvocationKind::SkillRequest, "docs:deploy", 8),
                skill_use(InvocationKind::SkillCall, "docs:deploy", 9),
            ],
            ..ExposureScan::default()
        };
        let rows = costs(&scan, &[request("r1", 1, 0, 0, 700)], 1.0);
        // Typing /pdf still works when the model cannot see it, so it is no model use.
        let pdf = row(&rows, "pdf");
        assert_eq!(
            control_text(pdf.control.as_ref().unwrap(), Harness::Claude),
            r#""skillOverrides": {"pdf": "user-invocable-only"}"#
        );
        assert_eq!(pdf.calls, Some(0));
        // Synced skills share one switch that removes typed uses too.
        let synced = row(&rows, SYNCED_SKILLS);
        assert_eq!(
            control_text(synced.control.as_ref().unwrap(), Harness::Claude),
            r#""syncClaudeAiSkills": false"#
        );
        assert_eq!((synced.calls, synced.last_used), (Some(4), Some(6)));
        assert_eq!(synced.tokens, Some(200));
        // skillOverrides does not reach a plugin's skill, so no verdict names it.
        let plugin = row(&rows, "tools:deploy");
        assert_eq!(plugin.control, None);
        assert_eq!((plugin.calls, plugin.verdict), (Some(1), None));
        // Claude's MCP skill listing behavior under deny rules is unmeasured, so the skill row
        // has no switch or verdict. Its classified server still receives use evidence, while
        // the skill's cost stays standalone.
        let mcp = row(&rows, "docs:deploy");
        assert_eq!(mcp.control, None);
        assert_eq!(mcp.calls, Some(2));
        assert_eq!(mcp.mcp_server.as_deref(), Some("docs"));
        let server = row(&rows, "docs");
        assert_eq!(server.calls, Some(2));
        assert_eq!(server.last_used, Some(9));
        assert_eq!(server.details.len(), 1);
        assert_eq!(server.details[0].name, "mcp__docs__read");
        let unused = ExposureScan {
            invocations: vec![],
            ..scan.clone()
        };
        let off_rows = costs(&unused, &[request("r1", 1, 0, 0, 700)], 1.0);
        let off = row(&off_rows, "docs");
        assert_eq!(off.verdict, Some(Verdict::Off));
        assert!(off.details.iter().all(|detail| detail.verdict.is_none()));
        // An unreadable line names the group by its namespace or a member's short name,
        // never by the row's label.
        let hidden =
            |line: &str| hidden_use(synced, &[make_snapshot("profile", &[line], 0)], &scan, &[]);
        assert_eq!(
            hidden(r#"{"skill":"anthropic-skills:slides"}"#),
            Some(Hidden::Named)
        );
        assert_eq!(hidden(r#"{"text":"/xlsx"}"#), Some(Hidden::Named));
        assert_eq!(hidden(r#"{"skill":"review"}"#), None);
    }

    #[test]
    fn claude_skill_listing_uses_the_servers_in_its_own_session() {
        let member = component(
            "docs-deploy",
            Category::SkillListing,
            "docs:deploy",
            50,
            &[],
        );
        let listing = component(
            "listing",
            Category::SkillListing,
            "skills",
            100,
            &["docs-deploy"],
        );
        let server = component(
            "docs-tool",
            Category::McpSchema,
            "mcp__docs__read",
            100,
            &[],
        );
        let scan = ExposureScan {
            components: vec![member, listing, server],
            requests: vec![
                exposure("r1", &["docs-tool", "listing"], 0, 200),
                exposure("r2", &["listing"], 0, 100),
            ],
            invocations: vec![Invocation {
                id: "invoke-without-mcp".into(),
                target: identity("skill:docs:deploy"),
                group: Some(identity("plugin:docs")),
                kind: InvocationKind::SkillCall,
                status: InvocationStatus::Called,
                via: Via::Tool,
                session: "without-mcp".into(),
                turn: None,
                harness: Harness::Claude,
                time: 3,
                profiles: vec!["profile".into()],
            }],
            ..ExposureScan::default()
        };
        let mut first = request("r1", 1, 0, 0, 200);
        let mut second = request("r2", 2, 0, 0, 100);
        first.session = "with-mcp".into();
        second.session = "without-mcp".into();
        let rows = costs(&scan, &[first.clone(), second.clone()], 1.0);

        let mcp_rows: Vec<_> = rows
            .iter()
            .filter(|cost| cost.name == "docs:deploy")
            .collect();
        assert_eq!(mcp_rows.len(), 2);
        let classified = mcp_rows
            .iter()
            .find(|cost| cost.mcp_server.as_deref() == Some("docs"))
            .unwrap();
        assert_eq!(
            (
                classified.control.is_none(),
                classified.verdict,
                classified.calls
            ),
            (true, None, Some(0))
        );
        let unresolved = mcp_rows
            .iter()
            .find(|cost| cost.mcp_server.is_none())
            .unwrap();
        assert_eq!(
            (
                unresolved.control.is_none(),
                unresolved.verdict,
                unresolved.calls
            ),
            (true, None, Some(1))
        );
        assert!(
            rows.iter()
                .find(|cost| cost.name == "docs")
                .is_some_and(|cost| {
                    cost.details
                        .iter()
                        .all(|detail| detail.name != "docs:deploy")
                })
        );
        // A server that disconnects after listing its skill remains classified for the whole
        // session, so a later invocation still credits the server and its skill row.
        let mut same_scan = scan.clone();
        same_scan.invocations[0].session = "same".into();
        let mut same_first = first.clone();
        let mut same_second = second.clone();
        same_first.session = "same".into();
        same_second.session = "same".into();
        let same_rows = costs(&same_scan, &[same_first, same_second], 1.0);
        let same_mcp = row(&same_rows, "docs:deploy");
        assert_eq!(
            (same_mcp.mcp_server.as_deref(), same_mcp.calls),
            (Some("docs"), Some(1))
        );
        assert_eq!(row(&same_rows, "docs").calls, Some(1));
    }

    #[test]
    fn local_and_synced_skills_keep_separate_controls() {
        for members in [
            ["anthropic-skills", "anthropic-skills:pdf"],
            ["anthropic-skills:pdf", "anthropic-skills"],
        ] {
            let mut components: Vec<_> = members
                .iter()
                .map(|m| component(m, Category::SkillListing, m, 100, &[]))
                .collect();
            components.push(component(
                "listing",
                Category::SkillListing,
                "skills",
                200,
                &members,
            ));
            let scan = ExposureScan {
                components,
                requests: vec![exposure("r1", &["listing"], 0, 200)],
                invocations: vec![
                    skill_use(InvocationKind::SkillCall, "anthropic-skills", 1),
                    skill_use(InvocationKind::SkillCall, "anthropic-skills:pdf", 2),
                ],
                ..ExposureScan::default()
            };
            let rows = costs(&scan, &[request("r1", 1, 0, 0, 200)], 1.0);
            assert_eq!(
                rows.iter().filter(|r| r.kind == ContextKind::Skill).count(),
                2
            );
            let local = row(&rows, "anthropic-skills");
            let synced = row(&rows, "claude.ai synced skills");
            assert_eq!(
                control_text(local.control.as_ref().unwrap(), Harness::Claude),
                r#""skillOverrides": {"anthropic-skills": "user-invocable-only"}"#
            );
            assert_eq!(
                control_text(synced.control.as_ref().unwrap(), Harness::Claude),
                r#""syncClaudeAiSkills": false"#
            );
            for cost in [local, synced] {
                assert_eq!(cost.tokens, Some(100));
                assert_eq!(cost.calls, Some(1));
            }
        }
    }

    #[test]
    fn control_text_renders_one_line() {
        let control = |path: &[&str], value: ControlValue, append: bool| Control {
            path: path.iter().map(|p| p.to_string()).collect(),
            value,
            append,
        };
        let claude = |path: &[&str], value: ControlValue, append: bool| {
            control_text(&control(path, value, append), Harness::Claude)
        };
        assert_eq!(
            claude(&["enableArtifact"], ControlValue::Bool(false), false),
            r#""enableArtifact": false"#
        );
        assert_eq!(
            claude(
                &["skillOverrides", "review"],
                ControlValue::Text("user-invocable-only".into()),
                false
            ),
            r#""skillOverrides": {"review": "user-invocable-only"}"#
        );
        assert_eq!(
            claude(
                &["permissions", "deny"],
                ControlValue::Text("mcp__docs".into()),
                true
            ),
            r#""permissions": {"deny": ["mcp__docs"]}"#
        );
        // config.toml takes dotted keys, quoting any that are not bare.
        assert_eq!(
            control_text(
                &control(
                    &["mcp_servers", "my.server", "enabled"],
                    ControlValue::Bool(false),
                    false
                ),
                Harness::Codex
            ),
            r#"mcp_servers."my.server".enabled = false"#
        );
    }

    #[test]
    fn a_restored_piece_scales_to_its_own_lines_recorded_requests() {
        // The user's file turns WebFetch off after the first of two recorded requests on
        // its line; a third request recorded no context, and a fourth ran on another line.
        let scan = ExposureScan {
            components: vec![
                component("fetch", Category::ToolSchema, "WebFetch", 400, &[]),
                component("bash", Category::ToolSchema, "Bash", 400, &[]),
            ],
            requests: vec![
                exposure("r1", &["bash", "fetch"], 0, 800),
                exposure("r2", &["bash"], 0, 400),
                exposure("r4", &["bash", "fetch"], 0, 800),
            ],
            ..ExposureScan::default()
        };
        let mut requests = vec![
            request("r1", 1, 0, 0, 200),
            request("r2", 2, 0, 0, 100),
            request("r3", 3, 0, 0, 100),
            request("r4", 4, 0, 0, 200),
        ];
        requests[3].profiles = vec!["other".into()].into();
        let mut mine = crate::test_support::make_profile("profile", "/mine");
        mine.pretended_on = vec![(
            "/mine/settings.json".into(),
            deny("WebFetch".into()).unwrap(),
        )];
        let other = crate::test_support::make_profile("other", "/other");
        let rows = costs_of(&scan, &requests, &[mine, other], 1.0);
        let fetch = rows
            .iter()
            .find(|c| c.name == "WebFetch" && c.profiles == ["profile"])
            .unwrap();
        assert_eq!((fetch.requests, fetch.pretended_requests), (1, Some(2)));
        assert!(fetch.current);
    }

    #[test]
    fn a_restored_server_costs_its_own_part_plus_its_tools() {
        // Three requests: the server carried read and write, then read, then neither, and
        // the user's files turn the whole server off. Each piece costs $1 a request.
        let piece = |name: &str, requests: u64, usd: f64, details: Vec<ContextCost>| ContextCost {
            harness: Harness::Codex,
            profiles: vec!["p".into()],
            kind: ContextKind::McpServer,
            name: name.into(),
            control: None,
            requests,
            priced: requests,
            conditional_requests: 0,
            tier_unknown_requests: 0,
            assumptions: vec![],
            tokens: None,
            cost_usd: Usd::from_f64(usd),
            estimated_usd: Some(usd),
            margin: None,
            calls: Some(0),
            last_used: None,
            current: true,
            cost_per_use_usd: None,
            verdict: None,
            largest_characters: None,
            skill: None,
            mcp_server: None,
            details,
            instruction_size: None,
            hundred_lines: None,
            description: None,
            shares: vec![],
            pretended_requests: (requests < 3).then_some(3),
            setting_file: None,
        };
        // The server's own part rode on the two requests that carried a tool, and its
        // discovery, which has no switch of its own, on the first.
        let tool = |name: &str, requests: u64, usd: f64| ContextCost {
            control: deny(format!("mcp__docs__{name}")),
            ..piece(name, requests, usd, vec![])
        };
        let discovery = ContextCost {
            kind: ContextKind::McpDiscovery,
            pretended_requests: None,
            setting_file: None,
            ..piece("discovery", 1, 1.0, vec![])
        };
        // A tool policy keeps off, whose switch could not be proven, stays as recorded.
        let kept = ContextCost {
            kind: ContextKind::McpTool,
            pretended_requests: None,
            setting_file: None,
            ..piece("kept", 1, 1.0, vec![])
        };
        let mut server = piece(
            "docs",
            2,
            2.0 + 3.0 + 1.0 + 1.0,
            vec![
                ContextCost {
                    margin: Some(Margin::Usd(0.5)),
                    ..tool("read", 2, 2.0)
                },
                tool("write", 1, 1.0),
                discovery,
                kept,
            ],
        );
        server.margin = Some(Margin::Usd(1.4));
        restore_totals(&mut server);
        // Each margin scales with its figure; the server keeps its own total's.
        assert_eq!(server.details[0].margin, Some(Margin::Usd(0.75)));
        assert!(matches!(server.margin, Some(Margin::Usd(m)) if close(m, 1.4 * 13.0 / 7.0)));
        let details: Vec<f64> = server
            .details
            .iter()
            .map(|d| d.estimated_usd.unwrap())
            .collect();
        assert_eq!(details, [3.0, 3.0, 3.0, 1.0]);
        assert_eq!(server.estimated_usd, Some(3.0 + 9.0 + 1.0));
        // A server still sent keeps its own total and gains only what its restored tool
        // would have cost.
        let mut server = piece("docs", 3, 3.0 + 3.0, vec![piece("write", 1, 1.0, vec![])]);
        server.pretended_requests = None;
        server.details[0].estimated_usd = Some(1.0);
        restore_totals(&mut server);
        assert_eq!(server.estimated_usd, Some(5.0 + 3.0));
        // Outside --defaults nothing changes.
        let mut kept = piece("docs", 3, 4.0, vec![piece("read", 3, 1.0, vec![])]);
        restore_totals(&mut kept);
        assert_eq!(kept.estimated_usd, Some(4.0));
    }
}
