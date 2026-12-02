//! Width-aware string helpers. Everything is measured in terminal cells with
//! `unicode-width`, never in bytes or `char`s.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(crate) fn width(s: &str) -> usize {
    s.width()
}

/// Cut `s` to at most `max` cells, ending in `ellipsis` when something was dropped.
pub(crate) fn truncate(s: &str, max: usize, ellipsis: &str) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    let room = max.saturating_sub(ellipsis.width());
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw > room {
            break;
        }
        out.push(c);
        w += cw;
    }
    if max >= ellipsis.width() {
        out.push_str(ellipsis);
    }
    out
}

/// Like [`truncate`] but keeps the tail (paths read best from the right).
pub(crate) fn truncate_left(s: &str, max: usize, ellipsis: &str) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    let room = max.saturating_sub(ellipsis.width());
    let mut kept: Vec<char> = Vec::new();
    let mut w = 0;
    for c in s.chars().rev() {
        let cw = c.width().unwrap_or(0);
        if w + cw > room {
            break;
        }
        kept.push(c);
        w += cw;
    }
    kept.reverse();
    let mut out = String::new();
    if max >= ellipsis.width() {
        out.push_str(ellipsis);
    }
    out.extend(kept);
    out
}

/// The cells `[skip, skip + take)` of `s`; a wide character cut by either edge
/// becomes spaces so columns never shift.
pub(crate) fn slice_cols(s: &str, skip: usize, take: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    let limit = skip + take;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        let end = col + w;
        if end <= skip && !(w == 0 && col == skip && skip == 0) {
            col = end;
            continue;
        }
        if col >= limit {
            break;
        }
        if col < skip {
            out.extend(std::iter::repeat_n(' ', end - skip));
        } else if end > limit {
            out.extend(std::iter::repeat_n(' ', limit - col));
            break;
        } else {
            out.push(c);
        }
        col = end;
    }
    out
}

pub(crate) fn pad_right(s: &str, w: usize) -> String {
    let n = w.saturating_sub(s.width());
    format!("{s}{}", " ".repeat(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_counts_cells_not_chars() {
        assert_eq!(truncate("hello", 10, "…"), "hello");
        assert_eq!(truncate("hello world", 6, "…"), "hello…");
        // Two wide characters need four cells.
        assert_eq!(truncate("日本語", 4, "…"), "日…");
        assert_eq!(width(&truncate("日本語テキスト", 7, "…")), 7);
        assert_eq!(
            truncate_left(".config/kitty/kitty.conf", 12, "…"),
            "…/kitty.conf"
        );
    }

    #[test]
    fn slice_cols_pads_cut_wide_chars() {
        assert_eq!(slice_cols("abcdef", 2, 3), "cde");
        assert_eq!(slice_cols("日本語", 1, 4), " 本 ");
        assert_eq!(slice_cols("abc", 5, 3), "");
        assert_eq!(slice_cols("ab日", 0, 3), "ab ");
    }
}
