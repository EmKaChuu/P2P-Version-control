//! Line-based three-way merge of text (diff3 style), on bytes so that any text encoding with `\n` line ends works.
//!
//! Both sides are matched against the base with a longest-common-subsequence diff. Base lines that both sides kept
//! are the sync points; between two sync points the side that did not change the chunk loses, equal changes
//! collapse, and different changes become a conflict block with markers.

const MAX_CELLS: usize = 16_000_000;

/// The merged text and the number of conflict blocks in it.
#[derive(Debug, PartialEq, Eq)]
pub struct Merged {
    pub text: Vec<u8>,
    pub conflicts: usize,
}

fn lines(data: &[u8]) -> Vec<&[u8]> {
    data.split_inclusive(|b| *b == b'\n').collect()
}

/// For every line of `a`, the index of the line of `b` it is matched with (matches are strictly increasing).
fn matching(a: &[&[u8]], b: &[&[u8]]) -> Vec<Option<usize>> {
    let mut out = vec![None; a.len()];
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    for (i, slot) in out.iter_mut().enumerate().take(prefix) {
        *slot = Some(i);
    }
    for k in 0..suffix {
        out[a.len() - 1 - k] = Some(b.len() - 1 - k);
    }
    let (am, bm) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    if am.is_empty() || bm.is_empty() || am.len().saturating_mul(bm.len()) > MAX_CELLS {
        return out; // too big to align: the middle counts as changed
    }
    let (n, m) = (am.len(), bm.len());
    let w = m + 1;
    let mut lcs = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * w + j] = if am[i] == bm[j] { lcs[(i + 1) * w + j + 1] + 1 } else { lcs[(i + 1) * w + j].max(lcs[i * w + j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if am[i] == bm[j] {
            out[prefix + i] = Some(prefix + j);
            i += 1;
            j += 1;
        } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn push_lines(out: &mut Vec<u8>, chunk: &[&[u8]]) {
    for l in chunk {
        out.extend_from_slice(l);
    }
}

/// Appends a marker line; a previous line without a final newline gets one first.
fn marker(out: &mut Vec<u8>, text: &str) {
    if out.last().is_some_and(|b| *b != b'\n') {
        out.push(b'\n');
    }
    out.extend_from_slice(text.as_bytes());
    out.push(b'\n');
}

/// Merges `ours` and `theirs`, both derived from `base`. Conflict blocks are written as
/// `<<<<<<< ours_label` / `=======` / `>>>>>>> theirs_label`.
pub fn merge3(base: &[u8], ours: &[u8], theirs: &[u8], ours_label: &str, theirs_label: &str) -> Merged {
    let (b, o, t) = (lines(base), lines(ours), lines(theirs));
    let (mo, mt) = (matching(&b, &o), matching(&b, &t));
    // sync points: (base, ours, theirs) line indices kept by both sides, plus a sentinel at the end
    let mut sync: Vec<(usize, usize, usize)> = (0..b.len()).filter_map(|i| Some((i, mo[i]?, mt[i]?))).collect();
    sync.push((b.len(), o.len(), t.len()));
    let mut text = Vec::new();
    let mut conflicts = 0;
    let (mut bi, mut oi, mut ti) = (0, 0, 0);
    for (sb, so, st) in sync {
        let (bc, oc, tc) = (&b[bi..sb], &o[oi..so], &t[ti..st]);
        if oc == tc || tc == bc {
            push_lines(&mut text, oc);
        } else if oc == bc {
            push_lines(&mut text, tc);
        } else {
            conflicts += 1;
            marker(&mut text, &format!("<<<<<<< {ours_label}"));
            push_lines(&mut text, oc);
            marker(&mut text, "=======");
            push_lines(&mut text, tc);
            marker(&mut text, &format!(">>>>>>> {theirs_label}"));
        }
        if sb < b.len() {
            text.extend_from_slice(b[sb]); // the sync line itself (identical on both sides)
        }
        (bi, oi, ti) = (sb + 1, so + 1, st + 1);
    }
    Merged { text, conflicts }
}

/// Whether the text still has a conflict marker line at its start.
pub fn has_markers(text: &[u8]) -> bool {
    lines(text).iter().any(|l| l.starts_with(b"<<<<<<< ") || l.starts_with(b">>>>>>> ") || *l == b"=======\n" || *l == b"=======")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(b: &str, o: &str, t: &str) -> (String, usize) {
        let r = merge3(b.as_bytes(), o.as_bytes(), t.as_bytes(), "ours", "theirs");
        (String::from_utf8(r.text).unwrap(), r.conflicts)
    }

    #[test]
    fn independent_changes_merge_cleanly() {
        let base = "a\nb\nc\nd\ne\n";
        assert_eq!(m(base, "A\nb\nc\nd\ne\n", "a\nb\nc\nd\nE\n"), ("A\nb\nc\nd\nE\n".into(), 0));
        assert_eq!(m(base, base, "a\nx\nb\nc\nd\ne\n"), ("a\nx\nb\nc\nd\ne\n".into(), 0));
        assert_eq!(m(base, "a\nb\nd\ne\n", "a\nb\nc\nd\ne\nf\n"), ("a\nb\nd\ne\nf\n".into(), 0));
        // both made the same change
        assert_eq!(m(base, "a\nB\nc\nd\ne\n", "a\nB\nc\nd\ne\n"), ("a\nB\nc\nd\ne\n".into(), 0));
        assert_eq!(m("", "x\n", "x\n"), ("x\n".into(), 0));
    }

    #[test]
    fn overlapping_changes_conflict_with_markers() {
        let (text, n) = m("a\nb\nc\n", "a\nours\nc\n", "a\ntheirs\nc\n");
        assert_eq!(n, 1);
        assert_eq!(text, "a\n<<<<<<< ours\nours\n=======\ntheirs\n>>>>>>> theirs\nc\n");
        assert!(has_markers(text.as_bytes()));
        assert!(!has_markers(b"a\nb\n"));
        // one side deleted what the other edited
        let (text, n) = m("a\nb\nc\n", "a\nc\n", "a\nB\nc\n");
        assert_eq!(n, 1);
        assert!(text.contains("<<<<<<< ours\n=======\nB\n>>>>>>> theirs\n"), "{text}");
        // add/add with no common base
        assert_eq!(m("", "x\n", "y\n").1, 1);
    }

    #[test]
    fn missing_final_newline_is_handled() {
        assert_eq!(m("a\nb", "a\nb", "z\na\nb"), ("z\na\nb".into(), 0));
        let (text, n) = m("a", "b", "c");
        assert_eq!(n, 1);
        assert_eq!(text, "<<<<<<< ours\nb\n=======\nc\n>>>>>>> theirs\n");
    }
}
