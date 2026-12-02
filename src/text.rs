//! Pure text helpers shared by the CLI diff and the TUI preview.

use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use similar::{ChangeTag, DiffOp, TextDiff};
use unicode_width::UnicodeWidthChar;

use crate::util::open_regular;

/// Read cap for previews.
pub const PREVIEW_CAP: usize = 256 * 1024;
/// Read cap for diffs; larger inputs are never diffed.
pub const DIFF_CAP: usize = 2 * 1024 * 1024;
const BINARY_SNIFF: usize = 8 * 1024;
const DIFF_TIMEOUT: Duration = Duration::from_millis(500);

/// A NUL byte in the first 8 KiB means binary.
pub fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF).any(|b| *b == 0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Text {
        /// Lossy UTF-8 decoding of at most `cap` bytes.
        text: String,
        /// The file is longer than what was read.
        truncated: bool,
        /// The bytes were not valid UTF-8 (replacement characters were inserted).
        lossy: bool,
        /// Full length of the file in bytes.
        len: u64,
    },
    Binary {
        len: u64,
    },
}

impl Content {
    pub fn len(&self) -> u64 {
        match self {
            Content::Text { len, .. } | Content::Binary { len } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Read at most `cap` bytes of a regular file (never follows a symlink or
/// blocks on a FIFO; those return an error).
pub fn sniff(path: &Path, cap: usize) -> io::Result<Content> {
    let (file, meta) = open_regular(path)?;
    let mut buf = Vec::new();
    file.take(cap as u64 + 1).read_to_end(&mut buf)?;
    let truncated = buf.len() > cap;
    buf.truncate(cap);
    if looks_binary(&buf) {
        return Ok(Content::Binary { len: meta.len() });
    }
    let (text, lossy) = match String::from_utf8(buf) {
        Ok(s) => (s, false),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), true),
    };
    Ok(Content::Text {
        text,
        truncated,
        lossy,
        len: meta.len(),
    })
}

fn visible_substitute(c: char) -> Option<char> {
    match c {
        // C0 controls map onto the Control Pictures block (ESC -> ␛).
        '\u{0}'..='\u{1f}' => char::from_u32(0x2400 + c as u32),
        '\u{7f}' => Some('\u{2421}'),
        // C1 controls and bidi overrides could move the cursor or spoof text.
        '\u{80}'..='\u{9f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{061c}' => Some('\u{fffd}'),
        _ => None,
    }
}

/// Make one line safe to print: tabs expand to the next tab stop (width-aware),
/// control characters become visible symbols. Never emits a raw control byte.
pub fn sanitize_line(line: &str, tab_width: usize) -> String {
    let tab_width = tab_width.max(1);
    let mut out = String::with_capacity(line.len());
    let mut col = 0usize;
    for c in line.chars() {
        if c == '\t' {
            let n = tab_width - col % tab_width;
            out.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else if let Some(sub) = visible_substitute(c) {
            out.push(sub);
            col += 1;
        } else {
            out.push(c);
            col += c.width().unwrap_or(0);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    Header,
    Hunk,
    Context,
    Added,
    Removed,
    /// Informational line (`\ No newline at end of file`, `too large to diff`, …).
    Notice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
    /// Text without its line terminator (a `\r` of a CRLF file is kept unless
    /// both sides use CRLF throughout).
    pub text: String,
}

fn line(kind: DiffKind, text: impl Into<String>) -> DiffLine {
    DiffLine {
        kind,
        old_no: None,
        new_no: None,
        text: text.into(),
    }
}

fn headers() -> Vec<DiffLine> {
    vec![
        line(DiffKind::Header, "--- system"),
        line(DiffKind::Header, "+++ repo"),
    ]
}

fn notice_diff(text: impl Into<String>) -> Vec<DiffLine> {
    let mut v = headers();
    v.push(line(DiffKind::Notice, text));
    v
}

fn all_crlf(s: &str) -> bool {
    let nl = s.matches('\n').count();
    nl > 0 && s.matches("\r\n").count() == nl
}

fn hunk_header(group: &[DiffOp]) -> String {
    let (Some(first), Some(last)) = (group.first(), group.last()) else {
        return "@@".into();
    };
    let fmt = |start: usize, end: usize, sign: char| {
        let len = end - start;
        let shown = if len == 0 { start } else { start + 1 };
        if len == 1 {
            format!("{sign}{shown}")
        } else {
            format!("{sign}{shown},{len}")
        }
    };
    format!(
        "@@ {} {} @@",
        fmt(first.old_range().start, last.old_range().end, '-'),
        fmt(first.new_range().start, last.new_range().end, '+')
    )
}

/// Unified diff of what Apply would do: `old` = system, `new` = repo.
///
/// Uses a ~500 ms deadline (after which `similar` approximates). Identical
/// inputs yield only the headers; inputs that differ solely in line endings
/// yield a notice. A missing final newline is shown with git's
/// `\ No newline at end of file` marker.
pub fn unified_diff(old: &str, new: &str, context: usize) -> Vec<DiffLine> {
    if old == new {
        return headers();
    }
    if old.replace("\r\n", "\n") == new.replace("\r\n", "\n") {
        return notice_diff(if old.contains("\r\n") {
            "line endings differ (CRLF vs LF)"
        } else {
            "line endings differ (LF vs CRLF)"
        });
    }
    let strip_cr = (all_crlf(old) || !old.contains('\n'))
        && (all_crlf(new) || !new.contains('\n'))
        && (all_crlf(old) || all_crlf(new));
    let diff = TextDiff::configure()
        .timeout(DIFF_TIMEOUT)
        .diff_lines(old, new);
    let mut out = headers();
    for group in diff.grouped_ops(context) {
        out.push(line(DiffKind::Hunk, hunk_header(&group)));
        for op in &group {
            for change in diff.iter_changes(op) {
                let raw = change.value();
                let has_newline = raw.ends_with('\n');
                let mut text = raw.strip_suffix('\n').unwrap_or(raw);
                if strip_cr {
                    text = text.strip_suffix('\r').unwrap_or(text);
                }
                let (kind, old_no, new_no) = match change.tag() {
                    ChangeTag::Equal => (
                        DiffKind::Context,
                        change.old_index().map(|i| i + 1),
                        change.new_index().map(|i| i + 1),
                    ),
                    ChangeTag::Delete => {
                        (DiffKind::Removed, change.old_index().map(|i| i + 1), None)
                    }
                    ChangeTag::Insert => (DiffKind::Added, None, change.new_index().map(|i| i + 1)),
                };
                out.push(DiffLine {
                    kind,
                    old_no,
                    new_no,
                    text: text.to_string(),
                });
                if !has_newline {
                    out.push(line(DiffKind::Notice, "\\ No newline at end of file"));
                }
            }
        }
    }
    out
}

fn read_or_empty(path: &Path) -> io::Result<Content> {
    match sniff(path, DIFF_CAP) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Content::Text {
            text: String::new(),
            truncated: false,
            lossy: false,
            len: 0,
        }),
        other => other,
    }
}

/// Diff two files (`system` is old, `repo` is new; a missing file counts as
/// empty). Binary content, content over [`DIFF_CAP`] and differences that
/// vanish under lossy UTF-8 decoding become notices; truncated content is
/// never diffed. FIFOs and symlinks are errors (never opened).
pub fn diff_files(system: &Path, repo: &Path, context: usize) -> io::Result<Vec<DiffLine>> {
    let (old, new) = (read_or_empty(system)?, read_or_empty(repo)?);
    match (&old, &new) {
        (Content::Binary { .. }, _) | (_, Content::Binary { .. }) => {
            Ok(notice_diff("binary files differ"))
        }
        (
            Content::Text {
                text: o,
                truncated: ot,
                lossy: ol,
                len: olen,
            },
            Content::Text {
                text: n,
                truncated: nt,
                lossy: nl,
                len: nlen,
            },
        ) => {
            if *ot || *nt {
                return Ok(notice_diff(format!(
                    "too large to diff ({} bytes)",
                    (*olen).max(*nlen)
                )));
            }
            if o == n && (*ol || *nl) {
                // Different bytes that decode to the same text (M3).
                return Ok(notice_diff(
                    "files differ in bytes that are not valid UTF-8",
                ));
            }
            Ok(unified_diff(o, n, context))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;

    fn kinds(d: &[DiffLine]) -> Vec<(DiffKind, String)> {
        d.iter().map(|l| (l.kind, l.text.clone())).collect()
    }

    fn body(d: &[DiffLine]) -> Vec<String> {
        d.iter()
            .filter(|l| !matches!(l.kind, DiffKind::Header))
            .map(|l| {
                let p = match l.kind {
                    DiffKind::Added => "+",
                    DiffKind::Removed => "-",
                    DiffKind::Context => " ",
                    _ => "",
                };
                format!("{p}{}", l.text)
            })
            .collect()
    }

    #[test]
    fn looks_binary_only_checks_the_first_8k() {
        assert!(looks_binary(b"ab\0cd"));
        assert!(!looks_binary(b"plain text"));
        let mut late = vec![b'a'; BINARY_SNIFF];
        late.push(0);
        assert!(!looks_binary(&late));
    }

    #[test]
    fn sanitize_expands_tabs_to_the_next_stop() {
        // M3: ratatui dropped tabs, flattening Makefiles and .gitconfig.
        assert_eq!(sanitize_line("\tx", 4), "    x");
        assert_eq!(sanitize_line("ab\tx", 4), "ab  x");
        assert_eq!(sanitize_line("abcd\tx", 4), "abcd    x");
        assert_eq!(sanitize_line("\t\t", 2), "    ");
        assert_eq!(
            sanitize_line("日\tx", 4),
            "日  x",
            "wide chars count two columns"
        );
        assert_eq!(sanitize_line("x", 0), "x");
    }

    #[test]
    fn sanitize_replaces_controls_with_visible_symbols() {
        assert_eq!(sanitize_line("a\u{1b}[31mb", 8), "a\u{241b}[31mb");
        assert_eq!(
            sanitize_line("\u{0}\r\u{7}\u{7f}", 8),
            "\u{2400}\u{240d}\u{2407}\u{2421}"
        );
        assert_eq!(sanitize_line("\u{85}\u{9b}", 8), "\u{fffd}\u{fffd}");
        assert_eq!(sanitize_line("a\u{202e}b", 8), "a\u{fffd}b");
        assert_eq!(sanitize_line("héllo wörld ✓", 8), "héllo wörld ✓");
    }

    #[test]
    fn sanitize_never_emits_raw_controls() {
        let all: String = (0u32..0x200).filter_map(char::from_u32).collect();
        let out = sanitize_line(&all, 8);
        assert!(out.chars().all(|c| !c.is_control()), "{out:?}");
    }

    #[test]
    fn diff_headers_and_basic_hunk_with_line_numbers() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let new = "a\nb\nc\nd\nE\nf\ng\nh\n";
        let d = unified_diff(old, new, 2);
        assert_eq!(d[0], line(DiffKind::Header, "--- system"));
        assert_eq!(d[1], line(DiffKind::Header, "+++ repo"));
        assert_eq!(d[2], line(DiffKind::Hunk, "@@ -3,5 +3,5 @@"));
        assert_eq!(body(&d)[1..], [" c", " d", "-e", "+E", " f", " g"]);
        let removed = d.iter().find(|l| l.kind == DiffKind::Removed).unwrap();
        assert_eq!((removed.old_no, removed.new_no), (Some(5), None));
        let added = d.iter().find(|l| l.kind == DiffKind::Added).unwrap();
        assert_eq!((added.old_no, added.new_no), (None, Some(5)));
        let ctx = d.iter().find(|l| l.kind == DiffKind::Context).unwrap();
        assert_eq!((ctx.old_no, ctx.new_no), (Some(3), Some(3)));
    }

    #[test]
    fn diff_direction_is_system_to_repo() {
        // what Apply would do: system content is removed, repo content added
        let d = unified_diff("system\n", "repo\n", 3);
        assert_eq!(body(&d)[1..], ["-system", "+repo"]);
    }

    #[test]
    fn diff_identical_is_headers_only_and_empty_sides_work() {
        assert_eq!(unified_diff("same\n", "same\n", 3).len(), 2);
        let d = unified_diff("", "new\nfile\n", 3);
        assert_eq!(d[2].text, "@@ -0,0 +1,2 @@");
        assert_eq!(body(&d)[1..], ["+new", "+file"]);
        let d = unified_diff("gone\n", "", 3);
        assert_eq!(d[2].text, "@@ -1 +0,0 @@");
    }

    #[test]
    fn diff_multiple_hunks_when_far_apart() {
        let old: String = (1..=40).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l3\n", "L3\n").replace("l38\n", "L38\n");
        let d = unified_diff(&old, &new, 2);
        assert_eq!(d.iter().filter(|l| l.kind == DiffKind::Hunk).count(), 2);
    }

    #[test]
    fn diff_missing_final_newline_uses_git_marker() {
        let d = unified_diff("a\nb", "a\nb\n", 3);
        let b = body(&d);
        assert!(
            b.contains(&"-b".to_string()) && b.contains(&"+b".to_string()),
            "{b:?}"
        );
        let at = b.iter().position(|l| l == "-b").unwrap();
        assert_eq!(b[at + 1], "\\ No newline at end of file");
        let d = unified_diff("x\nsame", "y\nsame", 3);
        assert_eq!(
            d.iter()
                .filter(|l| l.text == "\\ No newline at end of file")
                .count(),
            1,
            "an unchanged final line without newline is shown once, as context"
        );
    }

    #[test]
    fn diff_line_ending_only_difference_is_a_notice() {
        let d = unified_diff("a\r\nb\r\n", "a\nb\n", 3);
        assert_eq!(d.len(), 3);
        assert_eq!(d[2].kind, DiffKind::Notice);
        assert_eq!(d[2].text, "line endings differ (CRLF vs LF)");
        let d = unified_diff("a\nb\n", "a\r\nb\r\n", 3);
        assert!(d[2].text.starts_with("line endings differ"));
    }

    #[test]
    fn diff_crlf_files_do_not_show_stray_carriage_returns() {
        let d = unified_diff("a\r\nb\r\n", "a\r\nc\r\n", 3);
        assert!(d.iter().all(|l| !l.text.contains('\r')), "{:?}", kinds(&d));
        // mixed endings keep the \r visible so the change is explainable
        let d = unified_diff("a\r\nb\n", "a\nb\nc\n", 3);
        assert!(d.iter().any(|l| l.text == "a\r"), "{:?}", kinds(&d));
    }

    #[test]
    fn diff_completes_on_adversarial_input_within_a_sane_time() {
        let old: String = (0..20_000)
            .map(|i| format!("{}\n", i * 7919 % 10007))
            .collect();
        let new: String = (0..20_000)
            .map(|i| format!("{}\n", i * 104_729 % 10009))
            .collect();
        let t = std::time::Instant::now();
        let d = unified_diff(&old, &new, 3);
        assert!(d.len() > 2);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn sniff_reports_text_binary_truncation_and_lossy() {
        let fx = Fixture::new()
            .system("t", "hello\n")
            .system_bytes("b", &[1, 2, 0, 3])
            .system_bytes("l", b"caf\xe9\n")
            .system_bytes("big", &[b'x'; 100]);
        let env = fx.env();
        let p = |n: &str| env.home.join(n);
        assert_eq!(
            sniff(&p("t"), 1024).unwrap(),
            Content::Text {
                text: "hello\n".into(),
                truncated: false,
                lossy: false,
                len: 6
            }
        );
        assert_eq!(sniff(&p("b"), 1024).unwrap(), Content::Binary { len: 4 });
        match sniff(&p("l"), 1024).unwrap() {
            Content::Text { text, lossy, .. } => assert!(lossy && text.contains('\u{fffd}')),
            c => panic!("{c:?}"),
        }
        match sniff(&p("big"), 10).unwrap() {
            Content::Text {
                text,
                truncated,
                len,
                ..
            } => {
                assert!(truncated);
                assert_eq!((text.len(), len), (10, 100));
            }
            c => panic!("{c:?}"),
        }
        // exactly at the cap is not truncated
        match sniff(&p("big"), 100).unwrap() {
            Content::Text { truncated, .. } => assert!(!truncated),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn m2_sniff_never_opens_a_fifo_or_follows_a_symlink() {
        let fx = Fixture::new().fifo("p").system("t", "x").symlink("l", "t");
        let env = fx.env();
        assert!(sniff(&env.home.join("p"), 100).is_err());
        assert!(sniff(&env.home.join("l"), 100).is_err());
        assert!(sniff(&env.home, 100).is_err());
        assert!(sniff(&env.home.join("missing"), 100).is_err());
    }

    #[test]
    fn m3_non_utf8_differing_files_never_look_identical() {
        // Both used to become "" and compare equal ("Preview (identical)").
        let fx = Fixture::new()
            .system_bytes("f", b"caf\xe9\n")
            .repo_bytes("f", b"caf\xe8\n");
        let env = fx.env();
        let d = diff_files(&env.home.join("f"), &env.repo_home.join("f"), 3).unwrap();
        assert!(
            d.iter()
                .any(|l| l.kind == DiffKind::Notice && l.text.contains("not valid UTF-8")),
            "{d:?}"
        );
        // and when the valid part differs the real diff is shown
        let fx = Fixture::new()
            .system_bytes("f", b"one \xff\n")
            .repo_bytes("f", b"two \xff\n");
        let env = fx.env();
        let d = diff_files(&env.home.join("f"), &env.repo_home.join("f"), 3).unwrap();
        assert!(
            d.iter()
                .any(|l| l.kind == DiffKind::Added && l.text.starts_with("two"))
        );
    }

    #[test]
    fn diff_files_binary_and_too_large_notices() {
        let big = vec![b'a'; DIFF_CAP + 1];
        let mut big2 = big.clone();
        big2[5] = b'b';
        let fx = Fixture::new()
            .system_bytes("bin", &[0, 1])
            .repo_bytes("bin", &[0, 2])
            .system_bytes("big", &big)
            .repo_bytes("big", &big2);
        let env = fx.env();
        let d = diff_files(&env.home.join("bin"), &env.repo_home.join("bin"), 3).unwrap();
        assert_eq!(d[2].text, "binary files differ");
        let d = diff_files(&env.home.join("big"), &env.repo_home.join("big"), 3).unwrap();
        assert_eq!(d.len(), 3);
        assert_eq!(
            d[2].text,
            format!("too large to diff ({} bytes)", DIFF_CAP + 1)
        );
    }

    #[test]
    fn diff_files_missing_side_is_empty_and_fifo_is_an_error() {
        let fx = Fixture::new()
            .repo("f", "content\n")
            .fifo("p")
            .repo("p", "x");
        let env = fx.env();
        let d = diff_files(&env.home.join("absent"), &env.repo_home.join("f"), 3).unwrap();
        assert_eq!(body(&d)[1..], ["+content"]);
        assert!(diff_files(&env.home.join("p"), &env.repo_home.join("p"), 3).is_err());
    }
}
