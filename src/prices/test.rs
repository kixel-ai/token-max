use super::*;

/// Compare two scenarios item by item as (baseline, alternative), so a few unpriced requests
/// cannot hide a clear winner. `unknown` counts further items that could differ but left no
/// evidence, such as unreadable transcript lines; they are extrapolated over like the rest.
fn paired_savings<'a>(
    pairs: impl IntoIterator<Item = (&'a Cost, &'a Cost)>,
    unknown: u64,
) -> PairedSavings {
    let mut sum = Pairs::default();
    for (baseline, alternative) in pairs {
        sum.add(baseline, alternative);
    }
    sum.savings(unknown)
}
use super::catalog::model_price;
use crate::json::label;
use crate::model::{Text, Usage};
use crate::test_support::{ClaudeUsage, claude_usage, make_request, prices};
use serde_json::{Value, json};

#[test]
fn a_tierless_part_is_priced_at_standard_only_when_nothing_shows_another_tier() {
    use PartKind::{Advisor as A, Compaction as C, Message as M};
    const S: Option<&str> = Some("standard");
    const P: Option<&str> = Some("priority");
    const ANT: &str = "anthropic";
    const AWS: &str = "amazon-bedrock";
    type Parts = &'static [(PartKind, Option<&'static str>)];
    let (adv, unrecorded, iter) = (
        Some(STANDARD_ADVISOR),
        Some(STANDARD_ADVISOR_UNRECORDED),
        Some(STANDARD_ITERATION),
    );
    let catalog = prices();
    // Each case prices its last part: at standard under the named assumption, or unpriced.
    let cases: &[(&str, Parts, Option<&str>)] = &[
        (ANT, &[(M, S), (A, None)], adv),
        (ANT, &[(M, P), (A, None)], None),
        (ANT, &[(M, S), (M, P), (A, None)], None),
        // A standard message decides over a tierless compaction, and a summary
        // request's standard compaction decides when no message exists.
        (ANT, &[(M, S), (C, None), (A, None)], adv),
        (ANT, &[(C, S), (A, None)], adv),
        (ANT, &[(M, None), (A, None)], unrecorded),
        (AWS, &[(M, None), (A, None)], None),
        // Priority on a compaction is evidence though the advisor does not inherit it.
        (ANT, &[(M, None), (C, P), (A, None)], None),
        (ANT, &[(A, None)], None),
        (ANT, &[(C, None), (M, None)], iter),
        (ANT, &[(M, None), (C, None)], iter),
        (AWS, &[(M, None)], None),
        (ANT, &[(C, P), (M, None)], None),
        (ANT, &[(M, P), (C, None)], None),
        // Once an executor records no tier, one standard message cannot outvote Priority.
        (ANT, &[(M, S), (M, None), (C, P), (A, None)], None),
        (ANT, &[(M, S), (M, None), (A, None)], adv),
    ];
    for (provider, parts, assumption) in cases {
        let mut r = make_request();
        let mut meta = (*r.meta).clone();
        meta.provider = Some((*provider).into());
        r.meta = meta.into();
        r.parts = parts
            .iter()
            .map(|(kind, tier)| BillingPart {
                kind: *kind,
                tier: tier.map(Into::into),
                speed: (*kind != A).then(|| "standard".into()),
                ..r.parts[0].clone()
            })
            .collect();
        let last = r.parts.last().unwrap();
        let cost = price_part(&catalog, &r, last);
        let Some(assumption) = assumption else {
            assert_eq!(cost.total_usd, None, "{provider} {parts:?}");
            continue;
        };
        let recorded = BillingPart {
            tier: S.map(Into::into),
            ..last.clone()
        };
        assert!(cost.total_usd.is_some(), "{provider} {parts:?}");
        assert_eq!(
            cost.total_usd,
            price_part(&catalog, &r, &recorded).total_usd,
            "{provider} {parts:?}"
        );
        assert!(cost.assumptions.iter().any(|a| a == assumption));
    }
}

/// A replay that drops a Priority summary keeps its evidence on the tierless parts it keeps.
#[test]
fn dropped_tier_evidence_stays_on_the_kept_parts() {
    let catalog = prices();
    let mut r = make_request();
    r.parts[0].tier = None;
    r.parts.push(BillingPart {
        kind: PartKind::Compaction,
        tier: Some("priority".into()),
        ..r.parts[0].clone()
    });
    let mut kept = r.clone();
    kept.parts.retain(|p| p.kind != PartKind::Compaction);
    assert!(
        price_part(&catalog, &kept, &kept.parts[0])
            .total_usd
            .is_some()
    );
    keep_tier_evidence(&r, &mut kept.parts);
    assert_eq!(price_part(&catalog, &kept, &kept.parts[0]).total_usd, None);
    // An advisor beside a standard message keeps that executor's standard tier.
    let advisor = BillingPart {
        kind: PartKind::Advisor,
        tier: None,
        speed: None,
        ..r.parts[0].clone()
    };
    let mut with_advisor = r.clone();
    with_advisor.parts[0].tier = Some("standard".into());
    with_advisor.parts.push(advisor);
    let mut kept = with_advisor.clone();
    kept.parts.retain(|p| p.kind != PartKind::Compaction);
    keep_tier_evidence(&with_advisor, &mut kept.parts);
    let original = price_part(&catalog, &with_advisor, &with_advisor.parts[2]);
    assert!(original.total_usd.is_some());
    assert_eq!(
        price_part(&catalog, &kept, &kept.parts[1]).total_usd,
        original.total_usd
    );
    // A dropped standard summary leaves the fallback in place.
    r.parts[1].tier = Some("standard".into());
    let mut kept = r.clone();
    kept.parts.truncate(1);
    keep_tier_evidence(&r, &mut kept.parts);
    assert_eq!(kept.parts[0].tier, None);
}

/// Recorded Codex usage, normalized as the reader does.
fn codex(raw: Value) -> Usage {
    crate::reader::usage(&raw, Harness::Codex).unwrap()
}

fn codex_request() -> Request {
    {
        let mut built = Request { ..make_request() };
        built.harness = Harness::Codex;
        built.provider = Some("openai".into());
        built.api = Api::Responses;
        built
    }
}

#[test]
fn tier_scales_part_what_one_tier_scales_alike() {
    let part = |model: &str, input: i64, requested: Option<&str>, tier: Option<&str>| {
        let mut r = codex_request();
        r.requested_speed = requested.map(|t| crate::model::RequestedSpeed {
            tier: Some(t.into()),
            speed: None,
        });
        r.parts[0].model = Some(model.into());
        r.parts[0].tier = tier.map(Into::into);
        r.parts[0].speed = None;
        r.parts[0].geo = None;
        r.parts[0].usage.input = Some(input);
        tier_scale(&crate::test_support::prices(), &r, &r.parts[0])
    };
    let base = part("gpt-6.1-sol", 1000, None, None);
    assert!(base.is_some());
    assert_eq!(part("gpt-6.1-sol", 2000, Some("default"), None), base);
    // A premium tier is 2x on GPT-6.1 and 2.5x on GPT-5.5, so the models scale apart.
    assert_ne!(part("gpt-5.5", 1000, None, None), base);
    assert_ne!(part("gpt-6.1-sol", 1000, Some("fast"), None), base);
    // GPT-5.5 has no published ultrafast rate, so its assumed tier keys it instead.
    assert_ne!(
        part("gpt-5.5", 1000, Some("fast"), None),
        part("gpt-5.5", 1000, None, None)
    );
    assert_eq!(
        part("gpt-5.5", 1000, Some("default"), None),
        part("gpt-5.5", 2000, None, None)
    );
    assert_ne!(
        part("gpt-5.5", 300_000, None, None),
        part("gpt-5.5", 1000, None, None)
    );
    assert_eq!(part("gpt-6.1-sol", 1000, None, Some("standard")), None);

    // A saving at one scale and a loss at another leave the sign open.
    let session: Text = "s".into();
    let mut savings = TierSavings::default();
    savings.add(&session, base.as_ref(), Usd::from_f64(1.1));
    savings.add(
        &session,
        part("gpt-5.5", 1000, None, None).as_ref(),
        -Usd::from_f64(1.0),
    );
    let signs = savings.signs();
    assert!(!signs.never_loses() && !signs.never_saves());
    let mut savings = TierSavings::default();
    savings.add(&session, base.as_ref(), Usd::from_f64(1.1));
    savings.add(&session, base.as_ref(), -Usd::from_f64(1.0));
    assert!(savings.signs().never_loses());
}

#[test]
fn missing_codex_tiers_are_conditional_without_changing_billing_evidence() {
    let c = prices();
    let mut r = codex_request();
    r.parts[0] = BillingPart {
        model: Some("gpt-6.1-sol".into()),
        tier: None,
        speed: None,
        geo: None,
        usage: codex(json!({"input_tokens": 272001, "output_tokens": 100,
            "cached_input_tokens": 200, "cache_write_input_tokens": 100,
            "cache_creation_30m_input_tokens": 100})),
        ..r.parts[0].clone()
    };
    let original = r.clone();
    let standard = price_request(&c, &r);
    assert!(standard.total_usd.is_some());
    assert!(standard.assumptions.join(" ").contains("conditional"));
    for tier in ["default", "fast", "priority", "ultrafast"] {
        r.requested_speed = Some(crate::model::RequestedSpeed {
            tier: Some(tier.into()),
            speed: None,
        });
        let cost = price_request(&c, &r);
        let multiplier = match tier {
            "default" => 1.0,
            "ultrafast" => 6.0,
            _ => 2.0,
        };
        assert!(close(
            cost.total_usd.map(Usd::to_f64),
            standard.total_usd.unwrap().to_f64() * multiplier
        ));
        assert_eq!(r.parts, original.parts);
    }
    r.parts[0].tier = Some("default".into());
    assert_eq!(price_request(&c, &r).total_usd, standard.total_usd);
    assert!(
        !price_request(&c, &r)
            .assumptions
            .join(" ")
            .contains("conditional")
    );
}

#[test]
fn conditional_tiers_keep_unsupported_and_contradictory_dimensions_unknown() {
    let c = prices();
    let mut r = codex_request();
    r.parts[0] = BillingPart {
        model: Some("gpt-5.4".into()),
        tier: None,
        speed: None,
        geo: None,
        usage: codex(json!({"input_tokens": 1000, "output_tokens": 100,
            "cached_input_tokens": 200})),
        ..r.parts[0].clone()
    };
    for tier in [None, Some("auto"), Some("default")] {
        r.requested_speed = Some(crate::model::RequestedSpeed {
            tier: tier.map(Text::from),
            speed: None,
        });
        assert!(close(
            price_request(&c, &r).total_usd.map(Usd::to_f64),
            0.00355
        ));
    }
    for tier in ["flex", "scale", "unknown", "ultrafast"] {
        r.requested_speed.as_mut().unwrap().tier = Some(tier.into());
        assert_eq!(price_request(&c, &r).total_usd, None, "{tier}");
    }
    r.requested_speed = Some(crate::model::RequestedSpeed {
        tier: Some("default".into()),
        speed: Some("fast".into()),
    });
    assert_eq!(price_request(&c, &r).total_usd, None);
    r.parts[0].tier = Some("default".into());
    assert!(price_request(&c, &r).total_usd.is_some());
    r.parts[0].tier = Some("auto".into());
    assert_eq!(price_request(&c, &r).total_usd, None);
    r.parts[0].tier = None;
    r.requested_speed = None;
    for issue in [
        "conflicting effective service tiers",
        "conflicting requested service tiers",
    ] {
        r.issues = vec![issue.into()];
        assert_eq!(price_request(&c, &r).total_usd, None);
    }
    r.issues.clear();
    // A provider models.dev lists keeps its own catalog; an unlisted one bills as OpenAI.
    r.provider = Some("azure".into());
    assert_eq!(price_request(&c, &r).total_usd, None);
    r.provider = Some("custom".into());
    let custom = price_request(&c, &r);
    r.provider = Some("openai".into());
    assert_eq!(custom.total_usd, price_request(&c, &r).total_usd);
    assert!(
        custom
            .assumptions
            .iter()
            .any(|a| a.contains("Codex provider custom"))
    );
    // The bundled catalog, which lists every models.dev provider, resolves alike.
    let bundled = load_prices(None).unwrap();
    r.provider = Some("custom".into());
    assert_eq!(bundled.billing_provider(&r), Some("openai"));
    for listed in ["azure", "openrouter", "ollama"] {
        r.provider = Some(listed.into());
        assert_eq!(bundled.billing_provider(&r), Some(listed));
        assert_eq!(c.billing_provider(&r), Some(listed));
    }
    r.provider = Some("openai".into());
    r.parts[0].model = Some("unknown".into());
    assert_eq!(price_request(&c, &r).total_usd, None);
    r.parts[0].model = Some("gpt-6.1-sol".into());
    // This generation bills cache writes separately; absent writes stay unknown.
    assert_eq!(price_request(&c, &r).total_usd, None);
    r.parts[0].usage = Usage::default();
    assert_eq!(price_request(&c, &r).total_usd, None);
}

#[test]
fn tier_scenarios_preserve_recorded_parts_and_unknown_alternatives() {
    let c = prices();
    let mut r = codex_request();
    r.parts[0] = BillingPart {
        model: Some("gpt-6.1-sol".into()),
        tier: None,
        speed: None,
        geo: None,
        usage: codex(json!({"input_tokens": 272000, "output_tokens": 100,
            "cached_input_tokens": 200, "cache_write_input_tokens": 100})),
        ..r.parts[0].clone()
    };
    let mut recorded = r.parts[0].clone();
    recorded.tier = Some("priority".into());
    r.parts.push(recorded);
    let original = r.clone();
    let rows = tier_sensitivity(&c, &[&r]);
    let unit = price_part(&c, &r, &r.parts[0]).total_usd.unwrap().to_f64();
    assert!(close(rows[0].cost.total_usd.map(Usd::to_f64), unit * 3.0));
    assert!(close(rows[1].cost.total_usd.map(Usd::to_f64), unit * 4.0));
    assert!(close(rows[2].cost.total_usd.map(Usd::to_f64), unit * 8.0));
    assert_eq!(rows[3].cost.total_usd, None);
    assert_eq!(rows[4].cost.total_usd, None);
    assert_eq!(r, original);
    r.issues.push(super::USAGE_ABSENT.into());
    assert!(
        tier_sensitivity(&c, &[&r])
            .iter()
            .all(|s| s.cost.total_usd.is_none())
    );
}

fn close(a: Option<f64>, b: f64) -> bool {
    (a.unwrap() - b).abs() < 1e-10
}

/// A refresh that drops a field pricing reads, or a provider the harnesses send to, fails
/// here rather than in a person's run.
#[test]
fn the_bundled_snapshot_prices_each_provider_and_names_its_fetch() {
    let catalog = load_prices(None).unwrap();
    assert!(catalog.bundled);
    assert_eq!(catalog.source, PRICE_URL);
    let fetched = catalog.fetched_at.as_deref().unwrap();
    assert!(fetched.parse::<jiff::Timestamp>().is_ok(), "{fetched}");
    for provider in [
        "anthropic",
        "openai",
        "amazon-bedrock",
        "google",
        "google-vertex",
        "google-vertex-anthropic",
    ] {
        assert!(
            catalog.cheapest(provider, None, Millis::MAX).is_some(),
            "{provider}"
        );
    }
    let mut parsed_providers: Vec<&str> = catalog.models.keys().map(String::as_str).collect();
    parsed_providers.sort_unstable();
    assert_eq!(BUNDLED_PROVIDERS, parsed_providers.as_slice());
    let file = crate::test_support::fixture_path("prices.json");
    let local = load_prices(Some(&file)).unwrap();
    assert!(!local.bundled);
    assert_eq!(local.source, file.to_string_lossy());
}

/// `just prices` keeps every row a refresh drops in retired.json, and the bundled catalog
/// must price each it can label at exactly those rates without ever recommending it.
#[test]
fn the_bundled_snapshot_prices_every_retired_row_at_its_last_rates() {
    let catalog = load_prices(None).unwrap();
    let retired: Value = serde_json::from_str(include_str!("retired.json")).unwrap();
    let providers = retired["models"].as_object().unwrap();
    for (provider, rows) in providers {
        for (model, row) in rows.as_object().unwrap() {
            assert_eq!(row["status"], "deprecated", "{provider}/{model}");
            assert!(row["fetched_at"].as_str().is_some(), "{provider}/{model}");
            // The loader skips IDs that aren't labels, such as `~google/gemini-flash-latest`.
            let expected = label(&Value::from(model.as_str())).map(|_| model_price(row).unwrap());
            assert_eq!(
                catalog.model(provider, model),
                expected.as_ref(),
                "{provider}/{model}"
            );
            assert_eq!(
                catalog.cheapest(provider, Some(&[model]), Millis::MAX),
                None
            );
        }
    }
}

#[test]
fn openai_cache_reads_and_writes_replace_ordinary_input_and_reasoning_stays_a_subset() {
    let catalog = prices();
    let r = codex_request();
    let p = BillingPart {
        model: Some("gpt-6.1-sol".into()),
        usage: codex(json!({
            "input_tokens": 12000,
            "output_tokens": 100,
            "input_tokens_details": {
                "cached_tokens": 4000,
                "cache_write_tokens": 7000,
                "cache_write_tokens_details": {
                    "ttl_30m_tokens": 3000,
                    "ttl_12h_tokens": 4000,
                },
            },
            "output_tokens_details": { "reasoning_tokens": 20 },
        })),
        ..r.parts[0].clone()
    };
    let result = price_part(&catalog, &r, &p);
    assert!(close(
        result.total_usd.map(Usd::to_f64),
        (1000.0 * 2.0 + 4000.0 * 0.1 + 3000.0 * 2.5 + 4000.0 * 5.0 + 100.0 * 10.0) / 1e6
    ));
    let missing = price_part(
        &catalog,
        &r,
        &BillingPart {
            usage: codex(json!({
                "input_tokens": 12000,
                "output_tokens": 100,
                "cached_input_tokens": 4000,
            })),
            ..p.clone()
        },
    );
    assert_eq!(missing.total_usd, None);
    assert!(
        missing
            .unknown
            .iter()
            .map(Unknown::reason)
            .collect::<Vec<_>>()
            .join(" ")
            .contains("cache writes missing")
    );
    let unknown_api = {
        let mut built = Request { ..r.clone() };
        built.api = Api::Unknown;
        built
    };
    assert_eq!(price_part(&catalog, &unknown_api, &p).total_usd, None);
}

#[test]
fn earlier_openai_models_have_no_additional_write_bill_and_unknown_internal_models_are_never_substituted()
 {
    let c = prices();
    let r = codex_request();
    let p = BillingPart {
        model: Some("gpt-5.4".into()),
        usage: codex(json!({
            "input_tokens": 1000,
            "output_tokens": 100,
            "cached_input_tokens": 200,
        })),
        ..r.parts[0].clone()
    };
    assert_eq!(
        price_part(&c, &r, &p).total_usd.map(Usd::to_f64),
        Some((800.0 * 2.5 + 200.0 * 0.25 + 100.0 * 15.0) / 1e6)
    );
    let internal = BillingPart {
        model: Some("codex-auto-review".into()),
        ..p
    };
    assert_eq!(price_part(&c, &r, &internal).total_usd, None);
}

#[test]
fn documented_context_thresholds_reprice_the_full_request_not_just_removed_tokens() {
    let c = prices();
    let r = codex_request();
    let p = BillingPart {
        model: Some("gpt-6.1-sol".into()),
        usage: codex(json!({
            "input_tokens": 250000,
            "output_tokens": 100,
            "cached_input_tokens": 0,
            "cache_write_input_tokens": 0,
        })),
        ..r.parts[0].clone()
    };
    let with_input = |input| BillingPart {
        usage: Usage {
            input: Some(input),
            ..p.usage
        },
        ..p.clone()
    };
    assert_eq!(
        price_part(&c, &r, &p).total_usd.map(Usd::to_f64),
        Some(0.501)
    );
    assert_eq!(
        price_part(&c, &r, &with_input(272000))
            .total_usd
            .map(Usd::to_f64),
        Some(0.545)
    );
    assert_eq!(
        price_part(&c, &r, &with_input(272001))
            .total_usd
            .map(Usd::to_f64),
        Some(1.089504)
    );
    let mut h = make_request();
    h.parts[0].model = Some("claude-haiku-5-5".into());
    h.parts[0].usage = claude_usage(ClaudeUsage {
        input: 100001,
        write: 0,
        output: 0,
        ..ClaudeUsage::default()
    });
    assert_eq!(
        price_part(&c, &h, &h.parts[0]).total_usd.map(Usd::to_f64),
        Some(0.0500005)
    );
}

#[test]
fn claude_ttl_region_speed_server_fees_and_missing_prices_remain_explicit() {
    let c = prices();
    let r = make_request();
    let p = BillingPart {
        usage: claude_usage(ClaudeUsage {
            write: 1000,
            read: 200,
            output: 100,
            ttl: crate::model::Ttl::OneHour,
            ..ClaudeUsage::default()
        }),
        geo: Some("us".into()),
        speed: Some("fast".into()),
        ..r.parts[0].clone()
    };
    let cost = price_part(&c, &r, &p);
    assert!(close(
        cost.total_usd.map(Usd::to_f64),
        ((1000.0 * 8.0 + 200.0 * 0.2 + 100.0 * 20.0) * 2.0 * 1.1) / 1e6
    ));
    let priority = BillingPart {
        tier: Some("priority".into()),
        ..p.clone()
    };
    assert_eq!(price_part(&c, &r, &priority).total_usd, None);
    let custom = {
        let mut built = Request { ..r.clone() };
        built.provider = Some("custom".into());
        built
    };
    assert_eq!(price_part(&c, &custom, &p).total_usd, None);
    let tools = |entries: &[(&str, i64)]| {
        let mut built = Request { ..r.clone() };
        built.server_tools = Some(entries.iter().map(|&(k, v)| (k.to_string(), v)).collect());
        built
    };
    assert_eq!(
        server_cost(&tools(&[
            ("web_search_requests", 2),
            ("web_fetch_requests", 3)
        ]))
        .total_usd
        .map(Usd::to_f64),
        Some(0.02)
    );
    assert_eq!(
        server_cost(&tools(&[("code_execution_requests", 1)])).total_usd,
        None
    );
    // Off Anthropic the per-search fee is unknown, never zero.
    let mut elsewhere = tools(&[("web_search_requests", 1)]);
    elsewhere.provider = Some("bedrock".into());
    assert_eq!(server_cost(&elsewhere).total_usd, None);
    let unrecorded = {
        let mut built = Request {
            parts: vec![p],
            ..r
        };
        built.server_tools = None;
        built
    };
    assert_eq!(price_request(&c, &unrecorded).total_usd, None);
}

#[test]
fn unavailable_claude_geography_uses_the_labelled_global_api_equivalent() {
    let r = make_request();
    let c = prices();
    let with_geo = |geo: Option<&str>| BillingPart {
        geo: geo.map(Text::from),
        ..r.parts[0].clone()
    };
    let result = price_part(&c, &r, &with_geo(Some("not_available")));
    assert_eq!(
        result.total_usd,
        price_part(&c, &r, &with_geo(None)).total_usd
    );
    assert!(
        result
            .assumptions
            .join(" ")
            .contains("unrecorded geography assumed global")
    );
    assert_eq!(
        price_part(&c, &r, &with_geo(Some("unexpected_region"))).total_usd,
        None
    );
}

#[test]
fn cost_totals_do_not_depend_on_the_order_or_grouping_of_their_parts() {
    // Charges spanning many magnitudes, as per-token prices produce, from a fixed LCG.
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        state
    };
    let costs: Vec<Cost> = (0..1000)
        .map(|_| {
            let mantissa = (next() >> 11) as f64 / (1u64 << 53) as f64;
            let usd = mantissa * 10f64.powi((next() % 12) as i32 - 9);
            known_cost(Usd::from_f64(usd))
        })
        .collect();
    let forward = add_costs(&costs);
    assert_eq!(add_costs(costs.iter().rev()), forward);
    // Partial sums merged in another order, as a per-session fold would.
    let mut merged = Sum::new();
    for chunk in costs.chunks(37).rev() {
        merged.add(&add_costs(chunk));
    }
    assert_eq!(merged.cost(), forward);
    let parts = costs.iter().map(|c| (c, &costs[0]));
    let mut reversed: Vec<_> = parts.clone().collect();
    reversed.reverse();
    assert_eq!(paired_savings(parts, 0), paired_savings(reversed, 0));
    // f64 addition is not associative, so the old sums differed here.
    let f64s: Vec<f64> = costs.iter().map(|c| c.known_usd.to_f64()).collect();
    assert_ne!(
        f64s.iter().sum::<f64>().to_bits(),
        f64s.iter().rev().sum::<f64>().to_bits()
    );
}

#[test]
fn dollar_amounts_round_once_to_the_grid() {
    // Amounts of at least 2^-12 dollars are on the grid already.
    for usd in [0.0, 0.501, -1.089504, 3.849, 1e6] {
        assert_eq!(Usd::from_f64(usd).to_f64(), usd);
    }
    let step = 2f64.powi(-64);
    assert_eq!(Usd::from_f64(step * 0.4), Usd::ZERO);
    assert_eq!(Usd::from_f64(step * 0.6).to_f64(), step);
    assert_eq!(Usd::from_f64(-step * 0.6).to_f64(), -step);
    assert!(std::panic::catch_unwind(|| Usd::from_f64(f64::NAN)).is_err());
    assert!(std::panic::catch_unwind(|| Usd::from_f64(1e40)).is_err());
}

#[test]
fn paired_savings_extrapolate_over_unpriced_parts() {
    let known = |usd: f64| known_cost(Usd::from_f64(usd));
    let missing = unknown_cost("missing");
    let (three, two, one) = (known(3.0), known(2.0), known(1.0));
    let a = (&three, &one);
    let b = (&two, &one);
    let gap = (&missing, &missing);
    let exact = |usd| Some(Estimate { usd, margin: None });
    assert_eq!(
        paired_savings([a, b], 0),
        PairedSavings {
            savings: exact(3.0),
            baseline: exact(5.0),
            alternative: exact(2.0),
            priced: 2,
            total: 2,
        }
    );
    // Savings of 2 and 1 average 1.5 over three parts, with a sample variance of 0.5.
    let partial = paired_savings([a, b, gap], 0);
    let savings = partial.savings.unwrap();
    assert_eq!(savings.usd, 4.5);
    let Some(Margin::Usd(margin)) = savings.margin else {
        panic!("two priced parts measure a spread");
    };
    // Two priced parts leave one degree of freedom, so the t value 12.706 stands for Z95.
    assert!((margin - 12.706 * 3.0 * (1.0f64 / 12.0).sqrt()).abs() < 1e-12);
    // Both priced parts cost 1 under the alternative, so its cost has no spread.
    assert_eq!(
        partial.alternative,
        Some(Estimate {
            usd: 3.0,
            margin: Some(Margin::Usd(0.0))
        })
    );
    // An unreadable line counts as one more unpriced part.
    assert_eq!(paired_savings([a, b], 1).savings, partial.savings);
    assert_eq!(
        paired_savings([a, gap], 0).savings,
        Some(Estimate {
            usd: 4.0,
            margin: Some(Margin::Unmeasured)
        })
    );
    assert_eq!(paired_savings([gap], 0).savings, None);
    assert_eq!(paired_savings([], 0).savings, exact(0.0));
}

#[test]
fn weighted_samples_extrapolate_per_unit_of_weight() {
    // Sessions that save $2 per idle period, one of them with three periods.
    let mut sample = Sample::default();
    sample.add_weighted(Usd::from_f64(2.0), 1.0);
    sample.add_weighted(Usd::from_f64(6.0), 3.0);
    // Two more sessions with six periods between them were unpriced: 10 periods in all.
    let estimate = sample.estimate_weighted(4, 10.0).unwrap();
    assert!((estimate.usd - 20.0).abs() < 1e-12);
    // Every priced session saved exactly $2 a period, so the residuals leave no spread.
    assert_eq!(estimate.margin, Some(Margin::Usd(0.0)));
    sample.add_weighted(Usd::from_f64(1.0), 1.0);
    let Some(Margin::Usd(margin)) = sample.estimate_weighted(5, 12.0).unwrap().margin else {
        panic!("three priced sessions measure a spread");
    };
    assert!(margin > 0.0);
}

/// Draws from a fixed linear congruential generator, so the check is deterministic.
struct Draws(u64);

impl Draws {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[test]
fn small_samples_widen_their_margin_to_keep_95_percent_coverage() {
    // Five priced requests of a hundred, from a bell-shaped spread of costs.
    let mut draws = Draws(11);
    let population: Vec<f64> = (0..100)
        .map(|_| (0..4).map(|_| draws.next()).sum::<f64>())
        .collect();
    let truth: f64 = population.iter().sum();
    let trials = 4000;
    let mut covered = 0;
    for _ in 0..trials {
        let mut sample = Sample::default();
        let mut picked = std::collections::BTreeSet::new();
        while picked.len() < 5 {
            picked.insert((draws.next() * population.len() as f64) as usize);
        }
        for &i in &picked {
            sample.add(Usd::from_f64(population[i]));
        }
        let estimate = sample.estimate(population.len() as u64).unwrap();
        let Some(Margin::Usd(margin)) = estimate.margin else {
            panic!("a partial sample has a margin");
        };
        covered += usize::from((estimate.usd - truth).abs() <= margin);
    }
    let rate = covered as f64 / trials as f64;
    // The normal value would cover about 88% here.
    assert!((0.93..=0.98).contains(&rate), "covered {rate}");
}

#[test]
fn extrapolation_margins_cover_the_true_total_about_95_percent_of_the_time() {
    // Skewed per-request costs, as cache writes make them: most small, a few large.
    let mut draws = Draws(7);
    let population: Vec<f64> = (0..400)
        .map(|_| {
            let x = draws.next();
            if x < 0.9 { x } else { 40.0 * x }
        })
        .collect();
    let truth: f64 = population.iter().sum();
    let trials = 4000;
    let mut covered = 0;
    for _ in 0..trials {
        // Price a random 95% of the requests, leaving 20 unpriced.
        let mut order: Vec<usize> = (0..population.len()).collect();
        for i in (1..order.len()).rev() {
            let j = (draws.next() * (i + 1) as f64) as usize;
            order.swap(i, j);
        }
        let mut sample = Sample::default();
        for &i in &order[20..] {
            sample.add(Usd::from_f64(population[i]));
        }
        let estimate = sample.estimate(population.len() as u64).unwrap();
        let Some(Margin::Usd(margin)) = estimate.margin else {
            panic!("a partial sample has a margin");
        };
        covered += usize::from((estimate.usd - truth).abs() <= margin);
    }
    let rate = covered as f64 / trials as f64;
    assert!((0.92..=0.975).contains(&rate), "covered {rate}");
}

#[test]
fn model_name_rules_follow_the_documented_patterns() {
    assert_eq!(write_billing("gpt-5.6"), Some(true));
    assert_eq!(write_billing("gpt-5.6-sol"), Some(true));
    assert_eq!(write_billing("gpt-6"), Some(true));
    assert_eq!(write_billing("gpt-6.3-astra"), Some(true));
    assert_eq!(write_billing("gpt-5.5-2026-01-01"), Some(false));
    assert_eq!(write_billing("gpt-5"), Some(false));
    assert_eq!(write_billing("gpt-5.6.1"), None);
    assert_eq!(write_billing("gpt-5."), None);
    assert_eq!(write_billing("codex-auto-review"), None);
    assert!(uncached_instructions("gpt-6.2-sol"));
    assert!(uncached_instructions("gpt-6.2-astra-2026-10-01"));
    assert!(uncached_instructions("gpt-6.3-astra"));
    assert!(uncached_instructions("gpt-6.3-astra-2026-12-11"));
    assert!(!uncached_instructions("gpt-6.1-sol"));
    assert!(!uncached_instructions("gpt-6-astra"));
    assert!(!uncached_instructions("gpt-6.2.1"));
    assert_eq!(threshold("openai", "gpt-6.1-sol"), Some(272_000));
    assert_eq!(threshold("openai", "gpt-6.3-astra"), Some(272_000));
    assert_eq!(threshold("openai", "gpt-5.40"), None);
    assert_eq!(threshold("openai", "gpt-60"), None);
    assert_eq!(
        threshold("anthropic", "claude-haiku-5-5-20260101"),
        Some(100_000)
    );
    assert!(fast_opus("claude-opus-5-6"));
    assert!(!fast_opus("claude-opus-4-7"));
    assert!(us_generation("claude-sonnet-4-6"));
    assert!(us_generation("claude-opus-4-20250514"));
    assert!(!us_generation("claude-opus-4"));
    assert!(dated("gpt-6.1-sol-2026-03-04", &["gpt-6.1-sol"]));
    assert!(!dated("gpt-6.1-sol-2026-03", &["gpt-6.1-sol"]));
}

#[test]
fn claude_fast_rates_cover_fable_and_google_cloud_raw_ids() {
    assert!(fast_opus("claude-fable-5-2"));
    assert!(fast_opus("claude-fable-5-2-20261224"));
    assert!(!fast_opus("claude-fable-5-1"));

    let mut fable = make_request();
    fable.parts[0].model = Some("claude-fable-5-2".into());
    let standard = price_part(&prices(), &fable, &fable.parts[0]);
    fable.parts[0].speed = Some("fast".into());
    let fast = price_part(&prices(), &fable, &fable.parts[0]);
    assert!(
        (fast.total_usd.unwrap().to_f64() - standard.total_usd.unwrap().to_f64() * 2.0).abs()
            < 1e-15
    );

    let catalog = load_prices(None).unwrap();
    let mut cloud = make_request();
    cloud.provider = Some("google-vertex-anthropic".into());
    cloud.parts[0].model = Some("claude-opus-5-6".into());
    cloud.parts[0].speed = Some("standard".into());
    let standard = price_part(&catalog, &cloud, &cloud.parts[0]);
    cloud.parts[0].speed = Some("fast".into());
    let fast = price_part(&catalog, &cloud, &cloud.parts[0]);
    assert!(standard.total_usd.is_some());
    assert!(
        (fast.total_usd.unwrap().to_f64() - standard.total_usd.unwrap().to_f64() * 2.0).abs()
            < 1e-15
    );

    // Agent Platform can record either a deployment date in the model ID or the catalog's
    // explicit suffix. Both forms use the same family speed rules as their catalog row.
    cloud.parts[0].model = Some("claude-haiku-4-5-20251001".into());
    cloud.parts[0].speed = Some("standard".into());
    assert!(
        price_part(&catalog, &cloud, &cloud.parts[0])
            .total_usd
            .is_some()
    );
    cloud.parts[0].model = Some("claude-opus-5-6@default".into());
    cloud.parts[0].speed = Some("fast".into());
    let suffixed_fast = price_part(&catalog, &cloud, &cloud.parts[0]);
    assert!(suffixed_fast.total_usd.is_some());
}

#[test]
fn catalogs_validate_rates_and_skip_unlabelled_paths() {
    let parse = |text: &str| match parse_catalog(text.as_bytes()) {
        Ok(catalog) => Ok(catalog),
        Err(Failure::Invalid(error)) => Err(error),
        Err(Failure::Io) => Err("io"),
    };
    let catalog = parse(
        r#"{"p":{"models":{"m":{"cost":{"input":1,"tiers":[{"tier":{"type":"other","size":5}}]}},"bad key":{}}},"x y":5}"#,
    )
    .unwrap();
    assert!(catalog.model("p", "m").unwrap().invalid);
    assert!(catalog.model("p", "bad key").is_none());
    assert_eq!(
        parse(r#"{"p":{"models":{"m":{"cost":{"input":-1}}}}}"#).unwrap_err(),
        "invalid price catalog rate"
    );
    assert_eq!(
        parse(r#"{"p":{"models":{"m":{"cost":{"output":1e30}}}}}"#).unwrap_err(),
        "price catalog rate out of range"
    );
    assert_eq!(
        parse(r#"{"p":{"models":{"m":{"cost":{"tiers":null}}}}}"#).unwrap_err(),
        "invalid price catalog tiers"
    );
    assert_eq!(
        parse(r#"{"p":{"models":{"m":{}}}"#).unwrap_err(),
        "invalid public price catalog"
    );
    assert_eq!(
        parse(r#"[{"models":{"m":{}}}]"#).unwrap_err(),
        "public price catalog contains no models"
    );
}

// OpenAI fast and ultrafast API repricing preserves long context and billed write lifetimes.
#[test]
fn openai_fast_and_ultrafast_repricing_preserves_long_context_and_billed_write_lifetimes() {
    let catalog = prices();
    let p = BillingPart {
        model: Some("gpt-6.1-sol".into()),
        speed: None,
        tier: Some("default".into()),
        usage: crate::reader::usage(
            &serde_json::json!({
                "input_tokens": 300000,
                "output_tokens": 100,
                "input_tokens_details": {
                    "cached_tokens": 200000,
                    "cache_write_tokens": 50000,
                    "cache_write_tokens_details": {
                        "ttl_30m_tokens": 20000,
                        "ttl_12h_tokens": 30000,
                    },
                },
            }),
            Harness::Codex,
        )
        .unwrap(),
        ..make_request().parts[0].clone()
    };
    let r = Request {
        parts: vec![p.clone()],
        ..codex_request()
    };
    let normal = price_part(&catalog, &r, &p).total_usd.unwrap().to_f64();
    for tier in ["fast", "priority", "ultrafast"] {
        let multiplier = if tier == "ultrafast" { 6.0 } else { 2.0 };
        let repriced = BillingPart {
            tier: Some(tier.into()),
            ..p.clone()
        };
        // Each component is priced at the higher rate on its own, so the total matches
        // six times the standard one only to rounding.
        let repriced = price_part(&catalog, &r, &repriced)
            .total_usd
            .unwrap()
            .to_f64();
        assert!((repriced - normal * multiplier).abs() < 1e-12, "{tier}");
    }
    let luna = BillingPart {
        tier: Some("ultrafast".into()),
        model: Some("gpt-6-luna".into()),
        ..p.clone()
    };
    assert_eq!(price_part(&catalog, &r, &luna).total_usd, None);
    let unbilled = BillingPart {
        tier: Some("fast".into()),
        usage: Usage {
            write: None,
            ..p.usage
        },
        ..p
    };
    assert_eq!(price_part(&catalog, &r, &unbilled).total_usd, None);
}

#[test]
fn codex_prefix_spans_price_writes_only_where_the_whole_request_is_priced() {
    let catalog = prices();
    let part = |details: Value| BillingPart {
        model: Some("gpt-6.1-sol".into()),
        usage: codex(json!({
            "input_tokens": 100000,
            "output_tokens": 100,
            "input_tokens_details": {"cached_tokens": 20000, "cache_write_tokens": 30000, "cache_write_tokens_details": details},
        })),
        ..make_request().parts[0].clone()
    };
    let r = codex_request();
    let (input, read) = (2.0 / 1e6, 0.1 / 1e6);
    let priced = |p: &BillingPart, r: &Request| price_part(&catalog, r, p).total_usd.is_some();
    let spans = |p: &BillingPart, r: &Request| prefix_spans(&catalog, r, p);
    let write = |tokens: f64, rate: f64| {
        Some(vec![
            (20000.0, read),
            (tokens, rate),
            (f64::INFINITY, input),
        ])
    };
    // An unsplit count takes the default 30m lifetime.
    assert_eq!(spans(&part(json!({})), &r), write(30000.0, input * 1.25));
    assert_eq!(
        spans(
            &part(json!({"ttl_30m_tokens": 30000, "ttl_12h_tokens": 0})),
            &r
        ),
        write(30000.0, input * 1.25)
    );
    let long = part(json!({"ttl_30m_tokens": 0, "ttl_12h_tokens": 30000}));
    assert_eq!(spans(&long, &r), write(30000.0, input * 2.5));
    // Two lifetimes leave their order in the prefix unknown.
    assert_eq!(
        spans(
            &part(json!({"ttl_30m_tokens": 10000, "ttl_12h_tokens": 20000})),
            &r
        ),
        None
    );
    // A split that names one lifetime leaves the other's tokens unpriced, not ordinary.
    let partial = part(json!({"ttl_30m_tokens": 10000}));
    assert!(!priced(&partial, &r));
    assert_eq!(spans(&partial, &r), None);
    // Only the Responses API takes 12h writes.
    let mut messages = codex_request();
    messages.api = Api::Messages;
    assert!(priced(&long, &r) && !priced(&long, &messages));
    assert_eq!(spans(&long, &messages), None);
}

#[test]
fn premium_tiers_on_gpt_5_5_and_earlier_are_priced_only_within_the_short_context() {
    let fixture = crate::test_support::fixture_path("prices.json");
    let mut catalog: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
    catalog["openai"]["models"]["gpt-5.5"] = json!({
        "family": "gpt",
        "release_date": "2026-04-23",
        "tool_call": true,
        "modalities": {"output": ["text"]},
        "cost": {
            "input": 5, "output": 30, "cache_read": 0.5,
            "tiers": [{"tier": {"type": "context", "size": 272000}, "input": 10, "output": 45, "cache_read": 1}],
            "context_over_200k": {"input": 10, "output": 45, "cache_read": 1},
        },
    });
    let Ok(catalog) = parse_catalog(catalog.to_string().as_bytes()) else {
        panic!("the catalog parses");
    };
    let r = codex_request();
    for (model, multiplier) in [("gpt-5.4", 2.0), ("gpt-5.5", 2.5)] {
        let at = |input: i64, tier: &str| {
            let p = BillingPart {
                model: Some(model.into()),
                tier: Some(tier.into()),
                usage: codex(json!({
                    "input_tokens": input,
                    "output_tokens": 100,
                    "cached_input_tokens": 1000,
                })),
                ..r.parts[0].clone()
            };
            price_part(&catalog, &r, &p).total_usd.map(Usd::to_f64)
        };
        for tier in ["fast", "priority"] {
            let standard = at(272000, "default").unwrap();
            let premium = at(272000, tier).unwrap();
            assert!(
                (premium - standard * multiplier).abs() < 1e-12,
                "{model} {tier}: {premium} vs {standard}"
            );
            // Above the threshold no premium rate is documented, so the price is unknown.
            assert!(at(272001, "default").is_some(), "{model}");
            assert_eq!(at(272001, tier), None, "{model} {tier}");
        }
        assert_eq!(at(1000, "ultrafast"), None, "{model}");
    }
}

/// models.dev's older `context_over_200k` field, alone, prices a long request only where the
/// provider documents the threshold it stands for; a tier that contradicts that
/// documentation leaves the request unpriced rather than trusting either.
#[test]
fn a_legacy_context_rate_applies_only_above_a_documented_threshold() {
    let fixture = crate::test_support::fixture_path("prices.json");
    let mut catalog: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
    for model in ["gpt-5.5", "gpt-4.1"] {
        catalog["openai"]["models"][model] = json!({
            "family": "gpt",
            "release_date": "2026-04-23",
            "tool_call": true,
            "modalities": {"output": ["text"]},
            "cost": {
                "input": 5, "output": 30, "cache_read": 0.5,
                "context_over_200k": {"input": 10, "output": 45, "cache_read": 1},
            },
        });
    }
    // OpenAI documents 272k for gpt-5.4, not 200k.
    catalog["openai"]["models"]["gpt-5.4"]["cost"]["tiers"] = json!([
        {"tier": {"type": "context", "size": 200000}, "input": 5, "output": 22.5, "cache_read": 0.5}
    ]);
    let Ok(catalog) = parse_catalog(catalog.to_string().as_bytes()) else {
        panic!("the catalog parses");
    };
    assert!(!catalog.untiered("openai", "gpt-5.5"));
    let r = codex_request();
    let at = |model: &str, input: i64| {
        let p = BillingPart {
            model: Some(model.into()),
            tier: Some("default".into()),
            usage: codex(json!({
                "input_tokens": input,
                "output_tokens": 0,
                "cached_input_tokens": 0,
            })),
            ..r.parts[0].clone()
        };
        price_part(&catalog, &r, &p)
    };
    let usd = |cost: Cost| cost.total_usd.map(Usd::to_f64).unwrap();
    let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(close(usd(at("gpt-5.5", 272_000)), 272_000.0 * 5.0 / 1e6));
    let long = at("gpt-5.5", 272_001);
    assert!(
        long.assumptions
            .iter()
            .any(|a| a.contains("documented 272000 input")),
        "{long:?}"
    );
    assert!(close(usd(long), 272_001.0 * 10.0 / 1e6));
    for (model, reason) in [
        (
            "gpt-4.1",
            "legacy context threshold is undocumented for this model",
        ),
        (
            "gpt-5.4",
            "catalog context threshold contradicts dated provider documentation",
        ),
    ] {
        // Even a short request: the rates cannot be chosen without the threshold.
        let cost = at(model, 1_000);
        assert_eq!(cost.total_usd, None, "{model}");
        assert!(
            cost.unknown.iter().any(|u| u == reason),
            "{model}: {cost:?}"
        );
    }
}

/// models.dev lists the legacy field beside a `tiers` entry on many OpenCode and Gemini
/// models; the tier names the threshold, so the request is priced instead of refused.
#[test]
fn a_legacy_field_beside_tiers_prices_by_the_tiers() {
    let fixture = crate::test_support::fixture_path("prices.json");
    let mut catalog: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
    catalog["openai"]["models"]["gpt-4.1"] = json!({
        "family": "gpt",
        "release_date": "2026-04-23",
        "tool_call": true,
        "modalities": {"output": ["text"]},
        "cost": {
            "input": 3, "output": 15, "cache_read": 0.3,
            "tiers": [{"tier": {"type": "context", "size": 200000}, "input": 6, "output": 22.5, "cache_read": 0.6}],
            "context_over_200k": {"input": 6, "output": 22.5, "cache_read": 0.6},
        },
    });
    let Ok(catalog) = parse_catalog(catalog.to_string().as_bytes()) else {
        panic!("the catalog parses");
    };
    let r = codex_request();
    let at = |input: i64| {
        let p = BillingPart {
            model: Some("gpt-4.1".into()),
            tier: Some("default".into()),
            usage: codex(json!({
                "input_tokens": input,
                "output_tokens": 0,
                "cached_input_tokens": 0,
            })),
            ..r.parts[0].clone()
        };
        price_part(&catalog, &r, &p)
    };
    let usd = |input: i64| at(input).total_usd.map(Usd::to_f64).unwrap();
    assert!((usd(200_000) - 200_000.0 * 3.0 / 1e6).abs() < 1e-9);
    assert!((usd(200_001) - 200_001.0 * 6.0 / 1e6).abs() < 1e-9);
    assert!(
        at(200_001)
            .assumptions
            .iter()
            .all(|a| !a.contains("legacy"))
    );
}

// GPT-6.2 fast is 2x at any context size; ultrafast is 3x until 2027-03-01 Pacific, then 6x.
#[test]
fn gpt_6_2_ultrafast_multiplier_follows_the_request_date() {
    let catalog = crate::test_support::prices_with_gpt_6_2();
    let last_promo = ULTRAFAST_LIST_FROM - 1;
    // GPT-6 Astra and GPT-6.1 Sol have no promotion: 6x on every date.
    for model in ["gpt-6-astra", "gpt-6.1-sol"] {
        for at in [0, ULTRAFAST_LIST_FROM] {
            let billed = Billed {
                model,
                input: Some(1000),
                at,
            };
            assert_eq!(premium_multiplier("ultrafast", billed), Some(6.0));
        }
    }
    for model in ["gpt-6.2-sol", "gpt-6.2-astra"] {
        let at = |input: i64, tier: &str, time: Millis| {
            let r = Request {
                time,
                ..codex_request()
            };
            let p = BillingPart {
                model: Some(model.into()),
                tier: Some(tier.into()),
                usage: codex(json!({
                    "input_tokens": input,
                    "output_tokens": 100,
                    "cached_input_tokens": 1000, "cache_write_input_tokens": 100,
                    "cache_creation_30m_input_tokens": 100,
                })),
                ..r.parts[0].clone()
            };
            let c = price_part(&catalog, &r, &p);
            assert!(c.total_usd.is_some(), "{:?}", c.unknown);
            c.total_usd.map(Usd::to_f64)
        };
        for input in [272_000, 272_001] {
            let standard = at(input, "default", 0).unwrap();
            for (tier, time, multiplier) in [
                ("fast", 0, 2.0),
                ("priority", ULTRAFAST_LIST_FROM, 2.0),
                ("ultrafast", 0, 3.0),
                ("ultrafast", last_promo, 3.0),
                ("ultrafast", ULTRAFAST_LIST_FROM, 6.0),
            ] {
                let premium = at(input, tier, time).unwrap();
                assert!(
                    (premium - standard * multiplier).abs() < 1e-12,
                    "{model} {input} {tier} {time}: {premium} vs {standard}"
                );
            }
        }
    }
    // The list-price boundary is midnight Pacific time, eight hours past UTC midnight.
    assert_eq!(
        "2027-03-01T00:00:00-08:00"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_millisecond(),
        ULTRAFAST_LIST_FROM
    );
}

fn google_catalog(provider: &str, model: &str, input: f64, output: f64, read: f64) -> Catalog {
    let mut models = serde_json::Map::new();
    models.insert(
        model.into(),
        serde_json::json!({
            "family": "gemini-flash",
            "release_date": "2026-09-02",
            "tool_call": true,
            "modalities": {"output": ["text"]},
            "cost": {"input": input, "output": output, "cache_read": read}
        }),
    );
    let mut providers = serde_json::Map::new();
    providers.insert(provider.into(), serde_json::json!({"models": models}));
    parse_catalog(serde_json::Value::Object(providers).to_string().as_bytes())
        .ok()
        .unwrap()
}

fn google_request(provider: &str, model: &str, time: Millis) -> Request {
    let mut r = make_request();
    r.harness = Harness::Antigravity;
    r.provider = Some(provider.into());
    r.api = Api::Responses;
    r.time = time;
    r.parts[0] = BillingPart {
        model: Some(model.into()),
        tier: Some("standard".into()),
        speed: None,
        usage: Usage {
            input: Some(1_000),
            output: Some(100),
            read: Some(200),
            write: Some(0),
            ..Usage::default()
        },
        ..r.parts[0].clone()
    };
    r
}

#[test]
fn google_flash_rates_follow_the_utc_transition_for_both_google_providers() {
    for provider in ["google", "google-vertex"] {
        for model in GEMINI_FLASH_PROMO_MODELS {
            let catalog = google_catalog(provider, model, 1.5, 7.5, 0.15);
            let before = price_request(
                &catalog,
                &google_request(provider, model, GEMINI_FLASH_LIST_FROM - 1),
            );
            let at = price_request(
                &catalog,
                &google_request(provider, model, GEMINI_FLASH_LIST_FROM),
            );
            assert!(
                before.total_usd.unwrap() < at.total_usd.unwrap(),
                "{provider}/{model}"
            );
            assert!(
                before
                    .assumptions
                    .iter()
                    .any(|a| a == GEMINI_FLASH_PROMOTION)
            );
            assert!(!at.assumptions.iter().any(|a| a == GEMINI_FLASH_PROMOTION));

            let early = google_request(provider, model, GEMINI_FLASH_LIST_FROM - 1);
            let late = google_request(provider, model, GEMINI_FLASH_LIST_FROM);
            let spanning = add_costs([
                &price_request(&catalog, &early),
                &price_request(&catalog, &late),
            ]);
            assert_eq!(spanning.total_usd, Some(before.known_usd + at.known_usd));
        }
    }
}

#[test]
fn dated_google_rates_never_override_an_old_or_custom_catalog() {
    let loaded = load_prices(Some(&crate::test_support::fixture_path(
        "google-dated-prices.json",
    )))
    .unwrap();
    for (model, input, output, read) in [
        ("gemini-3.8-flash", 0.75, 3.75, 0.075),
        ("gemini-3.7-flash", 1.0, 5.0, 0.1),
    ] {
        let before = price_request(
            &loaded,
            &google_request("google", model, GEMINI_FLASH_LIST_FROM - 1),
        );
        assert!(
            (before.total_usd.unwrap().to_f64()
                - (800.0 * input + 200.0 * read + 100.0 * output) / 1e6)
                .abs()
                < 1e-12
        );
        let after = price_request(
            &loaded,
            &google_request("google", model, GEMINI_FLASH_LIST_FROM),
        );
        assert_eq!(before.total_usd, after.total_usd);
    }

    for (input, output, read) in [(0.75, 3.75, 0.075), (1.0, 5.0, 0.1)] {
        let catalog = google_catalog("google", "gemini-3.8-flash", input, output, read);
        let before = price_request(
            &catalog,
            &google_request("google", "gemini-3.8-flash", GEMINI_FLASH_LIST_FROM - 1),
        );
        let after = price_request(
            &catalog,
            &google_request("google", "gemini-3.8-flash", GEMINI_FLASH_LIST_FROM),
        );
        assert_eq!(before.total_usd, after.total_usd);
        assert!(
            !before
                .assumptions
                .iter()
                .any(|a| a == GEMINI_FLASH_PROMOTION)
        );
    }

    // Google documents no dated transition for these rows, even though the catalog refresh
    // changed their current rates alongside Flash.
    for model in ["gemini-flash-latest", "gemini-2.5-pro"] {
        let catalog = google_catalog("google", model, 1.5, 7.5, 0.15);
        let before = price_request(
            &catalog,
            &google_request("google", model, GEMINI_FLASH_LIST_FROM - 1),
        );
        let after = price_request(
            &catalog,
            &google_request("google", model, GEMINI_FLASH_LIST_FROM),
        );
        assert_eq!(before.total_usd, after.total_usd, "{model}");
    }

    // The same model and rates through a non-Google provider are not covered by Google's table.
    let catalog = google_catalog("kilo", "gemini-3.8-flash", 1.5, 7.5, 0.15);
    let before = price_request(
        &catalog,
        &google_request("kilo", "gemini-3.8-flash", GEMINI_FLASH_LIST_FROM - 1),
    );
    let after = price_request(
        &catalog,
        &google_request("kilo", "gemini-3.8-flash", GEMINI_FLASH_LIST_FROM),
    );
    assert_eq!(before.total_usd, after.total_usd);
}

#[test]
fn cheapest_uses_the_dated_google_flash_rate_at_the_report_date() {
    let catalog = parse_catalog(
        &br#"{
            "google": {"models": {
                "gemini-3.8-flash": {"family":"gemini-flash","release_date":"2026-09-02","tool_call":true,"modalities":{"output":["text"]},"cost":{"input":1.5,"output":7.5,"cache_read":0.15}},
                "other": {"family":"other","release_date":"2026-09-02","tool_call":true,"modalities":{"output":["text"]},"cost":{"input":1,"output":5,"cache_read":0.1}}
            }}
        }"#[..],
    )
    .ok()
    .unwrap();
    assert_eq!(
        catalog.cheapest("google", None, GEMINI_FLASH_LIST_FROM - 1),
        Some("gemini-3.8-flash")
    );
    assert_eq!(
        catalog.cheapest("google", None, GEMINI_FLASH_LIST_FROM),
        Some("other")
    );
}

// GPT-6.3 Astra is in the bundled catalog, bills fast at 2x across context tiers, and does
// not support ultrafast.
#[test]
fn gpt_6_3_astra_prices_fast_at_2x_and_leaves_ultrafast_unpriced() {
    let catalog = load_prices(None).unwrap();
    let at = |input: i64, tier: &str| {
        let r = codex_request();
        let p = BillingPart {
            model: Some("gpt-6.3-astra".into()),
            tier: Some(tier.into()),
            usage: codex(json!({
                "input_tokens": input,
                "output_tokens": 100,
                "cached_input_tokens": 1000,
                "cache_write_input_tokens": 100,
                "cache_creation_30m_input_tokens": 100,
            })),
            ..r.parts[0].clone()
        };
        price_part(&catalog, &r, &p)
    };
    for input in [272_000, 272_001] {
        let standard = at(input, "default").total_usd.unwrap().to_f64();
        for tier in ["fast", "priority"] {
            let fast = at(input, tier);
            let total = fast.total_usd.unwrap().to_f64();
            assert!(
                (total - standard * 2.0).abs() < 1e-12,
                "{input} {tier}: {total} vs {standard}"
            );
        }
        let ultra = at(input, "ultrafast");
        assert!(ultra.total_usd.is_none());
        assert!(
            ultra
                .unknown
                .iter()
                .any(|u| u == "premium tier lacks verified model/context rates"),
            "{:?}",
            ultra.unknown
        );
    }
    assert!(
        at(272_001, "default").total_usd.unwrap().to_f64()
            > at(272_000, "default").total_usd.unwrap().to_f64()
    );
}

// Plain GPT-5.6 alias has verified fast rates without substituting catalog model prices.
#[test]
fn plain_gpt_5_6_alias_has_verified_fast_rates_without_substituting_catalog_prices() {
    let mut c = prices();
    let r = codex_request();
    let p = BillingPart {
        model: Some("gpt-5.6".into()),
        usage: crate::reader::usage(
            &serde_json::json!({
                "input_tokens": 300000,
                "output_tokens": 100,
                "cached_input_tokens": 200000,
                "cache_write_input_tokens": 0,
            }),
            Harness::Codex,
        )
        .unwrap(),
        tier: Some("default".into()),
        speed: None,
        ..r.parts[0].clone()
    };
    let standard = price_part(&c, &r, &p).total_usd.unwrap().to_f64();
    assert!(standard > 0.0);
    let fast = BillingPart {
        tier: Some("fast".into()),
        ..p
    };
    assert_eq!(
        price_part(&c, &r, &fast).total_usd.map(Usd::to_f64),
        Some(standard * 2.0)
    );
    c.remove_model("openai", "gpt-5.6");
    assert_eq!(price_part(&c, &r, &fast).total_usd, None);
}

#[test]
fn the_cheapest_model_is_the_newest_agentic_model_of_the_cheapest_family() {
    let model = |family: &str, release: &str, output: f64, extra: &str| {
        format!(
            r#"{{"family":"{family}","release_date":"{release}","tool_call":true,"modalities":{{"output":["text"]}},"cost":{{"input":1,"output":{output},"cache_read":0.1}}{extra}}}"#
        )
    };
    let catalog = parse_catalog(
        format!(
            r#"{{"p":{{"models":{{"small-old":{},"small-new":{},"big":{},"retired":{},"image":{},"unpriced":{}}}}}}}"#,
            model("small", "2026-01-01", 1.0, ""),
            model("small", "2026-06-01", 2.0, ""),
            model("big", "2026-06-01", 5.0, ""),
            model("retired", "2026-06-01", 0.5, r#","status":"deprecated""#),
            r#"{"family":"image","release_date":"2026-06-01","tool_call":true,"modalities":{"output":["image"]},"cost":{"input":1,"output":0.1,"cache_read":0.1}}"#,
            r#"{"family":"unpriced","release_date":"2026-06-01","tool_call":true,"modalities":{"output":["text"]},"cost":{"input":1,"output":0.1}}"#,
        )
        .as_bytes(),
    )
    .ok()
    .unwrap();
    // The older, cheaper model of a family is no longer current.
    assert_eq!(catalog.cheapest("p", None, Millis::MAX), Some("small-new"));
    assert_eq!(catalog.cheapest("other", None, Millis::MAX), None);
    // Only the models named compete, each family's newest of them.
    assert_eq!(
        catalog.cheapest("p", Some(&["small-old", "big"]), Millis::MAX),
        Some("small-old")
    );
    assert_eq!(catalog.cheapest("p", Some(&["missing"]), Millis::MAX), None);
    let fixture = crate::test_support::prices();
    assert_eq!(
        fixture.cheapest("anthropic", None, Millis::MAX),
        Some("claude-haiku-5-5")
    );
    assert_eq!(
        fixture.cheapest("openai", None, Millis::MAX),
        Some("gpt-6.1-sol")
    );
}

/// A `-healthcare` SKU never stands in for the base model it copies, however new it is, and
/// competes like any model when that base can't be picked.
#[test]
fn a_healthcare_variant_never_beats_its_base_model() {
    let model = |family: &str, release: &str, output: f64| {
        format!(
            r#"{{"family":"{family}","release_date":"{release}","tool_call":true,"modalities":{{"output":["text"]}},"cost":{{"input":1,"output":{output},"cache_read":0.1}}}}"#
        )
    };
    let catalog = parse_catalog(
        format!(
            r#"{{"p":{{"models":{{"small":{},"small-healthcare":{},"big":{}}}}},"alone":{{"models":{{"small-healthcare":{},"big":{}}}}},"unrelated":{{"models":{{"small":{},"small-healthcare":{}}}}}}}"#,
            model("small", "2026-01-01", 1.0),
            model("small", "2026-06-01", 1.0),
            model("big", "2026-06-01", 5.0),
            model("small", "2026-06-01", 1.0),
            model("big", "2026-06-01", 5.0),
            model("small", "2026-01-01", 2.0),
            model("other", "2026-06-01", 1.0),
        )
        .as_bytes(),
    )
    .ok()
    .unwrap();
    assert_eq!(catalog.cheapest("p", None, Millis::MAX), Some("small"));
    assert_eq!(
        catalog.cheapest("p", Some(&["small-healthcare", "big"]), Millis::MAX),
        Some("small-healthcare")
    );
    assert_eq!(
        catalog.cheapest("alone", None, Millis::MAX),
        Some("small-healthcare")
    );
    assert_eq!(
        catalog.cheapest("unrelated", None, Millis::MAX),
        Some("small-healthcare")
    );

    let bundled = load_prices(None).unwrap();
    assert_eq!(
        bundled.cheapest("openai", None, Millis::MAX),
        Some("gpt-6-luna")
    );
    // A version number is no variant suffix: 5.5 still replaces 5.
    assert_eq!(
        bundled.cheapest(
            "anthropic",
            Some(&["claude-opus-5", "claude-opus-5-5"]),
            Millis::MAX
        ),
        Some("claude-opus-5-5")
    );
}

/// Each unpriced branch names a code beside its prose, keeping catalog and rule gaps apart
/// from what the transcript left out.
#[test]
fn unpriced_requests_name_a_code_for_each_gap() {
    let catalog = prices();
    let codes = |r: &Request| -> Vec<Code> {
        let cost = price_request(&catalog, r);
        assert_eq!(cost.total_usd, None, "{cost:?}");
        let codes: IndexSet<Code> = cost.unknown.iter().map(|u| u.code().unwrap()).collect();
        codes.into_iter().collect()
    };
    let base = make_request();
    assert_eq!(
        price_request(&catalog, &base).unknown,
        Vec::<Unknown>::new()
    );
    let mut unlisted = base.clone();
    unlisted.parts[0].model = Some("claude-unlisted".into());
    assert_eq!(codes(&unlisted), [Code::MissingCatalogRate]);
    let mut nameless = base.clone();
    nameless.parts[0].model = None;
    assert_eq!(codes(&nameless), [Code::UnknownModelProvider]);
    let mut unattributed = base.clone();
    unattributed.provider = None;
    assert_eq!(codes(&unattributed), [Code::UnknownModelProvider]);
    // Claude Code zeroing both write lifetimes under a nonzero total leaves only the split
    // unknown; writes it never recorded leave the usage unknown.
    let mut unsplit = base.clone();
    (
        unsplit.parts[0].usage.write5m,
        unsplit.parts[0].usage.write1h,
    ) = (None, None);
    assert_eq!(codes(&unsplit), [Code::UnknownCacheLifetime]);
    let mut unwritten = unsplit.clone();
    unwritten.parts[0].usage.write = None;
    assert_eq!(codes(&unwritten), [Code::MissingUsage]);
    let mut cumulative = base.clone();
    cumulative.issues.push(super::NO_REQUEST_DELTA.into());
    assert_eq!(codes(&cumulative), [Code::UnverifiedCumulativeDelta]);
    let mut uncovered = base.clone();
    uncovered.server_tools = None;
    assert_eq!(codes(&uncovered), [Code::MissingServerToolCoverage]);
    let mut speed = base.clone();
    speed.parts[0].speed = Some("warp".into());
    assert_eq!(codes(&speed), [Code::UnsupportedSpeed]);
    let mut summary = base;
    summary.parts[0].kind = PartKind::Unknown;
    assert_eq!(codes(&summary), [Code::UnknownIterationKind]);
}

/// A charge whose count the transcript lacks is missing usage; one whose rate the catalog
/// lacks is a catalog gap.
#[test]
fn a_charge_tells_missing_usage_from_a_missing_rate() {
    let catalog = prices();
    let mut r = make_request();
    r.harness = Harness::OpenCode;
    r.provider = Some("opencode".into());
    // The catalog lists no cache rates for it.
    r.parts[0].model = Some("zen-plain".into());
    r.parts[0].usage = claude_usage(ClaudeUsage {
        read: 100,
        write: 0,
        ..ClaudeUsage::default()
    });
    let unknown = |r: &Request| {
        let cost = price_request(&catalog, r);
        assert_eq!(cost.total_usd, None);
        cost.unknown
    };
    let price = |code, reason: &str| Unknown::Price {
        code,
        reason: reason.into(),
    };
    assert_eq!(
        unknown(&r),
        [price(Code::MissingCatalogRate, "cache read rate unknown")]
    );
    r.parts[0].usage.read = None;
    assert_eq!(
        unknown(&r),
        [
            price(Code::MissingUsage, "cache reads unrecorded"),
            price(Code::MissingUsage, "ordinary input unrecorded"),
        ]
    );
}

/// A revision follows the rates and the rules that apply them, never where or when the
/// catalog was read, and no map's order.
#[test]
fn catalog_revision_follows_rates_and_rules() {
    let catalog = prices();
    let revision = catalog.revision();
    assert_eq!(revision.len(), 16);
    assert_eq!(prices().revision(), revision);
    let moved = Catalog {
        source: "elsewhere".into(),
        fetched_at: None,
        ..catalog.clone()
    };
    assert_eq!(moved.revision(), revision);
    let mut fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(crate::test_support::fixture_path("prices.json")).unwrap(),
    )
    .unwrap();
    fixture["anthropic"]["models"]["claude-opus-5-5"]["cost"]["output"] = json!(21);
    let Ok(repriced) = parse_catalog(fixture.to_string().as_bytes()) else {
        panic!("the catalog parses");
    };
    assert_ne!(repriced.revision(), revision);
    assert_ne!(
        catalog.revision_under("0000000000000000", BUNDLED_PROVIDERS),
        revision
    );
    let bundled = Catalog {
        bundled: true,
        ..catalog.clone()
    };
    assert_ne!(bundled.revision(), revision);
}

/// A model the catalog lacks still reports the transcript's own gaps, such as a gateway's
/// zeroed write lifetimes, since a catalog that prices the model leaves them unknown.
#[test]
fn a_missing_rate_still_reports_an_unknown_write_split() {
    let catalog = prices();
    let mut r = make_request();
    r.parts[0].model = Some("claude-unlisted".into());
    (r.parts[0].usage.write5m, r.parts[0].usage.write1h) = (None, None);
    let components = price_components(&catalog, &r, &r.parts[0]);
    let codes =
        |cost: &Cost| -> Vec<Code> { cost.unknown.iter().filter_map(Unknown::code).collect() };
    assert_eq!(
        components.cache.unknown,
        [
            Unknown::Price {
                code: Code::MissingCatalogRate,
                reason: "exact model/provider has no public catalog price".into(),
            },
            Unknown::Price {
                code: Code::UnknownCacheLifetime,
                reason: "5m write split unknown".into(),
            },
            Unknown::Price {
                code: Code::UnknownCacheLifetime,
                reason: "1h write split unknown".into(),
            },
        ]
    );
    // The output count is recorded, so only the rate is missing there.
    assert_eq!(codes(&components.output), [Code::MissingCatalogRate]);
    assert_eq!(components.cache.known_usd, Usd::ZERO);
    // A request with no usage at all reports only that.
    r.parts[0].usage = Usage::default();
    let unrecorded = price_components(&catalog, &r, &r.parts[0]);
    assert_eq!(codes(&unrecorded.cache), [Code::MissingUsage]);
}

/// Recorded write lifetimes keep their charge when the write total is missing; only the
/// ordinary input, which needs the total, is unrecorded.
#[test]
fn known_write_lifetimes_are_charged_without_a_total() {
    let catalog = prices();
    let base = make_request();
    let priced = price_components(&catalog, &base, &base.parts[0]);
    assert!(priced.cache.known_usd > Usd::ZERO);
    let mut r = base.clone();
    r.parts[0].usage.write = None;
    let components = price_components(&catalog, &r, &r.parts[0]);
    assert_eq!(components.cache.total_usd, Some(priced.cache.known_usd));
    assert_eq!(
        components.ordinary.unknown,
        [Unknown::Price {
            code: Code::MissingUsage,
            reason: ORDINARY.into(),
        }]
    );
    // A lifetime missing beside a missing total stays unrecorded, not charged as zero.
    r.parts[0].usage.write1h = None;
    let components = price_components(&catalog, &r, &r.parts[0]);
    assert_eq!(components.cache.known_usd, priced.cache.known_usd);
    assert_eq!(
        components.cache.unknown,
        [Unknown::Price {
            code: Code::MissingUsage,
            reason: "cache writes unrecorded".into(),
        }]
    );
}

/// A `--prices-file` catalog's revision follows the bundled provider list, which decides
/// whether a Codex provider it lacks is priced as OpenAI; the bundled catalog's does not.
#[test]
fn file_catalog_revision_follows_the_bundled_providers() {
    let rules = crate::build_info::PRICING_RULES;
    let known = ["anthropic"];
    let more = ["anthropic", "proxy"];
    let file = prices();
    assert!(!file.bundled);
    assert_ne!(
        file.revision_under(rules, &known),
        file.revision_under(rules, &more)
    );
    let bundled = Catalog {
        bundled: true,
        ..file
    };
    assert_eq!(
        bundled.revision_under(rules, &known),
        bundled.revision_under(rules, &more)
    );
}

/// What `build.rs` encoded is the checked-in JSON, bit for bit, and so is its revision.
#[test]
fn the_bundled_snapshot_is_the_checked_in_json() {
    let bundled = load_prices(None).unwrap();
    let Ok(json) = parse_catalog(include_bytes!("models.json").as_slice()) else {
        panic!("models.json parses");
    };
    let json = Catalog {
        fetched_at: Some(include_str!("fetched").trim().to_string()),
        bundled: true,
        ..json
    };
    assert_eq!(bundled.models, json.models);
    assert_eq!(bundled.source, json.source);
    assert_eq!(bundled.fetched_at, json.fetched_at);
    let hashed = json.revision_under(crate::build_info::PRICING_RULES, BUNDLED_PROVIDERS);
    assert_eq!(BUNDLED_REVISION, hashed);
    assert_eq!(bundled.revision(), hashed);
    assert_eq!(json.revision(), hashed);
    // An `--ssh` destination, which prices from the catalog it receives, names it alike.
    let sent = serde_json::to_vec(&bundled).unwrap();
    let received: Catalog = serde_json::from_slice(&sent).unwrap();
    assert_eq!(received.models, bundled.models);
    assert!(!received.snapshot);
    assert_eq!(received.revision(), hashed);
}

/// Only the unedited snapshot takes the revision `build.rs` computed.
#[test]
fn an_edited_bundled_catalog_has_its_own_revision() {
    let mut edited = load_prices(None).unwrap();
    let file = Catalog {
        bundled: false,
        ..edited.clone()
    };
    assert_ne!(file.revision(), BUNDLED_REVISION);
    edited.remove_model("anthropic", "claude-opus-5-5");
    assert_ne!(edited.revision(), BUNDLED_REVISION);
}

/// Damaged embedded prices fail the run rather than pricing from part of a catalog.
#[test]
fn a_corrupt_bundled_snapshot_is_an_error() {
    assert!(decode_bundled(BUNDLED).is_ok());
    let mut flipped = BUNDLED.to_vec();
    flipped[BUNDLED.len() / 2] ^= 1;
    let encoded = zstd::decode_all(BUNDLED).unwrap();
    let trailing = zstd::encode_all([&encoded[..], &[0]].concat().as_slice(), 1).unwrap();
    let short = zstd::encode_all(&encoded[..encoded.len() - 1], 1).unwrap();
    let truncated = &BUNDLED[..BUNDLED.len() - 1];
    for bytes in [&[][..], b"{}", truncated, &flipped, &trailing, &short] {
        let error = decode_bundled(bytes).unwrap_err();
        assert_eq!(error.to_string(), "the bundled price catalog is corrupt");
    }
}

/// A provider counts only with a model, and IDs that aren't labels are skipped, so the
/// provider list holds exactly the catalog's keys.
#[test]
fn a_catalog_keeps_only_labeled_providers_with_labeled_models() {
    let json = r#"{
        "zeta": {"extra": [1, true, null, {"nested": "a\"b\\c"}], "models": {"m-1": {"cost": {"input": 1.5e-2}}}},
        "empty": {"models": {}},
        "blank_model": {"models": {"": {"cost": {"input": 1}}, "bad space": {}}},
        "bad space": {"models": {"ok": {}}},
        "alpha\u002d1": {"models": {"ok": {}}}
    }"#;
    let Ok(catalog) = parse_catalog(json.as_bytes()) else {
        panic!("the catalog parses");
    };
    let mut providers: Vec<_> = catalog.models.keys().collect();
    providers.sort();
    assert_eq!(providers, ["alpha-1", "zeta"]);
}
