//! The price catalog's data: its types, the models.dev JSON they parse from, and the revision
//! that names them.
//!
//! Shared by `build.rs`, which parses, encodes and names the bundled snapshot, so a run neither
//! parses its JSON nor hashes its models. What it decides is part of `fingerprint::pricing_rules`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json::{label, object, truthy};

/// Each provider's models in name order, so an encoding of them never depends on a hasher.
pub type Models = BTreeMap<String, BTreeMap<String, ModelPrice>>;

/// Dollars per million tokens; absent rates stay unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rates {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub read: Option<f64>,
    pub write: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tier {
    pub size: f64,
    pub rates: Rates,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    pub base: Rates,
    pub tiers: Vec<Tier>,
    pub legacy: Option<Rates>,
    pub invalid: bool,
    /// The catalog's model family, such as `claude-haiku`.
    pub family: Option<String>,
    /// The ISO release date, which orders a family's models.
    pub release: Option<String>,
    /// Not deprecated, replies in text and calls tools, so it could run an agent.
    pub agentic: bool,
    /// The context window in tokens, which an Antigravity percentage threshold resolves
    /// against.
    #[serde(default)]
    pub context: Option<u64>,
}

fn rate(value: Option<&Value>) -> Result<Option<f64>, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.is_finite() && f >= 0.0 => Ok(Some(f)),
            _ => Err("invalid price catalog rate"),
        },
        Some(_) => Err("invalid price catalog rate"),
    }
}

/// Dollars per million tokens no real model charges, so a larger rate is a malformed catalog
/// rather than a price; it keeps every charge far inside `Usd`'s range.
const MAX_RATE: f64 = 1e6;

fn rates(value: &Value) -> Result<Rates, &'static str> {
    let c = object(value);
    let price = |key| match rate(c.get(key))? {
        Some(r) if r > MAX_RATE => Err("price catalog rate out of range"),
        r => Ok(r),
    };
    Ok(Rates {
        input: price("input")?,
        output: price("output")?,
        read: price("cache_read")?,
        write: price("cache_write")?,
    })
}

pub fn model_price(value: &Value) -> Result<ModelPrice, &'static str> {
    let cost = object(value).get("cost").unwrap_or(&Value::Null);
    let fields = object(cost);
    let mut tiers = Vec::new();
    let mut invalid = false;
    if let Some(list) = fields.get("tiers") {
        let Value::Array(list) = list else {
            return Err("invalid price catalog tiers");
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

/// Why a catalog could not be read: a validation error, or a stream failure the caller describes.
pub enum Failure {
    Invalid(&'static str),
    Io,
}

impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Failure::Io
    }
}

#[derive(Default)]
struct Parsed {
    models: Models,
    error: Option<&'static str>,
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
pub fn parse<'de>(
    mut json: serde_json::Deserializer<impl serde_json::de::Read<'de>>,
) -> Result<Models, Failure> {
    let mut parsed = Parsed::default();
    let result = Walk {
        parsed: &mut parsed,
        level: Level::Root,
    }
    .deserialize(&mut json)
    .and_then(|()| json.end());
    if let Some(error) = parsed.error {
        return Err(Failure::Invalid(error));
    }
    match result {
        // Stream failures belong to the file/fetch diagnostic, not JSON validation.
        Err(error) if error.is_io() => return Err(Failure::Io),
        Err(_) => return Err(Failure::Invalid("invalid public price catalog")),
        Ok(()) => {}
    }
    if parsed.models.is_empty() {
        return Err(Failure::Invalid("public price catalog contains no models"));
    }
    Ok(parsed.models)
}

/// Sixteen hex digits naming `models`, which must serialize in name order, under the pricing
/// rules whose digest is `rules`. `known` is the bundled snapshot's providers for a file
/// catalog, and none for the bundled one, which is its own provider list.
pub fn revision(rules: &str, known: Option<&BTreeSet<&str>>, models: &impl Serialize) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    // The rules digest and flag have fixed lengths and the JSON delimits itself, so no
    // field can shift into another.
    hash.update(rules);
    hash.update([u8::from(known.is_none())]);
    hash.update(serde_json::to_vec(&(known, models)).expect("prices serialize"));
    let digest = hash.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}
