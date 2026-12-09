//! agy's version ordering for skill packages named in a manifest.

use std::cmp::Reverse;

use super::{Place, is_file, join};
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

/// One selected version, or numeric children of a mixed directory that load individually.
pub(super) enum Versions {
    Selected(String),
    Unselected(Vec<String>),
}

/// The stable channel from `channels.json`, else the highest version of a package.
pub(super) fn select(
    package: &str,
    names: &[String],
    place: &Place<'_>,
) -> Result<Versions, ScanError> {
    if is_file(&join(&[package, "SKILL.md"]))? {
        return Ok(Versions::Unselected(vec![]));
    }
    let mut versions = vec![];
    let mut mixed = false;
    for name in names {
        let file = join(&[package, name, "SKILL.md"]);
        if place.allows(&file) && is_file(&file)? {
            match Version::parse(name) {
                Some(version) => versions.push((version, name)),
                None => mixed = true,
            }
        }
    }
    if mixed || versions.is_empty() {
        return Ok(Versions::Unselected(
            versions.into_iter().map(|(_, name)| name.clone()).collect(),
        ));
    }
    let channels = join(&[package, "channels.json"]);
    #[derive(serde::Deserialize)]
    struct Channels {
        stable: Option<String>,
    }
    // agy falls back to numeric ordering when the optional channel map is unreadable.
    let stable = place
        .allows(&channels)
        .then(|| crate::safe::read_regular_capped(&channels, crate::safe::MAX_CONFIG_BYTES).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Channels>(&bytes).ok())
        .and_then(|channels| channels.stable);
    let version = versions
        .into_iter()
        .map(|(version, name)| {
            (
                stable.as_deref().map(str::trim) == Some(name.as_str()),
                version,
                Reverse(name),
            )
        })
        .max()
        .map(|(_, _, Reverse(name))| name.clone());
    Ok(match version {
        Some(version) => Versions::Selected(version),
        None => Versions::Unselected(vec![]),
    })
}
