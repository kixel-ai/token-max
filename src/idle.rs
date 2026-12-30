//! Idle compaction checks: find idle request gaps, replay a summary at the estimated
//! near-expiry trigger with idle compaction on and off, and compare the aggregate cost.

use crate::collections::{HashMap, HashSet, IndexMap, IndexSet};
use crate::owner::{SettingOwner, Site};
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use indexmap::map::Entry;
use serde_json::{Map, Number, Value};

use crate::cache::{CacheBoundaries, ttl_milliseconds};
use crate::compaction::{
    CompactionSamples, History, Modeled, WindowEvents, WindowOptions, WindowSetting,
    compaction_samples, is_conversation, is_message, replay_windows,
};
use crate::controls::{Env, SettingsScope, idle_controls, window_control};
use crate::discovery::locale_compare;
use crate::model::{
    Action, ActivationCohort, Agent, BillingPart, CheckBase, CompactionCharge, CompactionCheck,
    Cost, Coverage, Estimate, EventKind, Evidence, Harness, Id, IdleAttribution, IdleCheck,
    IdleControl, IdleScenario, IdleSensitivity, Millis, OnOff, PartKind, PerBucket, PeriodCounts,
    PeriodKind, PeriodOutcome, PeriodStatus, Profile, Request, ReturnTiming, Scalar, Scan,
    ScenarioWindow, StructuralEvent, Text, Ttl, TtlCheck, TtlControl, Unknown, Usage,
    UsageEstimate, Usd, WindowControl,
};
use crate::prices::{
    Catalog, PRICE_SOURCES, Pairs, Sum, add_costs, price_components, price_part, server_cost,
    unknown_cost, zero_cost,
};
use crate::report::monthly;
use crate::scenarios::{ReplayOptions, ReplayTtls, replay_parts};
use crate::version::Needs;

/// The first Claude Code with the idle compaction toggle.
const TOGGLE: Needs = Needs::claude(1, 290);
/// The first Claude Code whose idle compaction needs no server flag.
const FLAG_FREE: Needs = Needs::claude(1, 314);

/// The one-hour cache lifetime.
const HOUR: Millis = 60 * 60_000;
/// The inspected native 2.1.316 implementation arms at 90% of the lifetime.
/// This is a timing estimate, not a documented timer setting or version guarantee.
const EARLY: Millis = HOUR / 10 * 9;
const SOURCES: [&str; 2] = [
    "https://code.claude.com/docs/en/settings-reference#idlecompaction (2026-11-07)",
    "https://code.claude.com/docs/en/prompt-caching#compacting-the-conversation (2026-11-07)",
];
const POLICY_CHANGE: &str = "effective project TTL/window policy changes within a conversation; its counterfactual is unresolved";

/// A comparison of two runs session by session, as (baseline, alternative, acting, left
/// out): baseline minus alternative, extrapolated over the unpriced sessions, with how many
/// were priced.
///
/// Only sessions where idle compaction could act, `acting`, stand for the unpriced ones. One
/// where it could not counts exactly, so its zero doesn't dilute them; unpriced, such as when
/// its replay failed, it still changes nothing, since no run acts on it. A session left out,
/// since T3 could not settle whether this line's owner ran it, stands in at its share of an
/// unpriced acting one (see [`crate::t3::Split`]). One with no share, or with no settled
/// acting session to stand for it, leaves nothing estimated.
fn paired<'c>(
    sessions: impl IntoIterator<Item = (&'c Cost, &'c Cost, bool, Option<Option<f64>>)>,
) -> (Option<Estimate>, Coverage) {
    let mut pairs = Pairs::default();
    let mut exact = Usd::ZERO;
    let mut known = 0;
    let mut shares = vec![];
    for (baseline, alternative, acting, out) in sessions {
        if let Some(share) = out {
            if acting {
                shares.push(share);
            }
            continue;
        }
        if acting {
            pairs.add(baseline, alternative);
            continue;
        }
        if let (Some(b), Some(a)) = (baseline.total_usd, alternative.total_usd) {
            exact += b - a;
        }
        known += 1;
    }
    let left_out = shares.len() as u64;
    let stand_ins = crate::t3::stand_ins(shares, pairs.count());
    let paired = pairs.savings(stand_ins.unwrap_or(0));
    let estimate = paired
        .savings
        .filter(|_| stand_ins.is_some())
        .map(|e| Estimate {
            usd: e.usd + exact.to_f64(),
            margin: e.margin,
        });
    let coverage = Coverage {
        priced: paired.priced + known,
        total: paired.total + known,
        left_out,
        stand_ins: stand_ins.filter(|_| left_out > 0),
    };
    (estimate, coverage)
}

/// Inputs to the idle checks, which run after the TTL and window decisions.
pub struct IdleOptions<'a> {
    pub scan: &'a Scan,
    pub catalog: &'a Catalog,
    pub summaries: &'a [CompactionCharge],
    pub estimates: &'a IndexMap<Text, UsageEstimate>,
    pub ttls: &'a [&'a TtlCheck],
    pub windows: &'a [&'a CompactionCheck],
    pub since: Option<Millis>,
    pub now: Millis,
}

/// The main and sub-agent TTLs a scenario replays.
type Ttls = PerBucket<Option<Ttl>>;

/// A request's idle-control scope: an index into the line's project directories, or None
/// for the profile-wide control.
type Scope = Option<usize>;

/// `after` minus `before`, keeping both sides' unknowns.
fn difference(after: &Cost, before: &Cost) -> Cost {
    if after == before {
        return zero_cost();
    }
    let assumptions: IndexSet<&String> = after
        .assumptions
        .iter()
        .chain(&before.assumptions)
        .collect();
    Cost {
        known_usd: after.known_usd - before.known_usd,
        total_usd: match (after.total_usd, before.total_usd) {
            (Some(a), Some(b)) => Some(a - b),
            _ => None,
        },
        unknown: after
            .unknown
            .iter()
            .chain(&before.unknown)
            .cloned()
            .collect(),
        assumptions: assumptions.into_iter().cloned().collect(),
    }
}

/// 1 for a positive `value`, -1 for a negative one, else `value` itself (zero or NaN).
fn sign(value: f64) -> f64 {
    if value > 0.0 {
        1.0
    } else if value < 0.0 {
        -1.0
    } else {
        value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Client {
    Supported,
    Unsupported,
    Unknown,
}

/// Whether a request ran in a client the confirmed interactive idle policy covers.
fn client(r: &Request) -> Client {
    let label = r.client.as_deref();
    if r.agent == Agent::Subagent
        || r.source.as_deref().is_some_and(|s| s.starts_with("agent:"))
        || label.is_some_and(|c| c.starts_with("sdk-"))
    {
        return Client::Unsupported;
    }
    // A CLI label also occurs on headless runs; the REPL source establishes interactivity.
    if label == Some("cli") && r.source.as_deref() == Some("repl_main_thread") {
        return Client::Supported;
    }
    if matches!(label, Some("claude-vscode" | "ssh-remote")) {
        return Client::Supported;
    }
    if label.is_some_and(|c| c.starts_with("remote"))
        || matches!(label, Some("mcp" | "claude-code-github-action"))
    {
        return Client::Unsupported;
    }
    // Desktop entrypoints alone do not distinguish local/SSH Code from hosted execution.
    Client::Unknown
}

/// Idle controls resolved from the profile's own settings, for profiles discovery did not resolve.
fn settings_control(profile: &Profile) -> IdleControl {
    let config: Map<String, Value> = profile
        .settings
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Scalar::Bool(b) => Value::Bool(*b),
                Scalar::Number(n) => Number::from_f64(*n).map_or(Value::Null, Value::Number),
                Scalar::Text(t) => Value::String(t.clone()),
            };
            (key.clone(), value)
        })
        .collect();
    let scopes = [SettingsScope {
        config: &config,
        file: &profile.settings_file,
    }];
    let mut control =
        idle_controls(&scopes, &Env::default()).unwrap_or_else(|error| panic!("{error}"));
    if profile.t3.is_some() {
        control.ttl = Some(profile.ttl.clone());
        control.compaction = Some(profile.compaction.clone());
    }
    control
}

/// One line's idle controls by working directory, with window controls memoized per scope
/// and model because every request of every replay asks for them. Each member holds only its
/// own requests' directories, so a request reads the member that recorded it, then the lead.
pub(crate) struct Scopes<'p> {
    profile: &'p Profile,
    members: Vec<&'p Profile>,
    /// Each member's directory controls, indexed by (member, directory), and their scopes.
    index: HashMap<(usize, &'p str), usize>,
    directories: Vec<Cow<'p, IdleControl>>,
    fallback: OnceCell<IdleControl>,
    windows: RefCell<HashMap<Scope, HashMap<String, Rc<WindowControl>>>>,
}

impl<'p> Scopes<'p> {
    pub(crate) fn new(line: &crate::rows::Group<'p>) -> Self {
        let profile = line.lead;
        let mut index = HashMap::default();
        let mut directories = vec![];
        for (m, member) in line.members.iter().enumerate() {
            // A member that names the lead's file another way has its owners spelled as the
            // lead's, so comparisons with the lead's owners still match.
            let alias = m > 0 && member.settings_file != profile.settings_file;
            for (cwd, control) in member.idle_directories.iter().flatten() {
                index.insert((m, cwd.as_str()), directories.len());
                directories.push(if alias {
                    Cow::Owned(respell(control, member, profile))
                } else {
                    Cow::Borrowed(control)
                });
            }
        }
        Self {
            profile,
            members: line.members.clone(),
            index,
            directories,
            fallback: OnceCell::new(),
            windows: RefCell::new(HashMap::default()),
        }
    }

    pub(crate) fn scope(&self, r: &Request) -> Scope {
        let cwd = r.cwd.as_deref().filter(|c| !c.is_empty())?;
        let recorder = r
            .profiles
            .iter()
            .find_map(|p| self.members.iter().position(|m| &m.id == p));
        recorder
            .and_then(|m| self.index.get(&(m, cwd)))
            .or_else(|| self.index.get(&(0, cwd)))
            .copied()
    }

    /// The project control at the recorded directory, else the profile's, else its settings'.
    fn control(&self, scope: Scope) -> &IdleControl {
        if let Some(c) = scope.and_then(|i| self.directories.get(i)) {
            return c;
        }
        self.profile
            .idle
            .as_ref()
            .unwrap_or_else(|| self.fallback.get_or_init(|| settings_control(self.profile)))
    }

    /// The scenario TTLs where the profile owns them; a project-owned TTL keeps its value.
    /// A scenario at the profile's current value keeps the project's own default too, such
    /// as a cloud provider's 5m under a root answered as paid by a plan, while a scenario that
    /// sets the profile's setting applies everywhere that setting reaches.
    pub(crate) fn ttls(&self, scope: Scope, ttls: &Ttls) -> Ttls {
        let profile = &self.profile.ttl;
        let current = self.control(scope).ttl.as_ref().unwrap_or(profile);
        let pick = |current: &TtlControl, profile: &TtlControl, scenario: Option<Ttl>| {
            if current.owner != profile.owner || scenario == profile.value {
                current.value
            } else {
                scenario
            }
        };
        PerBucket {
            main: pick(&current.main, &profile.main, ttls.main),
            subagent: pick(&current.subagent, &profile.subagent, ttls.subagent),
        }
    }

    /// The window control for `model` under the scope's compaction controls.
    pub(crate) fn window(&self, scope: Scope, model: Option<&str>) -> Rc<WindowControl> {
        // window_control treats a missing model as the empty string.
        let key = model.unwrap_or("");
        if let Some(w) = self.windows.borrow().get(&scope).and_then(|m| m.get(key)) {
            return w.clone();
        }
        let compaction = self
            .control(scope)
            .compaction
            .as_ref()
            .unwrap_or(&self.profile.compaction);
        let mut window = window_control(compaction, model);
        // T3 idle replay needs the inherited trigger. Explicit window comparisons
        // can still be priced against recorded usage, even without that trigger.
        if self.profile.t3.is_some()
            && window.unset
            && window.value.is_none()
            && let Some(tuned) = compaction.tuned.get(crate::controls::undated_model(key))
            && tuned.trigger == crate::model::TunedTrigger::CachedRollout
        {
            window
                .comparison_unknown
                .get_or_insert_with(|| tuned.reason.clone());
        }
        let w = Rc::new(window);
        self.windows
            .borrow_mut()
            .entry(scope)
            .or_default()
            .insert(key.to_string(), w.clone());
        w
    }

    pub(crate) fn has_window(
        &self,
        scope: Scope,
        scenario: &ScenarioWindow,
        model: Option<&str>,
    ) -> bool {
        let window = self.window(scope, model);
        window.owner == scenario.owner && window.value == scenario.current
    }
}

/// A member's directory control with its settings file spelled as the lead's, when both
/// names resolve to one file.
fn respell(control: &IdleControl, member: &Profile, lead: &Profile) -> IdleControl {
    let mut control = control.clone();
    let same = crate::rows::canonical_file(&member.settings_file)
        == crate::rows::canonical_file(&lead.settings_file);
    if !same {
        return control;
    }
    let fix = |owner: &mut SettingOwner| {
        if let Site::Key { file, .. } = &mut owner.site
            && file.path == member.settings_file
        {
            file.path.clone_from(&lead.settings_file);
        }
    };
    fix(&mut control.owner);
    fix(&mut control.threshold_owner);
    if let Some(ttl) = &mut control.ttl {
        fix(&mut ttl.main.owner);
        fix(&mut ttl.subagent.owner);
    }
    if let Some(c) = &mut control.compaction {
        fix(&mut c.default.owner);
        c.models.values_mut().for_each(|w| fix(&mut w.owner));
    }
    control
}

/// A selected replayed part's charge, for T3 modes priced part by part.
struct Selected {
    part: usize,
    request: Text,
    cost: Cost,
}

/// The charges of a replay's selected parts, in replay order.
enum Charges {
    /// Each part's.
    Parts(Vec<Selected>),
    /// What the shared baseline needs, which leaves out only some compaction parts: each
    /// stretch of other parts totaled, then the compaction part ending it. Totals of totals
    /// keep exact sums and first-seen reasons, without a charge kept per part.
    Stretches(Vec<Stretch>),
}

/// Selected parts up to and including one compaction part, or to the end.
struct Stretch {
    others: Cost,
    /// The compaction part's request and charge.
    compaction: Option<(Text, Cost)>,
}

/// Requests after one TTL/window configuration, with their replayed parts.
struct Replay<'a> {
    errors: Vec<String>,
    /// Sessions whose replay failed, with the first reason; the rest stay priced.
    failed: HashMap<&'a str, String>,
    /// Whether an error that is no one session's, such as an unresolved window, leaves
    /// every session unpriced.
    blocked: bool,
    /// Summary charges of added window compactions.
    added: Vec<Cost>,
    /// Modeled window compaction boundaries.
    modeled: Vec<StructuralEvent>,
    selected: Charges,
    /// Every request in time order, with replayed parts.
    requests: Vec<Modeled<'a>>,
}

/// One replay's requests and events, indexed by session and identity once for every owner
/// and run.
struct ReplayIndex<'r> {
    /// Non-sub-agent conversation requests per session, in first-seen order.
    conversations: IndexMap<&'r str, Vec<&'r Request>>,
    /// Events under each of their origin sessions, in time order.
    events: HashMap<&'r str, Vec<&'r StructuralEvent>>,
    requests: HashMap<&'r str, Vec<&'r Request>>,
    boundaries: HashMap<&'r str, Vec<&'r StructuralEvent>>,
    /// The last request with each identity.
    by_id: HashMap<&'r str, &'r Request>,
    /// Identities with an event at or after the window start.
    selected_events: HashSet<&'r Id>,
    calibration: &'r CompactionSamples<'r>,
}

impl<'r> ReplayIndex<'r> {
    fn new(
        requests: &'r [Modeled<'r>],
        events: &[&'r StructuralEvent],
        samples: &'r CompactionSamples<'r>,
        since: Millis,
    ) -> Self {
        let mut index = Self {
            conversations: IndexMap::default(),
            events: HashMap::default(),
            requests: HashMap::default(),
            boundaries: HashMap::default(),
            by_id: HashMap::default(),
            selected_events: HashSet::default(),
            calibration: samples,
        };
        for r in requests.iter().map(AsRef::as_ref) {
            if r.agent != Agent::Subagent && r.parts.iter().any(is_conversation) {
                index.conversations.entry(&*r.session).or_default().push(r);
            }
            index.requests.entry(&*r.session).or_default().push(r);
            index.by_id.insert(&*r.id, r);
        }
        for &e in events {
            if e.time >= since {
                index.selected_events.insert(&e.id);
            }
            for (i, origin) in e.origins.iter().enumerate() {
                let session = &*origin.session;
                if e.origins[..i].iter().any(|o| &*o.session == session) {
                    continue;
                }
                index.events.entry(session).or_default().push(e);
                if e.kind == EventKind::Compaction {
                    index.boundaries.entry(session).or_default().push(e);
                }
            }
        }
        index
    }

    fn session<'s, T>(map: &'s HashMap<&str, Vec<T>>, session: &str) -> &'s [T] {
        map.get(session).map_or(&[], Vec::as_slice)
    }
}

/// One request gap or final observation period, without an assumed session end, with the
/// context its replay needs.
struct Period<'r> {
    previous: &'r Request,
    next: Option<&'r Request>,
    boundary: Option<&'r StructuralEvent>,
    known_on: bool,
    window: Option<i64>,
    threshold: Option<i64>,
    ttls: Ttls,
    context_tokens: Option<i64>,
    gap_ms: i64,
    kind: PeriodKind,
    confirmed: bool,
    flag_state: Option<&'static str>,
    activation: Option<f64>,
}

/// Known-on cohorts by version, client and flag state.
type Cohorts<'r> = IndexMap<(&'r str, &'r str, &'static str), ActivationCohort>;

type WindowKey<'a> = (&'a SettingOwner, Option<&'a str>, Option<i64>);

/// Match the effective trigger as well as its editable setting and model.
fn window_lookup(windows: &[ScenarioWindow]) -> HashMap<WindowKey<'_>, Option<i64>> {
    let mut lookup = HashMap::default();
    for w in windows {
        for model in &w.models {
            lookup
                .entry((&w.owner, model.as_deref(), w.current))
                .or_insert(w.value);
        }
    }
    lookup
}

/// Count the known-on returned outcomes of `periods` into their cohorts.
fn count_cohorts<'r>(periods: &[Period<'r>], cohorts: &mut Cohorts<'r>) {
    let truthy = |text: Option<&'r Text>| text.map(|t| &**t).filter(|t| !t.is_empty());
    for p in periods {
        let r: &'r Request = p.previous;
        if p.kind.status != PeriodStatus::Eligible
            || p.next.is_none_or(|n| n.id.is_empty())
            || !p.known_on
        {
            continue;
        }
        let (Some(version), Some(client), Some(flag_state)) = (
            truthy(r.version.as_ref()),
            truthy(r.client.as_ref()),
            p.flag_state,
        ) else {
            continue;
        };
        let c = cohorts
            .entry((version, client, flag_state))
            .or_insert(ActivationCohort {
                version: version.into(),
                client: client.into(),
                flag_state,
                eligible: 0,
                applied: 0,
                fraction: 0.0,
            });
        c.eligible += 1;
        c.applied += u64::from(p.kind.outcome == PeriodOutcome::Applied);
        c.fraction = c.applied as f64 / c.eligible as f64;
    }
}

/// Set each period's activation from its recorded outcome or its cohort's applied fraction.
fn activate<'r>(periods: &mut [Period<'r>], cohorts: &Cohorts<'r>) {
    for p in periods {
        if p.kind.status != PeriodStatus::Eligible {
            p.activation = (p.kind.status != PeriodStatus::Unknown).then_some(0.0);
            continue;
        }
        if p.kind.outcome != PeriodOutcome::Unobserved {
            p.activation = Some(if p.kind.outcome == PeriodOutcome::Applied {
                1.0
            } else {
                0.0
            });
            continue;
        }
        // Cohorts never hold a missing or empty version or client, so a missing value matches none.
        let r: &'r Request = p.previous;
        let cohort = match (r.version.as_deref(), r.client.as_deref(), p.flag_state) {
            (Some(version), Some(client), Some(flag_state)) => {
                cohorts.get(&(version, client, flag_state))
            }
            _ => None,
        };
        p.activation = Some(cohort.map_or(1.0, |c| c.fraction));
    }
}

/// How a run activates unobserved summaries and sizes them.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Point,
    Closed,
    Open,
    Larger,
    Late,
    Fraction(f64),
}

/// Context shared by every carried state, apart from its probability weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Path<'r> {
    offset: i64,
    prefix: Option<i64>,
    /// None before the first request, which no lifetime reaches.
    time: Option<Millis>,
    lifetime: Millis,
    retained: i64,
    /// The period whose summary changed this path, as a canonical period index.
    active: Option<usize>,
    input: Option<i64>,
    cohort: Option<ContextCohort<'r>>,
}

/// Provider, model, agent, speed and geography of the context a path carries.
type ContextCohort<'r> = (
    Option<&'r str>,
    Option<&'r str>,
    Agent,
    Option<&'r str>,
    Option<&'r str>,
);

#[derive(Clone, Copy, Debug)]
struct State<'r> {
    weight: f64,
    path: Path<'r>,
}

/// Whether a prefix written at `time` with `lifetime` is still warm at `now`.
fn warm(now: Millis, time: Option<Millis>, lifetime: Millis) -> bool {
    time.is_some_and(|t| now - t < lifetime)
}

/// Combine states with the same path, keeping first-seen order and dropping zero weights.
fn merge(states: Vec<State>) -> Vec<State> {
    let mut grouped: IndexMap<Path, State> =
        IndexMap::with_capacity_and_hasher(states.len(), Default::default());
    for state in states {
        if state.weight == 0.0 {
            continue;
        }
        match grouped.entry(state.path) {
            Entry::Occupied(mut prior) => prior.get_mut().weight += state.weight,
            Entry::Vacant(slot) => {
                slot.insert(state);
            }
        }
    }
    grouped.into_values().collect()
}

/// A part with the carried context offset, or None when its geometry cannot be established.
fn adjusted<'p>(
    p: &'p BillingPart,
    state: &State,
    r: &Request,
    ttl: Option<Ttl>,
) -> Option<Cow<'p, BillingPart>> {
    let s = &state.path;
    if s.offset == 0 {
        return Some(Cow::Borrowed(p));
    }
    let size = p.usage.cached_prefix()?;
    let input = p.usage.input?;
    let ttl = ttl?;
    if size + s.offset < 0 || input + s.offset < 0 {
        return None;
    }
    let remaining = size + s.offset;
    let warm = match s.prefix {
        Some(prefix) if warm(r.time, s.time, s.lifetime) => remaining.min(prefix),
        _ => 0,
    };
    // Actual resumed reads can establish external warming of the unchanged prefix.
    let read = warm.max(p.usage.read.unwrap_or(0).min(s.retained).min(remaining));
    let write = remaining - read;
    Some(Cow::Owned(BillingPart {
        usage: Usage {
            input: Some(input + s.offset),
            read: Some(read),
            write: Some(write),
            write5m: Some(if ttl == Ttl::FiveMinutes { write } else { 0 }),
            write1h: Some(if ttl == Ttl::OneHour { write } else { 0 }),
            ..p.usage
        },
        ..p.clone()
    }))
}

/// The price change from `before` to `after`; output is repriced only when its rate changes.
fn changed_cost(
    catalog: &Catalog,
    r: &Request,
    before: &BillingPart,
    after: Option<&BillingPart>,
) -> Cost {
    let Some(after) = after else {
        return unknown_cost("counterfactual retained/replacement prefix cannot be established");
    };
    if std::ptr::eq(before, after) || before == after {
        return zero_cost();
    }
    let a = price_components(catalog, r, after);
    let b = price_components(catalog, r, before);
    let output_unit = |p: &BillingPart| {
        let unit = BillingPart {
            usage: Usage {
                output: Some(1),
                ..p.usage
            },
            ..p.clone()
        };
        price_components(catalog, r, &unit).output
    };
    let output =
        if difference(&output_unit(after), &output_unit(before)).total_usd == Some(Usd::ZERO) {
            zero_cost()
        } else {
            difference(&a.output, &b.output)
        };
    add_costs([
        &difference(&a.cache, &b.cache),
        &difference(&a.ordinary, &b.ordinary),
        &output,
    ])
}

/// A run's charges in total and, for a point run, per period.
/// One run's charges so far, carried from session to session in replay order.
struct RunState<'r> {
    total: Sum,
    /// The session in progress's charges, and each finished session's.
    session: Sum,
    sessions: Vec<Cost>,
    /// Expected resumed summaries in the session in progress, and in each finished one.
    resumed: f64,
    resumed_sessions: Vec<f64>,
    /// Boundaries already charged, which another session sharing them must not charge again.
    charged: HashSet<&'r Id>,
}

impl RunState<'_> {
    /// An empty run.
    fn new() -> Self {
        Self {
            total: Sum::new(),
            session: Sum::new(),
            sessions: vec![],
            resumed: 0.0,
            resumed_sessions: vec![],
            charged: HashSet::default(),
        }
    }

    /// Charge a period's cost at the share of runs that reach it.
    fn charge(&mut self, cost: &Cost, weight: f64) {
        self.total.add_scaled(cost, weight);
        self.session.add_scaled(cost, weight);
    }

    /// Close the session in progress, unpriced when its replay `failed`.
    fn end_session(&mut self, failed: Option<&String>) {
        let session = std::mem::take(&mut self.session).cost();
        self.sessions
            .push(failed.map_or(session, |reason| unknown_cost(reason.clone())));
        self.resumed_sessions
            .push(std::mem::take(&mut self.resumed));
    }

    fn finish(self) -> Run {
        Run {
            sessions: self.sessions,
            adjustment: self.total.cost(),
            resumed: self.resumed_sessions,
        }
    }
}

/// One run's changed charges relative to the shared baseline.
struct Run {
    adjustment: Cost,
    /// Each session's charges, in replay order.
    sessions: Vec<Cost>,
    /// Each session's expected resumed summaries.
    resumed: Vec<f64>,
}

/// One event in a session's replay, in time order.
enum Tick<'r> {
    Request {
        r: &'r Request,
        ttls: Ttls,
    },
    Boundary {
        e: &'r StructuralEvent,
        idle: Option<usize>,
        ttls: Ttls,
        summary: Option<&'r CompactionCharge>,
        linked: Option<&'r Request>,
    },
    Idle(usize),
}

/// A total replay order for a tick at `position` in the list of requests, then boundaries,
/// then idle triggers: time, then boundaries first, then list order.
///
/// Tied boundaries replay in reverse list order.
fn tick_key(time: Millis, boundary: bool, position: usize) -> (Millis, u8, i64) {
    let position = position as i64;
    if boundary {
        (time, 0, -position)
    } else {
        (time, 1, position)
    }
}

/// One session's ticks and periods.
struct Session<'r> {
    ticks: Vec<(Millis, Tick<'r>)>,
    periods: Vec<usize>,
}

/// Charges shared by every profile.
struct Summaries<'a> {
    /// The last charge for each event.
    by_event: HashMap<&'a Id, &'a CompactionCharge>,
    requests: HashSet<&'a str>,
}

/// One owner's periods in one replay, with ticks sorted once for every run.
struct Runner<'r, 'x> {
    catalog: &'x Catalog,
    since: Millis,
    summaries: &'x Summaries<'r>,
    index: &'x ReplayIndex<'r>,
    periods: &'x [Period<'r>],
    /// The first period with each request identity, which owns its charges. The reader keeps
    /// one request per identity, so periods sharing a request share its session.
    canonical: Vec<usize>,
    sessions: Vec<Session<'r>>,
}

impl<'r, 'x> Runner<'r, 'x> {
    fn new(
        context: &'x Profiled<'r>,
        index: &'x ReplayIndex<'r>,
        periods: &'x [Period<'r>],
        ttls: &Ttls,
    ) -> Self {
        let mut first: HashMap<&str, usize> = HashMap::default();
        let canonical: Vec<usize> = periods
            .iter()
            .enumerate()
            .map(|(i, p)| *first.entry(&*p.previous.id).or_insert(i))
            .collect();
        let mut runner = Self {
            catalog: context.catalog,
            since: context.since,
            summaries: &context.summaries,
            index,
            periods,
            canonical,
            sessions: vec![],
        };
        runner.sessions = runner.ticks(context, ttls, false);
        runner
    }

    /// Each session's requests, boundaries and idle triggers in replay order.
    fn ticks(&self, context: &Profiled<'r>, scenario: &Ttls, late: bool) -> Vec<Session<'r>> {
        let mut groups: IndexMap<&str, Vec<usize>> = IndexMap::default();
        for (i, p) in self.periods.iter().enumerate() {
            groups.entry(&*p.previous.session).or_default().push(i);
        }
        groups
            .into_iter()
            .map(|(session, ps)| {
                let mut idle_by_event: HashMap<&Id, usize> = HashMap::default();
                for &i in &ps {
                    if let Some(b) = self.periods[i].boundary {
                        idle_by_event.insert(&b.id, i);
                    }
                }
                let requests = ReplayIndex::session(&self.index.requests, session);
                let boundaries = ReplayIndex::session(&self.index.boundaries, session);
                let mut keyed: Vec<((Millis, u8, i64), Tick)> = vec![];
                for &r in requests {
                    let key = tick_key(r.time, false, keyed.len());
                    let ttls = context.scopes.ttls(context.scopes.scope(r), scenario);
                    keyed.push((key, Tick::Request { r, ttls }));
                }
                for &e in boundaries {
                    let key = tick_key(e.time, true, keyed.len());
                    let idle = idle_by_event.get(&e.id).copied();
                    let source = idle
                        .map(|i| self.periods[i].previous)
                        .or_else(|| {
                            let id = e.request.as_deref().unwrap_or("");
                            self.index.by_id.get(id).copied()
                        })
                        .unwrap_or(requests[0]);
                    let summary = self.summaries.by_event.get(&e.id).copied();
                    let id = summary.and_then(|s| s.request.as_deref()).unwrap_or("");
                    let tick = Tick::Boundary {
                        e,
                        idle,
                        ttls: context.scopes.ttls(context.scopes.scope(source), scenario),
                        summary,
                        linked: self.index.by_id.get(id).copied(),
                    };
                    keyed.push((key, tick));
                }
                for &i in &ps {
                    let p = &self.periods[i];
                    if p.boundary.is_none() && p.kind.status == PeriodStatus::Eligible {
                        let time = p.previous.time + if late { HOUR } else { EARLY };
                        keyed.push((tick_key(time, false, keyed.len()), Tick::Idle(i)));
                    }
                }
                keyed.sort_unstable_by_key(|(key, _)| *key);
                Session {
                    ticks: keyed.into_iter().map(|((time, ..), t)| (time, t)).collect(),
                    periods: ps,
                }
            })
            .collect()
    }

    /// Replay the runner's sessions with idle compaction on or off into `ledger`.
    fn run(
        &self,
        context: &Profiled<'r>,
        scenario: &Ttls,
        (on, mode): (bool, Mode),
        ledger: &mut RunState<'r>,
    ) {
        let periods = self.periods;
        let late;
        let sessions = if mode == Mode::Late {
            late = self.ticks(context, scenario, true);
            &late
        } else {
            &self.sessions
        };
        let catalog = self.catalog;
        let since = self.since;
        for session in sessions {
            let mut states = vec![State {
                weight: 1.0,
                path: Path {
                    offset: 0,
                    prefix: None,
                    time: None,
                    lifetime: HOUR,
                    retained: 0,
                    active: None,
                    input: None,
                    cohort: None,
                },
            }];
            for (time, tick) in &session.ticks {
                match *tick {
                    Tick::Idle(i) => {
                        if !on {
                            continue;
                        }
                        let item = &periods[i];
                        let time = *time;
                        if time > item.previous.time + item.gap_ms || time < since {
                            continue;
                        }
                        let unobserved = item.kind.outcome == PeriodOutcome::Unobserved;
                        let activation = match mode {
                            Mode::Fraction(f) if unobserved => f,
                            Mode::Closed if unobserved => 0.0,
                            Mode::Open if unobserved => 1.0,
                            _ => item
                                .activation
                                .expect("eligible periods have an activation"),
                        };
                        if activation == 0.0 {
                            continue;
                        }
                        let part = item
                            .previous
                            .parts
                            .iter()
                            .find(|p| is_message(p))
                            .expect("eligible periods follow a message");
                        let calibration = self.index.calibration.idle(item.previous, part);
                        let context_tokens = item.context_tokens;
                        let active = self.canonical[i];
                        let mut branched = Vec::with_capacity(states.len() * 2);
                        for state in states {
                            let weight = state.weight * activation;
                            let input = context_tokens.unwrap_or(0) + state.path.offset;
                            if item.threshold.is_some_and(|t| input < t) {
                                branched.push(state);
                                continue;
                            }
                            let usable = calibration.filter(|c| {
                                c.uniform
                                    && part.usage.cached_prefix().is_some()
                                    && item.window.is_some()
                                    && is_message(part)
                            });
                            let Some(c) = usable else {
                                ledger.charge(&unknown_cost(
                                        "no compatible linked summary and full post-compaction prefix calibration, or summary pricing cohort is ambiguous",
                                    ),
                                    weight,
                                );
                                branched.push(state);
                                continue;
                            };
                            let g = if mode == Mode::Larger {
                                &c.larger
                            } else {
                                &c.median
                            };
                            let sample = &c.samples[0];
                            let retained = (g.prefix - g.output).min(g.read);
                            let window = item.window.expect("usable calibration has a window");
                            if retained < 0 || g.prefix >= input || g.prefix >= window {
                                ledger.charge(&unknown_cost(
                                        "calibrated full post-compaction prefix does not shrink this eligible context",
                                    ),
                                    weight,
                                );
                                branched.push(state);
                                continue;
                            }
                            let same_cache = sample.summary.model == part.model
                                && sample.summary_request.provider == item.previous.provider
                                && sample.summary.speed == part.speed
                                && sample.summary.geo == part.geo;
                            let read = if same_cache && warm(time, state.path.time, HOUR) {
                                let full = part
                                    .usage
                                    .cached_prefix()
                                    .expect("usable calibration has a prefix");
                                input.min((full + state.path.offset).max(0))
                            } else {
                                0
                            };
                            let write = input - read;
                            let subagent = item.ttls.subagent;
                            let summary = BillingPart {
                                usage: Usage {
                                    input: Some(input + g.overhead),
                                    output: Some(g.output),
                                    read: Some(read),
                                    write: Some(write),
                                    write5m: Some(if subagent == Some(Ttl::FiveMinutes) {
                                        write
                                    } else {
                                        0
                                    }),
                                    write1h: Some(if subagent == Some(Ttl::OneHour) {
                                        write
                                    } else {
                                        0
                                    }),
                                    ..sample.summary.usage
                                },
                                ..sample.summary.clone()
                            };
                            let cost = match subagent {
                                None => unknown_cost("outside-main summary TTL is unresolved"),
                                Some(_) => price_part(catalog, sample.summary_request, &summary),
                            };
                            ledger.charge(&cost, weight);
                            if item.next.is_some() {
                                ledger.resumed += weight;
                            }
                            branched.push(State {
                                weight: state.weight * (1.0 - activation),
                                ..state
                            });
                            branched.push(State {
                                weight,
                                path: Path {
                                    offset: g.prefix
                                        - context_tokens.expect("eligible periods have a size"),
                                    prefix: Some(retained),
                                    time: if same_cache {
                                        Some(time)
                                    } else {
                                        state.path.time
                                    },
                                    lifetime: if same_cache {
                                        subagent.map_or(0, ttl_milliseconds)
                                    } else {
                                        state.path.lifetime
                                    },
                                    retained,
                                    active: Some(active),
                                    input: state.path.input,
                                    cohort: state.path.cohort,
                                },
                            });
                        }
                        states = merge(branched);
                    }
                    Tick::Boundary {
                        e,
                        idle,
                        ref ttls,
                        summary,
                        linked,
                    } => {
                        let billed: Vec<&BillingPart> = linked
                            .map(|l| l.parts.iter().filter(|p| p.kind.is_compaction()).collect())
                            .unwrap_or_default();
                        let summary_request = summary
                            .and_then(|s| s.request.as_deref())
                            .filter(|r| !r.is_empty());
                        let allocated = !ledger.charged.contains(&e.id)
                            && (summary_request.is_none()
                                || summary.is_some_and(|s| s.cost.total_usd != Some(Usd::ZERO)));
                        ledger.charged.insert(&e.id);
                        // Changed input to the observed summary under each carried context.
                        let extra = |state: &State| -> Option<Cost> {
                            let linked = linked.filter(|_| !billed.is_empty())?;
                            let costs: Vec<Cost> = billed
                                .iter()
                                .map(|&p| {
                                    let after = adjusted(p, state, linked, ttls.subagent);
                                    changed_cost(catalog, linked, p, after.as_deref())
                                })
                                .collect();
                            Some(add_costs(&costs))
                        };
                        if let Some(i) = idle {
                            let item = &periods[i];
                            let active = self.canonical[i];
                            let resumed_part = item
                                .next
                                .and_then(|n| n.parts.iter().find(|p| is_message(p)));
                            let full = resumed_part.and_then(|p| p.usage.cached_prefix());
                            let base = on.then(|| match (summary_request, linked) {
                                (Some(_), Some(linked)) => {
                                    let costs: Vec<Cost> = billed
                                        .iter()
                                        .map(|p| price_part(catalog, linked, p))
                                        .collect();
                                    add_costs(&costs)
                                }
                                _ => summary.map(|s| s.cost.clone()).unwrap_or_else(|| {
                                    unknown_cost("applied idle summary charge is unavailable")
                                }),
                            });
                            for state in &mut states {
                                state.path.input = None;
                                state.path.cohort = None;
                                if let Some(base) = &base {
                                    let extra = extra(state).unwrap_or_else(|| {
                                        if state.path.offset == 0 {
                                            zero_cost()
                                        } else {
                                            unknown_cost(
                                                "changed input to an unmatched observed summary cannot be priced",
                                            )
                                        }
                                    });
                                    let cost = if allocated {
                                        add_costs([base, &extra])
                                    } else {
                                        zero_cost()
                                    };
                                    if linked.map_or(e.time, |l| l.time) >= since {
                                        ledger.charge(&cost, state.weight);
                                    }
                                    if item.next.is_some() {
                                        ledger.resumed += state.weight;
                                    }
                                    state.path.offset = 0;
                                    state.path.active = None;
                                } else {
                                    if item.next.is_none() {
                                        state.path.active = None;
                                        continue;
                                    }
                                    match (e.pre_tokens, full) {
                                        (Some(pre), Some(full)) => state.path.offset += pre - full,
                                        _ => ledger.charge(&unknown_cost(
                                                "applied idle has no pre-context and full resumed-prefix geometry for the off path",
                                            ),
                                            state.weight,
                                        ),
                                    }
                                    let summary_output = billed
                                        .first()
                                        .and_then(|p| p.usage.output)
                                        .or(e.post_tokens)
                                        .or(full)
                                        .unwrap_or(0);
                                    state.path.retained = resumed_part
                                        .and_then(|p| p.usage.read)
                                        .unwrap_or(0)
                                        .min((full.unwrap_or(0) - summary_output).max(0));
                                    state.path.active = Some(active);
                                }
                            }
                        } else {
                            // Later observed compactions converge the paths. Charge their changed
                            // summary input before dropping the carried context difference.
                            for state in &mut states {
                                if allocated && state.path.offset != 0 && e.time >= since {
                                    let extra = extra(state).unwrap_or_else(|| {
                                        unknown_cost(
                                            "counterfactual input to a later unmatched compaction is unknown",
                                        )
                                    });
                                    ledger.charge(&extra, state.weight);
                                }
                                let path = &mut state.path;
                                path.offset = 0;
                                path.prefix = None;
                                path.active = None;
                                path.retained = 0;
                                path.input = None;
                                path.cohort = None;
                            }
                        }
                        states = merge(states);
                    }
                    Tick::Request { r, ref ttls } => {
                        let messages = r.parts.iter().filter(|p| is_conversation(p)).count();
                        let summary = self.summaries.requests.contains(&*r.id);
                        for state in &mut states {
                            for p in &r.parts {
                                if p.kind.is_compaction() && summary {
                                    continue;
                                }
                                if r.agent == Agent::Subagent || p.kind == PartKind::Advisor {
                                    continue;
                                }
                                let current = (
                                    r.provider.as_deref(),
                                    p.model.as_deref(),
                                    r.agent,
                                    p.speed.as_deref(),
                                    p.geo.as_deref(),
                                );
                                let conversation = is_conversation(p);
                                let s = &state.path;
                                let invalid = s.offset != 0
                                    && conversation
                                    && (messages != 1
                                        || s.cohort.is_some_and(|c| c != current)
                                        || s.input.is_some_and(|before| {
                                            p.usage.input.is_none_or(|input| input < before)
                                        }));
                                let next = if invalid {
                                    None
                                } else if messages == 1 {
                                    let ttl = if p.kind.is_compaction() {
                                        ttls.subagent
                                    } else {
                                        ttls.main
                                    };
                                    adjusted(p, state, r, ttl)
                                } else if s.offset == 0 {
                                    Some(Cow::Borrowed(p))
                                } else {
                                    None
                                };
                                if r.time >= since {
                                    let cost = changed_cost(catalog, r, p, next.as_deref());
                                    ledger.charge(&cost, state.weight);
                                }
                                if conversation {
                                    let path = &mut state.path;
                                    path.prefix =
                                        next.as_deref().and_then(|p| p.usage.cached_prefix());
                                    path.input = p.usage.input;
                                    path.cohort = Some(current);
                                    path.time = Some(r.time);
                                    path.lifetime = ttls.main.map_or(0, ttl_milliseconds);
                                }
                            }
                        }
                        states = merge(states);
                    }
                }
            }
            if on {
                for &i in &session.periods {
                    if periods[i].kind.status == PeriodStatus::Unknown {
                        let cost = unknown_cost(periods[i].kind.reason);
                        ledger.charge(&cost, 1.0);
                    }
                }
            }
        }
    }
}

/// One Claude profile's requests, events and controls, shared by every replay and owner.
struct Profiled<'a> {
    catalog: &'a Catalog,
    estimates: &'a IndexMap<Text, UsageEstimate>,
    all_summaries: &'a [CompactionCharge],
    summaries: Summaries<'a>,
    scopes: Scopes<'a>,
    since: Millis,
    now: Millis,
    /// Requests per session, in first-seen order of the time-sorted requests.
    groups: IndexMap<&'a str, Vec<&'a Request>>,
    /// Profile events indexed once for every window simulation and cache replay.
    window_events: WindowEvents<'a>,
    calibration: CompactionSamples<'a>,
    /// The sessions T3 could not settle to this line, which comparisons leave out.
    split: crate::t3::Split<'a>,
}

impl<'a> Profiled<'a> {
    /// Apply window controls per conversation, then replay every part's cache under `ttls`,
    /// keeping each selected part's charge when `parts` asks for it.
    fn replay(&self, ttls: &Ttls, windows: &[ScenarioWindow], parts: bool) -> Replay<'a> {
        let mut result = Replay {
            errors: vec![],
            failed: HashMap::default(),
            blocked: false,
            added: vec![],
            modeled: vec![],
            selected: if parts {
                Charges::Parts(vec![])
            } else {
                Charges::Stretches(vec![])
            },
            requests: vec![],
        };
        let mut others = Sum::new();
        let no_estimates = IndexMap::default();
        for (&session, group) in &self.groups {
            let source = group
                .iter()
                .copied()
                .find(|r| r.agent == Agent::Main && r.parts.iter().any(is_message))
                .unwrap_or(group[0]);
            let scope = self.scopes.scope(source);
            let policy = self.scopes.ttls(scope, ttls);
            let keys: Vec<&ScenarioWindow> = windows
                .iter()
                .filter(|w| {
                    w.models
                        .iter()
                        .any(|m| self.scopes.has_window(scope, w, m.as_deref()))
                })
                .collect();
            // Requests in one scope share every control, so check each scope once.
            let scopes: IndexSet<Scope> = group.iter().map(|r| self.scopes.scope(r)).collect();
            if scopes.iter().any(|&s| {
                self.scopes.ttls(s, ttls) != policy
                    || keys.iter().any(|w| {
                        w.models
                            .iter()
                            .any(|m| !self.scopes.has_window(s, w, m.as_deref()))
                    })
            }) {
                result.errors.push(POLICY_CHANGE.to_string());
                result.failed.insert(session, POLICY_CHANGE.to_string());
            }
            let settings: Vec<WindowSetting> = keys
                .iter()
                .map(|w| WindowSetting {
                    value: w.value,
                    models: &w.models,
                })
                .collect();
            let simulation = replay_windows(
                group.iter().copied(),
                &settings,
                &WindowOptions {
                    events: &self.window_events,
                    estimates: self.estimates,
                    catalog: self.catalog,
                    samples: &self.calibration,
                    since: self.since,
                    ttls: policy.clone(),
                    fresh: Default::default(),
                },
            );
            let extra = CacheBoundaries::new(&simulation.events);
            let options = ReplayOptions {
                estimates: if simulation.applied {
                    &no_estimates
                } else {
                    self.estimates
                },
                catalog: self.catalog,
                ttls: ReplayTtls {
                    main: policy.main,
                    subagent: policy.subagent,
                    unknown: None,
                },
                since: self.since,
                cold_prefixes: false,
                estimated_parts: Some(&simulation.estimated_parts),
                attempt_scenario: Default::default(),
                fixed_ttls: None,
            };
            // Each request's replayed parts, which a replay yields together and in order;
            // None while they match its recorded parts.
            let mut replaced: Vec<Option<Vec<BillingPart>>> =
                Vec::with_capacity(simulation.requests.len());
            {
                let mut items = replay_parts(
                    simulation.requests.iter().map(AsRef::as_ref),
                    [&self.window_events.cache, &extra],
                    &options,
                )
                .peekable();
                for r in &simulation.requests {
                    // Requests the windows left alone still carry an unapplied usage estimate.
                    let estimate = if simulation.applied {
                        None
                    } else {
                        self.estimates.get(&r.id).and_then(|e| e.part.as_ref())
                    };
                    let base = estimate.map_or(r.parts.as_slice(), std::slice::from_ref);
                    let mut parts: Option<Vec<BillingPart>> = estimate.map(|_| base.to_vec());
                    while let Some(item) = items.next_if(|i| std::ptr::eq(i.request, &**r)) {
                        if item.selected {
                            let cost = item.components.total();
                            match &mut result.selected {
                                Charges::Parts(parts) => parts.push(Selected {
                                    part: item.part,
                                    request: item.request.id.clone(),
                                    cost,
                                }),
                                Charges::Stretches(stretches) => {
                                    if item.p.kind.is_compaction() {
                                        stretches.push(Stretch {
                                            others: std::mem::take(&mut others).cost(),
                                            compaction: Some((item.request.id.clone(), cost)),
                                        });
                                    } else {
                                        others.add(&cost);
                                    }
                                }
                            }
                        }
                        if item.p != base[item.part] || parts.is_some() {
                            parts.get_or_insert_with(|| base.to_vec())[item.part] = item.p;
                        }
                    }
                    replaced.push(parts.filter(|parts| *parts != r.parts));
                }
                debug_assert!(items.next().is_none(), "replays follow their requests");
            }
            result
                .requests
                .extend(
                    simulation
                        .requests
                        .into_iter()
                        .zip(replaced)
                        .map(|(mut r, parts)| {
                            if let Some(parts) = parts {
                                r.to_mut().parts = parts;
                            }
                            r
                        }),
                );
            if let Some(&error) = simulation.errors.first() {
                result.failed.entry(session).or_insert_with(|| error.into());
            }
            result.modeled.extend(simulation.events);
            result
                .added
                .extend(simulation.added.into_iter().map(|a| a.summary_cost));
            result
                .errors
                .extend(simulation.errors.into_iter().map(String::from));
        }
        if let Charges::Stretches(stretches) = &mut result.selected {
            stretches.push(Stretch {
                others: others.cost(),
                compaction: None,
            });
        }
        result.requests.sort_by(|a, b| {
            a.time
                .cmp(&b.time)
                .then_with(|| locale_compare(&a.id, &b.id))
        });
        result
    }

    /// Classify each of `owner`'s request gaps and estimate unobserved activation by cohort.
    /// One session's periods for `owner`, before their activation.
    fn session_periods<'r>(
        &self,
        index: &ReplayIndex<'r>,
        (session, group): (&'r str, &[&'r Request]),
        ttls: &Ttls,
        lookup: &HashMap<WindowKey<'_>, Option<i64>>,
        owner: &SettingOwner,
    ) -> Vec<Period<'r>> {
        let mut periods = vec![];
        let events = ReplayIndex::session(&index.events, session);
        let boundaries: Vec<&StructuralEvent> = events
            .iter()
            .copied()
            .filter(|e| {
                e.kind == EventKind::Compaction && e.idle_attribution == IdleAttribution::Notice
            })
            .collect();
        let mut boundary_index = 0;
        let mut settings_index = 0;
        let mut activity_index = 0;
        let mut turn_start = Millis::MIN;
        let mut turn_end = Millis::MIN;
        let mut pending: HashSet<&Id> = HashSet::default();
        let mut old: HashMap<&str, &Scalar> = HashMap::default();
        for (position, &r) in group.iter().enumerate() {
            let scope = self.scopes.scope(r);
            let c = self.scopes.control(scope);
            if &c.owner != owner {
                continue;
            }
            let next = group.get(position + 1).copied();
            let end = next.map_or(self.now, |n| n.time);
            if end < self.since || r.time + EARLY < self.since || end <= r.end_time {
                continue;
            }
            let gap_ms = end - r.time;
            let p = r
                .parts
                .iter()
                .find(|p| is_conversation(p))
                .expect("conversation requests have a conversation part");
            while boundary_index < boundaries.len() && boundaries[boundary_index].time <= r.time {
                boundary_index += 1;
            }
            let boundary = boundaries
                .get(boundary_index)
                .copied()
                .filter(|b| b.time <= end);
            while settings_index < events.len() && events[settings_index].time <= r.time {
                let e = events[settings_index];
                settings_index += 1;
                if e.kind == EventKind::Settings {
                    old.extend(e.settings.iter().map(|(k, v)| (k.as_str(), v)));
                }
            }
            let flag_state = if FLAG_FREE.met(r.version.as_deref()) {
                Some("not-required")
            } else {
                match old.get("idleCompactionAvailable") {
                    Some(Scalar::Bool(true)) => Some("true"),
                    Some(Scalar::Bool(false)) => Some("false"),
                    _ => None,
                }
            };
            let context_tokens = match (p.usage.input, p.usage.output) {
                (Some(input), Some(output)) => Some(input + output),
                _ => None,
            };
            let native = self.scopes.window(scope, p.model.as_deref());
            let window = if Needs::claude(1, native.minimum_claude_patch.unwrap_or(288))
                .met(r.version.as_deref())
            {
                lookup
                    .get(&(&native.owner, p.model.as_deref(), native.value))
                    .copied()
                    .flatten()
            } else {
                None
            };
            let period_ttls = self.scopes.ttls(scope, ttls);
            while activity_index < events.len() && events[activity_index].time <= r.time + EARLY {
                let e = events[activity_index];
                activity_index += 1;
                match e.kind {
                    EventKind::TurnStart => {
                        pending.clear();
                        turn_start = e.time;
                    }
                    EventKind::TurnEnd => {
                        pending.clear();
                        turn_end = e.time;
                    }
                    EventKind::ToolStart => {
                        pending.insert(e.tool_id.as_ref().unwrap_or(&e.id));
                    }
                    EventKind::ToolEnd => {
                        if let Some(id) = &e.tool_id {
                            pending.remove(id);
                        }
                    }
                    _ => {}
                }
            }
            let interrupted =
                turn_start > r.end_time && turn_start < end && turn_start < r.time + EARLY;
            let main_5m = period_ttls.main == Some(Ttl::FiveMinutes);
            let client = client(r);
            let busy = !pending.is_empty() || interrupted || r.end_time >= r.time + EARLY;
            let below = matches!((context_tokens, c.threshold), (Some(t), Some(min)) if t < min);
            let narrow = matches!((window, c.threshold), (Some(w), Some(min)) if w <= min);
            let flag_off = flag_state.is_none_or(|f| f == "false");
            let (status, reason) = if gap_ms < EARLY {
                (
                    PeriodStatus::Censored,
                    if next.is_some() {
                        "return precedes the estimated near-expiry trigger"
                    } else {
                        "final observation has not reached the estimated idle trigger; no session end inferred"
                    },
                )
            } else if main_5m
                || c.auto_compact == Some(false)
                || client == Client::Unsupported
                || busy
                || below
                || narrow
            {
                (
                    PeriodStatus::Ineligible,
                    if main_5m {
                        "main TTL is 5m"
                    } else if c.auto_compact == Some(false) {
                        "automatic compaction is disabled"
                    } else if client == Client::Unsupported {
                        "SDK/headless/remote/subagent client is outside the confirmed interactive policy"
                    } else if busy {
                        "tool wait or active turn interrupts the idle interval"
                    } else if below {
                        "context is below the effective idle threshold"
                    } else {
                        "auto-compact window removes the eligible size band"
                    },
                )
            } else if !c.resolved
                || period_ttls.main.is_none()
                || context_tokens.is_none()
                || p.kind == PartKind::Unknown
                || c.threshold.is_none()
                || window.is_none()
                || (boundary.is_none()
                    && (client != Client::Supported
                        || !TOGGLE.met(r.version.as_deref())
                        || flag_off))
            {
                (
                    PeriodStatus::Unknown,
                    "effective threshold/window/TTL, input size, interactive execution, version or pre-2.1.314 flag availability is unresolved",
                )
            } else {
                (
                    PeriodStatus::Eligible,
                    "interactive request gap under current native prerequisites; open-and-awake activation is estimated",
                )
            };
            let known_on = old.get("idleCompaction") == Some(&&Scalar::Bool(true))
                && matches!(old.get("promptCacheTtl"), Some(Scalar::Text(t)) if t == "1h")
                && old.get("autoCompactEnabled") == Some(&&Scalar::Bool(true))
                && !flag_off;
            let eligible = status == PeriodStatus::Eligible;
            periods.push(Period {
                previous: r,
                next,
                boundary,
                known_on,
                window,
                threshold: c.threshold,
                ttls: period_ttls,
                context_tokens,
                gap_ms,
                kind: PeriodKind {
                    status,
                    reason,
                    return_timing: if next.is_none() {
                        ReturnTiming::Final
                    } else if (EARLY..=HOUR).contains(&gap_ms) {
                        ReturnTiming::NearExpiry
                    } else if gap_ms < HOUR {
                        ReturnTiming::BeforeExpiry
                    } else {
                        ReturnTiming::AfterExpiry
                    },
                    outcome: if boundary.is_some() {
                        PeriodOutcome::Applied
                    } else if known_on && next.is_some() {
                        PeriodOutcome::NotApplied
                    } else {
                        PeriodOutcome::Unobserved
                    },
                },
                confirmed: eligible && turn_end >= r.end_time && turn_end < r.time + EARLY,
                flag_state,
                activation: None,
            });
        }
        periods
    }

    /// Compare idle on and off for `owner` in one replayed TTL/window configuration.
    fn scenario(
        &self,
        replay: &Replay,
        index: &ReplayIndex,
        owner: &SettingOwner,
        ttls: &Ttls,
        windows: &[ScenarioWindow],
        baseline: &str,
    ) -> IdleScenario {
        let lookup = window_lookup(windows);
        // Each pass builds one session's periods at a time and drops them after it.
        let sessions = || {
            index
                .conversations
                .iter()
                .map(|(&session, group)| {
                    let periods =
                        self.session_periods(index, (session, group), ttls, &lookup, owner);
                    (session, replay.failed.get(session), periods)
                })
                .filter(|(_, _, periods)| !periods.is_empty())
        };
        // The first pass finds what needs every period but not their activation.
        let mut cohorts = Cohorts::default();
        let mut counts = PeriodCounts::default();
        // Context sizes in first-seen order.
        let mut sizes: IndexSet<Option<i64>> = IndexSet::default();
        let mut idle_events: HashSet<&Id> = HashSet::default();
        let mut applicable = false;
        for (session, _, periods) in sessions() {
            // A session T3 could not settle may be another owner's, so it calibrates none of
            // this line's activation, as the pairing leaves its cost out.
            if self.split.left_out(session).is_none() {
                count_cohorts(&periods, &mut cohorts);
            }
            for p in &periods {
                counts.add(p.kind, p.confirmed);
                sizes.insert(p.context_tokens);
                if let Some(b) = p.boundary {
                    idle_events.insert(&b.id);
                }
                applicable = applicable
                    || p.ttls.main != Some(Ttl::FiveMinutes)
                        && self
                            .scopes
                            .control(self.scopes.scope(p.previous))
                            .auto_compact
                            != Some(false)
                        && match (p.window, p.threshold) {
                            (Some(window), Some(threshold)) => window > threshold,
                            _ => true,
                        };
            }
        }
        let activation_cohorts: Vec<ActivationCohort> = cohorts.values().cloned().collect();
        let idle_requests: HashSet<&str> = self
            .all_summaries
            .iter()
            .filter(|s| idle_events.contains(&s.event) && s.cost.total_usd != Some(Usd::ZERO))
            .filter_map(|s| s.request.as_deref().filter(|r| !r.is_empty()))
            .collect();
        let mut common = Sum::new();
        let Charges::Stretches(stretches) = &replay.selected else {
            unreachable!("native idle replays total their charges");
        };
        for s in stretches {
            common.add(&s.others);
            if let Some((request, cost)) = &s.compaction
                && !idle_requests.contains(&**request)
            {
                common.add(cost);
            }
        }
        for s in self.all_summaries {
            if s.request.as_deref().is_none_or(str::is_empty)
                && !idle_events.contains(&s.event)
                && index.selected_events.contains(&s.event)
            {
                common.add(&s.cost);
            }
        }
        for r in &replay.requests {
            if r.time >= self.since {
                common.add(&server_cost(r));
            }
        }
        for cost in &replay.added {
            common.add(cost);
        }
        let common = common.cost();
        // The second pass runs every fixed mode, one session at a time.
        const MODES: [(bool, Mode); 6] = [
            (false, Mode::Point),
            (true, Mode::Point),
            (true, Mode::Closed),
            (true, Mode::Open),
            (true, Mode::Larger),
            (true, Mode::Late),
        ];
        let mut states = MODES.map(|_| RunState::new());
        // Whether idle compaction could change each session: a period that could trigger, or
        // an applied one that off undoes.
        let mut acting: Vec<bool> = vec![];
        let mut left_out: Vec<Option<Option<f64>>> = vec![];
        for (session, failed, mut periods) in sessions() {
            left_out.push(self.split.left_out(session));
            acting.push(periods.iter().any(|p| {
                matches!(
                    p.kind.status,
                    PeriodStatus::Eligible | PeriodStatus::Unknown
                ) || p.boundary.is_some()
            }));
            activate(&mut periods, &cohorts);
            let runner = Runner::new(self, index, &periods, ttls);
            for (state, mode) in states.iter_mut().zip(MODES) {
                runner.run(self, ttls, mode, state);
                state.end_session(failed);
            }
        }
        let [off, on, closed, open, larger, late] = states.map(RunState::finish);
        // A fraction's run needs every session again, so it builds them again.
        let run = |mode: Mode| {
            let mut state = RunState::new();
            for (_, failed, mut periods) in sessions() {
                activate(&mut periods, &cohorts);
                let runner = Runner::new(self, index, &periods, ttls);
                runner.run(self, ttls, (true, mode), &mut state);
                state.end_session(failed);
            }
            state.finish()
        };
        // Each run is paired with off session by session, so a few unpriced sessions are
        // extrapolated over instead of hiding the comparison.
        let pair = |r: &Run| {
            let sessions = r.sessions.iter().zip(&off.sessions).zip(&acting);
            let sessions = sessions.zip(&left_out);
            let (delta, coverage) =
                paired(sessions.map(|(((on, off), &a), &out)| (on, off, a, out)));
            (delta.filter(|_| !replay.blocked), coverage)
        };
        let delta = |r: &Run| pair(r).0;
        let closed = delta(&closed);
        let open = delta(&open);
        let mut lifetime_break_even_fraction = None;
        if let (Some(closed), Some(open)) = (closed.map(|e| e.usd), open.map(|e| e.usd)) {
            if closed == 0.0 {
                lifetime_break_even_fraction = Some(0.0);
            } else if open == 0.0 {
                lifetime_break_even_fraction = Some(1.0);
            } else if sign(closed) != sign(open) {
                let mut low = 0.0;
                let mut high = 1.0;
                loop {
                    let middle = (low + high) / 2.0;
                    if high - low <= f64::EPSILON {
                        lifetime_break_even_fraction = Some(middle);
                        break;
                    }
                    let Some(value) = delta(&run(Mode::Fraction(middle))).map(|e| e.usd) else {
                        break;
                    };
                    if value == 0.0 {
                        lifetime_break_even_fraction = Some(middle);
                        break;
                    }
                    if sign(value) == sign(closed) {
                        low = middle;
                    } else {
                        high = middle;
                    }
                }
            }
        }
        let larger_summary_delta = delta(&larger);
        let late_trigger_delta = delta(&late);
        let unknown: IndexSet<&str> = replay
            .errors
            .iter()
            .map(String::as_str)
            .chain(on.adjustment.unknown.iter().map(Unknown::reason))
            .chain(off.adjustment.unknown.iter().map(Unknown::reason))
            .collect();
        let unknown: Vec<String> = unknown.into_iter().map(String::from).collect();
        let (delta, coverage) = pair(&on);
        let delta_usd = delta.map(|d| d.usd);
        // Priced in full, the pairs add up to the aggregate difference.
        debug_assert!(
            coverage.priced < coverage.total
                || coverage.left_out > 0
                || replay.blocked
                || (delta_usd.unwrap()
                    - difference(&on.adjustment, &off.adjustment)
                        .total_usd
                        .expect("every session priced")
                        .to_f64())
                .abs()
                    < 1e-6
        );
        let elapsed = self.now - self.since;
        IdleScenario {
            baseline: baseline.to_string(),
            applicable,
            ttls: ttls.clone(),
            windows: windows.to_vec(),
            periods: counts,
            cost: OnOff {
                off: add_costs([&common, &off.adjustment]),
                on: add_costs([&common, &on.adjustment]),
            },
            delta,
            coverage,
            monthly_delta: delta
                .filter(|_| elapsed > 0)
                .map(|d| d.scale(monthly(1.0, Some(self.since), Some(self.now)))),
            context_sizes: sizes.into_iter().collect(),
            activation_cohorts,
            sensitivity: IdleSensitivity {
                closed_delta: closed,
                open_delta: open,
                larger_summary_delta,
                late_trigger_delta,
                lifetime_break_even_fraction,
                reread_break_even_usd_per_resumed_summary: delta_usd
                    .filter(|&d| d < 0.0)
                    .and_then(|_| saving_per_resumed(&on, &off)),
            },
            adjustment: OnOff {
                on: on.adjustment,
                off: off.adjustment,
            },
            unknown,
        }
    }
}

/// What on saves per expected resumed summary over the sessions priced both ways, so the
/// summaries counted match the saving; None when none resumed or on saves nothing there.
fn saving_per_resumed(on: &Run, off: &Run) -> Option<f64> {
    let mut saving = Usd::ZERO;
    let mut resumed = 0.0;
    for ((on, off), r) in on.sessions.iter().zip(&off.sessions).zip(&on.resumed) {
        if let (Some(on), Some(off)) = (on.total_usd, off.total_usd) {
            saving += off - on;
            resumed += r;
        }
    }
    let saving = saving.to_f64();
    (resumed > 0.0 && saving > 0.0).then(|| saving / resumed)
}

/// Profile events followed by modeled window boundaries, in stable time order.
fn all_events<'e>(
    events: &[&'e StructuralEvent],
    modeled: &'e [StructuralEvent],
) -> Vec<&'e StructuralEvent> {
    let mut all: Vec<&StructuralEvent> = events.iter().copied().chain(modeled).collect();
    all.sort_by_key(|e| e.time);
    all
}

/// Whether the latest recorded settings for `r`'s session at its time made idle compaction available.
fn historically_available(events: &[&StructuralEvent], r: &Request) -> bool {
    let mut value = None;
    for e in events {
        if e.time > r.time {
            break;
        }
        if e.kind == EventKind::Settings
            && e.origins.iter().any(|o| *o.session == *r.session)
            && let Some(v) = e.settings.get("idleCompactionAvailable")
        {
            value = Some(v);
        }
    }
    value == Some(&Scalar::Bool(true))
}

/// Compare idle compaction on and off for each Claude profile.
pub fn idle_checks(options: &IdleOptions) -> Vec<IdleCheck> {
    let mut checks = Vec::new();
    let native = options
        .scan
        .profiles
        .iter()
        .filter(|p| p.harness == Harness::Claude && p.t3.is_none());
    // Profiles share a line when the TTLs and windows the idle replay applies match too.
    let owner = |p: &Profile| {
        let idle = p.idle.as_ref().map_or_else(
            || crate::rows::Key::Profile(p.id.clone()),
            |i| crate::rows::key(p, &i.owner),
        );
        idle.with(crate::rows::compaction(p))
    };
    for group in crate::rows::groups(native, owner) {
        profile_checks(options, &group, &mut checks);
    }
    checks
}

/// Window controls shared by the idle and keepalive policy baselines.
fn current_windows(scopes: &Scopes, main: &[&Request]) -> Vec<ScenarioWindow> {
    let models: IndexSet<Option<&str>> = main
        .iter()
        .flat_map(|r| r.parts.iter().filter(|p| is_conversation(p)))
        .map(|p| p.model.as_deref())
        .collect();
    // Distinct effective triggers can share one editable setting.
    let main_scopes: IndexSet<Scope> = main.iter().map(|r| scopes.scope(r)).collect();
    let mut current_windows: Vec<ScenarioWindow> = vec![];
    let mut seen: HashSet<(SettingOwner, Option<&str>, Option<i64>)> = HashSet::default();
    for &scope in &main_scopes {
        for &model in &models {
            let c = scopes.window(scope, model);
            if seen.insert((c.owner.clone(), model, c.value)) {
                current_windows.push(ScenarioWindow {
                    owner: c.owner.clone(),
                    models: vec![model.map(Text::from)],
                    current: c.value,
                    value: c.value,
                });
            }
        }
    }
    current_windows
}

/// Apply exactly the same window recommendations to idle compaction and keepalive.
pub(crate) fn recommended_windows(
    scopes: &Scopes,
    main: &[&Request],
    checks: &[&CompactionCheck],
) -> Vec<ScenarioWindow> {
    let profile = scopes.profile;
    let current_windows = current_windows(scopes, main);
    let recommended_windows: Vec<ScenarioWindow> = current_windows
        .iter()
        .map(|w| {
            // Two names for one settings file, such as a symlinked home's, are one owner.
            let owner = crate::rows::canonical(&w.owner);
            let check = checks.iter().find(|c| {
                c.base.profiles.contains(&profile.id)
                    && (c.base.owner == w.owner || crate::rows::canonical(&c.base.owner) == owner)
            });
            ScenarioWindow {
                value: match check {
                    Some(c) if c.base.action == Action::Change => c.base.recommended,
                    _ => w.value,
                },
                ..w.clone()
            }
        })
        .collect();
    recommended_windows
}

/// The TTLs a replay after the recommendations uses: each bucket's recommended TTL where its
/// check says Change, else `current`. Advisory recommendations stay unapplied, as `doctor`
/// offers no change for them.
pub(crate) fn ttls_after(current: Ttls, profile: &Profile, checks: &[&TtlCheck]) -> Ttls {
    let mut ttls = current;
    for c in checks {
        if c.base.profiles.contains(&profile.id) && c.base.action == Action::Change {
            *ttls.get_mut(c.bucket) = c.base.recommended;
        }
    }
    ttls
}

/// Idle checks for each owning idle control of one line's native Claude profiles.
fn profile_checks<'a>(
    options: &IdleOptions<'a>,
    group: &crate::rows::Group<'a>,
    checks: &mut Vec<IdleCheck>,
) {
    let scan = options.scan;
    let profile = group.lead;
    let in_profile = |profiles: &[String]| group.covers(profiles);
    let History {
        requests,
        mut events,
    } = History::new(scan, group);
    let main: Vec<&Request> = scan
        .requests
        .iter()
        .filter(|r| {
            in_profile(&r.profiles) && r.agent == Agent::Main && r.parts.iter().any(is_conversation)
        })
        .collect();
    let Some(first) = main.iter().map(|r| r.time).min() else {
        return;
    };
    events.sort_by_key(|e| e.time);
    let since = options.since.unwrap_or(first);
    let now = options.now;
    let mut groups: IndexMap<&str, Vec<&Request>> = IndexMap::default();
    for &r in &requests {
        groups.entry(&*r.session).or_default().push(r);
    }
    let mut summaries = Summaries {
        by_event: HashMap::default(),
        requests: HashSet::default(),
    };
    for s in options.summaries {
        summaries.by_event.insert(&s.event, s);
        if let Some(r) = s.request.as_deref().filter(|r| !r.is_empty()) {
            summaries.requests.insert(r);
        }
    }
    let mut installs = crate::version::installs(&group.members, requests.iter().copied());
    let profiled = Profiled {
        catalog: options.catalog,
        estimates: options.estimates,
        all_summaries: options.summaries,
        summaries,
        scopes: Scopes::new(group),
        since,
        now,
        groups,
        window_events: WindowEvents::new(events.iter().copied()),
        calibration: compaction_samples(
            options.catalog,
            &requests,
            &events,
            options.summaries,
            &installs,
        ),
        split: crate::t3::Split::new(&scan.profiles, &scan.requests, &group.ids, Some(since)),
    };
    // Only interactive installs read the native idle toggle.
    installs.retain(|i| i.interactive);
    let scopes = &profiled.scopes;
    let current_windows = current_windows(scopes, &main);
    let recommended_windows = recommended_windows(scopes, &main, options.windows);
    let current_ttls = PerBucket {
        main: profile.ttl.main.value,
        subagent: profile.ttl.subagent.value,
    };
    let after_ttls = ttls_after(current_ttls.clone(), profile, options.ttls);
    // Each owner keeps its first position and its last request's control.
    let mut controls: IndexMap<&SettingOwner, &IdleControl> = IndexMap::default();
    for r in &main {
        let c = scopes.control(scopes.scope(r));
        controls.insert(&c.owner, c);
    }
    // Each replay covers the whole history, so the current one is released before the next.
    let current_settings: Vec<IdleScenario> = {
        let current = profiled.replay(&current_ttls, &current_windows, false);
        let current_events = all_events(&events, &current.modeled);
        let current_index = ReplayIndex::new(
            &current.requests,
            &current_events,
            &profiled.calibration,
            since,
        );
        controls
            .keys()
            .map(|&owner| {
                profiled.scenario(
                    &current,
                    &current_index,
                    owner,
                    &current_ttls,
                    &current_windows,
                    "idle on/off at current TTL and current window controls",
                )
            })
            .collect()
    };
    let recommended = profiled.replay(&after_ttls, &recommended_windows, false);
    let recommended_events = all_events(&events, &recommended.modeled);
    let recommended_index = ReplayIndex::new(
        &recommended.requests,
        &recommended_events,
        &profiled.calibration,
        since,
    );
    let history_profiles: IndexSet<&String> = main.iter().flat_map(|r| r.profiles.iter()).collect();
    let request_ids: HashSet<&str> = requests.iter().map(|r| &*r.id).collect();
    let usage_estimates: Vec<UsageEstimate> = options
        .estimates
        .values()
        .filter(|e| request_ids.contains(&*e.request))
        .cloned()
        .collect();
    let elapsed = now - since;
    for ((&owner, &c), current_settings) in controls.iter().zip(current_settings) {
        let after = profiled.scenario(
            &recommended,
            &recommended_index,
            owner,
            &after_ttls,
            &recommended_windows,
            "idle on/off after applicable TTL and compaction-window changes; independent savings are not additive",
        );
        let delta = after.delta.map(|d| d.usd);
        // Equal costs are not evidence for either value, such as when no idle gap
        // was long enough to trigger a summary.
        let winner = delta.filter(|&d| d != 0.0).map(|d| d < 0.0);
        let recent = main
            .iter()
            .rev()
            .find(|r| &scopes.control(scopes.scope(r)).owner == owner)
            .expect("every owner comes from a main request");
        // The toggle needs 2.1.290, and the server's flag until 2.1.314 drops it.
        let needs = if historically_available(&events, recent) {
            TOGGLE
        } else {
            FLAG_FREE
        };
        // Only an interactive client compacts when idle. Its install is the same binary in
        // every project, so the owner's scope picks which toggle applies but not which
        // request shows the version.
        let gate = needs.gate(&installs);
        let unlocked = c.resolved
            && c.value.is_some()
            && client(recent) == Client::Supported
            && after.applicable;
        let applicable = unlocked && gate.held.is_none();
        let upgrade = gate.advice.filter(|_| unlocked);
        let savings = match (delta, c.value) {
            (Some(delta), Some(_)) => Some(if winner == c.value { 0.0 } else { delta.abs() }),
            _ => None,
        };
        let margin = after
            .delta
            .and_then(|d| d.margin)
            .filter(|_| savings.is_some_and(|s| s != 0.0));
        let break_even = after.sensitivity.lifetime_break_even_fraction.map(|f| {
            let f = Number::from_f64(f).expect("a fraction is finite");
            format!(
                "uncertain-period open/awake activation fraction {} is a modeled break-even between the stated closure/open endpoints",
                crate::exposure::number(&f)
            )
        });
        let mut uncertainty: IndexSet<String> = [
            "missing applied boundaries do not prove that unlogged or discarded summaries never ran; their unobserved charges are not measured or included as known zero, and can change this conditional API-price estimate",
            "native transcripts do not establish historical idle settings, feature-flag fetch state or closed/asleep client lifetime; precomputed alone is not idle attribution",
            "sessions where unknown eligibility, missing full-prefix calibration or a failed replay leaves on or off unpriced are extrapolated from the priced sessions idle compaction could act on, assuming they resemble each other; sessions it could not act on count exactly",
            "Desktop labels alone do not establish local execution; CLI labels require REPL provenance; T3 proactive policies are outside this native check",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        if !applicable {
            uncertainty.insert(if !after.applicable {
                "idle compaction is inapplicable after TTL/window recommendations or disabled automatic compaction".into()
            } else {
                "effective ownership or current native version/flag support is unresolved; this is advisory".into()
            });
        }
        uncertainty.extend(after.unknown.iter().cloned());
        let threshold = c
            .threshold
            .map_or_else(|| "unknown".to_string(), |t| t.to_string());
        let check = IdleCheck {
            base: CheckBase {
                profile: profile.id.clone(),
                profiles: group.ids.clone(),
                history_profiles: history_profiles.iter().map(|p| p.to_string()).collect(),
                evidence: if delta.is_none() {
                    Evidence::Unknown
                } else {
                    Evidence::Estimated
                },
                action: match winner {
                    Some(winner) if applicable => {
                        if Some(winner) == c.value {
                            Action::Keep
                        } else {
                            Action::Change
                        }
                    }
                    _ => Action::Advisory,
                },
                current: c.value,
                recommended: if after.applicable { winner } else { None },
                owner: owner.clone(),
                since: Some(since),
                until: Some(now),
                window_basis: if options.since.is_none() {
                    "available transcript window replayed under today's settings; historical on/off state is used only where recorded"
                } else {
                    "explicit --since window replayed under today's settings; historical on/off state is used only where recorded"
                }
                .into(),
                baseline: after.baseline.clone(),
                requests: main.iter().filter(|r| r.time >= since).count() as u64,
                coverage: Some(after.coverage),
                savings_usd: savings,
                margin,
                monthly_savings_usd: savings
                    .filter(|_| elapsed > 0)
                    .map(|s| crate::report::monthly(s, Some(since), Some(now))),
                break_even,
                assumptions: vec![
                    c.reason.clone(),
                    format!(
                        "effective idle threshold {threshold}; owner {}; threshold tuning is outside this check",
                        c.threshold_owner
                    ),
                    "delta is on cost minus off cost over the entire selected window, including final unresumed summaries; the aggregate point estimate decides, with a zero tie retaining the current value".into(),
                    "documented near-expiry trigger is modeled at 90% of one hour from inspected native v2.1.316; one-hour trigger sensitivity covers near-expiry returns; this timing is estimated for other versions and is not a documented timer control".into(),
                    "summary-to-resume delay uses that estimated trigger, never boundary time or durationMs; summary input reads the prior warm prefix and writes new context at the outside-main TTL".into(),
                    "hypothetical summaries use cohort median linked billed output and full first resumed cache prefix, including system/project/retained/new context, plus observed incremental growth; maxima supply summary-size sensitivity".into(),
                    "unchanged system/project prefix is estimated from post-compaction reads; actual resumed usage takes precedence for an applied idle; altered prefixes reuse only within their chosen lifetime and cannot inherit external warming beyond the unchanged prefix".into(),
                    "context changes carry forward through later requests and reprice context tiers and later summaries until an observed compaction converges the paths; observed summary usage and unmatched proxies are charged once".into(),
                    "activation transfers only within the same known version/client/flag cohort; without comparable recorded known-on outcomes the deciding fallback leaves the client open and awake; final periods incur one expected summary with no assumed return benefit".into(),
                    "closed/open sensitivity changes unobserved activation once, without a second lifetime probability; a bracketed break-even replays a common uncertain activation fraction, including sequential context changes; no bracket is not proof that no internal crossing exists".into(),
                    "fixed transcript behavior holds outputs, tools and incremental growth constant; lost detail can cause extra re-reads, whose per-resumed-summary break-even is a caveat, not an unbounded veto".into(),
                ],
                uncertainty: uncertainty.into_iter().collect(),
                sources: SOURCES
                    .iter()
                    .chain(PRICE_SOURCES.iter())
                    .map(|s| s.to_string())
                    .collect(),
                upgrade,
            },
            bucket: "main",
            threshold: c.threshold,
            current_settings,
            after_recommendations: after,
            usage_estimates: usage_estimates.clone(),
        };
        checks.push(check);
    }
}

/// Compare T3's policies with the shared summary calibration and provider pricing owners.
pub fn t3_idle_checks(options: &IdleOptions<'_>) -> Vec<crate::model::T3IdleCheck> {
    use crate::model::T3IdleCheck;
    let mut checks = Vec::new();
    let instances = options
        .scan
        .profiles
        .iter()
        .filter(|p| p.harness == Harness::Claude && p.t3.is_some());
    // Instances that inherit T3's global policy share it, and share a line when the native
    // TTLs and windows the replay applies are the same too.
    let owner = |p: &Profile| {
        let idle = &p.t3.as_ref().expect("a T3 instance").idle_owner;
        let policy = SettingOwner::new(idle.site.clone());
        crate::rows::key(p, &policy).with(crate::rows::compaction(p))
    };
    for group in crate::rows::groups(instances, owner) {
        let profile = group.lead;
        let instance = profile.t3.as_ref().expect("a T3 instance");
        // T3 prunes its event log, so the proactive mode can be priced only after the
        // boundary; every mode is compared over that same window.
        let retained = instance.retained_since;
        let options = &IdleOptions {
            since: options.since.max(retained),
            ..*options
        };
        let History { requests, events } = History::new(options.scan, &group);
        let installs = crate::version::installs(&group.members, requests.iter().copied());
        let samples = compaction_samples(
            options.catalog,
            &requests,
            &events,
            options.summaries,
            &installs,
        );
        let first = requests.iter().map(|r| r.time).min();
        let since = options.since.or(first);
        let mut groups = IndexMap::default();
        for &r in &requests {
            groups.entry(&*r.session).or_insert_with(Vec::new).push(r);
        }
        let profiled = Profiled {
            catalog: options.catalog,
            estimates: options.estimates,
            all_summaries: options.summaries,
            summaries: Summaries {
                by_event: HashMap::default(),
                requests: HashSet::default(),
            },
            scopes: Scopes::new(&group),
            since: since.unwrap_or(options.now),
            now: options.now,
            groups,
            window_events: WindowEvents::new(events.iter().copied()),
            calibration: samples,
            split: crate::t3::Split::new(
                &options.scan.profiles,
                &options.scan.requests,
                &group.ids,
                since,
            ),
        };
        let current_windows = current_windows(&profiled.scopes, &requests);
        let after_windows = recommended_windows(&profiled.scopes, &requests, options.windows);
        let unresolved_windows: IndexSet<String> = requests
            .iter()
            .flat_map(|r| {
                r.parts
                    .iter()
                    .filter(|p| is_conversation(p))
                    .filter_map(|p| {
                        profiled
                            .scopes
                            .window(profiled.scopes.scope(r), p.model.as_deref())
                            .comparison_unknown
                            .clone()
                    })
            })
            .collect();
        // T3's replay applies one TTL to every project, so one that varies leaves it unpriced.
        let mut unresolved_windows = unresolved_windows;
        unresolved_windows.extend(
            [&profile.ttl.main, &profile.ttl.subagent]
                .into_iter()
                .filter(|t| t.varies)
                .map(|t| t.reason.clone()),
        );
        let current_ttls = PerBucket {
            main: profile.ttl.main.one().value,
            subagent: profile.ttl.subagent.one().value,
        };
        let mut current_replay = profiled.replay(&current_ttls, &current_windows, true);
        // The unresolved window causes the replay's own errors, so it is named first.
        current_replay
            .errors
            .splice(0..0, unresolved_windows.iter().cloned());
        current_replay.blocked = !unresolved_windows.is_empty();
        let current = t3_comparison(
            options,
            profile,
            &current_replay,
            &events,
            &profiled,
            &current_ttls,
            "T3 modes at current native TTL/window controls",
        );
        let after_ttls = ttls_after(current_ttls.clone(), profile, options.ttls);
        let mut after_replay = profiled.replay(&after_ttls, &after_windows, true);
        after_replay
            .errors
            .splice(0..0, unresolved_windows.iter().cloned());
        after_replay.blocked = !unresolved_windows.is_empty();
        let after = t3_comparison(
            options,
            profile,
            &after_replay,
            &events,
            &profiled,
            &after_ttls,
            "T3 modes after applicable TTL/window recommendations using the shared window/cache replay; independent savings do not add",
        );
        let history: Vec<String> = requests
            .iter()
            .flat_map(|r| r.profiles.iter().cloned())
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect();
        let applicable = crate::t3::settled(&options.scan.profiles, &group.ids);
        // Every mode's saving over the current one, extrapolated where some sessions were
        // unpriced; the largest wins.
        let all_priced = requests
            .iter()
            .any(|r| r.agent == Agent::Main && r.parts.iter().any(is_message))
            && after.scenarios.iter().all(|s| s.savings.is_some());
        let best = all_priced.then(|| {
            after
                .scenarios
                .iter()
                // The first of the largest savings, the current mode first among them.
                .min_by(|a, b| {
                    let usd = |s: &crate::model::T3IdleScenario| {
                        s.savings.expect("every mode is priced").usd
                    };
                    usd(b).total_cmp(&usd(a)).then_with(|| {
                        (b.mode == instance.idle_mode).cmp(&(a.mode == instance.idle_mode))
                    })
                })
                .expect("three modes")
        });
        let winner = best.map(|s| s.mode);
        let savings = best.and_then(|s| s.savings);
        let margin = savings
            .filter(|s| s.usd != 0.0)
            .and_then(|s| s.margin)
            .filter(|_| applicable);
        let savings = savings.map(|s| s.usd);
        let check = T3IdleCheck {
            base: CheckBase {
                profile: profile.id.clone(), profiles: group.ids.clone(), history_profiles: history,
                evidence: if all_priced { Evidence::Estimated } else { Evidence::Unknown },
                action: if !applicable || winner.is_none() { Action::Advisory } else if winner==Some(instance.idle_mode) || savings==Some(0.0) { Action::Keep } else { Action::Change },
                current: Some(instance.idle_mode), recommended: if applicable { winner } else { None },
                owner: instance.idle_owner.clone(), since, until: Some(options.now),
                window_basis: if retained.is_some() && options.since == retained {
                    "captured native requests since T3's pruned event log became complete, plus a separately bounded T3 SQLite snapshot"
                } else {
                    "captured native requests plus a separately bounded T3 SQLite snapshot"
                }.into(),
                baseline: format!("{}. Both enabled modes assume a live server, settled checkpoint and background copy, and no owed background wake. onReturn assumes accepting an offered summary.",instance.idle_mode.as_str()),
                requests: requests.iter().filter(|r|since.is_none_or(|s|r.time>=s)).count() as u64, coverage: best.map(|s| s.coverage),
                savings_usd: savings.filter(|_|applicable), margin, monthly_savings_usd: savings.filter(|_|applicable).zip(since).filter(|(_,s)| options.now>*s).map(|(v,s)| monthly(v, Some(s), Some(options.now))), break_even: None,
                assumptions: vec![
                    "beforeCacheExpires checks the active Claude session at each completion and two minutes before observed expiry (5m or 1h). Both enabled modes can compact immediately after a scheduled run of at least 200000 tokens if all continuing tasks miss expiry and no native work remains.".into(),
                    "The server stays alive, checkpoint capture and background compaction preparation settle in time, and the live session owes no background wake. These in-memory waits are unobservable unless a related event survives. Final summaries pay without a return benefit.".into(),
                    "Migration bounds assume one server upgrading in order. Databases newer than the audited T3 source are assumed to follow its pinned predicate. Conflicting revisions, changed task records and unknown events can leave gaps unpriced.".into(),
                    "T3 retains at least a day of events. Gaps before the retained window stay as recorded. Scheduled replay assumes no unrecorded removal of a competing task and the same enabled provider instance.".into(),
                    "onReturn assumes a cold session of at least 200000 tokens gets a return offer and the user accepts. The server can skip a stale client command. off also suppresses the SDK resume dialog.".into(),
                    "Summary output and resumed prefixes use compatible native compactions. Missing calibration or lifecycle evidence leaves a session unpriced. Estimates assume these sessions resemble priced sessions a mode could change. Unaffected sessions count exactly.".into(),
                ],
                uncertainty: instance.limitations.iter().chain(&unresolved_windows).cloned().collect(), sources: vec![crate::t3::SOURCE.into()],
                upgrade: None,
            }, current_settings: current, after_recommendations: after,
        };
        checks.push(check);
    }
    checks
}

/// When T3's timer sends `/compact`: the last arm before the lead's `start` survives to wake
/// then, and each later arm checks at once; none fires at or after `until`, the expiry or the
/// user's return. Ok(None) when the guards hold it throughout.
fn t3_fire(
    guards: &crate::model::T3Guards,
    start: Millis,
    until: Millis,
) -> Result<Option<Millis>, &'static str> {
    let at = |t: Millis| {
        let i = guards.spans.partition_point(|(from, _)| *from <= t);
        i.checked_sub(1).map_or(
            Err("T3's lifecycle guards are unknown before the run completed"),
            |i| guards.spans[i].1,
        )
    };
    let rearm = checkpoint_rearm(guards, until);
    let arms = guards
        .arms
        .iter()
        .filter(|(a, _)| *a < until && rearm.is_none_or(|t| *a >= t));
    if let Some((_, armed)) = arms.clone().rfind(|(a, _)| *a < start)
        && start < until
    {
        match (*armed, at(start)) {
            (Ok(true), Ok(true)) => return Ok(Some(start)),
            (Ok(false), _) | (_, Ok(false)) => {}
            (Err(e), _) | (_, Err(e)) => return Err(e),
        }
    }
    for (a, armed) in arms.filter(|(a, _)| *a >= start) {
        match *armed {
            Ok(true) => return Ok(Some(*a)),
            Ok(false) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// T3 starts its proactive summary this long before the observed cache expiry.
const T3_LEAD: Millis = 2 * 60_000;
/// No cache goes cold sooner than the 5m lifetime, so no earlier return is offered a summary.
const T3_COLDEST: Millis = 5 * 60_000;
/// T3 and the SDK leave smaller contexts alone.
const T3_MIN_TOKENS: i64 = 200_000;

/// Whether `onReturn` summarizes at a gap's return.
#[derive(Clone, Copy, PartialEq)]
enum OnReturn {
    Skip,
    Generate(Millis),
    Unknown(&'static str),
}

type Fire = Result<Option<Millis>, &'static str>;

/// The checkpoint commit emits another completed run. That arm replaces
/// the one that could not dispatch during capture. Never move a send to a
/// time without a real arm, or past the return or cache expiry.
fn checkpoint_rearm(g: &crate::model::T3Guards, until: Millis) -> Option<Millis> {
    g.checkpoint_at
        .filter(|t| *t < until && g.arms.iter().any(|(a, _)| a == t))
}

/// A checkpoint re-arm is evidence that capture may still have been in
/// progress at the first dispatch. With no such evidence this is one of
/// the explicit in-memory assumptions, not a reason to lose every gap.
fn dispatch(g: &crate::model::T3Guards, at: Millis) -> Fire {
    if g.checkpoint_at.is_some_and(|t| at < t) {
        Err("T3 recorded the turn-end checkpoint after this possible dispatch")
    } else {
        Ok(Some(at))
    }
}

fn scheduled_fire(
    g: &crate::model::T3Guards,
    expires: Millis,
    until: Millis,
    proactive: bool,
) -> Fire {
    let rearm = checkpoint_rearm(g, until);
    for &(at, schedule) in &g.scheduled {
        if at >= until || (proactive && at >= expires - T3_LEAD) {
            break;
        }
        if rearm.is_some_and(|t| at < t) {
            continue;
        }
        let schedule = schedule?;
        if schedule.certain_before.is_some_and(|next| expires < next) {
            return dispatch(g, at);
        }
        if expires < schedule.possible_before {
            return Err(crate::t3::DRIFTED);
        }
    }
    Ok(None)
}

/// Both modes try the scheduled path. Only beforeCacheExpires retains a
/// lead timer. Once inside the lead the ordinary dispatch is already due.
fn service_fire(
    meta: &crate::model::T3Request,
    expires: Millis,
    end: Millis,
    proactive: bool,
) -> Fire {
    if !proactive && meta.scheduled == Some(false) {
        return Ok(None);
    }
    let g = meta.guards.as_deref().ok_or(
        "T3 pruned the completion of this gap's run, so its lifecycle guards cannot be rebuilt",
    )?;
    let until = expires.min(end);
    let lead = expires - T3_LEAD;
    if meta.scheduled.is_none() {
        return Err("T3 did not retain the message that identifies a scheduled run");
    }
    let immediate = scheduled_fire(g, expires, until, proactive)?;
    if !proactive || immediate.is_some() {
        return Ok(immediate);
    }
    match t3_fire(g, lead, until)? {
        Some(at) => {
            // findSettled precedes even the ordinary lead dispatch. An
            // unsettled sender at that completion could have delayed both.
            if let Some((_, Err(reason))) = g.scheduled.iter().find(|(arm, _)| *arm == at) {
                return Err(reason);
            }
            dispatch(g, at)
        }
        None => Ok(None),
    }
}

/// A restarted /compact bypasses the ordinary dispatch predicates. The
/// restart service checks warmth only for proactive sends without queued
/// input. The set of *unheld* queued runs and actual restart time are lost.
fn retry(
    g: &crate::model::T3Guards,
    mode: crate::model::T3IdleMode,
    expires: Option<Millis>,
) -> Fire {
    let Some(interrupted) = g.interrupted.filter(|i| i.mode == mode) else {
        return Ok(None);
    };
    if !interrupted.checks_retry {
        return Err(crate::t3::DRIFTED);
    }
    if interrupted.retried {
        return Err("T3 retried an interrupted idle compaction without a linked applied boundary");
    }
    if mode == crate::model::T3IdleMode::BeforeCacheExpires
        && expires.is_some_and(|end| end <= interrupted.at)
        && !interrupted.queued?
    {
        return Ok(None);
    }
    Err("T3 interrupted an idle compaction and its restart or queued-message retry is unresolved")
}

/// A stale T3 client dispatch is different from the SDK's resume dialog.
/// Check the former where the next dispatch is recorded. A retry already
/// passed that check. A fully cached request has no observed TTL, so T3's
/// client uses its 70 minute fallback (resumeCompactionAvailableAtMs).
fn return_dispatch(
    meta: &crate::model::T3Request,
    next: &Id,
    end: Millis,
    lifetime: Millis,
) -> OnReturn {
    let Some(ret) = meta.guards.as_ref().and_then(|g| g.returning.as_ref()) else {
        return OnReturn::Generate(end);
    };
    if &ret.run != next || ret.at > end {
        return OnReturn::Unknown("T3's next dispatch could not be matched to this return");
    }
    let stale = (|| {
        if ret.busy? {
            return Ok(true);
        }
        let ttl = meta.cache_ttl_ms.map_or(70 * 60_000, |_| lifetime);
        Ok(ret.latest_usage? && meta.usage_updated_at.is_some_and(|t| ret.at < t + ttl))
    })();
    match stale {
        Ok(false) => OnReturn::Generate(end),
        Ok(true) if ret.checks_staleness => OnReturn::Skip,
        Ok(true) => OnReturn::Unknown(crate::t3::DRIFTED),
        Err(reason) => OnReturn::Unknown(reason),
    }
}

struct T3Gap<'a> {
    previous: &'a Request,
    next: Option<&'a Request>,
    trigger: Option<Millis>,
    boundary: Option<&'a StructuralEvent>,
    status: PeriodStatus,
    reason: &'static str,
    on_return: OnReturn,
    tokens: Option<i64>,
}

fn t3_comparison(
    options: &IdleOptions<'_>,
    profile: &Profile,
    replay: &Replay<'_>,
    events: &[&StructuralEvent],
    profiled: &Profiled<'_>,
    ttls: &Ttls,
    baseline: &str,
) -> crate::model::T3IdleComparison {
    let samples = &profiled.calibration;
    use crate::model::{T3IdleComparison, T3IdleMode, T3IdleScenario};
    let ttl = ttls.main;
    let requests: Vec<&Request> = replay.requests.iter().map(AsRef::as_ref).collect();
    let events = all_events(events, &replay.modeled);
    let mut groups: IndexMap<&str, Vec<&Request>> = IndexMap::default();
    for &r in requests.iter().filter(|r| {
        r.agent == Agent::Main
            && r.t3.as_ref().is_none_or(|t| t.idle_mode.is_none())
            && r.parts.iter().any(is_message)
    }) {
        groups.entry(&r.session).or_default().push(r);
    }
    // Index once: per-request scans of every request and event are quadratic on real histories.
    let mut natives: HashMap<&str, &Request> = HashMap::default();
    for n in options
        .scan
        .requests
        .iter()
        .chain(&options.scan.cache_context.requests)
    {
        natives.entry(&*n.id).or_insert(n);
    }
    let mut boundaries: HashMap<&str, Vec<&StructuralEvent>> = HashMap::default();
    for &e in events
        .iter()
        .filter(|e| e.idle_attribution == IdleAttribution::T3)
    {
        boundaries.entry(&e.session).or_default().push(e);
    }
    let mut gaps = Vec::new();
    let mut counts = PeriodCounts::default();
    let mut outside: Vec<(&str, Millis, Millis)> = Vec::new();
    for group in groups.values_mut() {
        group.sort_by_key(|r| r.time);
        // A native request without a join between two requests of the
        // same run is still inside it. Neither adjacent gap can arm.
        let same_run = |a: &Request, b: &Request| {
            a.t3.as_ref()
                .zip(b.t3.as_ref())
                .is_some_and(|(a, b)| a.run == b.run)
        };
        for (i, &r) in group.iter().enumerate() {
            let next = group.get(i + 1).copied();
            // Only the last native request of a run can arm T3's completion timer.
            if next.is_some_and(|n| {
                same_run(r, n)
                    || (n.t3.is_none() && group.get(i + 2).is_some_and(|after| same_run(r, after)))
                    || (r.t3.is_none() && i > 0 && same_run(group[i - 1], n))
            }) {
                continue;
            }
            let end = next.map_or(options.now, |r| r.time);
            if end <= r.end_time {
                continue;
            }
            // A gap outside the window, including one that opens before T3's retained
            // events, stays as recorded in every mode.
            let retained = profile.t3.as_ref().and_then(|t| t.retained_since);
            if options.since.is_some_and(|s| end < s) || retained.is_some_and(|b| r.end_time < b) {
                outside.push((&*r.session, r.end_time, end));
                continue;
            }
            // Without a linked api-request record, `r.time` is the first response record, which
            // can follow the request start. The main thread runs one request at a time, so the
            // previous request's end bounds the start from below.
            let start_floor = i.checked_sub(1).map(|j| group[j].end_time);
            let meta = r.t3.as_ref();
            let native = natives.get(&*r.id).copied();
            let message = r.parts.iter().find(|p| is_message(p));
            let tokens = match meta.and_then(|t| t.used_tokens) {
                Some(tokens) => (|| {
                    let before = native?.parts.iter().find(|p| is_message(p))?.usage.input?;
                    let after = message?.usage.input?;
                    tokens.checked_add(after - before).filter(|n| *n >= 0)
                })(),
                // T3's usedTokens is the native input plus output of the run's last request.
                None => message
                    .and_then(|p| p.usage.input.zip(p.usage.output))
                    .and_then(|(a, b)| a.checked_add(b)),
            };
            // T3 dates expiry from the request start, so the timer is relative to `r.time`.
            let expires = meta.and_then(|t| t.cache_expires_at).and_then(|expiry| {
                if ttl == profile.ttl.main.one().value {
                    return Some(expiry);
                }
                let old =
                    crate::cache::observed_ttl(native?.parts.iter().find(|p| is_message(p))?)?;
                Some(expiry - ttl_milliseconds(old) + ttl_milliseconds(ttl?))
            });
            // T3 evaluates the window when the run completes and starts a lapsed lead at once.
            let completed = meta.and_then(|t| t.completed_at).unwrap_or(r.end_time);
            let earliest = expires
                .filter(|t| completed < *t)
                .map(|t| (t - T3_LEAD).max(completed));
            // When the timer would send `/compact`, from the guards rebuilt for this run.
            let small = tokens.is_some_and(|n| n < T3_MIN_TOKENS);
            let service = |proactive: bool| {
                if small {
                    return Ok(None);
                }
                let Some(meta) = meta else {
                    return Err(
                        "no unique T3 turn joins this native request, so a scheduled completion cannot be ruled out",
                    );
                };
                if meta.status != "completed" || (!proactive && meta.scheduled == Some(false)) {
                    return Ok(None);
                }
                let Some(expires) = expires else {
                    return if meta.usage_updated_at.is_some() && meta.cache_expires_at.is_none() {
                        Ok(None)
                    } else {
                        Err("T3 recorded no usable expiry for the run's last request")
                    };
                };
                if completed >= expires || completed >= end {
                    return Ok(None);
                }
                if tokens.is_none() {
                    return Err("the context size of the run's last request is unrecorded");
                }
                service_fire(meta, expires, end, proactive)
            };
            let fired = service(true);
            let trigger = fired.ok().flatten();
            let boundary = boundaries.get(&*r.session).and_then(|b| {
                b.iter()
                    .copied()
                    .find(|e| e.time > r.end_time && e.time <= end)
            });
            let observed = boundary
                .and_then(|e| e.t3.as_ref())
                .and_then(|t| t.idle_mode);
            // A recorded compaction shows when T3 fired under the current TTL; another TTL
            // moves the timer, so that gap is judged like any other.
            let recorded = observed.filter(|_| ttl == profile.ttl.main.one().value);
            let interrupted = |mode| {
                if recorded == Some(mode) {
                    return Ok(None);
                }
                meta.and_then(|t| t.guards.as_ref())
                    .map_or(Ok(None), |g| retry(g, mode, expires))
            };
            let (status, reason) = if recorded == Some(T3IdleMode::BeforeCacheExpires) {
                (
                    PeriodStatus::Eligible,
                    "explicit idle run identity and native applied compaction boundary",
                )
            } else if small {
                (
                    PeriodStatus::Ineligible,
                    "T3 context is below 200000 tokens",
                )
            } else if meta.is_none() {
                (
                    PeriodStatus::Unknown,
                    "no unique T3 turn joins this native request, so its run, completion and cache expiry are unknown",
                )
            } else if let Err(reason) = interrupted(T3IdleMode::BeforeCacheExpires) {
                (PeriodStatus::Unknown, reason)
            } else if earliest.is_some_and(|t| end < t) && fired == Ok(None) {
                (
                    PeriodStatus::Censored,
                    "return or final snapshot precedes the observed-expiry timer",
                )
            } else if meta.is_some_and(|t| t.status != "completed") {
                (
                    PeriodStatus::Ineligible,
                    "T3 run is not completed in the captured projection",
                )
            } else if tokens.is_none() {
                (
                    PeriodStatus::Unknown,
                    "the context size of the run's last request is unrecorded",
                )
            } else if meta.is_some_and(|t| t.usage_updated_at.is_some())
                && meta.is_some_and(|t| t.cache_expires_at.is_none())
            {
                (
                    PeriodStatus::Ineligible,
                    "a fully cached last request reports no TTL, so T3 arms no timer",
                )
            } else if expires.is_none() {
                (
                    PeriodStatus::Unknown,
                    "T3 recorded no usage with prompt cache expiry for the run's last request",
                )
            } else if earliest.is_none() {
                (
                    PeriodStatus::Ineligible,
                    "the cache expired before the run completed",
                )
            } else {
                match fired {
                    Err(reason) => (PeriodStatus::Unknown, reason),
                    Ok(None)
                        if meta
                            .and_then(|t| t.guards.as_ref())
                            .is_some_and(|g| g.arms.is_empty()) =>
                    {
                        (
                            PeriodStatus::Ineligible,
                            "T3's run never completed, so it armed no timer",
                        )
                    }
                    Ok(None) => (
                        PeriodStatus::Ineligible,
                        "T3's lifecycle guards held its timer until the user returned or the cache expired",
                    ),
                    Ok(Some(at)) if earliest.is_some_and(|t| at < t) => (
                        PeriodStatus::Eligible,
                        "scheduled continuation misses expiry and no other task reuses the warm cache",
                    ),
                    Ok(Some(_)) => (
                        PeriodStatus::Eligible,
                        "completed main-thread run with observed expiry and lifecycle guards rebuilt from T3's event log; generation remains conditional on server liveness",
                    ),
                }
            };
            // A warm scheduled summary replaces the later return summary, even
            // if the return falls after expiry or is never observed.
            let on_return = match (recorded, interrupted(T3IdleMode::OnReturn), service(false)) {
                (Some(T3IdleMode::OnReturn), _, _) => OnReturn::Generate(boundary.unwrap().time),
                _ if small => OnReturn::Skip,
                (_, Err(reason), _) | (_, _, Err(reason)) => OnReturn::Unknown(reason),
                (_, _, Ok(Some(at))) => OnReturn::Generate(at),
                _ => match next {
                    None => OnReturn::Skip,
                    Some(_) if start_floor.is_some_and(|f| end < f + T3_COLDEST) => OnReturn::Skip,
                    Some(n) => match (meta, n.t3.as_ref()) {
                        (Some(a), Some(b)) if a.run == b.run => OnReturn::Skip,
                        (Some(prior), Some(next_run)) => match ttl.map(ttl_milliseconds) {
                            None => OnReturn::Unknown("the effective main cache TTL is unknown"),
                            // T3's recorded expiry is exact; otherwise the start lies between its
                            // floor and `r.time`.
                            Some(_) if expires.is_some_and(|e| end < e) => OnReturn::Skip,
                            Some(life)
                                if expires.is_none()
                                    && end < r.time + life
                                    && start_floor.is_none_or(|f| end >= f + life) =>
                            {
                                OnReturn::Unknown(
                                    "the request start is unrecorded, so whether the cache was cold at return is unknown",
                                )
                            }
                            Some(life) if expires.is_none() && end < r.time + life => {
                                OnReturn::Skip
                            }
                            Some(life) => match tokens {
                                None => OnReturn::Unknown(
                                    "the context size of the run's last request is unrecorded",
                                ),
                                Some(_) => return_dispatch(prior, &next_run.run, end, life),
                            },
                        },
                        _ => OnReturn::Unknown(
                            "no unique T3 turn joins a request around this gap, so whether a new run resumed it is unknown",
                        ),
                    },
                },
            };
            let kind = PeriodKind {
                status,
                reason,
                return_timing: if next.is_none() {
                    ReturnTiming::Final
                } else if expires.is_some_and(|t| end >= t) {
                    ReturnTiming::AfterExpiry
                } else {
                    ReturnTiming::BeforeExpiry
                },
                outcome: if observed.is_some() {
                    PeriodOutcome::Applied
                } else {
                    PeriodOutcome::Unobserved
                },
            };
            counts.add(kind, observed.is_some());
            gaps.push(T3Gap {
                previous: r,
                next,
                trigger,
                boundary,
                status,
                reason,
                on_return,
                tokens,
            });
        }
    }
    let within = |session: &str, t: Millis| {
        outside
            .iter()
            .any(|(s, open, end)| *s == session && *open < t && t <= *end)
    };
    let kept = Kept {
        events: events
            .iter()
            .filter(|e| e.idle_attribution == IdleAttribution::T3 && within(&e.session, e.time))
            .map(|e| &e.id)
            .collect(),
        requests: requests
            .iter()
            .filter(|r| r.t3.as_ref().is_some_and(|t| t.idle_mode.is_some()))
            .filter(|r| within(&r.session, r.time))
            .map(|r| &*r.id)
            .collect(),
    };
    let idle_ids: HashSet<&Id> = events
        .iter()
        .filter(|e| e.idle_attribution == IdleAttribution::T3 && !kept.events.contains(&e.id))
        .map(|e| &e.id)
        .collect();
    let idle_requests: HashSet<&str> = options
        .summaries
        .iter()
        .filter(|s| idle_ids.contains(&s.event))
        .filter_map(|s| s.request.as_deref())
        .collect();
    let unlinked: Vec<&Request> = requests
        .iter()
        .copied()
        .filter(|r| {
            r.t3.as_ref().is_some_and(|t| t.idle_mode.is_some())
                && !idle_requests.contains(&*r.id)
                && !kept.requests.contains(&*r.id)
        })
        .collect();
    // Sessions where some mode could act: a gap it could compact, or a recorded idle
    // compaction every mode undoes, linked or not.
    let acting: HashSet<&str> = gaps
        .iter()
        .filter(|g| {
            matches!(g.status, PeriodStatus::Eligible | PeriodStatus::Unknown)
                || matches!(g.on_return, OnReturn::Generate(_) | OnReturn::Unknown(_))
                || g.boundary.is_some()
        })
        .map(|g| &*g.previous.session)
        .chain(unlinked.iter().map(|r| &*r.session))
        .collect();
    // Every session the window changes or could change, the same for every mode.
    let sessions: IndexSet<&str> = requests
        .iter()
        .filter(|r| options.since.is_none_or(|s| r.time >= s))
        .map(|r| &*r.session)
        .chain(gaps.iter().map(|g| &*g.previous.session))
        .collect();
    let runs: Vec<T3Run> = [
        T3IdleMode::Off,
        T3IdleMode::OnReturn,
        T3IdleMode::BeforeCacheExpires,
    ]
    .into_iter()
    .map(|mode| {
        t3_replay(
            options,
            &T3Replay {
                requests: &requests,
                events: &events,
                samples,
                ttls,
                replay,
                kept: &kept,
                sessions: &sessions,
                idle_requests: &idle_requests,
                unlinked: &unlinked,
            },
            &gaps,
            mode,
        )
    })
    .collect();
    let mode = profile.t3.as_ref().expect("a T3 instance").idle_mode;
    let run = runs
        .iter()
        .find(|r| r.mode == mode)
        .expect("every mode is replayed");
    let (current, current_total) = (run.sessions.clone(), run.cost.total_usd);
    // Each mode is paired with the current one session by session, so a few unpriced
    // sessions are extrapolated over instead of hiding the comparison. An error that is no
    // one session's leaves every mode unpriced.
    let zero = zero_cost();
    let scenarios = runs
        .into_iter()
        .map(|run| {
            let acting = sessions
                .iter()
                .map(|s| (acting.contains(s), profiled.split.left_out(s)));
            let (estimate, _) = paired(
                run.sessions
                    .iter()
                    .zip(acting.clone())
                    .map(|(cost, (a, out))| (cost, &zero, a, out)),
            );
            let (savings, coverage) = paired(
                current
                    .iter()
                    .zip(&run.sessions)
                    .zip(acting)
                    .map(|((current, cost), (a, out))| (current, cost, a, out)),
            );
            let unblocked = |e: Option<Estimate>| e.filter(|_| !replay.blocked);
            // Priced in full, the pairs add up to the totals' difference.
            debug_assert!(
                coverage.priced < coverage.total
                    || coverage.left_out > 0
                    || savings
                        .zip(current_total.zip(run.cost.total_usd))
                        .is_none_or(|(s, (c, m))| (s.usd - (c - m).to_f64()).abs() < 1e-6)
            );
            T3IdleScenario {
                mode: run.mode,
                cost: run.cost,
                estimate: unblocked(estimate),
                savings: unblocked(savings),
                coverage,
                summaries: run.summaries,
                final_summaries: run.final_summaries,
            }
        })
        .collect();
    // All values are changed charges against the same native request baseline.
    T3IdleComparison {
        baseline: baseline.into(),
        ttl,
        scenarios,
        periods: counts,
    }
}

/// Replay T3 changes through later native requests, converging at unrelated compactions.
/// Recorded idle replacement is undone before inserting any hypothetical policy's summary.
struct T3Replay<'a> {
    requests: &'a [&'a Request],
    events: &'a [&'a StructuralEvent],
    samples: &'a CompactionSamples<'a>,
    ttls: &'a Ttls,
    replay: &'a Replay<'a>,
    kept: &'a Kept<'a>,
    /// Sessions with a request or gap in the window, which each mode is extrapolated over.
    sessions: &'a IndexSet<&'a str>,
    /// Summary requests of the recorded idle compactions every mode removes.
    idle_requests: &'a HashSet<&'a str>,
    /// Recorded idle runs with no linked boundary, whose replacement no mode can undo.
    unlinked: &'a [&'a Request],
}

/// One T3 mode's changed charges in total and per session.
struct T3Run {
    mode: crate::model::T3IdleMode,
    cost: Cost,
    /// Each of [`T3Replay::sessions`]'s charges, in order.
    sessions: Vec<Cost>,
    summaries: u64,
    final_summaries: u64,
}

/// A mode's charges as they are made, in total and by session.
struct T3Ledger<'s> {
    costs: Vec<Cost>,
    index: &'s IndexSet<&'s str>,
    sessions: Vec<Sum>,
}

impl T3Ledger<'_> {
    /// Charge `cost` to `session`; one outside the window adds to the total only, since no
    /// mode changes what it is extrapolated over there.
    fn charge(&mut self, session: &str, cost: Cost) {
        if let Some(i) = self.index.get_index_of(session) {
            self.sessions[i].add(&cost);
        }
        self.costs.push(cost);
    }
}

/// Recorded idle runs and boundaries in gaps outside the window, which stay as recorded.
struct Kept<'a> {
    events: HashSet<&'a Id>,
    requests: HashSet<&'a str>,
}

fn t3_replay(
    options: &IdleOptions<'_>,
    input: &T3Replay<'_>,
    gaps: &[T3Gap<'_>],
    mode: crate::model::T3IdleMode,
) -> T3Run {
    let T3Replay {
        requests,
        events,
        samples,
        ttls,
        replay,
        kept,
        sessions: population,
        idle_requests,
        unlinked,
    } = input;
    let requests = *requests;
    let events = *events;
    let ttl = ttls.main;
    use crate::model::T3IdleMode;
    enum Tick<'a> {
        Request(&'a Request),
        Boundary(&'a StructuralEvent),
        Generate(usize),
    }
    let mut sessions: IndexMap<&str, Vec<(Millis, u8, Tick<'_>)>> = IndexMap::default();
    for &r in requests {
        sessions
            .entry(&r.session)
            .or_default()
            .push((r.time, 2, Tick::Request(r)));
    }
    for &e in events.iter().filter(|e| e.kind == EventKind::Compaction) {
        sessions
            .entry(&e.session)
            .or_default()
            .push((e.time, 0, Tick::Boundary(e)));
    }
    let Charges::Parts(parts) = &replay.selected else {
        unreachable!("T3 replays keep each part's charge");
    };
    let baseline: HashMap<(&str, usize), &Cost> = parts
        .iter()
        .map(|s| ((&*s.request, s.part), &s.cost))
        .collect();
    // Each mode charges only what it changes. Charges every mode shares, including the
    // window replay's added summaries, server fees and the removal of recorded idle runs,
    // cancel in the comparison, so their missing usage cannot block it.
    let mut ledger = T3Ledger {
        costs: replay.errors.iter().cloned().map(unknown_cost).collect(),
        index: population,
        sessions: vec![Sum::new(); population.len()],
    };
    // A session whose shared replay failed is unpriced in every mode.
    for (&session, reason) in &replay.failed {
        ledger.charge(session, unknown_cost(reason.clone()));
    }
    for r in unlinked.iter() {
        ledger.charge(&r.session, unknown_cost("recorded T3 idle generation has no uniquely linked applied native boundary; its history replacement cannot be undone"));
    }
    let mut count = 0;
    let mut final_count = 0;
    if mode != T3IdleMode::Off {
        for (i, gap) in gaps.iter().enumerate() {
            let at = if mode == T3IdleMode::OnReturn {
                match gap.on_return {
                    OnReturn::Generate(at) => at,
                    OnReturn::Unknown(reason) => {
                        ledger.charge(&gap.previous.session, unknown_cost(reason));
                        continue;
                    }
                    _ => continue,
                }
            } else {
                match gap.status {
                    PeriodStatus::Eligible => {}
                    PeriodStatus::Unknown => {
                        ledger.charge(&gap.previous.session, unknown_cost(gap.reason));
                        continue;
                    }
                    _ => continue,
                }
                gap.trigger
                    .unwrap_or_else(|| gap.boundary.map_or(gap.previous.end_time, |b| b.time))
            };
            sessions
                .entry(&gap.previous.session)
                .or_default()
                .push((at, 1, Tick::Generate(i)));
        }
    }
    for (&session, ticks) in &mut sessions {
        let mut add = |cost: Cost| ledger.charge(session, cost);
        ticks.sort_by_key(|(time, priority, _)| (*time, *priority));
        let mut offset = 0i64;
        let mut context = None;
        let mut last_time = None;
        let mut cache_lifetime = ttl.map(ttl_milliseconds);
        let mut changed = false;
        let mut cached_prefix = 0;
        for (time, _, tick) in ticks {
            match tick {
                Tick::Request(r) => {
                    let idle_run = r.t3.as_ref().is_some_and(|t| t.idle_mode.is_some())
                        && !kept.requests.contains(&*r.id);
                    for (part, p) in r.parts.iter().enumerate() {
                        if idle_run || (idle_requests.contains(&*r.id) && p.kind.is_compaction()) {
                            continue;
                        }
                        let selected = options.since.is_none_or(|s| r.time >= s);
                        if p.kind.is_compaction() || (r.agent == Agent::Main && is_message(p)) {
                            let altered = if offset == 0 && !changed {
                                Some(p.clone())
                            } else {
                                let size = p
                                    .usage
                                    .cached_prefix()
                                    .and_then(|n| n.checked_add(offset))
                                    .filter(|n| *n >= 0);
                                let input = p
                                    .usage
                                    .input
                                    .and_then(|n| n.checked_add(offset))
                                    .filter(|n| *n >= 0);
                                let part_ttl = if p.kind.is_compaction() {
                                    ttls.subagent
                                } else {
                                    ttl
                                };
                                size.zip(input).zip(part_ttl).map(|((size, input), ttl)| {
                                    let read = if changed {
                                        if last_time
                                            .zip(cache_lifetime)
                                            .is_some_and(|(last, life)| *time - last < life)
                                        {
                                            size.min(cached_prefix)
                                        } else {
                                            0
                                        }
                                    } else {
                                        p.usage.read.unwrap_or(0).min(size)
                                    };
                                    let write = size - read;
                                    BillingPart {
                                        usage: Usage {
                                            input: Some(input),
                                            read: Some(read),
                                            write: Some(write),
                                            write5m: Some(if ttl == Ttl::FiveMinutes {
                                                write
                                            } else {
                                                0
                                            }),
                                            write1h: Some(if ttl == Ttl::OneHour {
                                                write
                                            } else {
                                                0
                                            }),
                                            ..p.usage
                                        },
                                        ..p.clone()
                                    }
                                })
                            };
                            if selected && (offset != 0 || changed) {
                                add(match (altered.as_ref(), baseline.get(&(&*r.id, part))) {
                                    (None, _) => unknown_cost(
                                        "T3 counterfactual carried prefix or effective TTL is unavailable",
                                    ),
                                    (_, None) => unknown_cost(
                                        "shared cache replay did not price this native part",
                                    ),
                                    (Some(altered), _) if altered == p => zero_cost(),
                                    // Equal unknown prices of changed usage are not a known zero.
                                    (Some(altered), Some(before)) => {
                                        let after = price_part(options.catalog, r, altered);
                                        if after.total_usd.is_none() && after == **before {
                                            after
                                        } else {
                                            difference(&after, before)
                                        }
                                    }
                                });
                            }
                            if r.agent == Agent::Main && is_message(p) {
                                context = p
                                    .usage
                                    .input
                                    .zip(p.usage.output)
                                    .and_then(|(a, b)| a.checked_add(b))
                                    .and_then(|n| n.checked_add(offset));
                                cached_prefix = altered
                                    .as_ref()
                                    .and_then(|p| p.usage.cached_prefix())
                                    .unwrap_or(0);
                                last_time = Some(r.end_time);
                                cache_lifetime = ttl.map(ttl_milliseconds);
                            }
                        }
                    }
                }
                Tick::Boundary(e) => {
                    let charge = options.summaries.iter().find(|s| s.event == e.id);
                    if e.idle_attribution == IdleAttribution::T3 && !kept.events.contains(&e.id) {
                        let next = requests.iter().copied().find(|r| {
                            r.session == e.session
                                && r.time > e.time
                                && r.agent == Agent::Main
                                && r.t3.as_ref().is_none_or(|t| t.idle_mode.is_none())
                                && r.parts.iter().any(is_message)
                        });
                        if let Some(next) = next {
                            let full = next
                                .parts
                                .iter()
                                .find(|p| is_message(p))
                                .and_then(|p| p.usage.cached_prefix());
                            match e.pre_tokens.zip(full) {
                                Some((pre, full)) => offset += pre - full,
                                _ => add(unknown_cost(
                                    "applied T3 idle boundary lacks the pre-context or full resumed native prefix needed to undo it",
                                )),
                            }
                        }
                        changed = true;
                        // The recorded summary is removed from every scenario. A generated
                        // summary is charged only by its policy's explicit Generate tick.
                    } else {
                        if (offset != 0 || changed)
                            && charge.is_some_and(|s| s.request.is_none())
                            && options.since.is_none_or(|s| e.time >= s)
                        {
                            add(unknown_cost(
                                "changed input to a later unlinked summary is unavailable",
                            ));
                        }
                        offset = 0;
                        context = e.post_tokens;
                        changed = false;
                    }
                }
                Tick::Generate(i) => {
                    let gap = &gaps[*i];
                    let Some(p) = gap.previous.parts.iter().find(|p| is_message(p)) else {
                        continue;
                    };
                    let Some(input) = context.or(gap.tokens).filter(|n| *n >= 200_000) else {
                        continue;
                    };
                    count += 1;
                    if gap.next.is_none() {
                        final_count += 1;
                    }
                    let Some(c) = samples.idle(gap.previous, p).filter(|c| c.uniform) else {
                        add(unknown_cost(
                            "T3 summary needs compatible linked native output and full resumed-prefix calibration",
                        ));
                        continue;
                    };
                    let sample = &c.samples[0];
                    let g = &c.median;
                    let (output, full) = (g.output, g.prefix);
                    if full >= input {
                        add(unknown_cost(
                            "T3 calibrated full resumed prefix does not shrink this context",
                        ));
                        continue;
                    }
                    let summary_ttl = ttls.subagent;
                    let Some(ttl) = summary_ttl else {
                        add(unknown_cost(
                            "T3 effective outside-main summary/cache TTL is unavailable",
                        ));
                        continue;
                    };
                    let same = sample.summary.model == p.model
                        && sample.summary_request.provider == gap.previous.provider
                        && sample.summary.speed == p.speed
                        && sample.summary.geo == p.geo;
                    let warm = same
                        && last_time
                            .zip(cache_lifetime)
                            .is_some_and(|(last, life)| *time - last < life);
                    let read = if warm { input.min(cached_prefix) } else { 0 };
                    let write = input - read;
                    let summary = BillingPart {
                        usage: Usage {
                            input: Some(input + g.overhead),
                            output: Some(output),
                            read: Some(read),
                            write: Some(write),
                            write5m: Some(if ttl == Ttl::FiveMinutes { write } else { 0 }),
                            write1h: Some(if ttl == Ttl::OneHour { write } else { 0 }),
                            ..sample.summary.usage
                        },
                        ..sample.summary.clone()
                    };
                    let cost = price_part(options.catalog, sample.summary_request, &summary);
                    if options.since.is_none_or(|s| *time >= s) {
                        add(cost.clone());
                    }
                    cached_prefix = (full - output).min(g.read).max(0);
                    offset += full - input;
                    context = Some(full);
                    last_time = Some(*time);
                    cache_lifetime = Some(ttl_milliseconds(ttl));
                    changed = true;
                }
            }
        }
    }
    T3Run {
        mode,
        cost: add_costs(&ledger.costs),
        sessions: ledger.sessions.into_iter().map(Sum::cost).collect(),
        summaries: count,
        final_summaries: final_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::{CompactionSources, compaction_controls};
    use crate::model::{
        Bucket, CheckResult, CompactionCheck, EstimateEvidence, Location, Margin, Origin, Report,
    };
    use crate::reader::{ScanOptions, scan};
    use crate::replay::{AnalyzeOptions, analyze, compaction_charges};
    use crate::report::{ReportOptions, rendered as format_report};
    use crate::test_support::{
        ClaudeUsage, Workspace, claude_usage, make_event, make_profile, make_request,
        make_ttl_check, prices, standard_pricing,
    };
    use serde_json::json;

    const MINUTE: Millis = 60_000;

    fn usage(write: i64, read: i64, output: i64, ttl: Ttl) -> Usage {
        claude_usage(ClaudeUsage {
            write,
            read,
            output,
            ttl,
            input: 0,
        })
    }

    /// An interactive CLI request in the target session with `tokens` of cold 1h prefix.
    fn request(id: &str, minute: f64, tokens: i64) -> Request {
        let time = (minute * MINUTE as f64) as Millis;
        let mut r = make_request();
        r.id = id.into();
        (r.time, r.end_time) = (time, time);
        r.session = "target".into();
        r.client = Some("cli".into());
        r.source = Some("repl_main_thread".into());
        r.parts[0].usage = usage(tokens, 0, 0, Ttl::OneHour);
        r
    }

    fn in_session(mut r: Request, session: &str) -> Request {
        r.session = session.into();
        r
    }

    /// A billed summary request whose only part is a compaction.
    fn summary(id: &str, minute: f64, session: &str) -> Request {
        let mut r = in_session(request(id, minute, 0), session);
        r.parts[0].kind = PartKind::Compaction;
        r.parts[0].usage = usage(0, 300_000, 2000, Ttl::FiveMinutes);
        r
    }

    fn origin(session: &str, line: u64) -> crate::model::Origins {
        crate::model::Origins::One(Origin {
            session: session.into(),
            location: Location {
                file: "synthetic".into(),
                line,
            },
        })
    }

    /// A linked compaction boundary in the sample session.
    fn event() -> StructuralEvent {
        let mut e = make_event("boundary", "sample", 2 * MINUTE, EventKind::Compaction);
        e.request = Some("summary".into());
        e.model = Some("claude-opus-5-5".into());
        e.version = Some("2.1.314".into());
        e.client = Some("cli".into());
        e.trigger = Some("manual".into());
        e.pre_tokens = Some(300_000);
        e.post_tokens = Some(2000);
        e.pricing = Some(standard_pricing("anthropic", "claude-opus-5-5"));
        e
    }

    /// An event of `kind` in `session` at `minute`.
    fn session_event(id: &str, kind: EventKind, session: &str, minute: f64) -> StructuralEvent {
        let mut e = StructuralEvent {
            id: id.into(),
            kind,
            origins: origin(session, 2),
            time: (minute * MINUTE as f64) as Millis,
            ..event()
        };
        e.session = session.into();
        e
    }

    /// An observed idle boundary in `session` linked to `request`.
    fn notice(id: &str, session: &str, minute: f64, request: Option<&str>) -> StructuralEvent {
        let mut e = session_event(id, EventKind::Compaction, session, minute);
        e.idle_attribution = IdleAttribution::Notice;
        e.request = request.map(Text::from);
        e.trigger = Some("auto".into());
        e
    }

    fn profile() -> Profile {
        let mut user = Map::new();
        user.insert("idleCompaction".into(), Value::Bool(false));
        user.insert("autoCompactWindow".into(), Value::from(400_000));
        let env = Env::default();
        let mut p = make_profile("profile", "synthetic");
        p.histories = vec![];
        p.settings_file = "settings.json".into();
        p.ttl.main.value = Some(Ttl::OneHour);
        for (bucket, key) in [
            (Bucket::Main, "promptCacheTtl"),
            (Bucket::Subagent, "subagentPromptCacheTtl"),
        ] {
            let ttl = p.ttl.get_mut(bucket);
            ttl.owner = SettingOwner::key("settings.json", key);
            ttl.reason = "explicit".into();
        }
        p.provider = Some("anthropic".into());
        p.settings = IndexMap::from_iter([("idleCompaction".to_string(), Scalar::Bool(false))]);
        p.compaction = compaction_controls(&CompactionSources {
            harness: Harness::Claude,
            user: &user,
            managed: &Map::new(),
            env: &env,
            file: "settings.json",
            managed_file: "managed.json",
            scopes: None,
        })
        .unwrap();
        let scopes = [SettingsScope {
            config: &user,
            file: "settings.json",
        }];
        p.idle = Some(idle_controls(&scopes, &env).unwrap());
        p
    }

    /// A member that reaches the lead's settings file through a link has every owner in that
    /// file spelled as the lead's, so the line's owners compare equal; owners elsewhere, and a
    /// member with a file of its own, are left as they are.
    #[cfg(unix)]
    #[test]
    fn a_member_naming_the_leads_file_another_way_spells_its_owners_as_the_leads() {
        let w = Workspace::new();
        let file = |name: &str| w.home.join(name).display().to_string();
        std::fs::write(file("settings.json"), "{}").unwrap();
        std::fs::write(file("other.json"), "{}").unwrap();
        std::os::unix::fs::symlink(file("settings.json"), file("link.json")).unwrap();
        let named = |name: &str| Profile {
            settings_file: file(name),
            ..profile()
        };
        let (lead, member, other) = (
            named("settings.json"),
            named("link.json"),
            named("other.json"),
        );
        let base = profile();
        let owners = |p: &Profile| {
            let at = |key: &str| SettingOwner::key(&p.settings_file, key);
            let mut control = base.idle.clone().unwrap();
            control.owner = at("idleCompaction");
            control.threshold_owner = at("autoCompactWindow");
            let mut ttl = base.ttl.clone();
            ttl.main.owner = at("promptCacheTtl");
            ttl.subagent.owner = at("subagentPromptCacheTtl");
            control.ttl = Some(ttl);
            let mut compaction = base.compaction.clone();
            compaction.default.owner = at("autoCompactWindow");
            let mut window = compaction.default.clone();
            window.owner = at("modelOverrides.opus");
            compaction.models.insert("opus".into(), window);
            control.compaction = Some(compaction);
            control
        };
        let mut control = owners(&member);
        assert_eq!(respell(&control, &member, &lead), owners(&lead));
        // An owner that is not the member's file stays.
        control.owner =
            SettingOwner::env("CLAUDE_CODE_IDLE_COMPACTION").with(crate::owner::Note::Default);
        assert_eq!(
            respell(&control, &member, &lead).owner.to_string(),
            "CLAUDE_CODE_IDLE_COMPACTION (default)"
        );
        let control = owners(&other);
        assert_eq!(respell(&control, &other, &lead), control);
    }

    #[test]
    fn a_scenario_at_the_current_ttl_keeps_a_projects_own_default() {
        // A root answered as paid by a plan defaults to 1h; a project that sends its requests
        // to Bedrock defaults to 5m under the same unset setting.
        let mut p = profile();
        p.ttl.main.value = Some(Ttl::OneHour);
        let mut bedrock = p.idle.clone().unwrap();
        let mut ttl = p.ttl.clone();
        ttl.main.value = Some(Ttl::FiveMinutes);
        bedrock.ttl = Some(ttl);
        p.idle_directories = Some(IndexMap::from_iter([("/bedrock".to_string(), bedrock)]));
        let group = crate::rows::Group::one(&p);
        let scopes = Scopes::new(&group);
        let scenario = |main| PerBucket {
            main: Some(main),
            subagent: Some(Ttl::FiveMinutes),
        };
        // The current settings keep the project's 5m; the lead scope takes any scenario.
        assert_eq!(
            scopes.ttls(Some(0), &scenario(Ttl::OneHour)).main,
            Some(Ttl::FiveMinutes)
        );
        assert_eq!(
            scopes.ttls(Some(0), &scenario(Ttl::FiveMinutes)).main,
            Some(Ttl::FiveMinutes)
        );
        assert_eq!(
            scopes.ttls(None, &scenario(Ttl::OneHour)).main,
            Some(Ttl::OneHour)
        );
        assert_eq!(
            scopes.ttls(None, &scenario(Ttl::FiveMinutes)).main,
            Some(Ttl::FiveMinutes)
        );
    }

    /// The target requests beside one calibration sample: a linked summary and its resume.
    fn data(target: Vec<Request>, boundaries: Vec<StructuralEvent>) -> Scan {
        let mut sample = summary("summary", 1.0, "sample");
        sample.source = Some("compact".into());
        let mut resumed = in_session(request("sample-resume", 3.0, 15_000), "sample");
        resumed.parts[0].usage = usage(15_000, 5000, 0, Ttl::OneHour);
        let mut requests = vec![sample, resumed];
        requests.extend(target);
        requests.sort_by_key(|r| r.time);
        let mut events = vec![event()];
        events.extend(boundaries);
        events.sort_by_key(|e| e.time);
        Scan {
            snapshot_started_at: "1970-01-01T00:00:00.000Z".into(),
            snapshot_finished_at: "1970-01-01T00:00:00.000Z".into(),
            profiles: vec![profile()],
            requests,
            events,
            ..Default::default()
        }
    }

    #[derive(Default)]
    struct Policies {
        ttls: Vec<TtlCheck>,
        windows: Vec<CompactionCheck>,
        estimates: IndexMap<Text, UsageEstimate>,
        /// Overrides the scan's window start.
        since: Option<Millis>,
    }

    fn check_with(scan: &Scan, now: f64, policies: &Policies) -> IdleCheck {
        checks_with(scan, now, policies).remove(0)
    }

    /// Every owner's line for `scan`.
    fn checks_with(scan: &Scan, now: f64, policies: &Policies) -> Vec<IdleCheck> {
        let catalog = prices();
        // Charging converts linked summaries to compaction parts, which the idle replay reads.
        let mut scan = scan.clone();
        let summaries = compaction_charges(&mut scan, &catalog);
        let ttls: Vec<&TtlCheck> = policies.ttls.iter().collect();
        let windows: Vec<&CompactionCheck> = policies.windows.iter().collect();
        let options = IdleOptions {
            scan: &scan,
            catalog: &catalog,
            summaries: &summaries,
            estimates: &policies.estimates,
            ttls: &ttls,
            windows: &windows,
            since: policies.since.or(scan.since),
            now: (now * MINUTE as f64) as Millis,
        };
        idle_checks(&options)
    }

    /// The full report for `scan`, as the CLI builds it.
    fn report(scan: Scan, now: f64) -> Report {
        analyze(AnalyzeOptions {
            scan,
            catalog: &prices(),
            since: None,
            now: (now * MINUTE as f64) as Millis,
            max_cost_per_use_usd: 1.0,
            reading: None,
        })
        .unwrap()
    }

    fn check(scan: &Scan, now: f64) -> IdleCheck {
        check_with(scan, now, &Policies::default())
    }

    fn near(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("a value");
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    /// How many of `counts`' periods have a kind `matches` accepts.
    fn periods(counts: &PeriodCounts, matches: impl Fn(&PeriodKind) -> bool) -> u64 {
        counts
            .groups
            .iter()
            .filter(|g| matches(&g.kind))
            .map(|g| g.periods)
            .sum()
    }

    fn base<V>(action: Action, owner: SettingOwner, recommended: Option<V>) -> CheckBase<V> {
        CheckBase {
            profile: "profile".into(),
            profiles: vec!["profile".into()],
            history_profiles: vec![],
            evidence: Evidence::Estimated,
            action,
            current: None,
            recommended,
            owner,
            since: None,
            until: None,
            window_basis: String::new(),
            baseline: String::new(),
            requests: 0,
            coverage: None,
            savings_usd: None,
            margin: None,
            monthly_savings_usd: None,
            break_even: None,
            assumptions: vec![],
            uncertainty: vec![],
            sources: vec![],
            upgrade: None,
        }
    }

    /// Sessions like the convergence test's, each saving 2.196 with idle on, under `ids`.
    fn sessions_saving(ids: &[&str]) -> Vec<Request> {
        ids.iter()
            .flat_map(|id| {
                let mut follow = request(&format!("{id}-follow"), 201.0, 1000);
                follow.parts[0].usage = usage(1000, 301_000, 0, Ttl::OneHour);
                [
                    request(&format!("{id}-before"), 100.0, 300_000),
                    request(&format!("{id}-return"), 200.0, 301_000),
                    follow,
                ]
                .map(|r| in_session(r, id))
            })
            .collect()
    }

    #[test]
    fn pairs_extrapolate_only_from_sessions_idle_could_act_on() {
        let usd = |v: f64| crate::prices::known_cost(Usd::from_f64(v));
        let (zero, unknown) = (zero_cost(), unknown_cost("synthetic"));
        // A priced session no mode acts on counts exactly, beside the extrapolated ones.
        let (estimate, coverage) = paired([
            (&usd(3.0), &zero, true, None),
            (&usd(5.0), &zero, true, None),
            (&unknown, &zero, true, None),
            (&usd(1.0), &zero, false, None),
        ]);
        let estimate = estimate.unwrap();
        near(Some(estimate.usd), 4.0 * 3.0 + 1.0);
        assert!(matches!(estimate.margin, Some(Margin::Usd(m)) if m > 0.0));
        assert_eq!(
            coverage,
            Coverage {
                priced: 3,
                total: 4,
                ..Default::default()
            }
        );
        // Sessions T3 left open stand in at the line's share; one idle could not act on
        // stands for nothing.
        let half = Some(Some(0.5));
        let (estimate, coverage) = paired([
            (&usd(3.0), &zero, true, None),
            (&usd(5.0), &zero, true, None),
            (&usd(9.0), &zero, true, half),
            (&unknown, &zero, true, half),
            (&usd(1.0), &zero, false, half),
        ]);
        near(estimate.map(|e| e.usd), 4.0 * 3.0);
        assert_eq!(
            coverage,
            Coverage {
                priced: 2,
                total: 3,
                left_out: 2,
                stand_ins: Some(1),
            }
        );
        // A left-out session with no share leaves nothing estimated.
        let (estimate, _) = paired([
            (&usd(3.0), &zero, true, None),
            (&usd(9.0), &zero, true, Some(None)),
        ]);
        assert_eq!(estimate, None);
        // A share, even one that rounds to no session, needs a settled acting session to
        // stand for it.
        let quarter = Some(Some(0.25));
        let (estimate, coverage) = paired([
            (&usd(9.0), &zero, true, quarter),
            (&usd(1.0), &zero, false, None),
        ]);
        assert_eq!((estimate, coverage.stand_ins), (None, None));
        // Nothing priced where idle could act leaves nothing to extrapolate from.
        let (estimate, _) = paired([
            (&unknown, &zero, true, None),
            (&usd(1.0), &zero, false, None),
        ]);
        assert_eq!(estimate, None);
        // Every session priced is exact.
        let (estimate, coverage) = paired([
            (&usd(2.0), &usd(0.5), true, None),
            (&usd(1.0), &zero, false, None),
        ]);
        assert_eq!(
            estimate,
            Some(Estimate {
                usd: 2.5,
                margin: None
            })
        );
        assert_eq!(
            coverage,
            Coverage {
                priced: 2,
                total: 2,
                ..Default::default()
            }
        );
    }

    #[test]
    fn an_unpriced_session_is_extrapolated_from_those_idle_could_act_on() {
        let mut target = sessions_saving(&["one", "two", "three"]);
        // Its idle period's size is unrecorded, so on cannot be priced there.
        target[6].parts[0].usage.input = None;
        // Never idle long enough to trigger, so it changes nothing and counts exactly.
        target.push(in_session(request("short", 199.0, 300_000), "short"));
        target.push(in_session(request("short-return", 200.0, 301_000), "short"));
        let scan = data(target, vec![]);
        let c = check(&scan, 202.0);
        let a = &c.after_recommendations;
        // The calibration sample's session is idle too, never long enough to trigger.
        assert_eq!(
            a.coverage,
            Coverage {
                priced: 4,
                total: 5,
                ..Default::default()
            }
        );
        // Two priced sessions of three that idle could act on, scaled to all three; the
        // session it could not act on adds its exact zero rather than diluting them.
        near(a.delta.map(|d| d.usd), -2.196 * 3.0);
        assert_eq!(a.delta.unwrap().margin, Some(Margin::Usd(0.0)));
        assert!(a.cost.on.total_usd.is_none(), "the total keeps its unknown");
        assert_eq!(c.base.action, Action::Change);
        assert_eq!(c.base.recommended, Some(true));
        assert_eq!(c.base.evidence, Evidence::Estimated);
        near(c.base.savings_usd, 2.196 * 3.0);
        assert_eq!(c.base.margin, Some(Margin::Usd(0.0)));
        assert_eq!(c.base.coverage, Some(a.coverage));
        // Each sensitivity run is paired the same way.
        assert!(a.sensitivity.open_delta.and_then(|d| d.margin).is_some());
        // The re-read break-even counts only the priced sessions' resumed summaries, so it
        // matches one priced session's.
        let one = check(&data(sessions_saving(&["one"]), vec![]), 202.0);
        let per_summary = |c: &IdleCheck| {
            c.after_recommendations
                .sensitivity
                .reread_break_even_usd_per_resumed_summary
        };
        assert!(per_summary(&one).is_some());
        near(per_summary(&c), per_summary(&one).unwrap());
        // Doctor's full run recommends the 5m TTL these requests favor, which leaves idle
        // compaction inapplicable, but the current-settings comparison keeps its margin.
        let rendered = format_report(&report(scan, 202.0), ReportOptions::default());
        assert!(
            rendered.contains("default on, costs ~$1,430/mo ± $0 more"),
            "{rendered}"
        );
    }

    #[test]
    fn a_failed_session_replay_is_unpriced_but_the_rest_still_decide() {
        let mut target = sessions_saving(&["one", "two"]);
        // A project policy that changes within one conversation leaves its replay unresolved.
        target[1].cwd = Some("/elsewhere".into());
        // So it does in a session never idle long enough to trigger, which changes nothing.
        let mut short = in_session(request("short-return", 200.0, 301_000), "short");
        short.cwd = Some("/elsewhere".into());
        target.extend([in_session(request("short", 199.0, 300_000), "short"), short]);
        let mut s = data(target, vec![]);
        let profile = &mut s.profiles[0];
        let mut ttl = profile.ttl.clone();
        ttl.main.value = Some(Ttl::FiveMinutes);
        profile.idle_directories = Some(IndexMap::from_iter([(
            "/elsewhere".to_string(),
            IdleControl {
                ttl: Some(ttl),
                ..profile.idle.clone().unwrap()
            },
        )]));
        let c = check(&s, 202.0);
        let a = &c.after_recommendations;
        assert!(
            a.unknown.iter().any(|u| u == POLICY_CHANGE),
            "{:?}",
            a.unknown
        );
        assert_eq!(
            a.coverage,
            Coverage {
                priced: 3,
                total: 4,
                ..Default::default()
            }
        );
        near(a.delta.map(|d| d.usd), -2.196 * 2.0);
        assert_eq!(a.delta.unwrap().margin, Some(Margin::Unmeasured));
        assert_eq!(c.base.recommended, Some(true));
    }

    #[test]
    fn on_wins_with_full_prefix_warm_summary_and_expired_resume_until_convergence() {
        let mut follow = request("follow", 201.0, 1000);
        follow.parts[0].usage = usage(1000, 301_000, 0, Ttl::OneHour);
        let s = data(
            vec![
                request("before", 100.0, 300_000),
                request("return", 200.0, 301_000),
                follow,
            ],
            vec![],
        );
        let c = check(&s, 202.0);
        assert_eq!(c.base.action, Action::Change);
        assert_eq!(c.base.recommended, Some(true));
        let a = &c.after_recommendations;
        // The sample's 2k-token summary costs $0.10 (as an unresumed final shows) and leaves a
        // 20k prefix. First replaced prefix: 21k cold writes; following 22k reads 21k and
        // writes 1k. Off: 301k cold writes; following 302k reads 301k and writes 1k.
        near(a.delta.map(|d| d.usd), -2.196);
        near(
            Some(a.cost.on.total_usd.unwrap().to_f64() - a.cost.off.total_usd.unwrap().to_f64()),
            a.delta.map(|d| d.usd).unwrap(),
        );
        assert!(
            a.sensitivity
                .reread_break_even_usd_per_resumed_summary
                .unwrap()
                > 0.0
        );
        // No known-on cohort, so the documented-trigger fallback activates the period fully.
        assert!(a.activation_cohorts.is_empty());
        let after_expiry = |k: &PeriodKind| {
            k.status == PeriodStatus::Eligible && k.return_timing == ReturnTiming::AfterExpiry
        };
        assert_eq!(periods(&a.periods, after_expiry), 1);
    }

    #[test]
    fn unresumed_summaries_cost_money_and_recent_finals_are_censored() {
        let mut s = data(vec![request("final", 100.0, 300_000)], vec![]);
        let c = check(&s, 200.0);
        assert_eq!(c.base.recommended, Some(false));
        assert_eq!(c.base.action, Action::Keep);
        let a = &c.after_recommendations;
        // The final period's summary is all that changes.
        near(a.delta.map(|d| d.usd), 0.1);
        let eligible_final = |k: &PeriodKind| {
            k.status == PeriodStatus::Eligible && k.return_timing == ReturnTiming::Final
        };
        assert_eq!(periods(&a.periods, eligible_final), 1);
        near(a.sensitivity.closed_delta.map(|d| d.usd), 0.0);
        near(a.sensitivity.open_delta.map(|d| d.usd), 0.1);
        let recent = check(&s, 150.0);
        let recent = &recent.after_recommendations;
        assert_eq!(recent.periods.with_status(PeriodStatus::Censored), 1);
        near(recent.delta.map(|d| d.usd), 0.0);
        s.profiles[0].idle.as_mut().unwrap().value = Some(true);
        let off = check(&s, 200.0);
        assert_eq!(off.base.action, Action::Change);
        assert_eq!(off.base.recommended, Some(false));
    }

    #[test]
    fn no_gap_long_enough_is_not_evidence() {
        let target = [0.0, 10.0, 20.0, 30.0]
            .iter()
            .map(|m| request(&format!("r{m}"), m + 100.0, 300_000))
            .collect();
        let mut s = data(target, vec![]);
        s.profiles[0].idle.as_mut().unwrap().value = Some(true);
        let c = check(&s, 140.0);
        near(c.after_recommendations.delta.map(|d| d.usd), 0.0);
        let could_trigger =
            |k: &PeriodKind| !matches!(k.status, PeriodStatus::Censored | PeriodStatus::Ineligible);
        assert_eq!(periods(&c.after_recommendations.periods, could_trigger), 0);
        assert_eq!(c.base.recommended, None);
        assert_eq!(c.base.action, Action::Advisory);
        let text = format_report(
            &report(s, 140.0),
            ReportOptions {
                details: true,
                ..Default::default()
            },
        );
        assert!(
            !text.contains("Summarizing idle sessions cost less"),
            "{text}"
        );
        assert!(text.contains("never idle long enough"), "{text}");
    }

    #[test]
    fn external_cache_evidence_and_near_expiry_timing_can_make_on_lose() {
        for minute in [158.0, 200.0] {
            let mut back = request("return", minute, 1000);
            back.parts[0].usage = usage(1000, 300_000, 0, Ttl::OneHour);
            let c = check(
                &data(vec![request("before", 100.0, 300_000), back], vec![]),
                minute + 1.0,
            );
            assert_eq!(c.base.recommended, Some(false));
            let a = &c.after_recommendations;
            near(a.delta.map(|d| d.usd), 0.161);
            let expected = if minute == 158.0 {
                ReturnTiming::NearExpiry
            } else {
                ReturnTiming::AfterExpiry
            };
            assert_eq!(periods(&a.periods, |k| k.return_timing == expected), 1);
            if minute == 158.0 {
                near(a.sensitivity.late_trigger_delta.map(|d| d.usd), 0.0);
            }
        }
    }

    #[test]
    fn aggregate_winner_can_differ_from_most_periods_and_sensitivity_can_cross_zero() {
        let mut target = vec![
            request("before", 100.0, 300_000),
            request("return", 200.0, 301_000),
        ];
        for i in 0..3 {
            let id = format!("final-{i}");
            target.push(in_session(request(&id, 100.0, 300_000), &id));
        }
        let c = check(&data(target, vec![]), 201.0);
        assert_eq!(c.base.recommended, Some(true));
        near(c.after_recommendations.delta.map(|d| d.usd), -1.84);
        let mut targets = vec![
            request("before", 100.0, 300_000),
            request("return", 200.0, 21_000),
        ];
        for i in 0..22 {
            let id = format!("uncertain-{i}");
            targets.push(in_session(request(&id, 100.0, 300_000), &id));
        }
        let observed = notice("observed-idle", "target", 199.0, None);
        let mixed = check(&data(targets, vec![observed]), 201.0);
        let sensitivity = &mixed.after_recommendations.sensitivity;
        assert!(sensitivity.closed_delta.map(|d| d.usd).unwrap() < 0.0);
        assert!(sensitivity.open_delta.map(|d| d.usd).unwrap() > 0.0);
        assert_eq!(mixed.base.recommended, Some(false));
        assert_eq!(mixed.base.action, Action::Keep);
        let fraction = sensitivity.lifetime_break_even_fraction.unwrap();
        assert!(fraction > 0.0 && fraction < 1.0, "{fraction}");
    }

    #[test]
    fn missing_full_prefix_calibration_and_unknown_eligibility_stay_unpriced() {
        for mode in [
            "sample",
            "version",
            "desktop",
            "flags",
            "threshold",
            "window",
            "input",
        ] {
            let mut s = data(vec![request("final", 100.0, 300_000)], vec![]);
            let last = s.requests.len() - 1;
            match mode {
                "sample" => s.requests.retain(|r| &*r.id != "summary"),
                "version" => s.requests[last].version = None,
                "desktop" => s.requests[last].client = Some("claude-desktop".into()),
                "flags" => s.requests[last].version = Some("2.1.300".into()),
                "threshold" => s.profiles[0].idle.as_mut().unwrap().threshold = None,
                "window" => s.profiles[0].compaction.default.value = None,
                _ => s.requests[last].parts[0].usage.input = None,
            }
            let c = check(&s, 200.0);
            assert_eq!(c.after_recommendations.delta.map(|d| d.usd), None, "{mode}");
            assert_eq!(c.base.recommended, None, "{mode}");
            assert_eq!(c.base.action, Action::Advisory, "{mode}");
        }
    }

    #[test]
    fn idle_replay_preserves_comparison_estimates_without_an_explicit_window() {
        let mut s = data(vec![request("estimated", 100.0, 300_000)], vec![]);
        let last = s.requests.len() - 1;
        let part = s.requests[last].parts[0].clone();
        s.requests[last].parts[0].usage.input = None;
        s.profiles[0].compaction.default.value = None;
        let estimate = UsageEstimate {
            request: "estimated".into(),
            evidence: EstimateEvidence::Estimated,
            basis: vec!["synthetic recorded attempt input".into()],
            part: Some(part),
            max_output_tokens: None,
            reason: "comparison-only input estimate",
            assumptions: vec![],
        };
        let policies = Policies {
            estimates: IndexMap::from_iter([("estimated".into(), estimate)]),
            since: Some(100 * MINUTE),
            ..Policies::default()
        };
        let c = check_with(&s, 200.0, &policies);
        let current = &c.current_settings;
        assert_eq!(current.context_sizes, [Some(300_000)]);
        near(Some(current.cost.off.known_usd.to_f64()), 2.4);
        assert_eq!(current.delta.map(|d| d.usd), None);
        assert_eq!(c.usage_estimates.len(), 1);
    }

    #[test]
    fn directories_sized_apart_replay_their_own_tuned_windows() {
        let mut open = request("open", 100.0, 150_000);
        open.cwd = Some("/open".into());
        let mut capped = in_session(request("capped", 101.0, 150_000), "elsewhere");
        capped.cwd = Some("/capped".into());
        let mut s = data(vec![open, capped], vec![]);
        let unset = |env: &Env| {
            compaction_controls(&CompactionSources {
                harness: Harness::Claude,
                user: &Map::new(),
                managed: &Map::new(),
                env,
                file: "settings.json",
                managed_file: "managed.json",
                scopes: None,
            })
            .unwrap()
        };
        let mut cap = Env::default();
        cap.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
        let profile = &mut s.profiles[0];
        profile.compaction = unset(&Env::default());
        let idle = profile.idle.clone().unwrap();
        profile.idle_directories = Some(IndexMap::from_iter([
            (
                "/open".to_string(),
                IdleControl {
                    compaction: Some(unset(&Env::default())),
                    ..idle.clone()
                },
            ),
            (
                "/capped".to_string(),
                IdleControl {
                    compaction: Some(unset(&cap)),
                    ..idle
                },
            ),
        ]));
        crate::controls::tune_windows(&mut s);
        let row = "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow";
        let windows: Vec<(String, Option<i64>)> = check(&s, 200.0)
            .current_settings
            .windows
            .into_iter()
            .map(|w| (w.owner.to_string(), w.value))
            .collect();
        assert_eq!(
            windows,
            [
                (row.to_string(), Some(967_000)),
                (
                    format!("{row} (under CLAUDE_CODE_DISABLE_1M_CONTEXT=1)"),
                    Some(200_000)
                ),
            ]
        );

        // Rollout settings can split the replay even if both scopes inherit the same row.
        for r in &mut s.requests {
            r.version = Some("2.1.334".into());
            r.client = Some("cli".into());
        }
        let env = Env::from_iter([("DISABLE_TELEMETRY".into(), "1".into())]);
        let dirs = s.profiles[0].idle_directories.as_mut().unwrap();
        dirs["/capped"].compaction = Some(unset(&env));
        crate::controls::tune_windows(&mut s);
        let check = check(&s, 200.0);
        let windows: Vec<_> = check
            .current_settings
            .windows
            .iter()
            .map(|w| (w.owner.to_string(), w.value))
            .collect();
        assert_eq!(
            windows,
            [(row.to_string(), None), (row.to_string(), Some(367_000))]
        );
    }

    #[test]
    fn a_completed_or_replaced_turn_clears_abandoned_tool_waits() {
        for tool_id in [None, Some("abandoned")] {
            for kind in [EventKind::TurnStart, EventKind::TurnEnd] {
                let mut s = data(vec![request("final", 100.0, 300_000)], vec![]);
                s.events.push(StructuralEvent {
                    tool_id: tool_id.map(Id::from),
                    ..session_event("abandoned", EventKind::ToolStart, "target", 50.0)
                });
                s.events
                    .push(session_event("completion", kind, "target", 90.0));
                s.events.sort_by_key(|e| e.time);
                let c = check(&s, 200.0);
                let a = &c.after_recommendations;
                assert_eq!(a.periods.with_status(PeriodStatus::Eligible), 1);
                near(a.delta.map(|d| d.usd), 0.1);
            }
        }
    }

    #[test]
    fn unsupported_clients_and_prerequisites_do_not_emit_an_idle_toggle() {
        for mode in [
            "sdk", "subagent", "tool", "size", "window", "ttl", "disabled", "old",
        ] {
            let mut s = data(vec![request("final", 100.0, 300_000)], vec![]);
            let last = s.requests.len() - 1;
            let r = &mut s.requests[last];
            match mode {
                "sdk" => r.client = Some("sdk-ts".into()),
                "subagent" => r.agent = Agent::Subagent,
                "tool" => {
                    let time = r.time;
                    s.events.push(StructuralEvent {
                        tool_id: Some("tool".into()),
                        time,
                        request: Some("final".into()),
                        ..session_event("tool", EventKind::ToolStart, "target", 0.0)
                    });
                }
                "size" => r.parts[0].usage = usage(100_000, 0, 0, Ttl::FiveMinutes),
                "window" => s.profiles[0].compaction.default.value = Some(200_000),
                "ttl" => s.profiles[0].ttl.main.value = Some(Ttl::FiveMinutes),
                "disabled" => s.profiles[0].idle.as_mut().unwrap().auto_compact = Some(false),
                _ => r.version = Some("2.1.289".into()),
            }
            let c = check(&s, 200.0);
            assert_ne!(c.base.action, Action::Change, "{mode}");
            if mode != "old" {
                near(c.after_recommendations.delta.map(|d| d.usd), 0.0);
            }
            // Only the version holds the old client back; with no flag recorded, the toggle
            // needs the release that dropped it.
            let upgrade = c.base.upgrade.as_ref().map(|u| (u.needs, u.ran.as_deref()));
            if mode == "old" {
                assert_eq!(upgrade, Some((FLAG_FREE, Some("2.1.289"))));
            } else {
                assert_eq!(upgrade, None, "{mode}");
            }
        }
    }

    #[test]
    fn the_latest_interactive_request_sets_the_version_to_upgrade() {
        let run_from = |client: &str, main_version: &str, other_version: &str| {
            let mut main = request("final", 100.0, 300_000);
            main.version = Some(main_version.into());
            let mut helper = request("helper", 150.0, 1_000);
            helper.agent = Agent::Subagent;
            helper.client = Some(client.into());
            helper.version = Some(other_version.into());
            let c = check(&data(vec![main, helper], vec![]), 200.0);
            c.base.upgrade.map(|u| (u.needs, u.ran))
        };
        let run = |main_version, subagent_version| run_from("cli", main_version, subagent_version);
        // An Agent SDK app or remote session on the same settings file pins its own Claude Code.
        for client in ["sdk-ts", "remote_mobile", "mcp"] {
            assert_eq!(run_from(client, "2.1.314", "2.1.289"), None, "{client}");
        }
        // A later subagent shows the install was upgraded since the last main request.
        assert_eq!(run("2.1.289", "2.1.314"), None);
        assert_eq!(
            run("2.1.314", "2.1.289"),
            Some((FLAG_FREE, Some("2.1.289".into())))
        );
    }

    #[test]
    fn a_project_with_its_own_toggle_still_shows_the_installs_version() {
        // The install was upgraded in a project whose own setting owns its toggle: the same
        // binary runs the home's next session, so the home line advises no upgrade.
        let mut home = request("final", 100.0, 300_000);
        home.version = Some("2.1.289".into());
        let mut project = in_session(request("project", 150.0, 1_000), "project");
        project.cwd = Some("/project".into());
        project.version = Some("2.1.314".into());
        let mut s = data(vec![home, project], vec![]);
        let home_owner = s.profiles[0].idle.as_ref().unwrap().owner.clone();
        let mut own = s.profiles[0].idle.clone().unwrap();
        own.owner = SettingOwner::key("/project/.claude/settings.json", "idleCompaction");
        s.profiles[0].idle_directories = Some(IndexMap::from_iter([("/project".to_string(), own)]));
        let line = |s: &Scan| {
            checks_with(s, 200.0, &Policies::default())
                .into_iter()
                .find(|c| c.base.owner == home_owner)
                .expect("the home's line")
        };
        assert_eq!(line(&s).base.upgrade, None);
        // Before that upgrade, the home's line advises it.
        s.requests
            .iter_mut()
            .find(|r| &*r.id == "project")
            .unwrap()
            .version = Some("2.1.289".into());
        let upgrade = line(&s).base.upgrade.map(|u| (u.needs, u.ran));
        assert_eq!(upgrade, Some((FLAG_FREE, Some("2.1.289".into()))));
    }

    #[test]
    fn ttl_and_window_choices_decide_applicability_while_the_current_comparison_is_retained() {
        let s = data(vec![request("final", 100.0, 300_000)], vec![]);
        let ttl = make_ttl_check("profile", Bucket::Main, Action::Change, Ttl::FiveMinutes);
        let window = CompactionCheck {
            base: base(
                Action::Change,
                SettingOwner::key("settings.json", "autoCompactWindow"),
                Some(100_000),
            ),
            bucket: "all",
            model: None,
            models: vec![],
            unset: false,
            setting: None,
            baseline_cost: zero_cost(),
            observed_summary_cost: zero_cost(),
            ttls: PerBucket::default(),
            scenarios: vec![],
            cap: None,
            usage_estimates: vec![],
            cache_evidence: vec![],
            unsettable: None,
        };
        for policies in [
            Policies {
                ttls: vec![ttl],
                ..Policies::default()
            },
            Policies {
                windows: vec![window],
                ..Policies::default()
            },
        ] {
            let c = check_with(&s, 200.0, &policies);
            near(c.current_settings.delta.map(|d| d.usd), 0.1);
            assert!(!c.after_recommendations.applicable);
            assert_eq!(c.base.action, Action::Advisory);
            assert_eq!(c.base.recommended, None);
        }
    }

    #[test]
    fn known_applied_idle_uses_measured_summary_once_and_observed_resumed_geometry() {
        let applied = notice("applied", "target", 199.0, Some("idle-summary"));
        let s = data(
            vec![
                request("before", 100.0, 300_000),
                summary("idle-summary", 154.0, "target"),
                request("return", 200.0, 21_000),
            ],
            vec![applied],
        );
        let c = check(&s, 201.0);
        let a = &c.after_recommendations;
        assert_eq!(
            periods(&a.periods, |k| k.outcome == PeriodOutcome::Applied),
            1
        );
        // The measured $0.10 summary, then the resume reads 21k instead of 300k.
        near(
            a.delta.map(|d| d.usd),
            0.1 - ((300_000 - 21_000) * 8) as f64 / 1e6,
        );
        near(
            Some(a.cost.on.total_usd.unwrap().to_f64() - a.cost.off.total_usd.unwrap().to_f64()),
            a.delta.map(|d| d.usd).unwrap(),
        );
    }

    #[test]
    fn same_cohort_applied_fraction_charges_finals_once_and_never_transfers_versions() {
        let applied = notice("applied", "yes", 199.0, Some("idle-summary"));
        let mut different = in_session(request("different", 100.0, 300_000), "different");
        different.version = Some("2.1.315".into());
        let mut s = data(
            vec![
                in_session(request("yes", 100.0, 300_000), "yes"),
                summary("idle-summary", 154.0, "yes"),
                in_session(request("yes-return", 200.0, 21_000), "yes"),
                in_session(request("no", 100.0, 300_000), "no"),
                in_session(request("no-return", 200.0, 301_000), "no"),
                in_session(request("final", 100.0, 300_000), "final"),
                different,
            ],
            vec![applied],
        );
        for session in ["yes", "no"] {
            s.events.insert(
                0,
                StructuralEvent {
                    settings: [
                        ("idleCompaction".to_string(), Scalar::Bool(true)),
                        ("promptCacheTtl".to_string(), Scalar::Text("1h".into())),
                        ("autoCompactEnabled".to_string(), Scalar::Bool(true)),
                    ]
                    .into_iter()
                    .collect(),
                    ..session_event(
                        &format!("settings-{session}"),
                        EventKind::Settings,
                        session,
                        99.0,
                    )
                },
            );
        }
        let copy = |id: &str, as_id: &str| {
            let mut r = s.requests.iter().find(|r| &*r.id == id).unwrap().clone();
            r.id = as_id.into();
            r.session = "different-sample".into();
            r.version = Some("2.1.315".into());
            r
        };
        let copies = [
            copy("summary", "different-summary"),
            copy("sample-resume", "different-version-sample"),
        ];
        s.requests.extend(copies);
        s.requests.sort_by_key(|r| r.time);
        let mut different = event();
        different.id = "different-boundary".into();
        different.origins = origin("different-sample", 7);
        different.request = Some("different-summary".into());
        different.session = "different-sample".into();
        different.version = Some("2.1.315".into());
        s.events.push(different);
        s.events.sort_by_key(|e| e.time);
        let c = check(&s, 201.0);
        let a = &c.after_recommendations;
        // The other version forms no cohort of its own, so it falls back to full activation.
        assert_eq!(a.activation_cohorts.len(), 1);
        assert_eq!(a.activation_cohorts[0].fraction, 0.5);
        assert_eq!(
            periods(&a.periods, |k| k.outcome == PeriodOutcome::NotApplied),
            1
        );
        // `yes` as measured, `no` unchanged, `final` half of a $0.10 summary at the cohort's
        // fraction, and `different` a whole one.
        let applied = 0.1 - ((300_000 - 21_000) * 8) as f64 / 1e6;
        near(a.delta.map(|d| d.usd), applied + 0.05 + 0.1);
        assert!(
            c.base
                .uncertainty
                .join(" ")
                .contains("discarded summaries never ran")
        );
        // A session T3 left open with another owner calibrates no activation for this line.
        let mut s = s;
        for r in s.requests.iter_mut().filter(|r| &*r.session == "no") {
            r.profiles = vec![profile().id, "t3:/state:agent".into()].into();
        }
        let c = check(&s, 201.0);
        let a = &c.after_recommendations;
        assert_eq!(a.coverage.left_out, 1);
        assert_eq!(a.activation_cohorts[0].fraction, 1.0);
    }

    #[test]
    fn a_net_zero_tie_is_not_evidence_for_either_toggle() {
        for current in [false, true] {
            let mut s = data(
                vec![
                    request("before", 100.0, 312_500),
                    request("return", 200.0, 312_500),
                ],
                vec![],
            );
            s.requests[0].parts[0].usage = usage(0, 312_500, 3125, Ttl::FiveMinutes);
            s.requests[1].parts[0].usage = usage(296_875, 0, 0, Ttl::OneHour);
            s.events[0].pre_tokens = Some(312_500);
            s.since = Some(100 * MINUTE);
            s.profiles[0].idle.as_mut().unwrap().value = Some(current);
            let c = check(&s, 201.0);
            near(c.after_recommendations.delta.map(|d| d.usd), 0.0);
            assert_eq!(c.base.recommended, None);
            assert_eq!(c.base.action, Action::Advisory);
            let mut report = report(s, 201.0);
            report.checks.retain(|r| matches!(r, CheckResult::Idle(_)));
            report.checks[0] = CheckResult::Idle(c);
            let text = format_report(
                &report,
                ReportOptions {
                    details: true,
                    ..Default::default()
                },
            );
            assert!(text.contains("on and off cost the same"), "{text}");
        }
    }

    #[test]
    fn later_observed_compaction_reprices_carried_summary_input_once_and_converges() {
        let mut later = request("later-summary", 220.0, 0);
        later.parts[0].kind = PartKind::Compaction;
        later.parts[0].usage = usage(0, 302_000, 2000, Ttl::FiveMinutes);
        let mut boundary = session_event("later", EventKind::Compaction, "target", 220.5);
        boundary.request = Some("later-summary".into());
        boundary.pre_tokens = Some(302_000);
        let mut follow = request("follow", 210.0, 1000);
        follow.parts[0].usage = usage(1000, 301_000, 0, Ttl::OneHour);
        let s = data(
            vec![
                request("before", 100.0, 300_000),
                request("return", 200.0, 301_000),
                follow,
                later,
                request("converged", 221.0, 20_000),
            ],
            vec![boundary],
        );
        let c = check(&s, 222.0);
        let a = &c.after_recommendations;
        near(a.delta.map(|d| d.usd), -2.252);
        near(
            Some(a.cost.on.total_usd.unwrap().to_f64() - a.cost.off.total_usd.unwrap().to_f64()),
            -2.252,
        );
    }

    #[test]
    fn recorded_final_idle_summaries_are_charged_without_a_resumed_prefix_estimate() {
        let applied = notice("applied-final", "target", 155.0, Some("idle-summary"));
        let s = data(
            vec![
                request("final", 100.0, 300_000),
                summary("idle-summary", 154.0, "target"),
            ],
            vec![applied],
        );
        let c = check(&s, 200.0);
        near(c.after_recommendations.delta.map(|d| d.usd), 0.1);
        assert_eq!(c.base.recommended, Some(false));
        let a = &c.after_recommendations;
        assert_eq!(
            periods(&a.periods, |k| k.outcome == PeriodOutcome::Applied),
            1
        );
    }

    #[test]
    fn context_or_cohort_changes_after_a_summary_stay_unpriced_and_active_requests_are_ineligible()
    {
        for mode in ["decrease", "model", "active"] {
            let mut before = request("before", 100.0, 300_000);
            let tokens = if mode == "decrease" { 150_000 } else { 301_000 };
            let mut back = request("return", 200.0, tokens);
            if mode == "model" {
                back.parts[0].model = Some("claude-haiku-5-5".into());
            }
            if mode == "active" {
                before.end_time = 170 * MINUTE;
            }
            let c = check(&data(vec![before, back], vec![]), 201.0);
            let a = &c.after_recommendations;
            if mode == "active" {
                near(a.delta.map(|d| d.usd), 0.0);
                let active = |k: &PeriodKind| {
                    k.status == PeriodStatus::Ineligible && k.return_timing != ReturnTiming::Final
                };
                assert_eq!(periods(&a.periods, active), 1);
            } else {
                assert_eq!(a.delta.map(|d| d.usd), None, "{mode}");
                assert_eq!(c.base.action, Action::Advisory, "{mode}");
            }
        }
    }

    #[test]
    fn selected_windows_do_not_charge_pre_window_triggers_or_generation() {
        let mut s = data(
            vec![
                request("before", 100.0, 300_000),
                request("return", 200.0, 301_000),
            ],
            vec![],
        );
        s.since = Some(160 * MINUTE);
        let c = check(&s, 201.0);
        let a = &c.after_recommendations;
        near(a.delta.map(|d| d.usd), 0.0);
        // `before`'s gap is the only one that ends in a return.
        assert_eq!(
            periods(&a.periods, |k| k.return_timing != ReturnTiming::Final),
            0
        );
    }

    #[test]
    fn tied_ticks_put_boundaries_first_in_reverse_list_order() {
        // Requests, then boundaries, then idle triggers, as the tick list is built.
        let mut ticks = [
            ("request", tick_key(5, false, 0)),
            ("first boundary", tick_key(5, true, 1)),
            ("second boundary", tick_key(5, true, 2)),
            ("earlier boundary", tick_key(4, true, 3)),
            ("idle", tick_key(5, false, 4)),
        ];
        ticks.sort_by_key(|(_, key)| *key);
        let order: Vec<&str> = ticks.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            order,
            [
                "earlier boundary",
                "second boundary",
                "first boundary",
                "request",
                "idle"
            ]
        );
    }

    #[test]
    fn native_notices_are_the_only_parsed_attribution_and_project_owners_and_threshold_floor_resolve()
     {
        let w = Workspace::new();
        let text = |path: &std::path::Path| path.to_string_lossy().into_owned();
        let project = w.home.join("project");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir(project.join(".claude")).unwrap();
        let user =
            json!({"idleCompaction": true, "autoCompactWindow": 400000, "promptCacheTtl": "1h"});
        std::fs::write(w.claude.join("settings.json"), user.to_string()).unwrap();
        let local = json!({
            "idleCompaction": false,
            "env": {"CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS": "90000"},
            "promptCacheTtl": "5m",
        });
        let local_file = project.join(".claude").join("settings.local.json");
        std::fs::write(&local_file, local.to_string()).unwrap();
        let common = |mut row: Value| {
            row["sessionId"] = json!("native");
            row["version"] = json!("2.1.316");
            row["entrypoint"] = json!("cli");
            row["cwd"] = json!(text(&project));
            row
        };
        let request = common(json!({
            "type": "assistant",
            "querySource": "repl_main_thread",
            "timestamp": "1970-01-01T00:00:00.000Z",
            "message": {
                "id": "request",
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 300000,
                    "cache_creation": {
                        "ephemeral_1h_input_tokens": 300000,
                        "ephemeral_5m_input_tokens": 0,
                    },
                    "service_tier": "standard",
                },
            },
        }));
        let boundary = common(json!({
            "type": "system",
            "subtype": "compact_boundary",
            "uuid": "boundary",
            "timestamp": "1970-01-01T00:00:01.000Z",
            "compactMetadata": {
                "trigger": "auto",
                "preTokens": 300000,
                "postTokens": 2000,
                "precomputed": true,
            },
        }));
        let notice = common(json!({
            "type": "system",
            "subtype": "informational",
            "level": "notice",
            "uuid": "notice",
            "parentUuid": "boundary",
            "timestamp": "1970-01-01T00:00:02.000Z",
            "content": "Compacted while idle, before the prompt cache expired · turn off with \"idleCompaction\": false in settings.json",
        }));
        let file = w.claude.join("projects/project/native.jsonl");
        let write = |rows: &[&Value]| {
            let lines: String = rows.iter().map(|r| format!("{r}\n")).collect();
            std::fs::write(&file, lines).unwrap();
        };
        let attribution = |scan: &Scan| {
            scan.events
                .iter()
                .find(|e| e.kind == EventKind::Compaction)
                .unwrap()
                .idle_attribution
        };

        write(&[&request, &boundary, &notice]);
        let parsed = scan(&w.scan_options()).unwrap();
        assert_eq!(attribution(&parsed), IdleAttribution::Notice);
        let profile = parsed
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Claude)
            .unwrap();
        let owner = &profile.idle_directories.as_ref().unwrap()[text(&project).as_str()];
        assert_eq!(owner.value, Some(false));
        assert_eq!(owner.threshold, Some(100_000));
        assert_eq!(
            owner.owner.to_string(),
            format!("{}:idleCompaction", text(&local_file))
        );
        assert_eq!(
            owner.ttl.as_ref().unwrap().main.value,
            Some(Ttl::FiveMinutes)
        );
        let full = report(parsed, 100.0);
        assert!(!format!("{full:?}").contains("Compacted while idle"));
        assert!(format_report(&full, ReportOptions::default()).contains("Idle compaction"));
        let details = ReportOptions {
            details: true,
            ..ReportOptions::default()
        };
        assert!(format_report(&full, details).contains("idle-compaction"));

        // The walk from a notice passes through the boundary's summary message.
        let summary = common(json!({
            "type": "user",
            "uuid": "compact-summary",
            "parentUuid": "boundary",
            "timestamp": "1970-01-01T00:00:01.500Z",
            "isCompactSummary": true,
            "message": {"role": "user", "content": "SYNTHETIC_PRIVATE_SUMMARY"},
        }));
        let mut linked = notice.clone();
        linked["parentUuid"] = json!("compact-summary");
        write(&[&request, &boundary, &summary, &linked]);
        let linked = scan(&w.scan_options()).unwrap();
        assert_eq!(attribution(&linked), IdleAttribution::Notice);

        write(&[&request, &boundary]);
        let absent = scan(&w.scan_options()).unwrap();
        assert_eq!(attribution(&absent), IdleAttribution::Unknown);

        // A notice on another branch must not relabel an old boundary, even in the same session.
        for trigger in ["auto", "manual"] {
            let mut old = boundary.clone();
            old["compactMetadata"]["trigger"] = json!(trigger);
            let mut orphan = notice.clone();
            orphan["parentUuid"] = json!("missing-boundary");
            orphan["timestamp"] = json!("1970-01-01T02:00:00.000Z");
            write(&[&request, &old, &orphan]);
            let orphan = scan(&w.scan_options()).unwrap();
            assert_eq!(attribution(&orphan), IdleAttribution::Unknown, "{trigger}");
        }

        let mut untimed = notice.clone();
        untimed.as_object_mut().unwrap().remove("timestamp");
        write(&[&untimed]);
        let error = scan(&w.scan_options()).unwrap_err();
        assert!(
            error.message.contains("missing idle notice timestamp"),
            "{}",
            error.message
        );

        // Unix inherits this user-owned repository's local file; Windows uses the cwd.
        // A separate repository has no local override until one is written there.
        let nested = project.join("nested");
        let other = w.home.join("other-project");
        std::fs::create_dir_all(other.join(".git")).unwrap();
        for (cwd, inherits) in [(&nested, !cfg!(windows)), (&other, false)] {
            std::fs::create_dir_all(cwd.join(".claude")).unwrap();
            for explicit in [false, true] {
                if explicit {
                    std::fs::write(cwd.join(".claude/settings.local.json"), local.to_string())
                        .unwrap();
                }
                let mut moved = request.clone();
                moved["cwd"] = json!(text(cwd));
                moved["timestamp"] = json!("1970-01-01T01:00:00.000Z");
                moved["message"]["id"] = json!("selected");
                write(&[&request, &moved]);
                let selected = scan(&ScanOptions {
                    since: Some(MINUTE),
                    ..w.scan_options()
                })
                .unwrap();
                let profile = selected
                    .profiles
                    .iter()
                    .find(|p| p.harness == Harness::Claude)
                    .unwrap();
                let directories = profile.idle_directories.as_ref().unwrap();
                let ttl = &directories[text(&project).as_str()].ttl;
                assert_eq!(ttl.as_ref().unwrap().main.value, Some(Ttl::FiveMinutes));
                let ttl = &directories[text(cwd).as_str()].ttl;
                let expected = if inherits || explicit {
                    Ttl::FiveMinutes
                } else {
                    Ttl::OneHour
                };
                assert_eq!(ttl.as_ref().unwrap().main.value, Some(expected));
                let selected = report(selected, 200.0);
                let idle = selected
                    .checks
                    .iter()
                    .find_map(|c| match c {
                        CheckResult::Idle(c) => Some(c),
                        _ => None,
                    })
                    .expect("an idle-compaction check");
                let unknown = idle.current_settings.unknown.join(" ");
                assert_eq!(
                    unknown.contains("policy changes within a conversation"),
                    !inherits && !explicit,
                    "cwd={}, explicit={explicit}: {unknown}",
                    text(cwd)
                );
            }
        }
    }
    fn t3_data(target: Vec<Request>, ttl: Ttl, mode: crate::model::T3IdleMode) -> Scan {
        use crate::model::{T3Instance, T3Request};
        let mut scan = data(target, vec![]);
        let p = &mut scan.profiles[0];
        p.ttl.main.value = Some(ttl);
        p.idle = None;
        p.t3 = Some(T3Instance {
            state: "synthetic-t3".into(),
            instance: "claudeAgent".into(),
            enabled: true,
            idle_mode: mode,
            idle_owner: SettingOwner::key("t3/settings.json", "idleCompaction"),
            settings_unresolved: false,
            limitations: vec![],
            env: None,
            inherited_window: true,
            environment: vec![],
            retained_since: None,
        });
        for r in &mut scan.requests {
            r.client = Some("t3-code".into());
            if r.parts.iter().any(is_message) {
                r.parts[0].usage = usage(
                    r.parts[0].usage.write.unwrap(),
                    r.parts[0].usage.read.unwrap(),
                    0,
                    ttl,
                );
                r.t3 = Some(std::sync::Arc::new(T3Request {
                    run: r.id.to_string().into(),
                    status: "completed",
                    completed_at: Some(r.end_time),
                    usage_updated_at: Some(r.end_time),
                    cache_ttl_ms: Some(ttl_milliseconds(ttl)),
                    scheduled: Some(false),
                    used_tokens: r.parts[0].usage.input,
                    cache_expires_at: Some(r.end_time + ttl_milliseconds(ttl)),
                    idle_mode: None,
                    guards: Some(guards(&[r.end_time], &[(r.end_time, Ok(true))])),
                }));
            }
        }
        scan
    }

    /// Guards armed at each of `arms`, holding each value from its time.
    fn guards(
        arms: &[Millis],
        spans: &[(Millis, crate::model::T3Guard)],
    ) -> std::sync::Arc<crate::model::T3Guards> {
        let at = |t: Millis| spans.iter().rev().find(|(from, _)| *from <= t).unwrap().1;
        std::sync::Arc::new(crate::model::T3Guards {
            arms: arms.iter().map(|a| (*a, at(*a))).collect(),
            spans: spans.to_vec(),
            ..Default::default()
        })
    }

    fn t3_check(scan: &Scan, now: f64) -> crate::model::T3IdleCheck {
        t3_check_with(scan, now, &[])
    }

    fn t3_check_with(scan: &Scan, now: f64, ttls: &[&TtlCheck]) -> crate::model::T3IdleCheck {
        let catalog = prices();
        let mut scan = scan.clone();
        let summaries = compaction_charges(&mut scan, &catalog);
        let options = IdleOptions {
            scan: &scan,
            catalog: &catalog,
            summaries: &summaries,
            estimates: &IndexMap::default(),
            ttls,
            windows: &[],
            since: None,
            now: (now * MINUTE as f64) as Millis,
        };
        t3_idle_checks(&options).remove(0)
    }

    #[test]
    fn t3_an_unlinked_recorded_idle_run_leaves_its_session_unpriced() {
        use crate::model::T3IdleMode::*;
        let sessions = |ids: &[&str]| -> Vec<Request> {
            ids.iter()
                .flat_map(|id| {
                    // Below T3's 200,000-token floor, no gap of the last session can compact.
                    let tokens = if *id == "four" { 100_000 } else { 300_000 };
                    [
                        request(&format!("{id}-a"), 0.0, tokens),
                        request(&format!("{id}-b"), 10.0, tokens + 20_000),
                    ]
                    .map(|r| in_session(r, id))
                })
                .collect()
        };
        let two = t3_check(
            &t3_data(sessions(&["one", "two"]), Ttl::FiveMinutes, Off),
            10.0,
        );
        let mut scan = t3_data(sessions(&["one", "two", "four"]), Ttl::FiveMinutes, Off);
        // T3 recorded an idle run there that no boundary links, so it can't be undone.
        let run = scan
            .requests
            .iter_mut()
            .find(|r| &*r.id == "four-b")
            .unwrap();
        let mut t3 = (**run.t3.as_ref().unwrap()).clone();
        t3.idle_mode = Some(BeforeCacheExpires);
        run.t3 = Some(std::sync::Arc::new(t3));
        let check = t3_check(&scan, 10.0);
        // It counts as a session T3 acted on, unpriced, rather than an exact zero.
        assert_eq!(
            check.base.coverage,
            Some(Coverage {
                priced: 3,
                total: 4,
                ..Default::default()
            })
        );
        near(check.base.savings_usd, two.base.savings_usd.unwrap() * 1.5);
        assert_eq!(check.base.recommended, Some(BeforeCacheExpires));
    }

    #[test]
    fn t3_extrapolates_over_a_session_no_t3_turn_joins() {
        use crate::model::T3IdleMode::*;
        let target: Vec<Request> = ["one", "two", "three"]
            .iter()
            .flat_map(|id| {
                [
                    request(&format!("{id}-a"), 0.0, 300_000),
                    request(&format!("{id}-b"), 10.0, 320_000),
                ]
                .map(|r| in_session(r, id))
            })
            .collect();
        let mut scan = t3_data(target, Ttl::FiveMinutes, Off);
        let full = t3_check(&scan, 10.0);
        let all = full.base.savings_usd.unwrap();
        assert!(all > 0.0);
        assert_eq!(full.base.margin, None);
        // No T3 turn joins this gap, so neither generating mode can be priced there.
        let three = scan
            .requests
            .iter_mut()
            .find(|r| &*r.id == "three-a")
            .unwrap();
        three.t3 = None;
        let check = t3_check(&scan, 10.0);
        assert_eq!(check.base.action, Action::Change);
        assert_eq!(check.base.recommended, Some(BeforeCacheExpires));
        // The two priced sessions save the same, so the third is extrapolated exactly.
        near(check.base.savings_usd, all);
        assert_eq!(check.base.margin, Some(Margin::Usd(0.0)));
        // The calibration sample's session is in the window but no mode acts on it.
        assert_eq!(
            check.base.coverage,
            Some(Coverage {
                priced: 3,
                total: 4,
                ..Default::default()
            })
        );
        let s = &check.after_recommendations.scenarios;
        assert!(s[2].cost.total_usd.is_none(), "the total keeps its unknown");
        let estimate = s[2].estimate.unwrap();
        near(
            Some(estimate.usd),
            full.after_recommendations.scenarios[2]
                .cost
                .total_usd
                .unwrap()
                .to_f64(),
        );
        assert_eq!(s[0].savings.unwrap().usd, 0.0);
    }

    #[test]
    fn t3_five_minute_cache_prices_all_modes_and_full_cold_resume() {
        use crate::model::T3IdleMode::*;
        let scan = t3_data(
            vec![request("a", 0.0, 300_000), request("b", 10.0, 320_000)],
            Ttl::FiveMinutes,
            Off,
        );
        let check = t3_check(&scan, 10.0);
        let scenarios = &check.current_settings.scenarios;
        assert_eq!(
            scenarios.iter().map(|s| s.mode).collect::<Vec<_>>(),
            vec![Off, OnReturn, BeforeCacheExpires]
        );
        assert!(
            scenarios.iter().all(|s| s.cost.total_usd.is_some()),
            "{scenarios:?}"
        );
        assert_eq!(scenarios[0].summaries, 0);
        assert_eq!(scenarios[1].summaries, 1);
        assert_eq!(scenarios[2].summaries, 1);
        assert!(
            scenarios[2].cost.total_usd.unwrap().to_f64()
                < scenarios[1].cost.total_usd.unwrap().to_f64(),
            "warm proactive summary should beat cold on-return summary"
        );
        assert!(
            scenarios[2].cost.total_usd.unwrap().to_f64()
                < scenarios[0].cost.total_usd.unwrap().to_f64(),
            "full resumed-prefix savings should cover the summary"
        );
        assert_eq!(check.base.recommended, Some(BeforeCacheExpires));
        assert!(check.base.owner.to_string().contains("t3/settings.json"));
        let counts = &check.current_settings.periods;
        let gap = |k: &PeriodKind| {
            k.status == PeriodStatus::Eligible && k.return_timing == ReturnTiming::AfterExpiry
        };
        assert_eq!(periods(counts, gap), 1, "{counts:#?}");
        // The proactive $0.10 summary leaves the sample's 20k prefix, so `b` rewrites 40k
        // instead of 320k at $5/MTok, and a sample that resumed 10k larger costs 10k more.
        let mut larger = scan.clone();
        let sample = larger
            .requests
            .iter_mut()
            .find(|r| &*r.id == "sample-resume")
            .unwrap();
        sample.parts[0].usage = usage(25_000, 5000, 0, Ttl::FiveMinutes);
        let proactive = |check: &crate::model::T3IdleCheck| {
            check.current_settings.scenarios[2]
                .cost
                .total_usd
                .unwrap()
                .to_f64()
        };
        near(
            Some(proactive(&check)),
            0.1 + (40_000 - 320_000) as f64 * 5.0 / 1e6,
        );
        let larger = proactive(&t3_check(&larger, 10.0));
        near(Some(larger - proactive(&check)), 10_000.0 * 5.0 / 1e6);
    }

    #[test]
    fn t3_unresolved_window_baseline_cannot_choose_an_idle_mode() {
        use crate::model::T3IdleMode::*;
        let mut scan = t3_data(
            vec![request("a", 0.0, 300_000), request("b", 10.0, 320_000)],
            Ttl::FiveMinutes,
            Off,
        );
        scan.profiles[0].compaction.default.comparison_unknown =
            Some("T3 launch window fallback is unresolved".into());
        let check = t3_check(&scan, 10.0);
        assert_eq!(check.base.action, Action::Advisory);
        assert_eq!(check.base.recommended, None);
        assert_eq!(check.base.savings_usd, None);
        for comparison in [&check.current_settings, &check.after_recommendations] {
            assert!(
                comparison
                    .scenarios
                    .iter()
                    .all(|s| s.cost.total_usd.is_none())
            );
            assert!(comparison.scenarios.iter().all(|s| {
                s.cost
                    .unknown
                    .iter()
                    .any(|s| s.reason().contains("window fallback"))
            }));
        }
    }

    #[test]
    fn t3_final_summary_is_charged_and_short_observations_are_censored() {
        use crate::model::T3IdleMode::*;
        let scan = t3_data(
            vec![request("final", 0.0, 300_000)],
            Ttl::FiveMinutes,
            BeforeCacheExpires,
        );
        let check = t3_check(&scan, 10.0);
        let s = &check.current_settings.scenarios;
        assert_eq!(s[1].summaries, 0);
        assert_eq!(s[2].final_summaries, 1);
        assert!(s[2].cost.total_usd.unwrap().to_f64() > s[0].cost.total_usd.unwrap().to_f64());
        assert_eq!(check.base.recommended, Some(Off));
        let short = t3_check(&scan, 2.0);
        let periods = &short.current_settings.periods;
        assert_eq!(
            periods.with_status(PeriodStatus::Censored),
            1,
            "{periods:#?}"
        );
        assert!(
            short
                .current_settings
                .scenarios
                .iter()
                .all(|s| s.summaries == 0)
        );
        assert_eq!(short.base.recommended, Some(BeforeCacheExpires));
        // Turning it off writes no summary, so no summary's lost detail is mentioned.
        let mut report = report(scan, 10.0);
        report
            .checks
            .retain(|r| !matches!(r, CheckResult::T3Idle(_)));
        report.checks.push(CheckResult::T3Idle(check));
        let text = format_report(&report, ReportOptions::default());
        let line = crate::test_support::report_line(&text, "T3 idle compaction");
        assert_eq!(line.mark, "change", "{text}");
        assert!(!line.evidence.contains("A summary drops detail"), "{text}");
    }

    #[test]
    fn t3_off_undoes_recorded_idle_replacement_and_does_not_double_charge_summary() {
        use crate::model::T3IdleMode::*;
        let baseline = t3_data(
            vec![request("a", 0.0, 300_000), request("b", 10.0, 300_000)],
            Ttl::FiveMinutes,
            Off,
        );
        let mut observed = t3_data(
            vec![
                request("a", 0.0, 300_000),
                summary("idle", 3.0, "target"),
                request("b", 10.0, 20_000),
            ],
            Ttl::FiveMinutes,
            BeforeCacheExpires,
        );
        let mut identity = observed
            .requests
            .iter()
            .find(|r| &*r.id == "a")
            .unwrap()
            .t3
            .clone()
            .unwrap();
        let shared = std::sync::Arc::make_mut(&mut identity);
        shared.run = "idle-run".into();
        shared.idle_mode = Some(BeforeCacheExpires);
        observed
            .requests
            .iter_mut()
            .find(|r| &*r.id == "idle")
            .unwrap()
            .t3 = Some(identity.clone());
        let mut boundary = session_event("idle-boundary", EventKind::Compaction, "target", 4.0);
        boundary.request = Some("idle".into());
        boundary.t3 = Some(identity);
        boundary.idle_attribution = IdleAttribution::T3;
        observed.events.push(boundary);
        observed.events.sort_by_key(|e| e.time);
        let scan = observed;
        let observed = t3_check(&scan, 10.0).current_settings.scenarios;
        let baseline = t3_check(&baseline, 10.0).current_settings.scenarios;
        // Off grows the later request back from 20k to 300k uncached tokens, and charges
        // neither the recorded nor a new summary.
        near(observed[0].cost.total_usd.map(Usd::to_f64), 1.5 - 0.1);
        assert_eq!(observed[0].summaries, 0);
        near(baseline[0].cost.total_usd.map(Usd::to_f64), 0.0);
        // The proactive summary replaces the recorded one, so both histories compare alike.
        // onReturn is left out: the recorded summary also calibrates its cache reads.
        let relative = |s: &[crate::model::T3IdleScenario]| {
            s[2].cost.total_usd.unwrap().to_f64() - s[0].cost.total_usd.unwrap().to_f64()
        };
        near(Some(relative(&observed)), relative(&baseline));

        // Under a recommended 1h cache the timer would start at minute 58, after the user
        // returned, so the recorded summary is not replayed at its 5m time.
        let one_hour = make_ttl_check("profile", Bucket::Main, Action::Change, Ttl::OneHour);
        let check = t3_check_with(&scan, 10.0, &[&one_hour]);
        let (current, after) = (
            &check.current_settings.periods,
            &check.after_recommendations.periods,
        );
        assert_eq!(
            current.with_status(PeriodStatus::Eligible),
            1,
            "{current:#?}"
        );
        assert_eq!(after.with_status(PeriodStatus::Eligible), 0, "{after:#?}");
        assert_eq!(
            after.with_status(PeriodStatus::Censored),
            current.with_status(PeriodStatus::Censored) + 1
        );
        assert_eq!(check.after_recommendations.scenarios[2].summaries, 0);

        // A gap that opens before T3's retained events keeps its recorded summary in every
        // mode, so none changes the later request.
        let mut scan = scan;
        scan.profiles[0].t3.as_mut().unwrap().retained_since = Some(MINUTE);
        let check = t3_check(&scan, 10.0);
        let periods = &check.current_settings.periods;
        assert_eq!(
            periods.with_status(PeriodStatus::Eligible),
            0,
            "{periods:#?}"
        );
        for s in &check.current_settings.scenarios {
            near(s.cost.total_usd.map(Usd::to_f64), 0.0);
            assert_eq!(s.summaries, 0);
        }
    }

    #[test]
    fn ttls_after_applies_only_change_for_the_profile() {
        let check =
            |action, bucket, ttl, profile: &str| make_ttl_check(profile, bucket, action, ttl);
        let current = PerBucket {
            main: Some(Ttl::FiveMinutes),
            subagent: None,
        };
        let run = |checks: &[TtlCheck]| {
            let checks: Vec<&TtlCheck> = checks.iter().collect();
            ttls_after(current.clone(), &profile(), &checks)
        };
        let profile_id = profile().id;
        assert_eq!(
            run(&[
                check(Action::Change, Bucket::Main, Ttl::OneHour, &profile_id),
                check(Action::Change, Bucket::Subagent, Ttl::OneHour, &profile_id),
            ]),
            PerBucket {
                main: Some(Ttl::OneHour),
                subagent: Some(Ttl::OneHour),
            }
        );
        // An unsupported client gets an Advisory recommendation that doctor offers no change for.
        for action in [Action::Advisory, Action::Keep] {
            assert_eq!(
                run(&[check(action, Bucket::Main, Ttl::OneHour, &profile_id)]),
                current
            );
        }
        assert_eq!(
            run(&[check(Action::Change, Bucket::Main, Ttl::OneHour, "other")]),
            current
        );
    }

    #[test]
    fn t3_missing_projection_or_calibration_stays_unknown_and_disabled_advisory() {
        use crate::model::T3IdleMode::*;
        let mut scan = t3_data(vec![request("a", 0.0, 300_000)], Ttl::FiveMinutes, Off);
        scan.requests.iter_mut().find(|r| &*r.id == "a").unwrap().t3 = None;
        let check = t3_check(&scan, 10.0);
        assert!(check.current_settings.scenarios[2].cost.total_usd.is_none());
        assert_eq!(check.base.action, Action::Advisory);
        let mut scan = t3_data(vec![request("a", 0.0, 300_000)], Ttl::OneHour, Off);
        scan.events.clear();
        scan.requests.retain(|r| &*r.session != "sample");
        let check = t3_check(&scan, 70.0);
        assert!(check.current_settings.scenarios[2].cost.total_usd.is_none());
        scan.profiles[0].t3.as_mut().unwrap().enabled = false;
        assert_eq!(t3_check(&scan, 70.0).base.action, Action::Advisory);
        assert!(
            idle_checks(&IdleOptions {
                scan: &scan,
                catalog: &prices(),
                summaries: &[],
                estimates: &IndexMap::default(),
                ttls: &[],
                windows: &[],
                since: None,
                now: 70 * MINUTE
            })
            .is_empty()
        );
    }

    fn t3_meta<'s>(scan: &'s mut Scan, id: &str) -> &'s mut crate::model::T3Request {
        scan.requests
            .iter_mut()
            .find(|r| *r.id == *id)
            .unwrap()
            .t3
            .as_mut()
            .map(std::sync::Arc::make_mut)
            .unwrap()
    }

    #[test]
    fn t3_unscheduled_sdk_return_survives_a_pruned_timer_guard_and_the_report_says_why() {
        use crate::model::T3IdleMode::*;
        let mut scan = t3_data(
            vec![request("a", 0.0, 300_000), request("b", 10.0, 320_000)],
            Ttl::FiveMinutes,
            OnReturn,
        );
        // T3 pruned the event holding one of `a`'s guards.
        let pruned = "T3 pruned the event holding a lifecycle guard's state during this gap";
        t3_meta(&mut scan, "a").guards = Some(guards(&[0], &[(0, Err(pruned))]));
        let check = t3_check(&scan, 10.0);
        let s = &check.current_settings.scenarios;
        near(s[0].cost.total_usd.map(Usd::to_f64), 0.0);
        assert!(s[1].cost.total_usd.is_some(), "{:?}", s[1].cost);
        assert_eq!(s[1].summaries, 1);
        assert_eq!(s[2].cost.total_usd, None);
        assert!(s[2].cost.unknown.iter().all(|u| u == pruned));
        assert_eq!(check.base.action, Action::Advisory);
        let mut report = report(scan, 10.0);
        report
            .checks
            .retain(|r| !matches!(r, CheckResult::T3Idle(_)));
        report.checks.push(CheckResult::T3Idle(check));
        let text = format_report(
            &report,
            ReportOptions {
                details: true,
                ..Default::default()
            },
        );
        let line = crate::test_support::report_line(&text, "T3 idle compaction").evidence;
        assert!(
            line.contains("changed cost per month: off $0, onReturn ")
                && line.contains(&format!("beforeCacheExpires is unpriced: {pruned}")),
            "{text}"
        );
    }

    #[test]
    fn t3_gaps_use_timer_bounds_without_inventing_a_proactive_summary() {
        use crate::model::T3IdleMode::*;
        let mut scan = t3_data(
            vec![
                request("p", 0.0, 300_000),
                request("a", 1.0, 300_000),
                request("b", 2.5, 320_000),
            ],
            Ttl::FiveMinutes,
            Off,
        );
        // The ordinary timer cannot fire yet. Without a join we cannot
        // exclude a scheduled send immediately on completion in either mode.
        scan.requests.iter_mut().find(|r| &*r.id == "a").unwrap().t3 = None;
        let check = t3_check(&scan, 2.5);
        let counts = &check.current_settings.periods;
        assert_eq!(counts.with_status(PeriodStatus::Unknown), 1, "{counts:#?}");
        for mode in &check.current_settings.scenarios[1..] {
            assert_eq!((mode.cost.total_usd, mode.summaries), (None, 0));
        }
        // With no earlier request, `a` may have started long before its first record.
        scan.requests.retain(|r| &*r.id != "p");
        let counts = &t3_check(&scan, 2.5).current_settings.periods;
        assert_eq!(counts.with_status(PeriodStatus::Unknown), 1, "{counts:#?}");

        // T3 dates expiry from the request start; a run completing inside the lead starts
        // the summary at completion instead of skipping it.
        let mut scan = t3_data(
            vec![request("a", 0.0, 300_000), request("b", 10.0, 320_000)],
            Ttl::FiveMinutes,
            Off,
        );
        scan.requests
            .iter_mut()
            .find(|r| &*r.id == "a")
            .unwrap()
            .end_time = 4 * MINUTE;
        let a = t3_meta(&mut scan, "a");
        a.completed_at = Some(4 * MINUTE);
        a.cache_expires_at = Some(5 * MINUTE);
        a.guards = Some(guards(&[4 * MINUTE], &[(4 * MINUTE, Ok(true))]));
        let check = t3_check(&scan, 10.0);
        let counts = &check.current_settings.periods;
        assert_eq!(counts.with_status(PeriodStatus::Eligible), 1, "{counts:#?}");
        assert_eq!(check.current_settings.scenarios[2].summaries, 1);

        // A fully cached last request reports no TTL, so T3 arms no timer, while the
        // SDK still offers its summary when the cold session resumes.
        t3_meta(&mut scan, "a").cache_expires_at = None;
        let check = t3_check(&scan, 10.0);
        let counts = &check.current_settings.periods;
        let unarmed = |k: &PeriodKind| {
            k.status == PeriodStatus::Ineligible && k.reason.contains("arms no timer")
        };
        assert_eq!(periods(counts, unarmed), 1, "{counts:#?}");
        let s = &check.current_settings.scenarios;
        assert_eq!((s[1].summaries, s[2].summaries), (1, 0));
        assert!(s.iter().all(|s| s.cost.total_usd.is_some()));
    }

    #[test]
    fn t3_small_and_mid_run_requests_need_no_join_to_rule_out_compaction() {
        use crate::model::T3IdleMode::Off;
        for size in [20_000, 300_000] {
            let mut scan = t3_data(
                vec![
                    request("a", 0.0, size),
                    request("missing", 1.0, size),
                    request("b", 2.0, size),
                ],
                Ttl::FiveMinutes,
                Off,
            );
            scan.requests
                .iter_mut()
                .find(|r| &*r.id == "missing")
                .unwrap()
                .t3 = None;
            if size == 300_000 {
                t3_meta(&mut scan, "b").run = "a".into();
            }
            let check = t3_check(&scan, 2.0);
            let comparison = &check.current_settings;
            assert_eq!(comparison.periods.with_status(PeriodStatus::Unknown), 0);
            if size == 20_000 {
                assert!(comparison.periods.with_status(PeriodStatus::Ineligible) >= 2);
            }
            for mode in &comparison.scenarios {
                assert_eq!((mode.cost.total_usd, mode.summaries), (Some(Usd::ZERO), 0));
            }
        }
    }

    #[test]
    fn t3_missing_message_cannot_establish_an_unscheduled_run() {
        let mut scan = t3_data(
            vec![request("a", 0.0, 300_000)],
            Ttl::FiveMinutes,
            crate::model::T3IdleMode::Off,
        );
        let meta = t3_meta(&mut scan, "a");
        meta.scheduled = None;
        meta.guards = Some(guards(&[0], &[(0, Ok(false))]));
        let check = t3_check(&scan, 1.0);
        assert_eq!(
            check
                .current_settings
                .periods
                .with_status(PeriodStatus::Unknown),
            1
        );
        for mode in &check.current_settings.scenarios[1..] {
            assert_eq!(mode.cost.total_usd, None);
            assert!(
                mode.cost
                    .unknown
                    .iter()
                    .any(|r| r.reason().contains("message"))
            );
        }
    }

    #[test]
    fn t3_the_checkpoint_rearm_rechecks_scheduled_and_lead_sends() {
        use crate::model::{T3IdleMode::Off, T3Schedule};
        let mut scan = t3_data(vec![request("a", 0.0, 300_000)], Ttl::FiveMinutes, Off);
        let meta = t3_meta(&mut scan, "a");
        meta.scheduled = Some(true);
        let send = Ok(T3Schedule {
            possible_before: 10 * MINUTE,
            certain_before: Some(10 * MINUTE),
        });
        for checkpoint in [12_000, 4 * MINUTE] {
            meta.guards = Some(guards(&[10_000, checkpoint], &[(10_000, Ok(true))]));
            let g = std::sync::Arc::make_mut(meta.guards.as_mut().unwrap());
            g.scheduled = vec![(10_000, send), (checkpoint, send)];
            g.checkpoint_at = Some(checkpoint);
            for proactive in [false, true] {
                assert_eq!(
                    service_fire(meta, 5 * MINUTE, 6 * MINUTE, proactive),
                    Ok(Some(checkpoint))
                );
                assert!(service_fire(meta, 5 * MINUTE, 11_000, proactive).is_err());
            }
        }
    }

    #[test]
    fn t3_scheduled_compaction_is_warm_once_even_without_a_return() {
        use crate::model::{T3IdleMode::*, T3Schedule};
        for returns in [false, true] {
            let mut requests = vec![request("a", 0.0, 300_000)];
            if returns {
                requests.push(request("b", 10.0, 320_000));
            }
            let mut scan = t3_data(requests, Ttl::FiveMinutes, Off);
            let meta = t3_meta(&mut scan, "a");
            meta.scheduled = Some(true);
            let g = std::sync::Arc::make_mut(meta.guards.as_mut().unwrap());
            let schedule = T3Schedule {
                possible_before: 15 * MINUTE,
                certain_before: Some(15 * MINUTE),
            };
            g.scheduled = vec![(1, Ok(schedule)), (2, Ok(schedule))];
            let hour = make_ttl_check("profile", Bucket::Main, Action::Change, Ttl::OneHour);
            let check = t3_check_with(&scan, if returns { 10.0 } else { 1.0 }, &[&hour]);
            let s = &check.current_settings.scenarios;
            assert_eq!(s[0].summaries, 0);
            for mode in &s[1..] {
                assert_eq!(mode.summaries, 1);
                assert_eq!(mode.final_summaries, u64::from(!returns));
                assert!(mode.cost.total_usd.is_some());
            }
            assert_eq!(s[1].cost.total_usd, s[2].cost.total_usd);
            assert!(
                check
                    .after_recommendations
                    .scenarios
                    .iter()
                    .all(|s| s.summaries == 0)
            );
            assert!(
                check
                    .base
                    .assumptions
                    .iter()
                    .any(|a| a.contains("background wake"))
            );
            assert!(
                check
                    .base
                    .assumptions
                    .iter()
                    .any(|a| a.contains("pinned predicate"))
            );
        }
    }

    #[test]
    fn t3_scheduled_reuse_ties_and_observed_waits() {
        use crate::model::{T3IdleMode::*, T3Schedule};
        let mut scan = t3_data(vec![request("a", 0.0, 300_000)], Ttl::FiveMinutes, Off);
        let meta = t3_meta(&mut scan, "a");
        meta.scheduled = Some(true);
        let g = std::sync::Arc::make_mut(meta.guards.as_mut().unwrap());
        g.scheduled = vec![(
            1,
            Ok(T3Schedule {
                possible_before: 5 * MINUTE,
                certain_before: Some(5 * MINUTE),
            }),
        )];
        let check = t3_check(&scan, 10.0);
        let s = &check.current_settings.scenarios;
        assert_eq!((s[1].summaries, s[2].summaries), (0, 1));
        let g = std::sync::Arc::make_mut(t3_meta(&mut scan, "a").guards.as_mut().unwrap());
        g.scheduled[0].1 = Ok(T3Schedule {
            possible_before: 6 * MINUTE,
            certain_before: Some(5 * MINUTE),
        });
        let check = t3_check(&scan, 1.0);
        assert_eq!(
            check
                .current_settings
                .periods
                .with_status(PeriodStatus::Unknown),
            1
        );
        for mode in &check.current_settings.scenarios[1..] {
            assert!(mode.cost.unknown.iter().any(|r| r == crate::t3::DRIFTED));
        }
        let g = std::sync::Arc::make_mut(t3_meta(&mut scan, "a").guards.as_mut().unwrap());
        g.scheduled[0].1 = Ok(T3Schedule {
            possible_before: 6 * MINUTE,
            certain_before: Some(6 * MINUTE),
        });
        g.checkpoint_at = Some(2);
        let check = t3_check(&scan, 1.0);
        for mode in &check.current_settings.scenarios[1..] {
            assert!(
                mode.cost
                    .unknown
                    .iter()
                    .any(|r| r.reason().contains("checkpoint"))
            );
        }
    }

    #[test]
    fn t3_return_checks_dispatch_time_and_retry_checks_warmth_and_queue() {
        use crate::model::{T3IdleMode::*, T3Interruption, T3Return};
        let mut scan = t3_data(
            vec![request("a", 0.0, 300_000), request("b", 10.0, 320_000)],
            Ttl::FiveMinutes,
            Off,
        );
        for (at, busy, checked, expected) in [
            (4, false, true, Some(0)),
            (5, false, true, Some(1)),
            (6, true, true, Some(0)),
            (6, true, false, None),
        ] {
            let g = std::sync::Arc::make_mut(t3_meta(&mut scan, "a").guards.as_mut().unwrap());
            g.returning = Some(T3Return {
                run: "b".into(),
                at: at * MINUTE,
                busy: Ok(busy),
                latest_usage: Ok(true),
                checks_staleness: checked,
            });
            let s = &t3_check(&scan, 10.0).current_settings.scenarios[1];
            assert_eq!(s.cost.total_usd.map(|_| s.summaries), expected);
        }
        let g = std::sync::Arc::make_mut(t3_meta(&mut scan, "a").guards.as_mut().unwrap());
        for (at, queued, checked, unresolved) in [
            (4, false, true, true),
            (5, false, true, false),
            (6, true, true, true),
            (6, false, false, true),
        ] {
            g.interrupted = Some(T3Interruption {
                at: at * MINUTE,
                mode: BeforeCacheExpires,
                queued: Ok(queued),
                checks_retry: checked,
                retried: false,
            });
            assert_eq!(
                retry(g, BeforeCacheExpires, Some(5 * MINUTE)).is_err(),
                unresolved
            );
        }
    }

    #[test]
    fn t3_timer_fires_at_the_lead_or_at_the_first_arm_its_guards_allow() {
        let (start, until) = (3 * MINUTE, 5 * MINUTE);
        let fire = |arms: &[Millis], spans: &[(Millis, crate::model::T3Guard)]| {
            t3_fire(&guards(arms, spans), start, until)
        };
        // An arm before the lead sleeps until it starts and checks again then.
        assert_eq!(fire(&[0], &[(0, Ok(true))]), Ok(Some(start)));
        assert_eq!(fire(&[0], &[(0, Ok(true)), (MINUTE, Ok(false))]), Ok(None));
        // A timer held when armed never sleeps, even if the guards clear by the lead.
        assert_eq!(fire(&[0], &[(0, Ok(false)), (MINUTE, Ok(true))]), Ok(None));
        // The latest arm before the lead replaces earlier ones.
        let spans = [(0, Ok(true)), (MINUTE, Ok(false)), (2 * MINUTE, Ok(true))];
        assert_eq!(fire(&[0, MINUTE], &spans), Ok(None));
        // An arm within the lead fires at once if the guards allow, and none at or after
        // the expiry or the user's return does.
        let spans = [
            (0, Ok(true)),
            (2 * MINUTE, Ok(false)),
            (4 * MINUTE, Ok(true)),
        ];
        assert_eq!(fire(&[0, 4 * MINUTE], &spans), Ok(Some(4 * MINUTE)));
        assert_eq!(fire(&[0, until], &spans), Ok(None));
        // Unknown guards leave the timer unknown.
        let pruned = "pruned";
        assert_eq!(
            fire(&[0], &[(0, Ok(true)), (2 * MINUTE, Err(pruned))]),
            Err(pruned)
        );
        assert_eq!(
            fire(&[4 * MINUTE], &[(4 * MINUTE, Err(pruned))]),
            Err(pruned)
        );
        assert_eq!(fire(&[], &[(4 * MINUTE, Ok(true))]), Ok(None));
    }

    #[test]
    fn t3_window_starts_where_its_event_log_is_complete() {
        use crate::model::T3IdleMode::*;
        let mut scan = t3_data(
            vec![
                request("a", 0.0, 300_000),
                request("b", 10.0, 320_000),
                request("c", 20.0, 340_000),
            ],
            Ttl::FiveMinutes,
            Off,
        );
        // `a`, `b` and `c` are eligible; the calibration sample is below T3's floor.
        let eligible = |check: &crate::model::T3IdleCheck| {
            check
                .current_settings
                .periods
                .with_status(PeriodStatus::Eligible)
        };
        let check = t3_check(&scan, 30.0);
        assert_eq!(eligible(&check), 3);
        assert!(!check.base.window_basis.contains("pruned"));
        // T3 kept its events from minute 5 on, so `a`'s gap opened before they are complete.
        scan.profiles[0].t3.as_mut().unwrap().retained_since = Some(5 * MINUTE);
        let check = t3_check(&scan, 30.0);
        assert_eq!(eligible(&check), 2);
        assert_eq!(check.base.since, Some(5 * MINUTE));
        assert!(check.base.window_basis.contains("pruned event log"));
    }

    #[test]
    fn t3_modes_compare_changed_charges_so_unrelated_unpriced_requests_cancel() {
        use crate::model::T3IdleMode::*;
        let mut scan = t3_data(
            vec![request("a", 0.0, 300_000), request("b", 10.0, 320_000)],
            Ttl::FiveMinutes,
            OnReturn,
        );
        let priced = t3_check(&scan, 10.0).current_settings.scenarios;
        let mut unpriced = in_session(request("side", 1.0, 1000), "side");
        unpriced.agent = Agent::Subagent;
        unpriced.parts[0].model = Some("unpriced-model".into());
        scan.requests.push(unpriced);
        let check = t3_check(&scan, 10.0);
        for (with, without) in check.current_settings.scenarios.iter().zip(&priced) {
            near(
                with.cost.total_usd.map(Usd::to_f64),
                without.cost.total_usd.unwrap().to_f64(),
            );
        }
        assert_eq!(check.base.recommended, Some(BeforeCacheExpires));
    }
}
