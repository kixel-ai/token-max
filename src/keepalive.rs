//! Keepalive check: price pinging idle sessions just under the cache lifetime, for each cap
//! on how long to keep pinging, against leaving them idle and idle compaction.

use crate::collections::{HashMap, HashSet, IndexMap};

use std::borrow::Cow;
use std::sync::Arc;

use crate::cache::{
    CODEX_CACHE_MILLISECONDS, CacheBoundaries, CacheChain, Touch, observed_ttl, ttl_milliseconds,
};
use crate::compaction::{
    CompactionSamples, History, WindowEvents, WindowOptions, WindowSetting, compaction_samples,
    replay_windows,
};
use crate::idle::{Scopes, recommended_windows, ttls_after};
use crate::model::{
    Action, Agent, BillingPart, Bucket, CheckBase, CompactionCharge, CompactionCheck, Cost,
    Coverage, Estimate, EventKind, Evidence, Harness, Id, IdleAttribution, IdleCheck,
    KeepaliveCheck, KeepaliveMargins, KeepaliveScenario, Margin, Millis, PartKind, PerBucket,
    Profile, Request, Scan, StructuralEvent, Text, Ttl, TtlCheck, Usage, UsageEstimate, Usd,
};
use crate::prices::{
    Catalog, PRICE_SOURCES, STANDARD_ASSUMED, Sample, Signs, TIER_SENSITIVITY, TIER_SIGNS,
    TierScale, price_part, standard_assumed, tier_scale, tier_sensitive, write_billing,
};

const MINUTE: Millis = 60_000;
const DAY: Millis = 24 * 60 * MINUTE;
/// Recurring Claude Code scheduled tasks expire seven days after creation, which bounds a cap.
const LONGEST_CAP: Millis = 7 * DAY;
const SOURCES: [&str; 3] = [
    "https://code.claude.com/docs/en/scheduled-tasks (2026-11-08)",
    "https://code.claude.com/docs/en/prompt-caching (2026-11-07)",
    "https://developers.openai.com/api/docs/guides/prompt-caching (2026-11-08)",
];

/// Inputs to the keepalive checks, which run after the TTL and idle decisions.
pub struct KeepaliveOptions<'a> {
    pub scan: &'a Scan,
    pub catalog: &'a Catalog,
    pub ttls: &'a [&'a TtlCheck],
    pub windows: &'a [&'a CompactionCheck],
    pub summaries: &'a [CompactionCharge],
    pub estimates: &'a IndexMap<Text, UsageEstimate>,
    pub idle: &'a [&'a IdleCheck],
    pub since: Option<Millis>,
    pub now: Millis,
}

/// A duration as the report prints it, such as "50m" or "2h 30m".
pub fn duration(ms: Millis) -> String {
    let minutes = ms / MINUTE;
    let seconds = (ms % MINUTE) / 1000;
    let (days, hours, minutes) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    let parts: Vec<String> = [(days, "d"), (hours, "h"), (minutes, "m"), (seconds, "s")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, unit)| format!("{n}{unit}"))
        .collect();
    if parts.is_empty() {
        "0m".into()
    } else {
        parts.join(" ")
    }
}

/// The policy a scenario names.
pub fn policy(interval: Millis, cap: Millis) -> String {
    format!("every {} for up to {}", duration(interval), duration(cap))
}

fn message(r: &Request) -> impl DoubleEndedIterator<Item = &BillingPart> {
    r.parts.iter().filter(|p| p.kind == PartKind::Message)
}

fn median(mut values: Vec<i64>) -> Option<i64> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

/// How a harness bills one request's cache, so pings and misses price like recorded requests.
#[derive(Clone, Copy)]
enum Cache {
    Claude(Ttl),
    /// A documented 30m minimum lifetime, refreshed by reads, with billed writes.
    Codex,
    CodexLong,
}

impl Cache {
    /// Preserve a request's measured write lifetime instead of substituting ping pricing.
    fn request(self, p: &BillingPart) -> Option<Self> {
        match self {
            Cache::Claude(_) => Some(self),
            Cache::Codex | Cache::CodexLong => {
                let (short, long) = (p.usage.write30m?, p.usage.write12h?);
                if short + long != p.usage.write? || (short > 0 && long > 0) {
                    return None;
                }
                Some(if long > 0 {
                    Cache::CodexLong
                } else {
                    Cache::Codex
                })
            }
        }
    }

    fn usage(self, read: i64, write: i64, ordinary: i64, output: i64) -> Usage {
        let (write5m, write1h, write30m, write12h) = match self {
            Cache::Claude(Ttl::FiveMinutes) => (Some(write), Some(0), None, None),
            Cache::Claude(Ttl::OneHour) => (Some(0), Some(write), None, None),
            Cache::Codex => (None, None, Some(write), Some(0)),
            Cache::CodexLong => (None, None, Some(0), Some(write)),
        };
        Usage {
            input: Some(read + write + ordinary),
            output: Some(output),
            read: Some(read),
            write: Some(write),
            write5m,
            write1h,
            write30m,
            write12h,
            reasoning: None,
            context: None,
        }
    }
}

struct Lifetime {
    ms: Millis,
    cache: Cache,
    reason: String,
}

/// Why a keepalive line leaves its winner open when idle compaction left T3's sessions out.
pub const KEEPALIVE_SPLIT: &str = "the idle-compaction alternative counts sessions T3 could not settle at this line's share, while pings price them in full, so the aggregate winner is unresolved";

/// The cache lifetime pings must beat: the main TTL `doctor` recommends changing to, else the
/// current or observed one. An advisory recommendation is not applied, as in `ttls_after`.
fn claude_lifetime(
    profile: &Profile,
    ttls: &[&TtlCheck],
    requests: &[&Request],
) -> Option<Lifetime> {
    // No one TTL holds across projects that set it differently, so no fallback stands in.
    if profile.ttl.main.varies {
        return None;
    }
    let check = ttls
        .iter()
        .find(|c| c.base.profiles.contains(&profile.id) && c.bucket == Bucket::Main);
    let (ttl, reason) = if let Some(t) = check
        .filter(|c| c.base.action == Action::Change)
        .and_then(|c| c.base.recommended)
    {
        (t, "recommended main TTL")
    } else if let Some(t) = profile.ttl.main.one().value {
        (t, "current main TTL")
    } else {
        let t = requests
            .iter()
            .rev()
            .flat_map(|r| message(r).rev())
            .find_map(observed_ttl)?;
        (t, "main TTL of the latest recorded cache write")
    };
    Some(Lifetime {
        ms: ttl_milliseconds(ttl),
        cache: Cache::Claude(ttl),
        reason: format!("{reason}, {}", ttl.as_str()),
    })
}

/// Keepalive checks for every line of native profiles with main-conversation requests. No
/// setting schedules pings, so profiles share a line when one file sets the TTLs and windows
/// the replay applies.
pub fn keepalive_checks(options: &KeepaliveOptions) -> Vec<KeepaliveCheck> {
    // analyze_scoped can still be pricing context on another core.
    let workers =
        std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).max(1));
    checks(options, workers)
}

fn checks(options: &KeepaliveOptions, workers: usize) -> Vec<KeepaliveCheck> {
    let native = options
        .scan
        .profiles
        .iter()
        .filter(|p| p.harness.replayed() && p.t3.is_none());
    let owner = |p: &Profile| {
        // Both TTLs and the windows the replay applies, compaction writes at the subagent TTL.
        format!(
            "{}:keepalive\n{}",
            p.settings_file,
            crate::rows::compaction_owner(p)
        )
    };
    crate::rows::groups(native, owner)
        .iter()
        .filter_map(|line| check(options, line, workers))
        .collect()
}

/// One session's complete replay at a cap. Unknown geometry excludes the session from
/// every cap, so alternatives and sensitivities always compare the same recorded work.
#[derive(Default)]
struct Run {
    recorded: Usd,
    pings: Vec<Usd>,
    finals: Vec<Usd>,
    reads: HashMap<Text, i64>,
    charges: Charges,
    /// Charges at shorter caps that stop in the same final period.
    prefixes: Vec<Charges>,
}

#[derive(Clone, Default)]
struct Charges {
    conditional: bool,
    assumed: bool,
    tiers: HashMap<Option<TierScale>, Usd>,
}

impl Charges {
    fn add(&mut self, charge: &Cost, scale: Option<TierScale>) -> Option<Usd> {
        self.conditional |= tier_sensitive(charge);
        self.assumed |= standard_assumed(charge);
        let usd = charge.total_usd?;
        *self.tiers.entry(scale).or_default() += usd;
        Some(usd)
    }
}

struct Session<'a> {
    requests: Vec<&'a Request>,
    main: Vec<&'a Request>,
    events: Vec<&'a StructuralEvent>,
    windows: Vec<WindowSetting<'a>>,
    ttls: PerBucket<Option<Ttl>>,
}

#[derive(Clone, Copy)]
enum Tick<'a> {
    Request(&'a Request),
    Boundary(Option<i64>),
    UndoIdle { pre: i64, full: i64 },
    Ping(&'a Request, u64, bool),
}

/// Recorded geometry and measured warmth, independent of the ping policy.
struct Timeline<'a> {
    ticks: Vec<(Millis, Tick<'a>)>,
    idle_summaries: HashSet<&'a str>,
    active_events: Vec<&'a StructuralEvent>,
    original: HashMap<&'a str, &'a Request>,
    observed_reads: HashMap<(&'a str, usize), Option<i64>>,
}

struct Contribution {
    avoided: Usd,
    ping: Usd,
    closed: Usd,
    pings: u64,
    rescued: u64,
    finals: Arc<[Usd]>,
    charges: Charges,
}

struct Replayer<'a> {
    options: &'a KeepaliveOptions<'a>,
    samples: &'a CompactionSamples<'a>,
    events: &'a WindowEvents<'a>,
    lifetime: &'a Lifetime,
    interval: Millis,
    new: i64,
    output: i64,
    since: Millis,
}

impl Replayer<'_> {
    fn prepare<'a>(
        &'a self,
        session: &Session<'a>,
        summaries: &HashMap<&Id, &'a CompactionCharge>,
    ) -> Option<Timeline<'a>> {
        let mut ticks = Vec::with_capacity(session.requests.len() + session.events.len());
        let mut idle_summaries = HashSet::default();
        let mut active_events = vec![];
        for &r in &session.requests {
            ticks.push((r.time, Tick::Request(r)));
        }
        for &e in &session.events {
            if e.idle_attribution == IdleAttribution::Notice && e.time >= self.since {
                // Both pinging and leaving the client idle disable idle compaction.
                let pre = e.pre_tokens?;
                let next = session.main.partition_point(|r| r.time < e.time);
                let full = match session.main.get(next) {
                    Some(r) => message(r).next()?.usage.cached_prefix()?,
                    None => pre,
                };
                ticks.push((e.time, Tick::UndoIdle { pre, full }));
                if let Some(id) = summaries
                    .get(&e.id)
                    .and_then(|s| s.request.as_deref())
                    .or(e.request.as_deref())
                {
                    idle_summaries.insert(id);
                }
            } else {
                ticks.push((e.time, Tick::Boundary(e.post_tokens)));
                active_events.push(e);
            }
        }
        ticks.sort_by_key(|(time, tick)| {
            (
                *time,
                match tick {
                    Tick::Request(r) if message(r).next().is_none() => 0,
                    Tick::Boundary(_) | Tick::UndoIdle { .. } => 1,
                    Tick::Request(_) => 2,
                    Tick::Ping(..) => unreachable!(),
                },
            )
        });
        let original: HashMap<_, _> = session
            .requests
            .iter()
            .filter(|r| r.evidence == crate::model::RequestEvidence::Measured)
            .map(|r| (&*r.id, *r))
            .collect();
        // Only the shared TTL replay decides whether recorded Claude reads survive
        // the chosen policy. The ping simulation separately establishes added warmth.
        let mut observed_reads = HashMap::default();
        if let Cache::Claude(ttl) = self.lifetime.cache {
            let boundaries = CacheBoundaries::new(session.events.iter().copied());
            let mut chain = CacheChain::new([&boundaries]);
            for &r in &session.requests {
                let estimate = self
                    .options
                    .estimates
                    .get(&r.id)
                    .and_then(|e| e.part.as_ref());
                let parts = estimate.map_or(r.parts.as_slice(), std::slice::from_ref);
                let mut message = 0;
                for (part, p) in parts.iter().enumerate() {
                    let replayed = chain.replay(&Touch {
                        request: r,
                        p,
                        part,
                        estimated: estimate.is_some()
                            || r.evidence != crate::model::RequestEvidence::Measured,
                        ttl,
                        cold: false,
                        selected: p.kind == PartKind::Message,
                    });
                    if p.kind == PartKind::Message {
                        observed_reads.insert(
                            (&*r.id, message),
                            replayed.filter(|r| !r.unknown).and_then(|r| r.p.usage.read),
                        );
                        message += 1;
                    }
                }
            }
        }
        Some(Timeline {
            ticks,
            idle_summaries,
            active_events,
            original,
            observed_reads,
        })
    }

    /// Ping ranges are disjoint and end strictly before the next main request.
    /// Merge them into recorded order, after all other ticks at the same time.
    fn expand(
        &self,
        session: &Session,
        timeline: &Timeline,
        cap: u64,
    ) -> Option<(Vec<Request>, HashMap<Text, bool>)> {
        let main = &session.main;
        let mut recorded = timeline.ticks.iter().copied().peekable();
        let mut pings = main
            .iter()
            .enumerate()
            .filter(|(_, r)| r.time >= self.since)
            .flat_map(|(i, &r)| {
                let next = main.get(i + 1);
                (1..=cap).map_while(move |n| {
                    let time = r.end_time + n as Millis * self.interval;
                    next.is_none_or(|b| time < b.time)
                        .then_some((time, Tick::Ping(r, n, next.is_none())))
                })
            })
            .peekable();
        let ticks = std::iter::from_fn(|| match (recorded.peek(), pings.peek()) {
            (Some((t, _)), Some((p, _))) if p < t => pings.next(),
            (Some(_), _) => recorded.next(),
            _ => pings.next(),
        });
        let mut requests = Vec::with_capacity(session.requests.len() + cap as usize);
        let mut ping_ids = HashMap::default();
        let mut offset = 0;
        let mut context = None;
        for (time, tick) in ticks {
            match tick {
                Tick::UndoIdle { pre, full } => {
                    offset += pre - full;
                    context = Some((full, 0));
                }
                Tick::Boundary(post) => {
                    offset = 0;
                    context = post.map(|n| (n, 0));
                }
                Tick::Ping(r, n, final_period) => {
                    let part = message(r).next_back()?;
                    let (input, reply) = context?;
                    let prefix = input + reply + offset;
                    let id = Text::from(format!("keepalive:{}:{n}", r.id));
                    requests.push(Request {
                        id: id.clone(),
                        time,
                        end_time: time,
                        parts: vec![BillingPart {
                            usage: self.lifetime.cache.usage(prefix, self.new, 0, self.output),
                            ..part.clone()
                        }],
                        ..r.clone()
                    });
                    ping_ids.insert(id, final_period);
                    offset += self.new + self.output;
                }
                Tick::Request(r) => {
                    let mut adjusted = self
                        .options
                        .estimates
                        .get(&r.id)
                        .and_then(|e| e.part.as_ref())
                        .map_or_else(
                            || r.clone(),
                            |p| Request {
                                parts: vec![p.clone()],
                                ..r.clone()
                            },
                        );
                    if timeline.idle_summaries.contains(&*r.id) {
                        adjusted.parts.retain(|p| !p.kind.is_compaction());
                    }
                    crate::prices::keep_tier_evidence(r, &mut adjusted.parts);
                    if adjusted.parts.is_empty() {
                        continue;
                    }
                    for p in &mut adjusted.parts {
                        // Advisor calls have their own context; retaining them does not carry
                        // the main conversation's inserted ping turns into their billing.
                        if p.kind == PartKind::Advisor {
                            continue;
                        }
                        let input = p.usage.input;
                        if p.kind == PartKind::Message
                            && offset != 0
                            && matches!((context, input), (Some((before, _)), Some(now)) if now < before)
                        {
                            return None;
                        }
                        let cache = self.lifetime.cache.request(p);
                        if offset != 0 {
                            if !matches!(p.kind, PartKind::Message | PartKind::Compaction) {
                                return None;
                            }
                            p.usage.input = Some(input? + offset);
                            let ordinary_summary = p.kind == PartKind::Compaction
                                && p.usage.read == Some(0)
                                && p.usage.write == Some(0);
                            if !ordinary_summary {
                                let observed = observed_ttl(p);
                                p.usage.write = Some(p.usage.write? + offset);
                                match self.lifetime.cache {
                                    Cache::Codex | Cache::CodexLong => match cache? {
                                        Cache::CodexLong => {
                                            p.usage.write12h = Some(p.usage.write12h? + offset)
                                        }
                                        _ => p.usage.write30m = Some(p.usage.write30m? + offset),
                                    },
                                    Cache::Claude(_) => {
                                        let ttl = if p.kind == PartKind::Compaction {
                                            session.ttls.subagent.or(observed)?
                                        } else {
                                            session.ttls.main?
                                        };
                                        let write = p.usage.write?;
                                        p.usage.write5m =
                                            Some(if ttl == Ttl::FiveMinutes { write } else { 0 });
                                        p.usage.write1h =
                                            Some(if ttl == Ttl::OneHour { write } else { 0 });
                                    }
                                }
                            }
                        }
                        if p.kind == PartKind::Message {
                            context = input.zip(p.usage.output);
                        }
                        if p.kind.is_compaction() {
                            offset = 0;
                            context = None;
                        }
                    }
                    requests.push(adjusted);
                }
            }
        }
        Some((requests, ping_ids))
    }

    fn run(&self, session: &Session, timeline: &Timeline, caps: &[u64]) -> Option<Run> {
        let (requests, ping_ids) = self.expand(session, timeline, *caps.last()?)?;
        let simulation = replay_windows(
            &requests,
            &session.windows,
            &WindowOptions {
                events: self.events,
                estimates: &IndexMap::default(),
                catalog: self.options.catalog,
                samples: self.samples,
                since: self.since,
                ttls: session.ttls.clone(),
                fresh: Default::default(),
            },
        );
        if !simulation.errors.is_empty() {
            return None;
        }
        let mut events: Vec<_> = timeline
            .active_events
            .iter()
            .copied()
            .chain(&simulation.events)
            .collect();
        events.sort_by_key(|e| e.time);
        let mut boundaries = events.into_iter().peekable();
        // Cache entries survive a temporary switch back to another pricing cohort.
        let mut cache: HashMap<_, [Option<(Millis, i64)>; 2]> = HashMap::default();
        let mut run = Run::default();
        let mut summaries: HashMap<&str, Vec<_>> = HashMap::default();
        for added in &simulation.added {
            summaries.entry(&added.request).or_default().push(added);
        }
        for r in simulation.requests.iter().map(AsRef::as_ref) {
            if boundaries.peek().is_some_and(|e| e.time <= r.time) {
                cache.clear();
                while boundaries.peek().is_some_and(|e| e.time <= r.time) {
                    boundaries.next();
                }
            }
            let mut cost = Usd::ZERO;
            let ping = ping_ids.get(&r.id);
            let mut recorded = timeline
                .original
                .get(&*r.id)
                .into_iter()
                .flat_map(|r| message(r))
                .enumerate();
            for p in &r.parts {
                let mut billed = Cow::Borrowed(p);
                if p.kind == PartKind::Message {
                    if r.harness == Harness::Codex
                        && write_billing(p.model.as_deref()?) != Some(true)
                    {
                        return None;
                    }
                    let u = p.usage;
                    let (input, read, write, output) = (u.input?, u.read?, u.write?, u.output?);
                    let ordinary = input - read - write;
                    if ordinary < 0 || read < 0 || write < 0 {
                        return None;
                    }
                    let cacheable = read + write;
                    let cohort = (
                        r.provider.as_deref(),
                        p.model.as_deref(),
                        p.speed.as_deref(),
                        p.geo.as_deref(),
                    );
                    let billing = self.lifetime.cache.request(p)?;
                    let long = matches!(billing, Cache::CodexLong);
                    let entries = cache.entry(cohort).or_default();
                    let modeled = entries
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !long || *i == 1)
                        .filter_map(|(_, entry)| {
                            entry
                                .filter(|(until, _)| r.time < *until)
                                .map(|(_, prefix)| prefix)
                        })
                        .max()
                        .map(|prefix| cacheable.min(prefix))
                        .unwrap_or(0);
                    let observed = recorded.next().filter(|(_, source)| *source == p);
                    // Measured reads can be externally warmed even after the local entry
                    // expires. They prove warmth only for the unchanged recorded context.
                    let measured = match observed {
                        Some((part, source)) => match billing {
                            Cache::Claude(_) => timeline
                                .observed_reads
                                .get(&(&*r.id, part))
                                .copied()
                                .flatten()?,
                            _ => source.usage.read?,
                        },
                        None => 0,
                    };
                    let reads = modeled.max(measured);
                    billed = Cow::Owned(BillingPart {
                        usage: billing.usage(reads, cacheable - reads, ordinary, output),
                        ..p.clone()
                    });
                    if ping.is_none() {
                        run.reads.insert(r.id.clone(), reads);
                    }
                    entries[usize::from(long)] = Some((
                        r.end_time
                            + if long {
                                12 * 60 * MINUTE
                            } else {
                                self.lifetime.ms
                            },
                        cacheable,
                    ));
                } else if p.kind.is_compaction() {
                    cache.clear();
                    if let Cache::Claude(_) = self.lifetime.cache
                        && p.usage.write != Some(0)
                    {
                        let write = p.usage.write?;
                        let ttl = session.ttls.subagent.or_else(|| observed_ttl(p))?;
                        billed = Cow::Owned(BillingPart {
                            usage: Usage {
                                write5m: Some(if ttl == Ttl::FiveMinutes { write } else { 0 }),
                                write1h: Some(if ttl == Ttl::OneHour { write } else { 0 }),
                                ..p.usage
                            },
                            ..p.clone()
                        });
                    }
                }
                if r.time >= self.since {
                    let priced = price_part(self.options.catalog, r, &billed);
                    cost += run
                        .charges
                        .add(&priced, tier_scale(self.options.catalog, r, &billed))?;
                }
            }
            if r.time < self.since {
                continue;
            }
            // Charge summaries at their triggering request so a shorter cap takes
            // exactly the summaries and tier evidence its own simulation would see.
            if let Some(added) = summaries.remove(&*r.id) {
                for a in added {
                    cost += run.charges.add(&a.summary_cost, a.summary_scale.clone())?;
                }
            }
            match ping {
                Some(true) => {
                    run.finals.push(cost);
                    if run.prefixes.len() + 1 < caps.len()
                        && run.finals.len() as u64 == caps[run.prefixes.len()]
                    {
                        run.prefixes.push(run.charges.clone());
                    }
                }
                Some(false) => run.pings.push(cost),
                None => run.recorded += cost,
            }
        }
        Some(run)
    }

    fn compare(
        &self,
        session: &Session,
        summaries: &HashMap<&Id, &CompactionCharge>,
        caps: &[u64],
    ) -> Option<Vec<Contribution>> {
        let timeline = self.prepare(session, summaries)?;
        let baseline = self.run(session, &timeline, &[0])?;
        // Once no returning gap can fit another ping, all larger caps just
        // extend the final period. The window passes and cache are causal.
        // A trailing recorded summary must also precede the shared suffix.
        let mut full = session
            .main
            .windows(2)
            .filter(|pair| pair[0].time >= self.since)
            .map(|pair| (pair[1].time - pair[0].end_time - 1).max(0) / self.interval)
            .max()
            .unwrap_or(0);
        let last = session.main.last()?;
        let trailing = (session.requests.last()?.time - last.end_time).max(0);
        full = full.max((trailing + self.interval - 1) / self.interval);
        let mut results = Vec::with_capacity(caps.len());
        let mut rest = caps;
        while let Some(&cap) = rest.first() {
            let count = if cap >= full as u64 { rest.len() } else { 1 };
            let group = &rest[..count];
            let run = self.run(session, &timeline, group)?;
            let rescued = run
                .reads
                .iter()
                .filter(|(id, read)| baseline.reads.get(*id) == Some(&0) && **read > 0)
                .count() as u64;
            let avoided = baseline.recorded - run.recorded;
            let mut ping = run.pings.iter().copied().sum::<Usd>();
            let closed = avoided - ping;
            let finals: Arc<[Usd]> = run.finals.into();
            let mut start = 0;
            for (&cap, mut charges) in group
                .iter()
                .zip(run.prefixes.into_iter().chain([run.charges]))
            {
                charges.conditional |= baseline.charges.conditional;
                charges.assumed |= baseline.charges.assumed;
                for usd in charges.tiers.values_mut() {
                    *usd = -*usd;
                }
                for (scale, usd) in &baseline.charges.tiers {
                    *charges.tiers.entry(scale.clone()).or_default() += *usd;
                }
                ping += finals[start..cap as usize].iter().copied().sum();
                start = cap as usize;
                results.push(Contribution {
                    avoided,
                    ping,
                    closed,
                    pings: run.pings.len() as u64,
                    rescued,
                    finals: finals.clone(),
                    charges,
                });
            }
            rest = &rest[count..];
        }
        Some(results)
    }
}

/// The caller runs the first lane and folds each batch in input order so
/// floating-point moments match a serial pass. Rendezvous channels bound
/// each other lane to one outstanding session, even behind a slow one.
fn ordered<T: Sync, U: Send>(
    jobs: &[T],
    workers: usize,
    replay: impl Fn(&T) -> U + Sync,
    mut fold: impl FnMut(U),
) {
    let lanes = workers.min(jobs.len()).max(1);
    let replay = &replay;
    std::thread::scope(|scope| {
        let mut receivers = vec![];
        for lane in 1..lanes {
            let (tx, rx) = std::sync::mpsc::sync_channel(0);
            receivers.push(rx);
            scope.spawn(move || {
                for job in jobs.iter().skip(lane).step_by(lanes) {
                    if tx.send(replay(job)).is_err() {
                        return;
                    }
                }
            });
        }
        for batch in jobs.chunks(lanes) {
            fold(replay(&batch[0]));
            for rx in receivers.iter().take(batch.len() - 1) {
                fold(rx.recv().expect("keepalive worker panicked"));
            }
        }
    });
}

/// New prompt input from consecutive un-compacted turns, excluding the preceding reply.
fn ping_input(requests: &[&Request], scan: &Scan) -> Option<i64> {
    let mut boundaries: HashMap<&str, Vec<Millis>> = HashMap::default();
    for e in scan
        .cache_context
        .boundaries
        .iter()
        .chain(&scan.events)
        .filter(|e| e.kind == EventKind::Compaction)
    {
        for session in
            std::iter::once(e.session.as_ref()).chain(e.origins.iter().map(|o| o.session.as_ref()))
        {
            boundaries.entry(session).or_default().push(e.time);
        }
    }
    for times in boundaries.values_mut() {
        times.sort_unstable();
        times.dedup();
    }
    let mut previous: HashMap<&str, &Request> = HashMap::default();
    let mut growth = vec![];
    for &r in requests {
        let before = previous.insert(&r.session, r);
        let Some(a) = before else {
            continue;
        };
        let mut parts = message(a);
        let (Some(ap), None) = (parts.next(), parts.next()) else {
            continue;
        };
        let mut parts = message(r);
        let (Some(p), None) = (parts.next(), parts.next()) else {
            continue;
        };
        if a.provider != r.provider
            || ap.model != p.model
            || ap.speed != p.speed
            || ap.geo != p.geo
            || a.parts
                .iter()
                .chain(&r.parts)
                .any(|p| p.kind.is_compaction())
            || boundaries.get(&*r.session).is_some_and(|times| {
                times
                    .get(times.partition_point(|&time| time <= a.time))
                    .is_some_and(|&time| time <= r.time)
            })
        {
            continue;
        }
        if let (Some(before), Some(after), Some(reply)) =
            (ap.usage.input, p.usage.input, ap.usage.output)
            && let Some(new) = after.checked_sub(before).and_then(|n| n.checked_sub(reply))
            && new >= 0
        {
            growth.push(new);
        }
    }
    median(growth)
}

fn check(
    options: &KeepaliveOptions,
    line: &crate::rows::Group<'_>,
    workers: usize,
) -> Option<KeepaliveCheck> {
    let profile = line.lead;
    let history = History::new(options.scan, line);
    let installs = crate::version::installs(
        &line.members,
        history.requests.iter().copied(),
        &options.scan.sessions,
    );
    let requests: Vec<_> = history
        .requests
        .into_iter()
        .filter(|r| {
            r.harness == profile.harness
                && ((match r.harness {
                    Harness::Claude => r.agent == Agent::Main,
                    Harness::Codex => r.agent != Agent::Subagent,
                    Harness::OpenCode | Harness::Antigravity => {
                        unreachable!("OpenCode's and Antigravity's cache is not replayed")
                    }
                }) || r.parts.iter().any(|p| p.kind.is_compaction()))
        })
        .collect();
    let main: Vec<_> = requests
        .iter()
        .copied()
        .filter(|r| message(r).next().is_some() && options.since.is_none_or(|s| r.time >= s))
        .collect();
    let first = main.first()?.time;
    let since = options.since.unwrap_or(first);
    let lifetime = match profile.harness {
        Harness::Claude => claude_lifetime(profile, options.ttls, &main),
        Harness::Codex => Some(Lifetime {
            ms: CODEX_CACHE_MILLISECONDS,
            cache: Cache::Codex,
            reason: "documented 30m minimum cache lifetime, refreshed by reads".into(),
        }),
        Harness::OpenCode | Harness::Antigravity => {
            unreachable!("OpenCode's and Antigravity's cache is not replayed")
        }
    };
    let interval = lifetime.as_ref().map(|l| l.ms / 6 * 5);
    let new_tokens = ping_input(&requests, options.scan);
    let output_tokens = median(
        main.iter()
            .filter_map(|r| message(r).next_back()?.usage.output)
            .collect(),
    );
    let scopes = Scopes::new(line);
    let windows = recommended_windows(&scopes, &main, options.windows);
    let mut ttls = ttls_after(
        PerBucket {
            main: profile.ttl.main.value,
            subagent: profile.ttl.subagent.value,
        },
        profile,
        options.ttls,
    );
    if let Some(Lifetime {
        cache: Cache::Claude(ttl),
        ..
    }) = &lifetime
    {
        ttls.main = Some(*ttl);
    }
    let all_events: Vec<_> = history
        .events
        .into_iter()
        .filter(|e| e.kind == EventKind::Compaction)
        .collect();
    let samples = compaction_samples(
        options.catalog,
        &requests,
        &all_events,
        options.summaries,
        &installs,
    );
    let mut window_events = WindowEvents::new(all_events.iter().copied());
    window_events.suppress_idle(since);
    let mut groups: IndexMap<&str, Vec<&Request>> = IndexMap::default();
    for &r in &requests {
        groups.entry(&r.session).or_default().push(r);
    }
    let mut events: HashMap<&str, Vec<&StructuralEvent>> = HashMap::default();
    let mut seen = HashSet::default();
    for &e in &all_events {
        for session in
            std::iter::once(e.session.as_ref()).chain(e.origins.iter().map(|o| o.session.as_ref()))
        {
            if seen.insert((session, &e.id)) {
                events.entry(session).or_default().push(e);
            }
        }
    }
    drop(seen);
    for list in events.values_mut() {
        list.sort_by_key(|e| e.time);
    }
    let mut caps = vec![1];
    let mut returns = 0;
    let mut finals = 0;
    for list in groups.values() {
        let selected: Vec<_> = list
            .iter()
            .copied()
            .filter(|r| r.time >= since && message(r).next().is_some())
            .collect();
        if selected.is_empty() {
            continue;
        }
        finals += 1;
        for pair in selected.windows(2) {
            let gap = pair[1].time - pair[0].end_time;
            if let (Some(l), Some(i)) = (&lifetime, interval) {
                if gap > i {
                    returns += 1;
                }
                if gap >= l.ms {
                    let n = ((gap - l.ms) / i + 1) as u64;
                    if n as Millis * i <= LONGEST_CAP {
                        caps.push(n);
                    }
                }
            }
        }
    }
    caps.sort_unstable();
    caps.dedup();
    let mut scenarios: Vec<_> = caps
        .iter()
        .map(|&cap| KeepaliveScenario {
            cap_ms: cap as Millis * interval.unwrap_or(0),
            pings: 0,
            final_pings: 0,
            rescued: 0,
            ping_cost_usd: 0.0,
            avoided_usd: 0.0,
            savings_usd: 0.0,
            closed_savings_usd: 0.0,
            margins: KeepaliveMargins::default(),
        })
        .collect();
    let mut unpriced = 0;
    let mut priced = 0;
    let mut conditional = false;
    let mut assumed = vec![false; caps.len()];
    // Avoided, ping and closed-savings totals per cap, summed exactly and shown as f64.
    let mut totals = vec![[Usd::ZERO; 3]; caps.len()];
    let mut final_costs: Vec<Vec<Usd>> = vec![vec![]; caps.len()];
    // Each cap's savings per priced session, weighted by its periods, to extrapolate from.
    let mut extrapolations = vec![[Sample::default(); 4]; caps.len()];
    let mut signs = vec![Signs::default(); caps.len()];
    let mut recorded = vec![Usd::ZERO; caps.len()];
    let mut sessions = 0;
    let mut uncertainty = vec![
        "current ping state is unknown: scheduled-task metadata does not establish a task's purpose; recorded turns remain activity, with hypothetical pings added on top".into(),
        "transcripts do not record when clients close or sleep; returning sessions stay awake and final periods ping for the full cap, including beyond the observation window".into(),
    ];
    if let (Some(l), Some(interval), Some(new), Some(output)) =
        (&lifetime, interval, new_tokens, output_tokens)
    {
        let replayer = Replayer {
            options,
            samples: &samples,
            events: &window_events,
            lifetime: l,
            interval,
            new,
            output,
            since,
        };
        let mut summaries = HashMap::default();
        for charge in options.summaries {
            summaries.entry(&charge.event).or_insert(charge);
        }
        let mut jobs = vec![];
        for (session, list) in groups {
            if !list
                .iter()
                .any(|r| r.time >= since && message(r).next().is_some())
            {
                continue;
            }
            let main_list: Vec<_> = list
                .iter()
                .copied()
                .filter(|r| message(r).next().is_some())
                .collect();
            let periods = 1 + main_list
                .windows(2)
                .filter(|pair| pair[0].time >= since && pair[1].time - pair[0].end_time > interval)
                .count() as u64;
            let scope = scopes.scope(main_list[0]);
            let policy = scopes.ttls(scope, &ttls);
            let owned: Vec<_> = windows
                .iter()
                .filter(|w| {
                    w.models
                        .iter()
                        .any(|m| scopes.has_window(scope, w, m.as_deref()))
                })
                .collect();
            let changes = matches!(l.cache, Cache::Claude(ttl) if policy.main != Some(ttl))
                || main_list.iter().any(|r| {
                    let s = scopes.scope(r);
                    scopes.ttls(s, &ttls) != policy
                        || owned.iter().any(|w| {
                            w.models
                                .iter()
                                .any(|m| !scopes.has_window(s, w, m.as_deref()))
                        })
                });
            let job = (!changes).then(|| Session {
                requests: list,
                main: main_list,
                events: events.remove(session).unwrap_or_default(),
                windows: owned
                    .into_iter()
                    .map(|w| WindowSetting {
                        value: w.value,
                        models: &w.models,
                    })
                    .collect(),
                ttls: policy,
            });
            jobs.push((periods, job));
        }
        let replay = |(periods, job): &(u64, Option<Session>)| {
            (
                *periods,
                job.as_ref()
                    .and_then(|s| replayer.compare(s, &summaries, &caps)),
            )
        };
        ordered(&jobs, workers, replay, |(periods, results)| {
            sessions += 1;
            let Some(results) = results else {
                unpriced += periods;
                return;
            };
            priced += periods;
            for (i, c) in results.into_iter().enumerate() {
                conditional |= c.charges.conditional;
                assumed[i] |= c.charges.assumed;
                let s = &mut scenarios[i];
                s.pings += c.pings;
                s.final_pings += caps[i];
                s.rescued += c.rescued;
                let [avoided, ping, closed] = &mut totals[i];
                let weight = periods as f64;
                let [ping_sample, avoided_sample, savings_sample, closed_sample] =
                    &mut extrapolations[i];
                ping_sample.add_weighted(c.ping, weight);
                avoided_sample.add_weighted(c.avoided, weight);
                savings_sample.add_weighted(c.avoided - c.ping, weight);
                closed_sample.add_weighted(c.closed, weight);
                // Each session is complete. Only recorded tiers still need
                // combining across sessions before taking the sign.
                for (scale, usd) in c.charges.tiers {
                    if scale.is_some() {
                        signs[i].add(usd);
                    } else {
                        recorded[i] += usd;
                    }
                }
                *avoided += c.avoided;
                *ping += c.ping;
                *closed += c.closed;
                final_costs[i].resize(caps[i] as usize, Usd::ZERO);
                for (total, &cost) in final_costs[i].iter_mut().zip(c.finals.iter()) {
                    *total += cost;
                }
            }
        });
    } else {
        unpriced = returns + finals;
    }
    for (sign, total) in signs.iter_mut().zip(recorded) {
        sign.add(total);
    }
    // Unpriced periods are extrapolated over from the priced ones, as their share of all.
    let scale = if priced > 0 {
        (priced + unpriced) as f64 / priced as f64
    } else {
        1.0
    };
    let mut margins = vec![];
    for ((s, [avoided, ping, closed]), samples) in
        scenarios.iter_mut().zip(totals).zip(&extrapolations)
    {
        s.avoided_usd = avoided.to_f64() * scale;
        s.ping_cost_usd = ping.to_f64() * scale;
        s.closed_savings_usd = closed.to_f64() * scale;
        s.savings_usd = (avoided - ping).to_f64() * scale;
        let [ping_margin, avoided_margin, savings_margin, closed_margin] = samples.map(|sample| {
            sample
                .estimate_weighted(sessions, (priced + unpriced) as f64)
                .and_then(|e| e.margin)
        });
        s.margins = KeepaliveMargins {
            ping_cost: ping_margin,
            avoided: avoided_margin,
            savings: savings_margin,
            closed_savings: closed_margin,
        };
        margins.push(savings_margin);
    }
    for costs in &mut final_costs {
        for cost in costs {
            *cost = Usd::from_f64(cost.to_f64() * scale);
        }
    }
    if priced == 0 {
        scenarios.clear();
    }
    let idle_checks: Vec<_> = options
        .idle
        .iter()
        .filter(|c| line.covers(&c.base.profiles))
        .collect();
    // The idle alternative must cover the same profiles as the pings it is compared with.
    let same_population = idle_checks
        .iter()
        .all(|c| c.base.profiles.iter().all(|p| line.ids.contains(p)));
    // Idle counts sessions T3 could not settle at the line's share, while pings price every
    // covered session in full, so the two savings would not describe the same sessions.
    let split = idle_checks.iter().any(|c| {
        c.after_recommendations.applicable && c.after_recommendations.coverage.left_out > 0
    });
    // A partial keepalive replay cannot be compared to an all-session idle aggregate.
    // Each idle saving that counts brings its own margin when extrapolated.
    let idle_savings = if profile.harness == Harness::Claude && same_population && !split {
        idle_checks
            .iter()
            .try_fold((0.0_f64, None), |(sum, margin), c| {
                let scenario = &c.after_recommendations;
                if !scenario.applicable {
                    return Some((sum, margin));
                }
                let delta = scenario.delta?;
                if delta.usd >= 0.0 {
                    return Some((sum, margin));
                }
                Some((sum - delta.usd, Margin::plus(margin, delta.margin)))
            })
    } else {
        None
    };
    let (alternative, idle_margin) = idle_savings.unwrap_or((0.0, None));
    let best = scenarios
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.savings_usd.total_cmp(&b.savings_usd));
    // Priced at an assumed tier, a verdict holds only when no tier could reverse it. Only
    // Codex prices at an assumed tier, and it has no idle-compaction alternative.
    let settled = !conditional
        || best.is_some_and(|(i, s)| {
            if s.savings_usd - alternative > 0.0 {
                signs[i].never_loses()
            } else {
                signs.iter().all(Signs::never_saves)
            }
        });
    let comparable =
        settled && priced > 0 && (profile.harness == Harness::Codex || idle_savings.is_some());
    if !settled {
        uncertainty.push(TIER_SENSITIVITY.into());
    }
    // The idle alternative's saving counts toward the verdict, so its assumed tier does too.
    let idle_assumed = idle_savings.is_some()
        && idle_checks.iter().any(|c| {
            let s = &c.after_recommendations;
            s.applicable
                && s.delta.is_some_and(|d| d.usd < 0.0)
                && (standard_assumed(&s.adjustment.on) || standard_assumed(&s.adjustment.off))
        });
    if assumed.iter().any(|&a| a) || idle_assumed {
        uncertainty.push(STANDARD_ASSUMED.into());
    }
    if profile.harness == Harness::Claude && split {
        uncertainty.push(KEEPALIVE_SPLIT.into());
    } else if profile.harness == Harness::Claude && idle_savings.is_none() {
        uncertainty.push("an applicable idle-compaction alternative is unpriced, so the aggregate winner is unresolved".into());
    }
    let margin = best
        .filter(|_| comparable)
        .map(|(_, s)| s.savings_usd - alternative);
    let savings = margin.map(|s| s.max(0.0));
    // The best cap's own margin, which every figure built on it shares, plus the idle
    // alternative's when extrapolated; they come from the same sessions, so they add.
    let error = best.and_then(|(i, _)| Margin::plus(margins[i], idle_margin));
    let recommended = margin.map(|m| {
        if m > 0.0 {
            policy(interval.unwrap(), best.unwrap().1.cap_ms)
        } else {
            "off".into()
        }
    });
    let tier_signs = conditional && recommended.is_some();
    let standard = comparable && best.is_some_and(|(i, _)| assumed[i] || idle_assumed);
    let break_even = scenarios.iter().enumerate()
        .filter(|(_, s)| comparable && margin.is_none_or(|m| m <= 0.0) && s.closed_savings_usd > alternative && s.savings_usd <= alternative)
        .max_by(|(_, a), (_, b)| a.closed_savings_usd.total_cmp(&b.closed_savings_usd))
        .and_then(|(i, s)| {
        let spare = s.closed_savings_usd - alternative;
        if spare <= 0.0 || s.savings_usd > alternative {return None;}
        let mut total = Usd::ZERO;
        let count = final_costs[i].iter().take_while(|&&cost| {total += cost; total.to_f64() <= spare}).count();
        Some(format!("pinging {} wins only if sessions that never came back close within {} of their last request",
            policy(interval.unwrap(), s.cap_ms), duration((count + 1) as Millis * interval.unwrap())))
    });
    if unpriced > 0 && priced > 0 {
        uncertainty.push(format!("{unpriced} periods have unresolved pricing or context geometry; every dollar figure is extrapolated from the {priced} periods that could be priced, assuming the rest resemble them"));
    }
    let elapsed = options.now - since;
    Some(KeepaliveCheck {
        base: CheckBase {
            profile: profile.id.clone(), profiles: line.ids.clone(), history_profiles: main.iter().flat_map(|r| r.profiles.iter().cloned()).collect::<crate::collections::IndexSet<_>>().into_iter().collect(),
            evidence: if priced > 0 {Evidence::Estimated} else {Evidence::Unknown},
            action: Action::Advisory, current: None, recommended,
            owner: crate::owner::SettingOwner::new(crate::owner::Site::NoSetting(match profile.harness {
                Harness::Claude => "a /loop task pings on a fixed schedule with no idle cap, and stops only when cancelled or after seven days",
                Harness::Codex => "Codex has no way to schedule pings",
                Harness::OpenCode | Harness::Antigravity => unreachable!("OpenCode's and Antigravity's cache is not replayed"),
            })),
            since: Some(since), until: Some(options.now),
            window_basis: if options.since.is_some() {"explicit --since window"} else {"available transcript window"}.into(),
            baseline: if alternative > 0.0 {"idle compaction as recommended, with no pings"} else {"sessions left idle, with no pings"}.into(),
            requests: main.len() as u64, coverage: Some(Coverage {priced, total: priced + unpriced, ..Default::default()}),
            savings_usd: savings, margin: error, monthly_savings_usd: savings.filter(|_| elapsed > 0).map(|s| crate::report::monthly(s, Some(since), Some(options.now))), break_even,
            assumptions: vec![
                lifetime.as_ref().map_or_else(|| if profile.ttl.main.varies {"cache lifetime unknown: recorded projects set the main TTL differently".into()} else {"cache lifetime unknown".into()}, |l| format!("cache lifetime: {}", l.reason)),
                "each session is replayed sequentially at each cap and with no pings, carrying cache warmth and ping context; all policies use the same recommended compaction windows and their modeled summary costs".into(),
                "unchanged recorded context retains measured cache reads, including external warmth; rewritten context uses the modeled session-local cache without assuming unrelated activity warms the changed prefix".into(),
                "Codex requests retain a measured uniform 12h write lifetime and inherited long coverage; mixed write lifetimes have unresolved prefix geometry".into(),
                "each ping uses the preceding request's pricing metadata and median new input and output; every later request uses its own provider, model, tier, speed, geography and context tier".into(),
                "compactions replace prior ping context; pings after a boundary use its recorded post-context and survive into the return; missing geometry leaves the session unpriced".into(),
                "pinging competes with idle compaction rather than adding its savings; compaction after the cap is not combined with pings".into(),
                "caps include one ping and the counts needed to rescue recorded returns, up to the seven-day scheduled-task lifetime".into(),
            ].into_iter().chain(tier_signs.then(|| TIER_SIGNS.into())).chain(standard.then(|| STANDARD_ASSUMED.into())).collect(), uncertainty, sources: SOURCES.into_iter().map(String::from).chain(PRICE_SOURCES.into_iter().map(String::from)).collect(),
            upgrade: None,
        }, bucket: "main", lifetime_ms: lifetime.as_ref().map(|l| l.ms), interval_ms: interval,
        ping_input_tokens: new_tokens, ping_output_tokens: output_tokens,
        returns, finals, unpriced, idle_compaction_savings: idle_savings.map(|(usd, margin)| Estimate { usd, margin }), margin_usd: margin, scenarios,
    })
}

#[cfg(test)]
mod test;
