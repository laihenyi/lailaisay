//! Offline STT / post-processing evaluation harness (pure Rust, CI-safe).
//!
//! Computes CJK-aware CER, mixed CJK+English WER, punctuation-sensitive CER,
//! hallucination leak rate, substitution confusion pairs, per-tag breakdowns,
//! latency/RTF summaries, and signed regression gating for `lailaisay-cli bench`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::chinese::is_chinese_character;
use crate::error::LailaisayError;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalNormalizeOptions {
    #[serde(default = "default_true")]
    pub ignore_punctuation: bool,
    #[serde(default = "default_true")]
    pub ignore_case: bool,
    #[serde(default = "default_true")]
    pub collapse_whitespace: bool,
    #[serde(default = "default_true")]
    pub normalize_fullwidth_ascii: bool,
}

impl Default for EvalNormalizeOptions {
    fn default() -> Self {
        Self {
            ignore_punctuation: true,
            ignore_case: true,
            collapse_whitespace: true,
            normalize_fullwidth_ascii: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EvalToken {
    Cjk(char),
    Word(String),
    Punct(char),
}

impl EvalToken {
    pub fn display_str(&self) -> String {
        match self {
            Self::Cjk(c) | Self::Punct(c) => c.to_string(),
            Self::Word(w) => w.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchSegment {
    pub text: String,
    pub start: f64,
    pub end: f64,
    #[serde(default, alias = "avgProb", skip_serializing_if = "Option::is_none")]
    pub mean_prob: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_prob: Option<f32>,
}

/// One evaluation case in a JSONL or JSON-array benchmark manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchCase {
    pub id: String,
    #[serde(default, alias = "audio_path", skip_serializing_if = "Option::is_none")]
    pub audio_path: Option<String>,
    #[serde(default, alias = "raw_stt", skip_serializing_if = "Option::is_none")]
    pub raw_stt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<BenchSegment>,
    #[serde(default, alias = "app_bundle", skip_serializing_if = "Option::is_none")]
    pub app_bundle: Option<String>,
    #[serde(
        default,
        alias = "cursor_context",
        skip_serializing_if = "Option::is_none"
    )]
    pub cursor_context: Option<String>,
    #[serde(alias = "expected_local")]
    pub expected_local: String,
    #[serde(
        default,
        alias = "expected_final",
        skip_serializing_if = "Option::is_none"
    )]
    pub expected_final: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl BenchCase {
    pub fn target_text(&self, use_final: bool) -> &str {
        if use_final {
            self.expected_final
                .as_deref()
                .unwrap_or(self.expected_local.as_str())
        } else {
            self.expected_local.as_str()
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditCounts {
    pub substitutions: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub ref_len: usize,
}

impl EditCounts {
    pub fn total_edits(&self) -> usize {
        self.substitutions + self.insertions + self.deletions
    }

    pub fn rate(&self) -> f64 {
        if self.ref_len == 0 {
            if self.total_edits() == 0 {
                0.0
            } else {
                1.0
            }
        } else {
            self.total_edits() as f64 / self.ref_len as f64
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfusionPair {
    pub expected: String,
    pub actual: String,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SampleTiming {
    pub audio_secs: Option<f64>,
    pub stt_ms: Option<f64>,
    pub local_ms: f64,
    pub enhance_ms: Option<f64>,
    pub total_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SampleEval {
    pub id: String,
    pub expected: String,
    pub actual: String,
    pub cer: f64,
    pub punct_cer: f64,
    pub mixed_wer: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub en_wer: Option<f64>,
    pub exact_match: bool,
    pub normalized_exact: bool,
    pub char_edits: EditCounts,
    pub punct_char_edits: EditCounts,
    pub token_edits: EditCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub en_word_edits: Option<EditCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_ms: Option<f64>,
    pub local_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enhance_ms: Option<f64>,
    pub total_ms: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confusions: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagMetrics {
    pub count: usize,
    pub micro_cer: f64,
    pub micro_mixed_wer: f64,
    pub exact_match_rate: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencySummary {
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_audio_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_rtf: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalReport {
    pub total_cases: usize,
    pub micro_cer: f64,
    pub macro_cer: f64,
    pub micro_punct_cer: f64,
    pub micro_mixed_wer: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub micro_en_wer: Option<f64>,
    pub exact_match_rate: f64,
    pub normalized_exact_rate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hallucination_leak_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_confusions: Vec<ConfusionPair>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_tag: BTreeMap<String, TagMetrics>,
    pub latency: LatencySummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<SampleEval>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegressionResult {
    pub passed: bool,
    pub current_cer: f64,
    pub baseline_cer: f64,
    pub delta_cer: f64,
    pub max_cer_regression: f64,
}

/// Load a JSONL or JSON-array benchmark manifest from disk.
pub fn load_bench_manifest(path: &Path) -> Result<Vec<BenchCase>, LailaisayError> {
    let text = std::fs::read_to_string(path)?;
    parse_bench_manifest(&text)
}

/// Parse either a JSON array `[...]` or JSONL (blank lines and `#` comments ignored).
pub fn parse_bench_manifest(text: &str) -> Result<Vec<BenchCase>, LailaisayError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        return Ok(serde_json::from_str(trimmed)?);
    }
    let mut cases = Vec::new();
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        cases.push(serde_json::from_str(l)?);
    }
    Ok(cases)
}

fn normalize_char(c: char, opts: &EvalNormalizeOptions) -> char {
    let c = if opts.normalize_fullwidth_ascii {
        match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            0x3000 => ' ',
            _ => c,
        }
    } else {
        c
    };
    if opts.ignore_case && c.is_ascii_uppercase() {
        c.to_ascii_lowercase()
    } else {
        c
    }
}

fn is_eval_punct(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '。' | '，'
                | '、'
                | '；'
                | '：'
                | '？'
                | '！'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '《'
                | '》'
                | '〈'
                | '〉'
                | '—'
                | '…'
                | '·'
                | '‧'
                | '～'
                | '“'
                | '”'
                | '‘'
                | '’'
        )
}

/// Tokenize text into CJK single-character units, contiguous ASCII word units,
/// and (when `!ignore_punctuation`) punctuation units.
pub fn tokenize_mixed(text: &str, opts: &EvalNormalizeOptions) -> Vec<EvalToken> {
    let mut out = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<EvalToken>| {
        if !word.is_empty() {
            out.push(EvalToken::Word(std::mem::take(word)));
        }
    };

    for raw in text.chars() {
        let c = normalize_char(raw, opts);
        if is_chinese_character(c) {
            flush(&mut word, &mut out);
            out.push(EvalToken::Cjk(c));
        } else if c.is_ascii_alphanumeric() || (c == '\'' && !word.is_empty()) {
            word.push(c);
        } else if c.is_whitespace() {
            flush(&mut word, &mut out);
        } else if is_eval_punct(c) {
            flush(&mut word, &mut out);
            if !opts.ignore_punctuation {
                out.push(EvalToken::Punct(c));
            }
        } else {
            flush(&mut word, &mut out);
            out.push(EvalToken::Word(c.to_string()));
        }
    }
    flush(&mut word, &mut out);
    out
}

fn normalized_chars(text: &str, opts: &EvalNormalizeOptions) -> Vec<char> {
    let mut out = Vec::new();
    let mut prev_ws = false;
    for raw in text.chars() {
        let c = normalize_char(raw, opts);
        if c.is_whitespace() {
            if !opts.collapse_whitespace {
                out.push(c);
            } else if !prev_ws && !out.is_empty() {
                // Keep a space only between two ASCII alphanumerics so Chinese
                // spacing noise does not inflate CER.
                prev_ws = true;
            }
            continue;
        }
        if opts.ignore_punctuation && is_eval_punct(c) {
            continue;
        }
        if prev_ws {
            if let Some(&last) = out.last() {
                if last.is_ascii_alphanumeric() && c.is_ascii_alphanumeric() {
                    out.push(' ');
                }
            }
            prev_ws = false;
        }
        out.push(c);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Match,
    Sub,
    Del,
    Ins,
}

fn align_edit_counts<T: PartialEq>(reference: &[T], hypothesis: &[T]) -> (EditCounts, Vec<Op>) {
    let n = reference.len();
    let m = hypothesis.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    let mut bt = vec![vec![Op::Match; m + 1]; n + 1];
    for i in 1..=n {
        dp[i][0] = i;
        bt[i][0] = Op::Del;
    }
    for j in 1..=m {
        dp[0][j] = j;
        bt[0][j] = Op::Ins;
    }
    for i in 1..=n {
        for j in 1..=m {
            if reference[i - 1] == hypothesis[j - 1] {
                dp[i][j] = dp[i - 1][j - 1];
                bt[i][j] = Op::Match;
            } else {
                let sub = dp[i - 1][j - 1] + 1;
                let del = dp[i - 1][j] + 1;
                let ins = dp[i][j - 1] + 1;
                if sub <= del && sub <= ins {
                    dp[i][j] = sub;
                    bt[i][j] = Op::Sub;
                } else if del <= ins {
                    dp[i][j] = del;
                    bt[i][j] = Op::Del;
                } else {
                    dp[i][j] = ins;
                    bt[i][j] = Op::Ins;
                }
            }
        }
    }

    let mut ops = Vec::with_capacity(n + m);
    let mut i = n;
    let mut j = m;
    let mut counts = EditCounts {
        substitutions: 0,
        insertions: 0,
        deletions: 0,
        ref_len: n,
    };
    while i > 0 || j > 0 {
        let op = bt[i][j];
        ops.push(op);
        match op {
            Op::Match => {
                i -= 1;
                j -= 1;
            }
            Op::Sub => {
                counts.substitutions += 1;
                i -= 1;
                j -= 1;
            }
            Op::Del => {
                counts.deletions += 1;
                i -= 1;
            }
            Op::Ins => {
                counts.insertions += 1;
                j -= 1;
            }
        }
    }
    ops.reverse();
    (counts, ops)
}

fn extract_confusions(
    reference: &[EvalToken],
    hypothesis: &[EvalToken],
    ops: &[Op],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    let mut exp_run: Vec<String> = Vec::new();
    let mut act_run: Vec<String> = Vec::new();

    let flush = |exp_run: &mut Vec<String>,
                 act_run: &mut Vec<String>,
                 out: &mut Vec<(String, String)>| {
        if !exp_run.is_empty() && !act_run.is_empty() && exp_run.len() <= 4 && act_run.len() <= 4 {
            out.push((exp_run.concat(), act_run.concat()));
        }
        exp_run.clear();
        act_run.clear();
    };

    for &op in ops {
        match op {
            Op::Match => {
                flush(&mut exp_run, &mut act_run, &mut out);
                i += 1;
                j += 1;
            }
            Op::Sub => {
                exp_run.push(reference[i].display_str());
                act_run.push(hypothesis[j].display_str());
                i += 1;
                j += 1;
            }
            Op::Del => {
                exp_run.push(reference[i].display_str());
                i += 1;
            }
            Op::Ins => {
                act_run.push(hypothesis[j].display_str());
                j += 1;
            }
        }
    }
    flush(&mut exp_run, &mut act_run, &mut out);
    out
}

/// Evaluate a single prediction against `case.expected_local` (or `expected_final` if selected).
pub fn evaluate_sample(
    case: &BenchCase,
    actual: &str,
    timing: SampleTiming,
    opts: &EvalNormalizeOptions,
) -> SampleEval {
    evaluate_sample_against(case, &case.expected_local, actual, timing, opts)
}

/// Evaluate a prediction against an explicit target string (e.g. `expected_final` when `--enhance`).
pub fn evaluate_sample_against(
    case: &BenchCase,
    expected: &str,
    actual: &str,
    timing: SampleTiming,
    opts: &EvalNormalizeOptions,
) -> SampleEval {
    let ref_chars = normalized_chars(expected, opts);
    let hyp_chars = normalized_chars(actual, opts);
    let (char_edits, _) = align_edit_counts(&ref_chars, &hyp_chars);

    let punct_opts = EvalNormalizeOptions {
        ignore_punctuation: false,
        ..opts.clone()
    };
    let ref_punct_chars = normalized_chars(expected, &punct_opts);
    let hyp_punct_chars = normalized_chars(actual, &punct_opts);
    let (punct_char_edits, _) = align_edit_counts(&ref_punct_chars, &hyp_punct_chars);

    let ref_tokens = tokenize_mixed(expected, opts);
    let hyp_tokens = tokenize_mixed(actual, opts);
    let (token_edits, token_ops) = align_edit_counts(&ref_tokens, &hyp_tokens);
    let confusions = extract_confusions(&ref_tokens, &hyp_tokens, &token_ops);

    let ref_en: Vec<&str> = ref_tokens
        .iter()
        .filter_map(|t| match t {
            EvalToken::Word(w) if w.chars().any(|c| c.is_ascii_alphabetic()) => Some(w.as_str()),
            _ => None,
        })
        .collect();
    let hyp_en: Vec<&str> = hyp_tokens
        .iter()
        .filter_map(|t| match t {
            EvalToken::Word(w) if w.chars().any(|c| c.is_ascii_alphabetic()) => Some(w.as_str()),
            _ => None,
        })
        .collect();
    let (en_word_edits, en_wer) = if ref_en.is_empty() && hyp_en.is_empty() {
        (None, None)
    } else {
        let (ec, _) = align_edit_counts(&ref_en, &hyp_en);
        let rate = ec.rate();
        (Some(ec), Some(rate))
    };

    SampleEval {
        id: case.id.clone(),
        expected: expected.to_string(),
        actual: actual.to_string(),
        cer: char_edits.rate(),
        punct_cer: punct_char_edits.rate(),
        mixed_wer: token_edits.rate(),
        en_wer,
        exact_match: expected.trim() == actual.trim(),
        normalized_exact: ref_chars == hyp_chars,
        char_edits,
        punct_char_edits,
        token_edits,
        en_word_edits,
        audio_secs: timing.audio_secs,
        stt_ms: timing.stt_ms,
        local_ms: timing.local_ms,
        enhance_ms: timing.enhance_ms,
        total_ms: timing.total_ms,
        tags: case.tags.clone(),
        confusions,
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Aggregate individual sample evaluations into a full benchmark report.
pub fn aggregate_report(samples: Vec<SampleEval>, top_k_confusions: usize) -> EvalReport {
    let total_cases = samples.len();
    if total_cases == 0 {
        return EvalReport {
            total_cases: 0,
            micro_cer: 0.0,
            macro_cer: 0.0,
            micro_punct_cer: 0.0,
            micro_mixed_wer: 0.0,
            micro_en_wer: None,
            exact_match_rate: 1.0,
            normalized_exact_rate: 1.0,
            hallucination_leak_rate: None,
            top_confusions: Vec::new(),
            by_tag: BTreeMap::new(),
            latency: LatencySummary {
                mean_ms: 0.0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                total_audio_secs: None,
                mean_rtf: None,
            },
            samples,
        };
    }

    let sum_char_edits: usize = samples.iter().map(|s| s.char_edits.total_edits()).sum();
    let sum_char_ref: usize = samples.iter().map(|s| s.char_edits.ref_len).sum();
    let micro_cer = if sum_char_ref == 0 {
        if sum_char_edits == 0 {
            0.0
        } else {
            1.0
        }
    } else {
        sum_char_edits as f64 / sum_char_ref as f64
    };
    let macro_cer = samples.iter().map(|s| s.cer).sum::<f64>() / total_cases as f64;

    let sum_punct_edits: usize = samples
        .iter()
        .map(|s| s.punct_char_edits.total_edits())
        .sum();
    let sum_punct_ref: usize = samples.iter().map(|s| s.punct_char_edits.ref_len).sum();
    let micro_punct_cer = if sum_punct_ref == 0 {
        if sum_punct_edits == 0 {
            0.0
        } else {
            1.0
        }
    } else {
        sum_punct_edits as f64 / sum_punct_ref as f64
    };

    let sum_tok_edits: usize = samples.iter().map(|s| s.token_edits.total_edits()).sum();
    let sum_tok_ref: usize = samples.iter().map(|s| s.token_edits.ref_len).sum();
    let micro_mixed_wer = if sum_tok_ref == 0 {
        if sum_tok_edits == 0 {
            0.0
        } else {
            1.0
        }
    } else {
        sum_tok_edits as f64 / sum_tok_ref as f64
    };

    let en_edits: Vec<EditCounts> = samples.iter().filter_map(|s| s.en_word_edits).collect();
    let micro_en_wer = if en_edits.is_empty() {
        None
    } else {
        let e: usize = en_edits.iter().map(EditCounts::total_edits).sum();
        let r: usize = en_edits.iter().map(|c| c.ref_len).sum();
        Some(if r == 0 {
            if e == 0 {
                0.0
            } else {
                1.0
            }
        } else {
            e as f64 / r as f64
        })
    };

    let exact_match_rate =
        samples.iter().filter(|s| s.exact_match).count() as f64 / total_cases as f64;
    let normalized_exact_rate =
        samples.iter().filter(|s| s.normalized_exact).count() as f64 / total_cases as f64;

    let empty_refs: Vec<&SampleEval> = samples
        .iter()
        .filter(|s| s.expected.trim().is_empty())
        .collect();
    let hallucination_leak_rate = if empty_refs.is_empty() {
        None
    } else {
        let leaked = empty_refs
            .iter()
            .filter(|s| !s.actual.trim().is_empty())
            .count();
        Some(leaked as f64 / empty_refs.len() as f64)
    };

    let mut conf_counts: HashMap<(String, String), usize> = HashMap::new();
    for s in &samples {
        for (exp, act) in &s.confusions {
            *conf_counts.entry((exp.clone(), act.clone())).or_insert(0) += 1;
        }
    }
    let mut top_confusions: Vec<ConfusionPair> = conf_counts
        .into_iter()
        .map(|((expected, actual), count)| ConfusionPair {
            expected,
            actual,
            count,
        })
        .collect();
    top_confusions.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.expected.cmp(&b.expected))
            .then_with(|| a.actual.cmp(&b.actual))
    });
    top_confusions.truncate(top_k_confusions);

    let mut tag_groups: BTreeMap<String, Vec<&SampleEval>> = BTreeMap::new();
    for s in &samples {
        for tag in &s.tags {
            tag_groups.entry(tag.clone()).or_default().push(s);
        }
    }
    let by_tag = tag_groups
        .into_iter()
        .map(|(tag, group)| {
            let count = group.len();
            let ce: usize = group.iter().map(|s| s.char_edits.total_edits()).sum();
            let cr: usize = group.iter().map(|s| s.char_edits.ref_len).sum();
            let te: usize = group.iter().map(|s| s.token_edits.total_edits()).sum();
            let tr: usize = group.iter().map(|s| s.token_edits.ref_len).sum();
            let em = group.iter().filter(|s| s.exact_match).count();
            let metrics = TagMetrics {
                count,
                micro_cer: if cr == 0 {
                    if ce == 0 {
                        0.0
                    } else {
                        1.0
                    }
                } else {
                    ce as f64 / cr as f64
                },
                micro_mixed_wer: if tr == 0 {
                    if te == 0 {
                        0.0
                    } else {
                        1.0
                    }
                } else {
                    te as f64 / tr as f64
                },
                exact_match_rate: em as f64 / count as f64,
            };
            (tag, metrics)
        })
        .collect();

    let mut totals: Vec<f64> = samples.iter().map(|s| s.total_ms).collect();
    totals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mean_ms = totals.iter().sum::<f64>() / total_cases as f64;
    let p50_ms = percentile(&totals, 0.50);
    let p95_ms = percentile(&totals, 0.95);

    let audio_samples: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|s| {
            let a = s.audio_secs?;
            let ms = s.stt_ms.unwrap_or(s.total_ms);
            Some((a, ms))
        })
        .collect();
    let (total_audio_secs, mean_rtf) = if audio_samples.is_empty() {
        (None, None)
    } else {
        let tot_audio: f64 = audio_samples.iter().map(|(a, _)| *a).sum();
        let tot_stt_s: f64 = audio_samples.iter().map(|(_, ms)| *ms / 1000.0).sum();
        let rtf = if tot_audio > 0.0 {
            Some(tot_stt_s / tot_audio)
        } else {
            None
        };
        (Some(tot_audio), rtf)
    };

    EvalReport {
        total_cases,
        micro_cer,
        macro_cer,
        micro_punct_cer,
        micro_mixed_wer,
        micro_en_wer,
        exact_match_rate,
        normalized_exact_rate,
        hallucination_leak_rate,
        top_confusions,
        by_tag,
        latency: LatencySummary {
            mean_ms,
            p50_ms,
            p95_ms,
            total_audio_secs,
            mean_rtf,
        },
        samples,
    }
}

/// Compare `current.micro_cer` against `baseline.micro_cer`.
///
/// `max_cer_regression` is signed:
/// - `0.005` allows up to +0.5% CER drift.
/// - `0.0` requires no regression.
/// - `-0.005` requires at least 0.5% absolute CER improvement (Phase 7 gate).
pub fn check_regression(
    current: &EvalReport,
    baseline: &EvalReport,
    max_cer_regression: f64,
) -> RegressionResult {
    let delta_cer = current.micro_cer - baseline.micro_cer;
    let passed = delta_cer <= max_cer_regression + 1e-12;
    RegressionResult {
        passed,
        current_cer: current.micro_cer,
        baseline_cer: baseline.micro_cer,
        delta_cer,
        max_cer_regression,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_case(id: &str, expected: &str, tags: &[&str]) -> BenchCase {
        BenchCase {
            id: id.into(),
            audio_path: None,
            raw_stt: Some(expected.into()),
            segments: Vec::new(),
            app_bundle: None,
            cursor_context: None,
            expected_local: expected.into(),
            expected_final: None,
            tags: tags.iter().map(|s| (*s).into()).collect(),
        }
    }

    #[test]
    fn mixed_tokenization_splits_cjk_chars_and_ascii_words() {
        let opts = EvalNormalizeOptions::default();
        let toks = tokenize_mixed("我們在 OpenWrt 上測試 7個習慣！", &opts);
        assert_eq!(
            toks,
            vec![
                EvalToken::Cjk('我'),
                EvalToken::Cjk('們'),
                EvalToken::Cjk('在'),
                EvalToken::Word("openwrt".into()),
                EvalToken::Cjk('上'),
                EvalToken::Cjk('測'),
                EvalToken::Cjk('試'),
                EvalToken::Word("7".into()),
                EvalToken::Cjk('個'),
                EvalToken::Cjk('習'),
                EvalToken::Cjk('慣'),
            ]
        );
    }

    #[test]
    fn evaluates_cer_wer_confusions_and_hallucination_leak() {
        let opts = EvalNormalizeOptions::default();
        let c1 = sample_case("c1", "強調當責與燈塔學校。", &["homophone"]);
        let e1 = evaluate_sample(&c1, "強調當則與燈塔學校。", SampleTiming::default(), &opts);
        // 1 substitution out of 9 CJK chars
        assert!((e1.cer - 1.0 / 9.0).abs() < 1e-6, "cer={}", e1.cer);
        assert_eq!(e1.confusions, vec![("責".into(), "則".into())]);

        let c2 = sample_case("c2", "使用 OpenWrt 系統", &["code_switch"]);
        let e2 = evaluate_sample(&c2, "使用 OpenWiki 系統", SampleTiming::default(), &opts);
        assert_eq!(e2.en_wer, Some(1.0));
        assert!(!e2.normalized_exact);

        let c3 = sample_case("c3", "", &["hallucination"]);
        let e3 = evaluate_sample(&c3, "", SampleTiming::default(), &opts);
        assert_eq!(e3.cer, 0.0);

        let c4 = sample_case("c4", "", &["hallucination"]);
        let e4 = evaluate_sample(&c4, "謝謝收看", SampleTiming::default(), &opts);
        assert_eq!(e4.cer, 1.0);

        let report = aggregate_report(vec![e1, e2, e3, e4], 5);
        assert_eq!(report.total_cases, 4);
        assert_eq!(report.hallucination_leak_rate, Some(0.5));
        assert!(report.by_tag.contains_key("homophone"));
        assert!(!report.top_confusions.is_empty());
    }

    #[test]
    fn signed_regression_check_supports_tolerance_and_required_improvement() {
        let opts = EvalNormalizeOptions::default();
        let c = sample_case("c", "我們去台南", &["base"]);
        let base_s = evaluate_sample(&c, "我們去台北", SampleTiming::default(), &opts);
        let base = aggregate_report(vec![base_s], 5); // 0.20 CER

        let exact_s = evaluate_sample(&c, "我們去台南", SampleTiming::default(), &opts);
        let better = aggregate_report(vec![exact_s], 5); // 0.00 CER

        // Requiring >= 0.5% improvement (-0.005) passes when CER dropped by 0.20
        assert!(check_regression(&better, &base, -0.005).passed);
        // Same CER fails when improvement is required
        assert!(!check_regression(&base, &base, -0.005).passed);
        // Same CER passes when 0.0 drift is allowed
        assert!(check_regression(&base, &base, 0.0).passed);
    }

    #[test]
    fn parses_jsonl_with_comments_and_json_array() {
        let jsonl = r#"
            # comment line
            {"id":"a","rawStt":"去台南","expectedLocal":"去台南。","tags":["smoke"]}
            {"id":"b","raw_stt":"當則","expected_local":"當責","tags":["homophone"]}
        "#;
        let cases = parse_bench_manifest(jsonl).unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].id, "a");
        assert_eq!(cases[1].raw_stt.as_deref(), Some("當則"));

        let arr = r#"[{"id":"c","rawStt":"你好","expectedLocal":"你好"}]"#;
        let arr_cases = parse_bench_manifest(arr).unwrap();
        assert_eq!(arr_cases.len(), 1);
        assert_eq!(arr_cases[0].id, "c");
    }
}
