//! Compaction-window checks: calibrate summaries from linked billed usage, simulate earlier
//! compactions under candidate windows, and compare them after the recommended TTLs.

use crate::collections::{HashMap, HashSet, IndexMap, IndexSet};
use std::collections::BTreeSet;

use crate::cache::{CODEX_CACHE_MILLISECONDS, CacheBoundaries, ttl_milliseconds};
use crate::controls::{
    CLAUDE_WINDOW_MAXIMUM, CLAUDE_WINDOW_MINIMUM, PERCENT_KEY, locate, owner_setting, strip_dated,
    window_control,
};
use crate::discovery::locale_compare;
use crate::model::{
    Action, AddedCompaction, Agent, BillingPart, CacheReplayEvidence, Change, CheckBase,
    CompactionBasis, CompactionCharge, CompactionCheck, CompactionControls, Cost, Coverage,
    EventKind, Evidence, Harness, Id, Margin, Millis, Origin, PartKind, PerBucket, PercentOverride,
    Profile, Reowned, Request, RequestEvidence, Scalar, Scan, Setting, Source, StructuralEvent,
    Text, Ttl, TtlCheck, Usage, UsageEstimate, Usd, WindowBasisKind, WindowControl, WindowScenario,
    WindowSensitivity,
};
use crate::prices::{
    Catalog, PRICE_SOURCES, Pairs, STANDARD_ASSUMED, Signs, Sum, TIER_SENSITIVITY, TIER_SIGNS,
    TierSavings, add_costs, assumed_tier, price_components, price_part, server_cost,
    standard_assumed, tier_scale, tier_sensitive, unknown_cost, write_billing, zero_cost,
};
use crate::scenarios::{PartReplay, ReplayOptions, ReplayTtls, ReplayedPart, replay_parts};
use crate::version::Needs;

const SOURCES: [&str; 8] = [
    "https://code.claude.com/docs/en/model-config#context-window-and-auto-compaction (2026-11-07)",
    "https://code.claude.com/docs/en/env-vars (2026-11-18)",
    "https://code.claude.com/docs/en/model-config#default-auto-compact-thresholds (2026-11-11)",
    "https://platform.claude.com/docs/en/build-with-claude/context-windows (2026-11-11)",
    "https://platform.claude.com/docs/en/build-with-claude/compaction (2026-11-11)",
    "https://code.claude.com/docs/en/settings-reference#modelsettings (2026-11-07)",
    "https://developers.openai.com/codex/config-reference (2026-11-07)",
    "https://developers.openai.com/api/docs/guides/compaction (2026-11-07)",
];

/// What an Antigravity compaction line rests on: agy's own account of its threshold, and
/// Google's of the implicit cache, which documents no lifetime.
const AGY_SOURCES: [&str; 2] = [
    "agy changelog 1.5.15: AGY_CLI_AUTO_COMPACT_OVERRIDE (checked 2026-11-29)",
    "https://ai.google.dev/gemini-api/docs/caching (2026-11-29)",
];

/// What a version gate's reason calls the window setting.
const WINDOW_CONTROL: &str = "this window control";

/// The uncertainty a window line held back by `held` names.
fn unsupported(held: &crate::version::Upgrade) -> String {
    format!(
        "current client support for {WINDOW_CONTROL} is not established (requires {})",
        held.needs
    )
}

/// What the version a window `control` needs says of `installs`: Claude Code's first version
/// that reads it, and agy's that reads the override for every model, which the next run
/// reads, so the newest logged run decides; every Codex that records a window reads its own.
fn window_gate(
    profile: &Profile,
    control: &WindowControl,
    installs: &[crate::version::Install<'_>],
) -> crate::version::Gate {
    match profile.harness {
        Harness::Claude => {
            Needs::claude(1, control.minimum_claude_patch.unwrap_or(288)).gate(installs)
        }
        Harness::Antigravity => {
            let agy = profile.compaction.antigravity.as_ref();
            crate::antigravity::OVERRIDE_SINCE.gate(&[crate::version::Install {
                profile,
                interactive: true,
                own: true,
                version: agy.and_then(|a| a.newest.as_deref()),
            }])
        }
        _ => crate::version::Gate::default(),
    }
}

/// A request as recorded, or a boxed copy with modeled usage.
///
/// Simulations hold one per request of a profile's whole history and change few, so a
/// recorded request costs a reference rather than a request's size.
#[derive(Clone, Debug, PartialEq)]
pub enum Modeled<'r> {
    Recorded(&'r Request),
    Changed(Box<Request>),
}

impl Modeled<'_> {
    /// The request, copied first if it is still the recorded one.
    pub fn to_mut(&mut self) -> &mut Request {
        if let Modeled::Recorded(r) = self {
            *self = Modeled::Changed(Box::new((*r).clone()));
        }
        match self {
            Modeled::Changed(r) => r,
            Modeled::Recorded(_) => unreachable!("copied above"),
        }
    }
}

impl std::ops::Deref for Modeled<'_> {
    type Target = Request;
    fn deref(&self) -> &Request {
        match self {
            Modeled::Recorded(r) => r,
            Modeled::Changed(r) => r,
        }
    }
}

impl AsRef<Request> for Modeled<'_> {
    fn as_ref(&self) -> &Request {
        self
    }
}

/// Linked summary output and the full first post-compaction cache prefix.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionSample<'a> {
    /// The last event recorded with the boundary's identity, since a later record of the same
    /// event carries its final state.
    pub event: &'a StructuralEvent,
    /// The first request resumed after it, and its only message part.
    pub request: &'a Request,
    pub p: &'a BillingPart,
    /// Billed summary output tokens.
    pub output: i64,
    /// The resumed request's full cache prefix.
    pub prefix: i64,
    /// The linked request and its only compaction part.
    pub summary_request: &'a Request,
    pub summary: &'a BillingPart,
}

/// The conversation cohort a sample can calibrate; every field must match exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SampleCohort<'a> {
    model: &'a str,
    provider: &'a str,
    agent: Agent,
    tier: Option<&'a str>,
    speed: Option<&'a str>,
    geo: Option<&'a str>,
}

impl<'a> SampleCohort<'a> {
    /// None when the part cannot match any sample: an unrecorded model, provider or agent.
    fn of(r: &'a Request, p: &'a BillingPart) -> Option<Self> {
        if r.agent == Agent::Unknown {
            return None;
        }
        Some(Self {
            model: p.model.as_deref()?,
            provider: r.provider.as_deref()?,
            agent: r.agent,
            tier: p.tier.as_deref(),
            speed: p.speed.as_deref(),
            geo: p.geo.as_deref(),
        })
    }
}

/// A cohort narrowed to one client and client version, which idle replays calibrate from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SampleKey<'a> {
    cohort: SampleCohort<'a>,
    version: &'a str,
    client: &'a str,
}

impl<'a> SampleKey<'a> {
    /// None when the cohort matches no sample or the version or client is unrecorded.
    fn of(r: &'a Request, p: &'a BillingPart) -> Option<Self> {
        Some(Self {
            cohort: SampleCohort::of(r, p)?,
            version: r.version.as_deref()?,
            client: r.client.as_deref()?,
        })
    }
}

/// Summary geometry from one cohort's samples.
#[derive(Clone, Debug)]
pub(crate) struct Geometry {
    /// Billed summary output.
    pub(crate) output: i64,
    /// The full resumed prefix.
    pub(crate) prefix: i64,
    /// The resumed request's cache read.
    pub(crate) read: i64,
    /// Summary input beyond the compacted context, such as its instructions.
    pub(crate) overhead: i64,
}

/// One cohort's samples and the geometry every replay derives from them, computed once.
#[derive(Clone, Debug)]
pub(crate) struct Calibration<'a> {
    /// The cohort's samples in order; never empty. The first is the template a replayed
    /// summary is priced from.
    pub(crate) samples: Vec<CompactionSample<'a>>,
    /// Whether every sample agrees on the summary model, provider, tier, speed and geography.
    pub(crate) uniform: bool,
    pub(crate) median: Geometry,
    pub(crate) larger: Geometry,
}

impl<'a> Calibration<'a> {
    fn new(samples: Vec<CompactionSample<'a>>) -> Self {
        let summaries: HashSet<_> = samples
            .iter()
            .map(|s| {
                (
                    s.summary_request.provider.as_deref(),
                    s.summary.model.as_deref(),
                    s.summary.tier.as_deref(),
                    assumed_tier(s.summary_request, s.summary),
                    s.summary.speed.as_deref(),
                    s.summary.geo.as_deref(),
                )
            })
            .collect();
        let column =
            |f: fn(&CompactionSample) -> i64| -> Vec<i64> { samples.iter().map(f).collect() };
        let outputs = column(|s| s.output);
        let prefixes = column(|s| s.prefix);
        let reads = column(|s| s.p.usage.read.unwrap_or(0));
        let overheads = column(|s| {
            let input = s.summary.usage.input;
            let before = s.event.pre_tokens.or(input).unwrap_or(0);
            (input.unwrap_or(0) - before).max(0)
        });
        let max = |values: &[i64]| {
            values
                .iter()
                .copied()
                .max()
                .expect("a calibration has samples")
        };
        let larger = Geometry {
            output: max(&outputs),
            prefix: max(&prefixes),
            read: max(&reads),
            overhead: max(&overheads),
        };
        let median = Geometry {
            output: median(outputs),
            prefix: median(prefixes),
            read: median(reads),
            overhead: median(overheads),
        };
        Self {
            uniform: summaries.len() == 1,
            median,
            larger,
            samples,
        }
    }
}

/// Calibration samples in order, calibrated once per window and idle replay cohort.
#[derive(Clone, Debug, Default)]
pub struct CompactionSamples<'a> {
    pub samples: Vec<CompactionSample<'a>>,
    /// Each cohort's and idle key's position in `calibrations`.
    cohorts: HashMap<SampleCohort<'a>, usize>,
    keys: HashMap<SampleKey<'a>, usize>,
    calibrations: Vec<Calibration<'a>>,
}

impl<'a> CompactionSamples<'a> {
    /// Calibrate every cohort and idle key the samples cover.
    pub fn new(samples: Vec<CompactionSample<'a>>) -> Self {
        let mut calibrations = vec![];
        let cohorts = group(&samples, &mut calibrations, |s| {
            SampleCohort::of(s.request, s.p)
        });
        let keys = group(&samples, &mut calibrations, |s| {
            SampleKey::of(s.request, s.p)
        });
        Self {
            samples,
            cohorts,
            keys,
            calibrations,
        }
    }

    /// The calibration a window replay of this conversation part uses.
    fn cohort(&self, r: &Request, p: &BillingPart) -> Option<&Calibration<'a>> {
        // Keys are covariant, so a key borrowing only the request can find the position,
        // which is copied out before borrowing a calibration.
        let cohorts: &HashMap<SampleCohort<'_>, usize> = &self.cohorts;
        let index = *cohorts.get(&SampleCohort::of(r, p)?)?;
        Some(&self.calibrations[index])
    }

    /// The calibration an idle replay of this conversation part uses, which also matches
    /// its client and version.
    pub(crate) fn idle(&self, r: &Request, p: &BillingPart) -> Option<&Calibration<'a>> {
        let keys: &HashMap<SampleKey<'_>, usize> = &self.keys;
        let index = *keys.get(&SampleKey::of(r, p)?)?;
        Some(&self.calibrations[index])
    }
}

/// Group samples by `key`, keeping their order within each group, and calibrate each group
/// into `calibrations`; a sample without a key calibrates nothing.
fn group<'a, K: Eq + std::hash::Hash>(
    samples: &[CompactionSample<'a>],
    calibrations: &mut Vec<Calibration<'a>>,
    key: impl Fn(&CompactionSample<'a>) -> Option<K>,
) -> HashMap<K, usize> {
    let mut index: HashMap<K, usize> = HashMap::default();
    let mut groups: Vec<Vec<CompactionSample<'a>>> = vec![];
    for s in samples {
        if let Some(k) = key(s) {
            let position = *index.entry(k).or_insert_with(|| {
                groups.push(vec![]);
                groups.len() - 1
            });
            groups[position].push(s.clone());
        }
    }
    let start = calibrations.len();
    calibrations.extend(groups.into_iter().map(Calibration::new));
    for position in index.values_mut() {
        *position += start;
    }
    index
}

/// Places of one kind of event, of every harness, in each origin session, sorted.
#[derive(Clone, Debug, Default)]
struct SessionBoundaries {
    places: HashMap<String, Vec<Place>>,
}

/// Where a boundary falls: its time, and for an Antigravity compaction, whose transcripts
/// record whole seconds, its checkpoint's request ID, which orders it by step among the
/// requests of its second. Without one, every request at its time has reached it, as a
/// time-only check counts a boundary at a request's own time as already crossed.
type Place = (Millis, Option<Text>);

/// Whether a boundary at `place` falls at or before the request at `time` with ID `id`.
fn reached(place: &Place, time: Millis, id: &str) -> bool {
    let (at, step) = place;
    *at < time || (*at == time && step.as_deref().is_none_or(|step| step <= id))
}

impl SessionBoundaries {
    /// Compaction boundaries.
    fn new<'e>(events: impl IntoIterator<Item = &'e StructuralEvent>) -> Self {
        Self::of(events, EventKind::Compaction)
    }

    fn of<'e>(events: impl IntoIterator<Item = &'e StructuralEvent>, kind: EventKind) -> Self {
        let mut places: HashMap<String, Vec<Place>> = HashMap::default();
        for event in events {
            if event.kind != kind {
                continue;
            }
            let step = event
                .request
                .clone()
                .filter(|_| kind == EventKind::Compaction && event.harness == Harness::Antigravity);
            for origin in &event.origins {
                places
                    .entry(origin.session.to_string())
                    .or_default()
                    .push((event.time, step.clone()));
            }
        }
        for list in places.values_mut() {
            list.sort_unstable();
        }
        Self { places }
    }

    /// The earliest boundary time in `session` strictly after `time`.
    fn first_after(&self, session: &str, time: Millis) -> Option<Millis> {
        let list = self.places.get(session)?;
        list.get(list.partition_point(|(t, _)| *t <= time))
            .map(|(t, _)| *t)
    }

    /// Whether a boundary in `session` falls in `(after, until]`, by time alone.
    fn crossed(&self, session: &str, after: Millis, until: Millis) -> bool {
        self.first_after(session, after).is_some_and(|t| t <= until)
    }

    /// The first boundary in `session` after the request `after`, its time and ID.
    fn after(&self, session: &str, after: (Millis, &str)) -> Option<&Place> {
        let list = self.places.get(session)?;
        list.get(list.partition_point(|p| reached(p, after.0, after.1)))
    }

    /// Whether a boundary in `session` falls after the request `after` and at or before the
    /// request `until`, each its time and ID.
    fn passed(&self, session: &str, after: (Millis, &str), until: (Millis, &str)) -> bool {
        self.after(session, after)
            .is_some_and(|p| reached(p, until.0, until.1))
    }
}

/// One profile's structural events, indexed once for every window simulation and replay.
pub struct WindowEvents<'a> {
    events: Vec<&'a StructuralEvent>,
    boundaries: SessionBoundaries,
    /// Claude cache-reset boundaries for `replay_parts` over these events.
    pub cache: CacheBoundaries,
}

impl<'a> WindowEvents<'a> {
    /// The most context each model carried from one of `requests`, in time order, into its
    /// session's next on the same model with no compaction between. A next request on
    /// another model was checked against that model's limit, so it shows nothing.
    pub(crate) fn carried(&self, requests: &[&Request]) -> HashMap<Option<Text>, i64> {
        let mut carried: HashMap<Option<Text>, i64> = HashMap::default();
        let mut before: HashMap<&str, (&Request, &Option<Text>, Option<i64>)> = HashMap::default();
        for r in requests {
            let mut parts = r.parts.iter().filter(|p| is_conversation(p));
            let (Some(p), None) = (parts.next(), parts.next()) else {
                before.remove(&*r.session);
                continue;
            };
            let active = p.usage.input.zip(p.usage.output).map(|(i, o)| i + o);
            if let Some((last, model, Some(active))) =
                before.insert(&r.session, (r, &p.model, active))
                && *model == p.model
                && !self
                    .boundaries
                    .passed(&r.session, (last.time, &last.id), (r.time, &r.id))
            {
                let most = carried.entry(model.clone()).or_default();
                *most = (*most).max(active);
            }
        }
        carried
    }

    /// Index these events by compaction boundary.
    pub fn new(events: impl IntoIterator<Item = &'a StructuralEvent>) -> Self {
        let events: Vec<&'a StructuralEvent> = events.into_iter().collect();
        Self {
            boundaries: SessionBoundaries::new(events.iter().copied()),
            cache: CacheBoundaries::new(events.iter().copied()),
            events,
        }
    }

    /// Remove idle boundaries from an idle-off policy.
    pub(crate) fn suppress_idle(&mut self, since: Millis) {
        let events = self.events.iter().copied().filter(|e| {
            e.idle_attribution != crate::model::IdleAttribution::Notice || e.time < since
        });
        self.boundaries = SessionBoundaries::new(events.clone());
        self.cache = CacheBoundaries::new(events);
    }
}

/// One line's recorded history, from before the selected window too, which its replays read.
pub(crate) struct History<'a> {
    /// Every request, in time order with ties by ID.
    pub(crate) requests: Vec<&'a Request>,
    /// Every compaction boundary and structural event, in recorded order, since a later
    /// record of an event carries its final state.
    pub(crate) events: Vec<&'a StructuralEvent>,
}

impl<'a> History<'a> {
    /// The history of the profiles `line` covers.
    pub(crate) fn new(scan: &'a Scan, line: &crate::rows::Group<'_>) -> Self {
        let mut requests: Vec<&Request> = scan
            .cache_context
            .requests
            .iter()
            .chain(&scan.requests)
            .filter(|r| line.covers(&r.profiles))
            .collect();
        requests.sort_by(|a, b| {
            a.time
                .cmp(&b.time)
                .then_with(|| locale_compare(&a.id, &b.id))
        });
        let events = scan
            .cache_context
            .boundaries
            .iter()
            .chain(&scan.events)
            .filter(|e| line.covers(&e.profiles))
            .collect();
        Self { requests, events }
    }

    /// What a lockstep comparison's candidates share over this history from `since`, with
    /// `selected` its requests in the selected window.
    pub(crate) fn lockstep_inputs(
        &self,
        selected: &[&Request],
        since: Millis,
        summaries: &[CompactionCharge],
    ) -> LockstepInputs<'a> {
        let summary_ids: HashSet<&Id> = self
            .events
            .iter()
            .filter(|e| e.time >= since)
            .map(|e| &e.id)
            .collect();
        let unmatched = add_costs(
            summaries
                .iter()
                .filter(|s| summary_ids.contains(&s.event) && s.request.is_none())
                .map(|s| &s.cost),
        );
        let mut fixed = Sum::new();
        fixed.add(&unmatched);
        for r in selected.iter().filter(|r| r.time >= since) {
            fixed.add(&server_cost(r));
        }
        LockstepInputs {
            last: self
                .requests
                .iter()
                .enumerate()
                .map(|(i, r)| (&*r.session, i))
                .collect(),
            unmatched,
            fixed: fixed.cost(),
            no_estimates: IndexMap::default(),
        }
    }
}

/// What every candidate of one lockstep comparison shares.
pub(crate) struct LockstepInputs<'r> {
    /// The position of each session's last request, after which its replay state is dropped.
    pub(crate) last: HashMap<&'r str, usize>,
    /// Summaries the transcripts record without a request.
    pub(crate) unmatched: Cost,
    /// Charges no candidate changes: `unmatched` and the selected requests' server tools.
    pub(crate) fixed: Cost,
    /// No usage estimates, for replays whose simulator has already applied them.
    pub(crate) no_estimates: IndexMap<Text, UsageEstimate>,
}

/// Whether a part is a model message turn.
pub(crate) fn is_message(p: &BillingPart) -> bool {
    p.kind == PartKind::Message
}

/// Whether a part may carry conversation: a message, or one of unknown kind.
pub(crate) fn is_conversation(p: &BillingPart) -> bool {
    matches!(p.kind, PartKind::Message | PartKind::Unknown)
}

/// The middle value, rounding an even split up.
pub(crate) fn median(mut values: Vec<i64>) -> i64 {
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        ((values[mid - 1] + values[mid]) as f64 / 2.0).ceil() as i64
    }
}

/// The cache prefix a request carried: all Codex or Antigravity input, or Claude reads plus
/// writes.
fn prefix(harness: Harness, u: &Usage) -> Option<i64> {
    match harness {
        Harness::Codex | Harness::Antigravity => u.input,
        Harness::Claude => u.cached_prefix(),
        Harness::OpenCode => unreachable!("OpenCode's compaction is not replayed"),
    }
}

/// The first request in `list` (indexes into `requests`, in array order) inside `(after, before)`.
fn first_between(
    requests: &[&Request],
    list: &[usize],
    sorted: bool,
    after: Millis,
    before: Option<Millis>,
) -> Option<usize> {
    let inside = |i: usize| {
        let t = requests[i].time;
        t > after && before.is_none_or(|b| t < b)
    };
    if sorted {
        // Later entries are no earlier, so only the first one after `after` can qualify.
        let start = list.partition_point(|&i| requests[i].time <= after);
        list.get(start).copied().filter(|&i| inside(i))
    } else {
        list.iter().copied().find(|&i| inside(i))
    }
}

/// Calibrate summaries from billed output and full resumed requests, never postTokens alone.
pub fn compaction_samples<'a>(
    requests: &[&'a Request],
    events: &[&'a StructuralEvent],
    summaries: &[CompactionCharge],
) -> CompactionSamples<'a> {
    let mut result = Vec::new();
    // Later duplicates win.
    let by_id: HashMap<&str, &'a Request> = requests.iter().map(|r| (&*r.id, *r)).collect();
    // Later records of an event win too, since they carry its final state.
    let last: HashMap<&Id, &'a StructuralEvent> = events.iter().map(|e| (&e.id, *e)).collect();
    let mut charges: HashMap<&Id, &CompactionCharge> = HashMap::default();
    for charge in summaries {
        charges.entry(&charge.event).or_insert(charge);
    }
    let boundaries = SessionBoundaries::new(events.iter().copied());
    // Requests with a message part, per session in array order, and whether each list is
    // also in time order so the first match can be found by bisection.
    let mut sessions: HashMap<&str, (Vec<usize>, bool)> = HashMap::default();
    for (index, r) in requests.iter().enumerate() {
        if !r.parts.iter().any(is_message) {
            continue;
        }
        let (list, sorted) = sessions.entry(&*r.session).or_insert((vec![], true));
        if let Some(&last) = list.last() {
            *sorted &= requests[last].time <= r.time;
        }
        list.push(index);
    }
    for &event in events.iter().filter(|e| e.kind == EventKind::Compaction) {
        let aliases: IndexSet<&str> = event.origins.iter().map(|o| &*o.session).collect();
        let next_boundary = aliases
            .iter()
            .filter_map(|alias| boundaries.first_after(alias, event.time))
            .min();
        // Antigravity records whole seconds, so a checkpoint's first resumed request may share
        // its second; the checkpoint's own request, ordered by step among them, orders it.
        let linked = event
            .request
            .as_deref()
            .and_then(|id| by_id.get(id))
            .filter(|_| event.harness == Harness::Antigravity);
        let Some(next) = aliases
            .iter()
            .filter_map(|alias| {
                let (list, sorted) = sessions.get(alias)?;
                match linked {
                    Some(linked) if *sorted => {
                        let at = |i: &usize| (requests[*i].time, &*requests[*i].id);
                        let start = list.partition_point(|i| at(i) <= (linked.time, &*linked.id));
                        let i = *list.get(start)?;
                        // The next checkpoint, also by step, bounds it.
                        let next = boundaries.after(alias, (linked.time, &linked.id));
                        next.is_none_or(|p| !reached(p, requests[i].time, &requests[i].id))
                            .then_some(i)
                    }
                    _ => first_between(requests, list, *sorted, event.time, next_boundary),
                }
            })
            .min()
            .map(|i| requests[i])
        else {
            continue;
        };
        let mut messages = next.parts.iter().filter(|p| is_message(p));
        let (Some(p), None) = (messages.next(), messages.next()) else {
            continue;
        };
        // An event without its own model or pricing metadata matches no part, even a model-less one.
        let model = match (&event.model, &event.pricing) {
            (Some(model), _) => Some(Some(&**model)),
            (None, Some(pricing)) => Some(pricing.model.as_deref()),
            (None, None) => None,
        };
        if model != Some(p.model.as_deref()) {
            continue;
        }
        let Some(size) = prefix(next.harness, &p.usage) else {
            continue;
        };
        if size <= 0 || next.evidence != RequestEvidence::Measured {
            continue;
        }
        let charge = charges.get(&event.id);
        let key = charge
            .and_then(|c| c.request.as_deref())
            .or(event.request.as_deref())
            .unwrap_or("");
        let linked = by_id.get(key).copied();
        let mut parts = linked
            .into_iter()
            .flat_map(|r| r.parts.iter())
            .filter(|p| p.kind.is_compaction());
        let summary = match (parts.next(), parts.next()) {
            (Some(only), None) if !only.kind.is_unknown() => Some(only),
            _ => None,
        };
        // The resumed context can contain retained items and instructions. It is not
        // evidence of billed summary output; unmatched proxies stay in the baseline.
        let (Some(linked), Some(summary)) = (linked, summary) else {
            continue;
        };
        let Some(output) = summary.usage.output.filter(|&o| o > 0) else {
            continue;
        };
        result.push(CompactionSample {
            event: last[&event.id],
            request: next,
            p,
            output,
            prefix: size,
            summary_request: linked,
            summary,
        });
    }
    CompactionSamples::new(result)
}

/// A summary pass over `input` tokens, `read` of them from a warm cache and the rest at
/// ordinary rates, or all of them as a cold cache write.
fn summary_part(
    sample: &CompactionSample,
    input: i64,
    read: i64,
    output: i64,
    cold: bool,
) -> BillingPart {
    let mut u = Usage {
        input: Some(input),
        output: Some(output),
        reasoning: None,
        read: Some(if cold { 0 } else { read }),
        write: Some(0),
        write5m: Some(0),
        write1h: Some(0),
        write30m: Some(0),
        write12h: Some(0),
    };
    if cold {
        u.write = Some(input);
        if sample.summary_request.harness == Harness::Claude {
            u.write1h = Some(input);
        } else if write_billing(sample.summary.model.as_deref().unwrap_or("")) == Some(true) {
            u.write12h = Some(input);
        } else {
            u.write = Some(0);
        }
    }
    BillingPart {
        kind: PartKind::Compaction,
        usage: u,
        ..sample.summary.clone()
    }
}

fn output_unit(catalog: &Catalog, r: &Request, p: &BillingPart) -> Option<f64> {
    let p = BillingPart {
        usage: Usage {
            output: Some(1),
            ..p.usage
        },
        ..p.clone()
    };
    price_components(catalog, r, &p)
        .output
        .total_usd
        .map(Usd::to_f64)
}

/// Requests after modeled compactions, with what the simulation could not establish.
#[derive(Clone, Debug, Default)]
pub struct Simulation<'r> {
    /// Recorded requests are unchanged; changed ones carry applied estimates or new geometry.
    pub requests: Vec<Modeled<'r>>,
    /// Whether any window ran. When false, `requests` are the inputs and usage estimates are
    /// not applied yet, so replays still need them.
    pub applied: bool,
    pub added: Vec<AddedCompaction>,
    pub errors: Vec<&'static str>,
    /// Sessions whose replay is unknown from this time on; other sessions stay priced.
    pub uncertain: IndexMap<Text, Millis>,
    pub affected: IndexSet<Text>,
    /// Whether a request reached the window, or could have, even where it went unmodeled.
    pub(crate) crossed: bool,
    /// Modeled compaction boundaries, to replay after the given events.
    pub events: Vec<StructuralEvent>,
    pub estimated_parts: HashSet<(Text, usize)>,
    /// Each turn end a turn-end pass found due or could not decide, by session and the
    /// time of the request that met it. Two passes with the same ones, all decided, replay
    /// alike.
    pub(crate) turn_ends: Vec<(Text, Millis)>,
    /// Whether a turn-end pass could not decide a turn end, so no other pass replays like it.
    pub(crate) undecided: bool,
}

impl Simulation<'_> {
    fn fail(&mut self, session: &Text, time: Millis, reason: &'static str) {
        self.errors.push(reason);
        if !self.uncertain.contains_key(session) {
            self.uncertain.insert(session.clone(), time);
        }
    }
}

/// Inputs shared by every window simulation of one profile.
#[derive(Clone)]
pub struct WindowOptions<'a> {
    pub events: &'a WindowEvents<'a>,
    pub estimates: &'a IndexMap<Text, UsageEstimate>,
    pub catalog: &'a Catalog,
    pub samples: &'a CompactionSamples<'a>,
    /// Requests at or after this time are selected; earlier ones only inform state.
    pub since: Millis,
    pub ttls: PerBucket<Option<Ttl>>,
    /// How an Antigravity request after a modeled compaction reads a recorded cache hit.
    pub fresh: Fresh<'a>,
}

/// How an Antigravity request after a modeled compaction reads a recorded cache hit, since
/// Gemini's implicit cache lifetime is undocumented. The replacement prefix was warmed only
/// by the conversation's own requests, so a hit carries over only within a gap after which a
/// fresh prefix was seen read back; past it, the recorded hit could rest on warming the
/// replacement never got.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fresh<'a> {
    /// For each model, the longest gap after which the first request resumed after a recorded
    /// checkpoint on it had its whole input read back from the cache by its conversation's
    /// next request, on the same model.
    pub survives: &'a [(Option<Text>, Millis)],
    /// Whether a recorded hit past that gap is priced as a hit; else as a miss.
    pub hits: bool,
}

/// Why an Antigravity comparison is left unpriced when its cache hits and misses disagree.
const FRESH_DISAGREE: &str = "Gemini's implicit cache lifetime is undocumented, and whether this window saves depends on whether later cache hits carry over to the shorter context, so the comparison is unpriced";

/// [`Fresh::survives`] over `requests`, in time order, from the calibration's samples: for
/// each first request resumed after a recorded checkpoint, how long until its
/// conversation's next request read all of its input back from the cache, the longest by
/// model, in first-seen order.
fn fresh_survival(
    requests: &[&Request],
    calibration: &CompactionSamples,
) -> Vec<(Option<Text>, Millis)> {
    // Each conversation's requests, by position, so a sample finds its next request without
    // scanning the profile. Antigravity's requests sort by time, then step, and a checkpoint is
    // a request too, so the very next one is past no checkpoint, even within one second.
    let mut position: HashMap<&str, usize> = HashMap::default();
    let mut sessions: HashMap<&str, Vec<usize>> = HashMap::default();
    for (i, r) in requests.iter().enumerate() {
        position.insert(&r.id, i);
        sessions.entry(&r.session).or_default().push(i);
    }
    let mut longest: IndexMap<Option<Text>, Millis> = IndexMap::default();
    let gaps = calibration.samples.iter().filter_map(|s| {
        let start = *position.get(&*s.request.id)?;
        // The conversation's very next request, which must be a message reading the same
        // model's cache: a checkpoint or a model switch is no evidence.
        let session = sessions.get(&*s.request.session)?;
        let at = session.binary_search(&start).ok()?;
        let next = requests[*session.get(at + 1)?];
        let [p] = next.parts.as_slice() else {
            return None;
        };
        let same = is_message(p)
            && p.model == s.p.model
            && next.provider == s.request.provider
            && next.agent == s.request.agent;
        (same && p.usage.read? >= s.prefix).then(|| (&s.p.model, next.time - s.request.time))
    });
    for (model, gap) in gaps {
        let entry = longest.entry(model.clone()).or_insert(gap);
        *entry = gap.max(*entry);
    }
    longest.into_iter().collect()
}

/// What an Antigravity line assumes about Gemini's implicit cache after a modeled
/// compaction, given [`Fresh::survives`].
fn fresh_assumption(survives: &[(Option<Text>, Millis)]) -> String {
    let carried = if survives.is_empty() {
        "no fresh post-checkpoint prefix was seen read back, so no later recorded cache hit is known to carry over to the shorter prefix".into()
    } else {
        let gaps: Vec<String> = survives
            .iter()
            .map(|(model, gap)| {
                let model = model.as_deref().unwrap_or(crate::reader::UNRECORDED);
                format!("{model} within {}s", gap / 1000)
            })
            .collect();
        format!(
            "a later recorded cache hit within its model's longest gap after which a fresh post-checkpoint prefix on that model was read back, measured from the conversation's previous request, carries over to the shorter prefix ({}); a hit on any other model is not known to",
            gaps.join(", ")
        )
    };
    format!(
        "Gemini's implicit cache lifetime is undocumented: the first Antigravity request after a modeled compaction reads its prefix uncached, as every recorded checkpoint's did; {carried}; any other recorded hit is priced as a hit under the current window and a miss under the candidate, then the reverse, and a window gets a price only where both agree, at the smaller saving"
    )
}

/// Each Antigravity window's run saving least, `least`, where the current value keeps every
/// uncertain cache hit and the window loses it, against its run saving most, `most`, the
/// reverse: the least saving when both are priced and agree whether the window saves, else
/// an unpriced run saying why. A tie keeps `least`, whose current value replays as the
/// baseline does.
fn agree(least: [Vec<Run>; 3], most: [Vec<Run>; 3]) -> [Vec<Run>; 3] {
    let pick = |low: Run, high: Run| {
        let old = low.old || high.old;
        let run = match (low.savings_usd, high.savings_usd) {
            (Some(l), Some(h)) if (l > 0.0) == (h > 0.0) => {
                if h < l {
                    high
                } else {
                    low
                }
            }
            (Some(_), Some(_)) => Run {
                savings_usd: None,
                margin: None,
                comparison_cost: add_costs([&low.comparison_cost, &unknown_cost(FRESH_DISAGREE)]),
                ..low
            },
            (None, _) => low,
            (_, None) => high,
        };
        Run { old, ..run }
    };
    let [l0, l1, l2] = least;
    let [h0, h1, h2] = most;
    let zip = |l: Vec<Run>, h: Vec<Run>| l.into_iter().zip(h).map(|(l, h)| pick(l, h)).collect();
    [zip(l0, h0), zip(l1, h1), zip(l2, h2)]
}

/// One candidate window applied to the models it owns.
#[derive(Clone, Copy, Debug)]
pub struct WindowSetting<'m> {
    pub value: Option<i64>,
    pub models: &'m [Option<Text>],
}

/// Where Codex's turns ended and how much context each model can use, for a turn-end pass.
pub(crate) struct TurnEnds {
    ends: SessionBoundaries,
    /// Each model's usable context window, in tokens.
    usable: HashMap<Option<Text>, i64>,
    /// The most context each model carried into a next request with no compaction between,
    /// which Codex's built-in auto-compact limit must exceed.
    carried: HashMap<Option<Text>, i64>,
}

impl TurnEnds {
    /// Whether a turn that ended with `active` tokens of context on `model` compacts at
    /// `percent`, under an auto-compact `limit`; None when its context or the model's usable
    /// window is unknown. Any threshold but off also compacts a turn that ends at the limit.
    fn due(
        &self,
        percent: i64,
        limit: Option<i64>,
        active: Option<i64>,
        model: &Option<Text>,
    ) -> Option<bool> {
        if percent == 0 {
            return Some(false);
        }
        let active = active?;
        if limit.is_some_and(|limit| active >= limit) {
            return Some(true);
        }
        let usable = *self.usable.get(model)?;
        Some(i128::from(active) * 100 >= i128::from(usable) * i128::from(percent))
    }

    /// Whether a session's final turn compacts, as [`Self::due`] decides, or why that is
    /// unknown. With no limit set, Codex's built-in one decides a turn under the threshold,
    /// and only context a model is known to have carried on from is known to be under it.
    fn final_due(
        &self,
        percent: i64,
        limit: Option<i64>,
        active: Option<i64>,
        model: &Option<Text>,
    ) -> Result<bool, &'static str> {
        let due = self
            .due(percent, limit, active, model)
            .ok_or(TURN_END_UNKNOWN)?;
        let carried = self.carried.get(model).copied().unwrap_or(0);
        if !due && percent > 0 && limit.is_none() && active.is_some_and(|a| a > carried) {
            return Err(BUILT_IN_UNKNOWN);
        }
        Ok(due)
    }

    /// Index the turn ends among `events`, with each model's `usable` window and the most
    /// context it `carried` into a next request with no compaction between.
    pub(crate) fn new<'e>(
        events: impl IntoIterator<Item = &'e StructuralEvent>,
        usable: HashMap<Option<Text>, i64>,
        carried: HashMap<Option<Text>, i64>,
    ) -> Self {
        Self {
            ends: SessionBoundaries::of(events, EventKind::TurnEnd),
            usable,
            carried,
        }
    }
}

/// What makes a pass compact a conversation.
#[derive(Clone, Copy)]
pub(crate) enum Trigger<'m> {
    /// Before a request whose context exceeds `window`, on the models that own it.
    Window {
        window: i64,
        models: &'m [Option<Text>],
    },
    /// After a turn's final response, once its context reaches `percent` of its model's
    /// usable window or the auto-compact limit `window`, as Codex's
    /// `model_post_turn_compact_threshold_percent` does. Zero is off.
    /// The limit still applies before any request whose context exceeds `window`, so a
    /// turn's end that compacts first can spare the limit's compaction.
    TurnEnd {
        percent: i64,
        turns: &'m TurnEnds,
        window: Option<i64>,
    },
}

/// Why samples that disagree leave an added summary unpriced.
const DISAGREE: &str =
    "compatible samples disagree about summary model/provider/tier/speed/geography";

/// Why a final turn under its threshold is undecided when no auto-compact limit is set.
pub(crate) const BUILT_IN_UNKNOWN: &str = "no auto-compact limit is set and a session's final turn ended with more context than any request known to be under Codex's built-in limit, so whether its end compacts is unknown";

/// Why a turn-end pass cannot tell whether a turn's end compacts.
pub(crate) const TURN_END_UNKNOWN: &str = "a turn's final context or its model's usable window is not recorded, so whether its end compacts is unknown";

#[derive(Clone, Copy)]
pub(crate) struct Pass<'m> {
    pub(crate) trigger: Trigger<'m>,
    pub(crate) larger: bool,
    pub(crate) cold: bool,
}

/// Provider, model, agent and speed of the context a modeled removal belongs to.
#[derive(Clone, Debug, PartialEq)]
struct ContextCohort {
    provider: Option<Text>,
    model: Option<Text>,
    agent: Agent,
    speed: Option<Text>,
}

impl ContextCohort {
    fn of(r: &Request, p: &BillingPart) -> Self {
        Self {
            provider: r.provider.clone(),
            model: p.model.clone(),
            agent: r.agent,
            speed: p.speed.clone(),
        }
    }

    fn matches(&self, r: &Request, p: &BillingPart) -> bool {
        self.provider == r.provider
            && self.model == p.model
            && self.agent == r.agent
            && self.speed == p.speed
    }
}

struct WindowState {
    removed: i64,
    input: Option<i64>,
    cohort: ContextCohort,
    time: Millis,
    /// The last request's ID, which orders it among requests of its second.
    id: Text,
    prefix: Option<i64>,
    /// The modeled context after the last request, its input and output, and what that
    /// request read from the cache, which a summary right after it reads again.
    active: Option<i64>,
    read: Option<i64>,
    /// The recorded context after the last request, which a turn's end summarizes away.
    recorded: Option<i64>,
}

/// One window pass over a profile's requests in time order, one request at a time, so a
/// caller can replay each changed request without keeping the whole history's.
pub(crate) struct Simulator<'r, 'o> {
    pass: Pass<'o>,
    estimates: Option<&'o IndexMap<Text, UsageEstimate>>,
    options: &'o WindowOptions<'o>,
    extra: SessionBoundaries,
    states: HashMap<Text, WindowState>,
    /// What the pass established so far; [`simulate`] alone fills its `requests`.
    result: Simulation<'r>,
}

impl<'r, 'o> Simulator<'r, 'o> {
    pub(crate) fn new(
        extra: &[StructuralEvent],
        estimates: Option<&'o IndexMap<Text, UsageEstimate>>,
        pass: Pass<'o>,
        options: &'o WindowOptions<'o>,
    ) -> Self {
        Self {
            pass,
            estimates,
            options,
            extra: SessionBoundaries::new(extra),
            states: HashMap::default(),
            result: Simulation {
                applied: true,
                ..Simulation::default()
            },
        }
    }

    /// Charge one modeled summary to `req`, returning its position among the added ones.
    fn summarize(
        &mut self,
        req: &Request,
        matches: &Calibration,
        summary: (i64, i64),
        resumed: i64,
    ) -> usize {
        let Pass { larger, cold, .. } = self.pass;
        let template = &matches.samples[0];
        // Mixed summary models cannot establish which model an added pass would use.
        if !matches.uniform {
            self.result.fail(&req.session, req.time, DISAGREE);
        }
        let output = if larger {
            matches.larger.output
        } else {
            matches.median.output
        };
        let (input, read) = summary;
        let part = summary_part(template, input, read, output, cold);
        // The summary is billed when the modeled request runs, not when its sample did, which
        // matters where a rate moves on a date.
        let at_summary = Request {
            time: req.time,
            ..template.summary_request.clone()
        };
        self.result.added.push(AddedCompaction {
            request: req.id.clone(),
            input_tokens: input,
            summary_tokens: output,
            prefix_tokens: resumed,
            basis: matches
                .samples
                .iter()
                .map(|s| CompactionBasis {
                    event: s.event.id.clone(),
                    request: s.request.id.clone(),
                })
                .collect(),
            // No one sample's rate stands for samples that disagree.
            summary_cost: if matches.uniform {
                price_part(self.options.catalog, &at_summary, &part)
            } else {
                unknown_cost(DISAGREE)
            },
            summary_scale: tier_scale(&at_summary, &part),
            prefix_cost: zero_cost(),
        });
        self.result.added.len() - 1
    }

    /// Apply the pass to the next request in time order; `last` when its session has no more.
    fn step(&mut self, source: Modeled<'r>, last: bool) -> Modeled<'r> {
        let Pass {
            trigger, larger, ..
        } = self.pass;
        let (window, models, turn_end) = match trigger {
            Trigger::Window { window, models } => (window, Some(models), None),
            Trigger::TurnEnd {
                percent,
                turns,
                window,
            } => (
                window.unwrap_or(i64::MAX),
                None,
                Some((percent, turns, window)),
            ),
        };
        let options = self.options;
        let estimates = self.estimates;
        let catalog = options.catalog;
        let billing = estimates
            .and_then(|e| e.get(&source.id))
            .and_then(|e| e.part.as_ref());
        let mut req = match billing {
            Some(billing) => {
                let mut clone = source;
                let changed = clone.to_mut();
                changed.evidence = RequestEvidence::Estimated;
                changed.parts = vec![billing.clone()];
                clone
            }
            None => source,
        };
        // A state taken from the session map is written back even when a part bails out, while
        // a fresh one replaces the map entry only once a part completes.
        let (key, previous) = match self.states.remove_entry(&req.session) {
            Some((key, state)) => (key, Some(state)),
            None => (req.session.clone(), None),
        };
        let crossed = previous.as_ref().is_some_and(|s| {
            let (after, until) = ((s.time, &*s.id), (req.time, &*req.id));
            options.events.boundaries.passed(&req.session, after, until)
                || self.extra.passed(&req.session, after, until)
        });
        let (mut state, kept) = if crossed {
            (None, previous)
        } else {
            (previous, None)
        };
        let mut aliased = state.is_some();
        // A turn that ended since the session's last request, with no boundary between: at
        // or after that request and before this one.
        let ended = match (turn_end, &state) {
            (Some((_, turns, _)), Some(s)) => {
                turns.ends.crossed(&req.session, s.time - 1, req.time - 1)
            }
            _ => false,
        };
        // Whether that turn's end compacts, from the context it finished with; None when
        // unknown. The request's first conversation part meets it.
        let mut ended_due = match (turn_end, &state) {
            (Some((percent, turns, limit)), Some(s)) if ended && req.time >= options.since => {
                turns.due(percent, limit, s.active, &s.cohort.model)
            }
            _ => Some(false),
        };
        let messages = req.parts.iter().filter(|p| is_conversation(p)).count();
        for index in 0..req.parts.len() {
            let original = &req.parts[index];
            if !is_conversation(original) {
                continue;
            }
            let kind = original.kind;
            let eligible = models
                .is_none_or(|models| original.model.is_none() || models.contains(&original.model));
            let bills_writes = write_billing(original.model.as_deref().unwrap_or("")) == Some(true);
            let u = original.usage;
            let st = state.get_or_insert_with(|| WindowState {
                removed: 0,
                input: None,
                cohort: ContextCohort::of(&req, &req.parts[index]),
                time: req.time,
                id: req.id.clone(),
                prefix: None,
                active: None,
                read: None,
                recorded: None,
            });
            let selected = req.time >= options.since;
            let ended_due = ended_due.replace(false);
            if ended_due != Some(false) {
                self.result.turn_ends.push((req.session.clone(), req.time));
            }
            self.result.undecided |= ended_due.is_none();
            let old_prefix = prefix(req.harness, &u);
            // Unknown usage could cross any window; it is not an unaffected zero-cost request.
            if selected
                && eligible
                && u.input.is_none_or(|input| {
                    (old_prefix.is_none() || kind == PartKind::Unknown)
                        && (st.removed > 0 || input > window || ended_due != Some(false))
                })
            {
                self.result.crossed = true;
                self.result.fail(
                    &req.session,
                    req.time,
                    "missing input/cache geometry or iteration semantics can affect window eligibility",
                );
                st.input = None;
                st.active = None;
                st.read = None;
                st.recorded = None;
                continue;
            }
            if ended_due.is_none() {
                self.result.fail(&req.session, req.time, TURN_END_UNKNOWN);
            }
            let same_cohort = st.cohort.matches(&req, &req.parts[index]);
            if st.removed > 0
                && (messages != 1
                    || !same_cohort
                    || u.input.is_none()
                    || matches!((st.input, u.input), (Some(before), Some(now)) if now < before))
            {
                self.result.fail(
                    &req.session,
                    req.time,
                    "compacted context crosses multipart, model/agent/provider/speed changes or an unexplained input decrease",
                );
                st.removed = 0;
            }
            if st.removed > 0 && old_prefix.is_some_and(|old| old < st.removed) {
                self.result.fail(
                    &req.session,
                    req.time,
                    "recorded prefix cannot contain the modeled removed context",
                );
                st.removed = 0;
            }
            let mut added: Option<usize> = None;
            let mut turn_due = ended_due == Some(true);
            // The model that ran the turn writes its summary, which a request on another
            // model cannot calibrate.
            if turn_due && !same_cohort {
                self.result.fail(
                    &req.session,
                    req.time,
                    "the model, agent, provider or speed changed after a turn whose end compacts, so its summary has no calibration",
                );
                turn_due = false;
            }
            let due = turn_due || u.input.is_some_and(|input| input - st.removed > window);
            if selected
                && eligible
                && due
                && let Some(input) = u.input
            {
                self.result.crossed = true;
                let matches = options.samples.cohort(&req, &req.parts[index]);
                match (old_prefix, matches) {
                    (Some(old_prefix), Some(matches)) if messages == 1 => {
                        let geometry = if larger {
                            &matches.larger
                        } else {
                            &matches.median
                        };
                        let resumed = geometry.prefix;
                        // A turn's end summarizes only the context it finished with: what
                        // the next turn added since stays.
                        let replaced = match st.recorded {
                            Some(recorded) if turn_due => old_prefix.min(recorded),
                            _ => old_prefix,
                        };
                        if input - (replaced - resumed) > window || resumed >= replaced - st.removed
                        {
                            self.result.fail(
                                &req.session,
                                req.time,
                                if turn_due {
                                    "observed resumed-prefix proxy does not shrink this context after its turn"
                                } else {
                                    "observed resumed-prefix proxy does not shrink this context below the candidate window"
                                },
                            );
                        } else {
                            // A turn-end summary reads the finished turn's context while
                            // the cache its last request read is still warm.
                            let summary = match st.active {
                                Some(active) if turn_due => {
                                    (active, st.read.unwrap_or(0).clamp(0, active))
                                }
                                _ => (input - st.removed, 0),
                            };
                            added = Some(self.summarize(&req, matches, summary, resumed));
                            let event = matches.samples[0].event;
                            self.result.events.push({
                                let mut built = StructuralEvent {
                                    id: format!("modeled:{}:{index}", req.id).into(),
                                    time: req.time,
                                    origins: req
                                        .locations
                                        .iter()
                                        .map(|location| Origin {
                                            session: req.session.clone(),
                                            location: location.clone(),
                                        })
                                        .collect(),
                                    request: None,
                                    ..(*event).clone()
                                };
                                built.session = req.session.clone();
                                built
                            });
                            st.removed = replaced - resumed;
                        }
                    }
                    _ => self.result.fail(
                        &req.session,
                        req.time,
                        "no compatible measured compaction summary and resumed-prefix sample, or ambiguous multipart request",
                    ),
                }
            }
            if selected
                && st.removed > 0
                && let (Some(input), Some(old_prefix)) = (u.input, old_prefix)
            {
                let mut next = u;
                let remaining = old_prefix - st.removed;
                next.input = Some(input - st.removed);
                let ttl = if req.agent == Agent::Subagent {
                    options.ttls.subagent
                } else {
                    options.ttls.main
                };
                let billed_writes = req.harness == Harness::Claude || bills_writes;
                let gap = req.time - st.time;
                // A newly generated prefix cannot inherit the old transcript's external warming.
                let warm = added.is_none()
                    && st.prefix.is_some()
                    && match req.harness {
                        Harness::Claude => ttl.is_some_and(|ttl| gap < ttl_milliseconds(ttl)),
                        Harness::Codex => billed_writes && gap < CODEX_CACHE_MILLISECONDS,
                        // Only a recorded hit can carry over, and past the gap a fresh
                        // prefix on its model was seen to survive, only as the pass assumes.
                        Harness::Antigravity => {
                            let fresh = options.fresh;
                            next.read.unwrap_or(0) > 0
                                && (fresh.hits
                                    || fresh.survives.iter().any(|(model, s)| {
                                        *model == req.parts[index].model && gap <= *s
                                    }))
                        }
                        Harness::OpenCode => unreachable!("OpenCode's compaction is not replayed"),
                    };
                // Antigravity records no writes for Claude, which its cache bills.
                if req.harness == Harness::Antigravity && u.write.is_none() {
                    self.result.fail(
                        &req.session,
                        req.time,
                        "Antigravity records no cache writes for this model, so its shorter prefix's writes are unknown",
                    );
                }
                if req.harness == Harness::Codex
                    && !billed_writes
                    && added.is_none()
                    && next.read.unwrap_or(0) > 0
                {
                    self.result.fail(
                        &req.session,
                        req.time,
                        "counterfactual prefix cache retention is not established for this Codex model",
                    );
                }
                let read = match st.prefix {
                    // Gemini's implicit cache may match only part of a prefix, so a shorter
                    // one reads back no more than the recorded request did.
                    Some(prefix) if warm && req.harness == Harness::Antigravity => {
                        prefix.min(remaining).min(u.read.unwrap_or(0))
                    }
                    Some(prefix) if warm => prefix.min(remaining),
                    _ => 0,
                };
                next.read = Some(read);
                if req.harness == Harness::Claude {
                    let write = remaining - read;
                    next.write = Some(write);
                    next.write5m = Some(if ttl == Some(Ttl::FiveMinutes) {
                        write
                    } else {
                        0
                    });
                    next.write1h = Some(if ttl == Some(Ttl::OneHour) { write } else { 0 });
                } else if billed_writes {
                    if u.write.is_none() {
                        self.result.fail(
                            &req.session,
                            req.time,
                            "Codex cache-write geometry is missing for an affected request",
                        );
                    }
                    let write = remaining - read;
                    next.write = Some(write);
                    next.write30m = Some(write);
                    next.write12h = Some(0);
                }
                st.prefix = Some(remaining);
                self.result.estimated_parts.insert((req.id.clone(), index));
                self.result.affected.insert(req.id.clone());
                req.to_mut().parts[index].usage = next;
                if let Some(added) = added {
                    let just_prefix = BillingPart {
                        usage: Usage {
                            output: Some(0),
                            read: Some(0),
                            write: Some(remaining),
                            write30m: Some(remaining),
                            write12h: Some(0),
                            ..next
                        },
                        ..req.parts[index].clone()
                    };
                    // Attribute only the new prefix charge; it already lives in this request's total.
                    let cost = if billed_writes {
                        price_components(catalog, &req, &just_prefix).cache
                    } else {
                        let ordinary = BillingPart {
                            usage: Usage {
                                input: Some(remaining),
                                write: Some(0),
                                ..just_prefix.usage
                            },
                            ..just_prefix
                        };
                        price_part(catalog, &req, &ordinary)
                    };
                    self.result.added[added].prefix_cost = cost;
                }
            }
            st.input = u.input;
            let modeled = &req.parts[index].usage;
            st.active = modeled.input.zip(modeled.output).map(|(i, o)| i + o);
            st.read = modeled.read;
            st.recorded = u.input.zip(u.output).map(|(i, o)| i + o);
            if !same_cohort {
                st.cohort = ContextCohort::of(&req, &req.parts[index]);
            }
            st.time = req.time;
            st.id = req.id.clone();
            aliased = true;
        }
        // A session's final turn pays for its summary and has no later request to shrink,
        // unless a recorded compaction already follows it.
        if last
            && let Some((percent, turns, limit)) = turn_end
            && req.time >= options.since
            && let Some(st) = state.as_ref().filter(|_| aliased)
            && turns.ends.first_after(&req.session, req.time - 1).is_some()
            && options
                .events
                .boundaries
                .first_after(&req.session, req.time - 1)
                .is_none()
        {
            let mut parts = (0..req.parts.len()).filter(|&i| is_conversation(&req.parts[i]));
            let only = match (parts.next(), parts.next()) {
                (Some(only), None) => Some(only),
                _ => None,
            };
            let due = turns.final_due(percent, limit, st.active, &st.cohort.model);
            if due != Ok(false) {
                // A final turn's end is apart from one the same request met before it.
                self.result
                    .turn_ends
                    .push((req.session.clone(), req.time + 1));
            }
            self.result.undecided |= due.is_err();
            match due {
                Ok(false) => {}
                Err(reason) => self.result.fail(&req.session, req.time, reason),
                Ok(true) => {
                    let matches = only.and_then(|i| options.samples.cohort(&req, &req.parts[i]));
                    match (matches, st.active) {
                        (Some(matches), Some(active)) => {
                            let read = st.read.unwrap_or(0).clamp(0, active);
                            self.summarize(&req, matches, (active, read), 0);
                        }
                        _ => self.result.fail(
                            &req.session,
                            req.time,
                            "no compatible measured compaction summary and resumed-prefix sample, or ambiguous multipart request",
                        ),
                    }
                }
            }
        }
        match (state, kept) {
            (Some(state), _) if aliased => {
                self.states.insert(key, state);
            }
            (_, Some(kept)) => {
                self.states.insert(key, kept);
            }
            _ => {}
        }
        req
    }
}

fn simulate<'r>(
    requests: Vec<Modeled<'r>>,
    extra: &[StructuralEvent],
    estimates: Option<&IndexMap<Text, UsageEstimate>>,
    pass: Pass,
    options: &WindowOptions,
) -> Simulation<'r> {
    let mut simulator = Simulator::new(extra, estimates, pass, options);
    let mut changed = Vec::with_capacity(requests.len());
    for source in requests {
        // Only a turn-end pass acts on a session's last request, and none runs here.
        changed.push(simulator.step(source, false));
    }
    simulator.result.requests = changed;
    simulator.result
}

/// Apply selected window controls using the same simulation as the window check.
pub fn replay_windows<'r>(
    requests: impl IntoIterator<Item = &'r Request>,
    windows: &[WindowSetting],
    options: &WindowOptions,
) -> Simulation<'r> {
    let mut result = Simulation {
        requests: requests.into_iter().map(Modeled::Recorded).collect(),
        ..Simulation::default()
    };
    for window in windows {
        let Some(value) = window.value else {
            continue;
        };
        let next = simulate(
            std::mem::take(&mut result.requests),
            &result.events,
            (!result.applied).then_some(options.estimates),
            Pass {
                trigger: Trigger::Window {
                    window: value,
                    models: window.models,
                },
                larger: false,
                cold: false,
            },
            options,
        );
        result.requests = next.requests;
        result.applied = true;
        result.events.extend(next.events);
        result.added.extend(next.added);
        result.errors.extend(next.errors);
        for (session, time) in next.uncertain {
            let entry = result.uncertain.entry(session).or_insert(time);
            *entry = time.min(*entry);
        }
        result.affected.extend(next.affected);
        result.crossed |= next.crossed;
        result.estimated_parts.extend(next.estimated_parts);
    }
    result
}

/// Inputs to the compaction-window checks.
#[derive(Clone, Copy)]
pub struct CompactionOptions<'a> {
    pub scan: &'a Scan,
    pub catalog: &'a Catalog,
    pub summaries: &'a [CompactionCharge],
    pub estimates: &'a IndexMap<Text, UsageEstimate>,
    /// TTL checks whose recommendations form the baseline.
    pub ttls: &'a [&'a TtlCheck],
    pub since: Option<Millis>,
    pub now: Millis,
}

/// Selected-part replays of one profile after its TTL recommendations.
struct Replayer<'a> {
    catalog: &'a Catalog,
    ttls: ReplayTtls,
    since: Millis,
    cache: &'a CacheBoundaries,
}

impl<'a> Replayer<'a> {
    /// Replay `requests` as recorded, handing each selected part to `visit` in order.
    fn recorded<'r>(
        &self,
        requests: impl IntoIterator<Item = &'r Request>,
        estimates: &IndexMap<Text, UsageEstimate>,
        visit: impl FnMut(ReplayedPart<'r>),
    ) {
        replay_parts(requests, [self.cache], &self.options(estimates))
            .filter(|i| i.selected)
            .for_each(visit);
    }

    /// Replay options for this profile, with `estimates` applied.
    fn options<'e>(&self, estimates: &'e IndexMap<Text, UsageEstimate>) -> ReplayOptions<'e>
    where
        'a: 'e,
    {
        ReplayOptions {
            estimates,
            catalog: self.catalog,
            ttls: self.ttls,
            since: self.since,
            cold_prefixes: false,
            estimated_parts: None,
            attempt_scenario: Default::default(),
        }
    }
}

/// One window's simulation and cache replay, fed a profile's requests in time order.
pub(crate) struct Stream<'r, 'o, 'b> {
    simulator: Simulator<'r, 'o>,
    replay: PartReplay<'b, 'o>,
    /// The selected parts' total, in replay order.
    parts: Sum,
    /// Each simulation error once, in first-seen order.
    errors: IndexSet<&'static str>,
    affected: usize,
    /// When each finished session's replay became unknown, so its summaries stay unpriced.
    failed: HashMap<Text, Millis>,
    /// Whether it changed an Antigravity request that ran before the threshold override
    /// applied to every model, or on an unrecorded version.
    old: bool,
}

impl<'r, 'o, 'b> Stream<'r, 'o, 'b> {
    /// A simulation and the replay of what it models, before any request.
    pub(crate) fn new(simulator: Simulator<'r, 'o>, replay: PartReplay<'b, 'o>) -> Self {
        Self {
            simulator,
            replay,
            parts: Sum::new(),
            errors: IndexSet::default(),
            affected: 0,
            failed: HashMap::default(),
            old: false,
        }
    }

    /// Model the next request, `last` when its session has no more, returning it with the
    /// parts its pass estimated. Its boundaries take effect in the replay at once.
    fn model(&mut self, r: &'r Request, last: bool) -> (Modeled<'r>, Vec<usize>) {
        let m = self.simulator.step(Modeled::Recorded(r), last);
        let result = &mut self.simulator.result;
        for e in result.events.drain(..) {
            if e.harness == Harness::Claude && e.kind == EventKind::Compaction {
                for origin in &e.origins {
                    self.replay.boundary(&origin.session, e.time);
                }
            }
        }
        let estimated = (0..m.parts.len())
            .filter(|&i| result.estimated_parts.remove(&(m.id.clone(), i)))
            .collect();
        // Request ids are unique within a profile, so counting each step's counts each once.
        self.affected += result.affected.len();
        // A request that reached the window counts even when its pass went unmodeled, since
        // other sessions' savings can still recommend the change.
        self.old |= r.harness == Harness::Antigravity
            && (!result.affected.is_empty() || result.crossed)
            && !crate::antigravity::OVERRIDE_SINCE.met(r.version.as_deref());
        result.affected.clear();
        result.crossed = false;
        self.errors.extend(result.errors.drain(..));
        (m, estimated)
    }

    /// Replay a modeled request's selected parts, adding them to the total.
    fn parts<'m>(&mut self, m: &'m Request, estimated: &[usize]) -> Vec<ReplayedPart<'m>> {
        let parts: Vec<ReplayedPart> = self
            .replay
            .request(m, estimated)
            .into_iter()
            .filter(|i| i.selected)
            .collect();
        for item in &parts {
            self.parts.add(&item.components.total());
        }
        parts
    }

    /// Whether the simulation could no longer model `r`'s session by `r`.
    fn uncertain(&self, r: &Request) -> bool {
        let session = &r.session;
        let uncertain = &self.simulator.result.uncertain;
        let failed = uncertain.get(session).or_else(|| self.failed.get(session));
        failed.is_some_and(|&t| t <= r.time)
    }

    /// Forget a session that has no more requests, but when its replay became unknown.
    fn finish(&mut self, session: &str) {
        self.replay.finish(session);
        self.simulator.states.remove(session);
        let uncertain = &mut self.simulator.result.uncertain;
        if let Some((session, time)) = uncertain.shift_remove_entry(session) {
            self.failed.insert(session, time);
        }
    }

    /// The replay's errors and total with the fixed charges and added summaries; `unknown`
    /// is why the current control leaves every comparison unpriced, if it does.
    fn total(&self, fixed: &Cost, unknown: Option<&str>) -> (Vec<Cost>, Cost) {
        let mut reasons: IndexSet<&str> = self.errors.iter().copied().collect();
        if let Some(reason) = unknown {
            reasons.insert(reason);
        }
        let errors = if reasons.is_empty() {
            vec![]
        } else {
            let reasons: Vec<&str> = reasons.into_iter().collect();
            vec![unknown_cost(reasons.join("; "))]
        };
        let mut sum = Sum::new();
        sum.add(fixed);
        sum.add(&self.parts.clone().cost());
        for a in &self.simulator.result.added {
            sum.add(&a.summary_cost);
        }
        for e in &errors {
            sum.add(e);
        }
        (errors, sum.cost())
    }
}

/// Why a pair in a session a window could no longer model is unpriced.
const UNMODELED: &str = "session replay is unknown after a request it cannot model";

/// One window compared with the current one, totaled as the parts come.
struct Candidate<'r, 'o, 'b> {
    /// None for the current window itself.
    stream: Option<Stream<'r, 'o, 'b>>,
    baseline: Sum,
    alternative: Sum,
    pairs: Pairs,
    /// The priced pairs' savings, for the signs of the comparison.
    savings: TierSavings,
    cache_evidence: Vec<CacheReplayEvidence>,
}

impl Candidate<'_, '_, '_> {
    /// Pair one part with the current replay's part at the same position.
    fn compare(
        &mut self,
        catalog: &Catalog,
        original: &ReplayedPart,
        item: &ReplayedPart,
        uncertain: bool,
        detail: bool,
    ) {
        if detail && let Some(evidence) = &item.evidence {
            self.cache_evidence.push((**evidence).clone());
        }
        let mut pair = |b: &Cost, a: &Cost| {
            self.baseline.add(b);
            self.alternative.add(a);
            self.pairs.add(b, a);
            if let (Some(b), Some(a)) = (b.total_usd, a.total_usd) {
                let session = &item.request.session;
                let scale = |r: &ReplayedPart| tier_scale(r.request, &r.p);
                self.savings.add(session, scale(original).as_ref(), b);
                self.savings.add(session, scale(item).as_ref(), -a);
            }
        };
        if uncertain {
            pair(&unknown_cost(UNMODELED), &unknown_cost(UNMODELED));
            return;
        }
        // Equal usage still pairs when either cache charge is unknown, or its uncertainty is lost.
        if original.p == item.p && original.cache_unknown == item.cache_unknown {
            return;
        }
        let prices = &original.components;
        let components = &item.components;
        let mut baseline_parts = vec![&prices.cache, &prices.ordinary];
        let mut alternative_parts = vec![&components.cache, &components.ordinary];
        let old_output = output_unit(catalog, original.request, &original.p);
        let new_output = output_unit(catalog, item.request, &item.p);
        if old_output.is_none() || new_output.is_none() || old_output != new_output {
            baseline_parts.push(&prices.output);
            alternative_parts.push(&components.output);
        }
        pair(&add_costs(baseline_parts), &add_costs(alternative_parts));
    }
}

/// What one model's conversation parts in the recorded replay tell its window candidates.
#[derive(Default)]
struct Observed<'r> {
    /// The position of the model's last conversation part, and that part's request.
    last: Option<(usize, &'r Request)>,
    /// The largest recorded input, or zero.
    input: i64,
    /// The largest ordinary input beyond the cached prefix, or zero.
    ordinary: i64,
    /// Every recorded provider, for the model's catalog tier sizes.
    providers: IndexSet<&'r str>,
}

/// A candidate's comparison against the current setting.
pub(crate) struct Run {
    pub(crate) cost: Cost,
    pub(crate) baseline_comparison_cost: Cost,
    pub(crate) comparison_cost: Cost,
    pub(crate) savings_usd: Option<f64>,
    pub(crate) margin: Option<Margin>,
    /// Which ways its priced sessions went.
    pub(crate) signs: Signs,
    pub(crate) coverage: Coverage,
    pub(crate) added: Vec<AddedCompaction>,
    pub(crate) affected: usize,
    pub(crate) cache_evidence: Vec<CacheReplayEvidence>,
    /// Whether its turn ends compact where the current value's do not, or any is undecided.
    pub(crate) acts: bool,
    /// Whether it or the current value changed an Antigravity request that ran before the
    /// threshold override applied to every model, or on an unrecorded version.
    pub(crate) old: bool,
}

/// Each value's point run with its larger-summary and cold-summary sensitivities.
pub(crate) fn scenarios(values: &[i64], runs: [Vec<Run>; 3]) -> Vec<WindowScenario> {
    let [points, larger, cold] = runs;
    values
        .iter()
        .zip(points.into_iter().zip(larger.into_iter().zip(cold)))
        .map(|(&window, (point, (larger, cold)))| WindowScenario {
            window,
            cost: point.cost,
            baseline_comparison_cost: point.baseline_comparison_cost,
            comparison_cost: point.comparison_cost,
            savings_usd: point.savings_usd,
            margin: point.margin,
            coverage: point.coverage,
            added: point.added,
            affected_requests: point.affected as u64,
            cache_evidence: point.cache_evidence,
            sensitivity: WindowSensitivity {
                larger_summary_savings_usd: larger.savings_usd,
                cold_summary_savings_usd: cold.savings_usd,
                reread_break_even_usd: point.savings_usd.map(|s| if s > 0.0 { s } else { 0.0 }),
            },
        })
        .collect()
}

/// One comparison of candidate settings with the current one over a profile's requests.
pub(crate) struct Lockstep<'a, 'r> {
    /// Every request in time order.
    pub(crate) requests: &'a [&'r Request],
    /// What every candidate shares over `requests`.
    pub(crate) inputs: &'a LockstepInputs<'r>,
    pub(crate) catalog: &'a Catalog,
    /// Why the current control leaves every comparison unpriced, if it does.
    pub(crate) unknown: Option<&'a str>,
    /// Unreadable transcript lines, each of which could have been a request.
    pub(crate) skipped: u64,
}

impl<'r> Lockstep<'_, 'r> {
    /// Compare each of `values` with `current` under the same summary scenario (point,
    /// larger, cold), returning each scenario's runs in the order of `values`, and the
    /// current value's point cost when there is one. `stream` builds a value's simulation
    /// and replay for a scenario; without a current value, values compare against `recorded`.
    ///
    /// Every value's simulation and replay steps through the requests in lockstep, so each
    /// part is compared as it comes and none is kept.
    pub(crate) fn runs<'o, 'b>(
        &self,
        current: Option<i64>,
        values: &[i64],
        stream: impl Fn(i64, usize) -> Stream<'r, 'o, 'b>,
        recorded: impl Fn() -> PartReplay<'b, 'o>,
    ) -> ([Vec<Run>; 3], Option<Cost>) {
        let current_value = current;
        let Lockstep {
            requests,
            inputs,
            catalog,
            unknown,
            skipped,
        } = *self;
        let LockstepInputs { last, fixed, .. } = inputs;
        let mut baseline_cost = None;
        // Each request a summary can be added to.
        let by_id: HashMap<&str, &Request> = requests.iter().map(|r| (&*r.id, *r)).collect();
        let mut runs: [Vec<Run>; 3] = Default::default();
        for (scenario, runs) in runs.iter_mut().enumerate() {
            let detail = scenario == 0;
            let stream = |value: i64| stream(value, scenario);
            // Without a current window, windows compare against the recorded replay.
            let mut current = current.map(stream);
            let mut recorded = current.is_none().then(&recorded);
            let mut candidates: Vec<Candidate> = values
                .iter()
                .map(|&value| Candidate {
                    stream: (Some(value) != current_value).then(|| stream(value)),
                    baseline: Sum::new(),
                    alternative: Sum::new(),
                    pairs: Pairs::default(),
                    savings: TierSavings::default(),
                    cache_evidence: vec![],
                })
                .collect();
            let mut position = 0;
            // Requests at one time are all modeled before any is replayed, so a boundary
            // a later one adds resets them all, as a prebuilt index of boundaries would.
            for batch in requests.chunk_by(|a, b| a.time == b.time) {
                let ends = |i: usize, r: &Request| last[&*r.session] == position + i;
                let current_models: Vec<_> = match &mut current {
                    Some(s) => batch
                        .iter()
                        .enumerate()
                        .map(|(i, r)| s.model(r, ends(i, r)))
                        .collect(),
                    None => vec![],
                };
                let candidate_models: Vec<Vec<_>> = candidates
                    .iter_mut()
                    .map(|c| match &mut c.stream {
                        Some(s) => batch
                            .iter()
                            .enumerate()
                            .map(|(i, r)| s.model(r, ends(i, r)))
                            .collect(),
                        None => vec![],
                    })
                    .collect();
                for (i, &r) in batch.iter().enumerate() {
                    let current_parts = match (&mut current, &mut recorded) {
                        (Some(s), _) => {
                            let (m, estimated) = &current_models[i];
                            s.parts(m, estimated)
                        }
                        (None, Some(recorded)) => recorded
                            .request(r, &[])
                            .into_iter()
                            .filter(|i| i.selected)
                            .collect(),
                        (None, None) => unreachable!("the recorded replay stands in"),
                    };
                    let current_uncertain = current.as_ref().is_some_and(|s| s.uncertain(r));
                    for (c, models) in candidates.iter_mut().zip(&candidate_models) {
                        match &mut c.stream {
                            // The current window compared with itself never differs.
                            None => {
                                for part in &current_parts {
                                    c.compare(catalog, part, part, current_uncertain, detail);
                                }
                            }
                            Some(s) => {
                                let (m, estimated) = &models[i];
                                let parts = s.parts(m, estimated);
                                debug_assert_eq!(parts.len(), current_parts.len());
                                let uncertain = current_uncertain || s.uncertain(r);
                                for (original, part) in current_parts.iter().zip(&parts) {
                                    c.compare(catalog, original, part, uncertain, detail);
                                }
                            }
                        }
                    }
                }
                for &r in batch {
                    if last[&*r.session] == position {
                        let session = &*r.session;
                        if let Some(s) = &mut current {
                            s.finish(session);
                        }
                        if let Some(recorded) = &mut recorded {
                            recorded.finish(session);
                        }
                        for s in candidates.iter_mut().filter_map(|c| c.stream.as_mut()) {
                            s.finish(session);
                        }
                    }
                    position += 1;
                }
            }
            let before = current
                .as_ref()
                .map(|s| (s.total(fixed, unknown), &s.simulator.result.added));
            if detail && let Some(((_, cost), _)) = &before {
                baseline_cost = Some(cost.clone());
            }
            for c in candidates {
                // One pair per request that gains or loses a summary, so the unpriced
                // bound compares against single differences rather than their total.
                let mut summaries: IndexMap<&str, (Vec<&AddedCompaction>, Vec<&AddedCompaction>)> =
                    IndexMap::default();
                for a in before.iter().flat_map(|(_, added)| added.iter()) {
                    summaries.entry(&*a.request).or_default().0.push(a);
                }
                let own = c.stream.as_ref().or(current.as_ref());
                let added = own.map_or(&[][..], |s| s.simulator.result.added.as_slice());
                for a in added {
                    summaries.entry(&*a.request).or_default().1.push(a);
                }
                // Summary pairs come first, then the parts, then each replay's errors,
                // which keeps the first-seen order of every unknown reason.
                let mut pairs = c.pairs;
                let mut savings = c.savings;
                let mut baseline_sum = Sum::new();
                let mut alternative_sum = Sum::new();
                for (request, (before, after)) in summaries {
                    let request = by_id[request];
                    // A summary in a session either window could no longer model by then
                    // pairs unknown, like that session's parts.
                    let uncertain = current
                        .iter()
                        .chain(&c.stream)
                        .any(|s| s.uncertain(request));
                    let total = |added: &[&AddedCompaction]| {
                        if uncertain {
                            unknown_cost(UNMODELED)
                        } else {
                            add_costs(added.iter().map(|a| &a.summary_cost))
                        }
                    };
                    let (b, a) = (total(&before), total(&after));
                    baseline_sum.add(&b);
                    alternative_sum.add(&a);
                    pairs.add(&b, &a);
                    if b.total_usd.is_some() && a.total_usd.is_some() {
                        let session = &request.session;
                        for (added, baseline) in [(&before, true), (&after, false)] {
                            for s in added.iter() {
                                let usd = s.summary_cost.total_usd.unwrap_or(Usd::ZERO);
                                let usd = if baseline { usd } else { -usd };
                                savings.add(session, s.summary_scale.as_ref(), usd);
                            }
                        }
                    }
                }
                let signs = savings.signs();
                baseline_sum.add(&c.baseline.cost());
                alternative_sum.add(&c.alternative.cost());
                let owned_total;
                let (errors, cost) = match (&c.stream, &before) {
                    (Some(s), _) => {
                        owned_total = s.total(fixed, unknown);
                        (&owned_total.0, owned_total.1.clone())
                    }
                    (None, Some(((errors, cost), _))) => (errors, cost.clone()),
                    (None, None) => {
                        unreachable!("only the current window compares with itself")
                    }
                };
                let before_errors = before.as_ref().map_or(&[][..], |((e, _), _)| e.as_slice());
                before_errors.iter().for_each(|e| baseline_sum.add(e));
                errors.iter().for_each(|e| alternative_sum.add(e));
                let baseline_comparison_cost = baseline_sum.cost();
                let comparison_cost = alternative_sum.cost();
                // Per-session failures are unpriced pairs; an unknown current control still blocks a price.
                let paired = pairs.savings(skipped);
                let (savings_usd, margin) = if unknown.is_some() {
                    (None, None)
                } else {
                    (paired.usd(), paired.savings.and_then(|s| s.margin))
                };
                runs.push(Run {
                    cost,
                    baseline_comparison_cost,
                    comparison_cost,
                    savings_usd,
                    margin,
                    signs,
                    coverage: Coverage {
                        priced: paired.priced,
                        total: paired.total,
                        ..Default::default()
                    },
                    // Sensitivity runs report only their savings, so skip copying their detail.
                    added: if detail { added.to_vec() } else { vec![] },
                    affected: own.map_or(0, |s| s.affected),
                    cache_evidence: c.cache_evidence,
                    acts: c.stream.as_ref().is_some_and(|s| {
                        let before = current.as_ref().map(|c| &c.simulator.result.turn_ends);
                        // An undecided turn end could compact under one value and not the other.
                        s.simulator.result.undecided
                            || Some(&s.simulator.result.turn_ends) != before
                    }),
                    old: own.is_some_and(|s| s.old) || current.as_ref().is_some_and(|s| s.old),
                });
            }
        }
        (runs, baseline_cost)
    }
}

/// Compare compaction windows after the recommended TTLs, without summing independent savings.
pub fn compaction_checks(options: &CompactionOptions) -> Vec<CompactionCheck> {
    let CompactionOptions {
        scan, catalog, now, ..
    } = *options;
    let selected_ids: HashSet<&str> = scan.requests.iter().map(|r| &*r.id).collect();
    // Every model ID each profile's history ran, as recorded, which a window plan must keep.
    let mut ran: HashMap<&str, IndexSet<Option<Text>>> = HashMap::default();
    for request in scan.cache_context.requests.iter().chain(&scan.requests) {
        for profile in request.profiles.iter() {
            ran.entry(profile.as_str()).or_default().extend(
                request
                    .parts
                    .iter()
                    .filter(|p| is_conversation(p))
                    .map(|p| p.model.clone()),
            );
        }
    }
    let mut checks = Vec::new();
    let replayed = scan
        .profiles
        .iter()
        .filter(|p| p.harness.compaction_replayed());
    for group in crate::rows::groups(replayed, crate::rows::compaction_owner) {
        let profile = group.lead;
        let in_profile = |profiles: &[String]| group.covers(profiles);
        let history = History::new(scan, &group);
        let History { requests, events } = &history;
        // What each profile's next session runs, whichever model it last used.
        let installs =
            crate::version::installs(&group.members, requests.iter().copied(), &scan.sessions);
        let selected: Vec<&Request> = requests
            .iter()
            .copied()
            .filter(|r| selected_ids.contains(&*r.id))
            .collect();
        let Some(first_selected) = selected.iter().map(|r| r.time).min() else {
            checks.extend(unmeasured(&group, &installs, options.since));
            continue;
        };
        // A selected summary pass alone, such as a checkpoint just inside `--since`, names no
        // model to replay a window for.
        if !selected.iter().any(|r| r.parts.iter().any(is_conversation)) {
            checks.extend(unmeasured(&group, &installs, options.since));
            continue;
        }
        let ttl_results: Vec<&TtlCheck> = options
            .ttls
            .iter()
            .copied()
            .filter(|t| t.base.profiles.contains(&profile.id))
            .collect();
        let ttls = crate::idle::ttls_after(
            PerBucket {
                main: profile.ttl.main.one().value,
                subagent: profile.ttl.subagent.one().value,
            },
            profile,
            &ttl_results,
        );
        let first_boundary = scan
            .events
            .iter()
            .filter(|e| in_profile(&e.profiles) && e.kind == EventKind::Compaction)
            .map(|e| e.time)
            .min();
        let since = options.since.unwrap_or_else(|| {
            ttl_results
                .iter()
                .filter(|t| t.window_basis_kind == WindowBasisKind::TtlTransition)
                .filter_map(|t| t.base.since)
                .fold(
                    first_boundary.map_or(first_selected, |b| first_selected.min(b)),
                    Millis::max,
                )
        });
        let index = WindowEvents::new(events.iter().copied());
        let replayer = Replayer {
            catalog,
            ttls: ReplayTtls {
                main: ttls.main,
                subagent: ttls.subagent,
                unknown: None,
            },
            since,
            cache: &index.cache,
        };
        // The recorded replay, folded as it streams: each part's charges, its model's facts
        // for window candidates, and its cache evidence. Its parts are kept only while a group
        // without a current window may compare against them.
        let mut baseline_totals = Sum::new();
        let mut baseline_summaries = Sum::new();
        let mut observed: IndexMap<Option<Text>, Observed> = IndexMap::default();
        let mut baseline_evidence: Vec<CacheReplayEvidence> = vec![];
        let mut position = 0;
        replayer.recorded(requests.iter().copied(), options.estimates, |mut item| {
            let total = item.components.total();
            baseline_totals.add(&total);
            if item.p.kind.is_compaction() {
                baseline_summaries.add(&total);
            }
            if is_conversation(&item.p) {
                let facts = observed.entry(item.p.model.clone()).or_default();
                facts.last = Some((position, item.request));
                let usage = &item.p.usage;
                facts.input = facts.input.max(usage.input.unwrap_or(0));
                facts.ordinary = match (usage.input, prefix(item.request.harness, usage)) {
                    (Some(input), Some(prefix)) => facts.ordinary.max(input - prefix),
                    _ => facts.ordinary.max(0),
                };
                if let (Some(provider), Some(_)) = (&item.request.provider, &item.p.model) {
                    facts.providers.insert(&**provider);
                }
            }
            if let Some(evidence) = item.evidence.take() {
                baseline_evidence.push(*evidence);
            }
            position += 1;
        });
        // Every model the line's history ran, before the window too: removing an override
        // moves each one's trigger, whether or not its requests are priced here.
        let inventory: IndexSet<Option<Text>> = requests
            .iter()
            .flat_map(|r| r.parts.iter().filter(|p| is_conversation(p)))
            .map(|p| p.model.clone())
            .collect();
        let inputs = history.lockstep_inputs(&selected, since, options.summaries);
        // Totals of totals: Usd sums are exact and first-seen reasons keep their order.
        let recorded_cost = add_costs([&inputs.fixed, &baseline_totals.cost()]);
        let observed_summary_cost = add_costs([&inputs.unmatched, &baseline_summaries.cost()]);
        let calibration = compaction_samples(requests, events, options.summaries);
        // One Antigravity percentage over models of different context windows has no one window
        // for the line to replay, show as current or replace, counting every model the line's
        // history ran, before the window too, since a replacement moves each one's threshold.
        let split = profile.harness == Harness::Antigravity && {
            let mut providers: IndexMap<Option<Text>, IndexSet<&str>> = IndexMap::default();
            for r in requests {
                for p in r.parts.iter().filter(|p| is_conversation(p)) {
                    let entry = providers.entry(p.model.clone()).or_default();
                    if let (Some(provider), Some(_)) = (&r.provider, &p.model) {
                        entry.insert(provider);
                    }
                }
            }
            let windows: HashSet<Option<i64>> = providers
                .iter()
                .map(|(model, providers)| {
                    crate::antigravity::window_control(
                        &profile.compaction,
                        model.as_deref(),
                        providers.iter().copied(),
                        catalog,
                    )
                    .value
                })
                .collect();
            windows.len() > 1
        };
        // One effective key has one aggregate winner, including global/environment controls.
        let mut groups: IndexMap<String, (WindowControl, Vec<Option<Text>>)> = IndexMap::default();
        for (model, facts) in &observed {
            let control = match profile.harness {
                Harness::Codex => window_control(&profile.compaction, None),
                Harness::Claude => window_control(&profile.compaction, model.as_deref()),
                Harness::Antigravity => crate::antigravity::window_control(
                    &profile.compaction,
                    model.as_deref(),
                    facts.providers.iter().copied(),
                    catalog,
                ),
                Harness::OpenCode => unreachable!("OpenCode's compaction is not replayed"),
            };
            let (owned, models) = groups
                .entry(control.owner.clone())
                .or_insert_with(|| (control.clone(), vec![]));
            if split && owned.comparison_unknown.is_none() {
                *owned = WindowControl {
                    value: None,
                    comparison_unknown: Some(format!(
                        "{} sets a different window on each model this line's history ran",
                        owned.owner
                    )),
                    ..profile.compaction.default.clone()
                };
            }
            models.push(model.clone());
        }
        let predecessors: HashSet<&str> = baseline_evidence
            .iter()
            .flat_map(|e| &e.predecessors)
            .map(|p| &*p.request)
            .collect();
        let antigravity = profile.harness == Harness::Antigravity;
        let survives = if antigravity {
            fresh_survival(requests, &calibration)
        } else {
            vec![]
        };
        let window_options = WindowOptions {
            events: &index,
            estimates: options.estimates,
            catalog,
            samples: &calibration,
            since,
            ttls: ttls.clone(),
            fresh: Fresh {
                survives: &survives,
                hits: true,
            },
        };
        // Antigravity replays each window again with every recorded hit past that gap as a
        // miss; others replay once.
        let missed = antigravity.then(|| WindowOptions {
            fresh: Fresh {
                survives: &survives,
                hits: false,
            },
            ..window_options.clone()
        });
        // A recorded project whose override differs from the home's compacts its sessions
        // elsewhere than the home's controls say, so their comparison is unknown.
        let claude_profile = profile.harness == Harness::Claude;
        let home = profile
            .compaction
            .percent
            .as_ref()
            .map(|p| p.value.map(f64::to_bits));
        let diverged = group
            .members
            .iter()
            .flat_map(|m| m.idle_directories.iter().flatten())
            .filter_map(|(_, idle)| idle.compaction.as_ref())
            .any(|c| c.percent.as_ref().map(|p| p.value.map(f64::to_bits)) != home);
        for (control, models) in groups.values() {
            let owned;
            let control = if claude_profile && diverged && control.comparison_unknown.is_none() {
                owned = WindowControl {
                    comparison_unknown: Some(format!(
                        "a recorded project sets {PERCENT_KEY} differently from the home, so its sessions compact elsewhere than this window says"
                    )),
                    ..control.clone()
                };
                &owned
            } else {
                control
            };
            let model = match models.as_slice() {
                [only] => only.clone(),
                _ => None,
            };
            // Conversation parts of an unrecorded model count toward every group.
            let relevant: Vec<(&Option<Text>, &Observed)> = observed
                .iter()
                .filter(|(m, _)| m.is_none() || models.contains(m))
                .collect();
            if relevant.iter().all(|(_, facts)| facts.last.is_none()) {
                continue;
            }
            let claude = profile.harness == Harness::Claude;
            let minimum = if claude { CLAUDE_WINDOW_MINIMUM } else { 1 };
            let ceiling = control
                .value
                .unwrap_or_else(|| relevant.iter().fold(0, |n, (_, f)| n.max(f.input)));
            let mut candidates: BTreeSet<i64> = BTreeSet::new();
            if claude {
                candidates.insert(minimum);
            }
            // Economic discontinuities and measured replacement geometry form a small,
            // evidence-derived family instead of one replay per distinct request size.
            for (model, facts) in &relevant {
                if let Some(model) = model {
                    for provider in &facts.providers {
                        // Catalog sizes are whole token counts; a fraction would compare like its floor.
                        candidates.extend(catalog.tier_sizes(provider, model).map(|s| s as i64));
                    }
                }
            }
            let mut geometries: IndexMap<_, Vec<i64>> = IndexMap::default();
            for sample in calibration
                .samples
                .iter()
                .filter(|s| models.contains(&s.p.model))
            {
                let key = (
                    sample.request.provider.as_deref(),
                    sample.p.model.as_deref(),
                    sample.request.agent,
                    sample.p.tier.as_deref(),
                    sample.p.speed.as_deref(),
                    sample.p.geo.as_deref(),
                );
                geometries.entry(key).or_default().push(sample.prefix);
            }
            let ordinary = relevant.iter().fold(0, |n, (_, f)| n.max(f.ordinary));
            let mut resumed_floor = None;
            for sizes in geometries.into_values() {
                let window = median(sizes) + ordinary;
                candidates.insert(window);
                if window < ceiling {
                    resumed_floor = resumed_floor.max(Some(window));
                }
            }
            if let Some(value) = control.value {
                candidates.insert(value);
            }
            // Flat prices give no breakpoint to probe. Space probes across the range of
            // observed inputs in the gap above the resumed windows.
            if let (Some(current), Some(resumed)) = (control.value, resumed_floor)
                && control.comparison_unknown.is_none()
                && relevant.iter().all(|(model, facts)| {
                    model.as_deref().is_some_and(|model| {
                        !facts.providers.is_empty()
                            && facts.providers.iter().all(|p| catalog.untiered(p, model))
                    })
                })
            {
                let floor = resumed.max(minimum);
                let range = selected
                    .iter()
                    .filter(|r| r.time >= since)
                    .flat_map(|r| &r.parts)
                    .filter(|p| is_message(p) && models.contains(&p.model))
                    .filter_map(|p| p.usage.input)
                    .filter(|&n| {
                        n > floor && n < current && (!claude || n <= CLAUDE_WINDOW_MAXIMUM)
                    })
                    .map(|n| (n, n))
                    .reduce(|(low, high), (n, _)| (low.min(n), high.max(n)));
                if let Some((low, high)) = range
                    && low < high
                {
                    let middle = low.midpoint(high);
                    candidates.extend([low.midpoint(middle), middle, middle.midpoint(high)]);
                }
            }
            let windows: Vec<i64> = candidates
                .into_iter()
                .filter(|&n| {
                    n >= minimum && n <= ceiling && (!claude || n <= CLAUDE_WINDOW_MAXIMUM)
                })
                .collect();
            // `vibes`' cap is priced for its card where the window is above it, but it is no
            // candidate here: the line's verdict stays the best of the evidence's windows.
            let cap = crate::vibes::window_cap(profile.harness);
            let priced_cap =
                cap.filter(|cap| !windows.contains(cap) && control.value.is_some_and(|v| v > *cap));
            let values: Vec<i64> = windows.iter().copied().chain(priced_cap).collect();
            let skipped = skipped_lines(scan, &group.ids);
            let lockstep = Lockstep {
                requests,
                inputs: &inputs,
                catalog,
                unknown: control.comparison_unknown.as_deref(),
                skipped,
            };
            // `current` models the current value's stream and `candidate` every other's.
            let run = |current: &WindowOptions, candidate: &WindowOptions| {
                lockstep.runs(
                    control.value,
                    &values,
                    |window, scenario| {
                        Stream::new(
                            Simulator::new(
                                &[],
                                Some(options.estimates),
                                Pass {
                                    trigger: Trigger::Window { window, models },
                                    larger: scenario == 1,
                                    cold: scenario == 2,
                                },
                                if Some(window) == control.value {
                                    current
                                } else {
                                    candidate
                                },
                            ),
                            PartReplay::new(
                                [&index.cache],
                                &replayer.options(&inputs.no_estimates),
                            ),
                        )
                    },
                    || PartReplay::new([&index.cache], &replayer.options(options.estimates)),
                )
            };
            // Antigravity's least saving has the current value keep every uncertain hit and
            // each candidate lose it; its most saving, the reverse.
            let (runs, current_cost) = match &missed {
                Some(missed) => run(&window_options, missed),
                None => run(&window_options, &window_options),
            };
            let runs = match &missed {
                Some(missed) => agree(runs, run(missed, &window_options).0),
                None => runs,
            };
            let baseline_cost = current_cost.unwrap_or_else(|| recorded_cost.clone());
            let mut signs: Vec<Signs> = runs[0].iter().map(|r| r.signs).collect();
            let old: Vec<bool> = runs[0].iter().map(|r| r.old).collect();
            let mut scenarios = scenarios(&values, runs);
            signs.truncate(windows.len());
            let capped_scenario = scenarios.split_off(windows.len()).pop();
            let priced: Vec<&WindowScenario> = scenarios
                .iter()
                .filter(|s| s.savings_usd.is_some())
                .collect();
            let mut best: Option<&WindowScenario> = None;
            for &s in &priced {
                let better = match best {
                    None => true,
                    Some(best) => {
                        s.savings_usd > best.savings_usd
                            || (s.savings_usd == best.savings_usd
                                && Some(s.window) == control.value)
                    }
                };
                if better {
                    best = Some(s);
                }
            }
            let winning = best.filter(|b| b.savings_usd.is_some_and(|s| s > 0.0));
            let conditional = scenarios.iter().any(|s| {
                tier_sensitive(&s.baseline_comparison_cost) || tier_sensitive(&s.comparison_cost)
            });
            let assumes_standard = |s: &WindowScenario| {
                standard_assumed(&s.baseline_comparison_cost)
                    || standard_assumed(&s.comparison_cost)
            };
            // Priced at an assumed tier, a verdict holds only when no tier could reverse it.
            let settled = !conditional
                || match winning {
                    Some(w) => scenarios
                        .iter()
                        .zip(&signs)
                        .any(|(s, signs)| s.window == w.window && signs.never_loses()),
                    None => signs.iter().all(Signs::never_saves),
                };
            let recommended = winning
                .map(|w| w.window)
                .or(if priced.len() == scenarios.len() {
                    control.value
                } else {
                    None
                })
                .filter(|_| settled);
            let gate = window_gate(profile, control, &installs);
            let supported = gate.held.is_none();
            // A request the change affects that ran an agy the override may not have reached
            // leaves the replay unshown for it.
            let cap_stale = antigravity
                && cap
                    .and_then(|cap| values.iter().position(|&v| v == cap))
                    .is_some_and(|i| old[i]);
            let stale = antigravity
                && recommended
                    .and_then(|r| values.iter().position(|&v| v == r))
                    .is_some_and(|i| old[i]);
            let window_key = match profile.harness {
                Harness::Claude => "autoCompactWindow",
                Harness::Antigravity => crate::antigravity::OVERRIDE,
                _ => "model_auto_compact_token_limit",
            };
            let historical_conflict = events.iter().any(|e| {
                e.kind == EventKind::Settings
                    && e.time >= since
                    && matches!(e.settings.get(window_key), Some(Scalar::Number(n))
                        if control.setting.or(control.value).is_none_or(|v| *n != v as f64))
                    && (e.model.is_none()
                        || models.iter().any(|m| m.as_deref() == e.model.as_deref()))
            });
            // What moving the window to `target` must also change, when the percentage
            // override lowers it: for the recommendation, and for `vibes`' cap.
            let plan = |target: Option<i64>| {
                let percent = profile.compaction.percent.as_ref().filter(|_| claude)?;
                let target = target.filter(|t| Some(*t) != control.value)?;
                let outside: Vec<&Profile> = scan
                    .profiles
                    .iter()
                    .filter(|p| !group.ids.contains(&p.id))
                    .collect();
                Some(reowned(
                    &group.members,
                    &outside,
                    &ran,
                    percent,
                    target,
                    models,
                    inventory.iter(),
                ))
            };
            let reowned = plan(recommended);
            let capped = plan(cap.filter(|&cap| control.value.is_none_or(|v| v > cap)));
            let unpinned = reowned.as_ref().filter(|r| !r.unkept.is_empty()).map(|r| {
                format!(
                    "changing this window removes {PERCENT_KEY}, and {}",
                    r.unkept.join("; ")
                )
            });
            let unlocked = control.applicable
                && (!claude || !models.contains(&None))
                && unpinned.is_none()
                && !stale;
            let applicable = unlocked && supported;
            let unsettable = if !control.applicable {
                Some(control.reason.clone())
            } else if let Some(upgrade) = &gate.held {
                Some(upgrade.why(WINDOW_CONTROL))
            } else if claude && models.contains(&None) {
                Some("requests with no recorded model ran on this line, and no setting is known to hold their window".into())
            } else if stale {
                Some(crate::antigravity::STALE.into())
            } else {
                None
            };
            // Advice names only the install an upgrade reaches, and none while an SDK app on the
            // same file is also too old.
            let upgrade = gate.advice.filter(|_| unlocked);
            let profiles: IndexSet<&String> =
                selected.iter().flat_map(|r| r.profiles.iter()).collect();
            let savings = winning
                .and_then(|w| w.savings_usd)
                .or(recommended.map(|_| 0.0))
                .filter(|_| settled);
            let margin = winning.and_then(|w| w.margin).filter(|_| settled);
            let mut uncertainty: IndexSet<String> = [
                "compaction loses detail; re-reading files, repeated tool calls or changed reasoning may erase savings; that work is unmeasured, not priced at zero",
                "observed boundary timestamps, precomputed flags and durations do not prove summary generation time or idle attribution; unlogged/discarded summaries remain unknown",
                "compaction trigger timing and replacement-prefix identity are estimated from token counts, not observed counterfactual behavior; no samples means affected candidates remain unpriced",
            ]
            .map(String::from)
            .into_iter()
            .collect();
            if !settled {
                uncertainty.insert(TIER_SENSITIVITY.into());
            }
            if scenarios
                .iter()
                .chain(&capped_scenario)
                .any(assumes_standard)
            {
                uncertainty.insert(STANDARD_ASSUMED.into());
            }
            if !control.applicable {
                uncertainty.insert(control.reason.clone());
            }
            uncertainty.extend(unpinned);
            if stale {
                uncertainty.insert(crate::antigravity::STALE.into());
            }
            if let Some(held) = &gate.held {
                uncertainty.insert(unsupported(held));
            }
            if historical_conflict {
                uncertainty.insert(
                    "historical recorded limits differ from current files; this replay applies current controls rather than inferring historical ownership".into(),
                );
            }
            if profiles.iter().any(|p| !group.ids.contains(p)) {
                uncertainty.insert("shared history has ambiguous profile attribution".into());
            }
            for s in &scenarios {
                uncertainty.extend(s.comparison_cost.unknown.iter().cloned());
                uncertainty.extend(s.cost.unknown.iter().cloned());
            }
            for issue in selected.iter().flat_map(|r| &r.issues) {
                if !uncertainty.contains(&**issue) {
                    uncertainty.insert(issue.to_string());
                }
            }
            let coverage = winning
                .or_else(|| scenarios.iter().find(|s| Some(s.window) == control.value))
                .map(|s| s.coverage);
            checks.push(CompactionCheck {
                base: CheckBase {
                    profile: profile.id.clone(),
                    profiles: group.ids.clone(),
                    history_profiles: profiles.into_iter().cloned().collect(),
                    evidence: if recommended.is_none() {
                        Evidence::Unknown
                    } else {
                        Evidence::Estimated
                    },
                    action: match recommended {
                        Some(r) if applicable && Some(r) == control.value => Action::Keep,
                        Some(_) if applicable => Action::Change,
                        _ => Action::Advisory,
                    },
                    current: control.value,
                    recommended,
                    owner: control.owner.clone(),
                    since: Some(since),
                    until: Some(now),
                    window_basis: if options.since.is_some() {
                        "explicit --since; current controls applied to history"
                    } else {
                        "available selected history after the TTL comparison windows; current controls applied to history"
                    }
                    .into(),
                    baseline: if control.value.is_none() {
                        "recorded requests after available Claude TTL recommendations (otherwise current controls); current window unknown, advisory comparison only"
                    } else {
                        "current window applied to recorded requests after available Claude TTL recommendations (otherwise current controls); observed summaries retained once; savings are incremental and checks must not be summed"
                    }
                    .into(),
                    requests: selected.iter().filter(|r| r.time >= since).count() as u64,
                    coverage,
                    savings_usd: savings,
                    margin,
                    monthly_savings_usd: savings
                        .filter(|_| now > since)
                        .map(|s| crate::report::monthly(s, Some(since), Some(now))),
                    break_even: savings.filter(|&s| s > 0.0).map(|s| {
                        format!(
                            "${s:.4} of additional re-read or changed-work cost erases the modeled saving over this window"
                        )
                    }),
                    assumptions: vec![
                        control.reason.clone(),
                        "candidate windows use the current limit, provider minimum, catalog tier boundaries, and median resumed-prefix sizes plus ordinary input; settings covering only untiered prices also sample up to three points across the recorded inputs above the resumed windows and below the current limit; one aggregate winner is chosen for each owning setting".into(),
                        "only earlier compactions are modeled; every observed compaction is retained once even if an earlier pass might replace it; higher windows cannot reconstruct details already lost".into(),
                        "extra summaries read the whole modeled context at ordinary input rates; output and resumed prefix use cohort medians from linked billed summaries and first subsequent requests; first resumed prefix is cold and charged in that request, never added twice".into(),
                        "first post-boundary prefix includes fixed instructions and retained/new context, not just summary output; counts do not establish content identity; summaries may use the recorded summary model rather than the conversation model".into(),
                        "ordinary requests, outputs, tools and incremental growth are held fixed until each observed boundary; proportional quality or behavioral improvements are not assumed".into(),
                        "available TTL recommendations form the baseline; where no priced TTL recommendation exists, the current explicit control is used and unknown affected TTL charges remain unpriced".into(),
                        "unknown unchanged costs cancel only in the comparison; full totals remain unknown; affected context tiers reprice the entire request including output".into(),
                        "changed prefixes are fully reused only within the chosen Claude lifetime or the documented default 30m billed Codex lifetime, with stable prefix identity assumed; expiry makes the new prefix cold and cannot inherit external warming of the old transcript".into(),
                        "cold-summary sensitivity charges 1h Claude writes or 12h billed Codex writes; larger-summary sensitivity uses observed cohort maxima; neither sensitivity vetoes the aggregate estimate".into(),
                        "shared history is conditional for this current profile; model/check scenarios overlap and their savings must not be added".into(),
                    ]
                    .into_iter()
                    .chain((conditional && recommended.is_some()).then(|| TIER_SIGNS.into()))
                    .chain(
                        (recommended.is_some() && winning.is_some_and(assumes_standard))
                            .then(|| STANDARD_ASSUMED.into()),
                    )
                    .chain(antigravity.then(|| fresh_assumption(&survives)))
                    .collect(),
                    uncertainty: uncertainty.into_iter().collect(),
                    sources: if antigravity { &AGY_SOURCES[..] } else { &SOURCES[..] }
                        .iter()
                        .chain(&PRICE_SOURCES)
                        .map(|s| s.to_string())
                        .collect(),
                    upgrade,
                },
                bucket: "all",
                model,
                models: models.clone(),
                unset: control.unset && control.value.is_some(),
                setting: control.setting,
                baseline_cost: baseline_cost.clone(),
                observed_summary_cost: observed_summary_cost.clone(),
                ttls: ttls.clone(),
                scenarios,
                cap: capped_scenario,
                usage_estimates: requests
                    .iter()
                    .filter(|r| r.time >= since || predecessors.contains(&*r.id))
                    .filter_map(|r| options.estimates.get(&r.id).cloned())
                    .collect(),
                cache_evidence: baseline_evidence.clone(),
                reowned,
                capped,
                unsettable,
                cap_stale,
            });
        }
    }
    checks
}

/// Each window that is set, with no selected request to replay it against. Claude's window is
/// per model and no request names one, so each setting in force gets its own line: the
/// top-level window and every `modelSettings` row, or the override above them. Codex has no rows.
/// Antigravity's override has a line whenever it is set, even to a percentage or a value with
/// no token count.
fn unmeasured(
    group: &crate::rows::Group<'_>,
    installs: &[crate::version::Install<'_>],
    since: Option<Millis>,
) -> Vec<CompactionCheck> {
    let profile = group.lead;
    let compaction = &profile.compaction;
    // A row that names no window resolves to the setting above it, which has its own line.
    let mut lines: IndexMap<&str, (Option<&str>, Option<i64>, &WindowControl)> =
        IndexMap::default();
    let rows = compaction.models.iter().map(|(m, c)| (Some(m.as_str()), c));
    let antigravity = profile.harness == Harness::Antigravity;
    for (model, control) in std::iter::once((None, &compaction.default)).chain(rows) {
        if !control.unset && (antigravity || control.value.is_some()) {
            lines
                .entry(&control.owner)
                .or_insert((model, control.value, control));
        }
    }
    // Settings an override such as `CLAUDE_CODE_AUTO_COMPACT_WINDOW` outranks, which would
    // otherwise read as set.
    let outranked: Vec<String> = compaction
        .layers
        .iter()
        .flat_map(|l| l.windows())
        .filter(|owner| !lines.contains_key(owner.as_str()))
        .collect();
    let percent = compaction.percent.as_ref().map(|p| {
        let owner = p.owner();
        match p.value {
            Some(value) => format!(
                "{owner} sets {PERCENT_KEY}={value}, so each model compacts below this window: at {value}% of it where it is under the model's context window, else at Claude Code's undocumented default percentage"
            ),
            None => format!(
                "{owner} is not a percentage Claude Code documents, so where each model compacts under this window is unresolved"
            ),
        }
    });
    lines
        .into_values()
        .map(|(model, value, control)| {
            let mut base = CheckBase::unmeasured(group, value, control.owner.clone(), since);
            let sources: &[&str] = if profile.harness == Harness::Antigravity {
                &AGY_SOURCES
            } else {
                &SOURCES
            };
            base.sources = sources.iter().map(|s| s.to_string()).collect();
            let overrides = matches!(
                locate(&control.owner),
                Some((Source::Instance { .. }, _) | (_, Setting::Env(_)))
            );
            if overrides && !outranked.is_empty() {
                base.uncertainty.push(format!(
                    "{} outranks {}, so none of them applies",
                    control.owner,
                    outranked.join(", ")
                ));
            }
            base.uncertainty.extend(percent.clone());
            if !control.applicable || value.is_none() {
                base.uncertainty.push(control.reason.clone());
            }
            // With nothing in the window to replay, the whole history still shows which
            // installs read the window, as the measured line's gate reads it. A profile with
            // no recorded session has no version to say it waits on, unless, as agy's, its newest
            // run logged one.
            let logged = profile
                .compaction
                .antigravity
                .as_ref()
                .is_some_and(|a| a.newest.is_some());
            let gate = if installs.is_empty() && !logged {
                crate::version::Gate::default()
            } else {
                window_gate(profile, control, installs)
            };
            if let Some(held) = &gate.held {
                base.uncertainty.push(unsupported(held));
            }
            let unsettable = if !control.applicable {
                Some(control.reason.clone())
            } else {
                gate.held.as_ref().map(|held| held.why(WINDOW_CONTROL))
            };
            base.upgrade = gate.advice.filter(|_| control.applicable);
            CompactionCheck {
                base,
                bucket: "all",
                model: model.map(Text::from),
                models: model.map(|m| vec![Some(Text::from(m))]).unwrap_or_default(),
                unset: false,
                setting: control.setting,
                baseline_cost: Cost::default(),
                observed_summary_cost: Cost::default(),
                ttls: PerBucket {
                    main: None,
                    subagent: None,
                },
                scenarios: vec![],
                cap: None,
                usage_estimates: vec![],
                cache_evidence: vec![],
                reowned: None,
                capped: None,
                unsettable,
                cap_stale: false,
            }
        })
        .collect()
}

/// What a window change under `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` must also change so one
/// setting owns each trigger: every setting of the variable comes out, in the home and in each
/// recorded project of every profile on the line. When other models run, the target goes in its
/// own row, every setting of `CLAUDE_CODE_AUTO_COMPACT_WINDOW` comes out, since it outranks every
/// row, and every other model the line ran keeps its current trigger in its own row.
///
/// The change is then checked, not argued: every scope that reads a changed setting, on this
/// line or another, resolves again with the changes applied, and each model must land on its
/// target or keep its trigger. Each that does not is `unkept`.
fn reowned<'m>(
    members: &[&Profile],
    outside: &[&Profile],
    ran: &HashMap<&str, IndexSet<Option<Text>>>,
    percent: &PercentOverride,
    target: i64,
    group: &[Option<Text>],
    line: impl Iterator<Item = &'m Option<Text>>,
) -> Reowned {
    let home = &members[0];
    let compaction = &home.compaction;
    fn scopes(member: &Profile) -> impl Iterator<Item = (Option<&str>, &CompactionControls)> {
        let directories = member.idle_directories.iter().flatten();
        std::iter::once((None, &member.compaction)).chain(
            directories
                .filter_map(|(cwd, idle)| Some((Some(cwd.as_str()), idle.compaction.as_ref()?))),
        )
    }
    // Every scope a lifted variable is set in, home and recorded projects alike, since a copy
    // left in any of them takes over.
    let every = |of: fn(&PercentOverride) -> &Vec<String>| {
        let mut all: Vec<String> = of(percent).clone();
        for member in members {
            for owner in scopes(member).flat_map(|(_, c)| c.percent.iter().flat_map(of)) {
                if !all.contains(owner) {
                    all.push(owner.clone());
                }
            }
        }
        all
    };
    let mut unkept = vec![];
    let line: Vec<&Option<Text>> = line.collect();
    if line.iter().any(|m| m.is_none()) {
        unkept.push(
            "requests with no recorded model ran on this line, and their trigger cannot be pinned"
                .to_string(),
        );
    }
    let targets: Vec<&str> = group.iter().flatten().map(|m| &**m).collect();
    let others: Vec<&str> = line
        .iter()
        .copied()
        .flatten()
        .map(|m| &**m)
        .filter(|m| !targets.contains(m))
        .collect();
    let mut changes: Vec<Change> = vec![];
    let mut push =
        |unkept: &mut Vec<String>, owner: &str, value: Option<i64>| match crate::controls::locate(
            owner,
        ) {
            Some((source, setting)) => {
                let change = Change {
                    source,
                    setting,
                    value,
                };
                if !changes.contains(&change) {
                    changes.push(change);
                }
            }
            None => unkept.push(format!("no change can be made to {}", owner_setting(owner))),
        };
    let file = &home.settings_file;
    // The row a model reads: its own when one exists, such as an exact dated row, else the one
    // its window's owner names, else its undated ID's.
    let row = |model: &str| {
        let key = if compaction.models.contains_key(model) {
            Text::from(model)
        } else {
            row_key(&window_control(compaction, Some(model)).owner, model)
        };
        format!("{file}:modelSettings.{key}.autoCompactWindow")
    };
    if others.is_empty() {
        // Alone on its line, the target's window goes where its owner holds it.
        for model in &targets {
            let owner = window_control(compaction, Some(model)).owner;
            push(&mut unkept, &owner, Some(target));
        }
    } else {
        for model in &targets {
            push(&mut unkept, &row(model), Some(target));
        }
        for owner in every(|p| &p.windows) {
            push(&mut unkept, &owner, None);
        }
        for model in &others {
            // A trigger no window setting can name cannot be kept without the override, which
            // the check below reports.
            if let Some(trigger) = window_control(compaction, Some(model))
                .value
                .filter(|t| (CLAUDE_WINDOW_MINIMUM..=CLAUDE_WINDOW_MAXIMUM).contains(t))
            {
                push(&mut unkept, &row(model), Some(trigger));
            }
        }
    }
    for owner in every(|p| &p.owners) {
        push(&mut unkept, &owner, None);
    }
    // Resolve every scope that reads a changed setting again, and compare each model there.
    let mut missed: IndexMap<String, Vec<String>> = IndexMap::default();
    let checked = members
        .iter()
        .map(|m| (true, *m))
        .chain(outside.iter().map(|o| (false, *o)));
    for (member, profile) in checked {
        for (cwd, before) in scopes(profile) {
            let Some(after) = crate::controls::reresolve(before, &changes) else {
                continue;
            };
            let place = match (member, cwd) {
                (true, None) => String::new(),
                (true, Some(cwd)) => format!(" in {cwd}"),
                (false, None) => format!(" on {}", profile.id),
                (false, Some(cwd)) => format!(" on {} in {cwd}", profile.id),
            };
            let Ok(after) = after else {
                unkept.push(format!("the changed settings{place} do not resolve"));
                continue;
            };
            // Each model as recorded; a line keeps the models its own history ran.
            let models: IndexSet<&str> = if member {
                line.iter().copied().flatten().map(|m| &**m).collect()
            } else {
                let recorded = ran.get(profile.id.as_str());
                if recorded.is_some_and(|r| r.contains(&None)) {
                    unkept.push(format!(
                        "requests with no recorded model ran{place}, and their trigger cannot be checked"
                    ));
                }
                recorded
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|m| &**m)
                    .collect()
            };
            for model in models {
                let current = window_control(before, Some(model));
                // A scope whose trigger is unresolved, such as a T3 instance whose environment
                // is, cannot show it kept; projects that differ only in TTL still know it.
                if let Some(reason) = current
                    .comparison_unknown
                    .as_ref()
                    .filter(|r| *r != crate::discovery::TTL_PROJECTS_DIFFER)
                {
                    missed
                        .entry(model.to_string())
                        .or_default()
                        .push(format!("its trigger{place} is unknown: {reason}"));
                    continue;
                }
                let now = current.value;
                let then = window_control(&after, Some(model)).value;
                let wanted = if member && targets.contains(&model) {
                    Some(target)
                } else {
                    now
                };
                let trigger =
                    |t: Option<i64>| t.map_or("an unresolved trigger".into(), |t| t.to_string());
                if wanted.is_none() {
                    missed
                        .entry(model.to_string())
                        .or_default()
                        .push(format!("its trigger{place} is unresolved now"));
                } else if then != wanted {
                    missed.entry(model.to_string()).or_default().push(format!(
                        "it would compact at {}{place} instead of {}",
                        trigger(then),
                        trigger(wanted)
                    ));
                }
            }
        }
    }
    for (model, why) in missed {
        unkept.push(format!(
            "the change does not keep {model}: {}",
            why.join(", ")
        ));
    }
    Reowned { changes, unkept }
}

/// The `modelSettings` key that holds a model's window: the row its owner names, such as an
/// exact dated ID, else the undated ID, which every dated release of a Claude model reads.
fn row_key(owner: &str, model: &str) -> Text {
    owner_setting(owner)
        .split_once(":modelSettings.")
        .and_then(|(_, rest)| rest.strip_suffix(".autoCompactWindow"))
        .map_or_else(
            || Text::from(strip_dated(model, 8).unwrap_or(model)),
            Text::from,
        )
}

/// Unreadable lines in the transcripts of these profiles; each could have been a request.
pub fn skipped_lines(scan: &Scan, profiles: &[String]) -> u64 {
    scan.snapshots
        .iter()
        .filter(|s| s.profiles.iter().any(|p| profiles.contains(p)))
        .map(|s| s.skipped_lines)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::{CompactionSources, Env, compaction_controls};
    use crate::estimates::estimate_usage;
    use crate::model::{
        Api, Attempt, CacheContext, CompactionControls, ExposureScan, IdleAttribution, Location,
        PerTtl, Pricing, Profile, RequestMeta, ScanCoverage, Snapshot, TtlControl,
    };
    use crate::prices::price_request;
    use crate::safe::identity;
    use crate::test_support::{ClaudeUsage, claude_usage, make_request, prices};
    use serde_json::{Map, Value, json};

    const NOW: Millis = 18_000_000;
    const HOUR: Millis = 3_600_000;

    #[test]
    fn equal_usage_with_unknown_cache_on_one_side_still_pairs() {
        let catalog = prices();
        let request = make_request();
        let p = request.parts[0].clone();
        let part = |cache_unknown| ReplayedPart {
            request: &request,
            part: 0,
            p: p.clone(),
            selected: true,
            components: crate::scenarios::replayed_components(
                &catalog,
                &request,
                &p,
                cache_unknown,
            ),
            cache_unknown,
            evidence: None,
        };
        let compare = |original: &ReplayedPart, item: &ReplayedPart| {
            let mut candidate = Candidate {
                stream: None,
                baseline: Sum::new(),
                alternative: Sum::new(),
                pairs: Pairs::default(),
                savings: TierSavings::default(),
                cache_evidence: vec![],
            };
            candidate.compare(&catalog, original, item, false, false);
            (candidate.pairs.savings(0), candidate.alternative.cost())
        };
        let (known, unknown) = (part(None), part(Some("no anchor")));
        assert_eq!(compare(&known, &known).0.total, 0);
        let (savings, alternative) = compare(&known, &unknown);
        assert_eq!((savings.total, savings.priced), (1, 0));
        assert_eq!(alternative.unknown, vec!["no anchor".to_string()]);
    }

    fn controls(harness: Harness, user: Value, env: &Env, file: &str) -> CompactionControls {
        let user = user.as_object().cloned().unwrap_or_default();
        compaction_controls(&CompactionSources {
            harness,
            user: &user,
            managed: &Map::new(),
            env,
            file,
            managed_file: "managed.json",
            scopes: None,
        })
        .unwrap()
    }

    fn ttl(value: Ttl, owner: &str) -> TtlControl {
        TtlControl {
            value: Some(value),
            owner: owner.into(),
            reason: "current explicit setting".into(),
            varies: false,
        }
    }

    fn usage(write: i64, read: i64, output: i64, ttl: Ttl, input: i64) -> Usage {
        claude_usage(ClaudeUsage {
            write,
            read,
            output,
            ttl,
            input,
        })
    }

    fn writes(write: i64) -> Usage {
        usage(write, 0, 10, Ttl::FiveMinutes, 0)
    }

    fn at(id: &str, session: &str, time: Millis) -> Request {
        {
            let mut built = Request {
                id: id.into(),
                time,
                end_time: time,
                ..make_request()
            };
            built.session = session.into();
            built
        }
    }

    fn boundary() -> StructuralEvent {
        let location = Location {
            file: "synthetic".into(),
            line: 1,
        };
        StructuralEvent {
            id: "sample-boundary".into(),
            origins: vec![Origin {
                session: "sample".into(),
                location: location.clone(),
            }]
            .into(),
            time: 0,
            kind: EventKind::Compaction,
            location,
            request: Some("sample-resume".into()),
            tool_id: None,
            settings: Default::default(),
            idle_attribution: IdleAttribution::Unknown,
            shell: None,
            file: None,
            bytes: None,
            meta: crate::model::EventMeta {
                harness: Harness::Claude,
                session: "sample".into(),
                profiles: vec!["profile".into()].into(),
                model: Some("claude-opus-5-5".into()),
                version: Some("2.1.314".into()),
                client: Some("sdk-ts".into()),
                cwd: None,
                trigger: Some("auto".into()),
                pre_tokens: Some(300000),
                post_tokens: Some(2000),
                usable_window: None,
                tool: None,
                t3: None,
                thread: None,
                pricing: Some(std::sync::Arc::new(Pricing {
                    provider: Some("anthropic".into()),
                    model: Some("claude-opus-5-5".into()),
                    tier: Some("standard".into()),
                    speed: Some("standard".into()),
                    geo: Some("global".into()),
                })),
            }
            .into(),
        }
    }

    /// One measured compaction calibrates `count` hourly 150k-token requests under a 400k window.
    fn data(count: i64) -> Scan {
        let profile = Profile {
            agents: Default::default(),
            instruction_budget_file: None,
            instruction_budget_unresolved: None,
            outranking_files: vec![],
            unreadable_project_files: vec![],
            ttl_directories: IndexMap::default(),
            claude_config: None,
            updater: None,
            codex_system_config: None,
            switched_off: vec![],
            pretended_on: vec![],
            policy_off: vec![],
            cache_stack: None,
            id: "profile".into(),
            harness: Harness::Claude,
            root: "synthetic".into(),
            aliases: vec!["synthetic".into()],
            histories: vec![],
            settings_file: "synthetic/settings.json".into(),
            ttl: PerBucket {
                main: ttl(Ttl::FiveMinutes, "settings.json:promptCacheTtl"),
                subagent: ttl(Ttl::FiveMinutes, "settings.json:subagentPromptCacheTtl"),
            },
            provider: Some("anthropic".into()),
            billing: None,
            settings: IndexMap::default(),
            mcp_servers: vec![],
            compaction: controls(
                Harness::Claude,
                json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}}}),
                &Env::default(),
                "settings.json",
            ),
            idle: None,
            speed: None,
            bash: None,
            retention: None,
            turn_end: None,
            effort: None,
            advisor: None,
            allowlist: None,
            project_files: vec![],
            speed_directories: None,
            idle_directories: None,
            background: vec![],
            background_directories: IndexMap::default(),
            background_requests: IndexMap::default(),
            memory: None,
            inbound: None,
            plugins: None,
            skill: None,
            t3: None,
        };
        let mut first = at("sample-resume", "sample", 1000);
        first.parts[0].usage = writes(20000);
        first.parts.push(BillingPart {
            kind: PartKind::Compaction,
            usage: usage(0, 0, 2000, Ttl::FiveMinutes, 300000),
            ..first.parts[0].clone()
        });
        let mut requests = vec![first];
        for i in 0..count {
            let mut r = at(&format!("large-{i}"), "session", HOUR * (i + 1));
            r.parts[0].usage = writes(150000);
            requests.push(r);
        }
        // Coverage and snapshot times are fixed because the text report prints them.
        let n = requests.len() as u64;
        Scan {
            subagents: vec![],
            t3: vec![],
            sessions: Default::default(),
            defaults: false,
            snapshot_started_at: crate::safe::iso(0),
            snapshot_finished_at: crate::safe::iso(0),
            since: None,
            roots: vec![],
            profiles: vec![profile],
            snapshots: vec![],
            requests,
            events: vec![boundary()],
            exposure: ExposureScan::default(),
            cache_context: CacheContext::default(),
            coverage: ScanCoverage {
                requests: n,
                source_known: n,
                tier_known: n,
                ..ScanCoverage::default()
            },
        }
    }

    /// The replay's summary charges for explicit links and Claude proxies, which these scans use.
    fn charges(scan: &Scan, catalog: &Catalog) -> Vec<CompactionCharge> {
        let mut result = vec![];
        for e in scan
            .events
            .iter()
            .filter(|e| e.kind == EventKind::Compaction)
        {
            let linked = e
                .request
                .as_ref()
                .and_then(|id| scan.requests.iter().find(|r| &r.id == id));
            if let Some(linked) = linked {
                let costs: Vec<Cost> = linked
                    .parts
                    .iter()
                    .filter(|p| p.kind == PartKind::Compaction)
                    .map(|p| price_part(catalog, linked, p))
                    .collect();
                result.push(CompactionCharge {
                    event: e.id.clone(),
                    request: Some(linked.id.clone()),
                    evidence: Evidence::Measured,
                    cost: add_costs(&costs),
                    ttl_cost: PerTtl {
                        five_minutes: zero_cost(),
                        one_hour: zero_cost(),
                    },
                    assumptions: vec![],
                });
                continue;
            }
            let pricing = Pricing::clone(e.pricing.as_ref().unwrap());
            let proxy = Request {
                evidence: RequestEvidence::Estimated,
                id: identity(&e.id.to_string()).into(),
                time: e.time,
                end_time: e.time,
                reference: None,
                turn: None,
                locations: vec![e.location.clone()].into(),
                t3: None,
                parts: vec![BillingPart {
                    kind: PartKind::Compaction,
                    model: pricing.model.clone(),
                    tier: pricing.tier,
                    speed: pricing.speed,
                    geo: pricing.geo,
                    usage: Usage {
                        input: e.pre_tokens,
                        output: e.post_tokens,
                        read: Some(0),
                        write: Some(0),
                        write5m: Some(0),
                        write1h: Some(0),
                        write30m: None,
                        write12h: None,
                        reasoning: None,
                    },
                }],
                meta: RequestMeta {
                    harness: e.harness,
                    session: e.session.clone(),
                    agent: Agent::Subagent,
                    mode: None,
                    model: pricing.model.clone(),
                    provider: pricing.provider.clone(),
                    api: Api::Messages,
                    source: Some("compaction".into()),
                    trigger: e.trigger.as_deref().map(Text::from),
                    version: e.version.clone(),
                    client: e.client.clone(),
                    cwd: e.cwd.clone(),
                    effort: None,
                    profiles: e.profiles.clone(),
                    attempt: None,
                    server_tools: Some(crate::model::ServerTools::default()),
                    reply_tier: None,
                    requested_speed: None,
                    issues: vec!["summary model/tier/provider assumed from preceding metadata in its own file; public API equivalent if endpoint is unrecorded".into()],
                }
                .into(),
            };
            let cost = price_request(catalog, &proxy);
            result.push(CompactionCharge {
                event: e.id.clone(),
                request: None,
                evidence: Evidence::Estimated,
                cost: cost.clone(),
                ttl_cost: PerTtl {
                    five_minutes: cost.clone(),
                    one_hour: cost,
                },
                assumptions: vec![],
            });
        }
        result
    }

    fn checks_since(scan: &Scan, since: Option<Millis>) -> Vec<CompactionCheck> {
        let catalog = prices();
        let summaries = charges(scan, &catalog);
        let estimates = estimate_usage(scan);
        compaction_checks(&CompactionOptions {
            scan,
            catalog: &catalog,
            summaries: &summaries,
            estimates: &estimates,
            ttls: &[],
            since,
            now: NOW,
        })
    }

    fn checks(scan: &Scan) -> Vec<CompactionCheck> {
        checks_since(scan, None)
    }

    fn codex_usage(input: i64, write: i64, output: i64) -> Usage {
        Usage {
            input: Some(input),
            output: Some(output),
            read: Some(0),
            write: Some(write),
            ..Usage::default()
        }
    }

    /// The synthetic scans the compaction tests share, called without TTL checks.
    fn scenario(name: &str) -> Scan {
        match name {
            "base" => data(4),
            "one" => data(1),
            "larger" => {
                let mut s = data(1);
                s.events[0].post_tokens = Some(3000);
                s.requests[0].parts[1].usage.output = Some(3000);
                s
            }
            "current" => {
                let mut s = data(4);
                s.profiles[0].compaction.models["claude-opus-5-5"].value = Some(100000);
                s
            }
            "codex" => {
                let mut s = data(4);
                let p = &mut s.profiles[0];
                p.harness = Harness::Codex;
                p.settings = [(
                    "model_auto_compact_token_limit".into(),
                    Scalar::Number(400000.0),
                )]
                .into_iter()
                .collect();
                p.compaction = controls(
                    Harness::Codex,
                    json!({"model_auto_compact_token_limit": 400000}),
                    &Env::default(),
                    "config.toml",
                );
                s.requests[0].parts.truncate(1);
                for r in &mut s.requests {
                    r.harness = Harness::Codex;
                    r.api = Api::Responses;
                    r.provider = Some("openai".into());
                    r.model = Some("gpt-6.1-sol".into());
                    r.parts[0].model = r.model.clone();
                    let size = if &*r.id == "sample-resume" {
                        20000
                    } else {
                        300000
                    };
                    r.parts[0].usage = codex_usage(size, size, 10);
                }
                let mut summary = Request {
                    id: "summary".into(),
                    time: -1000,
                    end_time: -1000,
                    ..s.requests[0].clone()
                };
                summary.parts = vec![BillingPart {
                    kind: PartKind::Compaction,
                    usage: codex_usage(300000, 0, 2000),
                    ..s.requests[0].parts[0].clone()
                }];
                s.requests.insert(0, summary);
                let e = &mut s.events[0];
                e.harness = Harness::Codex;
                e.request = Some("summary".into());
                e.post_tokens = None;
                e.model = Some("gpt-6.1-sol".into());
                s
            }
            "warm1h" | "multipart" => {
                let mut s = data(if name == "warm1h" { 3 } else { 2 });
                let ttls = &mut s.profiles[0].ttl;
                ttls.main.value = Some(Ttl::OneHour);
                ttls.subagent.value = Some(Ttl::OneHour);
                let time = s.requests[1].time + 600000;
                s.requests[2].time = time;
                s.requests[2].end_time = time;
                if name == "multipart" {
                    for r in &mut s.requests[1..3] {
                        r.parts.push(BillingPart {
                            kind: PartKind::Compaction,
                            usage: usage(1000, 150000, 100, Ttl::OneHour, 0),
                            ..r.parts[0].clone()
                        });
                    }
                }
                s
            }
            "attempt" => {
                let mut s = data(2);
                let before = s.requests[1].time;
                s.requests[2].time = before + 2000;
                s.requests[2].end_time = before + 2000;
                s.requests[2].parts[0].usage = usage(0, 150000, 10, Ttl::FiveMinutes, 0);
                let mut attempt = {
                    let mut built = Request {
                        evidence: RequestEvidence::Unknown,
                        reference: Some("attempt-ref".into()),
                        ..at("attempt", "session", before + 1000)
                    };
                    built.attempt = Some(Attempt {
                        max_output_tokens: Some(100),
                    });
                    built
                };
                attempt.parts[0].usage = Usage::default();
                s.requests.insert(2, attempt);
                s
            }
            "unknownSmall" | "unknownMissing" => {
                let mut s = data(4);
                let mut small = at("small-unknown", "separate-small", 1000);
                small.parts[0].kind = PartKind::Unknown;
                small.parts[0].usage = writes(5000);
                if name == "unknownMissing" {
                    small.parts[0].usage.input = None;
                }
                s.requests.push(small);
                s
            }
            "copies" => {
                let mut s = data(4);
                let large: Vec<Request> = s.requests[1..].to_vec();
                for k in 1..10 {
                    for r in &large {
                        s.requests.push({
                            let mut built = Request {
                                id: format!("{}-{k}", r.id).into(),
                                ..r.clone()
                            };
                            built.session = format!("copy-{k}").into();
                            built
                        });
                    }
                }
                for k in 0..4 {
                    let mut missing = at(&format!("missing-{k}"), &format!("missing-{k}"), 1000);
                    missing.parts[0].kind = PartKind::Unknown;
                    missing.parts[0].usage = writes(5000);
                    missing.parts[0].usage.input = None;
                    s.requests.push(missing);
                }
                s.requests.sort_by_key(|r| r.time);
                s
            }
            "historical" => {
                let mut s = data(4);
                let mut e = s.events[0].clone();
                e.id = "settings".into();
                e.kind = EventKind::Settings;
                e.settings = [("autoCompactWindow".into(), Scalar::Number(1000000.0))]
                    .into_iter()
                    .collect();
                s.events.push(e);
                s
            }
            "unlinked" => {
                let mut s = data(4);
                s.requests[0].parts.truncate(1);
                s.events[0].request = None;
                s.events[0].post_tokens = Some(60000);
                s
            }
            "skipped" => {
                let mut s = data(4);
                s.snapshots = vec![Snapshot {
                    file: "synthetic".into(),
                    harness: Harness::Claude,
                    profiles: vec!["profile".into()],
                    bytes: 0,
                    device: 0,
                    inode: 0,
                    deferred_bytes: 0,
                    skipped_lines: 10000,
                    unreadable: Default::default(),
                    lines: 0,
                }];
                s
            }
            "shared" => {
                let mut s = data(4);
                let model = "claude-haiku-5-5";
                let mut other = s.requests[0].clone();
                other.id = "haiku-resume".into();
                other.session = "haiku-sample".into();
                other.model = Some(model.into());
                for p in &mut other.parts {
                    p.model = Some(model.into());
                }
                let mut event = s.events[0].clone();
                event.id = "haiku-boundary".into();
                event.session = other.session.clone();
                event.origins[0].session = other.session.clone();
                event.model = Some(model.into());
                event.request = Some(other.id.clone());
                std::sync::Arc::make_mut(event.pricing.as_mut().unwrap()).model =
                    Some(model.into());
                s.requests.push(other);
                s.events.push(event);
                for i in 0..3 {
                    let mut r = {
                        let mut built = Request {
                            ..at(&format!("haiku-{i}"), "haiku", (i + 1) * HOUR)
                        };
                        built.model = Some(model.into());
                        built
                    };
                    r.parts[0].model = Some(model.into());
                    r.parts[0].usage = writes(150000);
                    s.requests.push(r);
                }
                s.profiles[0].compaction = controls(
                    Harness::Claude,
                    json!({"autoCompactWindow": 400000}),
                    &Env::default(),
                    "settings.json",
                );
                s
            }
            // A Codex model without separate write billing cannot establish prefix retention.
            "codexOld" => {
                let mut s = scenario("codex");
                for r in &mut s.requests {
                    r.model = Some("gpt-5.4".into());
                    for p in &mut r.parts {
                        p.model = Some("gpt-5.4".into());
                    }
                    if r.id.starts_with("large-") {
                        r.parts[0].usage = Usage {
                            read: Some(100000),
                            ..codex_usage(300000, 0, 10)
                        };
                    }
                }
                s.events[0].model = Some("gpt-5.4".into());
                s
            }
            "since" => data(4),
            _ => unreachable!("unknown scenario {name}"),
        }
    }

    fn near(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("priced");
        assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
    }

    #[test]
    fn unset_windows_take_the_latest_observed_trigger_else_the_documented_default() {
        let mut scan = data(4);
        let unset = |env: &Env| controls(Harness::Claude, json!({}), env, "settings.json");
        scan.profiles[0].compaction = unset(&Env::default());
        for (model, write) in [
            ("claude-fable-5-2", 1000),
            ("claude-opus-4-6", 150000),
            ("claude-sonnet-4-6", 250000),
            ("gateway-opus", 1000),
        ] {
            let mut r = at(model, model, HOUR);
            r.model = Some(model.into());
            r.parts[0].model = Some(model.into());
            r.parts[0].usage = writes(write);
            scan.requests.push(r);
        }
        let mut later = boundary();
        later.time = 10;
        later.pre_tokens = Some(310000);
        // Neither an idle compaction nor a manual one shows where the window triggers.
        let mut idle = boundary();
        idle.time = 20;
        idle.pre_tokens = Some(150000);
        idle.idle_attribution = IdleAttribution::Notice;
        let mut manual = boundary();
        manual.time = 30;
        manual.pre_tokens = Some(150000);
        manual.trigger = Some("manual".into());
        scan.events.extend([later, idle, manual]);
        crate::controls::tune_windows(&mut scan);
        let window = |scan: &Scan, model| window_control(&scan.profiles[0].compaction, Some(model));
        let observed = window(&scan, "claude-opus-5-5-20261101");
        assert_eq!(observed.value, Some(310000));
        assert!(observed.applicable);
        assert_eq!(
            observed.owner,
            "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow"
        );
        assert_eq!(window(&scan, "claude-fable-5-2").value, Some(967_000));
        assert_eq!(window(&scan, "claude-opus-4-6").value, Some(200_000));
        // A [1m] variant may have run the request above 200k, and the gateway ID is undocumented.
        for model in ["claude-sonnet-4-6", "gateway-opus"] {
            let control = window(&scan, model);
            assert_eq!(control.value, None);
            assert!(!control.applicable);
            assert!(control.reason.contains("default is not established"));
        }

        let mut capped = scan.clone();
        let mut env = Env::default();
        env.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
        capped.profiles[0].compaction = unset(&env);
        crate::controls::tune_windows(&mut capped);
        assert_eq!(window(&capped, "claude-fable-5-2").value, Some(200_000));
        assert_eq!(window(&capped, "claude-sonnet-4-6").value, Some(200_000));
        assert_eq!(window(&capped, "claude-opus-5-5").value, Some(200_000));
        assert_eq!(window(&capped, "gateway-opus").value, Some(200_000));

        // A declared window may size an unrecognized ID, but not a documented model.
        env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "0".into());
        capped.profiles[0].compaction = unset(&env);
        crate::controls::tune_windows(&mut capped);
        assert_eq!(window(&capped, "gateway-opus").value, Some(200_000));
        env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "400000".into());
        capped.profiles[0].compaction = unset(&env);
        crate::controls::tune_windows(&mut capped);
        assert_eq!(window(&capped, "gateway-opus").value, Some(400_000));
        assert_eq!(window(&capped, "claude-fable-5-2").value, Some(200_000));
        // Without the cap, a declared window sizes a gateway ID whose requests fit it.
        let mut declared = scan.clone();
        let mut env = Env::default();
        env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "400000".into());
        declared.profiles[0].compaction = unset(&env);
        crate::controls::tune_windows(&mut declared);
        let control = window(&declared, "gateway-opus");
        assert_eq!(control.value, Some(400_000));
        assert!(control.applicable);
        assert!(control.reason.contains("assumed"));
        assert!(
            control
                .owner
                .ends_with("(under CLAUDE_CODE_MAX_CONTEXT_TOKENS=400000)")
        );
        // A request above the declared window shows a [1m] spelling ran, which ignores it.
        env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "500".into());
        declared.profiles[0].compaction = unset(&env);
        crate::controls::tune_windows(&mut declared);
        assert_eq!(window(&declared, "gateway-opus").value, None);

        // Each recorded directory's controls, which idle and keepalive read, tune under what
        // sizes their context, and directories sized apart never share an owner.
        let directory = |compaction| crate::model::IdleControl {
            value: None,
            owner: String::new(),
            threshold: None,
            threshold_owner: String::new(),
            auto_compact: None,
            reason: String::new(),
            resolved: true,
            ttl: None,
            compaction: Some(compaction),
        };
        let sized = |key: &str, value: &str| {
            let mut env = Env::default();
            env.insert(key.into(), value.into());
            directory(unset(&env))
        };
        let mut directories = scan.clone();
        let explicit = controls(
            Harness::Claude,
            json!({"autoCompactWindow": 250000}),
            &Env::default(),
            "project.json",
        );
        let aliased = controls(
            Harness::Claude,
            json!({"modelSettings": {"fable": {"autoCompactWindow": 500000}}}),
            &Env::default(),
            "project.json",
        );
        let auto = |env: &Env| {
            controls(
                Harness::Claude,
                json!({"modelSettings": {"claude-fable-5-2": {"autoCompactWindow": "auto"}}}),
                env,
                "project.json",
            )
        };
        let mut cap = Env::default();
        cap.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
        directories.profiles[0].idle_directories = Some(IndexMap::from_iter([
            ("/open".to_string(), directory(unset(&Env::default()))),
            (
                "/capped".to_string(),
                sized("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1"),
            ),
            (
                "/declared".to_string(),
                sized("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "300000"),
            ),
            (
                "/redeclared".to_string(),
                sized("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "400000"),
            ),
            ("/explicit".to_string(), directory(explicit)),
            ("/aliased".to_string(), directory(aliased)),
            ("/auto".to_string(), directory(auto(&Env::default()))),
            ("/auto-capped".to_string(), directory(auto(&cap))),
        ]));
        // A trigger counts only under the sizing it ran with and without an explicit window.
        for (time, cwd, model, tokens) in [
            (35, "/open", "claude-fable-5-2", 400000),
            (40, "/capped", "claude-fable-5-2", 300000),
            (45, "/declared", "gateway-opus", 280000),
            (50, "/explicit", "claude-fable-5-2", 250000),
            (55, "/aliased", "claude-fable-5-2", 500000),
        ] {
            let mut e = boundary();
            e.time = time;
            e.cwd = Some(cwd.into());
            e.model = Some(model.into());
            e.pre_tokens = Some(tokens);
            directories.events.push(e);
        }
        crate::controls::tune_windows(&mut directories);
        let scoped = |cwd: &str, model| {
            let idle = &directories.profiles[0].idle_directories.as_ref().unwrap()[cwd];
            window_control(idle.compaction.as_ref().unwrap(), Some(model))
        };
        let row = "settings.json:modelSettings.claude-fable-5-2.autoCompactWindow";
        let profile = window(&directories, "claude-fable-5-2");
        assert_eq!((profile.value, profile.owner.as_str()), (Some(400000), row));
        assert_eq!(scoped("/open", "claude-fable-5-2"), profile);
        // A declared window never sizes a documented model.
        assert_eq!(scoped("/declared", "claude-fable-5-2"), profile);
        let held = scoped("/capped", "claude-fable-5-2");
        assert_eq!(held.value, Some(200_000));
        assert_eq!(
            held.owner,
            format!("{row} (under CLAUDE_CODE_DISABLE_1M_CONTEXT=1)")
        );
        let explicit = scoped("/explicit", "claude-fable-5-2");
        assert_eq!(explicit.value, Some(250000));
        assert_eq!(explicit.owner, "project.json:autoCompactWindow");
        let declared = scoped("/declared", "gateway-opus");
        assert_eq!(declared.value, Some(280000));
        assert_eq!(
            declared.owner,
            "settings.json:modelSettings.gateway-opus.autoCompactWindow (under CLAUDE_CODE_MAX_CONTEXT_TOKENS=300000)"
        );
        // A row that already names the model takes the sizing too.
        let auto_row = "project.json:modelSettings.claude-fable-5-2.autoCompactWindow";
        let auto = scoped("/auto", "claude-fable-5-2");
        assert_eq!((auto.value, auto.owner.as_str()), (Some(400000), auto_row));
        let auto_capped = scoped("/auto-capped", "claude-fable-5-2");
        assert_eq!(auto_capped.value, Some(200_000));
        assert_eq!(
            auto_capped.owner,
            format!("{auto_row} (under CLAUDE_CODE_DISABLE_1M_CONTEXT=1)")
        );
        // Another declared value, or none, sizes the ID differently, so the trigger is not theirs:
        // a directory declaring another value assumes its own declared window instead.
        let redeclared = scoped("/redeclared", "gateway-opus");
        assert_eq!(redeclared.value, Some(400000));
        assert!(
            redeclared
                .owner
                .ends_with("(under CLAUDE_CODE_MAX_CONTEXT_TOKENS=400000)")
        );
        assert!(redeclared.reason.contains("assumed"));
        assert_eq!(window(&directories, "gateway-opus").value, None);

        env.insert("DISABLE_AUTO_COMPACT".into(), "1".into());
        capped.profiles[0].compaction = unset(&env);
        crate::controls::tune_windows(&mut capped);
        let disabled = window(&capped, "claude-fable-5-2");
        assert_eq!(disabled.value, None);
        assert_eq!(disabled.owner, "settings.json:autoCompactWindow");
    }

    #[test]
    fn explicit_windows_are_capped_at_the_model_context_window() {
        let mut scan = data(4);
        for (model, write) in [
            ("claude-opus-4-6", 150000),
            ("claude-sonnet-4-6", 250000),
            ("gateway-opus", 1000),
        ] {
            let mut r = at(model, model, HOUR);
            r.model = Some(model.into());
            r.parts[0].model = Some(model.into());
            r.parts[0].usage = writes(write);
            scan.requests.push(r);
        }
        let tuned = |user: Value, env: &Env| {
            let mut scan = scan.clone();
            scan.profiles[0].compaction = controls(Harness::Claude, user, env, "settings.json");
            crate::controls::tune_windows(&mut scan);
            scan
        };
        let window = |scan: &Scan, model| window_control(&scan.profiles[0].compaction, Some(model));

        // Opus 4.6 runs at 200k without its [1m] variant; a request above 200k shows Sonnet 4.6's ran.
        let top = tuned(json!({"autoCompactWindow": 400000}), &Env::default());
        let opus = window(&top, "claude-opus-4-6");
        assert_eq!((opus.value, opus.setting), (Some(200_000), Some(400_000)));
        assert!(opus.applicable);
        let opus_row = "settings.json:modelSettings.claude-opus-4-6.autoCompactWindow";
        assert_eq!(opus.owner, format!("{opus_row} (capped at 200000)"));
        // Without a declared window, an ID outside the table may be one Claude Code recognizes.
        for model in ["claude-sonnet-4-6", "claude-opus-5-5", "gateway-opus"] {
            let control = window(&top, model);
            assert_eq!((control.value, control.setting), (Some(400_000), None));
            assert_eq!(control.owner, "settings.json:autoCompactWindow");
        }
        let below = tuned(json!({"autoCompactWindow": 150000}), &Env::default());
        assert_eq!(window(&below, "claude-opus-4-6").value, Some(150_000));

        // A per-model row already changes its model alone.
        let row = tuned(
            json!({"modelSettings": {"claude-opus-4-6": {"autoCompactWindow": 400000}}}),
            &Env::default(),
        );
        let opus = window(&row, "claude-opus-4-6");
        assert_eq!((opus.value, opus.setting), (Some(200_000), Some(400_000)));
        assert_eq!(opus.owner, format!("{opus_row} (capped at 200000)"));

        let held = " (under CLAUDE_CODE_DISABLE_1M_CONTEXT=1)";
        let mut env = Env::default();
        env.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
        let capped = tuned(json!({"autoCompactWindow": 400000}), &env);
        for model in ["claude-opus-5-5", "claude-sonnet-4-6", "gateway-opus"] {
            let control = window(&capped, model);
            assert_eq!(control.value, Some(200_000));
            assert_eq!(
                control.owner,
                format!("settings.json:modelSettings.{model}.autoCompactWindow{held}")
            );
        }
        // A declared window sizes an unrecognized ID instead of the cap, and caps it in turn.
        let gateway_row = "settings.json:modelSettings.gateway-opus.autoCompactWindow";
        env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "400000".into());
        let declared = tuned(json!({"autoCompactWindow": 400000}), &env);
        assert_eq!(window(&declared, "gateway-opus").value, Some(400_000));
        assert_eq!(window(&declared, "claude-opus-5-5").value, Some(200_000));
        env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "300000".into());
        let declared = tuned(json!({"autoCompactWindow": 400000}), &env);
        let gateway = window(&declared, "gateway-opus");
        assert_eq!(
            (gateway.value, gateway.setting),
            (Some(300_000), Some(400_000))
        );
        assert_eq!(
            gateway.owner,
            format!("{gateway_row} (under CLAUDE_CODE_MAX_CONTEXT_TOKENS=300000)")
        );
        // Without the opt-out, a request above the declared window shows a [1m] spelling ran.
        let mut small = Env::default();
        small.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "500".into());
        let escaped = tuned(json!({"autoCompactWindow": 400000}), &small);
        assert_eq!(window(&escaped, "gateway-opus").value, Some(400_000));
        small.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
        let held_small = tuned(json!({"autoCompactWindow": 400000}), &small);
        assert_eq!(window(&held_small, "gateway-opus").value, Some(500));

        // The variable outranks every per-model row, so no setting changes one model alone.
        env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "400000".into());
        env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), "400k".into());
        let shared = tuned(json!({}), &env);
        let opus = window(&shared, "claude-opus-5-5");
        assert_eq!((opus.value, opus.setting), (Some(200_000), Some(400_000)));
        assert!(!opus.applicable);
        assert_eq!(opus.owner, format!("CLAUDE_CODE_AUTO_COMPACT_WINDOW{held}"));
        assert!(opus.reason.contains(crate::controls::CAPPED_SHARED));
        let gateway = window(&shared, "gateway-opus");
        assert_eq!(gateway.owner, "CLAUDE_CODE_AUTO_COMPACT_WINDOW");
        let shared = tuned(json!({}), &{
            let mut env = Env::default();
            env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), "400k".into());
            env
        });
        assert_eq!(
            window(&shared, "claude-opus-4-6").owner,
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW (capped at 200000)"
        );
        assert_eq!(
            window(&shared, "claude-opus-5-5").owner,
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW"
        );

        // Directories sized apart cap one row differently, so they never share its owner.
        let mut directories = scan.clone();
        let row = json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}}});
        let directory = |env: &Env| {
            let mut idle = crate::controls::idle_controls(&[], &Env::default()).unwrap();
            idle.compaction = Some(controls(Harness::Claude, row.clone(), env, "project.json"));
            idle
        };
        let mut opt_out = Env::default();
        opt_out.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
        directories.profiles[0].idle_directories = Some(IndexMap::from_iter([
            ("/open".into(), directory(&Env::default())),
            ("/capped".into(), directory(&opt_out)),
        ]));
        crate::controls::tune_windows(&mut directories);
        let scoped = |cwd: &str| {
            let idle = &directories.profiles[0].idle_directories.as_ref().unwrap()[cwd];
            window_control(idle.compaction.as_ref().unwrap(), Some("claude-opus-5-5"))
        };
        let project_row = "project.json:modelSettings.claude-opus-5-5.autoCompactWindow";
        let open = scoped("/open");
        assert_eq!(
            (open.value, open.owner.as_str()),
            (Some(400_000), project_row)
        );
        let held_row = scoped("/capped");
        assert_eq!(
            (held_row.value, held_row.setting),
            (Some(200_000), Some(400_000))
        );
        assert_eq!(held_row.owner, format!("{project_row}{held}"));

        // The check replays the capped window and names the setting's own value.
        let mut scan = data(4);
        env.remove("CLAUDE_CODE_AUTO_COMPACT_WINDOW");
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            json!({"autoCompactWindow": 400000}),
            &env,
            "settings.json",
        );
        crate::controls::tune_windows(&mut scan);
        let check = &checks(&scan)[0];
        assert_eq!(
            (check.base.current, check.setting),
            (Some(200_000), Some(400_000))
        );
        assert_eq!(
            check.base.owner,
            format!("settings.json:modelSettings.claude-opus-5-5.autoCompactWindow{held}")
        );
        assert!(check.base.assumptions[0].contains("context window"));
    }

    #[test]
    fn the_percent_override_lowers_each_trigger_where_it_resolves() {
        let key = crate::controls::PERCENT_KEY;
        let mut scan = data(4);
        let mut haiku = at("haiku", "haiku", HOUR);
        haiku.model = Some("claude-haiku-5-5".into());
        haiku.parts[0].model = Some("claude-haiku-5-5".into());
        scan.requests.push(haiku);
        let tuned = |user: Value, env: &Env, since: Option<Millis>| {
            let mut scan = scan.clone();
            let mut compaction = controls(Harness::Claude, user, env, "settings.json");
            if let Some(percent) = &mut compaction.percent {
                percent.since = since;
            }
            scan.profiles[0].compaction = compaction;
            crate::controls::tune_windows(&mut scan);
            scan
        };
        let window = |scan: &Scan, model| window_control(&scan.profiles[0].compaction, Some(model));
        let rows = json!({
            "env": {key: "50"},
            "modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}},
        });

        // An explicit window below the context compacts at the percentage of it.
        let explicit = tuned(rows.clone(), &Env::default(), None);
        let percent = explicit.profiles[0].compaction.percent.as_ref().unwrap();
        assert_eq!(percent.owners, [format!("settings.json:env.{key}")]);
        assert_eq!(percent.files, ["settings.json"]);
        // The synthetic file has no modification time, so no recorded trigger counts.
        assert_eq!(percent.since, None);
        let opus = window(&explicit, "claude-opus-5-5");
        assert_eq!(opus.value, Some(200_000));
        assert!(opus.applicable);
        assert_eq!(
            opus.owner,
            "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow"
        );
        assert!(opus.reason.contains("compacts at 200000 tokens"));
        // An unset window rests on the undocumented default percentage.
        let unset = window(&explicit, "claude-haiku-5-5");
        assert_eq!(unset.value, None);
        assert!(!unset.applicable);
        assert!(unset.reason.contains("undocumented default percentage"));

        // A recorded trigger counts only from a session that started after the settings changed.
        let unset_rows = json!({"env": {key: "50"}});
        let observed = tuned(unset_rows.clone(), &Env::default(), Some(999));
        let opus = window(&observed, "claude-opus-5-5");
        assert_eq!(opus.value, Some(300_000));
        assert!(opus.applicable);
        assert_eq!(
            opus.owner,
            "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow"
        );
        let stale = tuned(unset_rows.clone(), &Env::default(), Some(1000));
        assert_eq!(window(&stale, "claude-opus-5-5").value, None);
        // A percentage can lower a recorded trigger below the smallest window a setting names.
        let mut low = scan.clone();
        low.events[0].meta = std::sync::Arc::new(crate::model::EventMeta {
            pre_tokens: Some(60000),
            ..(*low.events[0].meta).clone()
        });
        low.profiles[0].compaction = controls(
            Harness::Claude,
            unset_rows.clone(),
            &Env::default(),
            "settings.json",
        );
        low.profiles[0].compaction.percent.as_mut().unwrap().since = Some(999);
        crate::controls::tune_windows(&mut low);
        assert_eq!(window(&low, "claude-opus-5-5").value, Some(60_000));
        // A trigger recorded in a project under an explicit window never shows the home's.
        let mut apart = scan.clone();
        apart.events[0].meta = std::sync::Arc::new(crate::model::EventMeta {
            cwd: Some("/project".into()),
            ..(*apart.events[0].meta).clone()
        });
        let dated = |user: Value, file: &str| {
            let mut c = controls(Harness::Claude, user, &Env::default(), file);
            c.percent.as_mut().unwrap().since = Some(999);
            c
        };
        let mut idle = crate::controls::idle_controls(&[], &Env::default()).unwrap();
        idle.compaction = Some(dated(rows.clone(), "settings.json"));
        apart.profiles[0].idle_directories = Some(IndexMap::from_iter([("/project".into(), idle)]));
        apart.profiles[0].compaction = dated(unset_rows.clone(), "settings.json");
        crate::controls::tune_windows(&mut apart);
        assert_eq!(window(&apart, "claude-opus-5-5").value, None);
        let project = &apart.profiles[0].idle_directories.as_ref().unwrap()["/project"];
        let project = project.compaction.as_ref().unwrap();
        assert_eq!(
            project
                .percent
                .as_ref()
                .unwrap()
                .observed
                .get("claude-opus-5-5"),
            Some(&300_000)
        );
        // So does one under an exact dated row the undated ID would not find.
        let id = "claude-opus-5-5-20261101";
        apart.events[0].meta = std::sync::Arc::new(crate::model::EventMeta {
            model: Some(id.into()),
            ..(*apart.events[0].meta).clone()
        });
        let mut idle = crate::controls::idle_controls(&[], &Env::default()).unwrap();
        let exact =
            json!({"env": {key: "50"}, "modelSettings": {id: {"autoCompactWindow": 400000}}});
        idle.compaction = Some(dated(exact, "settings.json"));
        apart.profiles[0].idle_directories = Some(IndexMap::from_iter([("/project".into(), idle)]));
        crate::controls::tune_windows(&mut apart);
        assert_eq!(window(&apart, id).value, None);
        assert_eq!(window(&apart, "claude-opus-5-5").value, None);
        // A dated ID borrows its undated ID's recorded trigger only under the same settings.
        let undated_rows = json!({"env": {key: "50"}, "modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}}});
        let shared = tuned(undated_rows.clone(), &Env::default(), Some(999));
        assert_eq!(window(&shared, id).value, Some(200_000));
        let mut unset = scan.clone();
        let mut c = controls(
            Harness::Claude,
            unset_rows.clone(),
            &Env::default(),
            "settings.json",
        );
        c.percent.as_mut().unwrap().since = Some(999);
        unset.profiles[0].compaction = c;
        crate::controls::tune_windows(&mut unset);
        assert_eq!(window(&unset, id).value, Some(300_000));
        let mut apart_rows = undated_rows.clone();
        apart_rows["modelSettings"][id] = json!({"autoCompactWindow": "auto"});
        let mut split = scan.clone();
        let mut c = controls(
            Harness::Claude,
            apart_rows,
            &Env::default(),
            "settings.json",
        );
        c.percent.as_mut().unwrap().since = Some(999);
        split.profiles[0].compaction = c;
        crate::controls::tune_windows(&mut split);
        assert_eq!(window(&split, "claude-opus-5-5").value, Some(200_000));
        assert_eq!(window(&split, id).value, None);
        // An ID whose context Claude Code does not document compacts where only a recording
        // shows, even under an explicit window.
        let mut gateway = tuned(
            json!({"env": {key: "50"}, "autoCompactWindow": 300000}),
            &Env::default(),
            None,
        );
        gateway.profiles[0].compaction.contexts.clear();
        assert_eq!(window(&gateway, "gateway-opus").value, None);
        assert_eq!(window(&gateway, "claude-opus-5-5").value, Some(150_000));
        // A trigger an override lowered never stands for a scope's untouched default.
        let mut lowered = scan.clone();
        lowered.events[0].meta = std::sync::Arc::new(crate::model::EventMeta {
            cwd: Some("/project".into()),
            pre_tokens: Some(150_000),
            ..(*lowered.events[0].meta).clone()
        });
        let mut idle = crate::controls::idle_controls(&[], &Env::default()).unwrap();
        idle.compaction = Some(dated(unset_rows.clone(), "project.json"));
        lowered.profiles[0].idle_directories =
            Some(IndexMap::from_iter([("/project".into(), idle)]));
        lowered.profiles[0].compaction =
            controls(Harness::Claude, json!({}), &Env::default(), "settings.json");
        crate::controls::tune_windows(&mut lowered);
        assert_eq!(window(&lowered, "claude-opus-5-5").value, Some(967_000));
        // A dated ID sizes like its undated one, so it borrows under a declared context too.
        let mut declared = Env::default();
        declared.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "300000".into());
        let mut sized = scan.clone();
        let mut c = controls(
            Harness::Claude,
            unset_rows.clone(),
            &declared,
            "settings.json",
        );
        c.percent.as_mut().unwrap().since = Some(999);
        c.percent.as_mut().unwrap().timeless.clear();
        sized.profiles[0].compaction = c;
        crate::controls::tune_windows(&mut sized);
        assert_eq!(window(&sized, id).value, Some(300_000));
        // A window above the context also compacts where only a recording shows.
        let capped = tuned(
            json!({"env": {key: "50"}, "autoCompactWindow": 400000}),
            &{
                let mut env = Env::default();
                env.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
                env
            },
            Some(999),
        );
        let percent = capped.profiles[0].compaction.percent.as_ref().unwrap();
        assert_eq!(percent.timeless, ["CLAUDE_CODE_DISABLE_1M_CONTEXT"]);
        assert_eq!(window(&capped, "claude-opus-5-5").value, Some(300_000));

        // The shell's value is outranked by a file's, and both come out.
        let mut shell = Env::default();
        shell.insert(key.into(), "70".into());
        let both = tuned(rows.clone(), &shell, None);
        let percent = both.profiles[0].compaction.percent.as_ref().unwrap();
        assert_eq!(
            percent.owners,
            [key.to_string(), format!("settings.json:env.{key}")]
        );
        assert_eq!(percent.value, Some(50.0));
        assert_eq!(percent.timeless, [key]);
        // A percentage at or above the default never lowers a trigger.
        shell.insert(key.into(), "100".into());
        let ignored = tuned(json!({}), &shell, None);
        assert_eq!(ignored.profiles[0].compaction.percent, None);
        // An undocumented value leaves every trigger unresolved.
        shell.insert(key.into(), "half".into());
        let unknown = tuned(
            json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}}}),
            &shell,
            None,
        );
        let opus = window(&unknown, "claude-opus-5-5");
        assert_eq!(opus.value, None);
        assert!(opus.reason.contains("not a percentage"));
    }

    /// A plan's changes as each owner and the value it sets, None for a removal.
    fn planned(reowned: &Reowned) -> Vec<(String, Option<i64>)> {
        reowned
            .changes
            .iter()
            .map(|c| (c.owner(), c.value))
            .collect()
    }

    #[test]
    fn the_vibes_cap_under_the_percent_override_gets_its_own_plan() {
        let key = crate::controls::PERCENT_KEY;
        let mut scan = data(4);
        scan.profiles[0].settings_file = "settings.json".into();
        let mut haiku = at("haiku", "haiku", HOUR);
        haiku.model = Some("claude-haiku-5-5".into());
        haiku.parts[0].model = Some("claude-haiku-5-5".into());
        scan.requests.push(haiku);
        let percent = |opus: i64| {
            json!({
                "env": {key: "50"},
                "modelSettings": {
                    "claude-opus-5-5": {"autoCompactWindow": opus},
                    "claude-haiku-5-5": {"autoCompactWindow": 300000},
                },
            })
        };
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            percent(900_000),
            &Env::default(),
            "settings.json",
        );
        crate::controls::tune_windows(&mut scan);
        let opus = |scan: &Scan| {
            checks(scan)
                .into_iter()
                .find(|c| c.model.as_deref() == Some("claude-opus-5-5"))
                .unwrap()
        };
        let check = opus(&scan);
        assert_eq!(check.base.current, Some(450_000));
        // The cap moves the override out as the recommendation would, keeping Haiku's trigger.
        let capped = check.capped.as_ref().unwrap();
        assert_eq!(
            planned(capped),
            [
                (
                    "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow".into(),
                    Some(400_000)
                ),
                (
                    "settings.json:modelSettings.claude-haiku-5-5.autoCompactWindow".into(),
                    Some(150_000)
                ),
                (format!("settings.json:env.{key}"), None),
            ]
        );
        assert!(capped.unkept.is_empty(), "{:?}", capped.unkept);
        // By hand, the step still takes the whole plan, or the override would halve the cap.
        let how = crate::doctor::window_by_hand(
            &check,
            Some(capped),
            400_000,
            &scan.profiles[0],
            "no edit is known to hold it",
        );
        assert_eq!(
            how,
            crate::doctor::How::Manual {
                step: format!(
                    r#"in settings.json, set "modelSettings": {{"claude-opus-5-5": {{"autoCompactWindow": 400000}}}} and "modelSettings": {{"claude-haiku-5-5": {{"autoCompactWindow": 150000}}}}, and remove env.{key}"#
                ),
                reason: "no edit is known to hold it".into(),
            }
        );
        // A plan that can't pin a trigger, such as an unrecorded model's, says so beside it.
        let mut unpinned = capped.clone();
        let unrecorded =
            "requests with no recorded model ran on this line, and their trigger cannot be pinned";
        unpinned.unkept.push(unrecorded.into());
        let crate::doctor::How::Manual { reason, .. } = crate::doctor::window_by_hand(
            &check,
            Some(&unpinned),
            400_000,
            &scan.profiles[0],
            "no edit is known to hold it",
        ) else {
            panic!("an edit for a window no edit holds")
        };
        assert_eq!(
            reason,
            format!(
                "no edit is known to hold it; changing this window removes {key}, and {unrecorded}"
            )
        );
        // A trigger already at or under the cap needs no plan for it.
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            percent(800_000),
            &Env::default(),
            "settings.json",
        );
        crate::controls::tune_windows(&mut scan);
        assert_eq!(opus(&scan).capped, None);
    }

    #[test]
    fn a_window_change_under_the_percent_override_pins_every_other_model() {
        let key = crate::controls::PERCENT_KEY;
        let mut scan = data(4);
        scan.profiles[0].settings_file = "settings.json".into();
        let mut haiku = at("haiku", "haiku", HOUR);
        haiku.model = Some("claude-haiku-5-5".into());
        haiku.parts[0].model = Some("claude-haiku-5-5".into());
        scan.requests.push(haiku);
        let rows = |haiku: Option<i64>| {
            let mut rows = json!({
                "env": {key: "50"},
                "modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}},
            });
            if let Some(window) = haiku {
                rows["modelSettings"]["claude-haiku-5-5"] = json!({"autoCompactWindow": window});
            }
            rows
        };
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            rows(Some(300000)),
            &Env::default(),
            "settings.json",
        );
        crate::controls::tune_windows(&mut scan);
        let opus_check = |scan: &Scan, since: Option<Millis>| {
            checks_since(scan, since)
                .into_iter()
                .find(|c| c.model.as_deref() == Some("claude-opus-5-5"))
                .unwrap()
        };
        let opus = opus_check(&scan, None);
        assert_eq!(opus.base.current, Some(200_000));
        assert_eq!(opus.base.recommended, Some(100_000));
        let reowned = opus.reowned.as_ref().unwrap();
        assert_eq!(
            planned(reowned),
            [
                (
                    "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow".into(),
                    Some(100_000)
                ),
                (
                    "settings.json:modelSettings.claude-haiku-5-5.autoCompactWindow".into(),
                    Some(150_000)
                ),
                (format!("settings.json:env.{key}"), None),
            ]
        );
        assert!(reowned.unkept.is_empty(), "{:?}", reowned.unkept);
        assert_eq!(opus.base.action, Action::Change);
        // A model that ran only before the window started still moves with the override.
        let opus = opus_check(&scan, Some(2 * HOUR + 1));
        assert!(
            planned(opus.reowned.as_ref().unwrap())
                .iter()
                .any(|(owner, value)| {
                    owner.contains("claude-haiku-5-5") && *value == Some(150_000)
                })
        );

        // A model whose trigger is unresolved keeps a change advisory, since removing the
        // override would move it.
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            rows(None),
            &Env::default(),
            "settings.json",
        );
        crate::controls::tune_windows(&mut scan);
        let opus = opus_check(&scan, None);
        assert_eq!(opus.base.recommended, Some(100_000));
        assert_eq!(opus.base.action, Action::Advisory);
        assert!(
            opus.base
                .uncertainty
                .iter()
                .any(|u| u.contains("does not keep claude-haiku-5-5")),
            "{:?}",
            opus.base.uncertainty
        );
        // Even when that model last ran before the window: the override still lowers its
        // trigger, and removing it would move that trigger unseen.
        assert_eq!(
            opus_check(&scan, Some(2 * HOUR + 1)).base.action,
            Action::Advisory
        );

        // A trigger below the smallest window a setting may name cannot be pinned either.
        let low = |scan: &mut Scan| {
            scan.profiles[0].compaction = controls(
                Harness::Claude,
                rows(Some(150000)),
                &Env::default(),
                "settings.json",
            );
            crate::controls::tune_windows(scan);
        };
        low(&mut scan);
        let opus = opus_check(&scan, None);
        let unkept = &opus.reowned.as_ref().unwrap().unkept;
        assert!(
            unkept[0].contains("claude-haiku-5-5: it would compact at 150000 instead of 75000"),
            "{unkept:?}"
        );
        assert_eq!(opus.base.action, Action::Advisory);

        // Lifting the window variable collects every copy, the shell's included.
        let window = crate::controls::WINDOW_KEY;
        let mut shell = Env::default();
        shell.insert(window.into(), "400000".into());
        let mut lift = scan.clone();
        lift.profiles[0].compaction = controls(
            Harness::Claude,
            json!({"env": {key: "50", window: "300000"}}),
            &shell,
            "settings.json",
        );
        crate::controls::tune_windows(&mut lift);
        let profile = &lift.profiles[0];
        let percent = profile.compaction.percent.as_ref().unwrap();
        let (opus, haiku) = (
            Some(Text::from("claude-opus-5-5")),
            Some(Text::from("claude-haiku-5-5")),
        );
        let reowned = super::reowned(
            &[profile],
            &[],
            &HashMap::default(),
            percent,
            100_000,
            std::slice::from_ref(&opus),
            [&opus, &haiku].into_iter(),
        );
        let changes = planned(&reowned);
        for lifted in [window.to_string(), format!("settings.json:env.{window}")] {
            assert!(changes.contains(&(lifted, None)), "{changes:?}");
        }
        assert!(changes.contains(&(
            "settings.json:modelSettings.claude-haiku-5-5.autoCompactWindow".into(),
            Some(150_000)
        )));
        assert!(reowned.unkept.is_empty(), "{:?}", reowned.unkept);

        // A recorded project's override comes out too.
        let mut project = controls(
            Harness::Claude,
            json!({"env": {key: "50"}}),
            &Env::default(),
            "project.json",
        );
        project.percent.as_mut().unwrap().owners = vec![format!("project.json:env.{key}")];
        let mut idle = crate::controls::idle_controls(&[], &Env::default()).unwrap();
        idle.compaction = Some(project);
        scan.profiles[0].idle_directories = Some(IndexMap::from_iter([("/project".into(), idle)]));
        low(&mut scan);
        let opus = opus_check(&scan, None);
        let changes = planned(opus.reowned.as_ref().unwrap());
        for owner in [
            format!("settings.json:env.{key}"),
            format!("project.json:env.{key}"),
        ] {
            assert!(changes.contains(&(owner, None)), "{changes:?}");
        }
    }

    #[test]
    fn a_window_row_keeps_the_key_its_owner_names() {
        let dated = "claude-opus-5-5-20261101";
        assert_eq!(
            &*row_key(
                &format!(
                    "settings.json:modelSettings.{dated}.autoCompactWindow (capped at 200000)"
                ),
                dated
            ),
            dated
        );
        assert_eq!(
            &*row_key(
                "settings.json:modelSettings.claude-opus-4.5.autoCompactWindow",
                "claude-opus-4.5"
            ),
            "claude-opus-4.5"
        );
        for owner in [
            "settings.json:autoCompactWindow",
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW (recorded on x)",
        ] {
            assert_eq!(&*row_key(owner, dated), "claude-opus-5-5");
        }
        // A settings path may itself hold " (" or a key's name.
        let owner = format!(
            "/home/a/Claude (work)/settings.json:modelSettings.{dated}.autoCompactWindow (capped at 200000)"
        );
        assert_eq!(&*row_key(&owner, dated), dated);
        let owner = format!(
            "/home/a.autoCompactWindow/settings.json:modelSettings.{dated}.autoCompactWindow (capped at 200000)"
        );
        assert_eq!(
            crate::controls::owner_setting(&owner),
            format!(
                "/home/a.autoCompactWindow/settings.json:modelSettings.{dated}.autoCompactWindow"
            )
        );
        assert_eq!(&*row_key(&owner, dated), dated);
        // So may a model's own row key.
        let gateway = "gateway.autoCompactWindow.backup";
        let owner =
            format!("settings.json:modelSettings.{gateway}.autoCompactWindow (capped at 200000)");
        assert_eq!(&*row_key(&owner, gateway), gateway);
    }

    #[test]
    fn a_plan_names_another_line_that_reads_a_window_variable_it_lifts() {
        let (key, window) = (crate::controls::PERCENT_KEY, crate::controls::WINDOW_KEY);
        let mut scan = data(4);
        scan.profiles[0].settings_file = "settings.json".into();
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            json!({"env": {key: "50", window: "400000"}}),
            &Env::default(),
            "settings.json",
        );
        let line = [
            Some(Text::from("claude-opus-5-5")),
            Some(Text::from("claude-haiku-5-5")),
        ];
        let ran = HashMap::from_iter([(
            "t3-instance",
            IndexSet::from_iter([Some(Text::from("claude-opus-5-5"))]),
        )]);
        let plan = |other: &Profile| {
            let profile = &scan.profiles[0];
            super::reowned(
                &[profile],
                &[other],
                &ran,
                profile.compaction.percent.as_ref().unwrap(),
                100_000,
                &line[..1],
                line.iter(),
            )
        };
        // Another line without the override reads the same file's window variable.
        let mut other = scan.profiles[0].clone();
        other.id = "t3-instance".into();
        let read = |file: &str| {
            controls(
                Harness::Claude,
                json!({"env": {window: "400000"}}),
                &Env::default(),
                file,
            )
        };
        other.compaction = read("settings.json");
        assert!(other.compaction.percent.is_none());
        let reowned = plan(&other);
        assert!(planned(&reowned).contains(&(format!("settings.json:env.{window}"), None)));
        assert!(
            reowned.unkept.iter().any(|u| u.contains(
                "does not keep claude-opus-5-5: it would compact at 100000 on t3-instance instead of 400000"
            )),
            "{:?}",
            reowned.unkept
        );
        // One whose window comes from its own file is left alone.
        other.compaction = read("other.json");
        assert!(plan(&other).unkept.is_empty());
        // One that reads the file but recorded requests with no model cannot be checked.
        other.compaction = read("settings.json");
        let unrecorded = HashMap::from_iter([("t3-instance", IndexSet::from_iter([None]))]);
        let profile = &scan.profiles[0];
        let unkept = super::reowned(
            &[profile],
            &[&other],
            &unrecorded,
            profile.compaction.percent.as_ref().unwrap(),
            100_000,
            &line[..1],
            line.iter(),
        )
        .unkept;
        assert!(
            unkept
                .iter()
                .any(|u| u.contains("no recorded model ran on t3-instance")),
            "{unkept:?}"
        );
        // Nor can one whose environment is unresolved.
        other.compaction.default.comparison_unknown = Some("T3 instance is disabled".into());
        let unkept = plan(&other).unkept;
        assert!(
            unkept
                .iter()
                .any(|u| u.contains("on t3-instance is unknown: T3 instance is disabled")),
            "{unkept:?}"
        );
    }

    #[test]
    fn a_line_that_ran_only_a_dated_id_is_checked_on_that_id() {
        let key = crate::controls::PERCENT_KEY;
        let dated = Some(Text::from("claude-opus-5-5-20261101"));
        let mut scan = data(4);
        scan.profiles[0].settings_file = "settings.json".into();
        let mut compaction = controls(
            Harness::Claude,
            json!({
                "env": {key: "50"},
                "modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}},
            }),
            &Env::default(),
            "settings.json",
        );
        // Tuned windows are keyed by the undated ID, which never ran and needs no keeping.
        compaction.tuned.insert(
            "claude-opus-5-5".into(),
            crate::model::TunedWindow {
                value: Some(967_000),
                reason: String::new(),
            },
        );
        scan.profiles[0].compaction = compaction;
        let profile = &scan.profiles[0];
        let line = std::slice::from_ref(&dated);
        let reowned = super::reowned(
            &[profile],
            &[],
            &HashMap::default(),
            profile.compaction.percent.as_ref().unwrap(),
            100_000,
            line,
            line.iter(),
        );
        assert!(reowned.unkept.is_empty(), "{:?}", reowned.unkept);
        assert_eq!(
            planned(&reowned),
            [
                (
                    "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow".into(),
                    Some(100_000)
                ),
                (format!("settings.json:env.{key}"), None),
            ]
        );
    }

    /// A recorded project's controls: the home file, then the project's own.
    fn layered(home: &Value, project: &Value) -> CompactionControls {
        let (home, project) = (
            home.as_object().cloned().unwrap_or_default(),
            project.as_object().cloned().unwrap_or_default(),
        );
        let scopes = [
            crate::controls::SettingsScope {
                config: &home,
                file: "settings.json",
            },
            crate::controls::SettingsScope {
                config: &project,
                file: "project.json",
            },
        ];
        compaction_controls(&CompactionSources {
            harness: Harness::Claude,
            user: &home,
            managed: &Map::new(),
            env: &Env::default(),
            file: "settings.json",
            managed_file: "managed.json",
            scopes: Some(&scopes),
        })
        .unwrap()
    }

    #[test]
    fn a_plan_names_the_triggers_it_cannot_keep_and_projects_that_diverge() {
        let key = crate::controls::PERCENT_KEY;
        let window = crate::controls::WINDOW_KEY;
        let mut scan = data(4);
        scan.profiles[0].settings_file = "settings.json".into();
        let rows = json!({
            "env": {key: "50"},
            "modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}},
        });
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            rows.clone(),
            &Env::default(),
            "settings.json",
        );
        let opus = Some(Text::from("claude-opus-5-5"));
        let haiku = Some(Text::from("claude-haiku-5-5"));
        let ran = HashMap::from_iter([("t3-instance", IndexSet::from_iter([opus.clone()]))]);
        let plan =
            |scan: &Scan, outside: &[&Profile], group: &[Option<Text>], line: &[Option<Text>]| {
                let profile = &scan.profiles[0];
                let percent = profile.compaction.percent.as_ref().unwrap();
                super::reowned(
                    &[profile],
                    outside,
                    &ran,
                    percent,
                    100_000,
                    group,
                    line.iter(),
                )
            };
        let alone = std::slice::from_ref(&opus);
        assert!(plan(&scan, &[], alone, alone).unkept.is_empty());
        // Requests with no recorded model may sit under the override too.
        let unkept = plan(&scan, &[], alone, &[opus.clone(), None]).unkept;
        assert!(unkept[0].contains("no recorded model"), "{unkept:?}");
        // Another line that reads the same file moves with it.
        let mut other = scan.profiles[0].clone();
        other.id = "t3-instance".into();
        let moved = "does not keep claude-opus-5-5: it would compact at 100000 on t3-instance instead of 200000";
        let unkept = plan(&scan, &[&other], alone, alone).unkept;
        assert!(unkept.iter().any(|u| u.contains(moved)), "{unkept:?}");
        // Even when it names the file through a symlink.
        #[cfg(unix)]
        {
            let w = crate::test_support::Workspace::new();
            let real = w.home.join("settings.json");
            std::fs::write(&real, "{}").unwrap();
            let link = w.home.join("linked.json");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let mut linked = scan.clone();
            linked.profiles[0].compaction = controls(
                Harness::Claude,
                rows.clone(),
                &Env::default(),
                &real.display().to_string(),
            );
            other.compaction = controls(
                Harness::Claude,
                rows.clone(),
                &Env::default(),
                &link.display().to_string(),
            );
            let unkept = plan(&linked, &[&other], alone, alone).unkept;
            assert!(unkept.iter().any(|u| u.contains(moved)), "{unkept:?}");
        }
        let project = |home: &Value, own: Value| {
            let mut idle = crate::controls::idle_controls(&[], &Env::default()).unwrap();
            idle.compaction = Some(layered(home, &own));
            Some(IndexMap::from_iter([("/project".into(), idle)]))
        };
        // A recorded project that resolves each model's window as the home does needs no
        // row of its own, even with an empty row of its own.
        scan.profiles[0].idle_directories =
            project(&rows, json!({"modelSettings": {"claude-haiku-5-5": {}}}));
        assert!(plan(&scan, &[], alone, alone).unkept.is_empty());
        // A recorded project's own window outranks the home file's rows.
        scan.profiles[0].idle_directories = project(&rows, json!({"autoCompactWindow": 500000}));
        let unkept = plan(&scan, &[], alone, alone).unkept;
        assert!(
            unkept
                .iter()
                .any(|u| u.contains("it would compact at 500000 in /project instead of 100000")),
            "{unkept:?}"
        );
        // Lifting a window variable can uncover a project's own window it hid.
        let lifted = json!({
            "env": {key: "50", window: "400000"},
            "modelSettings": {"claude-haiku-5-5": {"autoCompactWindow": 300000}},
        });
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            lifted.clone(),
            &Env::default(),
            "settings.json",
        );
        let both = [opus.clone(), haiku.clone()];
        scan.profiles[0].idle_directories = None;
        assert!(plan(&scan, &[], alone, &both).unkept.is_empty());
        scan.profiles[0].idle_directories = project(&lifted, json!({"autoCompactWindow": 500000}));
        let unkept = plan(&scan, &[], alone, &both).unkept;
        assert!(
            unkept
                .iter()
                .any(|u| u.contains("claude-opus-5-5: it would compact at 500000 in /project")),
            "{unkept:?}"
        );
        scan.profiles[0].idle_directories = None;
        // A model that shares the target's row cannot keep its trigger.
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            rows.clone(),
            &Env::default(),
            "settings.json",
        );
        let dated = Some(Text::from("claude-opus-5-5-20261101"));
        let unkept = plan(
            &scan,
            &[],
            std::slice::from_ref(&dated),
            &[dated.clone(), opus.clone()],
        )
        .unkept;
        assert!(
            unkept
                .iter()
                .any(|u| u.contains("does not keep claude-opus-5-5-20261101")),
            "{unkept:?}"
        );
        // A model with an exact row of its own is pinned there, even an empty one.
        let exact = json!({
            "env": {key: "50"},
            "autoCompactWindow": 300000,
            "modelSettings": {"claude-haiku-5-5-20261101": {}},
        });
        scan.profiles[0].compaction =
            controls(Harness::Claude, exact, &Env::default(), "settings.json");
        let dated_haiku = Some(Text::from("claude-haiku-5-5-20261101"));
        let reowned = plan(&scan, &[], alone, &[opus.clone(), dated_haiku]);
        assert!(reowned.unkept.is_empty(), "{:?}", reowned.unkept);
        assert!(planned(&reowned).contains(&(
            "settings.json:modelSettings.claude-haiku-5-5-20261101.autoCompactWindow".into(),
            Some(150_000)
        )));

        // A project whose override differs from the home's leaves the comparison unpriced.
        let mut idle = crate::controls::idle_controls(&[], &Env::default()).unwrap();
        idle.compaction = Some(controls(
            Harness::Claude,
            json!({"env": {key: "30"}}),
            &Env::default(),
            "project.json",
        ));
        scan.profiles[0].compaction = controls(
            Harness::Claude,
            json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}}}),
            &Env::default(),
            "settings.json",
        );
        scan.profiles[0].idle_directories = None;
        crate::controls::tune_windows(&mut scan);
        assert!(checks(&scan)[0].base.savings_usd.is_some());
        scan.profiles[0].idle_directories = Some(IndexMap::from_iter([("/project".into(), idle)]));
        crate::controls::tune_windows(&mut scan);
        let check = &checks(&scan)[0];
        assert_eq!(check.base.savings_usd, None);
        assert!(
            check
                .base
                .uncertainty
                .iter()
                .any(|u| u.contains("differently from the home")),
            "{:?}",
            check.base.uncertainty
        );
    }

    #[test]
    fn an_unset_window_is_priced_against_its_tuned_default() {
        let mut scan = data(4);
        scan.profiles[0].compaction =
            controls(Harness::Claude, json!({}), &Env::default(), "settings.json");
        assert_eq!(checks(&scan)[0].base.action, Action::Advisory);
        crate::controls::tune_windows(&mut scan);
        let observed = &checks(&scan)[0];
        assert_eq!(observed.base.current, Some(300000));
        assert_eq!(
            observed.base.owner,
            "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow"
        );
        assert_ne!(observed.base.action, Action::Advisory);
        assert!(observed.base.savings_usd.is_some());

        scan.events[0].trigger = Some("manual".into());
        scan.profiles[0].compaction.tuned.clear();
        crate::controls::tune_windows(&mut scan);
        let documented = &checks(&scan)[0];
        assert_eq!(documented.base.current, Some(967_000));
        assert!(documented.unset);
        assert!(documented.base.assumptions[0].contains("documented default"));
        assert_ne!(documented.base.action, Action::Advisory);
    }

    #[test]
    fn checks_match_the_typescript_recommendations() {
        type Expected = (
            Option<i64>,
            Action,
            Option<f64>,
            &'static [(i64, Option<f64>)],
        );
        let expected: [(&str, Expected); 17] = [
            (
                "codexOld",
                // The 20k window is extrapolated over its three unpriced parts, and loses.
                (
                    Some(400000),
                    Action::Keep,
                    Some(0.0),
                    &[(20000, Some(-0.7625)), (400000, Some(0.0))],
                ),
            ),
            (
                "since",
                (
                    Some(100000),
                    Action::Change,
                    Some(1.31),
                    &[(100000, Some(1.31)), (400000, Some(0.0))],
                ),
            ),
            (
                "base",
                (
                    Some(100000),
                    Action::Change,
                    Some(1.96),
                    &[(100000, Some(1.96)), (400000, Some(0.0))],
                ),
            ),
            (
                "one",
                (
                    Some(100000),
                    Action::Change,
                    Some(0.01),
                    &[(100000, Some(0.01)), (400000, Some(0.0))],
                ),
            ),
            (
                "larger",
                (
                    Some(400000),
                    Action::Keep,
                    Some(0.0),
                    &[(100000, Some(-0.01)), (400000, Some(0.0))],
                ),
            ),
            (
                "current",
                (
                    Some(100000),
                    Action::Keep,
                    Some(0.0),
                    &[(100000, Some(0.0))],
                ),
            ),
            (
                "codex",
                (
                    Some(20000),
                    Action::Change,
                    Some(4.5702),
                    &[
                        (20000, Some(4.5702)),
                        (272000, Some(4.5702)),
                        (400000, Some(0.0)),
                    ],
                ),
            ),
            (
                "warm1h",
                (
                    Some(100000),
                    Action::Change,
                    Some(1.466),
                    &[(100000, Some(1.466)), (400000, Some(0.0))],
                ),
            ),
            (
                "multipart",
                (
                    Some(100000),
                    Action::Change,
                    Some(0.426),
                    &[(100000, Some(0.426)), (400000, Some(0.0))],
                ),
            ),
            (
                "attempt",
                (
                    Some(100000),
                    Action::Change,
                    Some(0.062),
                    &[(100000, Some(0.062)), (400000, Some(0.0))],
                ),
            ),
            (
                "unknownSmall",
                (
                    Some(100000),
                    Action::Change,
                    Some(1.96),
                    &[(100000, Some(1.96)), (400000, Some(0.0))],
                ),
            ),
            (
                "unknownMissing",
                (
                    Some(100000),
                    Action::Change,
                    Some(2.352),
                    &[(100000, Some(2.352)), (400000, None)],
                ),
            ),
            (
                "copies",
                (
                    Some(100000),
                    Action::Change,
                    Some(21.168),
                    &[(100000, Some(21.168)), (400000, None)],
                ),
            ),
            (
                "historical",
                (
                    Some(100000),
                    Action::Change,
                    Some(1.96),
                    &[(100000, Some(1.96)), (400000, Some(0.0))],
                ),
            ),
            (
                "unlinked",
                (
                    None,
                    Action::Advisory,
                    None,
                    &[(100000, None), (400000, Some(0.0))],
                ),
            ),
            (
                "skipped",
                // Each unreadable line is one more part, extrapolated over like an unpriced one.
                (
                    Some(100000),
                    Action::Change,
                    Some(3921.96),
                    &[(100000, Some(3921.96)), (400000, None)],
                ),
            ),
            (
                "shared",
                (
                    Some(100000),
                    Action::Change,
                    Some(2.15381),
                    &[(100000, Some(2.15381)), (400000, Some(0.0))],
                ),
            ),
        ];
        for (name, (recommended, action, savings, windows)) in expected {
            // An explicit --since bounds the window instead of the first selected request.
            let since = (name == "since").then_some(2 * HOUR);
            let result = checks_since(&scenario(name), since);
            assert_eq!(result.len(), 1, "{name}");
            let check = &result[0];
            assert_eq!(check.base.recommended, recommended, "{name}");
            assert_eq!(check.base.action, action, "{name}");
            match savings {
                Some(s) => near(check.base.savings_usd, s),
                None => assert_eq!(check.base.savings_usd, None, "{name}"),
            }
            assert_eq!(check.scenarios.len(), windows.len(), "{name}");
            for (scenario, &(window, savings)) in check.scenarios.iter().zip(windows) {
                assert_eq!(scenario.window, window, "{name}");
                match savings {
                    Some(s) => near(scenario.savings_usd, s),
                    None => assert_eq!(scenario.savings_usd, None, "{name} {window}"),
                }
                // A margin exactly when some parts, but not all, were priced.
                let c = scenario.coverage;
                assert_eq!(
                    scenario.margin.is_some(),
                    c.priced > 0 && c.priced < c.total,
                    "{name} {window}"
                );
            }
        }
    }

    #[test]
    fn an_assumed_tier_decides_only_when_every_session_goes_one_way() {
        let untiered = |mut scan: Scan| {
            for p in scan.requests.iter_mut().flat_map(|r| &mut r.parts) {
                p.tier = None;
                p.speed = None;
            }
            scan
        };
        let tiered = scenario("codex");
        let recorded = &checks(&tiered)[0];
        assert!(recorded.base.recommended.is_some());
        // Every changed request is in one session, which saves at any tier.
        let result = &checks(&untiered(tiered.clone()))[0];
        assert_eq!(result.base.recommended, recorded.base.recommended);
        assert_eq!(result.base.savings_usd, recorded.base.savings_usd);
        assert!(result.base.assumptions.iter().any(|s| s == TIER_SIGNS));
        assert!(
            !result
                .base
                .uncertainty
                .iter()
                .any(|s| s == TIER_SENSITIVITY)
        );

        // A session whose only request reads its 300k context from the cache pays for a
        // summary under the smaller window and saves nothing.
        let mut mixed = tiered;
        let mut warm = mixed.requests.last().unwrap().clone();
        warm.id = "warm".into();
        warm.session = "warm".into();
        warm.parts[0].usage = Usage {
            read: Some(300000),
            write: Some(0),
            ..warm.parts[0].usage
        };
        mixed.requests.push(warm);
        // The 20k window's saving with each session's requests billed at a recorded tier.
        let at_tiers = |scan: &Scan, tiers: &[(&str, &str)]| {
            let mut scan = scan.clone();
            for r in &mut scan.requests {
                let tier = tiers
                    .iter()
                    .find(|(session, _)| *session == &*r.session)
                    .map_or("default", |(_, tier)| *tier);
                for p in &mut r.parts {
                    p.tier = Some(tier.into());
                    p.speed = None;
                }
            }
            let check = &checks(&scan)[0];
            let window = check.scenarios.iter().find(|s| s.window == 20000);
            window.and_then(|s| s.savings_usd).unwrap()
        };
        // Repriced through the real pipeline, no tier on the saving session reverses it.
        for tier in ["default", "fast", "ultrafast"] {
            let tiers = [("sample", tier), ("session", tier)];
            assert!(at_tiers(&mixed, &tiers) > 0.0, "{tier}");
        }
        // It loses less than the other saves, so with recorded tiers the window still wins.
        let recorded = &checks(&mixed)[0];
        assert_eq!(recorded.base.recommended, Some(20000));
        assert!(recorded.base.savings_usd < result.base.savings_usd);
        // At an assumed tier, a dearer tier on the warm session could reverse it, and does.
        // A summary takes its price from a sample on its session's tier, so give one an
        // ultrafast sample to bill the warm session's summary with its requests.
        let mut fast = mixed.clone();
        for id in ["summary", "sample-resume"] {
            let mut r = fast.requests.iter().find(|r| &*r.id == id).unwrap().clone();
            r.id = format!("{id}-fast").into();
            r.session = "sample-fast".into();
            fast.requests.push(r);
        }
        let mut sample = fast.events[0].clone();
        sample.id = "sample-boundary-fast".into();
        sample.request = Some("summary-fast".into());
        sample.origins = vec![Origin {
            session: "sample-fast".into(),
            location: sample.location.clone(),
        }]
        .into();
        sample.session = "sample-fast".into();
        fast.events.push(sample);
        assert!(at_tiers(&fast, &[("sample-fast", "ultrafast")]) > 0.0);
        let dear = [("sample-fast", "ultrafast"), ("warm", "ultrafast")];
        assert!(at_tiers(&fast, &dear) < 0.0);
        let result = &checks(&untiered(mixed))[0];
        assert_eq!(result.base.action, Action::Advisory);
        assert_eq!(result.base.recommended, None);
        assert_eq!(result.base.savings_usd, None);
        assert_eq!(result.base.monthly_savings_usd, None);
        assert_eq!(result.base.break_even, None);
        assert!(
            result
                .base
                .uncertainty
                .iter()
                .any(|s| s == TIER_SENSITIVITY)
        );
        assert!(!result.base.assumptions.iter().any(|s| s == TIER_SIGNS));
        assert!(
            result
                .scenarios
                .iter()
                .any(|s| s.savings_usd.is_some_and(|v| v > 0.0))
        );
        assert!(result.baseline_cost.total_usd.is_some());
    }

    #[test]
    fn unused_pre_window_tiers_do_not_block_a_recorded_window() {
        let mut scan = scenario("codex");
        let expected = checks_since(&scan, Some(0))[0].base.recommended;
        assert!(expected.is_some());
        let mut unrelated = scan.requests.last().unwrap().clone();
        unrelated.id = "old-unrelated".into();
        unrelated.session = "old-unrelated".into();
        unrelated.time = -2000;
        unrelated.end_time = -2000;
        unrelated.parts[0].tier = None;
        scan.requests.insert(0, unrelated);
        let result = &checks_since(&scan, Some(0))[0];
        assert_eq!(result.base.recommended, expected);
        assert!(
            !result
                .base
                .uncertainty
                .iter()
                .any(|s| s == TIER_SENSITIVITY)
        );
    }

    #[test]
    fn net_winner_prices_summary_and_new_prefix_once() {
        let check = &checks(&data(4))[0];
        assert_eq!(check.base.current, Some(400000));
        assert_eq!(
            check.base.owner,
            "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow"
        );
        let scenario = &check.scenarios[0];
        near(
            Some(
                check.baseline_cost.total_usd.unwrap().to_f64()
                    - scenario.cost.total_usd.unwrap().to_f64(),
            ),
            1.96,
        );
        assert_eq!(scenario.added.len(), 1);
        let added = &scenario.added[0];
        near(added.summary_cost.total_usd.map(Usd::to_f64), 0.64);
        near(added.prefix_cost.total_usd.map(Usd::to_f64), 0.1);
        assert_eq!(
            (
                added.input_tokens,
                added.summary_tokens,
                added.prefix_tokens
            ),
            (150000, 2000, 20000)
        );
        assert_eq!(
            added.basis,
            [CompactionBasis {
                event: "sample-boundary".into(),
                request: "sample-resume".into(),
            }]
        );
        near(check.observed_summary_cost.total_usd.map(Usd::to_f64), 1.24);
        assert!(
            check
                .base
                .break_even
                .as_deref()
                .unwrap()
                .starts_with("$1.9600 of")
        );
        near(scenario.sensitivity.reread_break_even_usd, 1.96);
        assert_eq!(check.ttls.main, Some(Ttl::FiveMinutes));
        assert_eq!(check.base.since, Some(0));
        assert_eq!(check.base.requests, 5);
    }

    #[test]
    fn unpriced_sessions_and_unknown_iterations_stay_separate_pairs() {
        let missing = &checks(&scenario("unknownMissing"))[0].scenarios[0];
        assert_eq!(missing.coverage.total - missing.coverage.priced, 1);
        let copies = &checks(&scenario("copies"))[0].scenarios[0];
        assert_eq!(copies.added.len(), 10);
        assert_eq!(copies.coverage.total - copies.coverage.priced, 4);
        let historical = &checks(&scenario("historical"))[0];
        assert!(
            historical
                .base
                .uncertainty
                .iter()
                .any(|u| u.starts_with("historical recorded limits differ"))
        );
        let shared = &checks(&scenario("shared"))[0];
        assert_eq!(shared.base.owner, "settings.json:autoCompactWindow");
        // Equal times order by id, so the haiku resume replays first.
        assert_eq!(
            shared.models,
            [
                Some("claude-haiku-5-5".into()),
                Some("claude-opus-5-5".into())
            ]
        );
    }

    fn sample_scan() -> (Vec<Request>, Vec<StructuralEvent>) {
        let s = data(2);
        (s.requests, s.events)
    }

    fn samples_of<'a>(
        requests: &'a [Request],
        events: &'a [StructuralEvent],
        summaries: &[CompactionCharge],
    ) -> CompactionSamples<'a> {
        let requests: Vec<&Request> = requests.iter().collect();
        let events: Vec<&StructuralEvent> = events.iter().collect();
        compaction_samples(&requests, &events, summaries)
    }

    #[test]
    fn antigravity_windows_are_priced_only_where_least_and_most_savings_agree() {
        let run = |savings: Option<f64>, old: bool| Run {
            cost: zero_cost(),
            baseline_comparison_cost: zero_cost(),
            comparison_cost: zero_cost(),
            savings_usd: savings,
            margin: None,
            signs: Signs::default(),
            coverage: Coverage::default(),
            added: vec![],
            affected: 0,
            cache_evidence: vec![],
            acts: false,
            old,
        };
        let pairs = [
            (Some(2.0), Some(1.0), Some(1.0)),
            (Some(-1.0), Some(-3.0), Some(-3.0)),
            (Some(0.0), Some(-1.0), Some(-1.0)),
            (Some(1.0), Some(-1.0), None),
            (None, Some(1.0), None),
            (Some(1.0), None, None),
        ];
        let least = pairs.iter().map(|&(l, _, _)| run(l, false)).collect();
        let most = pairs.iter().map(|&(_, m, _)| run(m, true)).collect();
        let [agreed, ..] = agree([least, vec![], vec![]], [most, vec![], vec![]]);
        for (run, (_, _, expected)) in agreed.iter().zip(pairs) {
            assert_eq!(run.savings_usd, expected);
            assert!(run.old);
        }
        // Disagreement says why it is unpriced.
        assert_eq!(
            agreed[3].comparison_cost.unknown,
            vec![FRESH_DISAGREE.to_string()]
        );
    }

    #[test]
    fn samples_link_billed_summary_and_first_resumed_request() {
        let (requests, events) = sample_scan();
        let samples = samples_of(&requests, &events, &[]);
        assert_eq!(samples.samples.len(), 1);
        let s = &samples.samples[0];
        assert_eq!(
            (s.event.id.to_string(), &*s.request.id, s.output, s.prefix),
            ("sample-boundary".to_string(), "sample-resume", 2000, 20000)
        );
        assert_eq!(s.summary.kind, PartKind::Compaction);
        // A charge without a request falls back to the event's own link.
        let unlinked = CompactionCharge {
            event: "sample-boundary".into(),
            request: None,
            evidence: Evidence::Estimated,
            cost: zero_cost(),
            ttl_cost: PerTtl {
                five_minutes: zero_cost(),
                one_hour: zero_cost(),
            },
            assumptions: vec![],
        };
        assert_eq!(
            samples_of(&requests, &events, std::slice::from_ref(&unlinked))
                .samples
                .len(),
            1
        );
        // A charge naming another request wins over the event's link.
        let other = CompactionCharge {
            request: Some("large-0".into()),
            ..unlinked
        };
        assert!(samples_of(&requests, &events, &[other]).samples.is_empty());
    }

    #[test]
    fn an_incomplete_summary_does_not_calibrate_new_summaries() {
        let (mut requests, events) = sample_scan();
        let mut unknown = requests[0].parts[1].clone();
        unknown.kind = PartKind::UnknownCompaction;
        requests[0].parts.push(unknown);
        assert!(samples_of(&requests, &events, &[]).samples.is_empty());
    }

    /// Two tierless summaries calibrate alike only when both take the standard fallback.
    #[test]
    fn a_summary_that_takes_the_standard_fallback_differs_from_one_that_cannot() {
        let (requests, events) = sample_scan();
        let tierless = |priority: bool| {
            let mut requests = requests.clone();
            for p in requests.iter_mut().flat_map(|r| r.parts.iter_mut()) {
                p.tier = None;
            }
            if priority {
                requests[0].parts[0].tier = Some("priority".into());
            }
            requests
        };
        let (standard, priority) = (tierless(false), tierless(true));
        let standard = samples_of(&standard, &events, &[]).samples;
        let priority = samples_of(&priority, &events, &[]).samples;
        assert!(assumed_tier(
            standard[0].summary_request,
            standard[0].summary
        ));
        assert!(!assumed_tier(
            priority[0].summary_request,
            priority[0].summary
        ));
        assert!(Calibration::new(vec![standard[0].clone(), standard[0].clone()]).uniform);
        assert!(!Calibration::new(vec![standard[0].clone(), priority[0].clone()]).uniform);
    }

    #[test]
    fn a_repeated_event_calibrates_every_replay_from_its_last_record() {
        let (mut requests, mut events) = sample_scan();
        let input = requests[0].parts[1].usage.input.expect("summary input");
        // The first record says the summary read only the compacted context; a later record
        // of the same boundary leaves 500 tokens of instructions.
        events[0].pre_tokens = Some(input);
        let mut later = events[0].clone();
        later.pre_tokens = Some(input - 500);
        events.push(later);
        let samples = samples_of(&requests, &events, &[]);
        assert!(!samples.samples.is_empty());
        for s in &samples.samples {
            assert!(std::ptr::eq(s.event, &events[1]));
        }
        let (r, p) = (&requests[0], &requests[0].parts[0]);
        let window = samples.cohort(r, p).expect("window calibration");
        let idle = samples.idle(r, p).expect("idle calibration");
        for c in [window, idle] {
            assert_eq!((c.median.overhead, c.larger.overhead), (500, 500));
            assert_eq!((c.median.output, c.median.prefix), (2000, 20000));
            assert!(c.uniform);
        }
        // Idle replays also need the client version, which window replays ignore.
        requests[0].version = None;
        let samples = samples_of(&requests, &events, &[]);
        let (r, p) = (&requests[0], &requests[0].parts[0]);
        assert!(samples.cohort(r, p).is_some());
        assert!(samples.idle(r, p).is_none());
    }

    #[test]
    fn samples_take_only_the_first_resumed_request_before_the_next_boundary() {
        let (mut requests, mut events) = sample_scan();
        // The first message request after the boundary is multipart: no later request substitutes.
        let mut multipart = at("multipart", "sample", 500);
        multipart.parts.push(multipart.parts[0].clone());
        requests.insert(0, multipart);
        assert!(samples_of(&requests, &events, &[]).samples.is_empty());
        requests.remove(0);
        // A later boundary in the same session ends the search before the resumed request.
        let mut next = boundary();
        next.id = "next".into();
        next.time = 900;
        next.request = None;
        events.push(next);
        let samples = samples_of(&requests, &events, &[]);
        assert!(samples.samples.is_empty());
        // Unless it shares no session alias with the first.
        events[1].origins[0].session = "elsewhere".into();
        assert_eq!(samples_of(&requests, &events, &[]).samples.len(), 1);
    }

    #[test]
    fn samples_need_event_model_metadata_and_measured_positive_prefixes() {
        let (requests, mut events) = sample_scan();
        events[0].model = None;
        assert_eq!(samples_of(&requests, &events, &[]).samples.len(), 1);
        events[0].pricing = None;
        assert!(samples_of(&requests, &events, &[]).samples.is_empty());
        let (mut requests, events) = sample_scan();
        requests[0].evidence = RequestEvidence::Estimated;
        assert!(samples_of(&requests, &events, &[]).samples.is_empty());
        let (mut requests, events) = sample_scan();
        requests[0].parts[1].usage.output = Some(0);
        assert!(samples_of(&requests, &events, &[]).samples.is_empty());
    }

    /// A naive scan to check the real one against, quadratic but obviously first-match.
    fn naive_samples(
        requests: &[&Request],
        events: &[&StructuralEvent],
        summaries: &[CompactionCharge],
    ) -> Vec<(Id, Text)> {
        let mut result = vec![];
        let boundaries: Vec<&&StructuralEvent> = events
            .iter()
            .filter(|e| e.kind == EventKind::Compaction)
            .collect();
        for event in &boundaries {
            let aliases: HashSet<&str> = event.origins.iter().map(|o| &*o.session).collect();
            let next_boundary = boundaries
                .iter()
                .filter(|e| {
                    e.time > event.time && e.origins.iter().any(|o| aliases.contains(&*o.session))
                })
                .map(|e| e.time)
                .min();
            let next = requests.iter().find(|r| {
                aliases.contains(&*r.session)
                    && r.time > event.time
                    && next_boundary.is_none_or(|b| r.time < b)
                    && r.parts.iter().any(is_message)
            });
            let Some(next) = next else { continue };
            if next.parts.iter().filter(|p| is_message(p)).count() != 1 {
                continue;
            }
            let p = next.parts.iter().find(|p| is_message(p)).unwrap();
            if event
                .model
                .as_deref()
                .or(event.pricing.as_ref().and_then(|x| x.model.as_deref()))
                != p.model.as_deref()
            {
                continue;
            }
            if prefix(next.harness, &p.usage).is_none_or(|s| s <= 0) {
                continue;
            }
            let charge = summaries.iter().find(|c| c.event == event.id);
            let key = charge
                .and_then(|c| c.request.clone())
                .or(event.request.clone());
            let linked = requests.iter().rev().find(|r| Some(&r.id) == key.as_ref());
            let Some(linked) = linked else { continue };
            let parts: Vec<_> = linked
                .parts
                .iter()
                .filter(|p| p.kind == PartKind::Compaction)
                .collect();
            if parts.len() != 1 || parts[0].usage.output.is_none_or(|o| o <= 0) {
                continue;
            }
            result.push((event.id.clone(), next.id.clone()));
        }
        result
    }

    #[test]
    fn indexed_samples_match_the_first_match_scan() {
        let mut seed: u64 = 7;
        let mut next = move |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..200 {
            let sessions = ["a", "b", "c"];
            let mut requests = vec![];
            for i in 0..12 {
                let mut r = at(
                    &format!("r{}", next(8)),
                    sessions[next(3) as usize],
                    next(10) as Millis * 100,
                );
                r.parts[0].usage = writes(next(3) as i64 * 1000);
                match next(5) {
                    0 => r.parts[0].kind = PartKind::Compaction,
                    1 => r.parts.push(BillingPart {
                        kind: PartKind::Compaction,
                        usage: usage(0, 0, next(2) as i64 * 100, Ttl::FiveMinutes, 1000),
                        ..r.parts[0].clone()
                    }),
                    2 => r.parts.push(r.parts[0].clone()),
                    _ => {}
                }
                r.id = format!("{}-{i}", r.id).into();
                requests.push(r);
            }
            let mut events = vec![];
            for i in 0..4 {
                let mut e = boundary();
                e.id = format!("e{i}").into();
                e.time = next(10) as Millis * 100 + 50;
                e.origins[0].session = sessions[next(3) as usize].into();
                if next(2) == 0 {
                    let mut extra = e.origins[0].clone();
                    extra.session = sessions[next(3) as usize].into();
                    e.origins.push(extra);
                }
                e.request = Some(requests[next(12) as usize].id.clone());
                events.push(e);
            }
            for sorted in [false, true] {
                if sorted {
                    requests.sort_by_key(|r| r.time);
                }
                let refs: Vec<&Request> = requests.iter().collect();
                let events: Vec<&StructuralEvent> = events.iter().collect();
                let indexed: Vec<(Id, Text)> = compaction_samples(&refs, &events, &[])
                    .samples
                    .iter()
                    .map(|s| (s.event.id.clone(), s.request.id.clone()))
                    .collect();
                assert_eq!(indexed, naive_samples(&refs, &events, &[]));
            }
        }
    }

    fn window_options<'a>(
        events: &'a WindowEvents<'a>,
        estimates: &'a IndexMap<Text, UsageEstimate>,
        catalog: &'a Catalog,
        samples: &'a CompactionSamples<'a>,
    ) -> WindowOptions<'a> {
        WindowOptions {
            events,
            estimates,
            catalog,
            samples,
            since: 0,
            ttls: PerBucket {
                main: Some(Ttl::FiveMinutes),
                subagent: Some(Ttl::FiveMinutes),
            },
            fresh: Default::default(),
        }
    }

    #[test]
    fn replay_windows_without_a_value_returns_inputs_unapplied() {
        let s = data(2);
        let catalog = prices();
        let estimates = IndexMap::default();
        let events = WindowEvents::new(&s.events);
        let samples = samples_of(&s.requests, &s.events, &[]);
        let options = window_options(&events, &estimates, &catalog, &samples);
        let models = [Some(Text::from("claude-opus-5-5"))];
        let result = replay_windows(
            &s.requests,
            &[WindowSetting {
                value: None,
                models: &models,
            }],
            &options,
        );
        assert!(!result.applied);
        assert!(
            result
                .requests
                .iter()
                .all(|r| matches!(r, Modeled::Recorded(_)))
        );
        let applied = replay_windows(
            &s.requests,
            &[WindowSetting {
                value: Some(100000),
                models: &models,
            }],
            &options,
        );
        assert!(applied.applied);
        // Only the two affected requests are copied; the rest stay borrowed.
        let owned: Vec<&str> = applied
            .requests
            .iter()
            .filter(|r| matches!(r, Modeled::Changed(_)))
            .map(|r| &*r.id)
            .collect();
        assert_eq!(owned, ["large-0", "large-1"]);
        assert_eq!(applied.added.len(), 1);
        assert_eq!(applied.events.len(), 1);
        assert_eq!(applied.events[0].id.to_string(), "modeled:large-0:0");
        assert_eq!(applied.requests[1].parts[0].usage.input, Some(20000));
        // The second request keeps the removed context; its expired prefix is rewritten cold.
        assert_eq!(applied.requests[2].parts[0].usage.write, Some(20000));
        assert!(applied.errors.is_empty());
    }

    #[test]
    fn a_bailed_out_part_still_updates_the_session_state() {
        let mut s = data(1);
        let mut unknown = at("unknown-prefix", "session", HOUR + 1000);
        unknown.parts[0].usage = writes(160000);
        unknown.parts[0].usage.read = None;
        let mut smaller = at("smaller", "session", HOUR + 2000);
        smaller.parts[0].usage = writes(140000);
        s.requests.extend([unknown, smaller]);
        let catalog = prices();
        let estimates = IndexMap::default();
        let events = WindowEvents::new(&s.events);
        let samples = samples_of(&s.requests, &s.events, &[]);
        let options = window_options(&events, &estimates, &catalog, &samples);
        let models = [Some(Text::from("claude-opus-5-5"))];
        let result = replay_windows(
            &s.requests,
            &[WindowSetting {
                value: Some(100000),
                models: &models,
            }],
            &options,
        );
        // The missing prefix fails, and its cleared input then hides the later decrease.
        assert_eq!(
            result.errors,
            ["missing input/cache geometry or iteration semantics can affect window eligibility"]
        );
        assert_eq!(result.uncertain.get("session"), Some(&(HOUR + 1000)));
    }

    #[test]
    fn median_rounds_even_counts_up() {
        assert_eq!(median(vec![3, 1, 2]), 2);
        assert_eq!(median(vec![1, 4]), 3);
        assert_eq!(median(vec![1, 2]), 2);
    }

    #[test]
    fn skipped_lines_sum_the_profile_snapshots() {
        let s = scenario("skipped");
        assert_eq!(skipped_lines(&s, &["profile".into()]), 10000);
        assert_eq!(skipped_lines(&s, &["other".into()]), 0);
    }

    /// Includes an inert first window.
    #[test]
    fn replay_windows_applies_estimates_in_the_first_pass_and_chains_later_ones() {
        let mut scan = scenario("attempt");
        scan.requests[3].time = scan.requests[2].time + 60000;
        let catalog = prices();
        let estimates = estimate_usage(&scan);
        let mut requests: Vec<&Request> = scan.requests.iter().collect();
        requests.sort_by_key(|r| r.time);
        let events: Vec<&StructuralEvent> = scan.events.iter().collect();
        let samples = compaction_samples(&requests, &events, &[]);
        let index = WindowEvents::new(events.iter().copied());
        let options = window_options(&index, &estimates, &catalog, &samples);
        let models = [Some(Text::from("claude-opus-5-5"))];
        let windows = [Some(200000), None, Some(100000)].map(|value| WindowSetting {
            value,
            models: &models,
        });
        let result = replay_windows(requests.iter().copied(), &windows, &options);
        let geometry: Vec<_> = result
            .requests
            .iter()
            .map(|r| {
                let u = r.parts[0].usage;
                (&*r.id, r.evidence, u.input, u.read, u.write)
            })
            .collect();
        assert_eq!(
            geometry,
            [
                (
                    "sample-resume",
                    RequestEvidence::Measured,
                    Some(20000),
                    Some(0),
                    Some(20000)
                ),
                (
                    "large-0",
                    RequestEvidence::Measured,
                    Some(20000),
                    Some(0),
                    Some(20000)
                ),
                (
                    "attempt",
                    RequestEvidence::Estimated,
                    Some(20000),
                    Some(20000),
                    Some(0)
                ),
                (
                    "large-1",
                    RequestEvidence::Measured,
                    Some(20000),
                    Some(20000),
                    Some(0)
                ),
            ]
        );
        assert_eq!(result.added.len(), 1);
        near(
            result.added[0].summary_cost.total_usd.map(Usd::to_f64),
            0.64,
        );
        near(result.added[0].prefix_cost.total_usd.map(Usd::to_f64), 0.1);
        assert!(result.errors.is_empty() && result.uncertain.is_empty());
        let affected: Vec<&str> = result.affected.iter().map(|a| &**a).collect();
        assert_eq!(affected, ["large-0", "attempt", "large-1"]);
        let modeled: Vec<_> = result
            .events
            .iter()
            .map(|e| (e.id.to_string(), e.time))
            .collect();
        assert_eq!(modeled, [("modeled:large-0:0".to_string(), HOUR)]);
        assert_eq!(result.estimated_parts.len(), 3);
    }

    /// Compaction tests, each through `analyze` (with the TTL checks it runs) and the text report.
    mod end_to_end {
        use super::{at, controls, data, near, usage, writes};
        use crate::controls::{CompactionSources, Env, compaction_controls, window_control};
        use crate::discovery::DiscoveryOptions;
        use crate::model::*;
        use crate::reader::{ScanOptions, scan};
        use crate::replay::{AnalyzeOptions, analyze};
        use crate::report::{ReportOptions, rendered as format_report};
        use crate::test_support::{Workspace, make_request, prices};
        use serde_json::{Map, Value, json};

        const NOW: Millis = 18_000_000;
        const HOUR: Millis = 3_600_000;

        fn report(scan: &Scan) -> Report {
            analyze(AnalyzeOptions {
                scan: scan.clone(),
                catalog: &prices(),
                since: None,
                now: NOW,
                max_cost_per_use_usd: 1.0,
                reading: None,
            })
            .unwrap()
        }

        fn windows(report: &Report) -> Vec<&CompactionCheck> {
            report
                .checks
                .iter()
                .filter_map(|c| match c {
                    CheckResult::Compaction(c) => Some(c),
                    _ => None,
                })
                .collect()
        }

        fn compaction(report: &Report) -> &CompactionCheck {
            windows(report)[0]
        }

        fn check(scan: &Scan) -> CompactionCheck {
            compaction(&report(scan)).clone()
        }

        fn text(report: &Report, width: Option<usize>, details: bool) -> String {
            format_report(
                report,
                ReportOptions {
                    width,
                    details,
                    ..ReportOptions::default()
                },
            )
        }

        fn window(check: &CompactionCheck, window: i64) -> &WindowScenario {
            check.scenarios.iter().find(|c| c.window == window).unwrap()
        }

        fn without_whitespace(text: &str) -> String {
            text.chars().filter(|c| !c.is_whitespace()).collect()
        }

        fn codex_usage(value: Value) -> Usage {
            crate::reader::usage(&value, Harness::Codex).unwrap()
        }

        fn object(value: Value) -> Map<String, Value> {
            value.as_object().cloned().unwrap()
        }

        fn scan_options(w: &Workspace) -> ScanOptions {
            let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
            ScanOptions {
                cache: None,
                discovery: DiscoveryOptions {
                    home: text(&w.home),
                    env: Env::default(),
                    claude_dirs: vec![],
                    codex_dirs: vec![],
                    opencode_dirs: vec![],
                    antigravity_dirs: vec![],
                    unreplayed: true,
                    t3_dirs: vec![],
                    managed_settings_file: text(&w.managed_settings_file()),
                    codex_system_config_file: text(&w.home.join("system.toml")),
                    codex_requirements_file: text(&w.home.join("requirements.toml")),
                    skills: true,
                    defaults: false,
                    billing: Default::default(),
                },
                since: None,
                reach: crate::reader::Reach::History,
                reading: None,
            }
        }

        // Net window winner prices summary and new prefix once, retaining observed summaries.
        #[test]
        fn net_window_winner_prices_summary_and_new_prefix_once_retaining_observed_summaries() {
            let report = report(&data(4));
            let check = compaction(&report);
            assert_eq!(check.base.action, Action::Change);
            assert_eq!(check.base.current, Some(400000));
            assert_eq!(check.base.recommended, Some(100000));
            assert_eq!(
                check.base.owner,
                "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow"
            );
            let scenario = window(check, 100000);
            near(scenario.savings_usd, 1.96);
            near(
                Some(
                    check.baseline_cost.total_usd.unwrap().to_f64()
                        - scenario.cost.total_usd.unwrap().to_f64(),
                ),
                1.96,
            );
            assert_eq!(scenario.added.len(), 1);
            near(
                scenario.added[0].summary_cost.total_usd.map(Usd::to_f64),
                0.64,
            );
            near(
                scenario.added[0].prefix_cost.total_usd.map(Usd::to_f64),
                0.1,
            );
            near(check.observed_summary_cost.total_usd.map(Usd::to_f64), 1.24);
            assert_eq!(
                scenario.added[0].basis,
                [CompactionBasis {
                    event: "sample-boundary".into(),
                    request: "sample-resume".into(),
                }]
            );
            assert!(text(&report, None, true).contains("compaction loses detail"));
            assert!(check.base.break_even.as_deref().unwrap().contains("1.9600"));
            near(scenario.sensitivity.reread_break_even_usd, 1.96);
            assert_eq!(check.ttls.main, Some(Ttl::FiveMinutes));
        }

        #[test]
        fn the_cap_is_priced_but_never_wins_even_where_it_saves_most() {
            // Every smaller candidate compacts a cached request before the cap would.
            let mut scan = data(6);
            let sizes = [150_000, 160_000, 170_000, 390_000, 450_000, 460_000];
            for (r, size) in scan.requests.iter_mut().skip(1).zip(sizes) {
                r.parts[0].usage = if size < 400_000 {
                    usage(1000, size - 1000, 10, Ttl::FiveMinutes, 0)
                } else {
                    writes(size)
                };
            }
            scan.profiles[0].compaction = controls(
                Harness::Claude,
                json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 600000}}}),
                &Env::default(),
                "synthetic/settings.json",
            );
            let c = check(&scan);
            let cap = c.cap.as_ref().unwrap();
            let recommended = c.base.recommended.unwrap();
            assert_ne!(recommended, cap.window);
            let best = window(&c, recommended);
            assert!(cap.savings_usd.unwrap() > best.savings_usd.unwrap());
            assert_eq!(c.base.savings_usd, best.savings_usd);
        }

        #[test]
        fn a_failed_replay_prices_none_of_its_sessions_summaries() {
            // 650k with only 200k cached compacts to 470k: the 600k window resumes there, and
            // every smaller candidate fails the session at that request.
            let mut scan = data(1);
            scan.requests[1].parts[0].usage = usage(200_000, 0, 10, Ttl::FiveMinutes, 450_000);
            scan.profiles[0].compaction = controls(
                Harness::Claude,
                json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 600000}}}),
                &Env::default(),
                "synthetic/settings.json",
            );
            let c = check(&scan);
            let failed: Vec<_> = c
                .scenarios
                .iter()
                .chain(&c.cap)
                .filter(|s| s.window < 470_000)
                .collect();
            assert!(failed.len() > 1 && c.cap.is_some());
            for s in failed {
                // Its parts and the 600k window's summary are the session's only pairs.
                assert_eq!(s.coverage.priced, 0, "{} {:?}", s.window, s.coverage);
                assert_eq!(s.savings_usd, None, "{}", s.window);
            }
            assert_ne!(c.base.action, Action::Change);
        }

        #[test]
        fn vibes_caps_a_window_past_the_maintainers_pick_apart_from_the_lines_verdict() {
            use crate::doctor::{Edit, How, Op, Patch};
            use crate::report::Origin;
            let mut scan = data(4);
            scan.profiles[0].compaction = controls(
                Harness::Claude,
                json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 600000}}}),
                &Env::default(),
                "synthetic/settings.json",
            );
            let mut report = report(&scan);
            let index = report
                .checks
                .iter()
                .position(|c| matches!(c, CheckResult::Compaction(_)))
                .unwrap();
            let check = compaction(&report);
            assert_eq!(
                (
                    check.base.current,
                    check.base.recommended,
                    check.base.action
                ),
                (Some(600_000), Some(100_000), Action::Change)
            );
            // The replay prices the cap apart from the candidates, which it never joins.
            assert_eq!(check.cap.as_ref().map(|s| s.window), Some(400_000));
            assert!(check.scenarios.iter().all(|s| s.window != 400_000));
            assert!(
                text(&report, None, true).contains(
                    "400000 tokens; 0 affected requests; 0 added compactions; vibes' cap, priced for its card and never recommended"
                )
            );
            let card = |report: &Report| {
                crate::report::advice(report, ReportOptions::default())
                    .into_iter()
                    .find(|i| i.name.starts_with("Auto-compact window"))
                    .unwrap()
            };
            let item = card(&report);
            assert_eq!(item.name, "Auto-compact window (claude-opus-5-5)");
            assert_eq!(item.value, "600k -> 400k");
            assert_eq!(
                item.text,
                "Set to 600k. Kixel would cap it at 400k for better output, not a smaller bill: a smaller window compacts sooner, so the model works from a shorter context. Anthropic's docs say accuracy and recall degrade as a context grows. doctor's auto-compact window line recommends 100k on cost. Against the 600k window, its replay of a 400k window changes no recorded request, so it costs the same at API prices. The cap is advice beside that line, not its verdict."
            );
            assert_eq!(
                item.sources,
                [
                    "Kixel's pick, for output quality rather than cost. Anthropic's docs on context rot:",
                    "https://platform.claude.com/docs/en/build-with-claude/context-windows",
                ]
            );
            assert!(!item.quiet);
            // The edit `doctor`'s line would make, at the cap.
            assert_eq!(
                item.how,
                Some(How::Edit(Patch {
                    file: "synthetic/settings.json".into(),
                    harness: Harness::Claude,
                    edits: vec![Edit {
                        path: vec![
                            "modelSettings".into(),
                            "claude-opus-5-5".into(),
                            "autoCompactWindow".into()
                        ],
                        value: json!(400_000),
                        op: Op::Set,
                    }],
                }))
            );
            // Once the walk writes the line's 100k, the window is under the cap.
            // The only window line, so only its own change moves it.
            let [after] = &item.after[..] else {
                panic!("{:?}", item.after)
            };
            assert_eq!(after.origins, [Origin::Check(index)]);
            assert_eq!(
                after.item.text,
                "doctor's auto-compact window line recommended 100k on cost, and the walk wrote it. That is at or under the 400k window Kixel caps it at, so there is nothing to change."
            );
            assert!(after.item.quiet && after.item.how.is_none());
            let wrote = crate::vibes::settled(vec![item.clone()], &after.origins);
            assert_eq!(wrote, [*after.item.clone()]);
            let declined = crate::vibes::settled(vec![item.clone()], &[Origin::Check(index + 1)]);
            assert_eq!(declined[0].after, []);
            assert_eq!(declined[0].text, item.text);
            // A replay that changed nothing but left a part unpriced does not claim equal costs.
            let CheckResult::Compaction(c) = &mut report.checks[index] else {
                unreachable!()
            };
            let cap = c.cap.as_mut().unwrap();
            cap.comparison_cost
                .unknown
                .push("synthetic unpriced part".into());
            assert!(!card(&report).text.contains("costs the same"));
            // A cap the replay priced says what it costs against the current window.
            let CheckResult::Compaction(c) = &mut report.checks[index] else {
                unreachable!()
            };
            let priced = c.cap.as_mut().unwrap();
            priced.savings_usd = Some(-0.5);
            priced.margin = Some(crate::model::Margin::Unmeasured);
            priced.affected_requests = 1;
            // The details print the cap's extrapolated estimate, so they explain the `~`.
            assert!(text(&report, None, true).contains(crate::report::TILDE));
            let CheckResult::Compaction(c) = &mut report.checks[index] else {
                unreachable!()
            };
            c.cap.as_mut().unwrap().margin = None;
            assert!(!text(&report, None, true).contains(crate::report::TILDE));
            let CheckResult::Compaction(c) = &mut report.checks[index] else {
                unreachable!()
            };
            let scale = crate::report::monthly(1.0, c.base.since, c.base.until);
            let text = card(&report).text;
            assert!(
                text.contains(&format!(
                    " Against the 600k window, both at a 5m cache TTL, its replay of a 400k window costs {} more at API prices. ",
                    crate::report::approx(0.5 * scale, None, "/mo")
                )),
                "{text}"
            );
            // A priced cap names the standard tier it assumed for a tierless Claude charge.
            let CheckResult::Compaction(c) = &mut report.checks[index] else {
                unreachable!()
            };
            c.cap
                .as_mut()
                .unwrap()
                .comparison_cost
                .assumptions
                .push(crate::prices::STANDARD_ITERATION.into());
            let text = card(&report).text;
            assert!(
                text.contains(
                    " at API prices. Some of its charges record no service tier and are priced at standard, since nothing on their requests shows Priority Tier. "
                ),
                "{text}"
            );
            // A cap priced at an assumed service tier stays unmeasured, whatever the line's
            // winner settled.
            let CheckResult::Compaction(c) = &mut report.checks[index] else {
                unreachable!()
            };
            let cap = c.cap.as_mut().unwrap();
            cap.comparison_cost
                .assumptions
                .push(crate::prices::TIER_SENSITIVITY.into());
            assert!(
                !c.base
                    .uncertainty
                    .iter()
                    .any(|u| u == crate::prices::TIER_SENSITIVITY)
            );
            let text = card(&report).text;
            assert!(
                text.contains(
                    " Its replay of a 400k window rests on an assumed service tier, so what the cap costs is not measured. "
                ),
                "{text}"
            );
            // An unpriced cap says so, even at an assumed tier: recording it would not price it.
            let CheckResult::Compaction(c) = &mut report.checks[index] else {
                unreachable!()
            };
            let cap = c.cap.as_mut().unwrap();
            cap.savings_usd = None;
            let text = card(&report).text;
            assert!(
                text.contains(
                    " Its replay did not price a 400k window, so what the cap costs is not measured. "
                ),
                "{text}"
            );
            // A Claude Code too old for the per-model window names the upgrade first.
            let mut old = scan.clone();
            for r in &mut old.requests {
                r.version = Some("2.1.287".into());
                r.client = Some("cli".into());
            }
            let Some(How::Manual { step, reason }) = card(&self::report(&old)).how else {
                panic!("an old Claude Code's cap goes by hand")
            };
            assert_eq!(
                step, // slash ok: the owner is the file name the test passed in, unchanged
                "upgrade Claude Code, then set synthetic/settings.json:modelSettings.claude-opus-5-5.autoCompactWindow to 400000"
            );
            assert_eq!(
                reason,
                "this window control needs Claude Code 2.1.288 or later, but its latest session ran 2.1.287"
            );
            // A disabled or unresolved T3 line has no setting to change, upgraded or not.
            let mut unowned = self::report(&old);
            let CheckResult::Compaction(c) = &mut unowned.checks[index] else {
                unreachable!()
            };
            c.base.uncertainty.push(crate::t3::UNOWNED.into());
            c.base.upgrade = None;
            let item = card(&unowned);
            assert_eq!(item.how, None);
            assert!(
                item.text.ends_with("so there is nothing to change."),
                "{}",
                item.text
            );
            // A window already under the cap advises nothing, and `doctor` does not offer it.
            scan.profiles[0].compaction = controls(
                Harness::Claude,
                json!({"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 300000}}}),
                &Env::default(),
                "synthetic/settings.json",
            );
            let item = card(&self::report(&scan));
            assert!(item.quiet && item.how.is_none() && item.value.is_empty());
            assert_eq!(
                item.text,
                "Set to 300k. That is at or under the 400k window Kixel caps it at, so there is nothing to change."
            );
            // Unset on a native-1M model, Claude Code compacts near 967k, past the cap.
            scan.profiles[0].compaction = controls(
                Harness::Claude,
                json!({}),
                &Env::default(),
                "synthetic/settings.json",
            );
            scan.events[0].trigger = Some("manual".into());
            scan.profiles[0].compaction.tuned.clear();
            crate::controls::tune_windows(&mut scan);
            let item = card(&self::report(&scan));
            assert_eq!(item.value, "967k -> 400k");
            assert!(
                item.text.starts_with("No setting names it, so Claude Code compacts this model near 967k, its window for the model. Kixel would cap it at 400k"),
                "{}",
                item.text
            );
            assert!(matches!(item.how, Some(How::Edit(_))), "{:?}", item.how);
        }

        #[test]
        fn a_written_window_change_that_pins_other_models_asks_for_a_fresh_vibes() {
            use crate::doctor::How;
            use crate::report::Origin;
            let key = crate::controls::PERCENT_KEY;
            let mut scan = data(4);
            let mut haiku = at("haiku", "haiku", HOUR);
            haiku.model = Some("claude-haiku-5-5".into());
            haiku.parts[0].model = Some("claude-haiku-5-5".into());
            scan.requests.push(haiku);
            scan.profiles[0].compaction = controls(
                Harness::Claude,
                json!({
                    "env": {key: "50"},
                    "modelSettings": {
                        "claude-opus-5-5": {"autoCompactWindow": 900000},
                        "claude-haiku-5-5": {"autoCompactWindow": 300000},
                    },
                }),
                &Env::default(),
                "synthetic/settings.json",
            );
            crate::controls::tune_windows(&mut scan);
            let report = report(&scan);
            let line = |model: &str| {
                report
                    .checks
                    .iter()
                    .position(|c| matches!(c, CheckResult::Compaction(c) if c.model.as_deref() == Some(model)))
                    .unwrap()
            };
            let (opus, haiku) = (line("claude-opus-5-5"), line("claude-haiku-5-5"));
            let CheckResult::Compaction(c) = &report.checks[opus] else {
                unreachable!()
            };
            assert_eq!(
                (c.base.current, c.base.action, c.reowned.is_some()),
                (Some(450_000), Action::Change, true)
            );
            let cards = crate::report::advice(&report, ReportOptions::default());
            let card = |name: &str| cards.iter().find(|i| i.name.contains(name)).unwrap();
            // Opus's cap goes through its own plan: the override out, Haiku's trigger pinned.
            let first = card("claude-opus-5-5");
            assert_eq!(first.value, "450k -> 400k");
            let Some(How::Edit(patch)) = &first.how else {
                panic!("{:?}", first.how)
            };
            assert_eq!(patch.edits.len(), 3, "{patch:?}");
            assert!(card("claude-haiku-5-5").quiet);
            // Once the walk writes Opus's planned change, neither card's edits fit the files.
            let rescan = "doctor's walk just wrote a compaction window change that can move this window. Run token-max vibes again to compare the 400k cap with the settings as they are now.";
            for item in crate::vibes::settled(cards.clone(), &[Origin::Check(opus)])
                .iter()
                .filter(|i| i.name.starts_with("Auto-compact window"))
            {
                assert_eq!(
                    (item.text.as_str(), item.quiet, &item.how),
                    (rescan, true, &None)
                );
            }
            // A change to another line elsewhere moves neither.
            let kept = crate::vibes::settled(cards.clone(), &[Origin::Check(haiku + opus + 1)]);
            assert_eq!(
                kept.iter().map(|i| &i.text).collect::<Vec<_>>(),
                cards.iter().map(|i| &i.text).collect::<Vec<_>>()
            );
        }

        // Window presentation keeps conditional baselines, every scenario and geometry evidence reachable.
        #[test]
        fn window_presentation_keeps_conditional_baselines_every_scenario_and_geometry_evidence() {
            let report = report(&data(4));
            let check = compaction(&report);
            let compact = without_whitespace(&text(&report, Some(40), true));
            let values = [&*check.base.owner, &*check.base.baseline]
                .into_iter()
                .chain(check.models.iter().flatten().map(|m| &**m))
                .chain(check.base.assumptions.iter().map(String::as_str))
                .chain(check.base.uncertainty.iter().map(String::as_str))
                .chain(check.base.sources.iter().map(String::as_str));
            for value in values {
                assert!(compact.contains(&without_whitespace(value)), "{value}");
            }
            assert!(compact.contains("Current:400000tokens"));
            assert!(compact.contains("Suggested:100000tokens"));
            assert!(text(&report, None, true).contains("degrade as context grows (context rot)"));
            assert!(compact.contains("ConditionalTTLbaseline:main5m;subagent5m"));
            for scenario in &check.scenarios {
                assert!(compact.contains(&format!("Candidatewindow:{}tokens", scenario.window)));
                if !scenario.added.is_empty() {
                    assert!(compact.contains(&format!(
                        "Addedcompactions:{}summaries;input",
                        scenario.added.len()
                    )));
                    assert!(compact.contains("Addedsummaries:"));
                    assert!(compact.contains("Resumedprefixes:"));
                }
                for added in &scenario.added {
                    for basis in &added.basis {
                        assert!(compact.contains(&format!(
                            "boundary{};resumedrequest{}",
                            basis.event, basis.request
                        )));
                    }
                }
            }
            let mut unknown = report.clone();
            let unresolved = unknown
                .checks
                .iter_mut()
                .find_map(|c| match c {
                    CheckResult::Compaction(c) => Some(c),
                    _ => None,
                })
                .unwrap();
            unresolved.base.current = None;
            unresolved.base.recommended = None;
            unresolved.base.action = Action::Advisory;
            unresolved.base.evidence = Evidence::Unknown;
            unresolved.base.savings_usd = None;
            unresolved.base.monthly_savings_usd = None;
            unresolved.baseline_cost = Cost {
                known_usd: Usd::from_f64(1.23),
                total_usd: None,
                unknown: vec!["synthetic unknown charge".into()],
                assumptions: vec![],
            };
            let plain = text(&unknown, None, true);
            assert!(plain.contains("ADVISORY  compaction-window"), "{plain}");
            assert!(plain.contains("Current-window baseline cost: unknown ($1.23 known subtotal)"));
            assert!(plain.contains(
                "Estimated net saving vs baseline: unknown over window; unknown / 30 days"
            ));
        }

        // Summary overhead can lose, sensitivity cannot veto a positive aggregate estimate.
        #[test]
        fn summary_overhead_can_lose_and_sensitivity_cannot_veto_a_positive_aggregate() {
            let one = check(&data(1));
            assert_eq!(one.base.recommended, Some(100000));
            assert_eq!(one.base.action, Action::Change);
            let scenario = &one.scenarios[0];
            near(scenario.savings_usd, 0.01);
            assert!(scenario.sensitivity.cold_summary_savings_usd.unwrap() < 0.0);
            let mut larger = data(1);
            larger.events[0].post_tokens = Some(3000);
            larger.requests[0].parts[1].usage.output = Some(3000);
            let loss = check(&larger);
            assert_eq!(loss.base.recommended, Some(400000));
            assert_eq!(loss.base.action, Action::Keep);
            assert!(loss.scenarios[0].savings_usd.unwrap() < 0.0);
        }

        // Current smaller window is the comparison baseline, rather than old larger history.
        #[test]
        fn current_smaller_window_is_the_comparison_baseline() {
            let mut s = data(4);
            s.profiles[0].compaction.models["claude-opus-5-5"].value = Some(100000);
            let check = check(&s);
            assert_eq!(check.base.recommended, Some(100000));
            assert_eq!(check.base.action, Action::Keep);
            near(check.base.savings_usd, 0.0);
            near(check.scenarios[0].savings_usd, 0.0);
            near(
                check.baseline_cost.total_usd.map(Usd::to_f64),
                check.scenarios[0].cost.total_usd.unwrap().to_f64(),
            );
        }

        // Unsupported affected usage is unpriced; unknown unchanged output cancels with provenance.
        #[test]
        fn unsupported_affected_usage_is_unpriced_and_unknown_unchanged_output_cancels() {
            let mut s = data(4);
            s.requests[2].parts[0].usage.output = None;
            let output = check(&s);
            assert_eq!(output.baseline_cost.total_usd, None);
            assert_eq!(output.base.action, Action::Change);
            near(output.base.savings_usd, 1.96);
            let mut missing = data(4);
            missing.requests[2].parts[0].usage.input = None;
            missing.requests[2].evidence = RequestEvidence::Unknown;
            // Its session is extrapolated over from the priced ones.
            let unknown = check(&missing);
            assert_eq!(unknown.base.action, Action::Change);
            assert!(unknown.scenarios[0].margin.is_some());
            assert!(unknown.base.uncertainty.join(" ").contains("missing input"));
            let mut no_sample = data(4);
            no_sample.events[0].post_tokens = None;
            no_sample.requests[0].parts[1].usage.output = None;
            assert_eq!(check(&no_sample).scenarios[0].savings_usd, None);
        }

        // Historical-only or unsupported client controls remain advisory, including unknown candidates.
        #[test]
        fn historical_only_or_unsupported_client_controls_remain_advisory() {
            let mut s = data(4);
            let control = &mut s.profiles[0].compaction.models["claude-opus-5-5"];
            control.value = None;
            control.applicable = false;
            let unknown_current = check(&s);
            assert_eq!(unknown_current.base.recommended, Some(100000));
            assert_eq!(unknown_current.base.action, Action::Advisory);
            assert_eq!(unknown_current.base.upgrade, None);
            let mut old = data(4);
            old.profiles[0].updater = Some("claude update");
            for r in &mut old.requests {
                r.version = Some("2.1.287".into());
            }
            // An Agent SDK app pins its own Claude Code, so its old version names no upgrade.
            let sdk = check(&old);
            assert_eq!(sdk.base.action, Action::Advisory);
            assert_eq!(sdk.base.upgrade, None);
            for r in &mut old.requests {
                r.client = Some("claude-vscode".into());
            }
            // An SDK app on the same file just as old would still hold it back after the
            // install's upgrade, so neither names one.
            old.requests[0].client = Some("sdk-ts".into());
            assert_eq!(check(&old).base.upgrade, None);
            // Once only the interactive install is too old, upgrading it unlocks the window.
            old.requests[0].version = Some("2.1.288".into());
            let c = check(&old);
            assert_eq!(c.base.action, Action::Advisory);
            let upgrade = c.base.upgrade.expect("only the version holds it back");
            assert_eq!(
                (upgrade.needs, upgrade.ran.as_deref(), upgrade.command),
                (
                    crate::version::Needs::claude(1, 288),
                    Some("2.1.287"),
                    Some("claude update")
                )
            );
            assert_eq!(
                c.unsettable.as_deref(),
                Some(
                    "this window control needs Claude Code 2.1.288 or later, but its latest session ran 2.1.287"
                )
            );
            let text = text(&report(&old), None, true);
            let line = crate::test_support::report_line(&text, "Auto-compact window");
            assert_eq!(line.mark, "unknown", "{text}");
            assert_eq!(
                line.upgrade,
                "This setting needs Claude Code 2.1.288 or later, but its latest session ran 2.1.287: upgrade Claude Code with `claude update`."
            );
            assert!(
                line.evidence.starts_with(
                    "The replay favors 100,000 tokens, which applies once Claude Code is upgraded. "
                ),
                "{}",
                line.evidence
            );
            // The default report shows the upgrade too, though not the evidence.
            let brief = self::text(&report(&old), None, false);
            assert_eq!(
                crate::test_support::report_line(&brief, "Auto-compact window").upgrade,
                line.upgrade
            );
            for r in &mut old.requests {
                r.version = Some("3.unverified".into());
                r.client = Some("claude-vscode".into());
            }
            let c = check(&old);
            assert_eq!(c.base.action, Action::Advisory);
            // An unreadable version holds the window back but may already meet it.
            assert_eq!(c.base.upgrade, None);
            assert_eq!(
                c.unsettable.as_deref(),
                Some(
                    "this window control needs Claude Code 2.1.288 or later, but its latest session ran a version token-max cannot read"
                )
            );
            let mut unsupported = data(4);
            unsupported.requests[2].parts[0].model = Some("unknown-model".into());
            assert!(check(&unsupported).scenarios[0].margin.is_some());
        }

        // Codex standalone compaction uses linked billed summary and cold prefix at the full context tier.
        #[test]
        fn codex_standalone_compaction_uses_linked_billed_summary_and_cold_prefix() {
            let mut s = data(4);
            let p = &mut s.profiles[0];
            p.harness = Harness::Codex;
            p.settings = [(
                "model_auto_compact_token_limit".into(),
                Scalar::Number(400000.0),
            )]
            .into_iter()
            .collect();
            let mut user = json!({ "model_auto_compact_token_limit": 400000 });
            p.compaction = controls(Harness::Codex, user.clone(), &Env::default(), "config.toml");
            s.requests[0].parts.truncate(1);
            for r in &mut s.requests {
                r.harness = Harness::Codex;
                r.api = Api::Responses;
                r.provider = Some("openai".into());
                r.model = Some("gpt-6.1-sol".into());
                r.parts[0].model = r.model.clone();
                let size = if &*r.id == "sample-resume" {
                    20000
                } else {
                    300000
                };
                r.parts[0].usage = codex_usage(json!({
                    "input_tokens": size,
                    "cached_input_tokens": 0,
                    "cache_write_input_tokens": size,
                    "output_tokens": 10,
                }));
            }
            let mut summary = Request {
                id: "summary".into(),
                time: -1000,
                end_time: -1000,
                ..s.requests[0].clone()
            };
            summary.parts = vec![BillingPart {
                kind: PartKind::Compaction,
                usage: codex_usage(json!({
                    "input_tokens": 300000,
                    "cached_input_tokens": 0,
                    "cache_write_input_tokens": 0,
                    "output_tokens": 2000,
                })),
                ..s.requests[0].parts[0].clone()
            }];
            s.requests.insert(0, summary);
            let e = &mut s.events[0];
            e.harness = Harness::Codex;
            e.request = Some("summary".into());
            e.post_tokens = None;
            e.model = Some("gpt-6.1-sol".into());
            let first_check = check(&s);
            assert_eq!(first_check.base.action, Action::Change);
            assert_eq!(first_check.base.recommended, Some(20000));
            near(
                first_check.observed_summary_cost.total_usd.map(Usd::to_f64),
                1.23,
            );
            let first = &window(&first_check, 20000).added[0];
            near(first.summary_cost.total_usd.map(Usd::to_f64), 1.23);
            near(first.prefix_cost.total_usd.map(Usd::to_f64), 0.05);
            near(window(&first_check, 20000).savings_usd, 4.5702);
            // `vibes` caps Codex at 240k, with Kixel's pick as its only source, and
            // writes the key the line names.
            let card = |s: &Scan| {
                crate::report::advice(&report(s), ReportOptions::default())
                    .into_iter()
                    .find(|i| i.name.starts_with("Auto-compact window"))
                    .unwrap()
            };
            let mut owned = s.clone();
            owned.profiles[0].settings_file = "config.toml".into();
            let item = card(&owned);
            assert_eq!(item.value, "400k -> 240k");
            assert_eq!(
                item.sources,
                ["Kixel's pick, for output quality rather than cost."]
            );
            assert!(item.text.contains("No OpenAI page says how output changes with the window, so this rests on Kixel's pick alone."), "{}", item.text);
            assert_eq!(
                item.how,
                Some(crate::doctor::How::Edit(crate::doctor::Patch {
                    file: "config.toml".into(),
                    harness: Harness::Codex,
                    edits: vec![crate::doctor::Edit {
                        path: vec!["model_auto_compact_token_limit".into()],
                        value: json!(240_000),
                        op: crate::doctor::Op::Set,
                    }],
                }))
            );
            assert!(item.after[0].item.quiet);
            // A limit under a named profile may not be the one its sessions read, so the cap is
            // set by hand, as the line would leave it.
            let mut named = owned.clone();
            named.profiles[0].compaction = controls(
                Harness::Codex,
                json!({"model_auto_compact_token_limit": 400000, "profiles": {"work": {}}}),
                &Env::default(),
                "config.toml",
            );
            let item = card(&named);
            assert_eq!(item.value, "400k -> 240k");
            assert_eq!(
                item.how,
                Some(crate::doctor::How::Manual {
                    step: "set config.toml:model_auto_compact_token_limit to 240000".into(),
                    reason: "named Codex profiles exist; the active profile/CLI override is not established".into(),
                })
            );
            // With no limit set, the default is unread: a smaller one would rise to the cap, so
            // nothing is advised.
            owned.profiles[0].settings.clear();
            owned.profiles[0].compaction =
                controls(Harness::Codex, json!({}), &Env::default(), "config.toml");
            let item = card(&owned);
            assert!(item.quiet && item.how.is_none() && item.value.is_empty());
            assert_eq!(
                item.text,
                "token-max could not resolve this window, so it cannot tell whether it is above the 240k window Kixel caps it at. Set by config.toml:model_auto_compact_token_limit."
            );
            let mut unpriced = s.clone();
            let unsupported = &mut unpriced.profiles[0];
            unsupported.settings.insert(
                "model_auto_compact_token_limit_scope".into(),
                Scalar::Text("body_after_prefix".into()),
            );
            user["model_auto_compact_token_limit_scope"] = json!("body_after_prefix");
            unsupported.compaction = controls(Harness::Codex, user, &Env::default(), "config.toml");
            let u = check(&unpriced);
            assert_eq!(u.base.action, Action::Advisory);
            assert_eq!(u.scenarios[0].savings_usd, None);
        }

        // Bracketed Claude model controls scan safely and unresolved aliases stay advisory.
        #[test]
        fn bracketed_claude_model_controls_scan_safely_and_unresolved_aliases_stay_advisory() {
            let w = Workspace::new();
            let user = json!({
                "autoCompactWindow": 600000,
                "modelSettings": {
                    "opus[1m]": { "autoCompactWindow": 400000 },
                    "claude-opus-4-6[1m]": { "autoCompactWindow": 300000 },
                },
            });
            std::fs::write(w.claude.join("settings.json"), user.to_string()).unwrap();
            let result = scan(&scan_options(&w)).unwrap();
            let mut p = result
                .profiles
                .iter()
                .find(|p| p.harness == Harness::Claude)
                .unwrap()
                .clone();
            assert_eq!(
                window_control(&p.compaction, Some("opus[1m]")).value,
                Some(400000)
            );
            let aliased = window_control(&p.compaction, Some("claude-opus-4-6"));
            assert_eq!(aliased.value, None);
            assert!(!aliased.applicable);
            assert!(aliased.reason.contains("alias"));
            let (user, managed) = (object(user), object(json!({ "autoCompactWindow": 500000 })));
            p.compaction = compaction_controls(&CompactionSources {
                harness: Harness::Claude,
                user: &user,
                managed: &managed,
                env: &Env::default(),
                file: "user.json",
                managed_file: "managed.json",
                scopes: None,
            })
            .unwrap();
            let current = window_control(&p.compaction, Some("claude-opus-4-6"));
            assert_eq!(current.value, Some(500000));
            assert_eq!(current.owner, "managed.json:autoCompactWindow");
            std::fs::write(
                w.claude.join("settings.json"),
                json!({ "modelSettings": { "opus[1m]": null } }).to_string(),
            )
            .unwrap();
            let error = scan(&scan_options(&w)).unwrap_err();
            assert!(
                error.message.contains("invalid per-model settings"),
                "{}",
                error.message
            );
        }

        // Discovery retains only whitelisted compaction controls and malformed selected limits fail.
        #[test]
        fn discovery_retains_only_whitelisted_compaction_controls_and_malformed_limits_fail() {
            let w = Workspace::new();
            std::fs::write(
                w.claude.join("settings.json"),
                json!({
                    "modelSettings": {
                        "claude-opus-5-5": { "autoCompactWindow": 400000, "privateText": "PRIVATE" },
                    },
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(
                w.codex.join("config.toml"),
                "model_auto_compact_token_limit = 240000\nmodel_auto_compact_token_limit_scope = 'body_after_prefix'\n",
            )
            .unwrap();
            let result = scan(&scan_options(&w)).unwrap();
            let claude = result
                .profiles
                .iter()
                .find(|p| p.harness == Harness::Claude)
                .unwrap();
            assert_eq!(
                window_control(&claude.compaction, Some("claude-opus-5-5")).value,
                Some(400000)
            );
            let codex = result
                .profiles
                .iter()
                .find(|p| p.harness == Harness::Codex)
                .unwrap();
            assert_eq!(codex.compaction.default.value, Some(240000));
            assert!(!codex.compaction.default.applicable);
            assert!(!format!("{result:?}").contains("PRIVATE"));
            std::fs::write(
                w.codex.join("config.toml"),
                "model_auto_compact_token_limit = 'bad'\n",
            )
            .unwrap();
            let error = scan(&scan_options(&w)).unwrap_err();
            assert!(
                error.message.contains("invalid compaction token limit"),
                "{}",
                error.message
            );
        }

        // Window replay uses TTL recommendations and never inherits old-prefix external warming.
        #[test]
        fn window_replay_uses_ttl_recommendations_and_never_inherits_external_warming() {
            let mut s = data(2);
            let time = s.requests[1].time + 600000;
            let next = &mut s.requests[2];
            next.time = time;
            next.end_time = time;
            next.parts[0].usage = writes(150000);
            let next = next.clone();
            let warm_check = check(&s);
            assert_eq!(warm_check.ttls.main, Some(Ttl::OneHour));
            near(
                warm_check.scenarios[0].added[0]
                    .prefix_cost
                    .total_usd
                    .map(Usd::to_f64),
                0.16,
            );
            let warm = warm_check.scenarios[0].cost.total_usd.unwrap().to_f64();
            let mut external = Request {
                id: "externally-warmed".into(),
                time: next.time + HOUR,
                end_time: next.time + HOUR,
                ..next.clone()
            };
            external.parts = vec![BillingPart {
                usage: usage(0, 150000, 10, Ttl::FiveMinutes, 0),
                ..next.parts[0].clone()
            }];
            s.requests.push(external);
            let cold = check(&s);
            assert_eq!(cold.ttls.main, Some(Ttl::OneHour));
            // The first new prefix expired: its 20k rewrite costs $0.16, not an inherited old read.
            near(
                Some(cold.scenarios[0].cost.total_usd.unwrap().to_f64() - warm),
                0.1602,
            );
            assert_eq!(s.requests[2].parts[0].usage.read, Some(0));
        }

        // Changing a message prefix preserves unchanged billed compaction iterations.
        #[test]
        fn changing_a_message_prefix_preserves_unchanged_billed_compaction_iterations() {
            let mut s = data(2);
            let time = s.requests[1].time + 600000;
            s.requests[2].time = time;
            s.requests[2].end_time = time;
            for r in &mut s.requests[1..3] {
                r.parts.push(BillingPart {
                    kind: PartKind::Compaction,
                    usage: usage(1000, 150000, 100, Ttl::OneHour, 0),
                    ..r.parts[0].clone()
                });
            }
            let before = s.requests.clone();
            let check = check(&s);
            assert_eq!(check.ttls.main, Some(Ttl::OneHour));
            assert_eq!(check.ttls.subagent, Some(Ttl::OneHour));
            near(check.base.savings_usd, 0.426);
            assert_eq!(s.requests, before);
        }

        // Window estimates reuse bracketed attempt inputs and retain missing historical billing.
        #[test]
        fn window_estimates_reuse_bracketed_attempt_inputs_and_retain_missing_billing() {
            let mut s = data(2);
            let before = s.requests[1].clone();
            let after = &mut s.requests[2];
            after.time = before.time + 2000;
            after.end_time = after.time;
            after.parts[0].usage = usage(0, 150000, 10, Ttl::FiveMinutes, 0);
            let after = after.id.clone();
            let mut attempt = {
                let mut built = Request {
                    id: "attempt".into(),
                    time: before.time + 1000,
                    end_time: before.time + 1000,
                    evidence: RequestEvidence::Unknown,
                    reference: Some("attempt-ref".into()),
                    ..make_request()
                };
                built.attempt = Some(Attempt {
                    max_output_tokens: Some(100),
                });
                built
            };
            attempt.parts[0].usage = crate::reader::usage(&json!({}), Harness::Claude).unwrap();
            s.requests.insert(2, attempt);
            let check = check(&s);
            assert_eq!(
                check.usage_estimates[0].evidence,
                EstimateEvidence::Estimated
            );
            assert_eq!(check.usage_estimates[0].basis, [before.id, after]);
            assert_eq!(check.baseline_cost.total_usd, None);
            assert_eq!(check.scenarios[0].cost.total_usd, None);
            near(check.base.savings_usd, 0.062);
            assert_eq!(s.requests[2].parts[0].usage.input, None);
        }

        // Pre-window summary linkage calibrates selected work without charging old generation.
        #[test]
        fn pre_window_summary_linkage_calibrates_selected_work_without_charging_old_generation() {
            let mut s = data(4);
            let mut summary = at("old-summary", "sample", -1000);
            summary.parts[0].kind = PartKind::Compaction;
            summary.parts[0].usage = usage(0, 0, 2000, Ttl::FiveMinutes, 300000);
            s.requests[0].parts.truncate(1);
            let mut event = s.events.pop().unwrap();
            event.request = Some(summary.id.clone());
            event.pre_tokens = None;
            event.post_tokens = None;
            s.cache_context = CacheContext {
                requests: vec![summary],
                boundaries: vec![event],
                prompts: vec![],
                ..CacheContext::default()
            };
            s.since = Some(1000);
            let report = report(&s);
            let check = compaction(&report);
            assert_eq!(check.base.since, Some(1000));
            assert_eq!(check.base.requests, 5);
            near(check.observed_summary_cost.total_usd.map(Usd::to_f64), 0.0);
            assert_eq!(report.compactions.len(), 0);
            near(
                check.scenarios[0].added[0]
                    .summary_cost
                    .total_usd
                    .map(Usd::to_f64),
                0.64,
            );
            near(check.base.savings_usd, 1.96);
        }

        // An unsupported smaller window does not veto another candidate's positive aggregate.
        #[test]
        fn an_unsupported_smaller_window_does_not_veto_another_candidates_positive_aggregate() {
            let mut s = data(4);
            s.requests[0].parts[0].usage = writes(150000);
            for r in &mut s.requests[1..] {
                r.parts[0].usage = writes(300000);
            }
            let check = check(&s);
            assert_eq!(check.scenarios[0].savings_usd, None);
            assert_eq!(check.base.recommended, Some(150000));
            assert_eq!(check.base.action, Action::Change);
            assert!(check.base.savings_usd.unwrap() > 0.0);
        }

        // Shared Claude controls produce one aggregate recommendation for all affected models.
        #[test]
        fn shared_claude_controls_produce_one_aggregate_recommendation_for_all_models() {
            for environment in [false, true] {
                let mut s = data(4);
                let model = "claude-haiku-5-5";
                let mut other = s.requests[0].clone();
                other.id = "haiku-resume".into();
                other.session = "haiku-sample".into();
                other.model = Some(model.into());
                for p in &mut other.parts {
                    p.model = Some(model.into());
                }
                let mut event = s.events[0].clone();
                event.id = "haiku-boundary".into();
                event.session = other.session.clone();
                event.origins[0].session = other.session.clone();
                event.model = Some(model.into());
                event.request = Some(other.id.clone());
                std::sync::Arc::make_mut(event.pricing.as_mut().unwrap()).model =
                    Some(model.into());
                s.requests.push(other);
                s.events.push(event);
                for i in 0..3 {
                    let mut request = {
                        let mut built = Request {
                            ..at(&format!("haiku-{i}"), "haiku", (i + 1) * HOUR)
                        };
                        built.model = Some(model.into());
                        built
                    };
                    request.parts[0].model = Some(model.into());
                    request.parts[0].usage = writes(150000);
                    s.requests.push(request);
                }
                let mut env = Env::default();
                if environment {
                    env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), "400000".into());
                }
                s.profiles[0].compaction = controls(
                    Harness::Claude,
                    json!({ "autoCompactWindow": 400000 }),
                    &env,
                    "settings.json",
                );
                let report = report(&s);
                let checks = windows(&report);
                assert_eq!(checks.len(), 1);
                let models: crate::collections::HashSet<_> =
                    checks[0].models.iter().map(|m| m.as_deref()).collect();
                assert_eq!(
                    models,
                    [Some("claude-opus-5-5"), Some(model)].into_iter().collect()
                );
                assert_eq!(
                    checks[0].base.owner,
                    if environment {
                        "CLAUDE_CODE_AUTO_COMPACT_WINDOW"
                    } else {
                        "settings.json:autoCompactWindow"
                    }
                );
                assert_eq!(checks[0].base.recommended, Some(100000));
                assert_eq!(checks[0].base.action, Action::Change);
            }
        }

        // Small unknown iterations cancel while truly missing input leaves only its own session unpriced.
        #[test]
        fn small_unknown_iterations_cancel_while_missing_input_leaves_only_its_session_unpriced() {
            let mut s = data(4);
            let mut small = at("small-unknown", "separate-small", 1000);
            small.parts[0].kind = PartKind::Unknown;
            small.parts[0].usage = writes(5000);
            s.requests.push(small);
            let first = check(&s);
            assert_eq!(first.baseline_cost.total_usd, None);
            assert_eq!(first.base.action, Action::Change);
            near(first.base.savings_usd, 1.96);
            s.requests.last_mut().unwrap().parts[0].usage.input = None;
            // The unpriced session is extrapolated over: 1.96 across five pairs, scaled to six.
            let scenario = check(&s).scenarios[0].clone();
            near(scenario.savings_usd, 2.352);
            assert_eq!(scenario.coverage.total - scenario.coverage.priced, 1);
            assert!(scenario.margin.is_some());
        }

        // Each added summary is its own pair, so a few unpriced sessions cannot outweigh many small differences.
        // Unpriced sessions are now extrapolated over rather than bounded.
        #[test]
        fn each_added_summary_is_its_own_pair_so_unpriced_sessions_are_extrapolated_over() {
            let mut s = data(4);
            let large: Vec<Request> = s
                .requests
                .iter()
                .filter(|r| r.id.starts_with("large-"))
                .cloned()
                .collect();
            for k in 1..10 {
                for r in &large {
                    s.requests.push({
                        let mut built = Request {
                            id: format!("{}-{k}", r.id).into(),
                            ..r.clone()
                        };
                        built.session = format!("copy-{k}").into();
                        built
                    });
                }
            }
            for k in 0..4 {
                let mut missing = at(&format!("missing-{k}"), &format!("missing-{k}"), 1000);
                missing.parts[0].kind = PartKind::Unknown;
                missing.parts[0].usage = writes(5000);
                missing.parts[0].usage.input = None;
                s.requests.push(missing);
            }
            // Stable, like Array.prototype.sort.
            s.requests.sort_by_key(|r| r.time);
            let check = check(&s);
            let scenario = window(&check, 100000);
            assert_eq!(scenario.added.len(), 10);
            assert_eq!(scenario.coverage.total - scenario.coverage.priced, 4);
            // 19.6 over 50 priced pairs, scaled to all 54.
            near(scenario.savings_usd, 19.6 * 54.0 / 50.0);
            assert!(scenario.margin.is_some());
            assert_eq!(check.base.action, Action::Change);
        }

        // A window that changes no request is a keep, not missing evidence.
        #[test]
        fn a_window_that_changes_no_request_is_a_keep_not_missing_evidence() {
            let mut s = data(0);
            let mut small = at("small", "session", 1000);
            small.parts[0].usage = writes(20000);
            s.requests = vec![small];
            s.events = vec![];
            let report = report(&s);
            let check = compaction(&report);
            assert_eq!(check.base.action, Action::Keep);
            assert!(check.scenarios.iter().all(|c| c.coverage.total == 0));
            let text = text(&report, None, false);
            let line = crate::test_support::report_line(&text, "Auto-compact window");
            assert_eq!(
                (line.mark.as_str(), line.head.as_str()),
                ("keep", "Auto-compact window (claude-opus-5-5) 400k"),
                "{text}"
            );
            assert!(!text.contains("could not confirm"), "{text}");
        }

        // Unreadable lines count as unknown parts, extrapolated over like any unpriced part.
        #[test]
        fn unreadable_lines_count_as_unknown_parts_extrapolated_over() {
            let mut s = data(4);
            let snapshot = |skipped_lines| Snapshot {
                file: "synthetic".into(),
                harness: Harness::Claude,
                profiles: vec!["profile".into()],
                bytes: 0,
                device: 0,
                inode: 0,
                deferred_bytes: 0,
                skipped_lines,
                unreadable: Default::default(),
                lines: 0,
            };
            s.snapshots = vec![snapshot(1)];
            assert_eq!(check(&s).base.action, Action::Change);
            s.snapshots = vec![snapshot(10000)];
            let extrapolated = check(&s);
            assert_eq!(extrapolated.base.recommended, Some(100000));
            assert!(extrapolated.base.margin.is_some());
        }

        // Claude historical window differences and structured TTL window alignment remain visible.
        #[test]
        fn claude_historical_window_differences_remain_visible() {
            let mut s = data(4);
            let mut e = s.events[0].clone();
            e.id = "settings".into();
            e.kind = EventKind::Settings;
            e.settings = [("autoCompactWindow".into(), Scalar::Number(1000000.0))]
                .into_iter()
                .collect();
            s.events.push(e);
            let check = check(&s);
            assert!(
                check
                    .base
                    .uncertainty
                    .join(" ")
                    .contains("historical recorded limits differ")
            );
            assert_eq!(check.base.action, Action::Change);
        }

        // Added summaries require billed output and do not confuse postTokens with output.
        #[test]
        fn added_summaries_require_billed_output_and_do_not_confuse_post_tokens_with_output() {
            let mut s = data(4);
            s.requests[0].parts.truncate(1);
            s.events[0].request = None;
            s.events[0].post_tokens = Some(60000);
            let report = report(&s);
            assert_eq!(report.compactions[0].evidence, Evidence::Estimated);
            assert_eq!(compaction(&report).scenarios[0].savings_usd, None);
        }

        /// The window lines of a scan whose only requests are earlier history, under `user`'s
        /// settings and `env`.
        fn unmeasured(user: Value, env: &[(&str, &str)]) -> (Report, Vec<CompactionCheck>) {
            let mut s = data(1);
            let env: Env = env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            s.profiles[0].compaction = controls(Harness::Claude, user, &env, "settings.json");
            s.cache_context.requests = std::mem::take(&mut s.requests);
            let report = report(&s);
            let lines = windows(&report).into_iter().cloned().collect();
            (report, lines)
        }

        #[test]
        fn each_set_claude_window_keeps_its_line_when_no_request_is_selected() {
            let (report, lines) = unmeasured(
                json!({
                    "autoCompactWindow": 300000,
                    "modelSettings": {
                        "claude-opus-5-5": { "autoCompactWindow": 500000 },
                        // A row naming no window is the top-level line's, and "auto" is unset.
                        "claude-sonnet-5-5": {},
                        "claude-haiku-5-5": { "autoCompactWindow": "auto" },
                    },
                }),
                &[],
            );
            let got: Vec<_> = lines
                .iter()
                .map(|c| (c.base.current, &*c.base.owner, c.model.as_deref()))
                .collect();
            assert_eq!(
                got,
                [
                    (Some(300000), "settings.json:autoCompactWindow", None),
                    (
                        Some(500000),
                        "settings.json:modelSettings.claude-opus-5-5.autoCompactWindow",
                        Some("claude-opus-5-5")
                    ),
                ]
            );
            for c in &lines {
                assert_eq!(
                    (
                        c.base.action,
                        c.base.evidence,
                        c.base.recommended,
                        c.base.requests
                    ),
                    (Action::Advisory, Evidence::Unknown, None, 0)
                );
                assert!(c.scenarios.is_empty() && c.unsettable.is_none());
            }
            let plain = text(&report, Some(200), false);
            assert!(
                plain.contains("Auto-compact window (claude-opus-5-5)"),
                "{plain}"
            );
            let details = text(&report, Some(200), true);
            for field in ["Current-window baseline", "Existing summaries"] {
                assert!(!details.contains(field), "{field} shown without a replay");
            }
        }

        #[test]
        fn a_window_with_no_selected_request_is_gated_on_the_installs_history() {
            let mut s = data(1);
            let user = json!({ "autoCompactWindow": 300000 });
            s.profiles[0].compaction =
                controls(Harness::Claude, user, &Env::default(), "settings.json");
            s.profiles[0].updater = Some("claude update");
            for r in &mut s.requests {
                r.client = Some("cli".into());
                r.version = Some("2.1.287".into());
            }
            s.cache_context.requests = std::mem::take(&mut s.requests);
            let report = report(&s);
            let lines = windows(&report);
            assert_eq!(
                lines[0].unsettable.as_deref(),
                Some(
                    "this window control needs Claude Code 2.1.288 or later, but its latest session ran 2.1.287"
                )
            );
            let upgrade = lines[0].base.upgrade.as_ref().expect("an upgrade");
            assert_eq!(upgrade.step(), "upgrade Claude Code with `claude update`");
        }

        #[test]
        fn an_override_names_the_windows_it_outranks_when_no_request_is_selected() {
            let user = json!({
                "autoCompactWindow": 300000,
                "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 500000 } },
            });
            let (_, lines) =
                unmeasured(user.clone(), &[("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "400k")]);
            let [line] = &lines[..] else {
                panic!("expected only the override's line, got {lines:?}");
            };
            assert_eq!(
                (line.base.current, &*line.base.owner),
                (Some(400000), "CLAUDE_CODE_AUTO_COMPACT_WINDOW")
            );
            assert!(line.base.uncertainty.iter().any(|u| u
                == "CLAUDE_CODE_AUTO_COMPACT_WINDOW outranks settings.json:autoCompactWindow, settings.json:modelSettings.claude-opus-5-5.autoCompactWindow, so none of them applies"));

            // The percentage override lowers each set window's trigger by model, so the 500k
            // row may already compact under the cap and vibes advises no cap.
            let (report, lines) = unmeasured(user, &[("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE", "50")]);
            assert_eq!(lines.len(), 2);
            for c in &lines {
                assert!(
                    c.base
                        .uncertainty
                        .iter()
                        .any(|u| u.contains("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE=50")),
                    "{:?}",
                    c.base.uncertainty
                );
            }
            let row = crate::report::advice(&report, ReportOptions::default())
                .into_iter()
                .find(|i| i.name == "Auto-compact window (claude-opus-5-5)")
                .unwrap();
            assert!((row.how.is_none() && row.quiet), "{row:?}");
            assert!(row.text.contains("cannot tell"), "{}", row.text);
        }

        #[test]
        fn an_unset_claude_window_gets_no_line_when_no_request_is_selected() {
            assert!(unmeasured(json!({}), &[]).1.is_empty());
            let auto = json!({ "autoCompactWindow": "auto" });
            assert!(unmeasured(auto, &[]).1.is_empty());
        }

        /// An Antigravity CLI root whose runs logged `opened`, the run that opened both
        /// conversations, and then `newest`, a later run that opened none. Conversation `a`
        /// compacts at a checkpoint whose next two requests calibrate the replay; `b` grows
        /// from 10,000 to 18,700 uncached tokens over 30 requests and never compacts.
        fn agy_scan(w: &Workspace, threshold: Option<&str>, opened: &str, newest: &str) -> Scan {
            agy_scan_next(w, threshold, opened, newest, "gemini-4-neon-high")
        }

        /// [`agy_scan`] with `next` the model of the request after the resumed one.
        fn agy_scan_next(
            w: &Workspace,
            threshold: Option<&str>,
            opened: &str,
            newest: &str,
            next: &str,
        ) -> Scan {
            let root = w.home.join(".gemini").join(crate::antigravity::CLI);
            let at = |seconds: u64| {
                format!(
                    "1970-01-01T{:02}:{:02}:{:02}Z",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                )
            };
            let step = |index: usize,
                        kind: &str,
                        seconds: u64,
                        model: Option<&str>,
                        tokens: [u64; 3]| {
                json!({"step_index": index, "type": kind, "created_at": at(seconds), "model": model,
                       "input_tokens": tokens[0], "cache_read_tokens": tokens[1],
                       "output_tokens": tokens[2]})
            };
            let model = Some("gemini-4-neon-high");
            let a = vec![
                step(1, "PLANNER_RESPONSE", 10, model, [20_000, 0, 100]),
                step(2, "CHECKPOINT", 20, None, [1_000, 19_000, 10]),
                step(3, "PLANNER_RESPONSE", 30, model, [1_000, 0, 10]),
                step(4, "PLANNER_RESPONSE", 35, Some(next), [100, 1_000, 10]),
            ];
            let b: Vec<Value> = (0..30)
                .map(|k| {
                    step(
                        k + 1,
                        "PLANNER_RESPONSE",
                        100 + 10 * k as u64,
                        model,
                        [10_000 + 300 * k as u64, 0, 10],
                    )
                })
                .collect();
            for (id, steps) in [("a", a), ("b", b)] {
                let dir = root.join("brain").join(id).join(".system_generated/logs");
                std::fs::create_dir_all(&dir).unwrap();
                let lines: Vec<String> = steps.iter().map(|s| s.to_string() + "\n").collect();
                std::fs::write(dir.join("transcript.jsonl"), lines.concat()).unwrap();
            }
            let log = root.join("log");
            std::fs::create_dir_all(&log).unwrap();
            // Glog writes local time; a day before the first request holds in every zone.
            std::fs::write(
                log.join("cli-19691231_000000.log"),
                format!(
                    "I1231 00:00:00.000001       1 server.go:2840] Language server version: {opened}\n\
                     I1231 00:00:01.000000       1 server.go:1287] Starting conversation update stream for a\n\
                     I1231 00:00:02.000000       1 server.go:1287] Starting conversation update stream for b\n"
                ),
            )
            .unwrap();
            std::fs::write(
                log.join("cli-19691231_120000.log"),
                format!("I1231 12:00:00.000001       1 server.go:2840] Language server version: {newest}\n"),
            )
            .unwrap();
            let mut options = scan_options(w);
            if let Some(threshold) = threshold {
                options
                    .discovery
                    .env
                    .insert(crate::antigravity::OVERRIDE.into(), threshold.into());
            }
            scan(&options).unwrap()
        }

        fn agy_check(report: &Report) -> &CompactionCheck {
            let profile = report
                .scan
                .profiles
                .iter()
                .find(|p| p.harness == Harness::Antigravity)
                .unwrap();
            windows(report)
                .into_iter()
                .find(|c| c.base.profile == profile.id)
                .unwrap()
        }

        #[test]
        fn an_antigravity_threshold_replays_and_changes_by_hand() {
            let w = Workspace::new();
            let scan = agy_scan(&w, Some("25K"), "1.5.17", "1.5.17");
            // The checkpoint is a compaction boundary linked to its request, and each request
            // carries the version of the run that opened its conversation.
            let checkpoint = scan
                .events
                .iter()
                .find(|e| e.harness == Harness::Antigravity && e.kind == EventKind::Compaction)
                .unwrap();
            assert_eq!(checkpoint.model.as_deref(), Some("gemini-4-neon"));
            assert_eq!(checkpoint.pre_tokens, Some(20_000));
            assert!(
                scan.requests
                    .iter()
                    .all(|r| r.version.as_deref() == Some("1.5.17"))
            );
            let analyzed = report(&scan);
            let c = agy_check(&analyzed);
            assert_eq!(c.base.owner, crate::antigravity::OVERRIDE);
            assert_eq!(c.base.current, Some(25_000));
            // The 1,000-token resumed prefix wins here: compacting `b` every request
            // costs less than re-reading its uncached context.
            assert_eq!(c.base.recommended, Some(1_000), "{:?}", c.base.uncertainty);
            assert_eq!(c.base.action, Action::Change);
            assert!(window(c, 1_000).savings_usd.is_some_and(|s| s > 0.5));
            assert!(c.base.assumptions.iter().any(|a| a.contains("within 5s")));
            let profile = analyzed
                .scan
                .profiles
                .iter()
                .find(|p| p.id == c.base.profile)
                .unwrap();
            let how = crate::doctor::check_how(&CheckResult::Compaction(c.clone()), profile);
            let crate::doctor::How::Manual { step, .. } = how else {
                panic!("{how:?}");
            };
            assert_eq!(
                step,
                "export AGY_CLI_AUTO_COMPACT_OVERRIDE=1000 in the shell that starts agy"
            );
        }

        #[test]
        fn an_untiered_window_can_save_more_between_the_prefix_and_current_limit() {
            let w = Workspace::new();
            let mut scan = agy_scan(&w, Some("25K"), "1.5.17", "1.5.17");
            // Most requests grow slowly, followed by three large requests. A substantial
            // summary makes compacting after every growth step cost more than it saves.
            let mut growth = (0..27)
                .map(|i| 1_000 + 320 * i)
                .chain([13_000, 16_000, 19_000]);
            for r in &mut scan.requests {
                let p = &mut r.parts[0];
                if p.kind == PartKind::Compaction {
                    p.usage.output = Some(1_000);
                } else if r.time >= 100_000 {
                    p.usage.input = Some(growth.next().unwrap());
                }
            }
            assert_eq!(growth.next(), None);
            let analyzed = report(&scan);
            let c = agy_check(&analyzed);
            assert_eq!(c.base.action, Action::Change);
            assert_eq!(c.base.recommended, Some(5_825));
            let saving = |n| window(c, n).savings_usd.unwrap();
            assert!(saving(5_825) > saving(25_000));
            assert!(saving(5_825) > saving(1_000));
        }

        #[test]
        fn an_antigravity_percentage_resolves_against_the_models_context_window() {
            let w = Workspace::new();
            let analyzed = report(&agy_scan(&w, Some("2%"), "1.5.17", "1.5.17"));
            // 2% of gemini-4-neon's 1,048,576-token context.
            assert_eq!(agy_check(&analyzed).base.current, Some(20_971));
            // A model the catalog gives no context leaves the line no one current window.
            let w = Workspace::new();
            let scan = agy_scan_next(&w, Some("2%"), "1.5.17", "1.5.17", "gemini-4-other-high");
            let c = agy_check(&report(&scan)).clone();
            assert_eq!((c.base.current, c.base.action), (None, Action::Advisory));
            assert!(
                c.base
                    .uncertainty
                    .iter()
                    .any(|u| u
                        .contains("sets a different window on each model this line's history ran")),
                "{:?}",
                c.base.uncertainty
            );
        }

        #[test]
        fn a_percentage_counts_models_that_ran_before_the_window() {
            let w = Workspace::new();
            let mut scan = agy_scan_next(&w, Some("2%"), "1.5.17", "1.5.17", "gemini-4-other-high");
            let other = scan
                .requests
                .iter()
                .position(|r| {
                    r.parts[0]
                        .model
                        .as_deref()
                        .is_some_and(|m| m.contains("other"))
                })
                .unwrap();
            let before = scan.requests.remove(other);
            scan.cache_context.requests.push(before);
            let c = agy_check(&report(&scan)).clone();
            assert_eq!((c.base.current, c.base.action), (None, Action::Advisory));
        }

        #[test]
        fn a_set_antigravity_threshold_keeps_its_line_when_no_request_is_selected() {
            let lines = |threshold: Option<&str>| -> Vec<CompactionCheck> {
                let w = Workspace::new();
                let mut scan = agy_scan(&w, threshold, "1.5.17", "1.5.17");
                scan.cache_context.requests = std::mem::take(&mut scan.requests);
                windows(&report(&scan)).into_iter().cloned().collect()
            };
            assert!(lines(None).is_empty());
            let [line] = &lines(Some("80%"))[..] else {
                panic!("expected the override's line");
            };
            assert_eq!(
                (line.base.current, &*line.base.owner, line.base.action),
                (None, crate::antigravity::OVERRIDE, Action::Advisory)
            );
            assert!(
                line.base.uncertainty.iter().any(|u| u.contains("80%")),
                "{:?}",
                line.base.uncertainty
            );
            // A selected checkpoint alone names no model to replay.
            let w = Workspace::new();
            let mut scan = agy_scan(&w, Some("25K"), "1.5.17", "1.5.17");
            let (checkpoint, earlier): (Vec<Request>, Vec<Request>) =
                std::mem::take(&mut scan.requests)
                    .into_iter()
                    .partition(|r| r.parts.iter().any(|p| p.kind == PartKind::Compaction));
            scan.requests = checkpoint;
            scan.cache_context.requests = earlier;
            let analyzed = report(&scan);
            let [line] = &windows(&analyzed)[..] else {
                panic!("expected the override's line");
            };
            assert_eq!((line.base.current, line.base.requests), (Some(25_000), 0));
            // With no recorded request, the newest run's logged version still gates it.
            let w = Workspace::new();
            let mut scan = agy_scan(&w, Some("25K"), "1.5.14", "1.5.14");
            scan.requests.clear();
            let analyzed = report(&scan);
            let [line] = &windows(&analyzed)[..] else {
                panic!("expected the override's line");
            };
            let upgrade = line.base.upgrade.as_ref().unwrap();
            assert_eq!(upgrade.ran.as_deref(), Some("1.5.14"));
        }

        #[test]
        fn a_resumed_request_in_its_checkpoints_second_calibrates_it() {
            let w = Workspace::new();
            let mut scan = agy_scan(&w, Some("25K"), "1.5.17", "1.5.17");
            let checkpoint = scan.events.iter().find(|e| e.kind == EventKind::Compaction);
            let at = checkpoint.unwrap().time;
            let resumed = scan.requests.iter().position(|r| r.time == 30_000).unwrap();
            scan.requests[resumed].time = at;
            let resumed = scan.requests[resumed].id.clone();
            let requests: Vec<&Request> = scan.requests.iter().collect();
            let events: Vec<&StructuralEvent> = scan.events.iter().collect();
            let samples = super::super::compaction_samples(&requests, &events, &[]);
            let [sample] = &samples.samples[..] else {
                panic!("expected one sample");
            };
            assert_eq!((&sample.request.id, sample.prefix), (&resumed, 1_000));
        }

        #[test]
        fn a_checkpoint_resets_the_replay_at_its_step_within_its_second() {
            let w = Workspace::new();
            let scan = agy_scan(&w, Some("25K"), "1.5.17", "1.5.17");
            let checkpoint = scan
                .events
                .iter()
                .find(|e| e.kind == EventKind::Compaction)
                .unwrap();
            let boundaries = super::super::SessionBoundaries::new(&scan.events);
            let session = &*checkpoint.origins.iter().next().unwrap().session;
            let at = checkpoint.time;
            // The checkpoint is step 2; steps 1 and 3 share its second.
            let id = checkpoint.request.as_deref().unwrap();
            let step = |n: char| format!("{}{n}", &id[..id.len() - 1]);
            let (one, three) = (step('1'), step('3'));
            let earlier = (at - 10_000, one.as_str());
            assert!(!boundaries.passed(session, earlier, (at, &one)));
            assert!(boundaries.passed(session, (at, &one), (at, &three)));
            assert!(boundaries.passed(session, earlier, (at, &three)));
            assert!(!boundaries.passed(session, (at, &three), (at + 1_000, &three)));
        }

        #[test]
        fn a_fresh_prefix_survives_only_for_the_model_that_read_it_back() {
            let w = Workspace::new();
            let scan = agy_scan(&w, Some("25K"), "1.5.17", "1.5.17");
            let requests: Vec<&Request> = scan.requests.iter().collect();
            let events: Vec<&StructuralEvent> = scan.events.iter().collect();
            let samples = super::super::compaction_samples(&requests, &events, &[]);
            let survives = super::super::fresh_survival(&requests, &samples);
            let [(model, gap)] = survives.as_slice() else {
                panic!("{survives:?}");
            };
            assert_eq!((model.as_deref(), *gap), (Some("gemini-4-neon"), 5_000));
        }

        #[test]
        fn a_cache_read_on_another_model_is_no_evidence_a_fresh_prefix_survived() {
            let w = Workspace::new();
            let scan = agy_scan_next(&w, Some("25K"), "1.5.17", "1.5.17", "gemini-4-other-high");
            let c = agy_check(&report(&scan)).clone();
            assert!(!c.base.assumptions.iter().any(|a| a.contains("within 5s")));
            assert!(
                c.base
                    .assumptions
                    .iter()
                    .any(|a| a.contains("no fresh post-checkpoint prefix was seen read back")),
                "{:?}",
                c.base.assumptions
            );
        }

        /// `vibes` caps Antigravity at 400k on Kixel's pick alone, by hand as the line's own
        /// change goes, and advises nothing where the server's default is unknown.
        #[test]
        fn an_antigravity_window_gets_kixels_cap_by_hand() {
            let card = |threshold: Option<&str>| {
                let w = Workspace::new();
                let analyzed = report(&agy_scan(&w, threshold, "1.5.17", "1.5.17"));
                crate::report::advice(&analyzed, ReportOptions::default())
                    .into_iter()
                    .find(|i| i.name.starts_with("Auto-compact window"))
                    .unwrap()
            };
            let item = card(Some("500K"));
            assert_eq!(item.value, "500k -> 400k");
            assert_eq!(
                item.sources,
                ["Kixel's pick, for output quality rather than cost."]
            );
            assert!(
                item.text.contains(
                    "No Google page says how output changes with the window, so this rests on Kixel's pick alone."
                ),
                "{}",
                item.text
            );
            let Some(crate::doctor::How::Manual { step, .. }) = &item.how else {
                panic!("{:?}", item.how);
            };
            assert_eq!(
                step,
                "export AGY_CLI_AUTO_COMPACT_OVERRIDE=400000 in the shell that starts agy"
            );
            assert!(!item.quiet);
            // A cap replay over a request that may not have honored the override prices
            // nothing and goes by hand for that reason: here `b` grows past 400k on 1.5.14.
            let w = Workspace::new();
            let mut scan = agy_scan(&w, Some("500K"), "1.5.17", "1.5.17");
            let b = |r: &crate::model::Request| r.session.ends_with('b');
            assert!(scan.requests.iter().any(b));
            for r in scan.requests.iter_mut().filter(|r| b(r)) {
                r.version = Some("1.5.14".into());
                for p in &mut r.parts {
                    p.usage.input = p.usage.input.map(|n| n * 30);
                }
            }
            let mut analyzed = report(&scan);
            let c = agy_check(&analyzed);
            assert!(c.cap_stale, "{:?}", c.cap);
            // `--details` shows the stale reason in place of every price on the cap's row,
            // listed apart or, when the evidence names its window, as an ordinary candidate.
            let cap_row = |report: &Report| {
                let details = text(report, None, true);
                let at = details.find("400000 tokens;").expect("the cap's row");
                let row = &details[at..];
                // The row runs to the next candidate's, or to the assumptions after the last.
                let end = ["Candidate window", "Assumption"]
                    .iter()
                    .filter_map(|next| row.find(next))
                    .min()
                    .unwrap_or(row.len());
                row[..end].to_string()
            };
            let stale = format!("unknown: {}", crate::antigravity::STALE);
            let row = cap_row(&analyzed);
            assert!(row.contains(&stale), "{row}");
            assert!(
                !row.contains('$') && !row.contains("Candidate full cost"),
                "{row}"
            );
            for check in &mut analyzed.checks {
                if let CheckResult::Compaction(c) = check
                    && let Some(cap) = c.cap.take()
                {
                    c.scenarios.push(cap);
                }
            }
            let row = cap_row(&analyzed);
            assert!(row.contains(&stale) && !row.contains("vibes' cap"), "{row}");
            assert!(
                !row.contains('$') && !row.contains("Candidate full cost"),
                "{row}"
            );
            let item = crate::report::advice(&analyzed, ReportOptions::default())
                .into_iter()
                .find(|i| i.name.starts_with("Auto-compact window"))
                .unwrap();
            assert!(
                item.text.contains("so what the cap costs is not measured"),
                "{}",
                item.text
            );
            assert!(
                matches!(&item.how, Some(crate::doctor::How::Manual { reason, .. }) if reason == crate::antigravity::STALE),
                "{:?}",
                item.how
            );
            // At or under the cap there is nothing to change.
            let item = card(Some("300K"));
            assert!(item.quiet && item.how.is_none(), "{item:?}");
            // Unset, agy compacts at a default no record shows, which the cap could raise.
            let item = card(None);
            assert!(item.quiet && item.how.is_none(), "{item:?}");
            assert_eq!(
                item.text,
                format!(
                    "AGY_CLI_AUTO_COMPACT_OVERRIDE is unset, {}, so token-max cannot tell whether it is above the 400k window Kixel caps it at.",
                    crate::antigravity::SERVER_DEFAULT
                )
            );
        }

        #[test]
        fn an_unset_or_unproven_antigravity_threshold_stays_advisory() {
            let w = Workspace::new();
            let analyzed = report(&agy_scan(&w, None, "1.5.17", "1.5.17"));
            let c = agy_check(&analyzed);
            assert_eq!((c.base.current, c.base.action), (None, Action::Advisory));
            assert!(
                c.base
                    .uncertainty
                    .iter()
                    .any(|u| u.contains(crate::antigravity::SERVER_DEFAULT)),
                "{:?}",
                c.base.uncertainty
            );
            // Requests that ran before the override reached every model hold the change back.
            let w = Workspace::new();
            let analyzed = report(&agy_scan(&w, Some("25K"), "1.5.14", "1.5.17"));
            let c = agy_check(&analyzed);
            assert_eq!(c.base.action, Action::Advisory);
            assert!(
                c.base
                    .uncertainty
                    .iter()
                    .any(|u| u == crate::antigravity::STALE)
            );
            // A newest run too old for the override holds it back and says to upgrade.
            let w = Workspace::new();
            let analyzed = report(&agy_scan(&w, Some("25K"), "1.5.17", "1.5.14"));
            let c = agy_check(&analyzed);
            assert_eq!(c.base.action, Action::Advisory);
            let upgrade = c.base.upgrade.as_ref().unwrap();
            assert_eq!(upgrade.ran.as_deref(), Some("1.5.14"));
            assert_eq!(upgrade.needs, crate::antigravity::OVERRIDE_SINCE);
        }
    }
}
