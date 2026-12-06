//! Pure-Rust multi-hunk atom-level LCS alignment for STT correction learning.
//!
//! Replaces single-span prefix/suffix stripping (`infer_substitution`) so a
//! sentence with filler removal, punctuation insertion, and multiple mishearings
//! yields each independent `(original, corrected)` hunk cleanly.

use std::ops::Range;

use crate::chinese::is_chinese_character;

/// Upper bound on atoms in the differing middle slice to guarantee O(1) memory/time.
const MAX_LCS_ATOMS: usize = 512;

/// Maximum character length of either side of an extracted hunk.
const MAX_HUNK_CHARS: usize = 32;

/// Common Chinese particles/prepositions that make poor left anchors when
/// widening a single-character CJK substitution (prefer right anchor instead).
const WEAK_LEFT_ANCHORS: &[char] = &[
    '的', '得', '地', '了', '著', '過', '嗎', '呢', '吧', '啊', '喔', '啦', '是', '在', '有', '和',
    '跟', '與', '及', '或', '但', '而', '把', '被', '讓', '給', '向', '往', '從', '對', '為', '以',
    '這', '那', '個', '很', '都', '也', '就', '會', '要', '能', '去', '來', '說', '看', '做',
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignedHunk {
    pub original: String,
    pub corrected: String,
    pub orig_char_range: Range<usize>,
    pub corr_char_range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Atom {
    text: String,
    char_start: usize,
    char_end: usize,
    is_han: bool,
    is_punct_or_ws: bool,
}

fn tokenize_atoms(s: &str) -> Vec<Atom> {
    let chars: Vec<char> = s.chars().collect();
    let mut atoms = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if is_chinese_character(ch) {
            atoms.push(Atom {
                text: ch.to_string(),
                char_start: i,
                char_end: i + 1,
                is_han: true,
                is_punct_or_ws: false,
            });
            i += 1;
        } else if ch.is_ascii_alphanumeric() {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            atoms.push(Atom {
                text: chars[start..i].iter().collect(),
                char_start: start,
                char_end: i,
                is_han: false,
                is_punct_or_ws: false,
            });
        } else {
            let is_p = !ch.is_alphanumeric();
            atoms.push(Atom {
                text: ch.to_string(),
                char_start: i,
                char_end: i + 1,
                is_han: false,
                is_punct_or_ws: is_p,
            });
            i += 1;
        }
    }
    atoms
}

/// Extract independent substitution hunks between `original` and `corrected`.
///
/// Pure insertions/deletions (e.g., filler removal or punctuation addition) are
/// skipped. Single-character CJK substitutions are widened to a 2-character CJK
/// word boundary using an adjacent unchanged CJK atom so downstream phonetic
/// checks and dictionary rules operate on 2+ character terms.
pub fn extract_aligned_hunks(original: &str, corrected: &str) -> Vec<AlignedHunk> {
    if original == corrected || original.trim().is_empty() || corrected.trim().is_empty() {
        return Vec::new();
    }
    let a = tokenize_atoms(original);
    let b = tokenize_atoms(corrected);
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }

    // Trim shared prefix and suffix atoms before DP LCS.
    let mut pre = 0usize;
    while pre < a.len() && pre < b.len() && a[pre].text == b[pre].text {
        pre += 1;
    }
    let mut suf_a = a.len();
    let mut suf_b = b.len();
    while suf_a > pre && suf_b > pre && a[suf_a - 1].text == b[suf_b - 1].text {
        suf_a -= 1;
        suf_b -= 1;
    }

    let mid_a = &a[pre..suf_a];
    let mid_b = &b[pre..suf_b];
    if mid_a.is_empty() || mid_b.is_empty() {
        return Vec::new();
    }
    if mid_a.len() > MAX_LCS_ATOMS || mid_b.len() > MAX_LCS_ATOMS {
        return Vec::new();
    }

    let matches = lcs_matches(mid_a, mid_b);

    // Collect raw differing spans between matched anchors.
    let mut raw_spans: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let mut cur_a = pre;
    let mut cur_b = pre;
    for (ma, mb) in matches {
        let abs_a = pre + ma;
        let abs_b = pre + mb;
        if cur_a < abs_a || cur_b < abs_b {
            raw_spans.push((cur_a..abs_a, cur_b..abs_b));
        }
        cur_a = abs_a + 1;
        cur_b = abs_b + 1;
    }
    if cur_a < suf_a || cur_b < suf_b {
        raw_spans.push((cur_a..suf_a, cur_b..suf_b));
    }

    let mut out = Vec::new();
    for (mut ra, mut rb) in raw_spans {
        // Strip leading and trailing punctuation/whitespace atoms.
        while ra.start < ra.end && a[ra.start].is_punct_or_ws {
            ra.start += 1;
        }
        while ra.end > ra.start && a[ra.end - 1].is_punct_or_ws {
            ra.end -= 1;
        }
        while rb.start < rb.end && b[rb.start].is_punct_or_ws {
            rb.start += 1;
        }
        while rb.end > rb.start && b[rb.end - 1].is_punct_or_ws {
            rb.end -= 1;
        }
        if ra.is_empty() || rb.is_empty() {
            continue;
        }

        // Single CJK character substitution -> widen to 2-char CJK boundary.
        let single_cjk = ra.len() == 1
            && rb.len() == 1
            && a[ra.start].is_han
            && b[rb.start].is_han;
        if single_cjk {
            let can_left = ra.start > 0
                && rb.start > 0
                && a[ra.start - 1].is_han
                && b[rb.start - 1].is_han
                && a[ra.start - 1].text == b[rb.start - 1].text;
            let can_right = ra.end < a.len()
                && rb.end < b.len()
                && a[ra.end].is_han
                && b[rb.end].is_han
                && a[ra.end].text == b[rb.end].text;

            let left_is_weak = can_left
                && a[ra.start - 1]
                    .text
                    .chars()
                    .next()
                    .is_some_and(|c| WEAK_LEFT_ANCHORS.contains(&c));

            if can_left && (!left_is_weak || !can_right) {
                ra.start -= 1;
                rb.start -= 1;
            } else if can_right {
                ra.end += 1;
                rb.end += 1;
            }
        }

        let orig_text = join_atoms(&a[ra.clone()]);
        let corr_text = join_atoms(&b[rb.clone()]);
        if orig_text == corr_text {
            continue;
        }
        if orig_text.chars().count() > MAX_HUNK_CHARS || corr_text.chars().count() > MAX_HUNK_CHARS
        {
            continue;
        }
        let orig_char_range = a[ra.start].char_start..a[ra.end - 1].char_end;
        let corr_char_range = b[rb.start].char_start..b[rb.end - 1].char_end;
        out.push(AlignedHunk {
            original: orig_text,
            corrected: corr_text,
            orig_char_range,
            corr_char_range,
        });
    }
    out
}

fn join_atoms(slice: &[Atom]) -> String {
    let mut s = String::new();
    for atom in slice {
        s.push_str(&atom.text);
    }
    s
}

/// Classic bottom-up LCS returning matched `(idx_a, idx_b)` pairs in ascending order.
fn lcs_matches(a: &[Atom], b: &[Atom]) -> Vec<(usize, usize)> {
    let n = a.len();
    let m = b.len();
    let stride = m + 1;
    let mut dp = vec![0u16; (n + 1) * stride];

    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i].text == b[j].text {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }

    let mut matches = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < n && j < m {
        if a[i].text == b[j].text {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_multiple_hunks_despite_filler_removal_and_punctuation() {
        let orig = "嗯我們今天在登塔學校討論當則的文化";
        let corr = "我們今天在燈塔學校，討論當責的文化。";
        let hunks = extract_aligned_hunks(orig, corr);
        let pairs: Vec<(&str, &str)> = hunks
            .iter()
            .map(|h| (h.original.as_str(), h.corrected.as_str()))
            .collect();
        assert_eq!(pairs, vec![("登塔", "燈塔"), ("當則", "當責")]);
    }

    #[test]
    fn widens_single_cjk_left_or_right_cleanly() {
        // Left anchor (`當` is content char) -> `當則` → `當責`
        let h1 = extract_aligned_hunks("強調當則文化", "強調當責文化");
        assert_eq!(h1.len(), 1);
        assert_eq!((h1[0].original.as_str(), h1[0].corrected.as_str()), ("當則", "當責"));

        // Sentence start (no left anchor) -> right-widen `型動` → `行動`
        let h2 = extract_aligned_hunks("型動方案很重要", "行動方案很重要");
        assert_eq!(h2.len(), 1);
        assert_eq!((h2[0].original.as_str(), h2[0].corrected.as_str()), ("型動", "行動"));

        // Weak particle left (`的`) -> right-widen `登塔` → `燈塔`
        let h3 = extract_aligned_hunks("我們的登塔學校", "我們的燈塔學校");
        assert_eq!(h3.len(), 1);
        assert_eq!((h3[0].original.as_str(), h3[0].corrected.as_str()), ("登塔", "燈塔"));
    }

    #[test]
    fn extracts_ascii_brand_and_mixed_hunks() {
        let h = extract_aligned_hunks("我在 openwkt 上跑", "我在 OpenWrt 上跑");
        assert_eq!(h.len(), 1);
        assert_eq!(
            (h[0].original.as_str(), h[0].corrected.as_str()),
            ("openwkt", "OpenWrt")
        );
    }

    #[test]
    fn ignores_pure_insertion_deletion_and_punctuation_only() {
        assert!(extract_aligned_hunks("今天天氣很好", "今天，天氣很好。").is_empty());
        assert!(extract_aligned_hunks("嗯今天天氣很好", "今天天氣很好").is_empty());
    }
}
