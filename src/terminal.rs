//! Terminal layout by display cells, and the SGR styles text is drawn in.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

/// Size of this stream's terminal. Crossterm's size may come from a different stream.
#[cfg(unix)]
pub(crate) fn stream_size(
    stream: &(impl std::os::fd::AsRawFd + std::io::IsTerminal),
) -> Option<(usize, usize)> {
    if !stream.is_terminal() {
        return None;
    }
    let mut size = std::mem::MaybeUninit::<libc::winsize>::uninit();
    // SAFETY: TIOCGWINSZ writes a winsize to the supplied pointer on success.
    let size = unsafe {
        if libc::ioctl(stream.as_raw_fd(), libc::TIOCGWINSZ, size.as_mut_ptr()) != 0 {
            return None;
        }
        size.assume_init()
    };
    (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col.into(), size.ws_row.into()))
}

/// Size of this stream's visible console window.
#[cfg(windows)]
pub(crate) fn stream_size(stream: &impl winapi_util::AsHandleRef) -> Option<(usize, usize)> {
    let rect = winapi_util::console::screen_buffer_info(stream)
        .ok()?
        .window_rect();
    Some((
        (rect.right - rect.left + 1) as usize,
        (rect.bottom - rect.top + 1) as usize,
    ))
}

/// Bold text's SGR attribute.
pub(crate) const BOLD: &str = "1";
/// Dim text's SGR attribute.
pub(crate) const DIM: &str = "2";
/// Red text's SGR attribute, for a recommended change.
pub(crate) const RED: &str = "31";
/// Green text's SGR attribute, for a saving or a setting to keep.
pub(crate) const GREEN: &str = "32";
/// Yellow text's SGR attribute, for an advisory.
pub(crate) const YELLOW: &str = "33";
/// Magenta text's SGR attribute, the brand's violet.
pub(crate) const BRAND: &str = "35";
/// The sequence that ends every style.
pub(crate) const RESET: &str = "\x1b[0m";

/// How styled output draws: in color or not, and with Unicode glyphs or ASCII.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Look {
    pub color: bool,
    pub unicode: bool,
}

/// `text` in SGR `style`, such as `RED` or "1;32"; as it is without `color` or a style.
pub(crate) fn paint(text: &str, style: &str, color: bool) -> String {
    if color && !style.is_empty() {
        format!("\x1b[{style}m{text}{RESET}")
    } else {
        text.to_string()
    }
}

/// A bar `width` cells wide, its first `ratio` filled in `style` and the rest dim. Any ratio
/// above zero fills at least one cell, so a small figure still shows.
pub(crate) fn bar(ratio: f64, width: usize, style: &str, look: Look) -> String {
    let ratio = if ratio.is_nan() {
        0.0
    } else {
        ratio.clamp(0.0, 1.0)
    };
    let filled = ((ratio * width as f64).round() as usize)
        .max(usize::from(ratio > 0.0))
        .min(width);
    let (fill, rest) = if look.unicode {
        ("█", "░")
    } else {
        ("#", ".")
    };
    format!(
        "{}{}",
        paint(&fill.repeat(filled), style, look.color),
        paint(&rest.repeat(width - filled), DIM, look.color)
    )
}

/// A piece of text styled with escape sequences, as [`tokens`] splits it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Token<'a> {
    /// Text up to the next escape sequence.
    Text(&'a str),
    /// An SGR sequence, such as "\x1b[31m", and whether it ends every style.
    Sgr { seq: &'a str, reset: bool },
    /// Any other CSI sequence, which also takes no cells.
    Csi(&'a str),
}

/// `text` split into its escape sequences and the text between them. A CSI sequence runs from
/// its "\x1b[" through its final letter, or to the end when it has none.
pub(crate) fn tokens(text: &str) -> impl Iterator<Item = Token<'_>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let Some(tail) = rest.strip_prefix("\x1b[") else {
            let end = rest.find("\x1b[").unwrap_or(rest.len());
            let (text, after) = rest.split_at(end);
            rest = after;
            return Some(Token::Text(text));
        };
        let end = tail
            .find(|c: char| c.is_ascii_alphabetic())
            .map_or(rest.len(), |at| 2 + at + 1);
        let (seq, after) = rest.split_at(end);
        rest = after;
        Some(match seq.strip_suffix('m') {
            Some(params) => {
                let code = &params[2..];
                Token::Sgr {
                    seq,
                    reset: code.is_empty() || code == "0",
                }
            }
            None => Token::Csi(seq),
        })
    })
}

/// Display cell width of `s`, ignoring ANSI SGR escape sequences.
pub(crate) fn ansi_cells(s: &str) -> usize {
    let plain: String = tokens(s)
        .filter_map(|t| match t {
            Token::Text(text) => Some(text),
            _ => None,
        })
        .collect();
    cells(&plain)
}

/// Pad an ANSI-styled string on the right to exactly `target_cells` display cells, clipping if wider.
pub(crate) fn pad_ansi(s: &str, target_cells: usize) -> String {
    let trimmed = trim_ansi(s, target_cells);
    let used = ansi_cells(&trimmed);
    if used < target_cells {
        format!("{trimmed}{}", " ".repeat(target_cells - used))
    } else {
        trimmed
    }
}

/// Split an ANSI-styled line into rows of at most `max_cells` cells, so none of it is cut
/// off; each row closes the style it ends in and the next reopens it.
pub(crate) fn wrap_ansi(s: &str, max_cells: usize) -> Vec<String> {
    let max_cells = max_cells.max(1);
    let mut rows = vec![];
    let mut row = String::new();
    let mut used = 0usize;
    // The SGR sequences in effect since the last reset.
    let mut active = String::new();
    for token in tokens(s) {
        let text = match token {
            Token::Text(text) => text,
            Token::Sgr { seq, reset } => {
                if reset {
                    active.clear();
                } else {
                    active.push_str(seq);
                }
                row.push_str(seq);
                continue;
            }
            Token::Csi(seq) => {
                row.push_str(seq);
                continue;
            }
        };
        for cluster in text.graphemes(true) {
            let w = cells(cluster);
            if used + w > max_cells && used > 0 {
                if !active.is_empty() {
                    row.push_str(RESET);
                }
                rows.push(std::mem::take(&mut row));
                row.push_str(&active);
                used = 0;
            }
            row.push_str(cluster);
            used += w;
        }
    }
    rows.push(row);
    rows
}

/// Clip an ANSI-styled string to at most `max_cells` display cells, closing any open SGR sequence.
pub(crate) fn trim_ansi(s: &str, max_cells: usize) -> String {
    if ansi_cells(s) <= max_cells {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut used = 0usize;
    let mut in_style = false;
    'cut: for token in tokens(s) {
        match token {
            Token::Text(text) => {
                for cluster in text.graphemes(true) {
                    let w = cells(cluster);
                    if used + w > max_cells {
                        break 'cut;
                    }
                    out.push_str(cluster);
                    used += w;
                }
            }
            Token::Sgr { seq, reset } => {
                out.push_str(seq);
                in_style = !reset;
            }
            Token::Csi(seq) => out.push_str(seq),
        }
    }
    if in_style {
        out.push_str(RESET);
    }
    out
}

/// How to wrap: without a width, lines are only indented.
#[derive(Clone, Copy, Debug, Default)]
pub struct WrapOptions {
    pub width: Option<usize>,
    /// Extra indent added to each line's own leading spaces.
    pub indent: usize,
    /// Indent for continuation rows, when narrower than the width; otherwise rows keep the first row's indent.
    pub continuation: Option<usize>,
}

/// The cell width of a non-emoji character: wide and fullwidth take two, ambiguous ones take one.
fn char_cells(c: char) -> usize {
    if c.width() == Some(2) { 2 } else { 1 }
}

/// Format characters that are not default-ignorable, such as Arabic number signs; they print nothing either.
fn visible_format(c: char) -> bool {
    matches!(c,
        '\u{600}'..='\u{605}'
        | '\u{6dd}'
        | '\u{70f}'
        | '\u{890}'..='\u{891}'
        | '\u{8e2}'
        | '\u{fff9}'..='\u{fffb}'
        | '\u{110bd}'
        | '\u{110cd}'
        | '\u{13430}'..='\u{1343f}')
}

/// Hangul medial vowels and final consonants, which have no width of their own once joined.
fn jamo(c: char) -> bool {
    matches!(c, '\u{1160}'..='\u{11ff}' | '\u{d7b0}'..='\u{d7ff}')
}

/// Controls, format characters, non-spacing marks and default-ignorable characters print nothing.
fn non_printing(c: char) -> bool {
    c.is_control() || (c.width() == Some(0) && !jamo(c)) || visible_format(c)
}

/// Indic virama linkers, after which a consonant joins the same cluster as a conjunct.
fn linker(c: char) -> bool {
    matches!(
        c,
        '\u{94d}' | '\u{9cd}' | '\u{acd}' | '\u{b4d}' | '\u{c4d}' | '\u{d4d}'
    )
}

/// An approximation of `Extended_Pictographic`: the symbol and emoji blocks that join with ZWJ.
fn pictographic(c: char) -> bool {
    matches!(c,
        '\u{a9}' | '\u{ae}' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2190}'..='\u{2bff}'
        | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}'
        | '\u{1f000}'..='\u{1faff}')
}

/// Terminal cells for one grapheme cluster, following `string-width`.
fn cluster_cells(cluster: &str) -> usize {
    let chars: Vec<char> = cluster.chars().collect();
    let Some(start) = chars.iter().position(|c| !non_printing(*c)) else {
        return 0;
    };
    let base = chars[start];
    let regional = |c: &char| ('\u{1f1e6}'..='\u{1f1ff}').contains(c);
    // A cluster that is exactly an emoji renders as one double-width glyph:
    // a flag, a keycap, or a presentation sequence.
    let emoji = match chars.as_slice() {
        [a, b] if regional(a) && regional(b) => true,
        [key, '\u{20e3}'] | [key, '\u{fe0f}', '\u{20e3}'] => {
            key.is_ascii_digit() || *key == '#' || *key == '*'
        }
        [first, rest @ ..] => {
            *first == base
                && rest.contains(&'\u{fe0f}')
                && unicode_width::UnicodeWidthStr::width(cluster) >= 2
        }
        [] => false,
    };
    // ZWJ joins two pictographs into one glyph wherever they sit in the cluster.
    let joined =
        chars.contains(&'\u{200d}') && chars.iter().filter(|c| pictographic(**c)).count() >= 2;
    if emoji || joined {
        return 2;
    }
    // Spacing marks and halfwidth/fullwidth forms keep their own cells after
    // the base. Other printing characters in a cluster are conjunct consonants
    // after a virama, or Thai and Lao SARA AM, which share the base's cells.
    let mut cells = char_cells(base);
    let mut linked = false;
    for &c in &chars[start + 1..] {
        if ('\u{ff00}'..='\u{ffef}').contains(&c) {
            cells += char_cells(c);
        } else if linker(c) {
            linked = true;
        } else if c.width() == Some(1) {
            if !linked && c != '\u{e33}' && c != '\u{eb3}' {
                cells += 1;
            }
            linked = false;
        }
    }
    cells
}

/// The terminal cells `text` takes on one row.
pub fn cells(text: &str) -> usize {
    text.graphemes(true).map(cluster_cells).sum()
}

/// `text` cut to at most `columns` cells, keeping whole grapheme clusters.
pub fn fit(text: &str, columns: usize) -> &str {
    let mut used = 0;
    for (at, cluster) in text.grapheme_indices(true) {
        used += cluster_cells(cluster);
        if used > columns {
            return &text[..at];
        }
    }
    text
}

/// Wrap plain text by terminal cells without normalizing Unicode or shortening words.
///
/// Input must already be free of terminal escapes, such as text passed through `safe::terminal_text`.
pub fn wrap_text(text: &str, options: WrapOptions) -> String {
    text.split('\n')
        .map(|input| wrap_line(input, options))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Wrap spans of text, each with its SGR attribute such as "31" or none (""), and style each
/// span's characters on every row it lands on; without `color`, only wrap.
///
/// Spans must already be free of terminal escapes, as `wrap_text` requires.
pub fn wrap_spans(spans: &[(&str, &str)], options: WrapOptions, color: bool) -> String {
    let text: String = spans.iter().map(|(text, _)| *text).collect();
    let wrapped = wrap_text(&text, options);
    if !color {
        return wrapped;
    }
    // Wrapping only adds and drops spaces and line breaks, so every other character keeps
    // its order and takes the style of the span it came from.
    let mut styles = spans
        .iter()
        .flat_map(|(text, style)| text.chars().map(move |c| (c, *style)))
        .filter(|(c, _)| !matches!(c, ' ' | '\n'));
    let mut out = String::new();
    let mut open = "";
    // Spaces wait for the next character, so a style ends before them when it changes.
    let mut spaces = 0;
    for c in wrapped.chars() {
        match c {
            '\n' => {
                if !open.is_empty() {
                    out.push_str(RESET);
                    open = "";
                }
                out.push_str(&" ".repeat(spaces));
                spaces = 0;
                out.push('\n');
            }
            ' ' => spaces += 1,
            _ => {
                let (_, style) = styles.next().expect("wrapping keeps every character");
                if style != open && !open.is_empty() {
                    out.push_str(RESET);
                }
                out.push_str(&" ".repeat(spaces));
                spaces = 0;
                if style != open {
                    if !style.is_empty() {
                        out.push_str(&format!("\x1b[{style}m"));
                    }
                    open = style;
                }
                out.push(c);
            }
        }
    }
    if !open.is_empty() {
        out.push_str(RESET);
    }
    out.push_str(&" ".repeat(spaces));
    out
}

/// Spans of text that may hold terminal controls, such as a file's name, escaped with
/// `safe::terminal_text`, then wrapped and styled as [`wrap_spans`] does.
pub(crate) fn wrap_escaped<T: AsRef<str>>(
    spans: &[(T, &str)],
    options: WrapOptions,
    color: bool,
) -> String {
    let escaped: Vec<(String, &str)> = spans
        .iter()
        .map(|(text, style)| (crate::safe::terminal_text(text.as_ref()), *style))
        .collect();
    let escaped: Vec<(&str, &str)> = escaped.iter().map(|(t, s)| (t.as_str(), *s)).collect();
    wrap_spans(&escaped, options, color)
}

fn wrap_line(input: &str, options: WrapOptions) -> String {
    let leading = input.len() - input.trim_start_matches(' ').len();
    let Some(width) = options.width else {
        return format!("{}{input}", " ".repeat(options.indent));
    };
    let width = width.max(1);
    let indent = leading + options.indent;
    let first = " ".repeat(indent.min(width.saturating_sub(2)));
    let continuation = match options.continuation {
        Some(n) if n < width => " ".repeat(n),
        _ => first.clone(),
    };
    let mut padding = first;
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    let mut cells = 0;
    let mut spaces = 0;
    let mut flush = |padding: &mut String, row: &mut String, cells: &mut usize| {
        rows.push(format!("{padding}{row}"));
        padding.clone_from(&continuation);
        row.clear();
        *cells = 0;
    };
    for word in input[leading..].split(' ') {
        // Each separator contributes one space; runs of spaces collapse into the pending gap.
        if word.is_empty() {
            spaces += 1;
            continue;
        }
        let clusters: Vec<(&str, usize)> = word
            .graphemes(true)
            .map(|g| (g, cluster_cells(g)))
            .collect();
        let size: usize = clusters.iter().map(|(_, n)| n).sum();
        let columns = width - padding.len();
        if !row.is_empty() && cells + spaces + size > columns {
            flush(&mut padding, &mut row, &mut cells);
            spaces = 0;
        }
        row.push_str(&" ".repeat(spaces));
        cells += spaces;
        spaces = 1;
        for (cluster, size) in clusters {
            if cells > 0 && cells + size > width - padding.len() {
                flush(&mut padding, &mut row, &mut cells);
            }
            row.push_str(cluster);
            cells += size;
        }
    }
    flush(&mut padding, &mut row, &mut cells);
    rows.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_diff_wrap_and_trim_keep_emoji_graphemes_whole() {
        let emoji = "👩‍💻";
        let styled = paint(&format!("a{emoji}b"), GREEN, true);
        assert_eq!(ansi_cells(&styled), 4);
        assert_eq!(
            wrap_ansi(&styled, 3),
            [
                paint(&format!("a{emoji}"), GREEN, true),
                paint("b", GREEN, true)
            ]
        );
        assert_eq!(
            trim_ansi(&styled, 3),
            paint(&format!("a{emoji}"), GREEN, true)
        );
        assert_eq!(
            pad_ansi(&styled, 2),
            format!("{} ", paint("a", GREEN, true))
        );
    }

    #[test]
    fn a_long_diff_line_wraps_whole() {
        let long = format!(
            "{} tail",
            paint(&format!("+ \"{}\"", "x".repeat(230)), GREEN, true)
        );
        let rows = wrap_ansi(&long, 80);
        assert_eq!(rows.len(), 3);
        let plain = |s: &str| {
            tokens(s)
                .filter_map(|t| match t {
                    Token::Text(text) => Some(text.to_string()),
                    _ => None,
                })
                .collect::<String>()
        };
        assert!(rows.iter().all(|r| ansi_cells(r) <= 80), "{rows:?}");
        assert_eq!(
            rows.iter().map(|r| plain(r)).collect::<String>(),
            plain(&long)
        );
        // A row ending inside the style closes it, and the next reopens it.
        assert!(
            rows[0].ends_with(RESET) && rows[1].starts_with("\x1b[32m"),
            "{rows:?}"
        );
    }

    fn wrap(text: &str, width: usize) -> String {
        wrap_text(
            text,
            WrapOptions {
                width: Some(width),
                ..Default::default()
            },
        )
    }

    #[test]
    fn fitting_keeps_whole_clusters() {
        assert_eq!(fit("token-max: Scanning", 9), "token-max");
        assert_eq!(fit("ab", 9), "ab");
        assert_eq!(fit("漢字", 3), "漢");
        // Half a flag is a different symbol, so a cut never splits one.
        assert_eq!(fit("a🇺🇸", 2), "a");
    }

    #[test]
    fn widths_follow_terminal_cells() {
        assert_eq!(cluster_cells("a"), 1);
        assert_eq!(cluster_cells("e\u{301}"), 1);
        assert_eq!(cluster_cells("漢"), 2);
        assert_eq!(cluster_cells("😀"), 2);
        assert_eq!(cluster_cells("👨\u{200d}👩\u{200d}👧"), 2);
        assert_eq!(cluster_cells("🇯🇵"), 2);
        assert_eq!(cluster_cells("❤\u{fe0f}"), 2);
        assert_eq!(cluster_cells("1\u{20e3}"), 2);
        assert_eq!(cluster_cells("ｶﾞ"), 2);
        assert_eq!(cluster_cells("\u{200b}"), 0);
        assert_eq!(cluster_cells("é"), 1);
    }

    #[test]
    fn words_wrap_at_cells_and_long_words_hard_wrap() {
        assert_eq!(wrap("aaa bbb ccc", 7), "aaa bbb\nccc");
        assert_eq!(wrap("abcdefghij", 4), "abcd\nefgh\nij");
        assert_eq!(wrap("漢字漢字", 5), "漢字\n漢字");
        assert_eq!(wrap("a  b", 10), "a  b");
        assert_eq!(wrap("a b   ", 10), "a b");
        assert_eq!(wrap("", 10), "");
        assert_eq!(wrap("one\ntwo", 10), "one\ntwo");
    }

    #[test]
    fn indents_keep_leading_spaces_and_continuations() {
        assert_eq!(wrap("  aaa bbb", 7), "  aaa\n  bbb");
        assert_eq!(
            wrap_text(
                "x aaa bbb",
                WrapOptions {
                    width: Some(6),
                    indent: 1,
                    continuation: Some(3),
                }
            ),
            " x aaa\n   bbb"
        );
        // Indents never leave fewer than two columns.
        assert_eq!(
            wrap_text(
                "abc",
                WrapOptions {
                    width: Some(4),
                    indent: 10,
                    continuation: None,
                }
            ),
            "  ab\n  c"
        );
        // A continuation at or beyond the width keeps the first row's indent.
        assert_eq!(
            wrap_text(
                "aa bb",
                WrapOptions {
                    width: Some(3),
                    indent: 1,
                    continuation: Some(3),
                }
            ),
            " aa\n bb"
        );
        assert_eq!(wrap("ab", 0), "a\nb");
        assert_eq!(
            wrap_text(
                "  a",
                WrapOptions {
                    indent: 2,
                    ..Default::default()
                }
            ),
            "    a"
        );
    }

    /// `text` without SGR sequences.
    fn unstyled(text: &str) -> String {
        tokens(text)
            .filter_map(|t| match t {
                Token::Text(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn tokens_split_escapes_from_text() {
        let styled = "a\x1b[1;31mb\x1b[0mc\x1b[mé\x1b[2Jd\x1be\x1b[3";
        assert_eq!(
            tokens(styled).collect::<Vec<_>>(),
            [
                Token::Text("a"),
                Token::Sgr {
                    seq: "\x1b[1;31m",
                    reset: false
                },
                Token::Text("b"),
                Token::Sgr {
                    seq: "\x1b[0m",
                    reset: true
                },
                Token::Text("c"),
                Token::Sgr {
                    seq: "\x1b[m",
                    reset: true
                },
                Token::Text("é"),
                Token::Csi("\x1b[2J"),
                // A lone escape is text; a sequence cut off runs to the end.
                Token::Text("d\x1be"),
                Token::Csi("\x1b[3"),
            ]
        );
        // Every byte lands in exactly one token.
        let joined: String = tokens(styled)
            .map(|t| match t {
                Token::Text(s) | Token::Sgr { seq: s, .. } | Token::Csi(s) => s,
            })
            .collect();
        assert_eq!(joined, styled);
    }

    #[test]
    fn a_bar_fills_its_ratio_and_shows_any_figure() {
        let ascii = Look::default();
        assert_eq!(bar(0.5, 4, GREEN, ascii), "##..");
        assert_eq!(bar(0.0, 4, GREEN, ascii), "....");
        assert_eq!(bar(0.01, 4, GREEN, ascii), "#...");
        assert_eq!(bar(7.0, 4, GREEN, ascii), "####");
        assert_eq!(bar(f64::NAN, 2, GREEN, ascii), "..");
        assert_eq!(bar(0.5, 0, GREEN, ascii), "");
        let look = Look {
            color: true,
            unicode: true,
        };
        assert_eq!(bar(0.5, 2, GREEN, look), "\x1b[32m█\x1b[0m\x1b[2m░\x1b[0m");
    }

    #[test]
    fn styled_spans_wrap_as_plain_text_and_style_each_row() {
        let spans = [
            ("● ", "31"),
            ("Workflow tool  ", ""),
            ("saves $116/mo", "32"),
        ];
        let options = WrapOptions {
            width: Some(12),
            indent: 2,
            continuation: Some(4),
        };
        // Each row closes its style, and the next reopens it.
        assert_eq!(
            wrap_spans(&spans, options, true),
            "  \x1b[31m●\x1b[0m Workflow\n    tool\n    \x1b[32msaves\x1b[0m\n    \x1b[32m$116/mo\x1b[0m"
        );
        assert_eq!(
            wrap_spans(&spans, options, false),
            "  ● Workflow\n    tool\n    saves\n    $116/mo"
        );
    }

    // A differential check: wrapping spans and dropping their styles is wrapping the text.
    #[test]
    fn styled_spans_wrap_exactly_like_their_text() {
        let words = [
            "a",
            "bb",
            "漢字",
            "😀",
            "",
            " ",
            "longerword",
            "e\u{301}",
            "x  y",
        ];
        let styles = ["", "1", "2", "31", "1;33"];
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        for _ in 0..2_000 {
            let spans: Vec<(String, &str)> = (0..1 + next(6))
                .map(|_| {
                    let text: Vec<&str> = (0..next(4)).map(|_| words[next(words.len())]).collect();
                    (text.join(" "), styles[next(styles.len())])
                })
                .collect();
            let spans: Vec<(&str, &str)> = spans.iter().map(|(t, s)| (t.as_str(), *s)).collect();
            let options = WrapOptions {
                width: [None, Some(1), Some(5), Some(9), Some(30)][next(5)],
                indent: next(4),
                continuation: [None, Some(2), Some(6)][next(3)],
            };
            let text: String = spans.iter().map(|(t, _)| *t).collect();
            let styled = wrap_spans(&spans, options, true);
            assert_eq!(unstyled(&styled), wrap_text(&text, options), "{spans:?}");
            // No row leaves a style open into the next.
            for row in styled.split('\n') {
                assert!(row.matches("\x1b[0m").count() >= row.matches('\x1b').count() / 2);
            }
        }
    }

    // Narrow output never exceeds its width.
    #[test]
    fn every_row_fits_its_width() {
        let text = "Change claude-cache-ttl for /home/user/.claude/projects/very-long-directory-name 漢字😀 to 1h; saves $12.34 per month.";
        for width in [1, 2, 3, 8, 28, 40, 80] {
            for indent in [0, 2, 6] {
                let out = wrap_text(
                    text,
                    WrapOptions {
                        width: Some(width),
                        indent,
                        continuation: None,
                    },
                );
                for row in out.split('\n') {
                    let cells: usize = row.graphemes(true).map(cluster_cells).sum();
                    assert!(cells <= width.max(2), "{width} {indent} {row:?}");
                }
            }
        }
    }
}
