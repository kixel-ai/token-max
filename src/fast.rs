//! Rate-only fast-mode premiums at the current profile's speed setting.

use crate::collections::IndexSet;

use crate::controls::claude_fast_support;
use crate::model::{
    Action, BillingPart, CheckBase, Cost, CurrentPremium, Evidence, Harness, Millis,
    ObservedPremium, PartKind, Request, RequestEvidence, Scan, SpeedCheck, SpeedControl, Text,
    Unknown, Usd,
};
use crate::prices::{Catalog, Sum, add_costs, price_components, unknown_cost, zero_cost};

const SOURCES: [&str; 9] = [
    "https://code.claude.com/docs/en/fast-mode (2026-12-24)",
    "https://code.claude.com/docs/en/settings-reference#fastmode (2026-12-24)",
    "https://learn.chatgpt.com/docs/agent-configuration/speed (2026-11-07)",
    "https://learn.chatgpt.com/docs/config-file/config-reference (2026-11-07)",
    "https://learn.chatgpt.com/docs/config-file/config-advanced#profiles (2026-11-07)",
    "https://developers.openai.com/api/docs/guides/fast-mode (2026-11-07)",
    "https://developers.openai.com/api/docs/guides/ultrafast-mode (2026-11-07)",
    "https://developers.openai.com/api/docs/pricing (2026-11-07)",
    "https://developers.openai.com/api/docs/models/gpt-5.6 (2026-11-07)",
];

/// Whether a part was billed at a premium speed; None when the record cannot say.
fn premium(catalog: &Catalog, r: &Request, p: &BillingPart) -> Option<bool> {
    let tier = p.tier.as_deref().unwrap_or("");
    let standard_tier = matches!(tier, "standard" | "default");
    if r.harness == Harness::Claude {
        if !standard_tier && !crate::prices::assumed_tier(catalog, r, p) {
            return None;
        }
        return match p.speed.as_deref() {
            Some("fast") => Some(true),
            Some("standard") => Some(false),
            _ => None,
        };
    }
    if matches!(tier, "fast" | "priority" | "ultrafast") {
        Some(true)
    } else if standard_tier {
        Some(false)
    } else {
        None
    }
}

fn with_speed(p: &BillingPart, tier: &str, speed: Option<&str>) -> BillingPart {
    BillingPart {
        tier: Some(Text::from(tier)),
        speed: speed.map(Text::from),
        ..p.clone()
    }
}

/// The premium of `p` over the same part at standard speed.
fn difference(catalog: &Catalog, r: &Request, p: &BillingPart) -> Cost {
    if r.evidence == RequestEvidence::Unknown || crate::prices::usage_gaps(r).next().is_some() {
        return unknown_cost("no verified billed usage for speed comparison");
    }
    let billed = price_components(catalog, r, p);
    let normal = price_components(catalog, r, &with_speed(p, "default", Some("standard")));
    let pairs = [
        (&billed.cache, &normal.cache),
        (&billed.ordinary, &normal.ordinary),
        (&billed.output, &normal.output),
    ];
    let deltas: Vec<Cost> = pairs
        .into_iter()
        .map(|(a, b)| {
            // A matched missing category contributes unknown to both sides. Only the
            // identically covered numeric categories contribute a known difference.
            let sorted = |c: &Cost| {
                let mut v = c.unknown.clone();
                v.sort();
                v
            };
            let shared_coverage = sorted(a) == sorted(b);
            let both = a.total_usd.zip(b.total_usd);
            fn union<T: Clone + Eq + std::hash::Hash>(x: &[T], y: &[T]) -> Vec<T> {
                x.iter()
                    .chain(y)
                    .cloned()
                    .collect::<IndexSet<_>>()
                    .into_iter()
                    .collect()
            }
            Cost {
                known_usd: if both.is_some() || shared_coverage {
                    a.known_usd - b.known_usd
                } else {
                    Usd::ZERO
                },
                total_usd: both.map(|(a, b)| a - b),
                unknown: union(&a.unknown, &b.unknown),
                assumptions: union(&a.assumptions, &b.assumptions),
            }
        })
        .collect();
    add_costs(&deltas)
}

/// Inputs for the fast-mode checks.
pub struct SpeedInput<'a> {
    /// Profiles with their current speed controls, and the recorded requests.
    pub scan: &'a Scan,
    /// Public prices.
    pub catalog: &'a Catalog,
    /// The explicit window start; None uses each card's first request.
    pub since: Option<Millis>,
    /// The window end, which monthly values scale to.
    pub now: Millis,
}

/// Compare speed alone at the current profile baseline, independently of TTL/window recommendations.
pub fn speed_checks(input: &SpeedInput<'_>) -> Vec<SpeedCheck> {
    let SpeedInput {
        scan,
        catalog,
        since,
        now,
    } = *input;
    let mut result = vec![];
    let owner = |p: &crate::model::Profile| {
        crate::rows::key(
            p,
            &p.speed.as_ref().expect("filtered on speed controls").owner,
        )
    };
    for line in crate::rows::groups(scan.profiles.iter().filter(|p| p.speed.is_some()), owner) {
        let profile = line.lead;
        let speed = profile.speed.as_ref().expect("filtered on speed controls");
        let requests: Vec<&Request> = scan
            .requests
            .iter()
            .filter(|r| line.covers(&r.profiles) && since.is_none_or(|s| r.time >= s))
            .collect();
        // Requests grouped by the control that applies at their working directory, in first-seen order.
        let mut groups: Vec<(&SpeedControl, Vec<&Request>)> = vec![];
        for &r in &requests {
            // Each member holds only its own requests' directories.
            let control = r
                .cwd
                .as_deref()
                .filter(|cwd| !cwd.is_empty())
                .and_then(|cwd| {
                    let recorder = line.recorder(&r.profiles);
                    [recorder, profile]
                        .into_iter()
                        .find_map(|p| p.speed_directories.as_ref()?.get(cwd))
                })
                .unwrap_or(speed);
            match groups.iter_mut().find(|(c, _)| *c == control) {
                Some((_, group)) => group.push(r),
                None => groups.push((control, vec![r])),
            }
        }
        if requests.is_empty() {
            groups.push((speed, vec![]));
        }
        for (control, requests) in groups {
            result.push(check(catalog, &line, control, &requests, since, now));
        }
    }
    result
}

/// Add `cost` to a running total that starts at the first cost.
fn add(total: &mut Option<Sum>, cost: Cost) {
    total.get_or_insert_with(Sum::new).add(&cost);
}

fn check(
    catalog: &Catalog,
    line: &crate::rows::Group<'_>,
    control: &SpeedControl,
    requests: &[&Request],
    since: Option<Millis>,
    now: Millis,
) -> SpeedCheck {
    let (mut premium_parts, mut standard_parts, mut unknown_parts) = (0, 0, 0);
    let (mut priced_parts, mut estimate_unknown) = (0, 0);
    // Running totals, so a part's cost need not be kept; None until a part adds one.
    let mut observed: Option<Sum> = None;
    let mut estimated: Option<Sum> = None;
    for &r in requests {
        if r.parts.is_empty() {
            unknown_parts += 1;
            add(&mut observed, unknown_cost("request parts are absent"));
            estimate_unknown += 1;
            add(&mut estimated, unknown_cost("request parts are absent"));
        }
        for p in &r.parts {
            match premium(catalog, r, p) {
                Some(true) => {
                    premium_parts += 1;
                    add(&mut observed, difference(catalog, r, p));
                }
                Some(false) => {
                    standard_parts += 1;
                    add(&mut observed, zero_cost());
                }
                None => {
                    unknown_parts += 1;
                    add(
                        &mut observed,
                        unknown_cost(
                            "billed response speed/tier is unknown; requested controls are not billing evidence",
                        ),
                    );
                }
            }
            let value = match control.value.as_deref() {
                Some(value) if control.resolved => value,
                _ => {
                    estimate_unknown += 1;
                    add(
                        &mut estimated,
                        unknown_cost("current speed ownership is unresolved"),
                    );
                    continue;
                }
            };
            if value == "standard" {
                add(&mut estimated, zero_cost());
                continue;
            }
            // Claude's saved preference only enables fast mode on supported Opus; Fable's
            // explicit `/fast` requests are historical evidence and stay out of this estimate.
            if r.harness == Harness::Claude
                && claude_fast_support(p.model.as_deref()) == Some(false)
            {
                add(&mut estimated, zero_cost());
                continue;
            }
            if p.kind == PartKind::Advisor || p.kind.is_unknown() {
                estimate_unknown += 1;
                add(
                    &mut estimated,
                    unknown_cost(
                        "current speed ownership of advisor/unknown iteration is not established",
                    ),
                );
                continue;
            }
            let current = if r.harness == Harness::Claude {
                with_speed(p, "standard", Some("fast"))
            } else {
                with_speed(p, value, None)
            };
            // The current setting bills from now on, so an ultrafast rate that moves on a date
            // is priced at the report's date, not the request's.
            let repriced;
            let at_now = if value == "ultrafast" && r.time != now {
                repriced = Request {
                    time: now,
                    ..r.clone()
                };
                &repriced
            } else {
                r
            };
            let delta = difference(catalog, at_now, &current);
            if delta.total_usd.is_none() {
                estimate_unknown += 1;
            } else {
                priced_parts += 1;
            }
            add(&mut estimated, delta);
        }
    }
    let start = since.or(requests.first().map(|r| r.time));
    let month = |v: Option<f64>| match (v, start) {
        (Some(v), Some(start)) if now > start => {
            Some(crate::report::monthly(v, Some(start), Some(now)))
        }
        _ => None,
    };
    let observed_cost =
        observed.map_or_else(|| unknown_cost("no selected billed usage"), Sum::cost);
    let current_cost = estimated.map_or_else(
        || unknown_cost("no selected usage for current-setting estimate"),
        Sum::cost,
    );
    let current_usd = current_cost.total_usd.map(Usd::to_f64);
    // The premium is measured; the speed it buys is not, so turning it off is only
    // worth considering, and a premium measured at nothing leaves it as it is.
    let (action, recommended) = match (control.value.as_deref(), current_usd) {
        (None, _) => (Action::Advisory, None),
        (Some(_), _) if !control.resolved => (Action::Advisory, None),
        (Some("standard"), _) => (Action::Keep, control.value.clone()),
        (Some(_), Some(usd)) if usd > 0.0 => (Action::Advisory, Some("standard".to_string())),
        (Some(_), Some(_)) => (Action::Keep, control.value.clone()),
        (Some(_), None) => (Action::Advisory, None),
    };
    let change = recommended.as_deref() == Some("standard") && action == Action::Advisory;
    let history_profiles: IndexSet<&String> =
        requests.iter().flat_map(|r| r.profiles.iter()).collect();
    let mut uncertainty = vec![
        control.reason.clone(),
        "account/server policy, availability, cloud-managed defaults, launch overrides and live session toggles not observed in local files may override these defaults".into(),
    ];
    uncertainty.extend(observed_cost.unknown.iter().map(Unknown::to_string));
    uncertainty.extend(current_cost.unknown.iter().map(Unknown::to_string));
    SpeedCheck {
        base: CheckBase {
            profile: line.lead.id.clone(),
            profiles: line.ids.clone(),
            history_profiles: history_profiles.into_iter().cloned().collect(),
            evidence: if current_usd.is_some() {
                Evidence::Estimated
            } else {
                Evidence::Unknown
            },
            action,
            current: control.value.clone(),
            recommended,
            owner: control.owner.clone(),
            since: start,
            until: Some(now),
            window_basis: if since.is_none() {
                "available selected usage; current files applied to history, no current session override inferred"
            } else {
                "explicit --since; current files applied to history"
            }
            .into(),
            baseline: "current profile speed, holding recorded model, work, tokens, cache categories, geography, context tiers and all other settings constant; independent of TTL/window/idle recommendations".into(),
            requests: requests.len() as u64,
            coverage: None,
            savings_usd: if change { current_usd } else { None },
            margin: None,
            monthly_savings_usd: if change { month(current_usd) } else { None },
            break_even: None,
            assumptions: [
                "worth considering off when the current setting's premium over recorded usage is above zero; the speed it buys is not valued",
                "rate-only premium at public API prices, not an invoice",
                "recorded cache categories and context tiers held constant; Claude fast/standard have separate caches, so switching cold-cache effects are excluded",
                "fixed behavior and work; latency value is not modeled; no summed per-check savings",
                "current local files and active-profile environment supply defaults; historical session overrides never establish current session state",
            ]
            .map(String::from)
            .into(),
            uncertainty,
            sources: SOURCES.map(String::from).into(),
            upgrade: None,
        },
        bucket: "all",
        replacement: control.replacement.clone(),
        reason: control.reason.clone(),
        observed: ObservedPremium {
            premium_parts,
            standard_parts,
            unknown_parts,
            monthly_premium_usd: month(observed_cost.total_usd.map(Usd::to_f64)),
            premium: observed_cost,
        },
        current_estimate: CurrentPremium {
            premium: current_cost,
            priced_parts,
            unknown_parts: estimate_unknown,
        },
        usage_estimates: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Api;
    use crate::owner::SettingOwner;
    use crate::test_support::{make_profile, make_request, prices};

    /// A Claude part that records fast speed but no tier is a premium at the standard tier the
    /// request's evidence lets it assume, and unknown when another part shows Priority.
    #[test]
    fn a_tierless_claude_part_takes_its_assumed_tier() {
        let mut r = make_request();
        r.parts[0].tier = None;
        r.parts[0].speed = Some("fast".into());
        assert_eq!(premium(&prices(), &r, &r.parts[0]), Some(true));
        r.parts[0].speed = None;
        assert_eq!(premium(&prices(), &r, &r.parts[0]), None);
        r.parts[0].speed = Some("fast".into());
        let priority = BillingPart {
            kind: PartKind::Compaction,
            tier: Some("priority".into()),
            ..r.parts[0].clone()
        };
        r.parts.push(priority);
        assert_eq!(premium(&prices(), &r, &r.parts[0]), None);
    }

    const DAY_MS: Millis = 86_400_000;

    fn control(value: Option<&str>, resolved: bool) -> SpeedControl {
        SpeedControl {
            value: value.map(String::from),
            owner: SettingOwner::key("/synthetic/.claude/settings.json", "fastMode"),
            replacement: "fastMode: false".into(),
            resolved,
            reason: "synthetic fastMode preference".into(),
        }
    }

    fn scan(speed: SpeedControl, requests: Vec<Request>) -> Scan {
        let mut profile = make_profile("profile", "/synthetic/.claude");
        profile.speed = Some(speed);
        Scan {
            profiles: vec![profile],
            requests,
            ..Default::default()
        }
    }

    fn checks(scan: &Scan, since: Option<Millis>, now: Millis) -> Vec<SpeedCheck> {
        speed_checks(&SpeedInput {
            scan,
            catalog: &prices(),
            since,
            now,
        })
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    // GPT-6.2 ultrafast bills 3x before 2027-03-01 Pacific and 6x after: history is priced at its
    // own date, the current setting at the report's.
    #[test]
    fn a_current_ultrafast_setting_is_priced_at_the_report_date() {
        let catalog = crate::test_support::prices_with_gpt_6_2();
        let usage = crate::reader::usage(
            &serde_json::json!({
                "input_tokens": 100000,
                "output_tokens": 100,
                "cached_input_tokens": 1000,
                "cache_write_input_tokens": 100,
                "cache_creation_30m_input_tokens": 100,
            }),
            Harness::Codex,
        )
        .unwrap();
        let mut r = make_request();
        r.harness = Harness::Codex;
        r.provider = Some("openai".into());
        r.api = Api::Responses;
        r.time = 1_000;
        let mut part = r.parts[0].clone();
        part.model = Some("gpt-6.2-sol".into());
        part.tier = Some("default".into());
        part.speed = None;
        part.geo = None;
        part.usage = usage;
        let standard = crate::prices::price_part(&catalog, &r, &part)
            .total_usd
            .unwrap()
            .to_f64();
        part.tier = Some("ultrafast".into());
        r.parts = vec![part];
        let s = scan(control(Some("ultrafast"), true), vec![r]);
        let after = 1_803_888_000_000 + DAY_MS;
        let result = &speed_checks(&SpeedInput {
            scan: &s,
            catalog: &catalog,
            since: None,
            now: after,
        })[0];
        assert!(close(
            result.observed.premium.total_usd.unwrap().to_f64(),
            standard * 2.0
        ));
        assert!(close(
            result.current_estimate.premium.total_usd.unwrap().to_f64(),
            standard * 5.0
        ));
    }

    #[test]
    fn unknown_speeds_price_gaps_and_windows_never_become_zero() {
        let mut r = make_request();
        r.time = 100;
        r.parts[0].speed = None;
        let mut s = scan(control(Some("fast"), true), vec![r]);
        let result = &checks(&s, Some(50), 200)[0];
        assert_eq!(result.observed.unknown_parts, 1);
        assert_eq!(result.observed.premium.total_usd, None);
        assert_eq!(result.observed.premium.known_usd.to_f64(), 0.0);
        assert!(result.current_estimate.premium.total_usd.unwrap().to_f64() > 0.0);

        let excluded = &checks(&s, Some(150), 200)[0];
        assert_eq!(excluded.base.requests, 0);
        assert_eq!(excluded.base.savings_usd, None);
        // Nothing recorded measures a premium, so there is no verdict.
        assert_eq!(excluded.base.action, Action::Advisory);
        assert_eq!(excluded.base.recommended, None);

        s.requests[0].parts[0].speed = Some("fast".into());
        s.requests[0].parts[0].model = Some("claude-unpriced-model".into());
        s.requests[0].model = Some("claude-unpriced-model".into());
        let unpriced = &checks(&s, None, 200)[0];
        assert_eq!(unpriced.observed.premium.total_usd, None);
        assert_eq!(unpriced.base.action, Action::Advisory);
    }

    #[test]
    fn fable_fast_history_is_priced_but_saved_fast_mode_does_not_reprice_it() {
        let mut r = make_request();
        r.parts[0].model = Some("claude-fable-5-2".into());
        r.parts[0].speed = Some("standard".into());
        let result = &checks(
            &scan(control(Some("fast"), true), vec![r.clone()]),
            None,
            DAY_MS,
        )[0];
        assert_eq!(result.current_estimate.priced_parts, 0);
        assert_eq!(result.current_estimate.premium.total_usd, Some(Usd::ZERO));

        r.parts[0].speed = Some("fast".into());
        let result = &checks(&scan(control(Some("fast"), true), vec![r]), None, DAY_MS)[0];
        assert!(result.observed.premium.total_usd.unwrap() > Usd::ZERO);
    }

    /// Codex requests at two directories whose project controls differ.
    fn directories() -> Scan {
        let request = |id: &str, cwd: &str| {
            let mut r = make_request();
            r.id = id.into();
            r.cwd = Some(cwd.into());
            r.harness = Harness::Codex;
            r.provider = Some("openai".into());
            r.api = Api::Responses;
            r.parts[0].model = Some("gpt-6.1-sol".into());
            r.parts[0].tier = Some("default".into());
            r.parts[0].speed = None;
            r
        };
        let mut s = scan(
            control(Some("fast"), true),
            vec![request("a", "a"), request("b", "b"), request("c", "")],
        );
        s.profiles[0].harness = Harness::Codex;
        s.profiles[0].speed_directories = Some(
            [
                ("a".to_string(), control(Some("ultrafast"), true)),
                ("b".to_string(), control(Some("standard"), true)),
            ]
            .into_iter()
            .collect(),
        );
        s
    }

    #[test]
    fn t3_owned_fast_mode_keeps_its_own_line_and_a_shared_owner_merges() {
        let fast = |id: &str, profile: &str| {
            let mut r = make_request();
            r.id = id.into();
            r.parts[0].speed = Some("fast".into());
            r.profiles = vec![profile.into()].into();
            r
        };
        let mut s = scan(
            control(Some("fast"), true),
            vec![fast("native", "profile"), fast("t3", "agent")],
        );
        let mut agent = crate::test_support::make_t3_profile("agent", "/synthetic/.claude");
        agent.speed = Some(SpeedControl {
            value: None,
            owner: SettingOwner::thread("agent", "modelSelection.options.fastMode"),
            resolved: false,
            ..control(None, false)
        });
        s.profiles.push(agent);
        let lines = |s: &Scan| -> Vec<(Vec<String>, u64)> {
            checks(s, None, DAY_MS)
                .iter()
                .map(|c| (c.base.profiles.clone(), c.base.requests))
                .collect()
        };
        assert_eq!(
            lines(&s),
            [
                (vec!["profile".to_string()], 1),
                (vec!["agent".to_string()], 1)
            ]
        );
        // An instance that leaves fastMode to the native file shares its line and both
        // sources' requests.
        s.profiles[1].speed = Some(control(Some("fast"), true));
        assert_eq!(
            lines(&s),
            [(vec!["profile".to_string(), "agent".to_string()], 2)]
        );
    }

    #[test]
    fn distinct_project_controls_get_separate_cards() {
        let mut s = directories();
        let owner = "/synthetic/b/.codex/config.toml";
        s.profiles[0].speed_directories.as_mut().unwrap()["b"].owner = SettingOwner::file(owner);
        let cards = checks(&s, None, 100);
        let summary: Vec<_> = cards
            .iter()
            .map(|c| (c.base.action, c.base.current.as_deref(), c.base.requests))
            .collect();
        // The empty working directory falls back to the profile's own control.
        assert_eq!(
            summary,
            [
                (Action::Advisory, Some("ultrafast"), 1),
                (Action::Keep, Some("standard"), 1),
                (Action::Advisory, Some("fast"), 1),
            ]
        );
        assert!(cards[0].base.savings_usd.unwrap() > cards[2].base.savings_usd.unwrap());
        assert_eq!(cards[1].base.owner.to_string(), owner);
        // A directory whose nearest scope names no speed stays advisory, recommending nothing.
        s.profiles[0].speed_directories.as_mut().unwrap()["a"].value = None;
        let first = &checks(&s, None, 100)[0].base;
        assert_eq!(
            (first.action, first.recommended.as_deref()),
            (Action::Advisory, None)
        );
    }

    #[test]
    fn a_shared_line_reads_each_request_s_directory_from_the_profile_that_recorded_it() {
        let mut s = directories();
        // Another home on the same file holds the only record of directory `d`.
        let mut other = s.profiles[0].clone();
        other.id = "other".into();
        other.speed_directories = Some(
            [("d".to_string(), control(Some("standard"), true))]
                .into_iter()
                .collect(),
        );
        s.profiles.push(other);
        let mut d = s.requests[0].clone();
        d.id = "d".into();
        d.cwd = Some("d".into());
        d.profiles = vec!["other".into()].into();
        s.requests.push(d);
        let cards = checks(&s, None, 100);
        let summary: Vec<_> = cards
            .iter()
            .map(|c| (c.base.current.as_deref(), c.base.requests))
            .collect();
        assert_eq!(
            summary,
            [
                (Some("ultrafast"), 1),
                (Some("standard"), 2),
                (Some("fast"), 1)
            ]
        );
    }

    /// Fast-mode tests that read real settings files through `scan`, then `speed_checks` or `analyze`.
    mod end_to_end {
        use super::super::{SpeedInput, speed_checks};
        use super::{DAY_MS, checks, close, control};
        use crate::model::*;
        use crate::prices::Catalog;
        use crate::reader::scan;
        use crate::replay::{AnalyzeOptions, analyze};
        use crate::report::{ReportOptions, rendered as format_report};
        use crate::test_support::{
            ClaudeUsage, Workspace, claude_usage, make_request, native_path, prices,
        };
        use serde_json::json;

        fn write(path: impl AsRef<std::path::Path>, contents: &str) {
            std::fs::write(path, contents).unwrap();
        }

        /// `w`'s scan, reading only its Claude profile.
        fn claude_scan(w: &Workspace) -> Scan {
            let mut options = w.scan_options();
            options.discovery.claude_dirs = vec![native_path(&w.claude)];
            scan(&options).unwrap()
        }

        /// `w`'s scan, reading only its Codex profile.
        fn codex_scan(w: &Workspace) -> Scan {
            let mut options = w.scan_options();
            options.discovery.codex_dirs = vec![native_path(&w.codex)];
            scan(&options).unwrap()
        }

        fn day(text: &str) -> Millis {
            format!("{text}T00:00:00Z")
                .parse::<jiff::Timestamp>()
                .unwrap()
                .as_millisecond()
        }

        fn request(profile: &Profile) -> Request {
            let mut r = make_request();
            r.profiles = vec![profile.id.clone()].into();
            r
        }

        #[test]
        fn rate_only_premium_preserves_claude_cache_lifetimes_geography_and_fixed_fees() {
            let w = Workspace::new();
            write(
                w.claude.join("settings.json"),
                &json!({ "fastMode": true, "model": "opus" }).to_string(),
            );
            let mut s = claude_scan(&w);
            let usage = ClaudeUsage {
                input: 100,
                write: 200,
                read: 300,
                output: 50,
                ..ClaudeUsage::default()
            };
            let mut r = request(&s.profiles[0]);
            let base = r.parts[0].clone();
            r.parts = vec![
                BillingPart {
                    speed: Some("fast".into()),
                    geo: Some("us".into()),
                    usage: claude_usage(usage),
                    ..base.clone()
                },
                BillingPart {
                    speed: Some("standard".into()),
                    usage: claude_usage(ClaudeUsage {
                        ttl: Ttl::OneHour,
                        ..usage
                    }),
                    ..base
                },
            ];
            r.server_tools = Some(
                [("web_search_requests".to_string(), 999)]
                    .into_iter()
                    .collect(),
            );
            s.requests = vec![r];
            let report = analyze(AnalyzeOptions {
                scan: s.clone(),
                catalog: &prices(),
                since: None,
                now: 30 * DAY_MS,
                max_cost_per_use_usd: 1.0,
                reading: None,
            })
            .unwrap();
            let result = report
                .checks
                .iter()
                .find_map(|c| match c {
                    CheckResult::Speed(c) => Some(c),
                    _ => None,
                })
                .unwrap();
            // A measured premium is worth considering off; the speed it buys is not valued.
            assert_eq!(result.base.action, Action::Advisory);
            assert_eq!(result.base.recommended.as_deref(), Some("standard"));
            assert_eq!(result.base.evidence, Evidence::Estimated);
            // Fast doubles every rate; the US part carries the 1.1 geography multiplier.
            let observed = ((100.0 * 4.0 + 200.0 * 5.0 + 300.0 * 0.2 + 50.0 * 20.0) * 1.1) / 1e6;
            assert!(close(
                result.observed.premium.total_usd.unwrap().to_f64(),
                observed
            ));
            let estimate = observed + (100.0 * 4.0 + 200.0 * 8.0 + 300.0 * 0.2 + 50.0 * 20.0) / 1e6;
            assert!(close(result.base.savings_usd.unwrap(), estimate));
            assert_eq!(
                result.observed.monthly_premium_usd,
                result.observed.premium.total_usd.map(Usd::to_f64)
            );
            assert_eq!(result.observed.premium_parts, 1);
            assert_eq!(result.observed.standard_parts, 1);
            assert_eq!(result.current_estimate.priced_parts, 2);
            let text = format_report(&report, ReportOptions::default());
            let lines = crate::test_support::report_lines(&text);
            let line = lines
                .iter()
                .find(|l| l.head.starts_with("Fast mode "))
                .expect("a fast mode line");
            assert_eq!(line.mark, "consider");
            // Against the default, the premium is what the current speed costs more.
            assert!(
                line.default.starts_with("default off, costs ") && line.default.ends_with(" more"),
                "{line:?}"
            );
            let details = format_report(
                &report,
                ReportOptions {
                    details: true,
                    ..ReportOptions::default()
                },
            );
            for expected in [
                "Observed response-tier premium",
                "Current-setting premium estimate",
                "cache-switch effects excluded",
                "rate-only",
                "fastMode: false",
            ] {
                assert!(details.contains(expected), "{expected}");
            }
            // Old billed premiums never recommend changing a current standard setting.
            s.profiles[0].speed = Some(control(Some("standard"), true));
            let keep = &checks(&s, None, DAY_MS)[0];
            assert_eq!(keep.base.action, Action::Keep);
            assert_eq!(keep.base.savings_usd, None);
            assert!(keep.observed.premium.total_usd.unwrap().to_f64() > 0.0);
            s.profiles[0].speed = Some(control(Some("fast"), false));
            let advisory = &checks(&s, None, DAY_MS)[0];
            assert_eq!(advisory.base.action, Action::Advisory);
            assert_eq!(advisory.base.recommended, None);
            assert_eq!(advisory.current_estimate.premium.total_usd, None);
        }

        #[test]
        fn a_current_setting_is_priced_from_recorded_tokens_without_billing_metadata() {
            let w = Workspace::new();
            write(
                w.codex.join("config.toml"),
                "model = \"gpt-6.1-sol\"\nservice_tier = \"ultrafast\"\n",
            );
            w.fixture(w.codex.join("sessions/main.jsonl"), "codex.jsonl");
            let mut s = codex_scan(&w);
            let mut c = prices();
            let now = day("2026-11-02");
            let check = |scan: &Scan, catalog: &Catalog| {
                speed_checks(&SpeedInput {
                    scan,
                    catalog,
                    since: None,
                    now,
                })
                .remove(0)
            };
            assert_eq!(
                s.requests[0].parts[0].tier, None,
                "native Codex usage records do not contain billed tiers"
            );
            assert_eq!(
                s.requests[0]
                    .requested_speed
                    .as_ref()
                    .unwrap()
                    .tier
                    .as_deref(),
                Some("default")
            );
            let first = check(&s, &c);
            assert_eq!(first.base.action, Action::Advisory);
            assert_eq!(first.observed.premium.total_usd, None);
            assert!(
                first.base.savings_usd.unwrap() > 0.0,
                "current config estimate may use measured tokens without inventing an observed premium"
            );
            c.clear_models();
            let unpriced = check(&s, &c);
            assert_eq!(unpriced.base.action, Action::Advisory);
            assert_eq!(unpriced.base.recommended, None);
            assert_eq!(unpriced.base.savings_usd, None);
            assert_eq!(unpriced.current_estimate.premium.total_usd, None);
            s.requests = vec![];
            let empty = check(&s, &c);
            assert_eq!(empty.base.action, Action::Advisory);
            assert_eq!(empty.base.savings_usd, None);
        }

        #[test]
        fn unsupported_opus_history_has_no_hypothetical_premium_and_unknown_ownership_stays_unpriced()
         {
            let w = Workspace::new();
            write(
                w.claude.join("settings.json"),
                r#"{"model":"opus","fastMode":true}"#,
            );
            let mut s = claude_scan(&w);
            s.requests = vec![request(&s.profiles[0])];
            for model in [
                "claude-opus-4-7",
                "claude-opus-4-1",
                "claude-opus-4-6",
                "claude-sonnet-5",
            ] {
                s.requests[0].parts[0].model = Some(model.into());
                let result = checks(&s, None, 100).remove(0);
                assert_eq!(
                    result.current_estimate.premium.total_usd.map(Usd::to_f64),
                    Some(0.0),
                    "{model}"
                );
                // A premium measured at nothing leaves the setting as it is.
                assert_eq!(result.base.action, Action::Keep);
            }
            s.requests[0].parts = vec![BillingPart {
                kind: PartKind::Advisor,
                ..make_request().parts[0].clone()
            }];
            assert_eq!(
                checks(&s, None, 100)[0].current_estimate.premium.total_usd,
                None
            );
        }

        #[test]
        fn managed_blocks_survive_named_alternatives_while_an_allowed_premium_stays_unresolved() {
            let w = Workspace::new();
            let file = w.codex.join("config.toml");
            let named = w.codex.join("review.config.toml");
            let requirements = w.home.join("requirements.toml");
            let speed = || codex_scan(&w).profiles[0].speed.clone().unwrap();
            write(&requirements, "[features]\nfast_mode=false");
            write(
                &file,
                "model=\"gpt-6.1-sol\"\nservice_tier=\"fast\"\n[profiles.review]\nservice_tier=\"default\"",
            );
            assert_eq!(speed().value.as_deref(), Some("standard"));
            write(&file, "model=\"gpt-6.1-sol\"\nservice_tier=\"fast\"");
            write(&named, "service_tier=\"default\"");
            let blocked = speed();
            assert_eq!(blocked.value.as_deref(), Some("standard"));
            assert!(blocked.resolved);
            assert!(
                blocked
                    .owner
                    .to_string()
                    .contains("requirements.toml:features")
            );
            write(&named, "service_tier=\"ultrafast\"");
            assert_eq!(speed().value, None);
            write(
                &requirements,
                "[features]\nfast_mode=false\nultrafast_mode=false",
            );
            assert_eq!(speed().value.as_deref(), Some("standard"));
        }

        #[test]
        fn partially_priced_premium_retains_covered_categories_as_a_subtotal() {
            let w = Workspace::new();
            write(
                w.claude.join("settings.json"),
                r#"{"model":"opus","fastMode":true}"#,
            );
            let mut s = claude_scan(&w);
            let mut r = request(&s.profiles[0]);
            r.parts[0].speed = Some("fast".into());
            r.parts[0].usage = Usage {
                output: None,
                ..claude_usage(ClaudeUsage {
                    input: 100,
                    read: 300,
                    write: 200,
                    ..ClaudeUsage::default()
                })
            };
            s.requests = vec![r];
            let result = checks(&s, None, 100).remove(0);
            let known = (100.0 * 4.0 + 300.0 * 0.2 + 200.0 * 5.0) / 1e6;
            assert_eq!(result.observed.premium.total_usd, None);
            assert!(close(result.observed.premium.known_usd.to_f64(), known));
            assert_eq!(result.base.savings_usd, None);
            assert!(close(
                result.current_estimate.premium.known_usd.to_f64(),
                known
            ));
            assert!(
                result
                    .observed
                    .premium
                    .unknown
                    .iter()
                    .map(Unknown::reason)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .contains("output")
            );
        }
    }
}
