//! Helpers that keep transcript content out of identifiers, errors and terminal output.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::model::{Id, Location, Millis};

/// The largest settings or config file read whole; one past it is refused rather than
/// read into memory, since a project's files are anyone's to write.
pub const MAX_CONFIG_BYTES: u64 = 64 << 20;

/// The largest Claude Code state file, `.claude.json`, read whole: about the longest string
/// Node holds, so no state file Claude Code itself can read, grown with project history, is
/// refused. Only a caller reading a profile's state file passes it, never a file chosen by
/// its name, since a project's or an environment variable's file could take that name.
pub const MAX_STATE_BYTES: u64 = 512 << 20;

/// Open `path` for reading only when it is a regular file. On Unix it opens without
/// blocking, so a named pipe or a device someone put in its place can't hang the scan;
/// anything but a regular file fails with `InvalidInput`.
pub fn open_regular(path: impl AsRef<std::path::Path>) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    // A regular file ignores the non-blocking flag, so it reads as it otherwise would.
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Read a regular file whole, failing with `FileTooLarge` past `max` bytes instead of
/// holding more, and as [`open_regular`] does on anything else.
pub fn read_regular_capped(
    path: impl AsRef<std::path::Path>,
    max: u64,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = open_regular(path)?;
    let mut bytes = vec![];
    // One byte past the cap tells a file at the cap from one beyond it.
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// The parts of a URL after its `scheme://` that may hold a credential, split apart so a
/// printer can drop or mask them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UrlParts<'a> {
    /// Whether it had userinfo, such as `user:token@`.
    pub userinfo: bool,
    /// The host, any port, and the path.
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub fragment: Option<&'a str>,
}

/// Split what follows a URL's `scheme://`. The userinfo runs to the last `@` before the
/// path, past any `?` or `#` a password may hold unencoded; None when a `?` or `#` before
/// that `@` leaves unclear whether it ends userinfo or sits in a query, so nothing of the
/// URL can safely be printed.
pub fn url_parts(rest: &str) -> Option<UrlParts<'_>> {
    let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
    let (userinfo, rest) = match authority.rfind('@') {
        Some(at) if authority[..at].contains(['?', '#']) => return None,
        Some(at) => (true, &rest[at + 1..]),
        None => (false, rest),
    };
    let (rest, fragment) = match rest.split_once('#') {
        Some((rest, fragment)) => (rest, Some(fragment)),
        None => (rest, None),
    };
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    Some(UrlParts {
        userinfo,
        path,
        query,
        fragment,
    })
}

/// A file name suffix no concurrent writer in this or another process will pick, and no
/// other user can predict to take first.
pub fn unique() -> String {
    use std::hash::{BuildHasher, RandomState};
    #[cfg(test)]
    if let Some(fixed) = UNIQUE.with_borrow(Clone::clone) {
        return fixed;
    }
    let state = RandomState::new();
    format!(
        "{:016x}{:016x}",
        state.hash_one(std::process::id()),
        state.hash_one(std::time::SystemTime::now())
    )
}

#[cfg(test)]
thread_local! {
    /// What [`unique`] returns on this test's thread when set, so a test can put something
    /// where a temporary file would go.
    pub static UNIQUE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// An error whose message is safe for terminal and JSON diagnostics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScanError {
    pub message: String,
    pub location: Option<Location>,
    #[serde(skip)]
    pub kind: FailureKind,
}

/// Failure categories a destination can report without sending its diagnostic text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FailureKind {
    CacheLink,
    Discovery,
    Scan,
    InvalidBilling,
    InvalidJob,
    InvalidWindow,
    Analysis,
    InvalidRanges,
    NotTranscript,
    UnreadableTranscript,
    ChangedTranscript,
    PastEnd,
    Review,
    Write,
    SettingsChanged,
    Advice,
    #[default]
    #[serde(other)]
    Unknown,
}

impl FailureKind {
    /// The coordinator's wording for this category, when it can give more detail.
    pub fn description(self) -> Option<&'static str> {
        Some(match self {
            Self::CacheLink => "could not remove the SSH cache launch link",
            Self::Discovery => "could not discover profiles",
            Self::Scan => "could not scan the profiles",
            Self::InvalidBilling => {
                "the coordinator answered how a profile pays that this host did not list"
            }
            Self::InvalidJob => {
                "the coordinator requested a different job than the destination scanned for"
            }
            Self::InvalidWindow => {
                "the coordinator requested a different window than the destination scanned"
            }
            Self::Analysis => "analysis failed",
            Self::InvalidRanges => "the destination refused the requested line ranges",
            Self::NotTranscript => {
                "the requested file is not a Claude Code or Codex transcript token-max found on the destination"
            }
            Self::UnreadableTranscript => "could not read the requested transcript",
            Self::ChangedTranscript => "the requested transcript changed while it was read",
            Self::PastEnd => "a requested line is past the end of the transcript",
            Self::Review => "could not review the proposed changes",
            Self::Write => "could not write the confirmed changes",
            Self::SettingsChanged => {
                "settings changed while token-max was running; nothing was written on the destination, so run it again"
            }
            Self::Advice => "could not prepare advice",
            Self::Unknown => return None,
        })
    }
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ScanError {}

impl ScanError {
    /// An error without a source location.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            location: None,
            kind: FailureKind::Unknown,
        }
    }
    /// An error at a transcript location.
    pub fn at(message: impl Into<String>, location: Location) -> Self {
        Self {
            location: Some(location),
            ..Self::new(message)
        }
    }

    /// Give this error a category that can be sent without its local wording.
    pub fn with_kind(mut self, kind: FailureKind) -> Self {
        self.kind = kind;
        self
    }
}

/// Accept objects without retaining surrounding content; anything else is empty.
pub fn object(value: &Value) -> &Map<String, Value> {
    static EMPTY: OnceLock<Map<String, Value>> = OnceLock::new();
    match value {
        Value::Object(map) => map,
        _ => EMPTY.get_or_init(Map::new),
    }
}

/// Retain only metadata identifiers, never free-form strings.
pub fn label(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let valid = (1..=160).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:/@<>+-".contains(&b));
    valid.then(|| text.to_string())
}

/// A Codex originator label, admitting spaced client names such as `T3 Code` and
/// `Codex Desktop`.
pub fn originator(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let valid = text.len() <= 64 && text.trim() == text;
    label(&Value::from(text.replace(' ', "_")))
        .filter(|_| valid)
        .map(|_| text.to_string())
}

/// [`identity`] held as its digest.
pub fn digest(value: &str) -> Id {
    Id::Digest(Sha256::digest(value.as_bytes()).into())
}

/// Opaque identifiers prevent accidentally exposing content put in an ID field.
pub fn identity(value: &str) -> String {
    hex(&Sha256::digest(value.as_bytes()))
}

/// Lowercase hexadecimal, two digits a byte.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}").expect("writing to a String");
    }
    out
}

/// The largest integer an f64 holds exactly along with both its neighbors, 2^53 - 1.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Preserve absent counts as unknown and reject corrupt counts.
pub fn count(value: Option<&Value>) -> Result<Option<i64>, ScanError> {
    let invalid = || ScanError::new("invalid token count or duration");
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            if let Some(v) = n.as_u64() {
                return if v <= MAX_SAFE_INTEGER as u64 {
                    Ok(Some(v as i64))
                } else {
                    Err(invalid())
                };
            }
            match n.as_f64() {
                Some(f) if f >= 0.0 && f.fract() == 0.0 && f <= MAX_SAFE_INTEGER as f64 => {
                    Ok(Some(f as i64))
                }
                _ => Err(invalid()),
            }
        }
        Some(_) => Err(invalid()),
    }
}

/// Whether an optional JSON member is set: not absent, null, false, zero or an empty string.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// Recognize recorded instants without date-only timezone guesses.
pub fn timestamp(value: &Value) -> Option<Millis> {
    parse_instant(value.as_str()?)
}

/// Parse an ISO date-time, as local time when no offset is given.
pub fn parse_instant(text: &str) -> Option<Millis> {
    let b = text.as_bytes();
    let shape = b.len() > 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'T';
    if !shape {
        return None;
    }
    if let Ok(ts) = text.parse::<jiff::Timestamp>() {
        return Some(ts.as_millisecond());
    }
    let civil = text.parse::<jiff::civil::DateTime>().ok()?;
    let zoned = civil.to_zoned_datetime(jiff::tz::TimeZone::system()).ok()?;
    Some(zoned.timestamp().as_millisecond())
}

/// Format an instant as UTC with milliseconds, such as `2026-11-01T00:00:00.000Z`.
pub fn iso(millis: Millis) -> String {
    let ts = jiff::Timestamp::from_millisecond(millis).expect("instant in range");
    ts.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Read a required opaque ID without including its value in errors.
pub fn id(value: &Value) -> Result<String, ScanError> {
    match value.as_str() {
        Some(text) if !text.is_empty() => Ok(identity(text)),
        _ => Err(ScanError::new("missing request or session identity")),
    }
}

/// Node's `path.isAbsolute`: on Windows a rooted path such as `/project` counts, as does `C:\\project`.
pub fn is_absolute(path: &str) -> bool {
    if cfg!(windows) {
        let b = path.as_bytes();
        matches!(b.first(), Some(b'/' | b'\\'))
            || (b.len() > 2
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'/' | b'\\'))
    } else {
        path.starts_with('/')
    }
}

/// The local path a `file://` URI names, when it is absolute and UTF-8.
pub(crate) fn file_path(uri: &str) -> Option<String> {
    let path = percent_decode(uri.strip_prefix("file://")?)?;
    // `file:///C:/work` names `C:/work` on Windows.
    let path = match path.strip_prefix('/') {
        Some(drive) if cfg!(windows) && drive.as_bytes().get(1) == Some(&b':') => drive.into(),
        _ => path,
    };
    is_absolute(&path).then_some(path)
}

/// Decode percent escapes, requiring valid escapes and UTF-8.
pub(crate) fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Print file paths without allowing terminal control sequences.
pub fn display(value: &str) -> String {
    terminal_text(&serde_json::to_string(value).expect("strings serialize"))
}

/// Terminal controls and direction overrides, which metadata must never print raw.
pub(crate) fn unsafe_char(c: char) -> bool {
    let code = c as u32;
    code <= 0x1f
        || (0x7f..=0x9f).contains(&code)
        || code == 0x061c
        || code == 0x200e
        || code == 0x200f
        || (0x2028..=0x202e).contains(&code)
        || (0x2066..=0x2069).contains(&code)
}

fn escape(c: char, out: &mut String) {
    out.push_str(&format!("\\u{:04x}", c as u32));
}

/// Escape terminal controls and direction overrides without dropping metadata.
pub fn terminal_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if unsafe_char(c) {
            escape(c, &mut out);
        } else {
            out.push(c);
        }
    }
    out
}

/// A report another host printed, escaped like [`terminal_text`] except for its line breaks
/// and, when `color` is on, the SGR color sequences reports style lines with.
pub fn remote_text(value: &str, color: bool) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(c) = rest.chars().next() {
        let style = rest
            .strip_prefix("\u{1b}[")
            .filter(|_| color)
            .and_then(|tail| {
                let end = tail.find(|c: char| !c.is_ascii_digit() && c != ';')?;
                tail[end..].starts_with('m').then_some(2 + end + 1)
            });
        if let Some(length) = style {
            out.push_str(&rest[..length]);
            rest = &rest[length..];
            continue;
        }
        if c != '\n' && unsafe_char(c) {
            escape(c, &mut out);
        } else {
            out.push(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_hold_digests_compactly_and_print_as_recorded() {
        let hex = identity("event");
        assert_eq!(Id::from(hex.as_str()), digest("event"));
        for text in [
            hex.as_str(),
            "modeled:claude:abc:0",
            &hex.to_uppercase(),
            &hex[1..],
        ] {
            let id = Id::from(text);
            assert_eq!(id.to_string(), text);
        }
        assert!(matches!(Id::from(hex.to_uppercase()), Id::Text(_)));
    }

    #[test]
    fn labels_reject_free_text() {
        assert_eq!(
            label(&json!("claude-opus-5-5")),
            Some("claude-opus-5-5".into())
        );
        assert_eq!(label(&json!("has space")), None);
        assert_eq!(originator(&json!("T3 Code")), Some("T3 Code".into()));
        assert_eq!(originator(&json!(" padded")), None);
        assert_eq!(label(&json!("")), None);
        assert_eq!(label(&json!("x".repeat(161))), None);
        assert_eq!(label(&json!(5)), None);
    }

    #[test]
    fn counts_reject_corrupt_values() {
        assert_eq!(count(None).unwrap(), None);
        assert_eq!(count(Some(&json!(null))).unwrap(), None);
        assert_eq!(count(Some(&json!(5))).unwrap(), Some(5));
        assert_eq!(count(Some(&json!(5.0))).unwrap(), Some(5));
        assert!(count(Some(&json!(-1))).is_err());
        assert!(count(Some(&json!(1.5))).is_err());
        assert!(count(Some(&json!("5"))).is_err());
        assert!(count(Some(&json!(9_007_199_254_740_992u64))).is_err());
    }

    #[test]
    fn timestamps_need_a_time() {
        assert_eq!(
            timestamp(&json!("2026-11-01T00:00:00.000Z")),
            Some(1_793_491_200_000)
        );
        assert_eq!(timestamp(&json!("2026-11-01")), None);
        assert_eq!(timestamp(&json!("garbage")), None);
        assert_eq!(iso(1_793_491_200_000), "2026-11-01T00:00:00.000Z");
    }

    #[test]
    fn terminal_controls_are_escaped() {
        assert_eq!(
            terminal_text("a\u{1b}[31mb\u{202e}"),
            "a\\u001b[31mb\\u202e"
        );
        assert_eq!(display("a\nb"), "\"a\\\\nb\"".replace("\\\\", "\\"));
        assert_eq!(identity("x").len(), 64);
    }

    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_read_and_never_past_the_cap() {
        use std::io::ErrorKind;
        let w = crate::test_support::Workspace::new();
        let file = w.home.join("settings.json");
        std::fs::write(&file, "{}\n\n").unwrap();
        assert_eq!(read_regular_capped(&file, 4).unwrap(), b"{}\n\n");
        let kind = |path: &std::path::Path, max| read_regular_capped(path, max).unwrap_err().kind();
        assert_eq!(kind(&file, 3), ErrorKind::FileTooLarge);
        assert_eq!(kind(&w.home.join("gone"), 4), ErrorKind::NotFound);
        // A named pipe with no writer would block an ordinary open forever, and a device such
        // as `/dev/zero` never ends.
        let pipe = w.home.join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        for path in [&pipe, &w.home, std::path::Path::new("/dev/zero")] {
            assert_eq!(kind(path, 4), ErrorKind::InvalidInput, "{path:?}");
        }
        // As a project's settings file, the pipe fails the scan rather than hanging it.
        let error =
            crate::discovery::settings(pipe.to_str().unwrap(), crate::model::Harness::Claude);
        assert_eq!(error.unwrap_err().message, "cannot read settings");
    }

    #[test]
    fn remote_reports_keep_only_line_breaks_and_colors() {
        let styled = "\u{1b}[1;31mChange\u{1b}[0m\nnext";
        assert_eq!(remote_text(styled, true), styled);
        assert_eq!(
            remote_text(styled, false),
            "\\u001b[1;31mChange\\u001b[0m\nnext"
        );
        // Anything else stays escaped, colors included when they are off.
        for hostile in [
            "\u{1b}]8;;https://invalid\u{7}",
            "\u{1b}[2J",
            "\u{1b}[31",
            "\r\t\u{9b}31m\u{202e}",
        ] {
            assert_eq!(
                remote_text(hostile, true),
                terminal_text(hostile),
                "{hostile:?}"
            );
        }
    }
}
