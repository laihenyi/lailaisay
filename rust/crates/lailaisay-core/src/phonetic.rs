//! Unified Taiwan-Mandarin phonetic engine, heteronym expansion, and 3-zone
//! confidence-gated `PhoneticMatcher` (bundling glossary + user custom words).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use pinyin::ToPinyin;
use serde_json::Value;

use crate::chinese::is_chinese_character;
use crate::custom_words::{CustomWordDictionary, EntryType};
use crate::error::LailaisayError;
use crate::punctuation::{TranscriptionSegment, UNCERTAIN_PROB_THRESHOLD};

/// High acoustic confidence: resist fuzzy phonetic rewrites & 2-char bundled glossary.
pub const HIGH_CONFIDENCE_THRESHOLD: f32 = 0.88;

/// Low acoustic confidence: permit controlled Taiwan-Mandarin fuzzy phonetic distance.
pub const LOW_CONFIDENCE_THRESHOLD: f32 = UNCERTAIN_PROB_THRESHOLD; // 0.68

/// Upper bound on Cartesian heteronym key variants per indexed term (O(1) memory).
const MAX_TERM_KEY_VARIANTS: usize = 16;

/// Meaning-bearing homophones that phonetic matching must never swap on its own
/// (e.g. `一致的` must not be overwritten by glossary `一致地`).
const MEANINGFUL_HOMOPHONES: &[&[char]] = &[
    &['他', '她', '它', '牠'],
    &['的', '得', '地'],
    &['在', '再'],
    &['那', '哪'],
    &['做', '作'],
    &['已', '以'],
    &['像', '象'],
    &['須', '需'],
    &['即', '既'],
];

fn is_meaningful_homophone(a: char, b: char) -> bool {
    MEANINGFUL_HOMOPHONES
        .iter()
        .any(|set| set.contains(&a) && set.contains(&b))
}

fn is_meaningful_homophone_only_swap(a: &[char], b: &[char]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut any_diff = false;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if x == y {
            continue;
        }
        any_diff = true;
        if !is_meaningful_homophone(x, y) {
            return false;
        }
    }
    any_diff
}

/// Whether `window` (what the recognizer wrote) may stand in for `term`. Two
/// characters with the same syllable but a different tone are different words
/// (時間 shí jiān vs 實踐 shí jiàn), so no differing pair may share a syllable
/// while disagreeing on tone. Pairs with different syllables are left to the
/// caller's phonetic-distance rules. Characters without a pinyin reading, and
/// curated heteronyms (whose readings are stored without tones), never block.
pub(crate) fn tones_agree(window: &[char], term: &[char]) -> bool {
    window.iter().zip(term).all(|(&w, &t)| {
        if w == t || is_curated_heteronym(w) || is_curated_heteronym(t) {
            return true;
        }
        match (w.to_pinyin(), t.to_pinyin()) {
            (Some(wp), Some(tp)) => {
                wp.plain() != tp.plain() || wp.with_tone_num_end() == tp.with_tone_num_end()
            }
            _ => true,
        }
    })
}

fn is_curated_heteronym(ch: char) -> bool {
    ZH_TW_HETERONYMS.iter().any(|&(c, _)| c == ch)
}

/// Curated Taiwan-Mandarin heteronyms (破音字) with distinct tone-stripped readings.
/// Ordered with common zh-TW spoken readings included even when `pinyin` defaults
/// to a single Mainland reading.
const ZH_TW_HETERONYMS: &[(char, &[&str])] = &[
    ('行', &["xing", "hang"]),
    ('重', &["zhong", "chong"]),
    ('長', &["zhang", "chang"]),
    ('樂', &["le", "yue"]),
    ('率', &["lv", "shuai"]),
    ('參', &["can", "shen", "cen"]),
    ('調', &["diao", "tiao"]),
    ('會', &["hui", "kuai"]),
    ('傳', &["chuan", "zhuan"]),
    ('彈', &["dan", "tan"]),
    ('數', &["shu", "shuo"]),
    ('著', &["zhe", "zhu", "zhao", "zhuo"]),
    ('和', &["he", "han", "huo"]),
    ('垃', &["le", "la"]),
    ('圾', &["se", "ji"]),
    ('液', &["yi", "ye"]),
    ('還', &["hai", "huan"]),
    ('覺', &["jue", "jiao"]),
    ('省', &["sheng", "xing"]),
    ('便', &["bian", "pian"]),
    ('藏', &["cang", "zang"]),
    ('朝', &["chao", "zhao"]),
    ('差', &["cha", "chai", "ci"]),
    ('強', &["qiang", "jiang"]),
    ('沒', &["mei", "mo"]),
    ('模', &["mo", "mu"]),
    ('奇', &["qi", "ji"]),
    ('盛', &["sheng", "cheng"]),
    ('似', &["si", "shi"]),
    ('宿', &["su", "xiu"]),
    ('血', &["xue", "xie"]),
    ('角', &["jiao", "jue"]),
    ('校', &["xiao", "jiao"]),
    ('降', &["jiang", "xiang"]),
    ('露', &["lu", "lou"]),
    ('都', &["dou", "du"]),
    ('給', &["gei", "ji"]),
    ('解', &["jie", "xie"]),
    ('說', &["shuo", "shui"]),
    ('誰', &["shei", "shui"]),
    ('得', &["de", "dei"]),
    ('地', &["di", "de"]),
    ('了', &["le", "liao"]),
    ('提', &["ti", "di"]),
    ('秘', &["mi", "bi"]),
    ('薄', &["bo", "bao"]),
    ('卡', &["ka", "qia"]),
    ('單', &["dan", "shan", "chan"]),
    ('曾', &["ceng", "zeng"]),
    ('繫', &["xi", "ji"]),
    ('系', &["xi", "ji"]),
];

const INITIALS: &[&str] = &[
    "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r",
    "z", "c", "s", "y", "w",
];

/// Return all tone-stripped Taiwan-Mandarin pinyin readings for a CJK character.
pub fn zh_tw_pinyin_readings(ch: char) -> Vec<String> {
    if let Some((_, readings)) = ZH_TW_HETERONYMS.iter().find(|&&(c, _)| c == ch) {
        return readings.iter().map(|s| (*s).to_string()).collect();
    }
    ch.to_pinyin()
        .map(|p| vec![p.plain().to_string()])
        .unwrap_or_default()
}

fn split_syllable(syllable: &str) -> (&str, &str) {
    for initial in INITIALS {
        if syllable.starts_with(initial) && syllable.len() > initial.len() {
            return (initial, &syllable[initial.len()..]);
        }
    }
    ("", syllable)
}

/// Coarse index bucket for Taiwan-Mandarin fuzzy candidate lookup.
///
/// Normalizes retroflexes (`zh/ch/sh -> z/c/s`), `{n,l,r} -> l`, `{f,h} -> h`,
/// and exact nasal pairs (`ang->an`, `eng->en`, `ing->in`) WITHOUT stripping
/// `-n`/`-ng` to bare vowels (prevents conflating `ma` with `man`).
pub fn coarse_fuzzy_syllable(plain: &str) -> String {
    if plain.is_empty() {
        return String::new();
    }
    let (init, fin) = split_syllable(plain);
    let norm_init = match init {
        "zh" => "z",
        "ch" => "c",
        "sh" => "s",
        "n" | "r" => "l",
        "f" => "h",
        other => other,
    };
    let norm_fin = if let Some(stem) = fin.strip_suffix("ang") {
        format!("{stem}an")
    } else if let Some(stem) = fin.strip_suffix("eng") {
        format!("{stem}en")
    } else if let Some(stem) = fin.strip_suffix("ing") {
        format!("{stem}in")
    } else {
        fin.to_string()
    };
    format!("{norm_init}{norm_fin}")
}

fn initials_distance(ix: &str, iy: &str) -> f32 {
    if ix == iy {
        return 0.0;
    }
    match (ix, iy) {
        ("zh", "z") | ("z", "zh") | ("ch", "c") | ("c", "ch") | ("sh", "s") | ("s", "sh") => 0.15,
        // Symmetric non-transitive pairs: n<->l and r<->l, NEVER n<->r!
        ("n", "l") | ("l", "n") | ("r", "l") | ("l", "r") | ("f", "h") | ("h", "f") => 0.25,
        _ => 1.0,
    }
}

fn finals_distance(fx: &str, fy: &str) -> f32 {
    if fx == fy {
        return 0.0;
    }
    let norm_nasal = |f: &str| -> String {
        if let Some(stem) = f.strip_suffix("ang") {
            format!("{stem}an")
        } else if let Some(stem) = f.strip_suffix("eng") {
            format!("{stem}en")
        } else if let Some(stem) = f.strip_suffix("ing") {
            format!("{stem}in")
        } else {
            f.to_string()
        }
    };
    if norm_nasal(fx) == norm_nasal(fy) {
        return 0.15;
    }
    // Single nasal coda drop/add ONLY on high/mid vowels (i<->in/ing, e<->en/eng, u<->un)
    // so `玉米(yumi) -> 域名(yuming)` passes learning gate while `馬(ma) <-> 慢(man)` stays 1.0.
    let is_high_nasal_drop = |a: &str, b: &str| -> bool {
        matches!(
            (a, b),
            ("i", "in")
                | ("i", "ing")
                | ("e", "en")
                | ("e", "eng")
                | ("u", "un")
                | ("u", "ong")
        )
    };
    if is_high_nasal_drop(fx, fy) || is_high_nasal_drop(fy, fx) {
        return 0.35;
    }
    1.0
}

/// Pairwise Taiwan-Mandarin syllable distance:
/// - `0.00`: exact tone-stripped match
/// - `0.15`: `zh/z`, `ch/c`, `sh/s`, `an/ang`, `en/eng`, `in/ing`
/// - `0.25`: non-transitive `n<->l`, `r<->l` (never `n<->r`), `f<->h`
/// - `0.35`: high-vowel nasal coda drop/add (`i<->ing`, `e<->eng` — learning gate only)
/// - `1.00`: unrelated
pub fn syllable_phonetic_distance(a: &str, b: &str) -> f32 {
    if a.is_empty() || b.is_empty() {
        return if a == b { 0.0 } else { 1.0 };
    }
    if a == b {
        return 0.0;
    }
    let (ix, fx) = split_syllable(a);
    let (iy, fy) = split_syllable(b);
    let id = initials_distance(ix, iy);
    let fd = finals_distance(fx, fy);
    if id >= 1.0 || fd >= 1.0 {
        1.0
    } else {
        id.max(fd)
    }
}

/// Minimum syllable phonetic distance across all Taiwan-Mandarin readings of two CJK chars.
pub fn char_phonetic_distance(a: char, b: char) -> f32 {
    if a == b {
        return 0.0;
    }
    let ra = zh_tw_pinyin_readings(a);
    let rb = zh_tw_pinyin_readings(b);
    let mut best = 1.0f32;
    for x in &ra {
        for y in &rb {
            best = best.min(syllable_phonetic_distance(x, y));
            if best == 0.0 {
                return 0.0;
            }
        }
    }
    best
}

fn expand_pinyin_keys(chars: &[char], coarse: bool) -> Vec<String> {
    let mut keys = vec![String::new()];
    for &ch in chars {
        let mut readings = zh_tw_pinyin_readings(ch);
        if readings.is_empty() {
            return Vec::new();
        }
        if coarse {
            for r in &mut readings {
                *r = coarse_fuzzy_syllable(r);
            }
            readings.sort();
            readings.dedup();
        }
        let mut next = Vec::new();
        'outer: for prefix in &keys {
            for r in &readings {
                let mut combined = String::with_capacity(prefix.len() + r.len() + 1);
                combined.push_str(prefix);
                if !combined.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(r);
                next.push(combined);
                if next.len() >= MAX_TERM_KEY_VARIANTS {
                    break 'outer;
                }
            }
        }
        keys = next;
    }
    keys
}

/// Whole-glossary homophone correction (tone-stripped pinyin keys with zh-TW heteronyms).
#[derive(Debug, Clone, Default)]
pub struct PhoneticGlossary {
    raw_terms: Vec<String>,
    terms_by_key: HashMap<String, String>,
    lengths: Vec<usize>,
}

impl PhoneticGlossary {
    pub fn new(terms: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let mut raw_terms = Vec::new();
        let mut index: HashMap<String, String> = HashMap::new();
        let mut ambiguous: HashSet<String> = HashSet::new();
        let mut length_set: HashSet<usize> = HashSet::new();

        for term in terms {
            let term = term.as_ref().trim();
            if term.is_empty() {
                continue;
            }
            raw_terms.push(term.to_string());
            let chars: Vec<char> = term.chars().collect();
            if chars.len() < 2 || !chars.iter().copied().all(is_chinese_character) {
                continue;
            }
            for key in expand_pinyin_keys(&chars, false) {
                if let Some(existing) = index.get(&key) {
                    if existing != term {
                        ambiguous.insert(key);
                        continue;
                    }
                }
                index.insert(key, term.to_string());
                length_set.insert(chars.len());
            }
        }
        for key in ambiguous {
            index.remove(&key);
        }
        let mut lengths: Vec<usize> = length_set.into_iter().collect();
        lengths.sort_by(|a, b| b.cmp(a));
        Self {
            raw_terms,
            terms_by_key: index,
            lengths,
        }
    }

    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, LailaisayError> {
        let value: Value = serde_json::from_slice(bytes)?;
        let terms = match value {
            Value::Array(items) => items
                .into_iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        Ok(Self::new(terms))
    }

    pub fn load_path(path: &Path) -> Result<Self, LailaisayError> {
        let data = std::fs::read(path)?;
        Self::from_json_bytes(&data)
    }

    pub fn is_empty(&self) -> bool {
        self.raw_terms.is_empty() && self.terms_by_key.is_empty()
    }

    pub fn terms(&self) -> &[String] {
        &self.raw_terms
    }

    pub fn correct(&self, text: &str) -> String {
        if self.terms_by_key.is_empty() || text.is_empty() {
            return text.to_string();
        }
        let mut chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if !is_chinese_character(chars[i]) {
                i += 1;
                continue;
            }
            let mut advance = 1;
            for &len in &self.lengths {
                if i + len > chars.len() {
                    continue;
                }
                let window = &chars[i..i + len];
                if !window.iter().copied().all(is_chinese_character) {
                    continue;
                }
                let keys = expand_pinyin_keys(window, false);
                if let Some(term) = keys.iter().find_map(|k| self.terms_by_key.get(k)) {
                    let term_chars: Vec<char> = term.chars().collect();
                    if is_meaningful_homophone_only_swap(window, &term_chars)
                        || !tones_agree(window, &term_chars)
                    {
                        continue;
                    }
                    if chars[i..i + len] != term_chars {
                        chars.splice(i..i + len, term_chars);
                    }
                    advance = len;
                    break;
                }
            }
            i += advance;
        }
        chars.into_iter().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TermOrigin {
    Glossary = 1,
    DictionaryPrompt = 2,
    DictionaryReplacementTarget = 3,
}

impl TermOrigin {
    fn is_user_dictionary(self) -> bool {
        !matches!(self, Self::Glossary)
    }
}

#[derive(Debug, Clone)]
struct IndexedTerm {
    canonical: String,
    chars: Vec<char>,
    origin: TermOrigin,
    app_bundles: Vec<String>,
}

impl IndexedTerm {
    fn matches_app(&self, app_bundle: Option<&str>) -> bool {
        let Some(bundle) = app_bundle.filter(|s| !s.is_empty()) else {
            return false;
        };
        self.app_bundles
            .iter()
            .any(|b| b.eq_ignore_ascii_case(bundle))
    }
}

#[derive(Debug, Clone)]
struct MixedTerm {
    canonical: String,
    units: Vec<PhoneticUnit>,
    origin: TermOrigin,
    app_bundles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneticUnit {
    Han(char),
    Ascii(String),
}

fn split_mixed_units(text: &str) -> Vec<(PhoneticUnit, usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if is_chinese_character(chars[i]) {
            out.push((PhoneticUnit::Han(chars[i]), i, i + 1));
            i += 1;
        } else if chars[i].is_ascii_alphanumeric() {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            out.push((PhoneticUnit::Ascii(word.to_ascii_lowercase()), start, i));
        } else {
            i += 1;
        }
    }
    out
}

/// Runtime phonetic matcher combining bundled glossary + user dictionary (`Prompt` &
/// `Replacement` targets) with Taiwan-Mandarin heteronyms, fuzzy matching, mixed
/// CJK+ASCII terms, and 3-zone acoustic confidence gating.
#[derive(Debug, Clone, Default)]
pub struct PhoneticMatcher {
    exact_cjk: HashMap<String, Vec<IndexedTerm>>,
    fuzzy_cjk: HashMap<String, Vec<IndexedTerm>>,
    cjk_lengths: Vec<usize>,
    mixed_terms: Vec<MixedTerm>,
    ascii_terms: Vec<(String, String, TermOrigin)>, // (lower, canonical, origin)
}

impl PhoneticMatcher {
    pub fn build(glossary: &PhoneticGlossary, dictionary: &CustomWordDictionary) -> Self {
        let mut matcher = Self::default();
        let mut length_set = HashSet::new();

        for term in glossary.terms() {
            matcher.insert_term(term, TermOrigin::Glossary, &[], &mut length_set);
        }
        if dictionary.is_enabled {
            for entry in dictionary.enabled_entries() {
                match entry.entry_type {
                    EntryType::Prompt => {
                        matcher.insert_term(
                            entry.original.trim(),
                            TermOrigin::DictionaryPrompt,
                            &entry.app_bundles,
                            &mut length_set,
                        );
                    }
                    EntryType::Replacement => {
                        let target = entry.replacement.trim();
                        // Skip punctuation-only and 1-char CJK targets (`裏→裡`).
                        if target.chars().all(|c| !c.is_alphanumeric()) {
                            continue;
                        }
                        if target.chars().count() < 2
                            && target.chars().all(is_chinese_character)
                        {
                            continue;
                        }
                        matcher.insert_term(
                            target,
                            TermOrigin::DictionaryReplacementTarget,
                            &entry.app_bundles,
                            &mut length_set,
                        );
                    }
                }
            }
        }

        let mut cjk_lengths: Vec<usize> = length_set.into_iter().collect();
        cjk_lengths.sort_by(|a, b| b.cmp(a));
        matcher.cjk_lengths = cjk_lengths;
        matcher
            .mixed_terms
            .sort_by(|a, b| b.units.len().cmp(&a.units.len()).then_with(|| b.origin.cmp(&a.origin)));
        matcher
    }

    fn insert_term(
        &mut self,
        term: &str,
        origin: TermOrigin,
        app_bundles: &[String],
        length_set: &mut HashSet<usize>,
    ) {
        let term = term.trim();
        if term.is_empty() {
            return;
        }
        let chars: Vec<char> = term.chars().collect();
        if chars.len() >= 2 && chars.iter().copied().all(is_chinese_character) {
            let item = IndexedTerm {
                canonical: term.to_string(),
                chars: chars.clone(),
                origin,
                app_bundles: app_bundles.to_vec(),
            };
            for key in expand_pinyin_keys(&chars, false) {
                let bucket = self.exact_cjk.entry(key).or_default();
                if let Some(existing) = bucket.iter_mut().find(|e| e.canonical == term) {
                    if origin > existing.origin {
                        existing.origin = origin;
                    }
                } else {
                    bucket.push(item.clone());
                }
            }
            for fkey in expand_pinyin_keys(&chars, true) {
                let bucket = self.fuzzy_cjk.entry(fkey).or_default();
                if let Some(existing) = bucket.iter_mut().find(|e| e.canonical == term) {
                    if origin > existing.origin {
                        existing.origin = origin;
                    }
                } else {
                    bucket.push(item.clone());
                }
            }
            length_set.insert(chars.len());
            return;
        }

        let has_han = chars.iter().copied().any(is_chinese_character);
        let has_ascii = chars.iter().any(|c| c.is_ascii_alphanumeric());
        if has_han && has_ascii {
            let units: Vec<PhoneticUnit> = split_mixed_units(term)
                .into_iter()
                .map(|(u, _, _)| u)
                .collect();
            if units.len() >= 2 {
                self.mixed_terms.push(MixedTerm {
                    canonical: term.to_string(),
                    units,
                    origin,
                    app_bundles: app_bundles.to_vec(),
                });
            }
        } else if has_ascii
            && !has_han
            && chars.len() >= 4
            && chars.iter().all(|c| c.is_ascii_alphanumeric())
            && chars.iter().any(|c| c.is_ascii_alphabetic())
        {
            let lower = term.to_ascii_lowercase();
            if !self.ascii_terms.iter().any(|(l, _, _)| l == &lower) {
                self.ascii_terms.push((lower, term.to_string(), origin));
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.exact_cjk.is_empty() && self.mixed_terms.is_empty() && self.ascii_terms.is_empty()
    }

    /// Apply confidence-gated phonetic matching across CJK, mixed CJK+ASCII, and ASCII terms.
    pub fn correct_with_context(
        &self,
        text: &str,
        segments: Option<&[TranscriptionSegment]>,
        app_bundle: Option<&str>,
    ) -> String {
        if self.is_empty() || text.is_empty() {
            return text.to_string();
        }
        let mut current = text.to_string();
        let char_probs = align_confidence_to_chars(&current, segments);
        current = self.apply_cjk(&current, &char_probs, app_bundle);

        if !self.mixed_terms.is_empty() {
            let char_probs = align_confidence_to_chars(&current, segments);
            current = self.apply_mixed(&current, &char_probs, app_bundle);
        }
        if !self.ascii_terms.is_empty() {
            let char_probs = align_confidence_to_chars(&current, segments);
            current = self.apply_ascii(&current, &char_probs);
        }
        current
    }

    fn pick_best_candidate<'a>(
        candidates: &'a [IndexedTerm],
        app_bundle: Option<&str>,
        allow_glossary: bool,
    ) -> Option<&'a IndexedTerm> {
        let filtered: Vec<&IndexedTerm> = candidates
            .iter()
            .filter(|c| allow_glossary || c.origin.is_user_dictionary())
            .collect();
        if filtered.is_empty() {
            return None;
        }
        if filtered.len() == 1 {
            return Some(filtered[0]);
        }
        // Higher origin (Dictionary beats Glossary) wins.
        let max_origin = filtered.iter().map(|c| c.origin).max().unwrap();
        let top_origin: Vec<&IndexedTerm> = filtered
            .into_iter()
            .filter(|c| c.origin == max_origin)
            .collect();
        if top_origin.len() == 1 {
            return Some(top_origin[0]);
        }
        // Disambiguate colliding terms by active app bundle if unique.
        let app_hits: Vec<&IndexedTerm> = top_origin
            .into_iter()
            .filter(|c| c.matches_app(app_bundle))
            .collect();
        if app_hits.len() == 1 {
            Some(app_hits[0])
        } else {
            None
        }
    }

    fn apply_cjk(
        &self,
        text: &str,
        char_probs: &[Option<f32>],
        app_bundle: Option<&str>,
    ) -> String {
        if self.exact_cjk.is_empty() {
            return text.to_string();
        }
        let mut chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if !is_chinese_character(chars[i]) {
                i += 1;
                continue;
            }
            let mut advance = 1;
            for &len in &self.cjk_lengths {
                if i + len > chars.len() {
                    continue;
                }
                let window = &chars[i..i + len];
                if !window.iter().copied().all(is_chinese_character) {
                    continue;
                }
                let win_prob = window_min_prob(char_probs, i, i + len);
                let is_high = win_prob.is_some_and(|p| p >= HIGH_CONFIDENCE_THRESHOLD);
                let is_low = win_prob.is_some_and(|p| p < LOW_CONFIDENCE_THRESHOLD);

                // Tier 1: Exact Taiwan-Mandarin pinyin match (incl. heteronyms).
                let exact_keys = expand_pinyin_keys(window, false);
                let mut exact_cands: Vec<&IndexedTerm> = Vec::new();
                for key in &exact_keys {
                    if let Some(list) = self.exact_cjk.get(key) {
                        for item in list {
                            if !exact_cands.iter().any(|e| e.canonical == item.canonical) {
                                exact_cands.push(item);
                            }
                        }
                    }
                }
                if !exact_cands.is_empty() {
                    // Already matches one of the valid canonical terms in this bucket -> keep it!
                    if exact_cands.iter().any(|c| c.chars.as_slice() == window) {
                        advance = len;
                        break;
                    }
                    let allow_glossary = !is_high && (len >= 3 || !is_high);
                    let owned: Vec<IndexedTerm> = exact_cands.into_iter().cloned().collect();
                    if let Some(best) = Self::pick_best_candidate(&owned, app_bundle, allow_glossary)
                    {
                        let permitted = !is_meaningful_homophone_only_swap(window, &best.chars)
                            && tones_agree(window, &best.chars)
                            && if is_high {
                                best.origin.is_user_dictionary() && len >= 3
                            } else {
                                true
                            };
                        if permitted {
                            chars.splice(i..i + len, best.chars.iter().copied());
                            advance = len;
                            break;
                        }
                    }
                }

                // Tier 2: Taiwan-Mandarin fuzzy match (dist <= 0.25, never on High confidence).
                if !is_high {
                    let fuzzy_keys = expand_pinyin_keys(window, true);
                    let mut fuzzy_cands: Vec<IndexedTerm> = Vec::new();
                    for fkey in &fuzzy_keys {
                        if let Some(list) = self.fuzzy_cjk.get(fkey) {
                            for item in list {
                                if item.chars.as_slice() == window
                                    || is_meaningful_homophone_only_swap(window, &item.chars)
                                {
                                    continue;
                                }
                                if fuzzy_cands.iter().any(|e| e.canonical == item.canonical) {
                                    continue;
                                }
                                let max_changed = (len + 1) / 2;
                                let mut changed = 0usize;
                                let mut ok = true;
                                for (&wc, &tc) in window.iter().zip(item.chars.iter()) {
                                    if wc == tc {
                                        continue;
                                    }
                                    changed += 1;
                                    if char_phonetic_distance(wc, tc) > 0.25 {
                                        ok = false;
                                        break;
                                    }
                                }
                                if !ok || changed == 0 || changed > max_changed {
                                    continue;
                                }
                                // Medium/unknown: user dictionary len >= 3 only.
                                // Low: user dictionary len >= 2, or glossary len >= 3.
                                let allowed = if is_low {
                                    item.origin.is_user_dictionary() || len >= 3
                                } else {
                                    item.origin.is_user_dictionary() && len >= 3
                                };
                                if allowed {
                                    fuzzy_cands.push(item.clone());
                                }
                            }
                        }
                    }
                    if let Some(best) = Self::pick_best_candidate(&fuzzy_cands, app_bundle, is_low)
                    {
                        chars.splice(i..i + len, best.chars.iter().copied());
                        advance = len;
                        break;
                    }
                }
            }
            i += advance;
        }
        chars.into_iter().collect()
    }

    fn apply_mixed(
        &self,
        text: &str,
        char_probs: &[Option<f32>],
        app_bundle: Option<&str>,
    ) -> String {
        let chars: Vec<char> = text.chars().collect();
        let units = split_mixed_units(text);
        if units.len() < 2 {
            return text.to_string();
        }
        let mut replacements: Vec<(usize, usize, String)> = Vec::new();
        let mut ui = 0usize;
        while ui < units.len() {
            let mut matched = false;
            let mut ordered: Vec<&MixedTerm> = self.mixed_terms.iter().collect();
            if let Some(bundle) = app_bundle.filter(|s| !s.is_empty()) {
                ordered.sort_by_key(|t| {
                    let hit = t
                        .app_bundles
                        .iter()
                        .any(|b| b.eq_ignore_ascii_case(bundle));
                    std::cmp::Reverse(hit)
                });
            }
            for term in ordered {
                let ulen = term.units.len();
                if ui + ulen > units.len() {
                    continue;
                }
                let start_ch = units[ui].1;
                let end_ch = units[ui + ulen - 1].2;
                // Must be contiguous (no intervening punctuation/spaces beyond 1 space).
                let span_text: String = chars[start_ch..end_ch].iter().collect();
                if span_text == term.canonical {
                    ui += ulen;
                    matched = true;
                    break;
                }
                if span_text.chars().any(|c| "。，！？；：、".contains(c)) {
                    continue;
                }
                let win_prob = window_min_prob(char_probs, start_ch, end_ch);
                let is_high = win_prob.is_some_and(|p| p >= HIGH_CONFIDENCE_THRESHOLD);
                let is_low = win_prob.is_some_and(|p| p < LOW_CONFIDENCE_THRESHOLD);
                let max_cjk_dist = if is_low { 0.25 } else { 0.0 };

                let mut all_match = true;
                for (k, want) in term.units.iter().enumerate() {
                    match (&units[ui + k].0, want) {
                        (PhoneticUnit::Ascii(a), PhoneticUnit::Ascii(b)) => {
                            if a != b {
                                all_match = false;
                                break;
                            }
                        }
                        (PhoneticUnit::Han(a), PhoneticUnit::Han(b)) => {
                            if char_phonetic_distance(*a, *b) > max_cjk_dist {
                                all_match = false;
                                break;
                            }
                        }
                        _ => {
                            all_match = false;
                            break;
                        }
                    }
                }
                if all_match && (!is_high || term.origin.is_user_dictionary()) {
                    replacements.push((start_ch, end_ch, term.canonical.clone()));
                    ui += ulen;
                    matched = true;
                    break;
                }
            }
            if !matched {
                ui += 1;
            }
        }
        if replacements.is_empty() {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut prev = 0usize;
        for (s, e, rep) in replacements {
            out.extend(&chars[prev..s]);
            out.push_str(&rep);
            prev = e;
        }
        out.extend(&chars[prev..]);
        out
    }

    fn apply_ascii(&self, text: &str, char_probs: &[Option<f32>]) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0usize;
        while i < chars.len() {
            if !chars[i].is_ascii_alphanumeric() {
                out.push(chars[i]);
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let token: String = chars[start..i].iter().collect();
            let lower = token.to_ascii_lowercase();
            let win_prob = window_min_prob(char_probs, start, i);
            let is_low = win_prob.is_some_and(|p| p < LOW_CONFIDENCE_THRESHOLD);

            if let Some((_, canonical, _)) = self.ascii_terms.iter().find(|(l, _, _)| l == &lower) {
                out.push_str(canonical);
            } else if is_low && token.len() >= 4 {
                let mut best: Option<(&str, f64)> = None;
                for (l, canonical, _) in &self.ascii_terms {
                    if l.as_bytes().first() != lower.as_bytes().first() {
                        continue;
                    }
                    let dist = ascii_edit_distance(&lower, l) as f64;
                    let ratio = dist / lower.len().max(l.len()) as f64;
                    if ratio <= 0.30 && best.is_none_or(|(_, br)| ratio < br) {
                        best = Some((canonical.as_str(), ratio));
                    }
                }
                if let Some((canonical, _)) = best {
                    out.push_str(canonical);
                } else {
                    out.push_str(&token);
                }
            } else {
                out.push_str(&token);
            }
        }
        out
    }
}

fn align_confidence_to_chars(
    text: &str,
    segments: Option<&[TranscriptionSegment]>,
) -> Vec<Option<f32>> {
    let chars: Vec<char> = text.chars().collect();
    let mut probs = vec![None; chars.len()];
    let Some(segments) = segments else {
        return probs;
    };
    let mut cursor = 0usize;
    for seg in segments {
        let base_prob = seg.mean_prob.or(seg.min_prob);
        let seg_clean: Vec<char> = seg
            .text
            .chars()
            .filter(|c| !c.is_whitespace() && !is_skip_punct(*c))
            .collect();
        if let Some(p) = base_prob {
            if !seg_clean.is_empty() {
                let mut matched_end = cursor;
                let mut seg_i = 0usize;
                let mut scan = cursor;
                while scan < chars.len() && seg_i < seg_clean.len() {
                    if chars[scan] == seg_clean[seg_i] {
                        probs[scan] = Some(p);
                        seg_i += 1;
                        matched_end = scan + 1;
                    }
                    scan += 1;
                }
                if seg_i > 0 {
                    cursor = matched_end;
                } else if segments.len() == 1 {
                    for slot in &mut probs {
                        *slot = Some(p);
                    }
                }
            } else if segments.len() == 1 {
                for slot in &mut probs {
                    *slot = Some(p);
                }
            }
        }
        // Overlay lower probabilities from explicit `uncertain_spans`.
        for span in &seg.uncertain_spans {
            let sp_chars: Vec<char> = span.text.chars().collect();
            if sp_chars.is_empty() || sp_chars.len() > chars.len() {
                continue;
            }
            if let Some(pos) =
                (0..=chars.len() - sp_chars.len()).find(|&p| chars[p..p + sp_chars.len()] == sp_chars[..])
            {
                for slot in &mut probs[pos..pos + sp_chars.len()] {
                    *slot = Some(match *slot {
                        Some(old) => old.min(span.min_prob),
                        None => span.min_prob,
                    });
                }
            }
        }
    }
    probs
}

fn is_skip_punct(c: char) -> bool {
    matches!(c, '。' | '，' | '、' | '？' | '！' | '；' | '：' | ',' | '.' | '?' | '!')
}

fn window_min_prob(char_probs: &[Option<f32>], start: usize, end: usize) -> Option<f32> {
    let mut min_p: Option<f32> = None;
    for &p in &char_probs[start..end.min(char_probs.len())] {
        if let Some(v) = p {
            min_p = Some(match min_p {
                Some(cur) => cur.min(v),
                None => v,
            });
        }
    }
    min_p
}

fn ascii_edit_distance(a: &str, b: &str) -> usize {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = if a[i - 1] == b[j - 1] {
                prev[j - 1]
            } else {
                1 + prev[j - 1].min(prev[j]).min(cur[j - 1])
            };
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom_words::CustomWordEntry;
    use crate::punctuation::UncertainSpan;

    #[test]
    fn homophone_variant_is_corrected() {
        let glossary = PhoneticGlossary::new(["當責", "燈塔學校"]);
        assert_eq!(glossary.correct("我們強調當則的文化"), "我們強調當責的文化");
        assert_eq!(glossary.correct("登塔學校很棒"), "燈塔學校很棒");
    }

    #[test]
    fn correct_or_unrelated_is_untouched() {
        let glossary = PhoneticGlossary::new(["當責", "燈塔學校"]);
        assert_eq!(glossary.correct("當責文化很重要"), "當責文化很重要");
        assert_eq!(glossary.correct("今天天氣很好"), "今天天氣很好");
    }

    #[test]
    fn mixed_non_cjk_is_safe() {
        let glossary = PhoneticGlossary::new(["當責"]);
        assert_eq!(glossary.correct("7個習慣的當則精神"), "7個習慣的當責精神");
        assert_eq!(glossary.correct("OK，沒問題。"), "OK，沒問題。");
    }

    #[test]
    fn longer_term_wins() {
        let glossary = PhoneticGlossary::new(["燈塔", "燈塔學校"]);
        assert_eq!(glossary.correct("登塔學校在山上"), "燈塔學校在山上");
    }

    #[test]
    fn heteronyms_and_non_transitive_tw_phonetic_distance() {
        let glossary = PhoneticGlossary::new(["協調領導人", "個人成長", "行動方案"]);
        assert_eq!(glossary.correct("請協掉領導人主持"), "請協調領導人主持");
        assert_eq!(glossary.correct("重視個人程掌"), "重視個人成長");
        assert_eq!(glossary.correct("團隊的型動方案"), "團隊的行動方案");

        assert!(syllable_phonetic_distance("zhai", "zai") <= 0.15);
        assert!(syllable_phonetic_distance("nan", "lan") <= 0.25);
        assert!(syllable_phonetic_distance("ran", "lan") <= 0.25);
        assert!(
            syllable_phonetic_distance("nan", "ran") >= 1.0,
            "n<->r must never be transitive through l"
        );
        assert!(
            syllable_phonetic_distance("ma", "man") >= 1.0,
            "bare vowel ma must not conflate with man"
        );
        assert!(syllable_phonetic_distance("mi", "ming") <= 0.35);
    }

    #[test]
    fn three_zone_confidence_protects_high_and_repairs_low() {
        let glossary = PhoneticGlossary::new(["一些", "燈塔學校"]);
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::prompt("主動積極"));
        dict.add_entry(CustomWordEntry::prompt("OpenWrt"));
        dict.add_entry(CustomWordEntry::replacement("七個習慣", "7個習慣"));
        let matcher = PhoneticMatcher::build(&glossary, &dict);

        // High confidence (>= 0.88): bundled 2-char glossary `一些` must NOT rewrite `一寫`
        let high_seg =
            TranscriptionSegment::new("我們一寫一下", 0.0, 1.0).with_confidence(Some(0.95), Some(0.92), vec![]);
        assert_eq!(
            matcher.correct_with_context("我們一寫一下", Some(&[high_seg]), None),
            "我們一寫一下"
        );

        // Low confidence (< 0.68): fuzzy retroflex/nasal and ASCII brand repair fire
        let low_seg = TranscriptionSegment::new("登塔學校使用 openwkt 推動7個吸慣", 0.0, 2.0)
            .with_confidence(
                Some(0.92),
                Some(0.42),
                vec![
                    UncertainSpan {
                        text: "登塔學校".into(),
                        char_start: 0,
                        char_end: 4,
                        min_prob: 0.42,
                    },
                    UncertainSpan {
                        text: "openwkt".into(),
                        char_start: 7,
                        char_end: 14,
                        min_prob: 0.48,
                    },
                    UncertainSpan {
                        text: "7個吸慣".into(),
                        char_start: 17,
                        char_end: 21,
                        min_prob: 0.50,
                    },
                ],
            );
        assert_eq!(
            matcher.correct_with_context(
                "登塔學校使用 openwkt 推動7個吸慣",
                Some(&[low_seg]),
                None
            ),
            "燈塔學校使用 OpenWrt 推動7個習慣"
        );
    }

    #[test]
    fn meaningful_homophones_are_never_swapped_by_glossary_or_matcher() {
        let glossary = PhoneticGlossary::new(["一致地", "行動方案"]);
        assert_eq!(
            glossary.correct("團隊建立一致的型動方案"),
            "團隊建立一致的行動方案"
        );
        let matcher = PhoneticMatcher::build(&glossary, &CustomWordDictionary::default());
        assert_eq!(
            matcher.correct_with_context("團隊建立一致的型動方案", None, None),
            "團隊建立一致的行動方案"
        );
    }

    #[test]
    fn tone_different_common_word_is_not_rewritten_to_a_glossary_homophone() {
        // 時間 (shí jiān) shares the tone-stripped key `shi jian` with 實踐 (shí jiàn),
        // but it is a different, far more common word and must stay as spoken.
        let glossary = PhoneticGlossary::new(["實踐"]);
        let mut with_prompt = CustomWordDictionary::default();
        with_prompt.add_entry(CustomWordEntry::prompt("實踐"));
        for text in ["我沒有時間", "請問現在是什麼時間", "這段時間很忙"] {
            assert_eq!(glossary.correct(text), text, "glossary: {text}");
            for dict in [&CustomWordDictionary::default(), &with_prompt] {
                let matcher = PhoneticMatcher::build(&glossary, dict);
                assert_eq!(
                    matcher.correct_with_context(text, None, None),
                    text,
                    "matcher: {text}"
                );
            }
        }
    }

    #[test]
    fn same_tone_homophone_of_a_term_is_still_rewritten() {
        // 十件 and 實踐 are both shí jiàn: a genuine homophone slip stays correctable.
        let glossary = PhoneticGlossary::new(["實踐"]);
        assert_eq!(glossary.correct("請十件這個想法"), "請實踐這個想法");
        let matcher = PhoneticMatcher::build(&glossary, &CustomWordDictionary::default());
        assert_eq!(
            matcher.correct_with_context("請十件這個想法", None, None),
            "請實踐這個想法"
        );
    }
}
