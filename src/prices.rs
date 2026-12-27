//! Public API prices from the models.dev catalog, and the rules that apply them to requests.

use crate::collections::{HashMap, IndexSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{
    Api, BillingPart, Cost, Estimate, Harness, Margin, Millis, PartKind, Pricing, Request,
    RequestMeta, Text, TierScenario, Unknown, UnpricedCode as Code, Usd,
};
use crate::safe::{ScanError, iso, label, object, truthy};

const PRICE_URL: &str = "https://models.dev/api.json";

/// Dated provider rules used to interpret catalog fields.
pub const PRICE_SOURCES: [&str; 9] = [
    "https://developers.openai.com/api/docs/guides/prompt-caching (2026-11-07)",
    "https://developers.openai.com/api/docs/pricing (2026-11-07)",
    "https://platform.claude.com/docs/en/about-claude/pricing (2026-11-07)",
    "https://developers.openai.com/api/reference/python/resources/responses (2026-11-08)",
    "https://developers.openai.com/api/docs/guides/fast-mode (2026-11-08)",
    "https://learn.chatgpt.com/docs/agent-configuration/speed (2026-11-08)",
    "https://learn.chatgpt.com/docs/config-file/config-reference (2026-11-08)",
    "https://ai.google.dev/gemini-api/docs/pricing (2026-12-26)",
    "https://cloud.google.com/vertex-ai/generative-ai/pricing (2026-12-26)",
];

/// Why a conditional tier estimate cannot decide a cost comparison.
pub const TIER_SENSITIVITY: &str = "effective service tier is absent or conflicting; project defaults and served tiers can differ from requests; tier sensitivity has no verified bounds, so affected cost-based recommendations are withheld";

/// Why a tierless Claude message or compaction iteration is priced at standard.
pub(crate) const STANDARD_ITERATION: &str = "this iteration records no service tier; priced at standard because the request is priced as Anthropic's API and nothing on it shows Priority Tier";
/// Why an advisor call is priced at standard when no executor iteration records a tier.
const STANDARD_ADVISOR_UNRECORDED: &str = "no executor iteration records a service tier; its advisor call is priced at standard because the request is priced as Anthropic's API and nothing on it shows Priority Tier, which a commitment on the advisor model alone would change";
/// Why an advisor call is priced at its executors' recorded standard tier.
const STANDARD_ADVISOR: &str = "an advisor call records no service tier; priced at its executor's standard tier, which a Priority Tier commitment on the advisor model alone would change";

/// What a card says when some charge it replays records no service tier and is priced at
/// standard.
pub const STANDARD_ASSUMED: &str = "some Claude charges record no service tier and are priced at standard, since nothing on their requests shows Priority Tier";

/// Whether `cost` prices a Claude charge that records no service tier at standard.
pub fn standard_assumed(cost: &Cost) -> bool {
    cost.assumptions.iter().any(|s| {
        [
            STANDARD_ITERATION,
            STANDARD_ADVISOR_UNRECORDED,
            STANDARD_ADVISOR,
        ]
        .contains(&s.as_str())
    })
}

/// Why a cost comparison priced at an assumed tier still decides: every priced session moved
/// the same way.
pub const TIER_SIGNS: &str = "effective service tier is absent or conflicting, so dollars are priced at an assumed tier; each session's saving at an assumed tier, apart wherever one tier would scale its charges differently, such as on another model or assumed tier, and the saving at recorded tiers, went the same way, and a service tier multiplies all of a request's token rates by one positive factor, so no tier could reverse the verdict, assuming one tier bills every request of a session in both replays";

/// What a part priced at an assumed tier scales with when another tier bills it: the
/// documented default, fast and ultrafast rates relative to the assumed one's, or, where one
/// is unknown, its model, its assumed tier and which side of the model's context threshold
/// its input falls on.
/// Parts that share one scale alike under any tier.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TierScale {
    /// Each tier's rate per thousand of the assumed tier's.
    ratios: Option<[u64; 3]>,
    model: Option<Text>,
    assumed: Option<Text>,
    long: bool,
}

/// The scale of a part priced at an assumed tier; None for a recorded tier or an unpriced part.
pub fn tier_scale(catalog: &Catalog, r: &Request, p: &BillingPart) -> Option<TierScale> {
    if !conditional_tier(r, p) {
        return None;
    }
    let assumed = service_tier(catalog, r, p).ok()?;
    let model = p.model.as_deref().or(r.model.as_deref()).unwrap_or("");
    let input = p.usage.input;
    let rate = |tier: &str| match tier {
        "default" | "standard" => Some(1.0),
        tier => premium_multiplier(
            tier,
            Billed {
                model,
                input,
                at: r.time,
            },
        ),
    };
    let ratios = rate(assumed).and_then(|base| {
        let tiers = [rate("default")?, rate("fast")?, rate("ultrafast")?];
        Some(tiers.map(|m| (m / base * 1000.0).round() as u64))
    });
    if ratios.is_some() {
        return Some(TierScale {
            ratios,
            model: None,
            assumed: None,
            long: false,
        });
    }
    let limit = catalog
        .billing_provider(r)
        .and_then(|provider| threshold(provider, model));
    Some(TierScale {
        ratios,
        model: Some(model.into()),
        assumed: Some(tier_name(assumed).into()),
        long: input.zip(limit).is_some_and(|(input, limit)| input > limit),
    })
}

/// Whether this Codex part lacks consistent effective-tier evidence.
pub fn conditional_tier(r: &Request, p: &BillingPart) -> bool {
    r.harness == Harness::Codex
        && (p.tier.is_none()
            || r.issues
                .iter()
                .any(|s| &**s == "conflicting effective service tiers"))
}

/// Whether this cost depends on unresolved Codex service-tier evidence.
pub fn tier_sensitive(cost: &Cost) -> bool {
    cost.assumptions.iter().any(|s| s == TIER_SENSITIVITY)
}

/// Normalize documented names for the same pricing tier.
pub(crate) fn tier_name(tier: &str) -> &str {
    match tier {
        "standard" => "default",
        "priority" => "fast",
        other => other,
    }
}

/// The executor's parts are messages, or summary parts for a standalone summary.
fn executor_parts(r: &Request) -> impl Iterator<Item = &BillingPart> {
    let has_messages = r.parts.iter().any(|e| e.kind == PartKind::Message);
    r.parts.iter().filter(move |e| {
        if has_messages {
            e.kind == PartKind::Message
        } else {
            e.kind.is_compaction()
        }
    })
}

fn executor_tiers(r: &Request) -> impl Iterator<Item = Option<&str>> {
    executor_parts(r).map(|p| p.tier.as_deref().map(tier_name))
}

fn nonstandard_tier<'a>(parts: impl Iterator<Item = &'a BillingPart>) -> Option<&'a Text> {
    parts
        .filter_map(|p| p.tier.as_ref())
        .find(|t| tier_name(t) != "default")
}

fn standard_request(r: &Request) -> bool {
    r.provider.as_deref() == Some("anthropic") && nonstandard_tier(r.parts.iter()).is_none()
}

/// Billing metadata an unmatched Claude compaction can borrow from its preceding reply.
pub(crate) fn claude_proxy_pricing(r: &Request) -> Pricing {
    let executor = || r.parts.iter().filter(|p| p.kind != PartKind::Advisor);
    let tier = nonstandard_tier(executor())
        .or_else(|| r.reply_tier.as_ref().filter(|t| tier_name(t) != "default"))
        .or_else(|| executor().find_map(|p| p.tier.as_ref()))
        .or(r.reply_tier.as_ref())
        // A tierless executor cannot establish Standard if the reply shows another tier.
        .or_else(|| nonstandard_tier(r.parts.iter()));
    let speed = executor()
        .filter_map(|p| p.speed.as_ref())
        .min_by_key(|s| match s.as_ref() {
            "standard" => 2,
            "fast" => 1,
            _ => 0,
        });
    Pricing {
        model: r.model.clone().or_else(|| {
            executor_parts(r)
                .filter(|p| !p.kind.is_unknown())
                .find_map(|p| p.model.clone())
        }),
        provider: r.provider.clone(),
        tier: tier.cloned(),
        speed: speed.cloned(),
        geo: executor().find_map(|p| p.geo.clone()),
    }
}

/// Whether `p` records no service tier yet prices at an assumed one: a Codex scenario tier, or
/// standard for a Claude part on a request that shows no other tier.
pub(crate) fn assumed_tier(catalog: &Catalog, r: &Request, p: &BillingPart) -> bool {
    p.tier.is_none() && service_tier(catalog, r, p).is_ok()
}

/// Carry onto the tierless executor parts a replay keeps any other tier that a part it drops
/// from `original` records, such as an idle summary's Priority, so they don't fall back to
/// standard. An advisor call keeps resolving from its executors, as it did on `original`.
pub(crate) fn keep_tier_evidence(original: &Request, kept: &mut [BillingPart]) {
    if let Some(tier) = nonstandard_tier(original.parts.iter()) {
        for p in kept
            .iter_mut()
            .filter(|p| p.tier.is_none() && p.kind != PartKind::Advisor)
        {
            p.tier = Some(tier.clone());
        }
    }
}

/// Choose a pricing scenario without promoting requested controls into billing evidence.
fn service_tier<'a>(catalog: &Catalog, r: &'a Request, p: &'a BillingPart) -> Result<&'a str, Gap> {
    let unsupported = |reason| Gap(Code::UnsupportedServiceTier, reason);
    if r.issues
        .iter()
        .any(|s| &**s == "conflicting effective service tiers")
    {
        return Err(unsupported("conflicting effective service tiers"));
    }
    if let Some(tier) = p.tier.as_deref() {
        return Ok(tier);
    }
    // An advisor call records no tier of its own, and Priority Tier needs a commitment on
    // each model, so the call takes its executor's: standard when every executor iteration
    // records standard, barring a commitment on the advisor model alone. Otherwise, as for a
    // message or compaction iteration that records no tier, such as through some gateways,
    // a tierless part is standard only when its request is priced as Anthropic's API and no
    // part of it, a compaction one included, shows another tier.
    if p.kind == PartKind::Advisor {
        let mut executors = executor_tiers(r).peekable();
        let standard = executors.peek().is_some()
            && (executor_tiers(r).all(|t| t == Some("default")) || standard_request(r));
        return if standard {
            Ok("standard")
        } else {
            Err(unsupported(
                "an advisor call's service tier is not recorded",
            ))
        };
    }
    if r.harness == Harness::Claude
        && matches!(p.kind, PartKind::Message | PartKind::Compaction)
        && standard_request(r)
    {
        return Ok("standard");
    }
    if r.harness != Harness::Codex
        || catalog.billing_provider(r) != Some("openai")
        || r.api != Api::Responses
    {
        return Err(unsupported("effective service tier is not recorded"));
    }
    if r.issues
        .iter()
        .any(|s| &**s == "conflicting requested service tiers")
    {
        return Err(unsupported("conflicting requested service tiers"));
    }
    if p.speed.is_some() {
        return Err(Gap(
            Code::UnsupportedSpeed,
            "recorded response speed without an effective service tier is unsupported",
        ));
    }
    if p.geo.as_deref().is_some_and(|geo| geo != "global") {
        return Err(Gap(Code::UnsupportedRegion, "regional rate is unsupported"));
    }
    let requested = r.requested_speed.as_ref();
    let tier = requested.and_then(|s| s.tier.as_deref());
    let speed = requested.and_then(|s| s.speed.as_deref());
    if let (Some(tier), Some(speed)) = (tier, speed)
        && tier != "auto"
        && tier_name(tier) != tier_name(speed)
    {
        return Err(unsupported(
            "contradictory requested service tier and speed",
        ));
    }
    Ok(match tier.filter(|t| *t != "auto").or(speed) {
        None | Some("auto") => "default",
        Some(tier) => tier,
    })
}

/// Dollars per million tokens; absent rates stay unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Rates {
    input: Option<f64>,
    output: Option<f64>,
    read: Option<f64>,
    write: Option<f64>,
}

/// Midnight UTC on the date Google's introductory Gemini Flash rates end.
pub(crate) const GEMINI_FLASH_LIST_FROM: Millis = 1_798_761_600_000;

/// Flash models whose Google and Google Cloud tables publish the same dated rates.
const GEMINI_FLASH_PROMO_MODELS: &[&str] =
    &["gemini-3.6-flash", "gemini-3.7-flash", "gemini-3.8-flash"];

const GEMINI_FLASH_LIST_RATES: Rates = Rates {
    input: Some(1.5),
    output: Some(7.5),
    read: Some(0.15),
    write: None,
};

const GEMINI_FLASH_PROMO_RATES: Rates = Rates {
    input: Some(0.75),
    output: Some(3.75),
    read: Some(0.075),
    write: None,
};

/// The verified dated rate for a Google Flash model, when this catalog entry is the known
/// post-transition row. A custom or older `--prices-file` keeps its own rates.
fn gemini_flash_rates(
    provider: &str,
    model: &str,
    price: &ModelPrice,
    at: Millis,
) -> Option<Rates> {
    (matches!(provider, "google" | "google-vertex")
        && GEMINI_FLASH_PROMO_MODELS.contains(&model)
        && price.tiers.is_empty()
        && price.legacy.is_none()
        && price.base == GEMINI_FLASH_LIST_RATES
        && at < GEMINI_FLASH_LIST_FROM)
        .then_some(GEMINI_FLASH_PROMO_RATES)
}

/// Rates a catalog row supplies at `at`, including verified dated Google Flash rates.
fn rates_at(provider: &str, model: &str, price: &ModelPrice, at: Millis) -> Rates {
    gemini_flash_rates(provider, model, price, at).unwrap_or(price.base)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Tier {
    size: f64,
    rates: Rates,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ModelPrice {
    base: Rates,
    tiers: Vec<Tier>,
    legacy: Option<Rates>,
    invalid: bool,
    /// The catalog's model family, such as `claude-haiku`.
    family: Option<String>,
    /// The ISO release date, which orders a family's models.
    release: Option<String>,
    /// Not deprecated, replies in text and calls tools, so it could run an agent.
    agentic: bool,
    /// The context window in tokens, which an Antigravity percentage threshold resolves
    /// against.
    #[serde(default)]
    context: Option<u64>,
}

/// Catalog stores only numeric pricing metadata, keyed by exact provider and model.
///
/// SSH destinations receive it whole, so every host is priced from one catalog.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    models: HashMap<String, HashMap<String, ModelPrice>>,
    pub source: String,
    pub fetched_at: Option<String>,
    /// From the snapshot this build bundles, rather than a `--prices-file`.
    pub bundled: bool,
}

impl Catalog {
    /// The provider whose public prices and rules bill `r`: OpenAI's for a Codex provider
    /// that neither this catalog nor models.dev lists, such as a custom OpenAI-compatible
    /// proxy, otherwise the recorded one.
    pub(crate) fn billing_provider<'r>(&self, r: &'r Request) -> Option<&'r str> {
        let provider = r.provider.as_deref().filter(|s| !s.is_empty())?;
        Some(if self.custom(r.harness, provider) {
            "openai"
        } else {
            provider
        })
    }

    /// Whether `provider` is a Codex provider models.dev doesn't know, which Codex can only
    /// reach as an OpenAI-compatible endpoint. Checking the bundled list too keeps a trimmed
    /// `--prices-file` from recasting a known provider, such as `azure`, as OpenAI. Codex's
    /// built-in `ollama` provider runs open models locally, which no API bills.
    fn custom(&self, harness: Harness, provider: &str) -> bool {
        harness == Harness::Codex
            && provider != "ollama"
            && !self.models.contains_key(provider)
            && (self.bundled || bundled_providers().binary_search(&provider).is_err())
    }

    fn model(&self, provider: &str, model: &str) -> Option<&ModelPrice> {
        let models = self.models.get(provider)?;
        models.get(model).or_else(|| {
            // Claude Code records the public model ID without the deployment suffix, while
            // Google Cloud's Agent Platform catalog names the same row with `@default` or a
            // dated deployment suffix. Prefer the default row and otherwise use the newest
            // dated row so raw transcript IDs remain priceable without changing their identity.
            if provider != "google-vertex-anthropic" {
                return None;
            }
            if let Some((base, date)) = dated_google_model(model) {
                let dated = format!("{base}@{date}");
                if let Some(price) = models.get(&dated) {
                    return Some(price);
                }
                let default = format!("{base}@default");
                return models.get(&default);
            }
            let default = format!("{model}@default");
            models.get(&default).or_else(|| {
                let prefix = format!("{model}@");
                models
                    .iter()
                    .filter(|(id, _)| id.starts_with(&prefix))
                    .max_by(|(left, _), (right, _)| left.cmp(right))
                    .map(|(_, price)| price)
            })
        })
    }

    /// The model family ID used by pricing rules for a Google Agent Platform row.
    /// Deployment suffixes identify the catalog row, but do not change its speed or region rules.
    fn pricing_model<'a>(&self, provider: &str, model: &'a str) -> &'a str {
        if provider != "google-vertex-anthropic" {
            return model;
        }
        let model = model.split('@').next().unwrap_or(model);
        dated_google_model(model).map_or(model, |(base, _)| base)
    }

    /// Sixteen hex digits that change with this catalog's model entries, whether it is the
    /// bundled one, and the pricing rules this build applies them with, but not with where it
    /// was read from or when; an SSH destination priced from it reports the same.
    pub fn revision(&self) -> String {
        self.revision_under(crate::build_info::PRICING_RULES, bundled_providers())
    }

    /// [`Catalog::revision`] under the pricing rules whose digest is `rules`, with `known` as
    /// the bundled snapshot's providers, which decide [`Catalog::custom`] for a file catalog.
    fn revision_under(&self, rules: &str, known: &[&str]) -> String {
        use sha2::{Digest, Sha256};
        use std::collections::BTreeMap;
        let models: BTreeMap<&str, BTreeMap<&str, &ModelPrice>> = self
            .models
            .iter()
            .map(|(provider, models)| {
                let models = models.iter().map(|(m, price)| (m.as_str(), price));
                (provider.as_str(), models.collect())
            })
            .collect();
        // A bundled catalog is its own provider list.
        let known: Option<std::collections::BTreeSet<&str>> =
            (!self.bundled).then(|| known.iter().copied().collect());
        let mut hash = Sha256::new();
        // The rules digest and flag have fixed lengths and the JSON delimits itself, so no
        // field can shift into another.
        hash.update(rules);
        hash.update([u8::from(self.bundled)]);
        hash.update(serde_json::to_vec(&(known, models)).expect("prices serialize"));
        crate::safe::hex(&hash.finalize()[..8])
    }

    /// An exact provider/model's context window in tokens, when the catalog gives one.
    pub fn context(&self, provider: &str, model: &str) -> Option<u64> {
        self.model(provider, model)?.context
    }

    /// The ascending input-token sizes above which an exact provider/model uses a higher context tier.
    pub fn tier_sizes(&self, provider: &str, model: &str) -> impl Iterator<Item = f64> + '_ {
        self.model(provider, model)
            .into_iter()
            .flat_map(|m| m.tiers.iter().map(|t| t.size))
    }

    /// Whether an exact provider/model has known pricing with no context tiers.
    pub(crate) fn untiered(&self, provider: &str, model: &str) -> bool {
        self.model(provider, model).is_some_and(|m| {
            !m.invalid && m.base.input.is_some() && m.tiers.is_empty() && m.legacy.is_none()
        })
    }

    /// The provider's cheapest current model that can run an agent, of those `among` names
    /// when given: of the newest non-deprecated, tool-calling text model in each family, the
    /// one with the lowest output then input rate at `at`. A `-healthcare` SKU, often released
    /// after the base model it copies, is skipped when that base can be picked.
    pub fn cheapest(&self, provider: &str, among: Option<&[&str]>, at: Millis) -> Option<&str> {
        let models = self.models.get(provider)?;
        let eligible = |name: &str, price: &ModelPrice| {
            let rates = rates_at(provider, name, price, at);
            among.is_none_or(|ids| ids.contains(&name))
                && price.agentic
                && !price.invalid
                && rates.input.is_some()
                && rates.output.is_some()
                && rates.read.is_some()
        };
        let mut newest: HashMap<&str, (&String, &ModelPrice, Rates)> = HashMap::default();
        for (name, price) in models {
            let variant = name.strip_suffix("-healthcare").is_some_and(|base| {
                models
                    .get(base)
                    .is_some_and(|b| b.family == price.family && eligible(base, b))
            });
            if variant || !eligible(name, price) {
                continue;
            }
            let family = price.family.as_deref().unwrap_or(name);
            let newer = newest
                .get(family)
                .is_none_or(|(n, p, _)| (&price.release, name) > (&p.release, *n));
            if newer {
                newest.insert(family, (name, price, rates_at(provider, name, price, at)));
            }
        }
        newest
            .into_values()
            .min_by(|(a, _, x), (b, _, y)| {
                let key = |rates: &Rates| (rates.output, rates.input);
                key(x)
                    .partial_cmp(&key(y))
                    .expect("finite rates")
                    .then(a.cmp(b))
            })
            .map(|(name, _, _)| name.as_str())
    }
}

/// Catalog edits for tests of missing public prices.
#[cfg(test)]
impl Catalog {
    pub(crate) fn clear_models(&mut self) {
        self.models.clear();
    }

    pub(crate) fn remove_model(&mut self, provider: &str, model: &str) {
        if let Some(models) = self.models.get_mut(provider) {
            models.remove(model);
        }
    }
}

fn rate(value: Option<&Value>) -> Result<Option<f64>, ScanError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.is_finite() && f >= 0.0 => Ok(Some(f)),
            _ => Err(ScanError::new("invalid price catalog rate")),
        },
        Some(_) => Err(ScanError::new("invalid price catalog rate")),
    }
}

/// Dollars per million tokens no real model charges, so a larger rate is a malformed catalog
/// rather than a price; it keeps every charge far inside [`Usd`]'s range.
const MAX_RATE: f64 = 1e6;

/// What an Antigravity GPT-OSS request's price assumes, since its catalog has no cache-read
/// rate.
const INPUT_READS: &str = "Google Cloud lists no cache-hit price for GPT-OSS 120B, so the cache reads Antigravity records are priced as input";

/// Why a pre-2027 Google Gemini Flash charge uses a dated rate instead of the catalog row.
const GEMINI_FLASH_PROMOTION: &str = "Google and Google Cloud publish Gemini 3.6, 3.7 and 3.8 Flash introductory global rates through 2026-12-31 at $0.75 input, $3.75 output and $0.075 cache read per million tokens; the request timestamp selects those rates over the catalog's post-2026 list rates, while cache writes remain cataloged (2026-12-26)";

/// What an Antigravity Claude request's price assumes, since it records no writes.
pub(crate) const UNRECORDED_WRITES: &str = "Antigravity records no cache writes or their lifetime; Claude on Google Cloud writes the prompt it did not read from its cache, so all uncached input is priced as 5-minute cache writes, an upper bound only if Antigravity asks for the 5-minute cache, since a 1-hour write costs 2x input instead of 1.25x";

fn rates(value: &Value) -> Result<Rates, ScanError> {
    let c = object(value);
    let price = |key| match rate(c.get(key))? {
        Some(r) if r > MAX_RATE => Err(ScanError::new("price catalog rate out of range")),
        r => Ok(r),
    };
    Ok(Rates {
        input: price("input")?,
        output: price("output")?,
        read: price("cache_read")?,
        write: price("cache_write")?,
    })
}

fn model_price(value: &Value) -> Result<ModelPrice, ScanError> {
    let cost = object(value).get("cost").unwrap_or(&Value::Null);
    let fields = object(cost);
    let mut tiers = Vec::new();
    let mut invalid = false;
    if let Some(list) = fields.get("tiers") {
        let Value::Array(list) = list else {
            return Err(ScanError::new("invalid price catalog tiers"));
        };
        for entry in list {
            let tier = object(entry).get("tier").unwrap_or(&Value::Null);
            let size = rate(object(tier).get("size"))?;
            let context = object(tier).get("type").and_then(Value::as_str) == Some("context");
            match size {
                Some(size) if context => tiers.push(Tier {
                    size,
                    rates: rates(entry)?,
                }),
                _ => invalid = true,
            }
        }
    }
    tiers.sort_by(|a, b| a.size.partial_cmp(&b.size).expect("finite tier sizes"));
    let legacy = match fields.get("context_over_200k") {
        // A legacy tier field counts only when set: not null, false, zero or an empty string.
        Some(value) if truthy(Some(value)) => Some(rates(value)?),
        _ => None,
    };
    let model = object(value);
    let text_output = object(model.get("modalities").unwrap_or(&Value::Null))
        .get("output")
        .and_then(Value::as_array)
        .is_some_and(|output| output.iter().any(|m| m == "text"));
    Ok(ModelPrice {
        base: rates(cost)?,
        tiers,
        legacy,
        invalid,
        family: model.get("family").and_then(label),
        release: model.get("release_date").and_then(label),
        agentic: text_output
            && model.get("tool_call") == Some(&Value::Bool(true))
            && model.get("status").and_then(Value::as_str) != Some("deprecated"),
        context: object(model.get("limit").unwrap_or(&Value::Null))
            .get("context")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0),
    })
}

/// Why a catalog could not be read: a validation error or a stream failure owned by the caller.
pub(crate) enum Failure {
    Scan(ScanError),
    Io,
}

impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Failure::Io
    }
}

#[derive(Default)]
struct Parsed {
    models: HashMap<String, HashMap<String, ModelPrice>>,
    error: Option<ScanError>,
}

/// Where a visitor is in the `$.*.models.*` path.
enum Level {
    Root,
    Provider(String),
    Models(String),
}

/// Visits the catalog one model at a time, skipping everything outside `$.*.models.*`.
struct Walk<'s> {
    parsed: &'s mut Parsed,
    level: Level,
}

impl<'de> DeserializeSeed<'de> for Walk<'_> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Walk<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match &self.level {
                Level::Root => match label(&Value::String(key)) {
                    Some(provider) => map.next_value_seed(Walk {
                        parsed: &mut *self.parsed,
                        level: Level::Provider(provider),
                    })?,
                    None => {
                        map.next_value::<IgnoredAny>()?;
                    }
                },
                Level::Provider(provider) if key == "models" => map.next_value_seed(Walk {
                    parsed: &mut *self.parsed,
                    level: Level::Models(provider.clone()),
                })?,
                Level::Provider(_) => {
                    map.next_value::<IgnoredAny>()?;
                }
                Level::Models(provider) => match label(&Value::String(key)) {
                    Some(model) => {
                        let value = map.next_value::<Value>()?;
                        match model_price(&value) {
                            Ok(price) => {
                                self.parsed
                                    .models
                                    .entry(provider.clone())
                                    .or_default()
                                    .insert(model, price);
                            }
                            Err(error) => {
                                self.parsed.error = Some(error);
                                return Err(de::Error::custom("invalid model price"));
                            }
                        }
                    }
                    None => {
                        map.next_value::<IgnoredAny>()?;
                    }
                },
            }
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }
}

/// Parse the public catalog one model at a time instead of buffering the whole document.
pub(crate) fn parse_catalog(reader: impl Read) -> Result<Catalog, Failure> {
    let mut parsed = Parsed::default();
    let mut deserializer = serde_json::Deserializer::from_reader(BufReader::new(reader));
    let result = Walk {
        parsed: &mut parsed,
        level: Level::Root,
    }
    .deserialize(&mut deserializer)
    .and_then(|()| deserializer.end());
    if let Some(error) = parsed.error {
        return Err(Failure::Scan(error));
    }
    match result {
        // Stream failures belong to the file/fetch diagnostic, not JSON validation.
        Err(error) if error.is_io() => return Err(Failure::Io),
        Err(_) => {
            return Err(Failure::Scan(ScanError::new(
                "invalid public price catalog",
            )));
        }
        Ok(()) => {}
    }
    if parsed.models.is_empty() {
        return Err(Failure::Scan(ScanError::new(
            "public price catalog contains no models",
        )));
    }
    Ok(Catalog {
        models: parsed.models,
        source: PRICE_URL.to_string(),
        fetched_at: None,
        bundled: false,
    })
}

/// The models.dev catalog this build bundles, holding only the fields pricing reads; `just
/// prices` refreshes it.
const BUNDLED: &str = include_str!("prices/models.json");

include!(concat!(env!("OUT_DIR"), "/bundled_providers.rs"));

/// The sorted providers [`BUNDLED`] lists, extracted at build time for runs priced from a
/// `--prices-file`.
fn bundled_providers() -> &'static [&'static str] {
    BUNDLED_PROVIDERS
}

/// When `just prices` fetched [`BUNDLED`].
const BUNDLED_AT: &str = include_str!("prices/fetched");

fn millis(time: SystemTime) -> Option<i64> {
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

fn read_file(file: &Path) -> Result<Catalog, Failure> {
    // The open file's own time, so a catalog renamed over the path mid-read can't date it.
    let file = File::open(file)?;
    let modified = millis(file.metadata()?.modified()?).ok_or(Failure::Io)?;
    let mut catalog = parse_catalog(&file)?;
    catalog.fetched_at = Some(iso(modified));
    Ok(catalog)
}

/// The public prices in `file`, a models.dev catalog, or else the ones this build bundles.
/// Neither reaches a network.
pub fn load_prices(file: Option<&Path>) -> Result<Catalog, ScanError> {
    let Some(file) = file else {
        return match parse_catalog(BUNDLED.as_bytes()) {
            Ok(catalog) => Ok(Catalog {
                fetched_at: Some(BUNDLED_AT.trim().to_string()),
                bundled: true,
                ..catalog
            }),
            Err(Failure::Scan(error)) => Err(error),
            Err(Failure::Io) => unreachable!("reading a string cannot fail"),
        };
    };
    match read_file(file) {
        Ok(mut catalog) => {
            catalog.source = file.to_string_lossy().into_owned();
            Ok(catalog)
        }
        Err(Failure::Scan(error)) => Err(error),
        Err(Failure::Io) => Err(ScanError::new("cannot read price file")),
    }
}

/// A known zero with no missing components.
pub fn zero_cost() -> Cost {
    known_cost(Usd::ZERO)
}

/// A fully known amount with no missing components.
pub fn known_cost(usd: Usd) -> Cost {
    Cost {
        known_usd: usd,
        total_usd: Some(usd),
        unknown: vec![],
        assumptions: vec![],
    }
}

/// Keep partial known charges separate from an unknown total.
pub fn add_costs<'a>(costs: impl IntoIterator<Item = &'a Cost>) -> Cost {
    let mut sum = Sum::new();
    for cost in costs {
        sum.add(cost);
    }
    sum.cost()
}

/// A running [`add_costs`], so charges need not be kept to be totaled.
#[derive(Clone, Debug)]
pub struct Sum {
    known: Usd,
    total: Option<Usd>,
    unknown: IndexSet<Unknown>,
    assumptions: IndexSet<String>,
}

impl Default for Sum {
    fn default() -> Self {
        Self::new()
    }
}

impl Sum {
    /// The total of no costs.
    pub fn new() -> Self {
        Self {
            known: Usd::ZERO,
            total: Some(Usd::ZERO),
            unknown: IndexSet::default(),
            assumptions: IndexSet::default(),
        }
    }

    /// Add one cost, as the next item of [`add_costs`] would.
    pub fn add(&mut self, cost: &Cost) {
        self.add_scaled(cost, 1.0);
    }

    /// Add `scale(cost, weight)` without building it.
    pub fn add_scaled(&mut self, cost: &Cost, weight: f64) {
        if weight == 0.0 {
            return;
        }
        self.known += cost.known_usd.scale(weight);
        self.total = match (self.total, cost.total_usd) {
            (Some(sum), Some(value)) => Some(sum + value.scale(weight)),
            _ => None,
        };
        for reason in &cost.unknown {
            if !self.unknown.contains(reason) {
                self.unknown.insert(reason.clone());
            }
        }
        for assumption in &cost.assumptions {
            if !self.assumptions.contains(assumption.as_str()) {
                self.assumptions.insert(assumption.clone());
            }
        }
    }

    /// The total so far.
    pub fn cost(self) -> Cost {
        Cost {
            known_usd: self.known,
            total_usd: self.total,
            unknown: self.unknown.into_iter().collect(),
            assumptions: self.assumptions.into_iter().collect(),
        }
    }
}

/// The z-score of a two-sided 95% normal interval.
const Z95: f64 = 1.959_963_984_540_054;

/// The two-sided 95% Student-t critical value for `df` degrees of freedom, at least 1, so a
/// margin estimated from a few priced items widens as it should; the normal value past 30.
fn critical95(df: u64) -> f64 {
    const T: [f64; 30] = [
        12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160,
        2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056,
        2.052, 2.048, 2.045, 2.042,
    ];
    T.get(df as usize - 1).copied().unwrap_or(Z95)
}

/// `estimate` over `total` items, raised so no partly priced item's share falls below what it
/// is known to cost: `floors` holds each such item's known charge.
pub fn floored(estimate: Option<Estimate>, total: u64, floors: &[f64]) -> Option<Estimate> {
    estimate.map(|e| {
        let mean = e.usd / total as f64;
        let raise: f64 = floors.iter().map(|&k| (k - mean).max(0.0)).sum();
        Estimate {
            usd: e.usd + raise,
            ..e
        }
    })
}

/// Per-item dollar figures summed over the items that could be priced, so their total over
/// every item can be extrapolated with a margin of error.
///
/// An item may carry a weight, such as a session's idle periods, so the total is
/// extrapolated per unit of weight rather than per item: a ratio estimator. With every
/// weight 1 it is the plain mean times the item count.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    priced: u64,
    weight: f64,
    /// Summed exactly, so a total priced in full doesn't depend on the order of its items.
    sum: Usd,
    squares: f64,
    cross: f64,
    weights: f64,
}

impl Sample {
    /// Add one priced item's figure.
    pub fn add(&mut self, usd: Usd) {
        self.add_weighted(usd, 1.0);
    }

    /// Add one priced item's figure and its weight.
    pub fn add_weighted(&mut self, exact: Usd, weight: f64) {
        let usd = exact.to_f64();
        self.priced += 1;
        self.weight += weight;
        self.sum += exact;
        self.squares += usd * usd;
        self.cross += usd * weight;
        self.weights += weight * weight;
    }

    /// Add one item's cost when it was priced in full; a partly priced one is left for the
    /// estimate to cover like any other unpriced item.
    pub fn add_cost(&mut self, cost: &Cost) {
        if let Some(usd) = cost.total_usd {
            self.add(usd);
        }
    }

    /// How many items were priced.
    pub fn priced(&self) -> u64 {
        self.priced
    }

    /// What the priced items cost.
    pub fn sum(&self) -> Usd {
        self.sum
    }

    /// The figure over `total` items, `total` at least the priced ones, extrapolated from the
    /// priced items' mean under the assumption that the rest resemble them; None when some
    /// item exists and none was priced.
    pub fn estimate(&self, total: u64) -> Option<Estimate> {
        self.estimate_weighted(total, total as f64)
    }

    /// The figure over `total` items weighing `weight` in all, extrapolated per unit of the
    /// priced items' weight; None when some item exists and none was priced.
    ///
    /// The margin is a 95% interval's half-width for a total estimated from a simple random
    /// sample of the items, with the finite-population correction, so it shrinks to nothing
    /// as the priced share reaches every item. It is a statistical estimate, not a bound: an
    /// unpriced item has no price to bound it by.
    pub fn estimate_weighted(&self, total: u64, weight: f64) -> Option<Estimate> {
        assert!(
            total >= self.priced,
            "every priced item is one of the total"
        );
        if self.priced == 0 && total > 0 {
            return None;
        }
        if total == self.priced {
            return Some(Estimate {
                usd: self.sum.to_f64(),
                margin: None,
            });
        }
        let ratio = self.sum.to_f64() / self.weight;
        let usd = ratio * weight;
        let margin = if self.priced < 2 {
            Margin::Unmeasured
        } else {
            let (n, total) = (self.priced as f64, total as f64);
            // The residuals' spread around the ratio; rounding can leave it a hair below zero.
            let residuals = self.squares - 2.0 * ratio * self.cross + ratio * ratio * self.weights;
            let variance = (residuals / (n - 1.0)).max(0.0);
            let critical = critical95(self.priced - 1);
            Margin::Usd(critical * total * ((1.0 - n / total) * variance / n).sqrt())
        };
        Some(Estimate {
            usd,
            margin: Some(margin),
        })
    }
}

/// Pool another sample of different items, as though each had been added here.
impl std::ops::AddAssign for Sample {
    fn add_assign(&mut self, other: Self) {
        self.priced += other.priced;
        self.weight += other.weight;
        self.sum += other.sum;
        self.squares += other.squares;
        self.cross += other.cross;
        self.weights += other.weights;
    }
}

/// Baseline-minus-alternative savings over the items both scenarios price, and each
/// scenario's cost over them, every figure extrapolated to all the items.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PairedSavings {
    /// Baseline minus alternative; None when no item was priced in both.
    pub savings: Option<Estimate>,
    pub baseline: Option<Estimate>,
    pub alternative: Option<Estimate>,
    pub priced: u64,
    pub total: u64,
}

impl PairedSavings {
    /// The extrapolated savings in dollars, positive when the alternative is cheaper.
    pub fn usd(&self) -> Option<f64> {
        self.savings.map(|s| s.usd)
    }
}

/// Which ways a comparison's priced savings went: each session's at an assumed tier, split by
/// [`TierScale`], and all of those at recorded tiers together. One tier scales a session's
/// charges of one scale by one positive factor, so when one tier bills each session and no
/// saving went the other way, no tier could reverse the total's sign; one that did could be
/// scaled past the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Signs {
    saves: bool,
    loses: bool,
}

impl Signs {
    /// Count one baseline-minus-alternative saving.
    pub fn add(&mut self, savings: Usd) {
        self.saves |= savings > Usd::ZERO;
        self.loses |= savings < Usd::ZERO;
    }

    /// Whether no saving was negative, so the alternative costs no more under any tier.
    pub fn never_loses(&self) -> bool {
        !self.loses
    }

    /// Whether no saving was positive, so the alternative saves nothing under any tier.
    pub fn never_saves(&self) -> bool {
        !self.saves
    }
}

/// A comparison's priced savings grouped as [`Signs`] counts them: by session and
/// [`TierScale`] at an assumed tier, and all together at recorded tiers.
#[derive(Clone, Debug, Default)]
pub struct TierSavings(HashMap<Option<(Text, TierScale)>, Usd>);

impl TierSavings {
    /// Add a saving of `usd` on `session` at `scale`, None for a recorded tier: a baseline
    /// charge as itself and an alternative's negated.
    pub fn add(&mut self, session: &Text, scale: Option<&TierScale>, usd: Usd) {
        let key = scale.map(|scale| (session.clone(), scale.clone()));
        *self.0.entry(key).or_default() += usd;
    }

    /// Which ways the groups went.
    pub fn signs(&self) -> Signs {
        let mut signs = Signs::default();
        for &usd in self.0.values() {
            signs.add(usd);
        }
        signs
    }
}

/// Compares two scenarios pair by pair as (baseline, alternative), so a few unpriced requests
/// cannot hide a clear winner, without keeping a whole history's pairs.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pairs {
    count: u64,
    savings: Sample,
    baseline: Sample,
    alternative: Sample,
}

impl Pairs {
    /// Add one (baseline, alternative) pair.
    pub fn add(&mut self, baseline: &Cost, alternative: &Cost) {
        self.count += 1;
        let (Some(baseline), Some(alternative)) = (baseline.total_usd, alternative.total_usd)
        else {
            return;
        };
        self.savings.add(baseline - alternative);
        self.baseline.add(baseline);
        self.alternative.add(alternative);
    }

    /// How many pairs were added, priced or not.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// The savings over every pair added, extrapolated over `unknown` further items that could
    /// differ but left no evidence, such as unreadable transcript lines.
    pub fn savings(&self, unknown: u64) -> PairedSavings {
        let total = self.count + unknown;
        PairedSavings {
            savings: self.savings.estimate(total),
            baseline: self.baseline.estimate(total),
            alternative: self.alternative.estimate(total),
            priced: self.savings.priced(),
            total,
        }
    }
}

/// A counterfactual charge the replay could not establish.
pub fn unknown_cost(reason: impl Into<String>) -> Cost {
    Cost {
        known_usd: Usd::ZERO,
        total_usd: None,
        unknown: vec![Unknown::Replay(reason.into())],
        assumptions: vec![],
    }
}

/// Represent missing pricing without substituting a different model.
fn unpriced_cost(code: Code, reason: &'static str) -> Cost {
    Cost {
        known_usd: Usd::ZERO,
        total_usd: None,
        unknown: vec![Gap(code, reason).into()],
        assumptions: vec![],
    }
}

/// Why a charge is unpriced: its code and prose.
#[derive(Clone, Copy, Debug)]
struct Gap(Code, &'static str);

impl From<Gap> for Unknown {
    fn from(Gap(code, reason): Gap) -> Self {
        Unknown::Price {
            code,
            reason: reason.to_string(),
        }
    }
}

const UNSUPPORTED_TIER: &str = "effective service tier has no supported catalog rate";

/// Split a leading run of ASCII digits from the rest of `text`.
fn digits(text: &str) -> Option<(&str, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    (end > 0).then(|| text.split_at(end))
}

/// Whether `text` is empty or continues with a hyphen.
fn ends_or_hyphen(text: &str) -> bool {
    text.is_empty() || text.starts_with('-')
}

/// Whether `model` is one of `names`, optionally followed by a `-YYYY-MM-DD` snapshot date.
pub(crate) fn dated(model: &str, names: &[&str]) -> bool {
    names.iter().any(|name| {
        let Some(rest) = model.strip_prefix(name) else {
            return false;
        };
        let b = rest.as_bytes();
        rest.is_empty()
            || (b.len() == 11
                && b[0] == b'-'
                && b[1..5].iter().all(u8::is_ascii_digit)
                && b[5] == b'-'
                && b[6..8].iter().all(u8::is_ascii_digit)
                && b[8] == b'-'
                && b[9..11].iter().all(u8::is_ascii_digit))
    })
}

/// Split a Google Agent Platform model ID's trailing `-YYYYMMDD` deployment date.
fn dated_google_model(model: &str) -> Option<(&str, &str)> {
    let (base, date) = model.rsplit_once('-')?;
    (date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()) && !base.is_empty())
        .then_some((base, date))
}

/// The major and minor numbers of a `gpt-<major>[.<minor>]` model name, or None.
fn gpt_version(model: &str) -> Option<(u64, u64)> {
    let (major, rest) = digits(model.strip_prefix("gpt-")?)?;
    let (minor, rest) = match rest.strip_prefix('.').and_then(digits) {
        Some((minor, rest)) => (Some(minor), rest),
        None => (None, rest),
    };
    if !ends_or_hyphen(rest) {
        return None;
    }
    let major: u64 = major.parse().ok()?;
    let minor: u64 = minor.map_or(Some(0), |m| m.parse().ok())?;
    Some((major, minor))
}

/// Whether the documented GPT generation bills cache writes separately from ordinary input.
pub fn write_billing(model: &str) -> Option<bool> {
    let (major, minor) = gpt_version(model)?;
    Some(major >= 6 || (major == 5 && minor >= 6))
}

/// Whether the documented GPT generation appends top-level Responses `instructions` after
/// `input`, beyond eligible cache breakpoints (GPT-6.2 and later).
pub(crate) fn uncached_instructions(model: &str) -> bool {
    gpt_version(model).is_some_and(|(major, minor)| major > 6 || (major == 6 && minor >= 2))
}

fn threshold(provider: &str, model: &str) -> Option<i64> {
    // The legacy field is named over_200k, but these models bill above 272k.
    if provider == "openai"
        && let Some(rest) = model.strip_prefix("gpt-")
    {
        let five = ["5.4", "5.5", "5.6"]
            .iter()
            .any(|v| rest.strip_prefix(v).is_some_and(ends_or_hyphen));
        let six = rest
            .strip_prefix('6')
            .is_some_and(|r| r.is_empty() || r.starts_with(['.', '-']));
        if five || six {
            return Some(272_000);
        }
    }
    if provider == "anthropic"
        && model
            .strip_prefix("claude-haiku-5-5")
            .is_some_and(ends_or_hyphen)
    {
        return Some(100_000);
    }
    None
}

/// Whether US inference is documented for this Claude generation (4.6 and later).
fn us_generation(model: &str) -> bool {
    let Some(rest) = ["opus-", "sonnet-", "haiku-", "fable-", "mythos-"]
        .iter()
        .find_map(|family| model.strip_prefix("claude-")?.strip_prefix(family))
    else {
        return false;
    };
    let Some((major, rest)) = digits(rest) else {
        return false;
    };
    let major: f64 = major.parse().unwrap_or(f64::NAN);
    let minor = rest
        .strip_prefix('-')
        .and_then(digits)
        .map_or(f64::NAN, |(minor, _)| minor.parse().unwrap_or(f64::NAN));
    major > 4.0 || (major == 4.0 && minor >= 6.0)
}

/// Whether the documented fast price applies to this Claude Opus model.
fn fast_opus(model: &str) -> bool {
    model.strip_prefix("claude-opus-").is_some_and(|rest| {
        ["5-5", "5", "4-8"]
            .iter()
            .any(|v| rest.strip_prefix(v).is_some_and(ends_or_hyphen))
    }) || model
        .strip_prefix("claude-fable-")
        .is_some_and(|rest| rest.strip_prefix("5-2").is_some_and(ends_or_hyphen))
}

/// What a premium tier's multiplier depends on: the model, its input size and the request's time.
#[derive(Clone, Copy)]
struct Billed<'a> {
    model: &'a str,
    input: Option<i64>,
    at: Millis,
}

/// When GPT-6.2's ultrafast rate moves from its 3x promotion to the 6x list price: midnight
/// Pacific time on 2027-03-01 (PST, UTC-8).
const ULTRAFAST_LIST_FROM: Millis = 1_803_888_000_000;

/// Whether this is a model whose ultrafast multiplier depends on the request's date.
fn promo_ultrafast(model: &str) -> bool {
    dated(model, &["gpt-6.2-sol", "gpt-6.2-astra"])
}

/// Models whose fast rate is 2x at every context size.
const FAST_2X: &[&str] = &[
    "gpt-6-sol",
    "gpt-6-astra",
    "gpt-6-luna",
    "gpt-6.1-sol",
    "gpt-6.1-terra",
    "gpt-6.2-sol",
    "gpt-6.2-astra",
    "gpt-6.3-astra",
    "gpt-5.6",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
];

/// Models whose fast rate is documented only at or below 272K input, at 2.5x and 2x.
const FAST_SHORT_2_5X: &[&str] = &["gpt-5.5"];
const FAST_SHORT_2X: &[&str] = &["gpt-5.4", "gpt-5.4-mini"];

/// Models whose ultrafast rate is 6x at every date.
const ULTRAFAST_6X: &[&str] = &["gpt-6-astra", "gpt-6.1-sol"];

/// Whether a premium tier is documented for this model at some context size, optionally with
/// a `-YYYY-MM-DD` snapshot.
pub fn premium_model(model: &str, ultrafast: bool) -> bool {
    if ultrafast {
        promo_ultrafast(model) || dated(model, ULTRAFAST_6X)
    } else {
        [FAST_2X, FAST_SHORT_2_5X, FAST_SHORT_2X]
            .iter()
            .any(|names| dated(model, names))
    }
}

/// The documented OpenAI premium-tier multiplier, or None when unverified for this model/context.
fn premium_multiplier(tier: &str, billed: Billed) -> Option<f64> {
    let Billed { model, input, at } = billed;
    let within = input.is_some_and(|i| i <= 272_000);
    if tier == "ultrafast" {
        if promo_ultrafast(model) {
            return Some(if at < ULTRAFAST_LIST_FROM { 3.0 } else { 6.0 });
        }
        return dated(model, ULTRAFAST_6X).then_some(6.0);
    }
    if dated(model, FAST_2X) {
        Some(2.0)
    } else if dated(model, FAST_SHORT_2_5X) && within {
        Some(2.5)
    } else if dated(model, FAST_SHORT_2X) && within {
        Some(2.0)
    } else {
        None
    }
}

struct Selected {
    rates: Rates,
    assumptions: Vec<String>,
}

/// Alternative tier totals for missing-tier Codex usage; unsupported alternatives stay unknown.
pub fn tier_sensitivity(catalog: &Catalog, requests: &[&Request]) -> Vec<TierScenario> {
    if !requests
        .iter()
        .any(|r| r.parts.iter().any(|p| conditional_tier(r, p)))
    {
        return vec![];
    }
    let mut scenarios =
        ["default", "fast", "ultrafast", "flex", "scale"].map(|tier| TierScenario {
            tier,
            cost: zero_cost(),
        });
    for r in requests {
        let parts: Vec<_> = r
            .parts
            .iter()
            .map(|p| {
                (
                    price_part(catalog, r, p),
                    conditional_tier(r, p) && selected_rates(catalog, r, p).is_ok(),
                )
            })
            .collect();
        let server = server_cost(r);
        for scenario in &mut scenarios {
            let costs: Vec<_> = r
                .parts
                .iter()
                .zip(&parts)
                .map(|(p, (cost, conditional))| {
                    if !conditional {
                        return cost.clone();
                    }
                    if ["flex", "scale"].contains(&scenario.tier) {
                        return unpriced_cost(Code::UnsupportedServiceTier, UNSUPPORTED_TIER);
                    }
                    let mut p = p.clone();
                    p.tier = Some(scenario.tier.into());
                    price_part(catalog, r, &p)
                })
                .chain([server.clone()])
                .collect();
            let cost = request_evidence(r, add_costs(&costs));
            scenario.cost = add_costs([&scenario.cost, &cost]);
        }
    }
    for scenario in &mut scenarios {
        scenario.cost.assumptions.push("tier sensitivity only: assign this served tier to conditionally priced parts; recorded tiers remain authoritative; these scenarios do not bound actual costs or a plan's usage".into());
    }
    scenarios.into()
}

/// Pricing assumptions for the same selected rates used to place context pieces.
pub fn pricing_assumptions(catalog: &Catalog, r: &Request, p: &BillingPart) -> Vec<String> {
    selected_rates(catalog, r, p)
        .map(|s| s.assumptions)
        .unwrap_or_default()
}

fn selected_rates(catalog: &Catalog, r: &Request, p: &BillingPart) -> Result<Selected, Gap> {
    let (Some(provider), Some(recorded_model)) = (
        catalog.billing_provider(r),
        p.model.as_deref().filter(|s| !s.is_empty()),
    ) else {
        return Err(Gap(
            Code::UnknownModelProvider,
            "model/provider attribution is unknown",
        ));
    };
    let model_name = catalog.pricing_model(provider, recorded_model);
    let Some(model) = catalog.model(provider, recorded_model) else {
        return Err(Gap(
            Code::MissingCatalogRate,
            if r.provider.as_deref() == Some(provider) {
                "exact model/provider has no public catalog price"
            } else {
                "custom Codex provider's model has no public OpenAI catalog price"
            },
        ));
    };
    let tiers = |reason| Gap(Code::UnsupportedCatalogTiers, reason);
    if model.invalid {
        return Err(tiers("unsupported catalog tier dimensions"));
    }
    if p.kind.is_unknown() {
        return Err(Gap(
            Code::UnknownIterationKind,
            "unknown sampling iteration semantics",
        ));
    }
    let mut assumptions = Vec::new();
    if let Some(custom) = r
        .provider
        .as_deref()
        .filter(|&recorded| recorded != provider)
    {
        assumptions.push(format!(
            "Codex provider {custom} is not in the public catalog; priced as the public OpenAI API equivalent of the same model"
        ));
    }
    let mut selected = model.base;
    let documented = threshold(provider, model_name);
    if model.legacy.is_some() || !model.tiers.is_empty() {
        let Some(input) = p.usage.input else {
            return Err(Gap(
                Code::MissingInputForTier,
                "context tier requires total input",
            ));
        };
        // The legacy field alone names no threshold; beside `tiers`, those name it.
        if model.legacy.is_some() && model.tiers.is_empty() && documented.is_none() {
            return Err(tiers(
                "legacy context threshold is undocumented for this model",
            ));
        }
        if let Some(documented) = documented
            && model.tiers.iter().any(|t| t.size != documented as f64)
        {
            return Err(tiers(
                "catalog context threshold contradicts dated provider documentation",
            ));
        }
        if !model.tiers.is_empty() {
            for tier in &model.tiers {
                if input as f64 > tier.size {
                    selected = tier.rates;
                }
            }
        } else if let (Some(legacy), Some(documented)) = (model.legacy, documented)
            && input > documented
        {
            selected = legacy;
            assumptions.push(format!(
                "legacy context_over_200k resolved at documented {documented} input tokens"
            ));
        }
    }
    if let Some(rates) = gemini_flash_rates(provider, model_name, model, r.time) {
        selected = rates;
        assumptions.push(GEMINI_FLASH_PROMOTION.into());
    }
    let mut factor = 1.0;
    let tier = service_tier(catalog, r, p)?;
    if p.tier.is_none() && (p.kind == PartKind::Advisor || r.harness == Harness::Claude) {
        assumptions.push(
            if p.kind != PartKind::Advisor {
                STANDARD_ITERATION
            } else if executor_tiers(r).all(|t| t.is_none()) {
                STANDARD_ADVISOR_UNRECORDED
            } else {
                STANDARD_ADVISOR
            }
            .into(),
        );
    }
    if conditional_tier(r, p) {
        assumptions.push(format!(
            "conditional {tier}-rate OpenAI API equivalent: effective service tier is unrecorded; requested tier/speed is a scenario, not billing evidence; omitted/auto can inherit nonstandard project defaults; current config is not historical evidence; not an invoice"
        ));
        assumptions.push(TIER_SENSITIVITY.into());
        if p.geo.is_none() {
            assumptions.push("unrecorded geography assumed global API equivalent".into());
        }
    }
    if provider == "openai" && ["fast", "priority", "ultrafast"].contains(&tier) {
        let billed = Billed {
            model: model_name,
            input: p.usage.input,
            at: r.time,
        };
        let Some(multiplier) = premium_multiplier(tier, billed) else {
            return Err(Gap(
                Code::UnsupportedServiceTier,
                "premium tier lacks verified model/context rates",
            ));
        };
        factor *= multiplier;
        assumptions.push(format!(
            "documented {tier} API token rates are {multiplier}x standard, preserving context tiers and cache categories (2026-11-07)"
        ));
        if tier == "ultrafast" && promo_ultrafast(model_name) {
            assumptions.push("documented ultrafast rate for this model is 3x standard through 2027-02-28 and 6x from 2027-03-01 (Pacific time), chosen by the pricing time: the request's own, or the report's date for a current-setting estimate (2026-11-27)".into());
        }
    } else if !["standard", "default"].contains(&tier) {
        return Err(Gap(Code::UnsupportedServiceTier, UNSUPPORTED_TIER));
    }
    if matches!(provider, "anthropic" | "google-vertex-anthropic") {
        match p.speed.as_deref() {
            Some("fast") => {
                if !fast_opus(model_name) {
                    return Err(Gap(
                        Code::UnsupportedSpeed,
                        "fast speed lacks verified model/context rates",
                    ));
                }
                factor *= 2.0;
                assumptions.push(
                    "documented fast price is twice standard across the full context window".into(),
                );
            }
            Some("standard") => {}
            Some(_) => return Err(Gap(Code::UnsupportedSpeed, "unknown response speed")),
            None => assumptions.push("unrecorded response speed assumed standard".into()),
        }
        match p.geo.as_deref() {
            Some("us") => {
                if !us_generation(model_name) {
                    return Err(Gap(
                        Code::UnsupportedRegion,
                        "US inference is unsupported for this model generation",
                    ));
                }
                factor *= 1.1;
                assumptions.push("documented US inference multiplier 1.1".into());
            }
            Some("global") => {}
            None | Some("not_available") => {
                assumptions.push("unrecorded geography assumed global API equivalent".into())
            }
            Some(_) => {
                return Err(Gap(Code::UnsupportedRegion, "regional rate is unsupported"));
            }
        }
    }
    let scale = |rate: Option<f64>| rate.map(|r| r * factor);
    Ok(Selected {
        rates: Rates {
            input: scale(selected.input),
            output: scale(selected.output),
            read: scale(selected.read),
            write: scale(selected.write),
        },
        assumptions,
    })
}

/// Claude per-token prices for one part's cache reads, writes and ordinary input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitRates {
    pub read: f64,
    pub write5m: f64,
    pub write1h: f64,
    pub ordinary: f64,
}

/// Claude per-token prices for one part's cache reads, writes and ordinary input; None when unpriced.
pub fn unit_rates(catalog: &Catalog, r: &Request, p: &BillingPart) -> Option<UnitRates> {
    if r.harness != Harness::Claude {
        return None;
    }
    let rates = selected_rates(catalog, r, p).ok()?.rates;
    let (input, read, write) = (rates.input?, rates.read?, rates.write?);
    Some(UnitRates {
        read: read / 1e6,
        write5m: write / 1e6,
        write1h: (input * 2.0) / 1e6,
        ordinary: input / 1e6,
    })
}

/// One part's per-token output price; None when unpriced.
pub fn output_rate(catalog: &Catalog, r: &Request, p: &BillingPart) -> Option<f64> {
    Some(selected_rates(catalog, r, p).ok()?.rates.output? / 1e6)
}

/// One part's input as consecutive spans of its prompt prefix, each with its
/// token count and per-token price: cache reads, then cache writes, then
/// ordinary input, which runs to the end. None when usage or a price is missing,
/// or when two write lifetimes leave their order in the prefix unknown.
pub fn prefix_spans(catalog: &Catalog, r: &Request, p: &BillingPart) -> Option<Vec<(f64, f64)>> {
    let u = &p.usage;
    let rates = selected_rates(catalog, r, p).ok()?.rates;
    let input = rates.input? / 1e6;
    // A model priced without cache reads still prices a request that made none.
    let read = match (rates.read, u.read?) {
        (Some(read), _) => read / 1e6,
        (None, 0) => 0.0,
        (None, _) => return None,
    };
    let mut spans = vec![(u.read? as f64, read)];
    if r.harness == Harness::Claude {
        if u.write? > 0 {
            // Longer lifetimes must precede shorter ones in a Claude prompt.
            spans.push((u.write1h? as f64, input * 2.0));
            spans.push((u.write5m? as f64, rates.write? / 1e6));
        }
    } else if matches!(r.harness, Harness::OpenCode | Harness::Antigravity) {
        let written = u.write?;
        if written > 0 {
            match (u.write5m, u.write1h) {
                (Some(short), Some(long)) => {
                    spans.push((long as f64, input * 2.0));
                    spans.push((short as f64, rates.write? / 1e6));
                }
                _ => spans.push((written as f64, rates.write? / 1e6)),
            }
        }
    } else if write_billing(p.model.as_deref()?)? {
        // Only a model that bills writes needs them recorded; otherwise uncached
        // input is ordinary.
        let written = u.write?;
        if written > 0 {
            // As `price_components` prices them: an unsplit count takes the default 30m
            // lifetime, a split missing one lifetime is unpriced, and only the Responses API
            // takes 12h writes.
            let (short, long) = match (u.write30m, u.write12h) {
                (None, None) => (written, 0),
                (Some(short), Some(long)) => (short, long),
                _ => return None,
            };
            match (short, long) {
                (short, 0) => spans.push((short as f64, input * 1.25)),
                (0, long) if r.api == Api::Responses => spans.push((long as f64, input * 2.5)),
                _ => return None,
            }
        }
    }
    u.input?;
    spans.push((f64::INFINITY, input));
    Some(spans)
}

/// One part's cache, ordinary input and output charges, priced at the whole request's context tier.
#[derive(Clone, Debug, PartialEq)]
pub struct Components {
    pub cache: Cost,
    pub ordinary: Cost,
    pub output: Cost,
}

impl Components {
    /// All three charges together.
    pub fn total(&self) -> Cost {
        add_costs([&self.cache, &self.ordinary, &self.output])
    }
}

/// Add `tokens` at a per-million `rate`, or record why not: the transcript's gap when it
/// lacks the count, or `unrated` when the catalog lacks the rate.
fn charge(cost: &mut Cost, tokens: Result<i64, Gap>, rate: Option<f64>, unrated: &'static str) {
    match tokens {
        Ok(t) if t <= 0 || rate.is_some() => {
            cost.known_usd += Usd::from_f64((t as f64 * rate.unwrap_or(0.0)) / 1e6);
        }
        Ok(_) => cost
            .unknown
            .push(Gap(Code::MissingCatalogRate, unrated).into()),
        Err(gap) => cost.unknown.push(gap.into()),
    }
}

const ORDINARY: &str = "ordinary input unrecorded";

/// Price cache, ordinary input and output at the whole request's context tier.
pub fn price_components(catalog: &Catalog, r: &Request, p: &BillingPart) -> Components {
    let u = &p.usage;
    let empty_cache = !p.kind.is_unknown() && u.read == Some(0) && u.write == Some(0);
    let recorded = u.input.is_some() || u.output.is_some() || u.read.is_some() || u.write.is_some();
    let selected = if recorded {
        selected_rates(catalog, r, p)
    } else {
        Err(Gap(Code::MissingUsage, "request usage is not recorded"))
    };
    let gap = match selected {
        Ok(selected) => return charge_components(r, p, selected),
        Err(gap) => gap,
    };
    // Gaps in the transcript's own counts hold under any rates, so they join the rate's gap
    // rather than hide behind it.
    let counted = recorded.then(|| {
        let unrated = Selected {
            rates: Rates::default(),
            assumptions: vec![],
        };
        charge_components(r, p, unrated)
    });
    let unpriced = |counted: Option<Cost>| {
        let mut cost = unpriced_cost(gap.0, gap.1);
        let transcript = counted.into_iter().flat_map(|c| c.unknown);
        let transcript = transcript.filter(|u| u.code().is_some_and(transcript_gap));
        for unknown in transcript {
            if !cost.unknown.contains(&unknown) {
                cost.unknown.push(unknown);
            }
        }
        if conditional_tier(r, p) {
            cost.assumptions.push(TIER_SENSITIVITY.into());
        }
        cost
    };
    let (cache, ordinary, output) = match counted {
        Some(c) => (Some(c.cache), Some(c.ordinary), Some(c.output)),
        None => (None, None, None),
    };
    Components {
        cache: if empty_cache {
            zero_cost()
        } else {
            unpriced(cache)
        },
        ordinary: unpriced(ordinary),
        output: unpriced(output),
    }
}

/// Whether `code` is a gap in the transcript's own record, which no catalog or rule prices.
fn transcript_gap(code: Code) -> bool {
    match code {
        Code::MissingCatalogRate
        | Code::UnsupportedCatalogTiers
        | Code::UnsupportedServiceTier
        | Code::UnsupportedSpeed
        | Code::UnsupportedRegion
        | Code::UnknownWriteBillingRules
        | Code::UnsupportedServerTool
        | Code::UnknownIterationKind => false,
        Code::UnknownModelProvider
        | Code::MissingUsage
        | Code::MissingInputForTier
        | Code::UnknownCacheLifetime
        | Code::UnverifiedCumulativeDelta
        | Code::MissingServerToolCoverage => true,
    }
}

/// Charge one part's cache, ordinary input and output at `selected` rates.
fn charge_components(r: &Request, p: &BillingPart, selected: Selected) -> Components {
    let u = &p.usage;
    let start = || Cost {
        assumptions: selected.assumptions.clone(),
        ..zero_cost()
    };
    let mut result = start();
    let mut ordinary_cost = start();
    let mut output = start();
    let rates = selected.rates;
    // The transcript's gap where it lacks `count`.
    let unrecorded = |count: Option<i64>, code, reason| count.ok_or(Gap(code, reason));
    charge(
        &mut output,
        unrecorded(u.output, Code::MissingUsage, "output tokens unrecorded"),
        rates.output,
        "output rate unknown",
    );
    // Google Cloud lists no cache-hit price for some models Antigravity runs, such as
    // GPT-OSS 120B, though Antigravity records reads for them: they bill as input.
    let gpt_oss = p
        .model
        .as_deref()
        .is_some_and(|m| m.starts_with("openai/gpt-oss-"));
    let read_rate = match rates.read {
        None if r.harness == Harness::Antigravity && gpt_oss && u.read.is_some_and(|n| n > 0) => {
            result.assumptions.push(INPUT_READS.into());
            rates.input
        }
        rate => rate,
    };
    charge(
        &mut result,
        unrecorded(u.read, Code::MissingUsage, "cache reads unrecorded"),
        read_rate,
        "cache read rate unknown",
    );
    // A missing lifetime count is an unknown split when the total is recorded, as when Claude
    // Code zeroes both lifetimes under a nonzero total, and unrecorded writes when it is not.
    // A recorded lifetime count is charged even when the total is not.
    let split = |count: Option<i64>, reason| match (count, u.write) {
        (Some(count), _) => Ok(count),
        (None, None) => Err(Gap(Code::MissingUsage, "cache writes unrecorded")),
        (None, Some(_)) => Err(Gap(Code::UnknownCacheLifetime, reason)),
    };
    if r.harness == Harness::Claude {
        let ordinary = match (u.input, u.read, u.write) {
            (Some(input), Some(read), Some(write)) => Some(input - read - write),
            _ => None,
        };
        charge(
            &mut ordinary_cost,
            unrecorded(ordinary, Code::MissingUsage, ORDINARY),
            rates.input,
            "ordinary input rate unknown",
        );
        let empty_writes = u.write == Some(0);
        charge(
            &mut result,
            if empty_writes {
                Ok(0)
            } else {
                split(u.write5m, "5m write split unknown")
            },
            rates.write,
            "5m write rate unknown",
        );
        charge(
            &mut result,
            if empty_writes {
                Ok(0)
            } else {
                split(u.write1h, "1h write split unknown")
            },
            rates.input.map(|i| i * 2.0),
            "1h write rate unknown",
        );
        if !empty_writes && u.write1h.unwrap_or(0) > 0 {
            result.assumptions.push(
                "1h total write price derived as 2x ordinary input from provider documentation"
                    .to_string(),
            );
        }
    } else if matches!(r.harness, Harness::OpenCode | Harness::Antigravity) {
        // OpenCode records one write count for any provider, which its catalog prices at
        // the cache-write rate; a provider without that rate records none. Antigravity
        // records none for Claude, whose writes hide in its uncached input.
        let write = match u.write {
            None if r.harness == Harness::Antigravity => {
                result.assumptions.push(UNRECORDED_WRITES.into());
                u.input.zip(u.read).map(|(input, read)| input - read)
            }
            write => write,
        };
        let ordinary = match (u.input, u.read, write) {
            (Some(input), Some(read), Some(write)) => Some(input - read - write),
            _ => None,
        };
        charge(
            &mut ordinary_cost,
            unrecorded(ordinary, Code::MissingUsage, ORDINARY),
            rates.input,
            "ordinary input rate unknown",
        );
        match (u.write5m, u.write1h) {
            // A TTL replay of an Anthropic request splits its writes by lifetime.
            (Some(short), Some(long)) => {
                charge(&mut result, Ok(short), rates.write, "5m write rate unknown");
                charge(
                    &mut result,
                    Ok(long),
                    rates.input.map(|i| i * 2.0),
                    "1h write rate unknown",
                );
                if long > 0 {
                    result.assumptions.push(
                        "1h total write price derived as 2x ordinary input from provider documentation"
                            .to_string(),
                    );
                }
            }
            _ => charge(
                &mut result,
                unrecorded(write, Code::MissingUsage, "cache writes unrecorded"),
                rates.write,
                "cache write rate unknown",
            ),
        }
    } else {
        let billing = p
            .model
            .as_deref()
            .filter(|m| !m.is_empty())
            .and_then(write_billing);
        match (billing, u.write) {
            (None, _) => result.unknown.push(
                Gap(
                    Code::UnknownWriteBillingRules,
                    "model cache-write billing rules unknown",
                )
                .into(),
            ),
            (Some(false), _) => {
                let ordinary = match (u.input, u.read) {
                    (Some(input), Some(read)) => Some(input - read),
                    _ => None,
                };
                charge(
                    &mut ordinary_cost,
                    unrecorded(ordinary, Code::MissingUsage, ORDINARY),
                    rates.input,
                    "ordinary input rate unknown",
                );
            }
            (Some(true), None) => {
                charge(
                    &mut ordinary_cost,
                    unrecorded(None, Code::MissingUsage, ORDINARY),
                    rates.input,
                    "ordinary input rate unknown",
                );
                result.unknown.push(
                    Gap(
                        Code::MissingUsage,
                        "cache writes missing on a model with billed writes; uncached input is not evidence of writes",
                    )
                    .into(),
                );
            }
            (Some(true), Some(write)) => {
                let ordinary = match (u.input, u.read) {
                    (Some(input), Some(read)) => Some(input - read - write),
                    _ => None,
                };
                charge(
                    &mut ordinary_cost,
                    unrecorded(ordinary, Code::MissingUsage, ORDINARY),
                    rates.input,
                    "ordinary input rate unknown",
                );
                let (mut short, mut long) = (u.write30m, u.write12h);
                if write == 0 {
                    short = Some(0);
                    long = Some(0);
                } else if short.is_none() && long.is_none() {
                    short = Some(write);
                    long = Some(0);
                    result.assumptions.push(
                        "unsplit recorded writes assumed default 30m lifetime; 12h allocation unknown"
                            .to_string(),
                    );
                }
                if r.api != Api::Responses && long.unwrap_or(0) > 0 {
                    result.unknown.push(
                        Gap(
                            Code::UnknownWriteBillingRules,
                            "12h writes require the Responses API",
                        )
                        .into(),
                    );
                }
                charge(
                    &mut result,
                    split(short, "30m write split unknown"),
                    rates.input.map(|i| i * 1.25),
                    "30m write rate unknown",
                );
                charge(
                    &mut result,
                    split(long, "12h write split unknown"),
                    rates.input.map(|i| i * 2.5),
                    "12h write rate unknown",
                );
                result.assumptions.push(
                    "write counts replace ordinary input at total 1.25x/2.5x rates; reasoning is already in output"
                        .to_string(),
                );
            }
        }
    }
    for cost in [&mut result, &mut ordinary_cost, &mut output] {
        cost.total_usd = cost.unknown.is_empty().then_some(cost.known_usd);
    }
    Components {
        cache: result,
        ordinary: ordinary_cost,
        output,
    }
}

/// Price the whole request again for every counterfactual, including context-tier changes.
pub fn price_part(catalog: &Catalog, r: &Request, p: &BillingPart) -> Cost {
    price_components(catalog, r, p).total()
}

/// Price non-token server fees separately from client tools and token iterations.
pub fn server_cost(r: &Request) -> Cost {
    if r.harness != Harness::Claude {
        return zero_cost();
    }
    let Some(tools) = &r.server_tools else {
        return unpriced_cost(
            Code::MissingServerToolCoverage,
            "server-tool fee coverage is not recorded",
        );
    };
    let mut result = zero_cost();
    for (name, requests) in tools.iter() {
        if name == "web_search_requests" && r.provider.as_deref() == Some("anthropic") {
            result.known_usd += Usd::from_f64(requests as f64 * 0.01);
        } else if name != "web_fetch_requests" && requests > 0 {
            result.unknown.push(
                Gap(
                    Code::UnsupportedServerTool,
                    "server-tool charge requires execution time, free allowance, tool version, or provider rate",
                )
                .into(),
            );
        }
    }
    result.total_usd = result.unknown.is_empty().then_some(result.known_usd);
    result
}

/// Price non-overlapping iterations once, adding only separately billed server fees.
pub fn price_request(catalog: &Catalog, r: &Request) -> Cost {
    let parts: Vec<Cost> = r
        .parts
        .iter()
        .map(|p| price_part(catalog, r, p))
        .chain([server_cost(r)])
        .collect();
    request_evidence(r, add_costs(&parts))
}

/// A request issue: the reader found no assistant usage linked to an API request.
pub(crate) const NO_LINKED_USAGE: &str =
    "api request has no linked assistant usage; failed/in-flight/hidden request billing is unknown";
/// A request issue: the reply recorded no usage.
pub(crate) const USAGE_ABSENT: &str = "request usage is absent";
/// A request issue: Codex's cumulative usage gave no verified delta for this request.
pub(crate) const NO_REQUEST_DELTA: &str =
    "cumulative usage has no verified request delta after start/reset";

/// Each issue on `r` that leaves its own usage unknown, with its pricing code.
pub(crate) fn usage_gaps(r: &RequestMeta) -> impl Iterator<Item = (&Text, Code)> {
    r.issues.iter().filter_map(|issue| {
        let code = match &**issue {
            NO_LINKED_USAGE | USAGE_ABSENT => Code::MissingUsage,
            NO_REQUEST_DELTA => Code::UnverifiedCumulativeDelta,
            _ => return None,
        };
        Some((issue, code))
    })
}

/// A request's priced parts and fees, unknown when its own record says usage is missing.
pub(crate) fn request_evidence(r: &Request, mut result: Cost) -> Cost {
    let mut assumptions: IndexSet<String> = result.assumptions.drain(..).collect();
    for issue in &r.issues {
        if !assumptions.contains(&**issue) {
            assumptions.insert(issue.to_string());
        }
    }
    result.assumptions = assumptions.into_iter().collect();
    // Other issues, such as a pricing assumption, stay in `assumptions` only.
    for (issue, code) in usage_gaps(r) {
        result.total_usd = None;
        result.unknown.push(Unknown::Price {
            code,
            reason: issue.to_string(),
        });
    }
    result
}

#[cfg(test)]
#[path = "prices/providers.rs"]
mod providers;

#[cfg(test)]
mod test;
