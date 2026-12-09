//! agy's version ordering for skill packages named in a manifest.

use std::cmp::Reverse;

use super::{Place, config, is_file, join};
use crate::safe::ScanError;

/// agy compares numeric components, padding them with zeros, then prerelease components.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Version<'a> {
    core: Vec<u64>,
    release: Release<'a>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Release<'a> {
    Prerelease(Vec<Identifier<'a>>),
    Final,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Identifier<'a> {
    Number(u64),
    Text(&'a str),
}

impl<'a> Version<'a> {
    /// agy's comparison accepts short cores, leading zeros and a v prefix.
    pub(super) fn parse(name: &'a str) -> Option<Self> {
        let name = name.trim();
        let name = name
            .strip_prefix(['v', 'V'])
            .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            .unwrap_or(name);
        let name = name.split('+').next()?;
        let (core, prerelease) = name
            .split_once('-')
            .map_or((name, ""), |(core, pre)| (core, pre));
        let mut core: Vec<u64> = core
            .split('.')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        while core.last() == Some(&0) {
            core.pop();
        }
        let release = if prerelease.is_empty() {
            Release::Final
        } else {
            let parts = prerelease
                .split('.')
                .map(|part| {
                    part.parse()
                        .map_or(Identifier::Text(part), Identifier::Number)
                })
                .collect();
            Release::Prerelease(parts)
        };
        Some(Self { core, release })
    }
}

/// The stable channel from `channels.json`, else the highest version with a confined SKILL.md.
pub(super) fn select(
    package: &str,
    names: &[String],
    place: &Place<'_>,
) -> Result<Option<String>, ScanError> {
    let mut versions = vec![];
    for name in names {
        if let Some(version) = Version::parse(name) {
            let file = join(&[package, name, "SKILL.md"]);
            if place.allows(&file) && is_file(&file)? {
                versions.push((version, name));
            }
        }
    }
    if versions.is_empty() {
        return Ok(None);
    }
    let channels = join(&[package, "channels.json"]);
    let stable = if place.allows(&channels) {
        config(&channels)?
            .get("stable")
            .and_then(serde_json::Value::as_str)
            .map(|name| name.trim().to_string())
    } else {
        None
    };
    Ok(versions
        .into_iter()
        .map(|(version, name)| (stable.as_ref() == Some(name), version, Reverse(name)))
        .max()
        .map(|(_, _, Reverse(name))| name.clone()))
}
