//! Claude Code's `availableModels` allowlist: the list the settings read now give, and
//! whether it permits a model a `vibes` card would suggest, by Claude Code's matching rules
//! (https://code.claude.com/docs/en/model-config#restrict-model-selection).

use serde_json::Value;

use crate::controls::SettingsScope;
use crate::model::Allowlist;

/// The setting that holds the allowlist.
const KEY: &str = "availableModels";

/// Managed keys that block models the list permits, which token-max detects but doesn't
/// resolve; Claude Code reads them from managed settings only.
const UNRESOLVED: [&str; 2] = ["deniedModels", "availableModelsMatch"];

/// The model families an entry or an alias can name.
const FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// Resolve the allowlist from `scopes`, lowest precedence first, where the scope whose file
/// is `managed_file` is the managed one. `remote` is Claude Code's cache of the admin
/// console's settings, with its file. None when no settings file sets a list.
pub fn control(
    scopes: &[SettingsScope],
    managed_file: &str,
    remote: SettingsScope,
) -> Option<Allowlist> {
    let sets = |s: &SettingsScope, key: &str| s.config.get(key).is_some_and(|v| !v.is_null());
    // The admin console outranks the managed file, and its cache may be stale, so a list
    // there leaves what Claude Code applies unknown.
    if let Some(key) = [KEY]
        .into_iter()
        .chain(UNRESOLVED)
        .find(|k| sets(&remote, k))
    {
        return Some(Allowlist::Unknown(format!(
            "the admin console's settings, cached in {}, set {key}, which token-max doesn't resolve",
            remote.file
        )));
    }
    // Claude Code takes one managed source: a nonempty admin-console policy replaces the
    // managed file, whose keys then apply nowhere, while user and project lists still do.
    let managed = scopes
        .iter()
        .find(|s| s.file == managed_file)
        .filter(|_| remote.config.is_empty());
    if let Some((m, key)) =
        managed.and_then(|m| UNRESOLVED.into_iter().find(|k| sets(m, k)).map(|k| (m, k)))
    {
        return Some(Allowlist::Unknown(format!(
            "{}:{key} holds back models the list permits, which token-max doesn't resolve",
            m.file
        )));
    }
    let set = |s: &&SettingsScope| sets(s, KEY);
    // A managed list alone applies; otherwise user, project and local lists concatenate.
    let mut sources: Vec<&SettingsScope> = vec![];
    match managed {
        Some(managed) if set(&managed) => sources.push(managed),
        _ => {
            for scope in scopes.iter().filter(|s| s.file != managed_file).filter(set) {
                // A checkout's root and its session's directory can name one local file.
                if !sources
                    .iter()
                    .any(|s| crate::discovery::same_file(s.file, scope.file))
                {
                    sources.push(scope);
                }
            }
        }
    }
    if sources.is_empty() {
        return None;
    }
    let mut entries: Vec<String> = vec![];
    for s in &sources {
        let Some(list) = names(&s.config[KEY]) else {
            return Some(Allowlist::Unknown(format!(
                "{}:{KEY} is not a list of model names",
                s.file
            )));
        };
        for entry in list {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    Some(Allowlist::Read {
        entries,
        owners: sources
            .iter()
            .map(|s| format!("{}:{KEY}", s.file))
            .collect(),
    })
}

/// A list of strings, or None for any other value.
fn names(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(String::from))
        .collect()
}

/// What an allowlist makes of a model a card would name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The model runs as named.
    Permitted,
    /// An alias whose family the list narrows to these entries: on the Anthropic API it runs
    /// as the newest version they permit.
    Narrowed(Vec<String>),
    /// The list blocks it, with why, naming the setting.
    Blocked(String),
    /// Whether the list permits it is unknown, and why.
    Unknown(String),
}

/// How an entry matches, once normalized.
enum Entry<'a> {
    /// A family alias, which permits the whole family unless a specific entry names it.
    Family(&'static str),
    /// A version prefix or full model ID in a family, which permits itself and the IDs
    /// that extend it by segments.
    Specific(&'static str, &'a str),
    /// Anything else, such as a provider's model ID, which token-max can't match and never
    /// shows.
    Opaque,
}

fn entry(name: &str) -> Entry<'_> {
    if let Some(family) = FAMILIES.iter().find(|f| **f == name) {
        return Entry::Family(family);
    }
    // Only a well-formed ID is shown as a version; anything else could be a pasted secret.
    match name
        .strip_prefix("claude-")
        .and_then(|rest| rest.split('-').next())
        .and_then(|f| FAMILIES.iter().find(|family| **family == f))
    {
        Some(family) if crate::advisor::recognized(name) => Entry::Specific(family, name),
        _ => Entry::Opaque,
    }
}

/// The family of a model a card names, an alias or a `claude-<family>-` ID, and whether it
/// is an alias.
fn family(model: &str) -> Option<(&'static str, bool)> {
    match entry(model) {
        Entry::Family(f) => Some((f, true)),
        Entry::Specific(f, _) => Some((f, false)),
        Entry::Opaque => None,
    }
}

impl Allowlist {
    /// What the list makes of `model`, an alias or a Claude model ID, as Claude Code reads
    /// one: in any case and without a context-window suffix.
    pub(crate) fn verdict(&self, model: &str) -> Verdict {
        let (entries, owners) = match self {
            Allowlist::Unknown(why) => return Verdict::Unknown(why.clone()),
            Allowlist::Read { entries, owners } => (entries, owners),
        };
        let model = crate::advisor::normalize(model);
        let normalized: Vec<String> = entries
            .iter()
            .map(|e| crate::advisor::normalize(e))
            .collect();
        let parsed: Vec<Entry> = normalized.iter().map(|e| entry(e)).collect();
        // The setting, as a reason names it.
        let setting = match owners.as_slice() {
            [one] => one.clone(),
            many => format!(
                "{KEY}, set in {},",
                many.iter()
                    .map(|o| o.strip_suffix(&format!(":{KEY}")).unwrap_or(o))
                    .collect::<Vec<_>>()
                    .join(" and ")
            ),
        };
        let blocked = || {
            Verdict::Blocked(if entries.is_empty() {
                format!("{setting} is empty, which blocks every model a setting names")
            } else {
                format!("{setting} excludes it")
            })
        };
        let opaque = parsed.iter().any(|e| matches!(e, Entry::Opaque));
        let unknown = || {
            Verdict::Unknown(format!(
                "{setting} lists an entry token-max can't match to a model"
            ))
        };
        let Some((family, alias)) = family(&model) else {
            return if opaque { unknown() } else { blocked() };
        };
        // A specific entry in the family turns off its family entry.
        let specific: Vec<&str> = parsed
            .iter()
            .filter_map(|e| match e {
                Entry::Specific(f, name) if *f == family => Some(*name),
                _ => None,
            })
            .collect();
        let wildcard = specific.is_empty()
            && parsed
                .iter()
                .any(|e| matches!(e, Entry::Family(f) if *f == family));
        if alias {
            // An entry token-max can't read may permit another version of the family.
            if !specific.is_empty() && !opaque {
                return Verdict::Narrowed(specific.iter().map(|s| s.to_string()).collect());
            }
        } else if specific
            .iter()
            .any(|e| model == *e || model.starts_with(&format!("{e}-")))
        {
            return Verdict::Permitted;
        }
        // An entry token-max can't read may name this family, which would turn its family
        // entry off, or permit the model itself.
        if opaque {
            return unknown();
        }
        if wildcard {
            return Verdict::Permitted;
        }
        blocked()
    }
}

/// Whether some entry of `entries`, a narrowed alias's, permits a version Claude Code's
/// pairing table takes as `main`'s advisor, or may: a version prefix such as
/// `claude-opus-5` reaches every minor version of its major.
pub(crate) fn pairs(main: &str, entries: &[String]) -> bool {
    entries.iter().any(|e| {
        let ceiling = match e.split('-').count() {
            3 => format!("{e}-99"),
            _ => e.clone(),
        };
        crate::advisor::accepts(main, &ceiling) != Some(false)
    })
}

#[cfg(test)]
mod test;
