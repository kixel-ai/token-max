//! Claude cache-TTL checks, compaction summary charges, and the shared report every check joins.

use std::sync::Arc;
use std::thread;

use crate::collections::{HashMap, HashSet, IndexMap, IndexSet};

use crate::background::{BackgroundInput, background_checks};
use crate::bash::{BashInput, bash_caps};
use crate::cache::{CacheBoundaries, observed_ttl};
use crate::compaction::{CompactionOptions, compaction_checks, skipped_lines};
use crate::context::{ContextInput, context_costs};
use crate::discovery::{TTL_BILLING_UNKNOWN, TTL_PLAN_DEFAULT};
use crate::estimates::estimate_usage;
use crate::exposure::calibrate;
use crate::fast::{SpeedInput, speed_checks};
use crate::idle::{IdleOptions, idle_checks};
use crate::keepalive::{KeepaliveOptions, keepalive_checks};
use crate::memory::{MemoryInput, memory_checks};
use crate::model::{
    Action, Agent, Api, BillingPart, Bucket, CacheReplayEvidence, CheckBase, CheckResult,
    CompactionCharge, Cost, Coverage, EventKind, Evidence, ExposureSummary, Harness,
    HistoricalCost, Id, Millis, PartKind, PerTtl, PriceSource, Report, Request, RequestEvidence,
    RequestMeta, Scan, StructuralEvent, Text, Ttl, TtlCheck, TtlSensitivity, Unknown,
    UnlinkedSensitivity, Usage, UsageEstimate, Usd, WindowBasisKind,
};
use crate::prices::{
    Catalog, PRICE_SOURCES, PairedSavings, Pairs, Sample, Sum, add_costs, assumed_tier, price_part,
    price_request, server_cost, tier_sensitivity, unknown_cost, zero_cost,
};
use crate::rows::Group;
use crate::safe::{ScanError, identity, iso};
use crate::scenarios::{
    AttemptScenario, ReplayOptions, ReplayTtls, ReplayedPart, cache_bucket, replay_parts,
};
use crate::version::Needs;

/// The v2.1 patch release that added TTL controls.
const TTL_CONTROLS: Needs = Needs::claude(1, 242);

/// The OpenCode release that added `cache.ttl`.
const OPENCODE_TTL_CONTROLS: Needs = Needs::opencode(2, 0);

const TTL_SOURCE: &str = "https://code.claude.com/docs/en/prompt-caching (2026-11-07)";

/// Where Anthropic documents its two cache lifetimes and their write prices.
const ANTHROPIC_TTL_SOURCE: &str =
    "https://platform.claude.com/docs/en/build-with-claude/prompt-caching (2026-11-27)";

/// Where OpenCode documents `cache.ttl`, which it sends on Anthropic's `cache_control`.
const OPENCODE_TTL_SOURCE: &str = "https://opencode.ai/docs/models#cache-lifetime (2026-11-27)";

/// Whether a part counts toward a TTL line for `selected`. OpenCode's one lifetime covers
/// every agent, so its line takes every part sent to Anthropic; its other compactions only
/// mark where a session's cache restarts.
fn in_bucket(r: &Request, p: &BillingPart, selected: Bucket) -> bool {
    if r.harness == Harness::OpenCode {
        return crate::opencode::anthropic(r);
    }
    cache_bucket(r, p).is_none_or(|b| b == selected)
}

/// One decimal place, rounding exact binary halves away from zero.
fn to_fixed1(value: f64) -> String {
    // An exact tie at one decimal is an odd multiple of 1/4; Rust would round it to even.
    let quarters = value.abs() * 4.0;
    if quarters.fract() == 0.0 && quarters % 2.0 == 1.0 {
        return format!("{:.1}", value + 0.05_f64.copysign(value));
    }
    format!("{value:.1}")
}

fn proxy_request(event: &StructuralEvent, previous: Option<&Request>) -> Option<Request> {
    let (Some(pre), Some(post)) = (event.pre_tokens, event.post_tokens) else {
        return None;
    };
    let preceding;
    let pricing = if let Some(pricing) = &event.pricing {
        pricing.as_ref()
    } else {
        preceding = crate::prices::claude_proxy_pricing(previous?);
        &preceding
    };
    Some(Request {
        evidence: RequestEvidence::Estimated,
        id: identity(&event.id.to_string()).into(),
        time: event.time,
        end_time: event.time,
        reference: None,
        turn: None,
        locations: vec![event.location.clone()].into(),
        t3: event.t3.clone(),
        parts: vec![BillingPart {
            model: pricing.model.clone(),
            tier: pricing.tier.clone(),
            speed: pricing.speed.clone(),
            geo: pricing.geo.clone(),
            kind: PartKind::Compaction,
            usage: Usage {
                input: Some(pre),
                output: Some(post),
                read: Some(0),
                write: Some(0),
                write5m: Some(0),
                write1h: Some(0),
                write30m: None,
                write12h: None,
                reasoning: None,
                context: None,
            },
        }],
        meta: RequestMeta {
            harness: event.harness,
            session: event.session.clone(),
            agent: Agent::Subagent,
            mode: None,
            model: pricing.model.clone(),
            provider: pricing.provider.clone()
                .or_else(|| previous.and_then(|r| r.provider.clone())),
            api: Api::Messages,
            source: Some("compaction".into()),
            trigger: event.trigger.as_deref().map(Text::from),
            version: event.version.clone(),
            client: event.client.clone(),
            cwd: event.cwd.clone(),
            effort: None,
            profiles: event.profiles.clone(),
            attempt: None,
            server_tools: Some(crate::model::ServerTools::default()),
            reply_tier: None,
            requested_speed: None,
            requested_ttl: None,
            issues: vec![
                "summary model/tier/provider assumed from preceding metadata in its own file; public API equivalent if endpoint is unrecorded".into(),
            ],
        }
        .into(),
    })
}

/// Pre-window context requests followed by selected requests, addressed by one index.
struct Requests<'s> {
    context: &'s mut [Request],
    selected: &'s mut [Request],
}

impl Requests<'_> {
    fn len(&self) -> usize {
        self.context.len() + self.selected.len()
    }
    fn get(&self, i: usize) -> &Request {
        match i.checked_sub(self.context.len()) {
            Some(j) => &self.selected[j],
            None => &self.context[i],
        }
    }
    fn get_mut(&mut self, i: usize) -> &mut Request {
        match i.checked_sub(self.context.len()) {
            Some(j) => &mut self.selected[j],
            None => &mut self.context[i],
        }
    }
}

/// One boundary's conversation aliases (as session groups) and explicitly linked request.
struct Plan {
    groups: Vec<usize>,
    explicit: Option<usize>,
}

fn has_compaction(r: &Request) -> bool {
    r.parts.iter().any(|p| p.kind.is_compaction())
}

/// Associate summaries with recorded usage or estimate each unmatched boundary once.
///
/// Attribute linked executor parts to the outside-main bucket when no part already marks a summary.
pub fn compaction_charges(scan: &mut Scan, catalog: &Catalog) -> Vec<CompactionCharge> {
    let Scan {
        requests,
        events,
        cache_context,
        ..
    } = scan;
    let mut all = Requests {
        context: &mut cache_context.requests,
        selected: requests,
    };
    let events: &[StructuralEvent] = events;
    let selected: HashSet<&Id> = events.iter().map(|e| &e.id).collect();
    let mut boundaries: Vec<&StructuralEvent> = cache_context
        .boundaries
        .iter()
        .chain(events)
        .filter(|e| e.kind == EventKind::Compaction)
        .collect();
    boundaries.sort_by_key(|e| e.time);

    // Each request has one session and a unique id, so session groups never overlap and the
    // union of a boundary's alias groups needs no deduplication.
    let times: Vec<Millis> = (0..all.len()).map(|i| all.get(i).time).collect();
    let (groups, plans) = {
        let mut group_of: HashMap<&str, usize> = HashMap::default();
        let mut groups: Vec<Vec<usize>> = vec![];
        let mut by_id: HashMap<&str, usize> = HashMap::default();
        for i in 0..all.len() {
            let r = all.get(i);
            let g = *group_of.entry(&*r.session).or_insert_with(|| {
                groups.push(vec![]);
                groups.len() - 1
            });
            groups[g].push(i);
            by_id.insert(&*r.id, i);
        }
        // Stable, so equal times keep their order, as a stable sort of the merged aliases would.
        for group in &mut groups {
            group.sort_by_key(|&i| times[i]);
        }
        let plans: Vec<Plan> = boundaries
            .iter()
            .map(|e| {
                let mut aliases: IndexSet<usize> = IndexSet::default();
                for origin in &e.origins {
                    if let Some(&g) = group_of.get(&*origin.session) {
                        aliases.insert(g);
                    }
                }
                Plan {
                    groups: aliases.into_iter().collect(),
                    explicit: e.request.as_deref().and_then(|id| by_id.get(id).copied()),
                }
            })
            .collect();
        (groups, plans)
    };

    let mut result = vec![];
    let mut claimed = vec![false; all.len()];
    // The latest boundary time in each session group; candidates must follow it.
    let mut last: Vec<Option<Millis>> = vec![None; groups.len()];
    for (e, plan) in boundaries.iter().zip(&plans) {
        // Requests at or before the boundary end each group's prefix.
        let ends: Vec<usize> = plan
            .groups
            .iter()
            .map(|&g| groups[g].partition_point(|&i| times[i] <= e.time))
            .collect();
        let mut linked = plan.explicit;
        let mut pairing = "explicit request identity";
        if linked.is_none() {
            let mut candidates = 0;
            let mut candidate = None;
            // Each group's range starts after its previous boundary, so the ranges scanned for
            // one session never overlap across boundaries.
            for (&g, &end) in plan.groups.iter().zip(&ends) {
                let group = &groups[g];
                let start = last[g].map_or(0, |t| group.partition_point(|&i| times[i] <= t));
                for &i in &group[start.min(end)..end] {
                    if has_compaction(all.get(i)) && !claimed[i] {
                        candidates += 1;
                        candidate = Some(i);
                    }
                }
            }
            if candidates == 1 {
                linked = candidate;
                pairing =
                    "estimated sequence attribution: one recorded summary since preceding boundary";
            }
        }
        for &g in &plan.groups {
            last[g] = Some(e.time);
        }
        let assumptions = [
            "boundary time and duration do not establish summary generation time",
            "precomputed does not prove idle compaction; no missing final boundary proves no summary",
        ];
        if let Some(i) = linked {
            let r = all.get_mut(i);
            if plan.explicit.is_some() {
                r.mark_compaction(!has_compaction(r));
            }
            let r = all.get(i);
            let cost = if claimed[i] {
                zero_cost()
            } else {
                let costs: Vec<Cost> = r
                    .parts
                    .iter()
                    .filter(|p| p.kind.is_compaction())
                    .map(|p| price_part(catalog, r, p))
                    .collect();
                if costs.is_empty() {
                    unknown_cost("the linked request recorded no summary iteration")
                } else {
                    add_costs(&costs)
                }
            };
            claimed[i] = true;
            // The request replay prices the linked request's own parts, so the TTL totals
            // add only a summary it never recorded.
            let unpriced = if cost.total_usd.is_none() && !has_compaction(r) {
                cost.clone()
            } else {
                zero_cost()
            };
            result.push(CompactionCharge {
                event: e.id.clone(),
                request: Some(r.id.clone()),
                evidence: Evidence::Measured,
                cost,
                ttl_cost: PerTtl {
                    five_minutes: unpriced.clone(),
                    one_hour: unpriced,
                },
                assumptions: assumptions
                    .into_iter()
                    .chain([
                        pairing,
                        "recorded usage already included in request costs; linked costs allocated to the first boundary only, do not add again",
                    ])
                    .map(String::from)
                    .collect(),
            });
            continue;
        }
        // The latest request at or before the boundary; on equal times the later alias wins,
        // as the last entry of a stable time sort over the aliases in order.
        let mut preceding: Option<usize> = None;
        for (&g, &end) in plan.groups.iter().zip(&ends) {
            if let Some(&i) = end.checked_sub(1).map(|j| &groups[g][j])
                && preceding.is_none_or(|p| times[i] >= times[p])
            {
                preceding = Some(i);
            }
        }
        let proxy = if e.harness == Harness::Claude {
            proxy_request(e, preceding.map(|i| all.get(i)))
        } else {
            None
        };
        let cost = match &proxy {
            Some(proxy) => price_request(catalog, proxy),
            None => unknown_cost("summary usage/model or preTokens/postTokens proxy unavailable"),
        };
        result.push(CompactionCharge {
            event: e.id.clone(),
            request: None,
            evidence: if proxy.is_some() {
                Evidence::Estimated
            } else {
                Evidence::Unknown
            },
            ttl_cost: PerTtl {
                five_minutes: cost.clone(),
                one_hour: cost.clone(),
            },
            cost,
            assumptions: assumptions
                .into_iter()
                .chain([
                    "preTokens charged at ordinary input; postTokens is a summary-output proxy, not the full resumed context",
                    "warm cache reads can lower input cost; cold writes can raise it up to 2x input before unrecorded system/tool/instruction overhead",
                    "no cache-write split or generation timestamp: the same summary proxy is included in both outside-main TTL scenarios",
                ])
                .map(String::from)
                .collect(),
        });
    }
    result.retain(|charge| selected.contains(&charge.event));
    result
}

/// The default window start: the latest observed write-TTL transition, unless cohorts disagree.
struct Window {
    change: Option<Millis>,
    mixed: bool,
}

fn default_since(requests: &[&Request], selected: Bucket) -> Window {
    let mut cohorts: HashMap<String, (Ttl, Option<Millis>)> = HashMap::default();
    let mut ambiguous = false;
    for r in requests {
        for p in &r.parts {
            if p.kind == PartKind::UnknownCompaction || cache_bucket(r, p) != Some(selected) {
                continue;
            }
            let Some(ttl) = observed_ttl(p) else {
                continue;
            };
            // Sources/agent kinds can legitimately have different policies concurrently.
            // Missing source cannot establish a transition within the outside-main bucket.
            if selected == Bucket::Subagent && r.source.is_none() {
                ambiguous = true;
            }
            let agent = match r.agent {
                Agent::Main => "main",
                Agent::Subagent => "subagent",
                Agent::Unknown => "unknown",
            };
            let kind = match p.kind {
                PartKind::Message => "message",
                PartKind::Compaction => "compaction",
                PartKind::Advisor => "advisor",
                PartKind::Unknown | PartKind::UnknownCompaction => "unknown",
            };
            let key = format!(
                "{}:{agent}:{kind}:{}",
                r.source.as_deref().unwrap_or(""),
                p.model.as_deref().unwrap_or("")
            );
            let change = match cohorts.get(&key) {
                Some(&(previous, _)) if previous != ttl => Some(r.time),
                Some(&(_, change)) => change,
                None => None,
            };
            cohorts.insert(key, (ttl, change));
        }
    }
    let ttls: HashSet<Ttl> = cohorts.values().map(|&(ttl, _)| ttl).collect();
    if ttls.len() > 1 || ambiguous {
        return Window {
            change: None,
            mixed: true,
        };
    }
    Window {
        change: cohorts.values().filter_map(|&(_, change)| change).max(),
        mixed: false,
    }
}

/// One cache replay of a profile's requests, restricted to the checked bucket's selected parts.
struct Replay {
    comparison: Cost,
    fixed: Cost,
    predecessors: HashSet<Text>,
    evidence: Vec<CacheReplayEvidence>,
}

/// A [`Replay`] totaled as its parts arrive, so none is kept.
#[derive(Default)]
struct Totals {
    comparison: Sum,
    fixed: Sum,
    predecessors: HashSet<Text>,
    evidence: Vec<CacheReplayEvidence>,
}

impl Totals {
    /// Add one part, returning its cache cost.
    fn add(&mut self, item: ReplayedPart) -> Cost {
        if let Some(e) = item.evidence {
            for predecessor in &e.predecessors {
                self.predecessors.insert(predecessor.request.clone());
            }
            self.evidence.push(*e);
        }
        self.comparison.add(&item.components.cache);
        self.fixed.add(&item.components.ordinary);
        self.fixed.add(&item.components.output);
        item.components.cache
    }

    fn finish(self) -> Replay {
        Replay {
            comparison: self.comparison.cost(),
            fixed: self.fixed.cost(),
            predecessors: self.predecessors,
            evidence: self.evidence,
        }
    }
}

/// Shared inputs for every TTL check in one report.
struct TtlInput<'a> {
    scan: &'a Scan,
    catalog: &'a Catalog,
    /// Every pre-window and selected boundary, indexed once for all replays.
    boundaries: &'a CacheBoundaries,
    summaries: &'a [CompactionCharge],
    estimates: &'a IndexMap<Text, UsageEstimate>,
    since: Option<Millis>,
    now: Millis,
}

/// Replays one profile's time-ordered Claude requests for one bucket and window.
struct Replayer<'i, 'a> {
    input: &'i TtlInput<'a>,
    requests: &'i [&'a Request],
    bucket: Bucket,
    since: Millis,
    fixed_ttls: Option<&'i crate::collections::HashMap<(Text, usize), Ttl>>,
}

impl Replayer<'_, '_> {
    fn options(
        &self,
        ttl: Ttl,
        cold_prefixes: bool,
        attempt_scenario: AttemptScenario,
    ) -> ReplayOptions<'_> {
        ReplayOptions {
            estimates: self.input.estimates,
            catalog: self.input.catalog,
            ttls: ReplayTtls::all(ttl),
            since: self.since,
            cold_prefixes,
            estimated_parts: None,
            attempt_scenario,
            fixed_ttls: self.fixed_ttls,
        }
    }

    /// Whether a replayed part is one of the checked bucket's selected parts.
    fn checked(&self, item: &ReplayedPart) -> bool {
        item.selected && in_bucket(item.request, &item.p, self.bucket)
    }

    fn run(&self, ttl: Ttl, cold_prefixes: bool, attempt_scenario: AttemptScenario) -> Replay {
        let options = self.options(ttl, cold_prefixes, attempt_scenario);
        let mut totals = Totals::default();
        for item in replay_parts(
            self.requests.iter().copied(),
            [self.input.boundaries],
            &options,
        ) {
            if self.checked(&item) {
                totals.add(item);
            }
        }
        totals.finish()
    }

    /// Replay 5m and 1h side by side, pairing each part's cache cost as (5m, 1h) with
    /// `unknown` further unpriced items, so neither replay keeps its parts. Both yield the
    /// same parts in the same order: a part's bucket and selection do not depend on its TTL,
    /// and a request id appears once in a profile's requests.
    fn compare(&self, unknown: u64) -> (Replay, Replay, PairedSavings) {
        let short_options = self.options(Ttl::FiveMinutes, false, AttemptScenario::Point);
        let long_options = self.options(Ttl::OneHour, false, AttemptScenario::Point);
        let parts = |options| {
            replay_parts(
                self.requests.iter().copied(),
                [self.input.boundaries],
                options,
            )
            .filter(|item| self.checked(item))
        };
        let mut longs = parts(&long_options);
        let (mut short, mut long, mut pairs) =
            (Totals::default(), Totals::default(), Pairs::default());
        for item in parts(&short_options) {
            let other = longs.next().expect("both replays yield the same parts");
            debug_assert_eq!(
                (&item.request.id, item.part),
                (&other.request.id, other.part)
            );
            let five_minutes = short.add(item);
            pairs.add(&five_minutes, &long.add(other));
        }
        debug_assert!(longs.next().is_none(), "both replays yield the same parts");
        (short.finish(), long.finish(), pairs.savings(unknown))
    }
}

/// Compare 5m and 1h cache lifetimes for one line's bucket over its time-ordered requests.
fn ttl_check(
    input: &TtlInput,
    group: &Group<'_>,
    requests: &[&Request],
    bucket: Bucket,
) -> Option<TtlCheck> {
    let profile = group.lead;
    let TtlInput {
        scan,
        summaries,
        estimates,
        now,
        ..
    } = *input;
    let relevant: Vec<&Request> = requests
        .iter()
        .copied()
        .filter(|r| r.parts.iter().any(|p| in_bucket(r, p, bucket)))
        .collect();
    let boundaries: Vec<&StructuralEvent> = if bucket == Bucket::Subagent {
        scan.events
            .iter()
            .filter(|e| {
                e.harness == Harness::Claude
                    && e.kind == EventKind::Compaction
                    && group.covers(&e.profiles)
            })
            .collect()
    } else {
        vec![]
    };
    if relevant.is_empty() && boundaries.is_empty() {
        return None;
    }
    let window = match input.since {
        None => default_since(requests, bucket),
        Some(_) => Window {
            change: None,
            mixed: false,
        },
    };
    let change = window.change;
    let since = input.since.or(change).unwrap_or_else(|| {
        relevant
            .iter()
            .map(|r| r.time)
            .chain(boundaries.iter().map(|e| e.time))
            .min()
            .expect("a request or boundary")
    });
    let selected: Vec<&Request> = relevant
        .iter()
        .copied()
        .filter(|r| r.time >= since)
        .collect();
    if selected.is_empty() && !boundaries.iter().any(|e| e.time >= since) {
        return None;
    }
    let summary_ids: HashSet<&Id> = boundaries
        .iter()
        .filter(|e| e.time >= since)
        .map(|e| &e.id)
        .collect();
    // A linked charge's TTL cost is zero unless its summary went unrecorded.
    let charged: Vec<&CompactionCharge> = summaries
        .iter()
        .filter(|s| summary_ids.contains(&s.event))
        .collect();
    let summary_cost = PerTtl {
        five_minutes: add_costs(charged.iter().map(|s| &s.ttl_cost.five_minutes)),
        one_hour: add_costs(charged.iter().map(|s| &s.ttl_cost.one_hour)),
    };
    let current_ttl = profile.ttl.get(bucket).one().value;
    let mut fixed_ttls = crate::collections::HashMap::default();
    let mut mismatched_requests = 0;
    let mut mismatched_parts = 0;
    if !scan.defaults && profile.harness == Harness::Claude {
        for r in &selected {
            let mut request_mismatched = false;
            for (part, p) in r
                .parts
                .iter()
                .enumerate()
                .filter(|(_, p)| in_bucket(r, p, bucket))
            {
                let observed = observed_ttl(p);
                let requested = (crate::scenarios::cache_bucket(r, p)
                    == Some(match r.agent {
                        Agent::Main => Bucket::Main,
                        Agent::Subagent => Bucket::Subagent,
                        Agent::Unknown => bucket,
                    }))
                .then_some(r.requested_ttl)
                .flatten();
                let mismatched = current_ttl.is_some_and(|current| {
                    requested.is_some_and(|ttl| ttl != current)
                        || observed.is_some_and(|ttl| ttl != current)
                });
                if !mismatched {
                    continue;
                }
                mismatched_parts += 1;
                request_mismatched = true;
                if let Some(ttl) = observed.or(requested) {
                    fixed_ttls.insert((r.id.clone(), part), ttl);
                }
            }
            mismatched_requests += u64::from(request_mismatched);
        }
    }
    let replayer = Replayer {
        input,
        requests,
        bucket,
        since,
        fixed_ttls: None,
    };
    let replay = |ttl, attempt| replayer.run(ttl, false, attempt);
    // Positive savings when 1h is cheaper than 5m on the parts both replays price.
    let (short, long, paired) = replayer.compare(skipped_lines(scan, &group.ids));
    let mismatch_fixed = if fixed_ttls.is_empty() {
        None
    } else {
        let fixed_replayer = Replayer {
            fixed_ttls: Some(&fixed_ttls),
            ..replayer
        };
        Some(fixed_replayer.compare(skipped_lines(scan, &group.ids)))
    };
    let comparison_cost = PerTtl {
        five_minutes: short.comparison.clone(),
        one_hour: long.comparison.clone(),
    };
    let servers: Vec<Cost> = selected.iter().map(|r| server_cost(r)).collect();
    let fixed_cost = add_costs(
        [&short.fixed]
            .into_iter()
            .chain(&servers)
            .chain([&summary_cost.five_minutes]),
    );
    let cost = PerTtl {
        five_minutes: add_costs([&comparison_cost.five_minutes, &fixed_cost]),
        one_hour: add_costs([&comparison_cost.one_hour, &fixed_cost]),
    };
    let cold_comparison = replayer
        .run(Ttl::OneHour, true, AttemptScenario::Point)
        .comparison;
    let cold = add_costs([&cold_comparison, &fixed_cost]);
    let predecessor =
        |r: &Request| short.predecessors.contains(&r.id) || long.predecessors.contains(&r.id);
    let usage_estimates: Vec<UsageEstimate> = requests
        .iter()
        .filter(|r| {
            (r.time >= since && r.parts.iter().any(|p| in_bucket(r, p, bucket))) || predecessor(r)
        })
        .filter_map(|r| estimates.get(&r.id).cloned())
        .collect();
    let unlinked = usage_estimates
        .iter()
        .any(|e| e.part.is_some())
        .then(|| UnlinkedSensitivity {
            no_billed_attempt: PerTtl {
                five_minutes: replay(Ttl::FiveMinutes, AttemptScenario::NoBilledAttempt).comparison,
                one_hour: replay(Ttl::OneHour, AttemptScenario::NoBilledAttempt).comparison,
            },
            cold_cache: PerTtl {
                five_minutes: replay(Ttl::FiveMinutes, AttemptScenario::ColdCache).comparison,
                one_hour: replay(Ttl::OneHour, AttemptScenario::ColdCache).comparison,
            },
        });
    let benefit = match (
        cold_comparison.total_usd,
        comparison_cost.one_hour.total_usd,
    ) {
        (Some(cold), Some(hour)) => Some(cold - hour),
        _ => None,
    };
    let break_even = match (
        benefit,
        cold_comparison.total_usd,
        comparison_cost.five_minutes.total_usd,
    ) {
        (Some(benefit), Some(cold), Some(short)) if benefit > Usd::ZERO => {
            Some((cold - short).to_f64() / benefit.to_f64())
        }
        _ => None,
    };
    // One value for every project, else unknown.
    let current = &profile.ttl.get(bucket).one();
    // Extrapolated over unpriced parts, so a few of them never leave the winner unknown.
    let gap = paired.usd();
    let recommended = match gap {
        None => None,
        Some(usd) if usd > 0.0 => Some(Ttl::OneHour),
        Some(usd) if usd < 0.0 => Some(Ttl::FiveMinutes),
        Some(_) => current.value,
    };
    let opencode = profile.harness == Harness::OpenCode;
    let controls = if opencode {
        OPENCODE_TTL_CONTROLS
    } else {
        TTL_CONTROLS
    };
    // Each install must honor the setting, since one file sets it for all, whichever
    // provider its latest request used.
    let gate = controls.gate(&crate::version::installs(
        &group.members,
        crate::version::history(scan),
        &scan.sessions,
    ));
    let supported = gate.held.is_none();
    // An unset main TTL varies with billing, so pinning the replay's winner is a change either way.
    let pinnable = current.value.is_none() && current.reason == TTL_BILLING_UNKNOWN;
    let settable = current.value.is_some() || pinnable;
    // OpenCode's warming pings keep caches warm and time themselves from `cache.ttl`, so a
    // change would move pings no replay here prices.
    let warmed = opencode
        && group
            .members
            .iter()
            .any(|p| p.settings.contains_key(crate::opencode::WARMING));
    let applies = supported && settable && !warmed;
    // Advice names only the install an upgrade reaches, and none while an SDK app on the
    // same file is also too old.
    let upgrade = gate.advice.filter(|_| settable);
    let fixed_gap = mismatch_fixed
        .as_ref()
        .and_then(|(_, _, paired)| paired.usd());
    let winner = |value: Option<f64>| {
        value.map(|value| {
            if value > 0.0 {
                1
            } else if value < 0.0 {
                -1
            } else {
                0
            }
        })
    };
    let all_winner = winner(gap);
    let fixed_winner = winner(fixed_gap);
    let winner_reversed = mismatched_parts > 0
        && matches!((all_winner, fixed_winner), (Some(a), Some(b)) if a != 0 && b != 0 && a != b);
    let winner_disappeared = mismatched_parts > 0 && !winner_reversed && all_winner != fixed_winner;
    let sensitivity_uncertain = mismatched_parts > 0 && (winner_reversed || winner_disappeared);
    let action = if sensitivity_uncertain {
        Action::Advisory
    } else {
        match recommended {
            Some(recommended) if applies => {
                if Some(recommended) != current.value {
                    Action::Change
                } else {
                    Action::Keep
                }
            }
            _ => Action::Advisory,
        }
    };
    let savings = if sensitivity_uncertain {
        None
    } else {
        match (current.value, recommended) {
            (Some(current), Some(recommended)) if current == recommended => Some(0.0),
            (Some(Ttl::FiveMinutes), Some(_)) => gap,
            (Some(_), Some(_)) => gap.map(|usd| -usd),
            _ => None,
        }
    };
    let profiles: IndexSet<&str> = relevant
        .iter()
        .flat_map(|r| r.profiles.iter())
        .chain(boundaries.iter().flat_map(|e| e.profiles.iter()))
        .map(String::as_str)
        .collect();
    let mut uncertainty: IndexSet<&str> = [
        "gap replay assumes the same requests, stable prefixes, and no extra work; shared caches and invalidations can change the outcome",
        "unknown source identifiers are never inferred from idle time",
        "unknown part/agent attribution is conditional in both possible buckets; per-check request counts and fixed costs are not additive",
        if opencode {
            "the current Anthropic cache.ttl is applied to history; OpenCode records no request's write lifetime, so each replay writes every request at the lifetime it compares"
        } else {
            "current profile settings are applied to history; project/CLI settings and agent frontmatter may override user defaults"
        },
        "unknown client lifetime and unlogged discarded summaries are not measured zero",
    ]
    .into_iter()
    .collect();
    if !supported {
        uncertainty.insert(
            "current supported client version is not established; recorded latest version is absent or predates TTL controls",
        );
    }
    if sensitivity_uncertain {
        uncertainty.insert(
            "some selected Claude requests recorded a TTL different from the current setting; holding those requests at their recorded lifetime reverses or removes the all-traffic winner, so no settings edit is offered",
        );
    }
    if warmed {
        uncertainty.insert(
            "OpenCode's warming may ping these sessions: its unrecorded pings keep caches warm and time themselves from cache.ttl, which neither replay prices",
        );
    }
    // A plan's overflow onto usage credits gets 5m, which the transcripts don't mark.
    if current.value.is_none() || current.reason == TTL_PLAN_DEFAULT {
        uncertainty.insert(&current.reason);
    }
    if profiles.iter().any(|p| !group.ids.iter().any(|id| id == p)) {
        uncertainty.insert(
            "shared history has ambiguous profile provenance; this is a conditional replay for the named current profile, not assigned historical spend",
        );
    }
    for estimate in &usage_estimates {
        uncertainty.insert(estimate.reason);
        uncertainty.extend(estimate.assumptions.iter().map(String::as_str));
    }
    // The replays price each write at its compared lifetime, not the recorded pricing's 5m.
    let issue = |i: &&Text| &***i != crate::opencode::WRITE_LIFETIME;
    uncertainty.extend(
        selected
            .iter()
            .flat_map(|r| &r.issues)
            .filter(issue)
            .map(|i| &**i),
    );
    uncertainty.extend(
        requests
            .iter()
            .filter(|r| predecessor(r))
            .flat_map(|r| &r.issues)
            .filter(issue)
            .map(|i| &**i),
    );
    uncertainty.extend(short.evidence.iter().map(|e| e.reason));
    uncertainty.extend(long.evidence.iter().map(|e| e.reason));
    uncertainty.extend(cost.five_minutes.unknown.iter().map(Unknown::reason));
    uncertainty.extend(cost.one_hour.unknown.iter().map(Unknown::reason));
    let uncertainty: Vec<String> = uncertainty.into_iter().map(String::from).collect();
    Some(TtlCheck {
        base: CheckBase {
            profile: profile.id.clone(),
            profiles: group.ids.clone(),
            history_profiles: profiles.into_iter().map(String::from).collect(),
            evidence: if recommended.is_some() {
                Evidence::Estimated
            } else {
                Evidence::Unknown
            },
            action,
            current: current.value,
            recommended: if sensitivity_uncertain { None } else { recommended },
            owner: current.owner.clone(),
            since: Some(since),
            until: Some(now),
            window_basis: if input.since.is_some() {
                "explicit --since; current settings applied to history"
            } else if change.is_some() {
                "since latest observed write-TTL transition; not proof of a setting change"
            } else if window.mixed {
                "available history; mixed agent/source TTLs do not establish a shared setting transition"
            } else {
                "available history; no recorded setting change, current settings applied to history"
            }
            .into(),
            baseline: format!(
                "current {} TTL for {}",
                if opencode { "Anthropic" } else { bucket.as_str() },
                profile.root
            ),
            requests: selected.len() as u64,
            coverage: Some(Coverage {
                priced: paired.priced,
                total: paired.total,
                ..Default::default()
            }),
            savings_usd: savings,
            margin: paired.savings.and_then(|s| s.margin),
            monthly_savings_usd: savings
                .filter(|_| now > since)
                .map(|s| crate::report::monthly(s, Some(since), Some(now))),
            break_even: break_even.map(|b| {
                format!(
                    "1h breaks even at {}% of modeled warm-prefix reuse in 5-60 minute gaps",
                    to_fixed1(b * 100.0)
                )
            }),
            assumptions: [
                current.reason.as_str(),
                "latest recorded client version is assumed to remain applicable to current profile controls",
                "1h writes use documented 2x input; first visible request keeps observed reads from prefixes warmed before the window",
                "reuse conversions are limited to the previously cached prefix; new input stays a write",
                "ordinary input, output, server fees and unmatched summary proxies and unrecorded linked summaries are held identical under fixed behavior and cancel; comparisonCost contains cache charges only, even when fixedCost is unknown",
                "unlinked-attempt estimates are comparison-only; original usage/coverage and historical spend remain unknown, never excluded or assigned zero billing",
                "cache evidence retains known, estimated and unknown predecessor witnesses, including pre-window attempts and possible cohorts with missing metadata; request counts and charges cover only the selected window",
                "per-check savings share baselines and must not be summed",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            uncertainty,
            sources: if opencode {
                vec![OPENCODE_TTL_SOURCE, ANTHROPIC_TTL_SOURCE]
            } else {
                vec![TTL_SOURCE]
            }
            .into_iter()
            .chain(PRICE_SOURCES)
                .map(String::from)
                .collect(),
            upgrade: (!sensitivity_uncertain).then_some(upgrade).flatten(),
        },
        window_basis_kind: if input.since.is_some() {
            WindowBasisKind::Explicit
        } else if change.is_some() {
            WindowBasisKind::TtlTransition
        } else {
            WindowBasisKind::Available
        },
        harness: profile.harness,
        bucket,
        one_hour_savings_usd: gap.unwrap_or(0.0),
        comparison_estimate: PerTtl {
            five_minutes: paired.baseline,
            one_hour: paired.alternative,
        },
        cost,
        summary_cost,
        comparison_cost,
        fixed_cost,
        usage_estimates,
        cache_evidence: short.evidence.into_iter().chain(long.evidence).collect(),
        sensitivity: TtlSensitivity {
            cold_prefix1h_usd: cold.total_usd.map(Usd::to_f64),
            cold_prefix1h_comparison_usd: cold_comparison.total_usd.map(Usd::to_f64),
            unlinked,
            mismatched_requests,
            mismatched_parts,
            mismatch_fixed_comparison_cost: mismatch_fixed.as_ref().map(|(short, long, _)| PerTtl {
                five_minutes: short.comparison.clone(),
                one_hour: long.comparison.clone(),
            }),
            mismatch_fixed_comparison_estimate: mismatch_fixed.as_ref().map(|(_, _, paired)| PerTtl {
                five_minutes: paired.baseline,
                one_hour: paired.alternative,
            }),
            mismatch_fixed_one_hour_savings_usd: fixed_gap,
            winner_reversed,
            winner_disappeared,
        },
    })
}

/// How many checks an analysis runs, each counted on a progress line once it lands.
const CHECKS: usize = 11;

/// What an analysis has checked so far, which a progress line watching it shows.
struct Checking<'a> {
    reading: Option<&'a crate::reader::Reading>,
    checked: crate::totals::Checked,
}

impl Checking<'_> {
    /// Show what was checked so far on the progress line, if one watches.
    fn show(&self) {
        if let Some(reading) = self.reading {
            *reading
                .checked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(self.checked.clone());
        }
    }

    /// One check done, its `results` in `scan` tallied.
    fn land(&mut self, results: &[CheckResult], scan: &Scan) {
        self.checked.done += 1;
        if self.reading.is_some() {
            self.checked.check(results, scan);
        }
        self.show();
    }

    /// The context check done, the changes its lines offer tallied: `scan`'s, in a report
    /// generated at `now`.
    fn land_context(&mut self, context: &[crate::model::ContextCost], scan: &Scan, now: Millis) {
        self.checked.done += 1;
        if self.reading.is_some() {
            let found = crate::report::context_tally(context, scan, now);
            self.checked.find(found);
        }
        self.show();
    }
}

/// Inputs to one report.
pub struct AnalyzeOptions<'a> {
    /// The scanned histories; the report keeps them, with linked summaries marked as compaction.
    pub scan: Scan,
    /// Public prices.
    pub catalog: &'a Catalog,
    /// The comparison window start; defaults to the scan's billing window.
    pub since: Option<Millis>,
    /// The window end, which monthly values scale to.
    pub now: Millis,
    /// Recommend turning off context that cost more than this per use.
    pub max_cost_per_use_usd: f64,
    /// Where the report header's counts go once priced, before the checks run, for a
    /// progress line.
    pub reading: Option<&'a crate::reader::Reading>,
}

/// Build the shared report without summing savings from independent checks.
pub fn analyze(options: AnalyzeOptions) -> Result<Report, ScanError> {
    thread::scope(|scope| analyze_scoped(options, scope))
}

fn analyze_scoped<'scope, 'env>(
    options: AnalyzeOptions<'env>,
    scope: &'scope thread::Scope<'scope, 'env>,
) -> Result<Report, ScanError> {
    let AnalyzeOptions {
        mut scan,
        catalog,
        since,
        now,
        max_cost_per_use_usd,
        reading,
    } = options;
    if let (Some(scanned), Some(since)) = (scan.since, since)
        && since < scanned
    {
        return Err(ScanError::new(
            "comparison window predates the scanned billing window",
        ));
    }
    let since = since.or(scan.since);
    let compactions = compaction_charges(&mut scan, catalog);
    crate::t3::attribute_compactions(&mut scan, &compactions);
    crate::controls::tune_windows(&mut scan);
    // Both branches use the finalized scan. Only the later memory check needs the
    // context prices, so earlier checks can run while the worker computes them.
    let scan = Arc::new(scan);
    let context_scan = Arc::clone(&scan);
    let pricing = scope.spawn(move || {
        let scan = context_scan;
        let calibration = calibrate(&scan.exposure, &scan.requests);
        let context = context_costs(&ContextInput {
            scan: &scan.exposure,
            requests: &scan.requests,
            calibration: &calibration,
            profiles: &scan.profiles,
            catalog,
            snapshots: &scan.snapshots,
            max_cost_per_use_usd,
        });
        (calibration, context)
    });
    let estimates = estimate_usage(&scan);
    let mut groups: IndexMap<String, Vec<&Request>> = IndexMap::default();
    for r in &scan.requests {
        let mut profiles: Vec<&str> = r.profiles.iter().map(String::as_str).collect();
        // Profiles sort by UTF-16 code units.
        profiles.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        groups.entry(profiles.join(":")).or_default().push(r);
    }
    let historical: Vec<crate::model::HistoricalCost> = groups
        .into_iter()
        .map(|(key, requests)| {
            let mut cost = Sum::new();
            let mut sample = Sample::default();
            // What each unpriced request is known to cost, such as its tokens beside an
            // unknown server fee, which its extrapolated cost never falls below.
            let mut floors: Vec<f64> = vec![];
            let (mut priced_requests, mut conditional_requests) = (0, 0);
            for &r in &requests {
                let c = price_request(catalog, r);
                if c.total_usd.is_none() {
                    floors.push(c.known_usd.to_f64());
                }
                if let Some(usd) = c.total_usd {
                    sample.add(usd);
                    priced_requests += 1;
                }
                conditional_requests += u64::from(assumed_tier_charge(catalog, r));
                cost.add(&c);
            }
            HistoricalCost {
                bucket: if requests[0].profiles.len() > 1 {
                    format!("shared:{key}")
                } else {
                    key
                },
                profiles: requests[0].profiles.to_vec(),
                requests: requests.len() as u64,
                priced_requests,
                conditional_requests,
                tier_sensitivity: tier_sensitivity(catalog, &requests),
                cost: cost.cost(),
                estimate: crate::prices::floored(
                    sample.estimate(requests.len() as u64),
                    requests.len() as u64,
                    &floors,
                ),
            }
        })
        .collect();
    if let Some(reading) = reading {
        let counts = crate::totals::Counts::of(&scan, Some(&historical));
        *reading
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(counts);
    }
    let mut checking = Checking {
        reading,
        checked: crate::totals::Checked::new(CHECKS, scan.defaults),
    };
    checking.show();
    let boundaries = CacheBoundaries::new(scan.cache_context.boundaries.iter().chain(&scan.events));
    let input = TtlInput {
        scan: &scan,
        catalog,
        boundaries: &boundaries,
        summaries: &compactions,
        estimates: &estimates,
        since,
        now,
    };
    let mut ttls = vec![];
    let claude = || {
        scan.profiles
            .iter()
            .filter(|p| p.harness == Harness::Claude)
    };
    for bucket in Bucket::ALL {
        for group in crate::rows::groups(claude(), |p| crate::rows::ttl_owner(p, bucket)) {
            let mut requests: Vec<&Request> = scan
                .cache_context
                .requests
                .iter()
                .chain(&scan.requests)
                .filter(|r| r.harness == Harness::Claude && group.covers(&r.profiles))
                .collect();
            requests.sort_by_key(|r| r.time);
            ttls.extend(ttl_check(&input, &group, &requests, bucket));
        }
    }
    // OpenCode sends one lifetime for every agent's requests to a provider; Anthropic's is
    // the one with documented lifetimes and write prices, so it alone is replayed.
    let opencode = scan
        .profiles
        .iter()
        .filter(|p| p.harness == Harness::OpenCode);
    for group in crate::rows::ttl_groups(opencode, Bucket::Main) {
        let mut requests: Vec<&Request> = scan
            .cache_context
            .requests
            .iter()
            .chain(&scan.requests)
            .filter(|r| {
                // A summary from any provider restarts the session's cache.
                let summary = r.harness == Harness::OpenCode
                    && r.parts.iter().any(|p| p.kind == PartKind::Compaction);
                (crate::opencode::anthropic(r) || summary) && group.covers(&r.profiles)
            })
            .collect();
        requests.sort_by_key(|r| r.time);
        ttls.extend(ttl_check(&input, &group, &requests, Bucket::Main));
    }
    for check in &mut ttls {
        crate::t3::constrain(&mut check.base, &scan.profiles);
    }
    let ttls: Vec<CheckResult> = ttls.into_iter().map(CheckResult::Ttl).collect();
    checking.land(&ttls, &scan);
    let ttl_refs: Vec<&TtlCheck> = ttls
        .iter()
        .filter_map(|c| match c {
            CheckResult::Ttl(t) => Some(t),
            _ => None,
        })
        .collect();
    let mut windows = compaction_checks(&CompactionOptions {
        scan: &scan,
        catalog,
        summaries: &compactions,
        estimates: &estimates,
        ttls: &ttl_refs,
        since,
        now,
    });
    for check in &mut windows {
        crate::t3::constrain(&mut check.base, &scan.profiles);
    }
    let windows: Vec<CheckResult> = windows.into_iter().map(CheckResult::Compaction).collect();
    checking.land(&windows, &scan);
    let window_refs: Vec<_> = windows
        .iter()
        .filter_map(|c| match c {
            CheckResult::Compaction(c) => Some(c),
            _ => None,
        })
        .collect();
    let mut turn_ends = crate::turn_end::turn_end_checks(&crate::turn_end::TurnEndOptions {
        scan: &scan,
        catalog,
        summaries: &compactions,
        estimates: &estimates,
        windows: &window_refs,
        since,
        now,
    });
    for check in &mut turn_ends {
        crate::t3::constrain(&mut check.base, &scan.profiles);
    }
    let turn_ends: Vec<CheckResult> = turn_ends.into_iter().map(CheckResult::TurnEnd).collect();
    checking.land(&turn_ends, &scan);
    let idle: Vec<CheckResult> = idle_checks(&IdleOptions {
        scan: &scan,
        catalog,
        summaries: &compactions,
        estimates: &estimates,
        ttls: &ttl_refs,
        windows: &window_refs,
        since,
        now,
    })
    .into_iter()
    .map(CheckResult::Idle)
    .collect();
    checking.land(&idle, &scan);
    let idle_refs: Vec<_> = idle
        .iter()
        .filter_map(|c| match c {
            CheckResult::Idle(i) => Some(i),
            _ => None,
        })
        .collect();
    let keepalive: Vec<CheckResult> = keepalive_checks(&KeepaliveOptions {
        scan: &scan,
        catalog,
        ttls: &ttl_refs,
        idle: &idle_refs,
        windows: &window_refs,
        summaries: &compactions,
        estimates: &estimates,
        since,
        now,
    })
    .into_iter()
    .map(CheckResult::Keepalive)
    .collect();
    checking.land(&keepalive, &scan);
    let speed: Vec<CheckResult> = speed_checks(&SpeedInput {
        scan: &scan,
        catalog,
        since,
        now,
    })
    .into_iter()
    .map(CheckResult::Speed)
    .collect();
    checking.land(&speed, &scan);
    let background: Vec<CheckResult> = background_checks(&BackgroundInput {
        scan: &scan,
        catalog,
        since,
        now,
        max_cost_per_use_usd,
    })
    .into_iter()
    .map(CheckResult::Background)
    .collect();
    checking.land(&background, &scan);
    // The Bash timeout cap is advice `vibes` gives, not a check.
    let bash = bash_caps(&BashInput {
        scan: &scan,
        catalog,
        since,
    });
    let t3_idle: Vec<CheckResult> = crate::idle::t3_idle_checks(&IdleOptions {
        scan: &scan,
        catalog,
        summaries: &compactions,
        estimates: &estimates,
        ttls: &ttl_refs,
        windows: &window_refs,
        since,
        now,
    })
    .into_iter()
    .map(CheckResult::T3Idle)
    .collect();
    checking.land(&t3_idle, &scan);
    // Rethrow a worker panic as is, as the serial code would have panicked.
    let (calibration, context) = pricing
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    checking.land_context(&context, &scan, now);
    let memory: Vec<CheckResult> = memory_checks(&MemoryInput {
        scan: &scan,
        context: &context,
        calibration: &calibration,
        catalog,
        since,
        now,
        max_cost_per_use_usd,
    })
    .into_iter()
    .map(CheckResult::Memory)
    .collect();
    checking.land(&memory, &scan);
    let effort: Vec<CheckResult> = crate::effort::effort_checks(&crate::effort::EffortInput {
        scan: &scan,
        catalog,
        since,
        now,
    })
    .into_iter()
    .map(CheckResult::Effort)
    .collect();
    checking.land(&effort, &scan);
    debug_assert_eq!(checking.checked.done, CHECKS, "every check counted once");
    drop((ttl_refs, window_refs, idle_refs));
    let checks = [
        ttls, windows, turn_ends, idle, t3_idle, keepalive, speed, background, memory, effort,
    ]
    .into_iter()
    .flatten()
    .collect();
    let exposure = ExposureSummary {
        calibration,
        assumptions: [
            "component tokens are characters times a per-model ratio calibrated against recorded request totals",
            "Codex and OpenCode record no complete request text to calibrate against, so their components and tool output use OpenAI's rule of thumb of 4 characters per token",
            "OpenCode keeps only each session's latest instructions, skill listing and Code Mode catalog, which every request of the session is taken to have carried at the start of its messages",
            "each component is priced at the cache state of its position in the prompt prefix: tools, system, then message attachments in arrival order",
            "tool output stays in the conversation until it compacts; output the previous request held lies within its content, and newer output follows its input and reply",
            "Claude Code caches through the last message, so a Claude request's content ends at its cached reads plus writes",
            "removing a component is assumed to change nothing else; costs of different components can be added only as an upper bound on the saving",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
    };
    Ok(Report {
        generated_at: iso(now),
        prices: PriceSource {
            source: catalog.source.clone(),
            fetched_at: catalog.fetched_at.clone(),
            bundled: catalog.bundled,
        },
        historical,
        compactions,
        exposure,
        context,
        max_cost_per_use_usd,
        subagents: crate::subagents::subagent_costs(&scan, catalog, now),
        fable: crate::fable::fable_use(&scan, catalog, since, now),
        inbound: crate::inbound::inbound_use(&scan, catalog, since, now),
        lsp: crate::lsp::lsp_use(&scan, since, now),
        checks,
        advisor: crate::advisor::advisor_use(&scan, catalog, since),
        bash,
        assumptions: [
            "host-local read-only analysis that makes no network request of its own; only --ssh connects, to its destinations",
            "measured usage is replayed at the public API rates of the catalog the report names, the closest public measure of a plan's usage, not historical invoices",
            "compaction summary proxies are separate from recorded request charges",
            "unlogged or unresumed summary generation is unknown; a missing final boundary does not establish zero cost",
            "Claude prompt suggestions and session recaps, and Codex automatic recaps, are not logged; every other check's recorded baseline omits them and their cache refreshes",
            "Codex has no user cache-TTL control; its usage is priced but no TTL change is recommended",
            "OpenCode's cache TTL is replayed only for requests it sent straight to Anthropic, and its compaction and warming are not replayed; the rest of its usage is priced but none of those changes is recommended for it",
            "Antigravity's cache lifetime is not replayed, and its transcripts record no prompt: its usage is priced and its compaction threshold replayed, but no cache change is recommended for it, and the cost of its MCP servers, skills and rules is unmeasured, so none is recommended on or off",
            "no summed per-check or joint savings total",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        scan: Arc::into_inner(scan).expect("context pricing worker has joined"),
    })
}

/// Whether a charge in `r` is priced at an assumed tier. A part whose own total is unknown
/// counts when part of it is priced, since that part still reaches the spend floor.
fn assumed_tier_charge(catalog: &Catalog, r: &Request) -> bool {
    r.parts.iter().any(|p| {
        assumed_tier(catalog, r, p) && {
            let c = price_part(catalog, r, p);
            c.total_usd.is_some() || c.known_usd > Usd::ZERO
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Attempt, EstimateEvidence, KnownState, Margin, PrefixEvidence, ReplayOutcome, ScanCoverage,
        Snapshot,
    };
    use crate::owner::SettingOwner;
    use crate::reader::{ScanOptions, scan, usage};
    use crate::report::{ReportOptions, rendered as format_report};
    use crate::test_support::{
        ClaudeUsage, Workspace, claude_usage, make_event, make_profile, make_request, prices,
    };
    use serde_json::{Value, json};

    const MIN: Millis = 60_000;
    /// A fixed report time for tests whose assertions do not depend on it.
    const NOW: Millis = 1_800_000_000_000;
    const M5: Ttl = Ttl::FiveMinutes;
    const H1: Ttl = Ttl::OneHour;
    const UNLINKED: &str = crate::prices::NO_LINKED_USAGE;

    fn data(requests: Vec<Request>, events: Vec<StructuralEvent>) -> Scan {
        let mut profile = make_profile("profile", "synthetic");
        profile.aliases = vec!["synthetic".into()];
        profile.histories = vec![];
        for (bucket, key) in [
            (Bucket::Main, "promptCacheTtl"),
            (Bucket::Subagent, "subagentPromptCacheTtl"),
        ] {
            let ttl = profile.ttl.get_mut(bucket);
            ttl.owner = SettingOwner::key("settings.json", key);
            ttl.reason = "current user setting".into();
        }
        let window = &mut profile.compaction.default;
        window.owner = SettingOwner::file("synthetic");
        window.reason = "unknown".into();
        window.applicable = false;
        let n = requests.len() as u64;
        Scan {
            snapshot_started_at: iso(0),
            snapshot_finished_at: iso(0),
            profiles: vec![profile],
            requests,
            events,
            defaults: true,
            coverage: ScanCoverage {
                requests: n,
                source_known: n,
                tier_known: n,
                ..ScanCoverage::default()
            },
            ..Default::default()
        }
    }

    /// The report with only its TTL checks, so rendered details cover only what these tests vary.
    fn report_at(scan: &Scan, since: Option<Millis>, now: Millis) -> Report {
        let mut report = analyze(AnalyzeOptions {
            scan: scan.clone(),
            catalog: &prices(),
            since,
            now,
            max_cost_per_use_usd: 1.0,
            reading: None,
        })
        .unwrap();
        report.checks.retain(|c| matches!(c, CheckResult::Ttl(_)));
        report
    }

    fn ttls(report: &Report) -> Vec<&TtlCheck> {
        report
            .checks
            .iter()
            .filter_map(|c| match c {
                CheckResult::Ttl(c) => Some(c),
                _ => None,
            })
            .collect()
    }

    /// The first TTL check of a report.
    fn check(scan: &Scan, since: Option<Millis>, now: Millis) -> TtlCheck {
        ttls(&report_at(scan, since, now))[0].clone()
    }

    fn bucket_check(report: &Report, bucket: Bucket) -> &TtlCheck {
        ttls(report)
            .into_iter()
            .find(|c| c.bucket == bucket)
            .unwrap()
    }

    fn at(id: &str, time: Millis) -> Request {
        Request {
            id: id.into(),
            time,
            end_time: time,
            ..make_request()
        }
    }

    fn with(mut r: Request, u: ClaudeUsage) -> Request {
        r.parts[0].usage = claude_usage(u);
        r
    }

    fn u(write: i64, read: i64, ttl: Ttl) -> ClaudeUsage {
        ClaudeUsage {
            write,
            read,
            ttl,
            ..ClaudeUsage::default()
        }
    }

    fn total(cost: &Cost) -> Option<f64> {
        cost.total_usd.map(Usd::to_f64)
    }

    fn retime(r: &mut Request, time: Millis) {
        r.time = time;
        r.end_time = time;
    }

    fn empty_usage() -> Usage {
        usage(&json!({}), Harness::Claude).unwrap()
    }

    fn boundary(id: &str, session: &str, time: Millis) -> StructuralEvent {
        let mut e = make_event(id, session, time, EventKind::Compaction);
        e.version = Some("2.1.314".into());
        e.trigger = Some("auto".into());
        e
    }

    fn details(report: &Report) -> String {
        format_report(
            report,
            ReportOptions {
                width: None,
                color: false,
                unicode: false,
                details: true,
                host: None,
            },
        )
    }

    fn options(w: &Workspace, since: Option<Millis>) -> ScanOptions {
        ScanOptions {
            since,
            ..w.scan_options()
        }
    }

    fn day(text: &str) -> Millis {
        format!("{text}T00:00:00Z")
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_millisecond()
    }

    fn jsonl(records: &[Value]) -> String {
        records.iter().map(|r| format!("{r}\n")).collect()
    }

    #[test]
    fn sources_sharing_a_settings_file_get_one_ttl_line() {
        let session = |prefix: &str, session: &str, profile: &str| {
            [
                (format!("{prefix}-first"), 0, u(1000, 0, M5)),
                (format!("{prefix}-next"), 600_000, u(1100, 0, M5)),
            ]
            .map(|(id, time, usage)| {
                let mut r = with(at(&id, time), usage);
                r.session = session.into();
                r.profiles = vec![profile.into()].into();
                r
            })
        };
        let rooted = |p: &mut crate::model::Profile| {
            for (bucket, key) in [
                (Bucket::Main, "promptCacheTtl"),
                (Bucket::Subagent, "subagentPromptCacheTtl"),
            ] {
                p.ttl.get_mut(bucket).owner =
                    SettingOwner::key("/synthetic/.claude/settings.json", key);
            }
        };
        let main = |s: &Scan| -> Vec<TtlCheck> {
            ttls(&report_at(s, None, 1_200_000))
                .into_iter()
                .filter(|c| c.bucket == Bucket::Main)
                .cloned()
                .collect()
        };
        let mut alone = data(session("native", "native", "profile").to_vec(), vec![]);
        rooted(&mut alone.profiles[0]);
        let alone = main(&alone);
        let mut both = data(
            [
                session("native", "native", "profile"),
                session("t3", "t3", "agent"),
            ]
            .concat(),
            vec![],
        );
        rooted(&mut both.profiles[0]);
        let mut agent = crate::test_support::make_t3_profile("agent", "/synthetic/.claude");
        rooted(&mut agent);
        both.profiles.push(agent);
        let shared = main(&both);
        assert_eq!(shared.len(), 1);
        let line = &shared[0];
        assert_eq!(line.base.profiles, ["profile", "agent"]);
        assert_eq!(line.base.action, Action::Change);
        // Each source's history replays on its own, then the line sums them.
        let one = total(&alone[0].cost.one_hour).unwrap();
        assert!((total(&line.cost.one_hour).unwrap() - 2.0 * one).abs() < 1e-10);
        // An instance whose TTL another owner sets keeps a line of its own.
        both.profiles[1].ttl.main.owner = SettingOwner::thread("agent", "launch environment");
        let split = main(&both);
        let lines: Vec<&[String]> = split.iter().map(|c| c.base.profiles.as_slice()).collect();
        assert_eq!(
            lines,
            [&["profile".to_string()][..], &["agent".to_string()][..]]
        );
    }

    #[test]
    fn opencode_json_and_jsonc_ttl_owners_share_native_and_t3_evidence() {
        for extension in ["json", "jsonc"] {
            let file = format!("/synthetic/opencode.{extension}");
            let mut scan = data(vec![], vec![]);
            let native = &mut scan.profiles[0];
            native.id = "native".into();
            native.harness = Harness::OpenCode;
            native.settings_file = file.clone();
            native.ttl.main.owner = SettingOwner::key(&file, crate::opencode::TTL_KEY);
            let mut agent = crate::test_support::make_t3_profile("agent", "synthetic");
            agent.harness = Harness::OpenCode;
            agent.settings_file = file.clone();
            agent.ttl.main.owner = SettingOwner::key(&file, crate::opencode::TTL_KEY);
            scan.profiles.push(agent);

            let request = |id: &str, time: Millis, profile: &str| {
                let mut request = with(at(id, time), u(1000, 0, M5));
                request.harness = Harness::OpenCode;
                request.profiles = vec![profile.into()].into();
                request
            };
            scan.requests = vec![
                request("native-first", 0, "native"),
                request("agent-first", 600_000, "agent"),
            ];
            scan.coverage.requests = 2;
            scan.coverage.source_known = 2;
            scan.coverage.tier_known = 2;

            let shared_report = report_at(&scan, None, 1_200_000);
            let shared = ttls(&shared_report);
            assert_eq!(shared.len(), 1, "{extension} should share one TTL line");
            assert_eq!(shared[0].base.profiles, ["native", "agent"]);
            assert_eq!(shared[0].base.requests, 2);

            scan.profiles[1].ttl.main.owner =
                SettingOwner::thread("agent", "OPENCODE_CONFIG_CONTENT");
            let split_report = report_at(&scan, None, 1_200_000);
            let split = ttls(&split_report);
            assert_eq!(
                split.len(),
                2,
                "inline TTL should split {extension} evidence"
            );
            assert_eq!(
                split.iter().map(|check| check.base.requests).sum::<u64>(),
                2
            );
        }
    }

    #[test]
    fn ttl_compares_aggregate_net_cost_in_either_direction() {
        let first = make_request();
        let next = with(at("next", 600_000), u(1100, 0, M5));
        let s = data(vec![first.clone(), next.clone()], vec![]);
        let c = check(&s, None, 1_200_000);
        assert_eq!(c.base.recommended, Some(H1));
        assert_eq!(c.base.action, Action::Change);
        let expected = (1100.0 * 8.0 + 1000.0 * 0.2 + 20.0 * 20.0) / 1e6;
        assert!((total(&c.cost.one_hour).unwrap() - expected).abs() < 1e-10);
        assert!(c.base.savings_usd.unwrap() > 0.0);
        assert!(c.base.monthly_savings_usd.unwrap() > 0.0);
        let percent: f64 = c
            .base
            .break_even
            .as_deref()
            .and_then(|b| b.strip_prefix("1h breaks even at "))
            .and_then(|b| b.split_once('%'))
            .map(|(p, _)| p.parse().unwrap())
            .unwrap();
        assert!(percent > 0.0 && percent < 100.0);
        assert!(c.sensitivity.cold_prefix1h_usd.unwrap() > total(&c.cost.five_minutes).unwrap());
        let mut next = next;
        retime(&mut next, 60_000);
        let mut burst = data(vec![first, next], vec![]);
        burst.profiles[0].ttl.main.value = Some(H1);
        let other = check(&burst, None, 1_200_000);
        assert_eq!(other.base.recommended, Some(M5));
        assert_eq!(other.base.action, Action::Change);
        let tie = data(vec![with(make_request(), u(0, 1000, M5))], vec![]);
        assert_eq!(check(&tie, None, 1).base.action, Action::Keep);
    }

    #[test]
    fn requested_ttl_mismatch_downgrades_the_settings_verdict() {
        let first = with(at("first", 0), u(100_000, 0, H1));
        let read = with(at("read", 600_000), u(0, 100_000, H1));
        // Only the requested lifetime disagrees with the setting.
        let mut other = with(at("other", 700_000), u(100_000, 0, H1));
        other.session = "other".into();
        other.requested_ttl = Some(M5);
        let mut scan = data(vec![first, read, other], vec![]);
        scan.defaults = false;
        scan.profiles[0].ttl.main.value = Some(H1);
        let check = check(&scan, Some(0), 1_200_000);
        assert_eq!(check.sensitivity.mismatched_parts, 1);
        assert_eq!(check.base.action, Action::Advisory);
        assert_eq!(check.base.recommended, None);
        assert_eq!(check.base.savings_usd, None);
    }

    #[test]
    fn each_iteration_keeps_its_own_replayed_cache_cost() {
        // A write followed by a read of it in the same request: 1h only makes the write dearer.
        let mut r = make_request();
        let part = r.parts[0].clone();
        r.parts = vec![
            BillingPart {
                usage: claude_usage(u(1000, 0, M5)),
                ..part.clone()
            },
            BillingPart {
                usage: claude_usage(u(0, 1000, M5)),
                ..part
            },
        ];
        let mut s = data(vec![r], vec![]);
        s.profiles[0].ttl.main.value = Some(H1);
        let c = check(&s, None, 1);
        assert_eq!(c.base.recommended, Some(M5));
        assert_eq!(c.base.action, Action::Change);
        assert!((c.base.savings_usd.unwrap() - 1000.0 * (8.0 - 5.0) / 1e6).abs() < 1e-10);
    }

    #[test]
    fn unreadable_lines_are_extrapolated_over_with_a_margin() {
        let next = with(at("next", 600_000), u(1100, 0, M5));
        let mut s = data(vec![make_request(), next.clone()], vec![]);
        s.snapshots = vec![Snapshot {
            file: "synthetic".into(),
            harness: Harness::Claude,
            profiles: vec!["profile".into()],
            archives: vec![],
            bytes: 0,
            device: 0,
            inode: 0,
            times: None,
            deferred_bytes: 0,
            skipped_lines: 10000,
            unreadable: Default::default(),
            lines: 0,
        }];
        let c = check(&s, None, 1_200_000);
        let whole = check(
            &data(vec![make_request(), next.clone()], vec![]),
            None,
            1_200_000,
        );
        // The same winner, its gap scaled to every part, now with a margin of error.
        assert_eq!(c.base.recommended, whole.base.recommended);
        assert!(c.base.recommended.is_some());
        let coverage = c.base.coverage.unwrap();
        assert_eq!(coverage.total, coverage.priced + 10000);
        let scale = coverage.total as f64 / coverage.priced as f64;
        assert!((c.one_hour_savings_usd - whole.one_hour_savings_usd * scale).abs() < 1e-9);
        assert!(c.base.margin.is_some());
        assert_eq!(whole.base.margin, None);
    }

    #[test]
    fn five_minutes_rewrites_a_late_read_and_sessions_do_not_share_cache() {
        let first = with(make_request(), u(1000, 0, H1));
        let read = with(at("read", 600_000), u(100, 1000, H1));
        let result = check(&data(vec![first, read], vec![]), None, 1_200_000);
        assert_eq!(result.base.recommended, Some(H1));
        assert!(total(&result.cost.five_minutes).unwrap() > total(&result.cost.one_hour).unwrap());
        let mut unshared = at("separate", 600_000);
        unshared.session = "different".into();
        let c = check(
            &data(vec![make_request(), unshared], vec![]),
            None,
            1_200_000,
        );
        assert_eq!(c.base.recommended, Some(M5));
    }

    #[test]
    fn a_large_returned_period_decides_the_aggregate() {
        let mut requests: Vec<Request> = (0..4)
            .map(|i| {
                let mut r = Request {
                    id: format!("small-{i}").into(),
                    ..make_request()
                };
                r.session = format!("small-{i}").into();
                with(r, u(10, 0, M5))
            })
            .collect();
        requests.push(with(at("big1", 0), u(1_000_000, 0, M5)));
        requests.push(with(at("big2", 600_000), u(1_000_000, 0, M5)));
        let c = check(&data(requests, vec![]), None, 1_200_000);
        assert_eq!(c.base.recommended, Some(H1));
    }

    #[test]
    fn unknown_billing_pins_the_winner_and_disabled_caching_or_version_stays_advisory() {
        let mut s = data(vec![make_request()], vec![]);
        s.profiles[0].ttl.main.value = None;
        s.profiles[0].ttl.main.reason = crate::discovery::TTL_BILLING_UNKNOWN.into();
        let pinned = check(&s, None, 100);
        assert_eq!(pinned.base.action, Action::Change);
        assert!(pinned.base.recommended.is_some());
        assert_eq!(pinned.base.savings_usd, None);
        s.profiles[0].ttl.main.reason = "prompt caching is disabled".into();
        s.requests[0].version = Some("2.1.100".into());
        let disabled = check(&s, None, 100);
        assert_eq!(disabled.base.action, Action::Advisory);
        // An upgrade alone would not let it apply.
        assert_eq!(disabled.base.upgrade, None);
        s.profiles[0].ttl.main.value = Some(H1);
        // An Agent SDK app pins its own Claude Code, so its old version names no upgrade.
        let sdk = check(&s, None, 100);
        assert_eq!(sdk.base.action, Action::Advisory);
        assert_eq!(sdk.base.upgrade, None);
        s.requests[0].client = Some("cli".into());
        let old = check(&s, None, 100);
        assert_eq!(old.base.action, Action::Advisory);
        let upgrade = old.base.upgrade.expect("only the version holds it back");
        assert_eq!(
            (upgrade.needs, upgrade.ran.as_deref()),
            (TTL_CONTROLS, Some("2.1.100"))
        );
        // An SDK app on the same file just as old would still hold it back after the
        // install's upgrade, so neither names one; a new enough one leaves the advice.
        let mut sdk = s.requests[0].clone();
        sdk.id = "sdk".into();
        sdk.time -= 1;
        sdk.client = Some("sdk-ts".into());
        s.requests.insert(0, sdk);
        let both = check(&s, None, 100);
        assert_eq!(both.base.action, Action::Advisory);
        assert_eq!(both.base.upgrade, None);
        s.requests[0].version = Some("2.1.242".into());
        assert!(check(&s, None, 100).base.upgrade.is_some());
        s.requests.remove(0);
        s.requests[0].parts[0].model = Some("private-internal".into());
        let result = check(&s, None, 100);
        assert_eq!(result.base.recommended, None);
        assert_eq!(result.base.evidence, Evidence::Unknown);
    }

    #[test]
    fn unmatched_summary_proxies_are_charged_once_outside_main() {
        let w = Workspace::new();
        w.fixture(w.claude.join("projects/project/main.jsonl"), "claude.jsonl");
        let s = scan(&options(&w, None)).unwrap();
        let r = report_at(&s, None, day("2026-11-02"));
        assert_eq!(r.scan.requests.len(), 2);
        assert_eq!(r.compactions.len(), 1);
        assert_eq!(r.compactions[0].evidence, Evidence::Estimated);
        assert_eq!(total(&r.compactions[0].cost), Some(0.0064));
        let main = bucket_check(&r, Bucket::Main);
        let sub = bucket_check(&r, Bucket::Subagent);
        assert_eq!(total(&main.summary_cost.five_minutes), Some(0.0));
        assert_eq!(total(&sub.summary_cost.five_minutes), Some(0.0064));
        assert_eq!(total(&sub.cost.five_minutes), Some(0.0064));
        assert!(
            r.compactions[0]
                .assumptions
                .join(" ")
                .contains("generation time")
        );
    }

    #[test]
    fn compaction_and_advisor_iterations_replace_top_level_usage() {
        let w = Workspace::new();
        let u = json!({
            "input_tokens": 0,
            "output_tokens": 10,
            "cache_read_input_tokens": 0,
            "cache_creation_input_tokens": 100,
            "cache_creation": {"ephemeral_5m_input_tokens": 100, "ephemeral_1h_input_tokens": 0},
            "service_tier": "standard",
            "speed": "standard",
        });
        let iteration = |kind: &str, model: Option<&str>| {
            let mut i = u.clone();
            i["type"] = json!(kind);
            if let Some(model) = model {
                i["model"] = json!(model);
            }
            i
        };
        let mut top = u.clone();
        top["inference_geo"] = json!("global");
        top["server_tool_use"] = json!({});
        top["iterations"] = json!([
            iteration("message", None),
            iteration("compaction", None),
            iteration("advisor_message", Some("claude-haiku-5-5")),
        ]);
        let records = [
            json!({
                "type": "assistant",
                "sessionId": "s",
                "timestamp": "2026-11-01T00:00:00Z",
                "version": "2.1.314",
                "requestRef": "summary-api",
                "message": {"id": "m", "model": "claude-opus-5-5", "usage": top},
            }),
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "uuid": "b",
                "sessionId": "s",
                "timestamp": "2026-11-01T00:00:01Z",
                "requestRef": "summary-api",
                "compactMetadata": {"preTokens": 1000, "postTokens": 100},
            }),
        ];
        std::fs::write(
            w.claude.join("projects/project/main.jsonl"),
            jsonl(&records),
        )
        .unwrap();
        let s = scan(&options(&w, None)).unwrap();
        assert_eq!(s.requests[0].parts.len(), 3);
        let r = report_at(&s, None, day("2026-11-02"));
        assert_eq!(r.compactions[0].request.as_ref(), Some(&s.requests[0].id));
        assert_eq!(r.compactions[0].evidence, Evidence::Measured);
        assert_eq!(total(&r.compactions[0].ttl_cost.five_minutes), Some(0.0));
        let sub = bucket_check(&r, Bucket::Subagent);
        assert_eq!(total(&sub.summary_cost.five_minutes), Some(0.0));
        assert!(total(&r.historical[0].cost).unwrap() < 0.002);
    }

    #[test]
    fn default_windows_follow_observed_ttl_changes_unless_explicit() {
        let changed = with(at("change", 600_000), u(1000, 0, H1));
        let s = data(vec![make_request(), changed], vec![]);
        assert_eq!(check(&s, None, 1_200_000).base.since, Some(600_000));
        assert_eq!(check(&s, Some(0), 1_200_000).base.since, Some(0));
    }

    #[test]
    fn spend_extrapolation_never_falls_below_what_an_unpriced_request_is_known_to_cost() {
        let cheap = make_request();
        // Far more tokens than the priced request, beside a server fee with no price.
        let mut dear = with(at("dear", 600_000), u(1_000_000, 0, M5));
        dear.server_tools = Some(crate::model::ServerTools::from_iter([(
            "code_execution_requests".into(),
            1,
        )]));
        let report = report_at(&data(vec![cheap, dear], vec![]), None, 1_200_000);
        let group = &report.historical[0];
        assert_eq!((group.priced_requests, group.requests), (1, 2));
        let known = group.cost.known_usd.to_f64();
        let estimate = group.estimate.unwrap();
        // The priced mean alone would put it at twice the cheap request, far below the known.
        assert!(
            (estimate.usd - known).abs() < 1e-9,
            "{estimate:?} vs {known}"
        );
        assert_eq!(estimate.margin, Some(Margin::Unmeasured));
    }

    #[test]
    fn scenario_invariant_unknown_server_fees_do_not_veto() {
        let mut first = make_request();
        first.server_tools = Some(crate::model::ServerTools::from_iter([(
            "code_execution_requests".into(),
            1,
        )]));
        let mut next = Request {
            id: "later".into(),
            time: 600_000,
            end_time: 600_000,
            ..first.clone()
        };
        let s = data(vec![first.clone(), next.clone()], vec![]);
        let report = report_at(&s, None, 1_200_000);
        let result = ttls(&report)[0];
        assert_eq!(result.base.action, Action::Change);
        assert_eq!(result.base.recommended, Some(H1));
        assert_eq!(total(&result.cost.five_minutes), None);
        assert_eq!(total(&result.cost.one_hour), None);
        assert!(result.base.savings_usd.unwrap() > 0.0);
        assert!(
            details(&report)
                .to_lowercase()
                .contains("identical fixed costs remain unknown")
        );
        // Unknown request usage is not scenario-invariant, so its part is extrapolated over
        // from the one priced part, which leaves no spread to measure a margin from.
        next.parts[0].usage.write = None;
        next.parts[0].usage.read = None;
        let c = check(&data(vec![first, next], vec![]), None, 1_200_000);
        assert!(c.base.recommended.is_some());
        assert_eq!(c.base.margin, Some(Margin::Unmeasured));
    }

    #[test]
    fn mixed_outside_main_agent_ttls_keep_the_available_window() {
        let mut first = make_request();
        first.agent = Agent::Subagent;
        first.source = Some("agent:builtin:general-purpose".into());
        let mut helper = at("helper", 600_000);
        helper.session = "helper-session".into();
        helper.agent = Agent::Subagent;
        helper.source = Some("session_title".into());
        let helper = with(helper, u(1000, 0, H1));
        let again = Request {
            id: "again".into(),
            time: 1_200_000,
            end_time: 1_200_000,
            ..first.clone()
        };
        let result = check(&data(vec![first, helper, again], vec![]), None, 1_800_000);
        assert_eq!(result.base.since, Some(0));
        assert_eq!(result.base.requests, 3);
        assert!(result.base.window_basis.to_lowercase().contains("mixed"));
    }

    #[test]
    fn a_selected_boundary_keeps_its_pre_window_pricing_context() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/main.jsonl");
        w.fixture(&file, "claude.jsonl");
        let text = std::fs::read_to_string(&file).unwrap();
        let text = text.replacen("2026-11-01T00:20:00Z", "2026-11-02T00:20:00Z", 1);
        std::fs::write(&file, text).unwrap();
        let since = day("2026-11-02");
        let s = scan(&options(&w, Some(since))).unwrap();
        assert_eq!(s.requests.len(), 0);
        let result = report_at(&s, Some(since), day("2026-11-03"));
        assert_eq!(total(&result.compactions[0].cost), Some(0.0064));
    }

    #[test]
    fn an_unknown_unmatched_proxy_cancels_without_hiding_its_cost() {
        let mut first = make_request();
        first.agent = Agent::Subagent;
        first.source = Some("agent:builtin:general-purpose".into());
        let next = Request {
            id: "next".into(),
            time: 600_000,
            end_time: 600_000,
            ..first.clone()
        };
        let event = {
            let mut built = StructuralEvent {
                ..boundary("unpriced-summary", "other-session", 300_000)
            };
            built.client = Some("sdk-ts".into());
            built
        };
        let result = check(&data(vec![first, next], vec![event]), None, 1_200_000);
        assert_eq!(result.base.recommended, Some(H1));
        assert_eq!(result.base.action, Action::Change);
        assert_eq!(total(&result.summary_cost.five_minutes), None);
        assert_eq!(total(&result.fixed_cost), None);
        assert_eq!(total(&result.cost.one_hour), None);
        assert!(result.base.savings_usd.unwrap() > 0.0);
    }

    #[test]
    fn a_linked_summary_marks_its_iterations_and_keeps_its_advisor_calls() {
        use PartKind::{Advisor, Compaction, Message, Unknown, UnknownCompaction};
        // With no summary part recorded, the linked message becomes it. An iteration of
        // unknown type isn't priced as summary work, and an advisor call is never one.
        let cases: [(&[PartKind], &[PartKind], Option<f64>); 3] = [
            (
                &[Message, Advisor, Unknown],
                &[Compaction, Advisor, UnknownCompaction],
                Some(0.0),
            ),
            (
                &[Message, Compaction, Unknown],
                &[Message, Compaction, UnknownCompaction],
                Some(0.0),
            ),
            (&[Advisor], &[Advisor], None),
        ];
        for (kinds, marked, unpriced) in cases {
            let mut summary = make_request();
            summary.id = "summary".into();
            let part = BillingPart {
                tier: Some("standard".into()),
                ..summary.parts[0].clone()
            };
            summary.parts = kinds
                .iter()
                .map(|&kind| BillingPart {
                    kind,
                    tier: (kind != Advisor).then(|| part.tier.clone()).flatten(),
                    ..part.clone()
                })
                .collect();
            let mut event = boundary("boundary", &summary.session, summary.time + 1);
            event.request = Some(summary.id.clone());
            let mut scan = data(vec![summary], vec![event]);
            let charges = compaction_charges(&mut scan, &prices());
            assert_eq!(total(&charges[0].cost), None, "{kinds:?}");
            let unknown = &charges[0].ttl_cost.five_minutes;
            assert_eq!(total(unknown), unpriced, "{kinds:?}");
            let r = &scan.requests[0];
            let parts: Vec<_> = r.parts.iter().map(|p| p.kind).collect();
            assert_eq!(parts, marked);
            // An advisor call is priced at its executor's tier, which is now the summary's.
            if marked[0] == Compaction {
                assert!(price_part(&prices(), r, &r.parts[1]).total_usd.is_some());
            }
        }
    }

    #[test]
    fn an_unknown_summary_iteration_claims_its_unlinked_boundary() {
        let mut summary = assistant(0, "summary", 0, 0);
        summary["querySource"] = json!("compact");
        let mut iteration = summary["message"]["usage"].clone();
        iteration["type"] = json!("unrecognized_iteration");
        summary["message"]["usage"]["iterations"] = json!([iteration]);
        let event = compact_boundary(1, "boundary", json!({"preTokens": 1000, "postTokens": 100}));
        let w = profile_with(&[summary, event]);
        let mut scan = scan(&options(&w, None)).unwrap();
        let charges = compaction_charges(&mut scan, &prices());
        assert_eq!(charges[0].request.as_ref(), Some(&scan.requests[0].id));
        assert_eq!(total(&charges[0].cost), None);
        assert_eq!(total(&charges[0].ttl_cost.five_minutes), Some(0.0));
        assert!(!crate::compaction::is_conversation(
            &scan.requests[0].parts[0]
        ));
    }

    #[test]
    fn unknown_comparison_reports_missing_linked_usage_first() {
        let mut r = Request {
            evidence: RequestEvidence::Unknown,
            ..make_request()
        };
        r.issues = vec![UNLINKED.into()];
        r.parts[0].usage = empty_usage();
        r.parts[0].tier = None;
        let c = check(&data(vec![r], vec![]), None, 1_200_000);
        assert_eq!(c.base.recommended, None);
        assert!(
            c.base
                .uncertainty
                .join(" ")
                .contains("no linked assistant usage")
        );
        assert!(
            c.comparison_cost
                .five_minutes
                .unknown
                .iter()
                .map(Unknown::reason)
                .collect::<Vec<_>>()
                .join(" ")
                .contains("usage is not recorded")
        );
    }

    struct Bracket {
        first: Request,
        attempt: Request,
        after: Request,
    }

    fn bracketed_attempt() -> Bracket {
        let first = at("before", 0);
        let mut attempt = Request {
            evidence: RequestEvidence::Unknown,
            reference: Some("attempt-ref".into()),
            ..at("attempt", 600_000)
        };
        attempt.attempt = Some(Attempt {
            max_output_tokens: Some(100),
        });
        attempt.server_tools = None;
        attempt.issues = vec![UNLINKED.into()];
        attempt.parts[0] = BillingPart {
            usage: empty_usage(),
            tier: None,
            speed: None,
            geo: None,
            ..first.parts[0].clone()
        };
        let after = at("after", 1_200_000);
        Bracket {
            first,
            attempt,
            after,
        }
    }

    #[test]
    fn unlinked_attempts_use_matching_bracket_evidence() {
        let Bracket {
            first,
            attempt,
            after,
        } = bracketed_attempt();
        let s = data(vec![first.clone(), attempt, after.clone()], vec![]);
        let report = report_at(&s, None, 1_800_000);
        let c = ttls(&report)[0];
        assert_eq!(c.base.recommended, Some(H1));
        assert_eq!(c.base.action, Action::Change);
        assert_eq!(c.base.requests, 3);
        assert_eq!(c.usage_estimates.len(), 1);
        assert_eq!(c.usage_estimates[0].basis, vec![first.id, after.id]);
        let part = c.usage_estimates[0].part.as_ref().unwrap();
        assert_eq!(part.usage.input, Some(1000));
        assert_eq!(part.usage.output, None);
        let recorded = &report.scan.requests[1];
        assert_eq!(recorded.parts[0].usage.input, None);
        assert_eq!(recorded.evidence, RequestEvidence::Unknown);
        assert_eq!(total(&report.historical[0].cost), None);
        assert_eq!(total(&c.cost.five_minutes), None);
        assert!(c.base.savings_usd.unwrap() > 0.0);
        // A losing cold-cache sensitivity must accompany, not veto, the point estimate.
        let unlinked = c.sensitivity.unlinked.as_ref().unwrap();
        assert!(
            total(&unlinked.cold_cache.one_hour).unwrap()
                > total(&unlinked.cold_cache.five_minutes).unwrap()
        );
        assert!(total(&unlinked.no_billed_attempt.five_minutes).unwrap() > 0.0);
        assert!(details(&report).lines().any(|line| {
            let line = line.to_lowercase();
            line.find("unlinked")
                .is_some_and(|i| line[i..].contains("estimated"))
        }));
    }

    #[test]
    fn growing_context_retries_support_an_estimate_within_the_cache_lifetime() {
        let mut requests: Vec<Request> = (0..20)
            .map(|i| {
                let r = at(&format!("measured-{i}"), i * 1_200_000);
                with(r, u(100_000 + i * 1000, 0, M5))
            })
            .collect();
        let mut attempt = bracketed_attempt().attempt;
        let before = requests.last().unwrap().clone();
        retime(&mut attempt, before.time + 300);
        let mut after = with(at("retry", before.time + 3300), u(1000, 119_000, M5));
        requests.push(attempt.clone());
        let mut all = requests.clone();
        all.push(after.clone());
        let report = report_at(&data(all, vec![]), None, after.time + 1000);
        let c = ttls(&report)[0];
        let estimate = &c.usage_estimates[0];
        assert_eq!(estimate.evidence, EstimateEvidence::Estimated);
        assert_eq!(estimate.basis, vec![before.id.clone(), after.id.clone()]);
        let part = estimate.part.as_ref().unwrap();
        assert_eq!(part.usage.input, Some(119_000));
        assert_eq!(part.usage.read, Some(119_000));
        assert_eq!(part.usage.write, Some(0));
        assert_eq!(part.usage.output, None);
        assert_eq!(c.base.recommended, Some(H1));
        assert!(c.sensitivity.unlinked.is_some());
        let recorded = report
            .scan
            .requests
            .iter()
            .find(|r| r.id == attempt.id)
            .unwrap();
        assert_eq!(recorded.evidence, RequestEvidence::Unknown);
        assert_eq!(recorded.parts[0].usage.input, None);
        assert_eq!(total(&report.historical[0].cost), None);
        retime(&mut after, before.time + 300_000);
        let now = after.time + 1000;
        requests.push(after);
        let expired = check(&data(requests, vec![]), None, now);
        assert_eq!(
            expired.usage_estimates[0].evidence,
            EstimateEvidence::Unknown
        );
        // One unpriced part among twenty clearly 1h-favoring parts cannot flip the winner.
        assert_eq!(expired.base.recommended, Some(H1));
        let coverage = expired.base.coverage.unwrap();
        assert!(coverage.priced < coverage.total);
    }

    #[test]
    fn pre_window_estimated_seeds_keep_provenance_without_charges() {
        let first = with(at("first", 0), u(0, 1000, M5));
        let mut attempt = bracketed_attempt().attempt;
        retime(&mut attempt, 240_000);
        let after = Request {
            id: "after".into(),
            time: 480_000,
            end_time: 480_000,
            ..first.clone()
        };
        let mut other = at("other", 60_000);
        other.session = "other".into();
        let other = with(other, u(10, 0, M5));
        let transition = Request {
            id: "transition".into(),
            time: 420_000,
            end_time: 420_000,
            ..other.clone()
        };
        let transition = with(transition, u(10, 0, H1));
        let s = data(
            vec![first, other, attempt.clone(), transition, after],
            vec![],
        );
        let c = check(&s, None, 600_000);
        assert_eq!(c.base.since, Some(420_000));
        assert_eq!(c.base.requests, 2);
        assert_eq!(c.usage_estimates[0].request, attempt.id);
        assert!((total(&c.comparison_cost.five_minutes).unwrap() - 0.00025).abs() < 1e-10);
        assert_eq!(c.base.recommended, Some(M5));
        let none = &c.sensitivity.unlinked.as_ref().unwrap().no_billed_attempt;
        assert!(total(&none.one_hour).unwrap() < total(&none.five_minutes).unwrap());
        assert!(c.base.assumptions.join(" ").contains("pre-window"));
    }

    struct PreWindow {
        first: Request,
        attempt: Request,
        after: Request,
        other: Request,
        transition: Request,
    }

    fn pre_window_attempt(speed: Option<&str>) -> PreWindow {
        let Bracket {
            mut first,
            mut attempt,
            mut after,
        } = bracketed_attempt();
        first.parts[0].usage = claude_usage(u(1000, 0, H1));
        retime(&mut attempt, 17 * MIN);
        attempt.parts[0].speed = speed.map(Text::from);
        retime(&mut after, 20 * MIN);
        after.parts[0].usage = claude_usage(u(200, 1000, H1));
        let mut other = at("other", 60_000);
        other.session = "other".into();
        other.source = Some("other".into());
        other.parts[0] = BillingPart {
            usage: claude_usage(u(10, 0, M5)),
            ..first.parts[0].clone()
        };
        let mut transition = Request {
            id: "transition".into(),
            time: 18 * MIN,
            end_time: 18 * MIN,
            ..other.clone()
        };
        transition.parts[0].usage = claude_usage(u(10, 0, H1));
        PreWindow {
            first,
            attempt,
            after,
            other,
            transition,
        }
    }

    #[test]
    fn unsupported_pre_window_attempts_leave_their_parts_to_extrapolation() {
        for speed in [None, Some("standard")] {
            let p = pre_window_attempt(speed);
            let s = data(
                vec![
                    p.first,
                    p.other,
                    p.attempt.clone(),
                    p.transition,
                    p.after.clone(),
                ],
                vec![],
            );
            let c = check(&s, None, 21 * MIN);
            assert_eq!(c.base.since, Some(18 * MIN));
            assert_eq!(c.base.requests, 2);
            // The unknown 5m part is extrapolated over from the priced one.
            assert!(c.base.recommended.is_some(), "{speed:?}");
            assert_eq!(c.base.margin, Some(Margin::Unmeasured), "{speed:?}");
            assert_eq!(total(&c.comparison_cost.five_minutes), None);
            assert!(total(&c.comparison_cost.one_hour).is_some());
            assert_eq!(c.usage_estimates[0].request, p.attempt.id);
            assert_eq!(c.usage_estimates[0].evidence, EstimateEvidence::Unknown);
            assert!(c.cache_evidence.iter().any(|e| {
                e.request == p.after.id
                    && e.ttl == M5
                    && e.outcome == ReplayOutcome::Unknown
                    && e.predecessors
                        .iter()
                        .any(|q| q.request == p.attempt.id && q.state == KnownState::Unknown)
            }));
        }
    }

    #[test]
    fn measured_missing_speed_keeps_ambiguity_across_cohorts() {
        let mut p = pre_window_attempt(None);
        p.attempt.evidence = RequestEvidence::Measured;
        p.attempt.attempt = None;
        p.attempt.parts[0].usage = claude_usage(u(0, 1000, H1));
        let mut fast_before = Request {
            id: "fast-before".into(),
            time: 30_000,
            end_time: 30_000,
            ..p.first.clone()
        };
        fast_before.parts[0].speed = Some("fast".into());
        let mut fast_after = Request {
            id: "fast-after".into(),
            time: 21 * MIN,
            end_time: 21 * MIN,
            ..p.after.clone()
        };
        fast_after.parts[0].speed = Some("fast".into());
        let s = data(
            vec![
                p.first,
                fast_before,
                p.other,
                p.attempt.clone(),
                p.transition,
                p.after.clone(),
                fast_after.clone(),
            ],
            vec![],
        );
        let c = check(&s, None, 22 * MIN);
        let coverage = c.base.coverage.unwrap();
        assert!(coverage.priced > 0 && coverage.priced < coverage.total);
        assert!(c.base.margin.is_some());
        for request in [&p.after.id, &fast_after.id] {
            assert!(c.cache_evidence.iter().any(|e| {
                &e.request == request
                    && e.outcome == ReplayOutcome::Unknown
                    && e.predecessors.iter().any(|q| q.request == p.attempt.id)
            }));
        }
    }

    #[test]
    fn unknown_pre_window_state_cancels_when_charges_do_not_depend_on_it() {
        let mut p = pre_window_attempt(None);
        p.after.parts[0].usage = claude_usage(u(1500, 0, H1));
        let s = data(
            vec![p.first, p.other, p.attempt.clone(), p.transition, p.after],
            vec![],
        );
        let c = check(&s, None, 21 * MIN);
        assert_eq!(c.base.recommended, Some(M5));
        assert_eq!(c.usage_estimates[0].evidence, EstimateEvidence::Unknown);
        assert!(c.cache_evidence.iter().any(|e| {
            e.state == KnownState::Unknown
                && e.outcome == ReplayOutcome::Invariant
                && e.predecessors.iter().any(|q| q.request == p.attempt.id)
        }));
    }

    #[test]
    fn a_later_known_touch_resolves_an_unsupported_predecessor() {
        let mut p = pre_window_attempt(None);
        let reset = Request {
            id: "known-reset".into(),
            time: 18 * MIN,
            end_time: 18 * MIN,
            ..p.after.clone()
        };
        retime(&mut p.transition, 19 * MIN);
        let s = data(
            vec![p.first, p.other, p.attempt, reset, p.transition, p.after],
            vec![],
        );
        let report = report_at(&s, None, 21 * MIN);
        let c = ttls(&report)[0];
        assert_eq!(c.base.since, Some(19 * MIN));
        assert_eq!(c.base.recommended, Some(M5));
        assert_eq!(c.usage_estimates.len(), 0);
        assert_eq!(total(&report.historical[0].cost), None);
    }

    #[test]
    fn unsupported_attempts_leave_only_their_comparison_extrapolated() {
        let Bracket {
            first,
            attempt,
            after,
        } = bracketed_attempt();
        let after = with(after, u(1200, 0, M5));
        let mut sub = at("sub", 0);
        sub.agent = Agent::Subagent;
        sub.source = Some("agent:builtin:general-purpose".into());
        sub.session = "child".into();
        let s = data(vec![first, attempt, after, sub], vec![]);
        let report = report_at(&s, None, 1_800_000);
        let main = bucket_check(&report, Bucket::Main);
        let outside = bucket_check(&report, Bucket::Subagent);
        assert!(main.base.margin.is_some());
        assert_eq!(outside.base.margin, None);
        assert_eq!(main.base.requests, 3);
        assert_eq!(main.usage_estimates[0].evidence, EstimateEvidence::Unknown);
        assert!(main.usage_estimates[0].reason.contains("matching"));
        assert_eq!(outside.base.recommended, Some(M5));
        assert_eq!(report.scan.requests.len(), 4);
    }

    #[test]
    fn bracketing_cannot_cross_changes() {
        for change in ["source", "model", "client", "profiles", "boundary"] {
            let Bracket {
                first,
                attempt,
                mut after,
            } = bracketed_attempt();
            let mut events = vec![];
            match change {
                "source" => after.source = Some("different-source".into()),
                "model" => after.parts[0].model = Some("claude-haiku-5-5".into()),
                "client" => after.client = Some("changed-entrypoint".into()),
                "profiles" => after.profiles = vec!["profile".into(), "alias".into()].into(),
                _ => events.push(boundary("boundary", "session", 900_000)),
            }
            let report = report_at(&data(vec![first, attempt, after], events), None, 1_800_000);
            let c = bucket_check(&report, Bucket::Main);
            let coverage = c.base.coverage.unwrap();
            assert!(coverage.priced < coverage.total, "{change}");
            assert_eq!(
                c.usage_estimates[0].evidence,
                EstimateEvidence::Unknown,
                "{change}"
            );
        }
    }

    #[test]
    fn unknown_output_and_ordinary_input_cancel() {
        let mut first = make_request();
        first.parts[0].usage.output = None;
        first.parts[0].usage.input = None;
        let s = data(vec![first, at("after", 600_000)], vec![]);
        let c = check(&s, None, 1_200_000);
        assert_eq!(c.base.recommended, Some(H1));
        assert_eq!(total(&c.fixed_cost), None);
        assert!(total(&c.comparison_cost.one_hour).is_some());
    }

    #[test]
    fn estimation_needs_both_adjacent_measured_brackets() {
        for layout in ["first", "last", "consecutive", "mixed"] {
            let Bracket {
                first,
                attempt,
                after,
            } = bracketed_attempt();
            let mut other = Request {
                id: "other".into(),
                time: 900_000,
                end_time: 900_000,
                ..attempt.clone()
            };
            other.session = if layout == "mixed" {
                "unbracketed-session".into()
            } else {
                attempt.session.clone()
            };
            let requests = match layout {
                "first" => vec![attempt, after],
                "last" => vec![first, attempt],
                _ => vec![first, attempt, other, after],
            };
            let n = requests.len() as u64;
            let c = check(&data(requests, vec![]), None, 1_800_000);
            // An attempt first leaves its follower unpriced too, so nothing is measured; the
            // others extrapolate over their unpriced parts, without a margin from one part.
            let coverage = c.base.coverage.unwrap();
            let margin = match coverage.priced {
                0 => None,
                1 => Some(Margin::Unmeasured),
                _ => c.base.margin.filter(|m| matches!(m, Margin::Usd(_))),
            };
            assert_eq!(c.base.margin, margin, "{layout}");
            assert_eq!(
                c.base.recommended.is_none(),
                coverage.priced == 0,
                "{layout}"
            );
            assert_eq!(coverage.priced == 0, layout == "first", "{layout}");
            if layout == "mixed" {
                assert_eq!(c.base.recommended, Some(H1));
            }
            let coverage = c.base.coverage.unwrap();
            assert!(coverage.priced < coverage.total, "{layout}");
            assert_eq!(c.base.requests, n, "{layout}");
            let estimated = c
                .usage_estimates
                .iter()
                .filter(|e| e.evidence == EstimateEvidence::Estimated)
                .count();
            assert_eq!(estimated, usize::from(layout == "mixed"), "{layout}");
        }
    }

    /// A tierless Claude part counts as an assumed tier when any of it is priced, though a
    /// cache write without its lifetime split leaves its total unknown.
    #[test]
    fn a_partly_priced_tierless_part_counts_as_an_assumed_tier() {
        let catalog = prices();
        let mut r = make_request();
        r.parts[0].tier = None;
        assert!(assumed_tier_charge(&catalog, &r));
        r.parts[0].usage.write5m = None;
        r.parts[0].usage.write1h = None;
        let c = price_part(&catalog, &r, &r.parts[0]);
        assert_eq!(c.total_usd, None);
        assert!(c.known_usd > Usd::ZERO);
        assert!(assumed_tier_charge(&catalog, &r));
        // Nothing priced leaves no assumed charge, nor does a recorded tier.
        r.parts[0].usage = Usage::default();
        assert!(!assumed_tier_charge(&catalog, &r));
        let mut r = make_request();
        r.parts[0].tier = Some("standard".into());
        assert!(!assumed_tier_charge(&catalog, &r));
    }

    #[test]
    fn unknown_rates_for_a_cache_free_part_cancel_but_an_unknown_tier_does_not() {
        let mut first = at("before", 0);
        let after = at("after", 600_000);
        let mut fixed = at("fixed", 0);
        fixed.session = "separate".into();
        fixed.parts[0].model = Some("private-internal".into());
        fixed.parts[0].usage = Usage {
            input: None,
            output: None,
            ..claude_usage(u(0, 0, M5))
        };
        let s = data(vec![first.clone(), after.clone(), fixed], vec![]);
        let result = check(&s, None, 1_200_000);
        assert_eq!(result.base.recommended, Some(H1));
        assert_eq!(total(&result.fixed_cost), None);
        first.parts[0].model = Some("claude-haiku-5-5".into());
        first.parts[0].usage.input = None;
        let c = check(&data(vec![first, after], vec![]), None, 1_200_000);
        assert_eq!(c.base.margin, Some(Margin::Unmeasured));
    }

    #[test]
    fn unknown_kinds_span_both_buckets_while_known_agents_stay_separate() {
        let mut first = at("first", 0);
        first.parts[0].kind = PartKind::Compaction;
        first.parts[0].usage = claude_usage(u(100_000, 0, H1));
        let mut middle = Request {
            id: "middle".into(),
            time: 17 * MIN,
            end_time: 17 * MIN,
            ..first.clone()
        };
        middle.parts[0].kind = PartKind::Unknown;
        middle.parts[0].usage = claude_usage(u(0, 100_000, H1));
        let mut after = Request {
            id: "after".into(),
            time: 20 * MIN,
            end_time: 20 * MIN,
            ..first.clone()
        };
        after.parts[0].usage = claude_usage(u(2000, 100_000, H1));
        let run = |first: &Request, middle: &Request, after: &Request| {
            let s = data(vec![first.clone(), middle.clone(), after.clone()], vec![]);
            check(&s, Some(19 * MIN), NOW)
        };
        let c = run(&first, &middle, &after);
        assert_eq!(c.bucket, Bucket::Subagent);
        assert_eq!(c.base.recommended, None);
        assert!(c.cache_evidence.iter().any(|e| {
            e.predecessors.iter().any(|q| {
                q.request == middle.id
                    && !q.cohort_known
                    && q.prefix_evidence == PrefixEvidence::Measured
            })
        }));
        middle.parts[0].kind = PartKind::Compaction;
        assert_eq!(run(&first, &middle, &after).base.recommended, Some(M5));
        // Message cohorts in the same conversation cannot renew another agent's cache.
        for r in [&mut first, &mut middle, &mut after] {
            r.parts[0].kind = PartKind::Message;
        }
        middle.agent = Agent::Subagent;
        assert_eq!(run(&first, &middle, &after).base.recommended, Some(H1));
        middle.agent = Agent::Unknown;
        assert_eq!(run(&first, &middle, &after).base.recommended, None);
    }

    #[test]
    fn unresolved_part_attribution_stays_unpriced_in_each_bucket() {
        let mut request = make_request();
        request.parts[0].kind = PartKind::Unknown;
        let report = report_at(&data(vec![request], vec![]), None, NOW);
        assert_eq!(ttls(&report).len(), 2);
        for c in ttls(&report) {
            assert_eq!(total(&c.comparison_cost.five_minutes), None);
            assert!(
                c.comparison_cost
                    .five_minutes
                    .unknown
                    .iter()
                    .map(Unknown::reason)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .contains("bucket is not established")
            );
        }
        assert_eq!(total(&report.historical[0].cost), None);
        assert!(
            report.historical[0]
                .cost
                .unknown
                .iter()
                .map(Unknown::reason)
                .collect::<Vec<_>>()
                .join(" ")
                .contains("iteration semantics")
        );
    }

    #[test]
    fn estimated_prefix_provenance_stays_explicit_when_its_cohort_is_incomplete() {
        let Bracket {
            mut first,
            mut attempt,
            mut after,
        } = bracketed_attempt();
        first.parts[0].speed = None;
        after.parts[0].speed = None;
        retime(&mut attempt, 60 * MIN);
        retime(&mut after, 65 * MIN);
        let s = data(vec![first, attempt.clone(), after], vec![]);
        let c = check(&s, Some(64 * MIN), NOW);
        assert_eq!(c.usage_estimates[0].evidence, EstimateEvidence::Estimated);
        assert!(c.cache_evidence.iter().any(|e| {
            e.predecessors.iter().any(|q| {
                q.request == attempt.id
                    && q.state == KnownState::Unknown
                    && q.prefix_evidence == PrefixEvidence::Estimated
                    && !q.cohort_known
                    && q.reason.contains("estimated")
            })
        }));
    }

    #[test]
    fn borrowed_ttl_splits_never_establish_observed_warmth() {
        for ttl in Ttl::ALL {
            let mut results = vec![];
            for split in [true, false] {
                let Bracket {
                    mut first,
                    mut attempt,
                    mut after,
                } = bracketed_attempt();
                for r in [&mut first, &mut after] {
                    r.parts[0].usage = claude_usage(u(1000, 100_000, ttl));
                    if !split {
                        r.parts[0].usage.write5m = None;
                        r.parts[0].usage.write1h = None;
                    }
                }
                retime(&mut attempt, 30 * MIN);
                retime(&mut after, 31 * MIN);
                let c = check(&data(vec![first, attempt, after], vec![]), None, 32 * MIN);
                assert_eq!(c.usage_estimates[0].evidence, EstimateEvidence::Estimated);
                assert_eq!(c.base.recommended, Some(H1));
                results.push(c.comparison_cost);
            }
            assert_eq!(results[0], results[1], "{ttl:?}");
        }
    }

    #[test]
    fn unknown_subagent_kinds_cannot_affect_the_main_bucket() {
        let first = with(at("main-first", 0), u(50_000, 0, M5));
        let after = with(at("main-after", 20 * MIN), u(1000, 50_000, M5));
        let mut child = at("child", 60_000);
        child.agent = Agent::Subagent;
        child.parts[0].kind = PartKind::Unknown;
        child.parts[0].usage = claude_usage(u(20_000, 0, M5));
        let baseline = check(&data(vec![first.clone(), after.clone()], vec![]), None, NOW);
        let report = report_at(&data(vec![first, child, after], vec![]), None, NOW);
        let main = bucket_check(&report, Bucket::Main);
        assert_eq!(main.base.requests, 2);
        assert_eq!(main.comparison_cost, baseline.comparison_cost);
        assert_eq!(main.base.recommended, Some(M5));
        let sub = bucket_check(&report, Bucket::Subagent);
        assert_eq!(sub.base.recommended, None);
    }

    // Explicit reader windows, compared against the same history scanned whole.

    fn common(kind: &str, minute: i64) -> Value {
        json!({
            "version": "2.1.314",
            "entrypoint": "sdk-ts",
            "sessionId": "synthetic",
            "querySource": "sdk",
            "type": kind,
            "timestamp": iso(minute * MIN),
        })
    }

    fn assistant(minute: i64, id: &str, read: i64, write: i64) -> Value {
        let mut record = common("assistant", minute);
        record["message"] = json!({
            "id": id,
            "content": [{"type": "text", "text": "SYNTHETIC_PRIVATE_WINDOW"}],
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": 0,
                "output_tokens": 10,
                "cache_read_input_tokens": read,
                "cache_creation_input_tokens": write,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": write},
                "service_tier": "standard",
                "speed": "standard",
                "inference_geo": "global",
            },
        });
        record
    }

    fn api_attempt(minute: i64) -> Value {
        let mut record = common("api-request", minute);
        record["id"] = json!("attempt");
        record["params"] = json!({"model": "claude-opus-5-5"});
        record
    }

    fn compact_boundary(minute: i64, uuid: &str, metadata: Value) -> Value {
        let mut record = common("system", minute);
        record["subtype"] = json!("compact_boundary");
        record["uuid"] = json!(uuid);
        record["compactMetadata"] = metadata;
        record
    }

    fn profile_with(records: &[Value]) -> Workspace {
        let w = Workspace::new();
        std::fs::write(w.claude.join("settings.json"), r#"{"promptCacheTtl":"5m"}"#).unwrap();
        std::fs::write(w.claude.join("projects/project/main.jsonl"), jsonl(records)).unwrap();
        w
    }

    #[test]
    fn explicit_windows_keep_pre_window_cache_evidence_without_billing_it() {
        for mode in ["known", "unsupported", "estimated"] {
            let last = if mode == "estimated" {
                assistant(20, "last", 0, 100_000)
            } else {
                assistant(20, "last", 100_000, 2000)
            };
            let mut records = vec![assistant(0, "first", 0, 100_000)];
            if mode != "known" {
                records.push(api_attempt(if mode == "estimated" { 10 } else { 17 }));
            }
            records.push(last);
            let w = profile_with(&records);
            let since = 18 * MIN;
            let full = check(&scan(&options(&w, None)).unwrap(), Some(since), 21 * MIN);
            let mut selected = scan(&options(&w, Some(since))).unwrap();
            selected.defaults = true;
            let report = report_at(&selected, Some(since), 21 * MIN);
            let c = ttls(&report)[0];
            assert_eq!(c.comparison_cost, full.comparison_cost, "{mode}");
            assert_eq!(c.cache_evidence, full.cache_evidence, "{mode}");
            assert_eq!(c.usage_estimates, full.usage_estimates, "{mode}");
            assert_eq!(selected.requests.len(), 1);
            assert_eq!(selected.coverage.requests, 1);
            assert_eq!(selected.since, Some(since));
            let inherited = check(&selected, None, 21 * MIN);
            assert_eq!(inherited.comparison_cost, c.comparison_cost);
            assert_eq!(inherited.base.since, Some(since));
            let error = analyze(AnalyzeOptions {
                scan: selected.clone(),
                catalog: &prices(),
                since: Some(since - 1),
                now: NOW,
                max_cost_per_use_usd: 1.0,
                reading: None,
            })
            .unwrap_err();
            assert!(
                error
                    .message
                    .contains("predates the scanned billing window")
            );
            let context = if mode == "known" { 1 } else { 2 };
            assert_eq!(selected.cache_context.requests.len(), context);
            assert_eq!(report.historical[0].requests, 1);
            assert_eq!(c.base.requests, 1);
            match mode {
                "known" => assert_eq!(c.base.recommended, Some(H1)),
                "unsupported" => {
                    assert_eq!(c.base.recommended, None);
                    assert_eq!(c.usage_estimates[0].evidence, EstimateEvidence::Unknown);
                }
                _ => {
                    assert_eq!(c.usage_estimates[0].evidence, EstimateEvidence::Estimated);
                    assert!(c.sensitivity.unlinked.is_some());
                }
            }
        }
    }

    #[test]
    fn pre_window_boundaries_reset_context_while_invalid_usage_stays_unknown() {
        for with_boundary in [false, true] {
            let mut invalid = assistant(0, "invalid", 0, 100_000);
            invalid["message"] = json!({
                "id": "invalid",
                "model": "claude-opus-5-5",
                "usage": {"input_tokens": "invalid synthetic counter"},
            });
            let mut records = vec![invalid];
            if with_boundary {
                let metadata = json!({"preTokens": "unselected invalid proxy"});
                records.push(compact_boundary(18, "boundary", metadata));
            }
            records.push(assistant(20, "last", 100_000, 2000));
            let w = profile_with(&records);
            let selected = scan(&options(&w, Some(19 * MIN))).unwrap();
            let context = &selected.cache_context;
            assert_eq!(context.requests[0].evidence, RequestEvidence::Unknown);
            assert_eq!(context.requests[0].parts[0].usage.read, None);
            assert_eq!(context.boundaries.len(), usize::from(with_boundary));
            assert!(context.boundaries.iter().all(|b| b.pre_tokens.is_none()));
            assert_eq!(selected.events.len(), 0);
            let c = check(&selected, Some(19 * MIN), 21 * MIN);
            assert_eq!(
                total(&c.comparison_cost.five_minutes).is_none(),
                !with_boundary
            );
            if with_boundary {
                assert_eq!(c.usage_estimates.len(), 0);
            } else {
                assert!(
                    c.base
                        .uncertainty
                        .join(" ")
                        .contains("pre-window usage is invalid")
                );
                assert!(c.cache_evidence.iter().any(|e| {
                    e.predecessors
                        .iter()
                        .any(|q| q.prefix_evidence == PrefixEvidence::Unknown)
                }));
            }
        }
    }

    #[test]
    fn a_pre_window_automatic_compaction_still_sets_an_unset_window() {
        let records = [
            assistant(1, "first", 100_000, 2000),
            compact_boundary(
                18,
                "boundary",
                json!({"trigger": "auto", "preTokens": 300_000}),
            ),
            assistant(20, "last", 100_000, 2000),
        ];
        let w = profile_with(&records);
        std::fs::File::options()
            .write(true)
            .open(w.claude.join("settings.json"))
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
            .unwrap();
        let mut selected = scan(&options(&w, Some(19 * MIN))).unwrap();
        assert_eq!(
            selected.cache_context.boundaries[0].pre_tokens,
            Some(300_000)
        );
        crate::controls::tune_windows(&mut selected);
        let control = crate::controls::window_control(
            &selected.profiles[0].compaction,
            Some("claude-opus-5-5"),
        );
        assert_eq!(control.value, Some(300_000));
    }

    #[test]
    fn a_request_linked_across_the_window_belongs_only_to_cache_context() {
        let mut last = assistant(20, "last", 100_000, 2000);
        last["requestRef"] = json!("attempt");
        let w = profile_with(&[api_attempt(17), last]);
        let selected = scan(&options(&w, Some(18 * MIN))).unwrap();
        assert_eq!(selected.requests.len(), 0);
        assert_eq!(selected.coverage.requests, 0);
        let context = &selected.cache_context.requests;
        assert_eq!(context.len(), 1);
        assert_eq!(context[0].time, 17 * MIN);
        assert_eq!(context[0].evidence, RequestEvidence::Measured);
        let report = report_at(&selected, Some(18 * MIN), NOW);
        assert_eq!(ttls(&report).len(), 0);
        assert_eq!(report.historical.len(), 0);
    }

    #[test]
    fn pre_window_boundaries_keep_summary_claims_and_explicit_links() {
        for explicit in [false, true] {
            let mut summary = assistant(0, "old-summary", 0, 0);
            summary["querySource"] = json!(if explicit { "sdk" } else { "compact" });
            let mut iteration = summary["message"]["usage"].clone();
            iteration["type"] = json!(if explicit { "message" } else { "compaction" });
            summary["message"]["usage"]["iterations"] = json!([iteration]);
            let boundary = |minute: i64| {
                let mut metadata = json!({"preTokens": 1000, "postTokens": 100});
                if explicit && minute == 1 {
                    metadata["requestId"] = json!("old-summary");
                }
                compact_boundary(minute, &format!("boundary-{minute}"), metadata)
            };
            let w = profile_with(&[
                summary,
                boundary(1),
                assistant(2, "middle", 0, 1000),
                boundary(15),
                assistant(20, "last", 0, 1000),
            ]);
            let since = 10 * MIN;
            let complete = report_at(&scan(&options(&w, None)).unwrap(), Some(since), NOW);
            let selected = scan(&options(&w, Some(since))).unwrap();
            let report = report_at(&selected, Some(since), NOW);
            let ids: HashSet<&Id> = selected.events.iter().map(|e| &e.id).collect();
            let expected: Vec<CompactionCharge> = complete
                .compactions
                .iter()
                .filter(|c| ids.contains(&c.event))
                .cloned()
                .collect();
            assert_eq!(report.compactions, expected);
            assert_eq!(report.compactions[0].evidence, Evidence::Estimated);
            assert_eq!(report.compactions[0].request, None);
            let full_sub = bucket_check(&complete, Bucket::Subagent);
            let sub = bucket_check(&report, Bucket::Subagent);
            assert_eq!(total(&sub.summary_cost.five_minutes), Some(0.006));
            assert_eq!(sub.summary_cost, full_sub.summary_cost);
            assert_eq!(sub.fixed_cost, full_sub.fixed_cost);
            assert_eq!(sub.cost, full_sub.cost);
            if explicit {
                let linked = &report.scan.cache_context.requests[0];
                assert_eq!(linked.parts[0].kind, PartKind::Compaction);
            }
        }
    }

    #[test]
    fn fixed_decimals_follow_javascript() {
        assert_eq!(to_fixed1(0.25), "0.3");
        assert_eq!(to_fixed1(-0.25), "-0.3");
        assert_eq!(to_fixed1(0.35), "0.3");
        assert_eq!(to_fixed1(12.04), "12.0");
        assert_eq!(to_fixed1(99.95), "100.0");
    }
}
