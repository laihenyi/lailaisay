use crate::chinese::{is_chinese_character, is_cjk_script};
use regex::{escape, RegexBuilder};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::path::Path;
use uuid::Uuid;

use crate::error::LailaisayError;

/// Conservative Whisper initial-prompt token budget (leaves headroom below 224 cap).
pub const WHISPER_PROMPT_TOKEN_BUDGET: usize = 200;
/// Maximum number of terms selected for Whisper / Qwen STT prompting.
pub const WHISPER_PROMPT_MAX_TERMS: usize = 30;
/// Maximum number of dictionary lines sent to LLM polish vocabulary block.
pub const POLISH_VOCAB_MAX_TERMS: usize = 45;

#[derive(Debug, Clone, Default)]
pub struct VocabSelectionContext<'a> {
    pub app_bundle: Option<&'a str>,
    pub cursor_context: Option<&'a str>,
    pub now_unix: u64,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Conservative Whisper multilingual BPE token estimate:
/// `ceil(1.5 * cjk) + ceil(ascii_alnum / 3) + punct`.
pub fn estimate_whisper_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut cjk = 0usize;
    let mut ascii = 0usize;
    let mut punct = 0usize;
    for c in text.chars() {
        if is_chinese_character(c) {
            cjk += 1;
        } else if c.is_ascii_alphanumeric() {
            ascii += 1;
        } else if !c.is_whitespace() {
            punct += 1;
        }
    }
    ((cjk * 3).div_ceil(2)) + ascii.div_ceil(3) + punct
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum EntrySource {
    #[default]
    Manual,
    Imported,
    NaturalInput,
    Learned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum EntryType {
    Prompt,
    #[default]
    Replacement,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomWordEntry {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub original: String,
    pub replacement: String,
    #[serde(default = "default_true")]
    pub is_enabled: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub match_whole_word: bool,
    #[serde(default)]
    pub source: EntrySource,
    #[serde(default)]
    pub entry_type: EntryType,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_bundles: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub hit_count: u32,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub last_used_unix: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
}

fn default_true() -> bool {
    true
}

impl CustomWordEntry {
    pub fn replacement(original: impl Into<String>, replacement: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            original: original.into(),
            replacement: replacement.into(),
            is_enabled: true,
            case_sensitive: false,
            match_whole_word: false,
            source: EntrySource::Manual,
            entry_type: EntryType::Replacement,
            app_bundles: Vec::new(),
            hit_count: 0,
            last_used_unix: 0,
            pinned: false,
        }
    }

    pub fn prompt(word: impl Into<String>) -> Self {
        let w = word.into();
        Self {
            entry_type: EntryType::Prompt,
            replacement: w.clone(),
            ..Self::replacement(w, String::new())
        }
    }

    pub fn is_prompt_entry(&self) -> bool {
        self.entry_type == EntryType::Prompt
    }

    pub fn is_replacement_entry(&self) -> bool {
        self.entry_type == EntryType::Replacement
    }
}

/// Digits / spaces / list separators such as `123`, `1 2 3`, `1,2,3`, `1-2-3`.
const DIGIT_LIST_SEPARATORS: &[char] = &[' ', '\t', '\n', '\r', ',', '，', '、', '.', '-'];

fn is_list_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

/// `original` is only digits plus spaces / common list separators.
pub fn is_digit_list_original(original: &str) -> bool {
    let mut has_digit = false;
    for c in original.chars() {
        if is_list_digit(c) {
            has_digit = true;
        } else if c.is_whitespace() || DIGIT_LIST_SEPARATORS.contains(&c) {
            continue;
        } else {
            return false;
        }
    }
    has_digit
}

fn is_ascii_digit_original(original: &str) -> bool {
    !original.is_empty() && original.chars().all(|c| c.is_ascii_digit())
}

/// Replacement is empty, whitespace, and/or punctuation (no letters / digits / CJK).
pub fn is_punctuation_or_whitespace_only(replacement: &str) -> bool {
    replacement.chars().all(|c| !c.is_alphanumeric())
}

/// Digit-list → punctuation/whitespace is an STT footgun (`123` → `。` rewrites `B12345`).
pub fn is_unsafe_digit_list_to_punctuation(original: &str, replacement: &str) -> bool {
    is_digit_list_original(original) && is_punctuation_or_whitespace_only(replacement)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomWordDictionary {
    #[serde(default)]
    pub entries: Vec<CustomWordEntry>,
    #[serde(default = "default_true")]
    pub is_enabled: bool,
    /// Accept the persisted timestamp value without changing its representation.
    #[serde(default, deserialize_with = "deserialize_ignored_any")]
    pub last_modified: Option<serde_json::Value>,
}

fn deserialize_ignored_any<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Some(serde_json::Value::deserialize(deserializer)?))
}

impl Default for CustomWordDictionary {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            is_enabled: true,
            last_modified: None,
        }
    }
}

/// Result of [`CustomWordDictionary::merge_by_original`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DictionaryMergeStats {
    pub added: usize,
    pub updated: usize,
}

/// Trace of a replacement rule that actually modified text during a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedReplacement {
    pub entry_id: Uuid,
    pub original: String,
    pub replacement: String,
    pub source: EntrySource,
}

impl CustomWordDictionary {
    pub fn load_path(path: &Path) -> Result<Self, LailaisayError> {
        let data = std::fs::read(path)?;
        Self::from_json_bytes(&data)
    }

    /// Parse dictionary JSON (file contents or the embedded default).
    pub fn from_json_bytes(data: &[u8]) -> Result<Self, LailaisayError> {
        let mut dict: Self = serde_json::from_slice(data)?;
        dict.drop_unsafe_replacements();
        Ok(dict)
    }

    /// Drop replacement entries that would rewrite digit lists as punctuation.
    pub fn drop_unsafe_replacements(&mut self) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| {
            !e.is_replacement_entry()
                || !is_unsafe_digit_list_to_punctuation(&e.original, &e.replacement)
        });
        before - self.entries.len()
    }

    pub fn enabled_entries(&self) -> Vec<&CustomWordEntry> {
        if !self.is_enabled {
            return Vec::new();
        }
        self.entries.iter().filter(|e| e.is_enabled).collect()
    }

    pub fn enabled_prompt_entries(&self) -> Vec<&CustomWordEntry> {
        self.enabled_entries()
            .into_iter()
            .filter(|e| e.is_prompt_entry())
            .collect()
    }

    pub fn enabled_replacement_entries(&self) -> Vec<&CustomWordEntry> {
        self.enabled_entries()
            .into_iter()
            .filter(|e| e.is_replacement_entry())
            .collect()
    }

    /// Whisper / Qwen initial-prompt biasing text (dynamic Top-K within token budget).
    pub fn prompt_text(&self) -> String {
        self.prompt_text_for(
            &VocabSelectionContext::default(),
            WHISPER_PROMPT_TOKEN_BUDGET,
        )
    }

    /// Rank and return top-K canonical vocabulary terms across BOTH `Prompt` entries
    /// and `Replacement` target spellings (skipping single-char CJK like `裏→裡`).
    pub fn top_k_terms(
        &self,
        ctx: &VocabSelectionContext<'_>,
        max_terms: usize,
        max_tokens: Option<usize>,
    ) -> Vec<String> {
        if !self.is_enabled || max_terms == 0 {
            return Vec::new();
        }
        let mut ranked: Vec<(f64, u32, usize, String)> = Vec::new();
        for (idx, e) in self.entries.iter().enumerate() {
            if !e.is_enabled {
                continue;
            }
            let term = match e.entry_type {
                EntryType::Prompt => e.original.trim(),
                EntryType::Replacement => e.replacement.trim(),
            };
            if term.is_empty() || term.chars().all(|c| !c.is_alphanumeric()) {
                continue;
            }
            if e.is_replacement_entry()
                && term.chars().count() < 2
                && term.chars().all(is_chinese_character)
            {
                continue;
            }
            let score = score_entry_for_context(e, term, ctx);
            ranked.push((score, e.hit_count, idx, term.to_string()));
        }
        ranked.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut used_tokens = 0usize;
        for (_, _, _, term) in ranked {
            if !seen.insert(term.clone()) {
                continue;
            }
            if let Some(budget) = max_tokens {
                let cost = estimate_whisper_tokens(&term) + usize::from(!out.is_empty());
                if used_tokens + cost > budget {
                    continue;
                }
                used_tokens += cost;
            }
            out.push(term);
            if out.len() >= max_terms {
                break;
            }
        }
        out
    }

    /// Context-ranked Whisper initial prompt sentence strictly capped by `token_budget`.
    pub fn prompt_text_for(&self, ctx: &VocabSelectionContext<'_>, token_budget: usize) -> String {
        if token_budget < 12 {
            return String::new();
        }
        // Reserve ~14 tokens for the wrapper prefix (`以下內容可能提及：…。`).
        let inner_budget = token_budget.saturating_sub(14);
        let words = self.top_k_terms(ctx, WHISPER_PROMPT_MAX_TERMS, Some(inner_budget));
        if words.is_empty() {
            return String::new();
        }
        let contains_chinese = words
            .iter()
            .any(|w| w.chars().any(is_chinese_character));
        if contains_chinese {
            format!("以下內容可能提及：{}。", words.join("、"))
        } else {
            format!("The following may mention: {}.", words.join(", "))
        }
    }

    /// Lines for the Dictate polish vocabulary block (capped at `POLISH_VOCAB_MAX_TERMS`).
    pub fn polish_vocabulary_block(&self) -> Option<String> {
        self.polish_vocabulary_block_for(&VocabSelectionContext::default(), POLISH_VOCAB_MAX_TERMS)
    }

    /// Context-ranked vocabulary block for LLM polish preserving `"from" → "to"` syntax.
    pub fn polish_vocabulary_block_for(
        &self,
        ctx: &VocabSelectionContext<'_>,
        max_terms: usize,
    ) -> Option<String> {
        if !self.is_enabled || max_terms == 0 {
            return None;
        }
        let mut ranked: Vec<(f64, u32, usize, String)> = Vec::new();
        for (idx, e) in self.entries.iter().enumerate() {
            if !e.is_enabled {
                continue;
            }
            let (term_for_score, line) = match e.entry_type {
                EntryType::Prompt => {
                    let term = e.original.trim();
                    if term.is_empty() {
                        continue;
                    }
                    (term, format!("- \"{term}\""))
                }
                EntryType::Replacement => {
                    let from = e.original.trim();
                    let to = e.replacement.trim();
                    if from.is_empty() || to.is_empty() {
                        continue;
                    }
                    let line = if from == to {
                        format!("- \"{to}\"")
                    } else {
                        format!("- \"{from}\" → \"{to}\"")
                    };
                    (to, line)
                }
            };
            let score = score_entry_for_context(e, term_for_score, ctx);
            ranked.push((score, e.hit_count, idx, line));
        }
        ranked.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let lines: Vec<String> = ranked
            .into_iter()
            .take(max_terms)
            .map(|(_, _, _, l)| l)
            .collect();
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    /// Ergonomic wrapper for selecting top-K polish vocabulary by app bundle & cursor context.
    pub fn select_polish_vocabulary(
        &self,
        app_bundle: Option<&str>,
        cursor_context: Option<&str>,
        max_terms: usize,
    ) -> Option<String> {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let ctx = VocabSelectionContext {
            app_bundle,
            cursor_context,
            now_unix,
        };
        self.polish_vocabulary_block_for(&ctx, max_terms)
    }

    /// Record a successful hit on an entry (updates hit count, recency, and app affinity).
    pub fn record_hit(&mut self, id: Uuid, app_bundle: Option<&str>, now_unix: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.hit_count = entry.hit_count.saturating_add(1);
            if now_unix > 0 {
                entry.last_used_unix = entry.last_used_unix.max(now_unix);
            }
            if let Some(bundle) = app_bundle.map(str::trim).filter(|s| !s.is_empty()) {
                if !entry
                    .app_bundles
                    .iter()
                    .any(|b| b.eq_ignore_ascii_case(bundle))
                {
                    entry.app_bundles.push(bundle.to_string());
                }
            }
        }
    }

    pub fn add_entry(&mut self, entry: CustomWordEntry) {
        if entry.is_replacement_entry()
            && is_unsafe_digit_list_to_punctuation(&entry.original, &entry.replacement)
        {
            return;
        }
        if !self.entries.iter().any(|e| e.original == entry.original) {
            self.entries.push(entry);
        }
    }

    /// Upsert imported entries by trimmed `original`.
    ///
    /// Existing rows keep their `id` and `source`. New originals keep the
    /// imported `id` unless it collides, and Manual source becomes Imported.
    pub fn merge_by_original(&mut self, imported: Self) -> DictionaryMergeStats {
        let mut stats = DictionaryMergeStats::default();
        for mut entry in imported.entries {
            let original = entry.original.trim();
            if original.is_empty() {
                continue;
            }
            if original != entry.original {
                entry.original = original.to_string();
            }
            if entry.is_replacement_entry()
                && is_unsafe_digit_list_to_punctuation(&entry.original, &entry.replacement)
            {
                continue;
            }
            if let Some(existing) = self
                .entries
                .iter_mut()
                .find(|e| e.original == entry.original)
            {
                existing.replacement = entry.replacement;
                existing.is_enabled = entry.is_enabled;
                existing.case_sensitive = entry.case_sensitive;
                existing.match_whole_word = entry.match_whole_word;
                existing.entry_type = entry.entry_type;
                existing.hit_count = existing.hit_count.max(entry.hit_count);
                existing.last_used_unix = existing.last_used_unix.max(entry.last_used_unix);
                existing.pinned |= entry.pinned;
                for b in entry.app_bundles {
                    if !existing
                        .app_bundles
                        .iter()
                        .any(|eb| eb.eq_ignore_ascii_case(&b))
                    {
                        existing.app_bundles.push(b);
                    }
                }
                stats.updated += 1;
            } else {
                if self.entries.iter().any(|e| e.id == entry.id) {
                    entry.id = Uuid::new_v4();
                }
                if entry.source == EntrySource::Manual {
                    entry.source = EntrySource::Imported;
                }
                self.entries.push(entry);
                stats.added += 1;
            }
        }
        stats
    }

    pub fn remove_entry(&mut self, id: Uuid) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.entries.len() != before
    }

    pub fn disable_entry(&mut self, id: Uuid) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            if entry.is_enabled {
                entry.is_enabled = false;
                return true;
            }
        }
        false
    }

    /// Disable any `EntrySource::Learned` entries matching `(original -> replacement)`
    /// or a learned `Prompt` for `replacement`.
    pub fn disable_learned_pair(&mut self, original: &str, replacement: &str) -> usize {
        let mut disabled = 0usize;
        for entry in &mut self.entries {
            if entry.source != EntrySource::Learned || !entry.is_enabled {
                continue;
            }
            let matches_repl = entry.is_replacement_entry()
                && entry.original == original
                && entry.replacement == replacement;
            let matches_prompt = entry.is_prompt_entry() && entry.original == replacement;
            if matches_repl || matches_prompt {
                entry.is_enabled = false;
                disabled += 1;
            }
        }
        disabled
    }

    pub fn save_path(&self, path: &Path) -> Result<(), LailaisayError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut sanitized = self.clone();
        sanitized.drop_unsafe_replacements();
        let json = serde_json::to_string_pretty(&sanitized)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    /// Apply replacement-type entries. Longer `original` wins first.
    ///
    /// Digit-list → punctuation entries are never applied. ASCII digit
    /// originals also refuse to match inside a longer alphanumeric token
    /// (`123` must not rewrite `B12345`). CJK originals keep substring match.
    pub fn apply_replacements(&self, text: &str) -> String {
        self.apply_replacements_traced(text).0
    }

    /// Same as [`Self::apply_replacements`], also returning each rule that fired.
    pub fn apply_replacements_traced(&self, text: &str) -> (String, Vec<AppliedReplacement>) {
        if !self.is_enabled || self.entries.is_empty() || text.is_empty() {
            return (text.to_string(), Vec::new());
        }
        let mut entries = self.enabled_replacement_entries();
        entries.retain(|e| !is_unsafe_digit_list_to_punctuation(&e.original, &e.replacement));
        entries.sort_by(|a, b| b.original.chars().count().cmp(&a.original.chars().count()));

        let mut result = text.to_string();
        let mut applied = Vec::new();
        for entry in entries {
            let next = if is_ascii_digit_original(&entry.original) {
                replace_ascii_digit_original(&result, &entry.original, &entry.replacement)
            } else if entry.match_whole_word {
                apply_whole_word(
                    &result,
                    &entry.original,
                    &entry.replacement,
                    entry.case_sensitive,
                )
            } else if entry.case_sensitive {
                result.replace(&entry.original, &entry.replacement)
            } else {
                replace_ignore_ascii_case(&result, &entry.original, &entry.replacement)
            };
            if next != result {
                applied.push(AppliedReplacement {
                    entry_id: entry.id,
                    original: entry.original.clone(),
                    replacement: entry.replacement.clone(),
                    source: entry.source,
                });
                result = next;
            }
        }
        (result, applied)
    }

    pub fn import_csv(csv: &str) -> Vec<CustomWordEntry> {
        let mut entries = Vec::new();
        for line in csv.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut parts = trimmed.splitn(2, ',');
            let Some(original) = parts.next().map(str::trim) else {
                continue;
            };
            let Some(replacement) = parts.next().map(str::trim) else {
                continue;
            };
            if original.is_empty() || replacement.is_empty() {
                continue;
            }
            if is_unsafe_digit_list_to_punctuation(original, replacement) {
                continue;
            }
            let mut entry = CustomWordEntry::replacement(original, replacement);
            entry.source = EntrySource::Imported;
            entries.push(entry);
        }
        entries
    }

    pub fn export_csv(&self) -> String {
        let mut lines = vec![
            "# Custom Word Dictionary".into(),
            "# Format: original,replacement".into(),
        ];
        for entry in &self.entries {
            lines.push(format!("{},{}", entry.original, entry.replacement));
        }
        lines.join("\n")
    }
}

fn score_entry_for_context(
    entry: &CustomWordEntry,
    term: &str,
    ctx: &VocabSelectionContext<'_>,
) -> f64 {
    let mut score = 0.0f64;
    if entry.pinned {
        score += 100.0;
    }
    if let Some(bundle) = ctx.app_bundle.map(str::trim).filter(|s| !s.is_empty()) {
        if entry
            .app_bundles
            .iter()
            .any(|b| b.eq_ignore_ascii_case(bundle))
        {
            score += 4.0;
        } else {
            let prefix = bundle.split('.').take(2).collect::<Vec<_>>().join(".");
            if !prefix.is_empty()
                && entry
                    .app_bundles
                    .iter()
                    .any(|b| b.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()))
            {
                score += 1.5;
            }
        }
    }
    if let Some(cursor) = ctx.cursor_context.map(str::trim).filter(|s| !s.is_empty()) {
        if cursor.contains(term) {
            score += 5.0;
        } else {
            let term_chars: Vec<char> = term.chars().collect();
            let mut bigram_hit = false;
            if term_chars.len() >= 2 {
                for w in term_chars.windows(2) {
                    if w.iter().copied().all(is_chinese_character) {
                        let bg: String = w.iter().collect();
                        if cursor.contains(&bg) {
                            bigram_hit = true;
                            break;
                        }
                    }
                }
            }
            if bigram_hit {
                score += 3.0;
            } else {
                let cursor_lower = cursor.to_ascii_lowercase();
                let ascii_hit = term
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|tok| tok.len() >= 3 && cursor_lower.contains(&tok.to_ascii_lowercase()));
                if ascii_hit {
                    score += 3.0;
                }
            }
        }
    }
    if ctx.now_unix > 0 && entry.last_used_unix > 0 && ctx.now_unix >= entry.last_used_unix {
        let age_days = (ctx.now_unix - entry.last_used_unix) as f64 / 86_400.0;
        score += 3.0 * 0.5_f64.powf(age_days / 14.0);
    }
    if entry.hit_count > 0 {
        score += 1.5 * ((entry.hit_count as f64) + 1.0).ln();
    }
    match entry.source {
        EntrySource::Manual | EntrySource::Learned => score += 0.5,
        EntrySource::Imported | EntrySource::NaturalInput => {}
    }
    score
}

/// Replace an ASCII digit run only when it is not inside a longer alnum token.
fn replace_ascii_digit_original(text: &str, original: &str, replacement: &str) -> String {
    if original.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    let mut hay = text;
    while let Some(idx) = hay.find(original) {
        let before = hay[..idx].chars().next_back();
        let after_idx = idx + original.len();
        let after = hay.get(after_idx..).and_then(|s| s.chars().next());
        let inside_alnum = before.is_some_and(|c| c.is_ascii_alphanumeric())
            || after.is_some_and(|c| c.is_ascii_alphanumeric());
        out.push_str(&hay[..idx]);
        if inside_alnum {
            out.push_str(original);
        } else {
            out.push_str(replacement);
        }
        hay = &hay[after_idx..];
    }
    out.push_str(hay);
    out
}

fn apply_whole_word(text: &str, original: &str, replacement: &str, case_sensitive: bool) -> String {
    let is_cjk = original.chars().any(is_cjk_script);
    if is_cjk {
        if case_sensitive {
            text.replace(original, replacement)
        } else {
            replace_ignore_ascii_case(text, original, replacement)
        }
    } else {
        let pattern = format!(r"\b{}\b", escape(original));
        match RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .build()
        {
            Ok(re) => re.replace_all(text, replacement).into_owned(),
            Err(_) => text.replace(original, replacement),
        }
    }
}

fn replace_ignore_ascii_case(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    // For CJK, case folding is a no-op; this still handles mixed ASCII.
    let re = match RegexBuilder::new(&escape(needle))
        .case_insensitive(true)
        .build()
    {
        Ok(re) => re,
        Err(_) => return haystack.replace(needle, replacement),
    };
    re.replace_all(haystack, replacement).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacements_longest_first() {
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::replacement("台灣", "臺灣"));
        dict.add_entry(CustomWordEntry::replacement("台灣大學", "臺灣大學"));
        assert_eq!(dict.apply_replacements("台灣大學在台灣"), "臺灣大學在臺灣");
    }

    #[test]
    fn whole_word_ascii() {
        let mut dict = CustomWordDictionary::default();
        let mut e = CustomWordEntry::replacement("cat", "dog");
        e.match_whole_word = true;
        dict.add_entry(e);
        assert_eq!(dict.apply_replacements("cat catalog"), "dog catalog");
    }

    #[test]
    fn prompt_text_zh() {
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::prompt("當責"));
        dict.add_entry(CustomWordEntry::prompt("燈塔學校"));
        assert_eq!(dict.prompt_text(), "以下內容可能提及：當責、燈塔學校。");
    }

    #[test]
    fn prompt_includes_replacement_targets_and_enforces_token_budget() {
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::replacement("裏", "裡")); // 1-char CJK skipped
        dict.add_entry(CustomWordEntry::replacement("登塔學校", "燈塔學校"));
        let p = dict.prompt_text();
        assert!(p.contains("燈塔學校"), "{p}");
        assert!(!p.contains('裡'), "{p}");

        // 200 entries must stay strictly within WHISPER_PROMPT_TOKEN_BUDGET.
        let mut big = CustomWordDictionary::default();
        for i in 0..200 {
            big.add_entry(CustomWordEntry::prompt(format!("專有名詞條目{i}")));
        }
        let budgeted = big.prompt_text();
        assert!(
            estimate_whisper_tokens(&budgeted) <= WHISPER_PROMPT_TOKEN_BUDGET,
            "tokens={}",
            estimate_whisper_tokens(&budgeted)
        );
    }

    #[test]
    fn dynamic_top_k_ranks_by_app_bundle_cursor_and_pinned() {
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::prompt("一般詞彙"));
        let mut cursor_entry = CustomWordEntry::prompt("OpenWrt");
        cursor_entry.app_bundles.push("com.todesktop.cursor".into());
        dict.add_entry(cursor_entry);
        let mut pinned_entry = CustomWordEntry::prompt("核心術語");
        pinned_entry.pinned = true;
        dict.add_entry(pinned_entry);

        let ctx = VocabSelectionContext {
            app_bundle: Some("com.todesktop.cursor"),
            cursor_context: Some("正在設定 OpenWrt 路由器"),
            now_unix: 1_700_000_000,
        };
        let top = dict.top_k_terms(&ctx, 2, None);
        assert_eq!(top, vec!["核心術語".to_string(), "OpenWrt".to_string()]);
    }

    #[test]
    fn polish_vocabulary_block_lists_prompt_and_replacement() {
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::prompt("當責"));
        dict.add_entry(CustomWordEntry::replacement("台南", "臺南"));
        let block = dict.polish_vocabulary_block().expect("vocab");
        assert!(block.contains("\"當責\""), "{block}");
        assert!(block.contains("\"台南\" → \"臺南\""), "{block}");
        dict.is_enabled = false;
        assert!(dict.polish_vocabulary_block().is_none());
    }

    #[test]
    fn serde_roundtrip_and_legacy_defaults() {
        let json = r#"{"entries":[{"original":"裏","replacement":"裡"}],"isEnabled":true}"#;
        let dict: CustomWordDictionary = serde_json::from_str(json).unwrap();
        assert_eq!(dict.entries[0].replacement, "裡");
        assert!(dict.entries[0].is_enabled);
        assert_eq!(dict.entries[0].entry_type, EntryType::Replacement);
    }

    #[test]
    fn csv_import() {
        let entries = CustomWordDictionary::import_csv("# comment\n台灣,臺灣\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].original, "台灣");
    }

    #[test]
    fn merge_by_original_upserts_and_keeps_ids() {
        let mut dest = CustomWordDictionary::default();
        let kept = CustomWordEntry::replacement("台灣", "台湾");
        let kept_id = kept.id;
        dest.add_entry(kept);
        dest.add_entry(CustomWordEntry::replacement("碰撞", "id-holder"));

        let mut imported = CustomWordDictionary::default();
        let mut updated = CustomWordEntry::replacement("台灣", "臺灣");
        updated.id = Uuid::new_v4();
        updated.case_sensitive = true;
        imported.add_entry(updated);
        imported.add_entry(CustomWordEntry::replacement("台南", "臺南"));
        let mut colliding = CustomWordEntry::replacement("新詞", "新字");
        colliding.id = dest.entries[1].id;
        imported.add_entry(colliding);
        imported.add_entry(CustomWordEntry::replacement("   ", "skip"));

        let stats = dest.merge_by_original(imported);
        assert_eq!(stats.updated, 1);
        assert_eq!(stats.added, 2);
        assert_eq!(dest.entries.len(), 4);

        let tw = dest.entries.iter().find(|e| e.original == "台灣").unwrap();
        assert_eq!(tw.id, kept_id);
        assert_eq!(tw.replacement, "臺灣");
        assert!(tw.case_sensitive);
        assert_eq!(tw.source, EntrySource::Manual);

        let tn = dest.entries.iter().find(|e| e.original == "台南").unwrap();
        assert_eq!(tn.replacement, "臺南");
        assert_eq!(tn.source, EntrySource::Imported);

        let fresh = dest.entries.iter().find(|e| e.original == "新詞").unwrap();
        assert_ne!(fresh.id, dest.entries[1].id);
        assert_eq!(fresh.source, EntrySource::Imported);
    }

    #[test]
    fn remove_and_save_roundtrip() {
        let mut dict = CustomWordDictionary::default();
        let e = CustomWordEntry::replacement("foo", "bar");
        let id = e.id;
        dict.add_entry(e);
        assert!(dict.remove_entry(id));
        assert!(!dict.remove_entry(id));
        let path = std::env::temp_dir().join(format!("lailaisay-dict-{}.json", std::process::id()));
        dict.add_entry(CustomWordEntry::replacement("甲", "乙"));
        dict.save_path(&path).unwrap();
        let loaded = CustomWordDictionary::load_path(&path).unwrap();
        assert_eq!(loaded.entries[0].replacement, "乙");
        let _ = std::fs::remove_file(&path);
    }

    fn dict_with_forced_entries(pairs: &[(&str, &str)]) -> CustomWordDictionary {
        let mut dict = CustomWordDictionary::default();
        for (original, replacement) in pairs {
            dict.entries
                .push(CustomWordEntry::replacement(*original, *replacement));
        }
        dict
    }

    #[test]
    fn hostile_digit_to_punct_does_not_rewrite_alnum_token() {
        let dict =
            dict_with_forced_entries(&[("123", "。"), ("1234567", "。"), ("1 2 3 4 5 6 7", "。")]);
        assert_eq!(
            dict.apply_replacements("數字測試 B12345。"),
            "數字測試 B12345。"
        );
        assert_eq!(dict.apply_replacements("B12345"), "B12345");
        assert_eq!(dict.apply_replacements("A12B"), "A12B");
    }

    #[test]
    fn digit_list_to_punctuation_is_refused_including_bare_digits() {
        let dict = dict_with_forced_entries(&[("123", "。"), ("1,2,3", "."), ("1-2", "，")]);
        assert_eq!(dict.apply_replacements("123"), "123");
        assert_eq!(dict.apply_replacements("1,2,3"), "1,2,3");
        assert_eq!(dict.apply_replacements("1-2"), "1-2");
        assert!(is_unsafe_digit_list_to_punctuation("123", "。"));
        assert!(is_unsafe_digit_list_to_punctuation("1234567", "。"));
        assert!(is_unsafe_digit_list_to_punctuation("1 2 3 4 5 6 7", "。"));
        assert!(!is_unsafe_digit_list_to_punctuation("七個習慣", "7個習慣"));
        assert!(!is_unsafe_digit_list_to_punctuation("當責", "當責"));
    }

    #[test]
    fn legitimate_cjk_replacements_still_apply() {
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::replacement("七個習慣", "7個習慣"));
        dict.add_entry(CustomWordEntry::replacement("當責", "當責"));
        assert_eq!(dict.apply_replacements("讀七個習慣"), "讀7個習慣");
        assert_eq!(dict.apply_replacements("當責"), "當責");
    }

    #[test]
    fn ascii_digit_original_does_not_match_inside_alnum_token() {
        let dict = dict_with_forced_entries(&[("123", "一二三")]);
        assert_eq!(dict.apply_replacements("B12345"), "B12345");
        assert_eq!(dict.apply_replacements("A12B"), "A12B");
        assert_eq!(dict.apply_replacements("123"), "一二三");
        assert_eq!(dict.apply_replacements("編號 123。"), "編號 一二三。");
    }

    #[test]
    fn add_merge_import_and_persist_refuse_digit_to_punct() {
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::replacement("123", "。"));
        dict.add_entry(CustomWordEntry::replacement("七個習慣", "7個習慣"));
        assert_eq!(dict.entries.len(), 1);
        assert_eq!(dict.entries[0].original, "七個習慣");

        let mut imported = CustomWordDictionary::default();
        imported
            .entries
            .push(CustomWordEntry::replacement("1234567", "。"));
        imported
            .entries
            .push(CustomWordEntry::replacement("台南", "臺南"));
        let stats = dict.merge_by_original(imported);
        assert_eq!(stats.added, 1);
        assert!(dict.entries.iter().all(|e| e.original != "1234567"));

        let csv = CustomWordDictionary::import_csv("123,。\n當責,當責\n");
        assert_eq!(csv.len(), 1);
        assert_eq!(csv[0].original, "當責");

        let path =
            std::env::temp_dir().join(format!("lailaisay-dict-unsafe-{}.json", std::process::id()));
        let dirty = dict_with_forced_entries(&[("123", "。"), ("當責", "當責")]);
        dirty.save_path(&path).unwrap();
        let loaded = CustomWordDictionary::load_path(&path).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].original, "當責");
        let persisted = std::fs::read_to_string(&path).unwrap();
        assert!(!persisted.contains("\"123\""), "{persisted}");
        let _ = std::fs::remove_file(&path);
    }
}
