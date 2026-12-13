//! Background generation: Claude prompt suggestions, session recaps and goal check-ins, and
//! Codex automatic recaps.
//!
//! Claude Code 2.1.319 sends suggestions and recaps as forks of the main conversation with
//! `skipTranscript` and `skipCacheWrite`, so transcripts never record them. Their cost is
//! estimated at each recorded turn where Claude Code would have sent one: the conversation
//! prefix at its cache-read or expired-input rate, the last response and instruction as new
//! input, and a short reply.
//!
//! Subagent progress summaries are forks with `skipTranscript` too, written from short notes
//! since 2.1.327, so their cost is known only when no subagent ran.

use crate::collections::IndexSet;

use crate::cache::{observed_ttl, ttl_milliseconds};
use crate::model::{
    Action, BackgroundCheck, BackgroundControl, BackgroundFeature, BillingPart, CheckBase, Cost,
    Coverage, Estimate, EventKind, Evidence, Harness, Millis, PartKind, Profile, Request,
    RequestEvidence, Scan, Text, Ttl, Unknown, Usage, Usd,
};
use crate::prices::{
    Catalog, Pairs, Sum, add_costs, known_cost, price_components, unit_rates, unknown_cost,
    zero_cost,
};
use crate::rows::Group;
use crate::version::Needs;

const SOURCES: [&str; 9] = [
    "https://code.claude.com/docs/en/costs#background-token-usage (2026-11-08)",
    "https://code.claude.com/docs/en/interactive-mode#prompt-suggestions (2026-11-08)",
    "https://code.claude.com/docs/en/interactive-mode#session-recap (2026-11-08)",
    "https://code.claude.com/docs/en/env-vars (2026-11-08)",
    "https://learn.chatgpt.com/docs/config-file/config-reference (2026-11-08)",
    "https://code.claude.com/docs/en/settings (2026-11-08)",
    "https://code.claude.com/docs/en/settings-reference#env (2026-11-08)",
    "https://learn.chatgpt.com/docs/config-file/config-advanced (2026-11-08)",
    "https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21323 (2026-12-08)",
];

/// The first Claude Code that honors `CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES`.
const PROGRESS_SUMMARIES_OFF: Needs = Needs::claude(1, 318);

const MINUTE: Millis = 60_000;
/// A recap starts once the terminal has been unfocused this long after a completed turn.
const RECAP_DELAY: Millis = 3 * MINUTE;
/// Claude Code skips a suggestion when the last response wrote or sent more uncached tokens than this.
const COLD: i64 = 10_000;
/// The suggestion instruction is about 1,400 characters in Claude Code 2.1.319.
const SUGGESTION_PROMPT: i64 = 350;
/// A suggestion is a few words; thinking, if the fork inherits it, is not recorded.
const SUGGESTION_OUTPUT: i64 = 50;
/// The recap instruction is about 330 characters.
const RECAP_PROMPT: i64 = 100;
/// Recaps are capped at 400 characters.
const RECAP_OUTPUT: i64 = 100;

/// Inputs for the background generation checks.
pub struct BackgroundInput<'a> {
    pub scan: &'a Scan,
    pub catalog: &'a Catalog,
    /// The explicit window start; None uses each profile's first request.
    pub since: Option<Millis>,
    /// The window end, which monthly values scale to.
    pub now: Millis,
    /// Suggest turning a feature off when its whole cost exceeds this, since uses are not recorded.
    pub max_cost_per_use_usd: f64,
}

/// One check per distinct owning control, charging only its applicable requests.
pub fn background_checks(input: &BackgroundInput<'_>) -> Vec<BackgroundCheck> {
    let mut result = vec![];
    // These features run only in the native terminal clients, so T3's profiles have none.
    let native = input.scan.profiles.iter().filter(|p| p.t3.is_none());
    for line in crate::rows::groups(native, |p| format!("{}:background", p.settings_file)) {
        let profile = line.lead;
        let requests: Vec<&Request> = input
            .scan
            .requests
            .iter()
            .filter(|r| {
                r.agent == crate::model::Agent::Main
                    && line.covers(&r.profiles)
                    && input.since.is_none_or(|s| r.time >= s)
            })
            .collect();
        let mut ends = turn_ends(input.scan, &line);
        // Earlier history only establishes eligibility; charge turns inside the window.
        let selected: IndexSet<&str> = requests.iter().map(|r| &*r.id).collect();
        ends.retain(|e| selected.contains(&*e.request.id));
        let mut groups: crate::collections::IndexMap<
            &BackgroundControl,
            (Vec<&Request>, Vec<&TurnEnd<'_>>),
        > = crate::collections::IndexMap::default();
        // Each member holds only its own requests' directories and launch overrides.
        for &request in &requests {
            for control in controls(line.recorder(&request.profiles), request) {
                groups.entry(control).or_default().0.push(request);
            }
        }
        for end in &ends {
            for control in controls(line.recorder(&end.request.profiles), end.request) {
                groups.entry(control).or_default().1.push(end);
            }
        }
        if requests.is_empty() {
            // Earlier requests still identify current project owners, without billing them.
            for r in input
                .scan
                .cache_context
                .requests
                .iter()
                .chain(&input.scan.requests)
                .filter(|r| r.agent == crate::model::Agent::Main && line.covers(&r.profiles))
            {
                for control in controls(line.recorder(&r.profiles), r) {
                    groups.entry(control).or_default();
                }
            }
            if groups.is_empty() {
                // No recorded requests means profile defaults, not a recorded missing cwd.
                groups.extend(profile.background.iter().map(|c| (c, (vec![], vec![]))));
            }
        }
        let split = crate::t3::Split::new(
            &input.scan.profiles,
            &input.scan.requests,
            &line.ids,
            input.since,
        );
        for (control, (requests, ends)) in groups {
            result.push(check(input, &line, control, &requests, &ends, &split));
        }
    }
    result
}

/// Discovery keeps absent working directories separate from the profile defaults.
fn controls<'a>(profile: &'a Profile, request: &Request) -> &'a [BackgroundControl] {
    profile
        .background_requests
        .get(&*request.id)
        .map(|controls| &controls[..])
        .or_else(|| {
            profile
                .background_directories
                .get(request.cwd.as_deref().unwrap_or_default())
                .map(Vec::as_slice)
        })
        .unwrap_or(&profile.background)
}

/// A main-conversation response that finished a turn.
struct TurnEnd<'a> {
    request: &'a Request,
    /// Whether it came from the interactive terminal, where suggestions and recaps run.
    interactive: bool,
    /// Whether the enabled suggestion feature can run after this turn.
    suggestion: bool,
    /// Whether a recap can run after this turn, including its spacing from earlier recaps.
    recap: bool,
    /// The cache lifetime the last response wrote, else the current profile's lifetime.
    ttl: Ttl,
    /// The next main-conversation request, which a cache refresh could have kept warm.
    next: Option<&'a Request>,
}

impl TurnEnd<'_> {
    /// The latest live-prefix read when the selected background features run.
    fn cache_touch(&self, suggestions: bool, recaps: bool) -> Millis {
        let mut touch = self.request.time;
        let lifetime = ttl_milliseconds(self.ttl);
        if suggestions && self.suggestion && self.request.end_time - touch < lifetime {
            touch = self.request.end_time;
        }
        let recap_time = self.request.end_time + RECAP_DELAY;
        if recaps && self.recap && recap_time - touch < lifetime {
            touch = recap_time;
        }
        touch
    }
}

/// Every turn-ending main-conversation response of a Claude profile, in session order,
/// counting responses and prompts from before the scanned window too.
fn turn_ends<'a>(scan: &'a Scan, line: &Group<'_>) -> Vec<TurnEnd<'a>> {
    let profile = line.lead;
    if profile.harness != Harness::Claude {
        return vec![];
    }
    let mut sessions: crate::collections::IndexMap<&str, Vec<&'a Request>> =
        crate::collections::IndexMap::default();
    for r in scan.cache_context.requests.iter().chain(&scan.requests) {
        if r.harness == Harness::Claude
            && r.agent == crate::model::Agent::Main
            && line.covers(&r.profiles)
        {
            sessions.entry(&r.session).or_default().push(r);
        }
    }
    let mut starts: crate::collections::IndexMap<&str, Vec<Millis>> =
        crate::collections::IndexMap::default();
    for e in scan.cache_context.prompts.iter().chain(&scan.events) {
        if e.kind == EventKind::TurnStart && line.covers(&e.profiles) {
            starts.entry(&e.session).or_default().push(e.time);
        }
    }
    let mut result = vec![];
    for (session, mut main) in sessions {
        main.sort_by_key(|r| r.time);
        let mut prompts = starts.get(session).cloned().unwrap_or_default();
        prompts.sort_unstable();
        let mut recap_turn = 0;
        for (i, &r) in main.iter().enumerate() {
            // Each member holds only its own requests' directories and launch overrides.
            let recorder = line.recorder(&r.profiles);
            let enabled = |feature| {
                controls(recorder, r)
                    .iter()
                    .any(|c| c.feature == feature && c.value == Some(true))
            };
            let suggestions = enabled(BackgroundFeature::PromptSuggestions);
            let recaps = enabled(BackgroundFeature::SessionRecaps);
            let next = main.get(i + 1).copied();
            let prompt = prompts.iter().copied().find(|&t| t > r.time);
            // A later request before the next prompt continues the same turn.
            let ends = match (next, prompt) {
                (None, _) => true,
                (Some(next), Some(prompt)) => next.time >= prompt,
                (Some(_), None) => false,
            };
            if !ends {
                continue;
            }
            let interactive = r.client.as_deref() == Some("cli")
                && r.source
                    .as_deref()
                    .is_none_or(|s| s.starts_with("repl_main_thread"));
            let turns = prompts.iter().filter(|&&t| t <= r.time).count();
            let cold = last_message(r)
                .and_then(uncached)
                .is_some_and(|(ordinary, _, write, output)| ordinary + output + write > COLD);
            let suggestion = suggestions && interactive && i >= 1 && !cold;
            let recap = recaps
                && interactive
                && turns >= 3
                && turns >= recap_turn + 2
                && prompt.is_some_and(|p| p - r.end_time >= RECAP_DELAY);
            if recap {
                recap_turn = turns;
            }
            result.push(TurnEnd {
                request: r,
                interactive,
                suggestion,
                recap,
                ttl: last_message(r)
                    .and_then(observed_ttl)
                    .or_else(|| {
                        r.cwd.as_ref().and_then(|cwd| {
                            recorder
                                .idle_directories
                                .as_ref()?
                                .get(&**cwd)?
                                .ttl
                                .as_ref()?
                                .main
                                .value
                        })
                    })
                    .or(recorder.ttl.main.value)
                    .unwrap_or(Ttl::FiveMinutes),
                next,
            });
        }
    }
    result
}

/// The last sampled message of a request, whose context a fork reuses.
fn last_message(r: &Request) -> Option<&BillingPart> {
    if r.evidence == RequestEvidence::Unknown {
        return None;
    }
    r.parts.iter().rev().find(|p| p.kind == PartKind::Message)
}

/// Uncached input, cache writes and output of a recorded part, when all are known.
fn uncached(p: &BillingPart) -> Option<(i64, i64, i64, i64)> {
    let u = &p.usage;
    let (input, read, write, output) = (u.input?, u.read?, u.write?, u.output?);
    Some((input - read - write, read, write, output))
}

/// A fork reads the prefix while it is warm, else sends it as ordinary input without writing cache.
fn fork_cost(catalog: &Catalog, end: &TurnEnd<'_>, feature: BackgroundFeature) -> Cost {
    let r = end.request;
    let (prompt, output, delay) = match feature {
        BackgroundFeature::PromptSuggestions => (SUGGESTION_PROMPT, SUGGESTION_OUTPUT, 0),
        BackgroundFeature::SessionRecaps => (RECAP_PROMPT, RECAP_OUTPUT, RECAP_DELAY),
        _ => unreachable!("only suggestions and recaps have estimable requests"),
    };
    let Some((part, (ordinary, read, write, last))) =
        last_message(r).and_then(|p| Some((p, uncached(p)?)))
    else {
        return unknown_cost("the turn's last response has no recorded usage");
    };
    let fresh = ordinary + last + prompt;
    let touch = if feature == BackgroundFeature::SessionRecaps {
        end.cache_touch(true, false)
    } else {
        r.time
    };
    let cached = r.end_time + delay - touch < ttl_milliseconds(end.ttl);
    let usage = Usage {
        input: Some(read + write + fresh),
        output: Some(output),
        read: Some(if cached { read + write } else { 0 }),
        write: Some(0),
        write5m: Some(0),
        write1h: Some(0),
        ..Usage::default()
    };
    price_components(
        catalog,
        r,
        &BillingPart {
            usage,
            ..part.clone()
        },
    )
    .total()
}

/// The rewrite the next request would pay without this feature's cache refreshes.
fn request_warming(catalog: &Catalog, end: &TurnEnd<'_>, feature: BackgroundFeature) -> Cost {
    let Some(next) = end.next else {
        return zero_cost();
    };
    if next.cwd != end.request.cwd {
        return zero_cost();
    }
    let lifetime = ttl_milliseconds(end.ttl);
    let on = end.cache_touch(true, true);
    let off = end.cache_touch(
        feature != BackgroundFeature::PromptSuggestions,
        feature != BackgroundFeature::SessionRecaps,
    );
    if next.time - on >= lifetime || next.time - off < lifetime {
        return zero_cost();
    }
    let Some(part) = next
        .parts
        .iter()
        .find(|p| p.kind == PartKind::Message)
        .filter(|_| next.evidence != RequestEvidence::Unknown)
    else {
        return unknown_cost("the request after the recap has no recorded usage");
    };
    // Only reads of this turn's prefix in the same model, speed and provider cohort.
    let Some(source) = last_message(end.request) else {
        return unknown_cost("the turn's last response has no recorded usage");
    };
    if (&part.model, &part.speed, &next.provider)
        != (&source.model, &source.speed, &end.request.provider)
    {
        return zero_cost();
    }
    let Some(prefix) = source.usage.cached_prefix() else {
        return unknown_cost("the turn's last response has no recorded cache usage");
    };
    let read = part.usage.read.map(|read| read.min(prefix));
    let (Some(read), Some(rates)) = (read, unit_rates(catalog, next, part)) else {
        return unknown_cost("the request after the recap has no priced cache reads");
    };
    let write = match end.ttl {
        Ttl::FiveMinutes => rates.write5m,
        Ttl::OneHour => rates.write1h,
    };
    let usd = Usd::from_f64(read as f64 * (write - rates.read));
    known_cost(usd)
}

/// The extra ordinary input a recap would pay without a suggestion refreshing its prefix.
fn recap_warming(catalog: &Catalog, end: &TurnEnd<'_>) -> Cost {
    let time = end.request.end_time + RECAP_DELAY;
    let lifetime = ttl_milliseconds(end.ttl);
    if !end.recap
        || time - end.cache_touch(true, false) >= lifetime
        || time - end.request.time < lifetime
    {
        return zero_cost();
    }
    let Some(part) = last_message(end.request) else {
        return unknown_cost("the turn's last response has no recorded usage");
    };
    let (Some(read), Some(write), Some(rates)) = (
        part.usage.read,
        part.usage.write,
        unit_rates(catalog, end.request, part),
    ) else {
        return unknown_cost("the recap's cached prefix has no priced usage");
    };
    let usd = Usd::from_f64((read + write) as f64 * (rates.ordinary - rates.read));
    known_cost(usd)
}

/// Later input costs avoided by this feature's cache reads, with other features held constant.
fn lost_warming(catalog: &Catalog, end: &TurnEnd<'_>, feature: BackgroundFeature) -> Cost {
    let recap = if feature == BackgroundFeature::PromptSuggestions {
        recap_warming(catalog, end)
    } else {
        zero_cost()
    };
    add_costs(&[request_warming(catalog, end, feature), recap])
}

/// The estimated on and off costs of the turns where a feature would have run, totaled as
/// each turn is priced.
#[derive(Default)]
struct Generations {
    pairs: Pairs,
    on: Sum,
    off: Sum,
    /// The shares of the turns where it would have run that T3 could not settle to the
    /// line, which are left out.
    left_out: Vec<Option<f64>>,
}

/// Total the estimated (on, off) cost of each turn where the feature would have run.
fn generations(
    catalog: &Catalog,
    feature: BackgroundFeature,
    ends: &[&TurnEnd<'_>],
    split: &crate::t3::Split<'_>,
) -> Generations {
    let mut result = Generations::default();
    for end in ends.iter().filter(|e| e.interactive) {
        let runs = match feature {
            BackgroundFeature::PromptSuggestions => end.suggestion,
            BackgroundFeature::SessionRecaps => end.recap,
            BackgroundFeature::GoalCheckIns
            | BackgroundFeature::AgentProgressSummaries
            | BackgroundFeature::AutoRecaps => false,
        };
        if !runs {
            continue;
        }
        if let Some(share) = split.left_out(&end.request.session) {
            result.left_out.push(share);
            continue;
        }
        let on = fork_cost(catalog, end, feature);
        let off = lost_warming(catalog, end, feature);
        result.pairs.add(&on, &off);
        result.on.add(&on);
        result.off.add(&off);
    }
    result
}

fn check(
    input: &BackgroundInput<'_>,
    line: &Group<'_>,
    control: &BackgroundControl,
    requests: &[&Request],
    ends: &[&TurnEnd<'_>],
    split: &crate::t3::Split<'_>,
) -> BackgroundCheck {
    let profile = line.lead;
    let feature = control.feature;
    let measurable = matches!(
        feature,
        BackgroundFeature::PromptSuggestions | BackgroundFeature::SessionRecaps
    );
    let summaries = feature == BackgroundFeature::AgentProgressSummaries;
    // An install older than the switch writes summaries whatever it says; a profile that
    // ran none has no install to hold it back, and one left on needs no upgrade.
    let installs = if summaries && control.value == Some(false) {
        crate::version::installs(
            &line.members,
            crate::version::history(input.scan),
            &input.scan.sessions,
        )
    } else {
        vec![]
    };
    let gate = if installs.is_empty() {
        crate::version::Gate::default()
    } else {
        PROGRESS_SUMMARIES_OFF.gate(&installs)
    };
    let held = gate.held;
    let value = match (control.value, &held) {
        (Some(false), Some(_)) => Some(true),
        (value, _) => value,
    };
    let enabled = value == Some(true);
    let resolved = value.is_some();
    // Summaries follow running subagents, so a window without any wrote none. A subagent
    // belongs to the session that launched it, whose directory may differ from its own,
    // such as an isolated worktree, and which may have made its last request before the
    // window.
    let idle = summaries && enabled && {
        let sessions: IndexSet<&str> = input
            .scan
            .cache_context
            .requests
            .iter()
            .chain(&input.scan.requests)
            .filter(|r| {
                r.agent == crate::model::Agent::Main
                    && line.covers(&r.profiles)
                    && controls(line.recorder(&r.profiles), r).contains(control)
            })
            .map(|r| &*r.session)
            .collect();
        let parents: crate::collections::IndexMap<&str, &str> = input
            .scan
            .subagents
            .iter()
            .filter_map(|s| Some((&*s.session, &**s.parent.as_ref()?)))
            .collect();
        !input.scan.requests.iter().any(|r| {
            r.agent != crate::model::Agent::Main
                && line.covers(&r.profiles)
                && input.since.is_none_or(|s| r.time >= s)
                && (parents
                    .get(&*r.session)
                    .is_some_and(|p| sessions.contains(p))
                    || controls(line.recorder(&r.profiles), r).contains(control))
        })
    };
    let Generations {
        pairs,
        on,
        off,
        left_out,
    } = if measurable && enabled {
        generations(input.catalog, feature, ends, split)
    } else {
        Generations::default()
    };
    // Turns T3 could not settle to this line stand in at its share of those it did.
    let (left_out, stand_ins) = (
        left_out.len() as u64,
        crate::t3::stand_ins(left_out, pairs.count()),
    );
    let paired = pairs.savings(stand_ins.unwrap_or(0));
    // Extrapolate the measured net cost to every turn where it ran, as context costs do.
    let estimate = paired.usd().filter(|_| stand_ins.is_some());
    let margin = paired.savings.and_then(|s| s.margin);
    let start = input.since.or(requests.iter().map(|r| r.time).min());
    let month = |v: Option<f64>| v.map(|v| crate::report::monthly(v, start, Some(input.now)));
    // A suggestion or recap use is not recorded, so nonuse is never proven: a whole
    // cost above the per-use limit may still be under it per use, and stays advisory.
    let action = match (value, measurable, estimate) {
        (None, _, _) => Action::Advisory,
        (Some(true), false, _) if idle => Action::Keep,
        (Some(false), _, _) => Action::Keep,
        (Some(true), false, _) | (Some(true), true, None) => Action::Advisory,
        (Some(true), true, Some(usd)) if usd > input.max_cost_per_use_usd => Action::Advisory,
        (Some(true), true, Some(_)) => Action::Keep,
    };
    let other = ends.iter().filter(|e| !e.interactive).count();
    let mut uncertainty = vec![control.reason.clone()];
    match feature {
        BackgroundFeature::PromptSuggestions => {
            uncertainty.push("assumes the terminal was focused after every eligible turn and suggestions were not throttled after many went unused".to_string());
            if other > 0 {
                uncertainty.push(format!("{other} turns from SDK or desktop clients are excluded; suggestions run there only when the client asks for them"));
            }
        }
        BackgroundFeature::SessionRecaps => uncertainty.push(
            "assumes the terminal was unfocused during every gap of three minutes or more; a final turn with no later prompt is not counted".into(),
        ),
        BackgroundFeature::GoalCheckIns => uncertainty.push(
            "check-in turns are recorded as ordinary task notifications and cannot be told apart".into(),
        ),
        BackgroundFeature::AgentProgressSummaries => uncertainty.push(
            "Claude Code does not record progress summary requests in transcripts".into(),
        ),
        BackgroundFeature::AutoRecaps => uncertainty.push(
            "Codex does not record automatic recap requests in its session files".into(),
        ),
    }
    if let Some(upgrade) = &held {
        uncertainty.push(upgrade.why("turning summaries off"));
    }
    let (cost, lost) = if !resolved || (enabled && !measurable && !idle) {
        let unknown = unknown_cost(if resolved {
            "these requests are not recorded"
        } else {
            &control.reason
        });
        (unknown.clone(), unknown)
    } else {
        let mut costs = (on.cost(), off.cost());
        // The settled turns' subtotals are not the line's whole cost.
        if left_out > 0 {
            let reason = match left_out {
                1 => "1 turn T3 could not settle to this line is left out".to_string(),
                n => format!("{n} turns T3 could not settle to this line are left out"),
            };
            for cost in [&mut costs.0, &mut costs.1] {
                cost.total_usd = None;
                cost.unknown.push(Unknown::Replay(reason.clone()));
            }
        }
        costs
    };
    // Each extrapolated over the same turns as the estimated requests.
    let whole = |e: Option<Estimate>| e.filter(|_| stand_ins.is_some() && measurable && enabled);
    uncertainty.extend(cost.unknown.iter().map(Unknown::to_string));
    uncertainty.extend(lost.unknown.iter().map(Unknown::to_string));
    let uncertainty: IndexSet<String> = uncertainty.into_iter().collect();
    let history_profiles: IndexSet<&String> =
        requests.iter().flat_map(|r| r.profiles.iter()).collect();
    let directories: IndexSet<Option<Text>> = if requests.is_empty() {
        input
            .scan
            .cache_context
            .requests
            .iter()
            .chain(&input.scan.requests)
            .filter(|r| {
                r.agent == crate::model::Agent::Main
                    && line.covers(&r.profiles)
                    && controls(profile, r).contains(control)
            })
            .map(|r| r.cwd.clone())
            .collect()
    } else {
        requests.iter().map(|r| r.cwd.clone()).collect()
    };
    let no_history = directories.is_empty();
    // The set reserved a slot per request, which a list collected from it would keep.
    let mut directories: Vec<Option<Text>> = directories.into_iter().collect();
    directories.shrink_to_fit();
    let mut uncertainty: Vec<String> = uncertainty.into_iter().collect();
    if no_history {
        uncertainty
            .push("no recorded requests; showing profile defaults without a project scope".into());
    }
    BackgroundCheck {
        base: CheckBase {
            profile: profile.id.clone(),
            profiles: line.ids.clone(),
            history_profiles: history_profiles.into_iter().cloned().collect(),
            evidence: if idle {
                Evidence::Measured
            } else if measurable && resolved {
                Evidence::Estimated
            } else {
                Evidence::Guidance
            },
            action,
            current: value,
            recommended: (action == Action::Keep).then_some(value).flatten(),
            owner: control.owner.clone(),
            since: start,
            until: Some(input.now),
            window_basis: if input.since.is_none() {
                "available selected usage; current settings applied to history"
            } else {
                "explicit --since; current settings applied to history"
            }
            .into(),
            baseline: if no_history {
                "current profile defaults; no recorded project or usage to apply them to"
            } else {
                "current owning control applied only to its recorded directories, holding recorded work and all other settings constant; not a measurement of historical enablement"
            }.into(),
            requests: requests.len() as u64,
            coverage: (measurable && enabled).then_some(Coverage {
                priced: paired.priced,
                total: paired.total,
                left_out,
                stand_ins: stand_ins.filter(|_| left_out > 0),
            }),
            savings_usd: if idle {
                Some(0.0)
            } else if measurable && enabled {
                estimate
            } else {
                None
            },
            margin: margin.filter(|_| measurable && enabled),
            monthly_savings_usd: if idle {
                Some(0.0)
            } else if measurable && enabled {
                month(estimate)
            } else {
                None
            },
            break_even: None,
            assumptions: [
                "the client does not log these requests; each is estimated at a recorded turn where it would have run",
                "a fork sends the conversation's prefix as a cache read before expiry or ordinary input after expiry, plus the last response and its instruction as new input, without writing cache",
                "recaps require two new user turns after the previous modeled recap, including recaps before the analysis window",
                "live-prefix reads by enabled suggestions and recaps refresh the cache; turning one feature off keeps the other's modeled requests and refreshes, including any extra recap input or later cache rewrite",
                "uses are not recorded, so a whole cost above --max-cost-per-use is advisory and one below it is kept",
            ]
            .map(String::from)
            .into(),
            uncertainty,
            sources: SOURCES.map(String::from).into(),
            upgrade: gate.advice,
        },
        held,
        feature,
        directories,
        reason: control.reason.clone(),
        scope: control.scope.clone(),
        off: control.off.clone(),
        off_file: control.off_file.clone(),
        generations: (idle || (measurable && resolved)).then_some(paired.total),
        cost,
        cost_estimate: whole(paired.baseline),
        lost_warming: lost,
        lost_estimate: whole(paired.alternative),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::StructuralEvent;
    use crate::owner::SettingOwner;
    use crate::test_support::{
        ClaudeUsage, claude_usage, make_event, make_profile, make_request, prices,
    };

    fn control(feature: BackgroundFeature, value: bool) -> BackgroundControl {
        BackgroundControl {
            feature,
            value: Some(value),
            reason: "synthetic current controls applied to history".into(),
            scope: None,
            owner: SettingOwner::key("/synthetic/.claude/settings.json", "key"),
            off: "\"key\": false".into(),
            off_file: Some("/synthetic/.claude/settings.json".into()),
        }
    }

    fn prompt(time: Millis) -> StructuralEvent {
        make_event(
            &format!("prompt-{time}"),
            "session",
            time,
            EventKind::TurnStart,
        )
    }

    /// An interactive response at `time` minutes with `read` cached tokens.
    fn response(time: Millis, read: i64) -> Request {
        let mut r = make_request();
        r.id = format!("r{time}").into();
        r.time = time * MINUTE;
        r.end_time = r.time + 1000;
        r.client = Some("cli".into());
        r.source = Some("repl_main_thread".into());
        r.parts[0].usage = claude_usage(ClaudeUsage {
            read,
            write: 100,
            input: 10,
            output: 20,
            ..ClaudeUsage::default()
        });
        r
    }

    fn scan(
        features: &[(BackgroundFeature, bool)],
        requests: Vec<Request>,
        prompts: &[Millis],
    ) -> Scan {
        let mut profile = make_profile("profile", "/synthetic/.claude");
        profile.background = features.iter().map(|&(f, v)| control(f, v)).collect();
        Scan {
            profiles: vec![profile],
            requests,
            events: prompts.iter().map(|&t| prompt(t * MINUTE)).collect(),
            ..Default::default()
        }
    }

    fn run(scan: &Scan, max: f64) -> Vec<BackgroundCheck> {
        background_checks(&BackgroundInput {
            scan,
            catalog: &prices(),
            since: scan.since,
            now: 30 * 24 * 60 * MINUTE,
            max_cost_per_use_usd: max,
        })
    }

    /// Four one-response turns: prompts at 0, 1, 2 and 10 minutes.
    fn turns(features: &[(BackgroundFeature, bool)]) -> Scan {
        let requests = [0, 1, 2, 10].map(|t| response(t, 100_000)).into();
        scan(features, requests, &[0, 1, 2, 10])
    }

    #[test]
    fn distinct_project_controls_charge_only_their_requests_and_keep_unknown_scopes_advisory() {
        let mut s = turns(&[(BackgroundFeature::PromptSuggestions, true)]);
        let mut on = control(BackgroundFeature::PromptSuggestions, true);
        on.owner = SettingOwner::key(
            "/synthetic/a/.claude/settings.json",
            "promptSuggestionEnabled",
        );
        on.off_file = Some("/synthetic/a/.claude/settings.json".into());
        let mut off = on.clone();
        off.value = Some(false);
        off.owner = SettingOwner::key(
            "/synthetic/b/.claude/settings.json",
            "promptSuggestionEnabled",
        );
        off.off_file = Some("/synthetic/b/.claude/settings.json".into());
        let mut unknown = on.clone();
        unknown.value = None;
        unknown.reason =
            "recorded working directory is absent; current ownership unresolved".into();
        s.profiles[0].background_directories.extend([
            ("/synthetic/a".into(), vec![on]),
            ("/synthetic/b".into(), vec![off]),
            (String::new(), vec![unknown]),
        ]);
        s.requests[0].cwd = Some("/synthetic/a".into());
        s.requests[1].cwd = Some("/synthetic/a".into());
        s.requests[2].cwd = Some("/synthetic/b".into());
        let checks = run(&s, 0.0);
        assert_eq!(checks.len(), 3);
        assert_eq!(
            (checks[0].base.requests, checks[0].generations),
            (2, Some(1))
        );
        assert_eq!(checks[0].base.action, Action::Advisory);
        assert_eq!(checks[0].directories, [Some("/synthetic/a".into())]);
        assert_eq!(
            (checks[1].base.requests, checks[1].generations),
            (1, Some(0))
        );
        assert_eq!(checks[1].base.action, Action::Keep);
        assert_eq!(checks[2].base.requests, 1);
        assert_eq!(checks[2].base.current, None);
        assert_eq!(checks[2].base.action, Action::Advisory);
        assert_eq!(checks[2].cost.total_usd, None);
        assert_eq!(checks[2].base.savings_usd, None);
        assert_eq!(checks[2].generations, None);
        assert_eq!(checks[2].directories, [None]);
        assert_eq!(
            checks[2]
                .base
                .uncertainty
                .iter()
                .filter(|r| **r == checks[2].reason)
                .count(),
            1
        );
        s.cache_context.requests = std::mem::take(&mut s.requests);
        let empty = run(&s, 0.0);
        assert_eq!(empty.len(), 3);
        assert!(empty.iter().all(|c| c.base.requests == 0));
        assert_eq!(empty[0].base.current, Some(true));
        assert_eq!(empty[0].generations, Some(0));
        assert_eq!(empty[0].directories, [Some("/synthetic/a".into())]);
    }

    #[test]
    fn no_history_keeps_profile_defaults_distinct_from_recorded_missing_directories() {
        let mut s = scan(&[(BackgroundFeature::PromptSuggestions, true)], vec![], &[]);
        let mut unknown = s.profiles[0].background.clone();
        unknown[0].value = None;
        s.profiles[0]
            .background_directories
            .insert(String::new(), unknown);
        let checks = run(&s, 1.0);
        assert_eq!(checks[0].base.current, Some(true));
        assert_eq!(checks[0].base.requests, 0);
        assert_eq!(checks[0].generations, Some(0));
        assert!(checks[0].directories.is_empty());
        assert!(checks[0].base.baseline.contains("no recorded project"));
    }

    #[test]
    fn request_uncertainty_preserves_other_requests_with_the_same_project_owner() {
        let mut s = turns(&[(BackgroundFeature::PromptSuggestions, true)]);
        for r in &mut s.requests {
            r.cwd = Some("/synthetic/a".into());
        }
        let mut unknown = s.profiles[0].background.clone();
        unknown[0].value = None;
        unknown[0].reason = "unrecorded session launch precedence".into();
        s.profiles[0]
            .background_requests
            .insert(s.requests[2].id.clone(), unknown.into());
        let checks = run(&s, 0.0);
        assert_eq!(checks.len(), 2);
        assert_eq!(
            (checks[0].base.current, checks[0].base.requests),
            (Some(true), 3)
        );
        assert_eq!((checks[1].base.current, checks[1].base.requests), (None, 1));
        assert_eq!(checks[1].cost.total_usd, None);
        assert_eq!(checks[0].directories, checks[1].directories);
    }

    #[test]
    fn suggestions_follow_every_warm_interactive_turn_after_the_first() {
        let s = turns(&[(BackgroundFeature::PromptSuggestions, true)]);
        let c = &run(&s, 1.0)[0];
        assert_eq!(c.generations, Some(3));
        let one = fork_cost(
            &prices(),
            &turn_ends(&s, &Group::one(&s.profiles[0]))[0],
            BackgroundFeature::PromptSuggestions,
        );
        let expected = one.total_usd.unwrap().to_f64() * 3.0;
        assert!((c.cost.total_usd.unwrap().to_f64() - expected).abs() < 1e-12);
        assert!((c.base.savings_usd.unwrap() - expected).abs() < 1e-12);
        assert_eq!(c.base.action, Action::Keep);
        // Uses are not recorded, so a cost above the per-use limit is only advisory.
        let c = &run(&s, expected / 2.0)[0];
        assert_eq!(
            (c.base.action, c.base.recommended),
            (Action::Advisory, None)
        );
    }

    #[test]
    fn suggestions_skip_cold_caches_and_non_interactive_clients() {
        let mut s = turns(&[(BackgroundFeature::PromptSuggestions, true)]);
        s.requests[1].parts[0].usage = claude_usage(ClaudeUsage {
            write: 20_000,
            ..ClaudeUsage::default()
        });
        s.requests[2].client = Some("sdk-ts".into());
        let c = &run(&s, 1.0)[0];
        assert_eq!(c.generations, Some(1));
        assert!(
            c.base
                .uncertainty
                .iter()
                .any(|u| u.starts_with("1 turns from SDK"))
        );
    }

    #[test]
    fn a_tool_loop_ends_its_turn_once() {
        // Two requests answer the prompt at 0; suggestions need two responses.
        let s = scan(
            &[(BackgroundFeature::PromptSuggestions, true)],
            vec![response(0, 1000), response(1, 1000)],
            &[0],
        );
        assert_eq!(run(&s, 1.0)[0].generations, Some(1));
    }

    #[test]
    fn recaps_need_three_turns_and_a_three_minute_gap() {
        let s = turns(&[(BackgroundFeature::SessionRecaps, true)]);
        let c = &run(&s, 1.0)[0];
        // Only the gap from 2 to 10 minutes follows a third turn and lasts three minutes.
        assert_eq!(c.generations, Some(1));
        // The recap at 5 minutes kept the 5m cache warm for the prompt at 10.
        let rates = unit_rates(&prices(), &s.requests[3], &s.requests[3].parts[0]).unwrap();
        let lost = 100_000.0 * (rates.write5m - rates.read);
        assert!((c.lost_warming.total_usd.unwrap().to_f64() - lost).abs() < 1e-12);
        let recap = fork_cost(
            &prices(),
            &turn_ends(&s, &Group::one(&s.profiles[0]))[2],
            BackgroundFeature::SessionRecaps,
        );
        let net = recap.total_usd.unwrap().to_f64() - lost;
        assert!((c.base.savings_usd.unwrap() - net).abs() < 1e-12);
        // A request on another model reads a cache the recap never touched.
        let mut other = s.clone();
        other.requests[3].parts[0].model = Some("claude-sonnet-5".into());
        assert_eq!(run(&other, 1.0)[0].lost_warming.total_usd, Some(Usd::ZERO));
    }

    #[test]
    fn streamed_responses_can_expire_the_cache_before_background_generation() {
        for (feature, duration, prompt, output) in [
            (BackgroundFeature::PromptSuggestions, 6, 350, 50),
            (BackgroundFeature::SessionRecaps, 4, 100, 100),
        ] {
            let mut s = turns(&[(feature, true)]);
            for i in [0, 1, 3] {
                s.requests[i].client = Some("sdk-ts".into());
            }
            let r = &mut s.requests[2];
            r.end_time = r.time + duration * MINUTE;
            let expected = price_components(
                &prices(),
                r,
                &BillingPart {
                    usage: claude_usage(ClaudeUsage {
                        input: 100_100 + 10 + 20 + prompt,
                        output,
                        write: 0,
                        ..ClaudeUsage::default()
                    }),
                    ..r.parts[0].clone()
                },
            )
            .total()
            .total_usd
            .unwrap()
            .to_f64();
            let c = &run(&s, 1.0)[0];
            assert_eq!(c.generations, Some(1));
            assert!((c.cost.total_usd.unwrap().to_f64() - expected).abs() < 1e-12);
            assert_eq!(c.lost_warming.total_usd.map(Usd::to_f64), Some(0.0));
        }
    }

    #[test]
    fn recaps_skip_the_next_turn_even_when_the_previous_recap_is_before_the_window() {
        let times = [0, 1, 2, 6, 10, 14];
        let mut s = scan(
            &[(BackgroundFeature::SessionRecaps, true)],
            times.map(|t| response(t, 1000)).into(),
            &times,
        );
        // Eligible gaps after turns three, four and five allow recaps on three and five.
        assert_eq!(run(&s, 1.0)[0].generations, Some(2));
        s.since = Some(6 * MINUTE);
        assert_eq!(run(&s, 1.0)[0].generations, Some(1));
        s.cache_context.requests = s.requests.drain(..3).collect();
        let (earlier, events) = s.events.drain(..).partition(|e| e.time < 6 * MINUTE);
        (s.cache_context.prompts, s.events) = (earlier, events);
        assert_eq!(run(&s, 1.0)[0].generations, Some(1));
    }

    #[test]
    fn recap_warming_uses_request_start_and_starts_when_another_features_refresh_expires() {
        let recaps = (BackgroundFeature::SessionRecaps, true);
        let both = [(BackgroundFeature::PromptSuggestions, true), recaps];
        // Only a prefix still live at the recap can be refreshed by it.
        for (features, next, reads) in [
            (&[recaps][..], 8, 100_000),
            (&[recaps], 11, 0),
            (&both, 7, 0),
            (&both, 8, 100_000),
            (&both, 11, 0),
        ] {
            let times = [0, 1, 2, next];
            let mut s = scan(features, times.map(|t| response(t, 100_000)).into(), &times);
            s.requests[2].end_time = 3 * MINUTE;
            let rates = unit_rates(&prices(), &s.requests[3], &s.requests[3].parts[0]).unwrap();
            let expected = reads as f64 * (rates.write5m - rates.read);
            let c = run(&s, 1.0).pop().unwrap();
            assert_eq!(c.generations, Some(1));
            let lost = c.lost_warming.total_usd.unwrap().to_f64();
            assert!((lost - expected).abs() < 1e-12, "{features:?} {next}");
        }
    }

    #[test]
    fn suggestion_refreshes_keep_recaps_warm_and_reduce_recaps_warming_credit() {
        let features = [
            (BackgroundFeature::PromptSuggestions, true),
            (BackgroundFeature::SessionRecaps, true),
        ];
        let mut s = scan(
            &features,
            vec![
                response(0, 100_000),
                response(1, 100_000),
                response(2, 100_000),
                response(9, 100_000),
            ],
            &[0, 1, 2, 9],
        );
        let warm_recap = run(&s, 1.0)[1].cost.total_usd.unwrap().to_f64();
        // The suggestion at minute five keeps the prefix warm for the recap at eight.
        s.requests[2].end_time = 5 * MINUTE;
        let checks = run(&s, 1.0);
        assert!((checks[1].cost.total_usd.unwrap().to_f64() - warm_recap).abs() < 1e-12);
        // The prompt at nine is still inside the suggestion's lifetime without a recap.
        assert_eq!(checks[1].lost_warming.total_usd.map(Usd::to_f64), Some(0.0));
        // Without suggestions the recap loses its read, and the next request loses warming.
        let rates = unit_rates(&prices(), &s.requests[2], &s.requests[2].parts[0]).unwrap();
        let extra =
            100_100.0 * (rates.ordinary - rates.read) + 100_000.0 * (rates.write5m - rates.read);
        assert!((checks[0].lost_warming.total_usd.unwrap().to_f64() - extra).abs() < 1e-12);
    }

    #[test]
    fn history_before_the_window_counts_toward_eligibility() {
        let features = [
            (BackgroundFeature::PromptSuggestions, true),
            (BackgroundFeature::SessionRecaps, true),
        ];
        let window = |s: &Scan| {
            let checks = run(s, 1.0);
            checks.iter().map(|c| c.generations).collect::<Vec<_>>()
        };
        // A narrower analysis window over a full scan.
        let mut s = turns(&features);
        s.since = Some(2 * MINUTE);
        assert_eq!(window(&s), [Some(2), Some(1)]);
        // A scan cut at 2 minutes keeps earlier responses and prompts as context.
        s.cache_context.requests = s.requests.drain(..2).collect();
        let (earlier, events) = s.events.drain(..).partition(|e| e.time < 2 * MINUTE);
        (s.cache_context.prompts, s.events) = (earlier, events);
        assert_eq!(window(&s), [Some(2), Some(1)]);
        // With only one earlier prompt, the turn at 2 minutes is the second: no recap.
        s.cache_context.prompts.truncate(1);
        assert_eq!(window(&s), [Some(2), Some(0)]);
    }

    #[test]
    fn off_features_and_unmeasured_features() {
        let s = turns(&[
            (BackgroundFeature::PromptSuggestions, false),
            (BackgroundFeature::GoalCheckIns, true),
        ]);
        let checks = run(&s, 1.0);
        assert_eq!(checks[0].base.action, Action::Keep);
        assert_eq!(checks[0].base.savings_usd, None);
        assert_eq!(checks[0].cost.total_usd.map(Usd::to_f64), Some(0.0));
        assert_eq!(checks[1].base.action, Action::Advisory);
        assert_eq!(checks[1].base.evidence, Evidence::Guidance);
        assert_eq!(checks[1].generations, None);
        assert_eq!(checks[1].cost.total_usd, None);
    }

    #[test]
    fn progress_summaries_cost_nothing_only_without_subagents() {
        let summaries = |value: bool, subagent: bool, version: &str| {
            let mut s = turns(&[(BackgroundFeature::AgentProgressSummaries, value)]);
            for r in &mut s.requests {
                r.version = Some(version.into());
            }
            if subagent {
                let mut r = response(3, 100_000);
                r.id = "subagent".into();
                r.agent = crate::model::Agent::Subagent;
                r.version = Some(version.into());
                s.requests.push(r);
            }
            run(&s, 1.0).remove(0)
        };
        // No subagent ran, so none were written: measured at nothing and kept, and an
        // install older than the switch needs no upgrade while it stays on.
        let c = summaries(true, false, "2.1.317");
        assert_eq!((c.base.upgrade, &c.held), (None, &None));
        assert_eq!(
            (c.base.action, c.base.evidence, c.base.current),
            (Action::Keep, Evidence::Measured, Some(true))
        );
        assert_eq!((c.base.savings_usd, c.generations), (Some(0.0), Some(0)));
        assert_eq!(c.cost.total_usd.map(Usd::to_f64), Some(0.0));
        // Claude Code records no summary request, so a subagent leaves the cost unknown.
        let c = summaries(true, true, "2.1.318");
        assert_eq!(
            (c.base.action, c.base.evidence, c.base.savings_usd),
            (Action::Advisory, Evidence::Guidance, None)
        );
        assert_eq!((c.cost.total_usd, c.generations), (None, None));
        // Turned off on an install that honors the switch.
        let c = summaries(false, true, "2.1.318");
        assert_eq!((c.base.action, c.base.current), (Action::Keep, Some(false)));
        // An older install ignores the switch and still writes them.
        let c = summaries(false, true, "2.1.317");
        assert_eq!(
            (c.base.action, c.base.current, c.cost.total_usd),
            (Action::Advisory, Some(true), None)
        );
        assert!(c.base.upgrade.is_some() && c.held.is_some());
        assert!(c.base.uncertainty.iter().any(|u| u
            == "turning summaries off needs Claude Code 2.1.318 or later, but its latest session ran 2.1.317"));
    }

    #[test]
    fn progress_summaries_count_a_subagent_toward_its_launching_session() {
        let mut s = turns(&[(BackgroundFeature::AgentProgressSummaries, true)]);
        let project = control(BackgroundFeature::AgentProgressSummaries, true);
        let mut worktree = project.clone();
        worktree.owner = SettingOwner::file("/synthetic/worktree");
        s.profiles[0].background_directories.extend([
            ("/synthetic/a".into(), vec![project]),
            ("/synthetic/worktree".into(), vec![worktree]),
        ]);
        for r in &mut s.requests {
            r.cwd = Some("/synthetic/a".into());
        }
        // An isolated subagent runs in a worktree that resolves to another control.
        let mut child = response(3, 100_000);
        child.id = "subagent".into();
        child.agent = crate::model::Agent::Subagent;
        child.session = "child".into();
        child.cwd = Some("/synthetic/worktree".into());
        s.requests.push(child);
        s.subagents.push(crate::model::Subagent {
            harness: crate::model::Harness::Claude,
            session: "child".into(),
            parent: Some(s.requests[0].session.clone()),
            kind: "general-purpose".into(),
            built_in: Some(true),
            fork: false,
            native: false,
            model: None,
            effort: None,
        });
        let project = |s: &Scan| {
            let checks = run(s, 1.0);
            let c = checks
                .iter()
                .find(|c| c.directories == [Some("/synthetic/a".into())])
                .unwrap();
            (c.base.action, c.cost.total_usd)
        };
        assert_eq!(project(&s), (Action::Advisory, None));
        // A scan cut after the launching session's last request still finds it.
        s.since = Some(10 * MINUTE + 1);
        let mut child = s.requests.pop().unwrap();
        (child.time, child.end_time) = (20 * MINUTE, 20 * MINUTE + 1000);
        s.cache_context.requests = std::mem::take(&mut s.requests);
        s.requests.push(child);
        assert_eq!(project(&s), (Action::Advisory, None));
    }

    #[test]
    fn turns_t3_left_open_stand_in_at_the_line_share() {
        let mut s = turns(&[(BackgroundFeature::PromptSuggestions, true)]);
        let t3 = "t3:/state:agent".to_string();
        // A second copy of the four turns in a session T3 left open with the line.
        let open: Vec<Request> = s
            .requests
            .iter()
            .map(|r| {
                let mut r = r.clone();
                r.id = format!("open-{}", r.id).into();
                r.session = "open".into();
                r.profiles = vec!["profile".into(), t3.clone()].into();
                r
            })
            .collect();
        let prompts: Vec<StructuralEvent> = s
            .events
            .iter()
            .map(|e| {
                let mut e = e.clone();
                e.id = format!("open-{}", e.id).into();
                e.session = "open".into();
                e
            })
            .collect();
        s.requests.extend(open);
        s.events.extend(prompts);
        // T3 settled one request to itself against the line's four: a share of 4 in 5.
        let mut settled = response(20, 100_000);
        settled.id = "t3".into();
        settled.session = "t3".into();
        settled.profiles = vec![t3].into();
        s.requests.push(settled);
        let c = &run(&s, 100.0)[0];
        let coverage = c.base.coverage.unwrap();
        // Three turns would run it in the open session; 2.4 of them count, rounded to 2.
        assert_eq!(
            (
                coverage.priced,
                coverage.total,
                coverage.left_out,
                coverage.stand_ins
            ),
            (3, 5, 3, Some(2))
        );
        let one = fork_cost(
            &prices(),
            &turn_ends(&s, &Group::one(&s.profiles[0]))[0],
            BackgroundFeature::PromptSuggestions,
        );
        assert!(
            (c.base.savings_usd.unwrap() - one.total_usd.unwrap().to_f64() * 5.0).abs() < 1e-12
        );
        // The costs cover the same five turns, not just the three settled ones.
        assert_eq!(c.cost.total_usd, None);
        assert_eq!(
            c.cost.unknown,
            ["3 turns T3 could not settle to this line are left out"]
        );
        assert!(
            (c.cost_estimate.unwrap().usd - one.total_usd.unwrap().to_f64() * 5.0).abs() < 1e-12
        );
        assert_eq!(c.lost_estimate.map(|e| e.usd), Some(0.0));
    }

    #[test]
    fn unpriced_turns_scale_the_estimate_or_leave_it_unknown() {
        let mut s = turns(&[(BackgroundFeature::PromptSuggestions, true)]);
        s.requests[1].evidence = RequestEvidence::Unknown;
        let c = &run(&s, 100.0)[0];
        let coverage = c.base.coverage.unwrap();
        assert_eq!((coverage.priced, coverage.total), (2, 3));
        let one = fork_cost(
            &prices(),
            &turn_ends(&s, &Group::one(&s.profiles[0]))[0],
            BackgroundFeature::PromptSuggestions,
        );
        assert!(
            (c.base.savings_usd.unwrap() - one.total_usd.unwrap().to_f64() * 3.0).abs() < 1e-12
        );
        for r in &mut s.requests {
            r.evidence = RequestEvidence::Unknown;
        }
        let c = &run(&s, 100.0)[0];
        assert_eq!(
            (c.base.action, c.base.savings_usd),
            (Action::Advisory, None)
        );
    }
}
