//! Multi-signal correction evidence store and two-tier dictionary promotion.
//!
//! Fuses four weighted evidence signals:
//! - `UserExplicit` (`+1.00`): user confirmed edit in Quick-Fix UI
//! - `UserPostPaste` (`+0.80`): non-sandbox post-paste AX edit detected
//! - `AiPolishReference` (`+0.45` when STT `min_prob < 0.65`, else `+0.20`):
//!   gated AI-polish diff that was NOT reverted by the user
//! - `UserReverted` (`-1.50` + permanent suppression): user undid a learned rule
//!
//! Promotion is two-tier:
//! - `evidence_score >= 0.50` → `EntryType::Prompt` (feeds STT biasing + RAG)
//! - `evidence_score >= 1.00` → `EntryType::Replacement` (deterministic fix)

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::chinese::is_chinese_character;
use crate::custom_words::{CustomWordDictionary, CustomWordEntry, EntrySource, EntryType};
use crate::diff_align::{extract_aligned_hunks, AlignedHunk};
use crate::error::LailaisayError;
use crate::mishearing::is_likely_mishearing;
use crate::paths::correction_history_path;

/// Number of identical corrections required by the legacy `record_pair` helper.
pub const LEARNING_THRESHOLD: u32 = 2;

/// Minimum fused evidence score to promote a term into `EntryType::Prompt`.
pub const PROMPT_PROMOTION_THRESHOLD: f32 = 0.50;

/// Minimum fused evidence score to promote a pair into `EntryType::Replacement`.
pub const REPLACEMENT_PROMOTION_THRESHOLD: f32 = 1.00;

/// Acoustic probability threshold below which AI polish receives the higher weight (`+0.45`).
pub const AI_POLISH_LOW_CONF_THRESHOLD: f32 = 0.65;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CorrectionSignalSource {
    UserExplicit,
    UserPostPaste,
    AiPolishReference,
    UserReverted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PromotionTier {
    #[default]
    None,
    Prompt,
    Replacement,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuppressedPair {
    pub original: String,
    pub corrected: String,
    #[serde(default)]
    pub suppressed_unix: u64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct EvidenceEvent<'a> {
    pub original: &'a str,
    pub corrected: &'a str,
    pub source: CorrectionSignalSource,
    pub stt_min_prob: Option<f32>,
    pub app_bundle: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PromotionStats {
    pub promoted_prompt: usize,
    pub promoted_replacement: usize,
}

impl PromotionStats {
    pub fn total(self) -> usize {
        self.promoted_prompt + self.promoted_replacement
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionRecord {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub original: String,
    pub corrected: String,
    #[serde(default = "one")]
    pub occurrence_count: u32,
    #[serde(default)]
    pub added_to_dictionary: bool,
    #[serde(default)]
    pub last_unix: u64,
    #[serde(default)]
    pub evidence_score: f32,
    #[serde(default)]
    pub promotion_tier: PromotionTier,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_bundles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_source: Option<CorrectionSignalSource>,
    #[serde(default)]
    pub suppressed: bool,
}

fn one() -> u32 {
    1
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl CorrectionRecord {
    pub fn ready_for_learning(&self) -> bool {
        !self.suppressed
            && !self.added_to_dictionary
            && (self.occurrence_count >= LEARNING_THRESHOLD
                || self.evidence_score >= REPLACEMENT_PROMOTION_THRESHOLD)
    }

    pub fn desired_tier(&self) -> PromotionTier {
        if self.suppressed {
            return PromotionTier::None;
        }
        if self.evidence_score >= REPLACEMENT_PROMOTION_THRESHOLD {
            PromotionTier::Replacement
        } else if self.evidence_score >= PROMPT_PROMOTION_THRESHOLD {
            PromotionTier::Prompt
        } else {
            PromotionTier::None
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionStore {
    #[serde(default)]
    pub records: Vec<CorrectionRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppressed_pairs: Vec<SuppressedPair>,
}

impl CorrectionStore {
    pub fn load_default() -> Self {
        Self::load_path(&correction_history_path()).unwrap_or_default()
    }

    pub fn from_json_bytes(data: &[u8]) -> Result<Self, LailaisayError> {
        let mut store: Self = serde_json::from_slice(data)?;
        store.migrate_legacy();
        Ok(store)
    }

    pub fn load_path(path: &Path) -> Result<Self, LailaisayError> {
        let data = std::fs::read(path)?;
        Self::from_json_bytes(&data)
    }

    /// Upgrade pre-Phase-5 `correction_history.json` records that lack `evidence_score`.
    pub fn migrate_legacy(&mut self) {
        for rec in &mut self.records {
            if rec.evidence_score == 0.0
                && rec.promotion_tier == PromotionTier::None
                && !rec.suppressed
            {
                if rec.added_to_dictionary {
                    rec.evidence_score = REPLACEMENT_PROMOTION_THRESHOLD;
                    rec.promotion_tier = PromotionTier::Replacement;
                } else if rec.occurrence_count > 0 {
                    // Legacy pending records never met the old two-sighting rule. Keep them
                    // below the Prompt threshold: at `count * 0.50` a single sighting landed
                    // exactly on it and one promotion pass turned every old pair into a
                    // dictionary entry.
                    rec.evidence_score = ((rec.occurrence_count as f32) * 0.25)
                        .min(PROMPT_PROMOTION_THRESHOLD - 0.01);
                }
            }
        }
    }

    pub fn save_path(&self, path: &Path) -> Result<(), LailaisayError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn save_default(&self) -> Result<(), LailaisayError> {
        self.save_path(&correction_history_path())
    }

    pub fn is_suppressed(&self, original: &str, corrected: &str) -> bool {
        self.suppressed_pairs
            .iter()
            .any(|p| p.original == original && p.corrected == corrected)
    }

    /// Weight contributed by each signal source.
    pub fn signal_weight(source: CorrectionSignalSource, stt_min_prob: Option<f32>) -> f32 {
        match source {
            CorrectionSignalSource::UserExplicit => 1.00,
            CorrectionSignalSource::UserPostPaste => 0.80,
            CorrectionSignalSource::AiPolishReference => {
                if stt_min_prob.is_some_and(|p| p < AI_POLISH_LOW_CONF_THRESHOLD) {
                    0.45
                } else {
                    0.20
                }
            }
            CorrectionSignalSource::UserReverted => -1.50,
        }
    }

    /// Record a weighted evidence event for a single `(original, corrected)` pair.
    ///
    /// Returns the updated record if it passed the phonetic mishearing and
    /// suppression gates.
    pub fn record_evidence(&mut self, ev: EvidenceEvent<'_>) -> Option<&CorrectionRecord> {
        let orig = ev.original.trim();
        let corr = ev.corrected.trim();
        if orig.is_empty() || corr.is_empty() || orig == corr {
            return None;
        }
        if ev.source == CorrectionSignalSource::UserReverted {
            let mut dummy = CustomWordDictionary::default();
            self.revert_and_suppress(orig, corr, "reverted", &mut dummy);
            return self
                .records
                .iter()
                .find(|r| r.original == orig && r.corrected == corr);
        }
        if self.is_suppressed(orig, corr) {
            return None;
        }
        if !is_likely_mishearing(orig, corr) {
            return None;
        }

        let weight = Self::signal_weight(ev.source, ev.stt_min_prob);
        let now = now_unix_secs();
        let idx = if let Some(pos) = self
            .records
            .iter()
            .position(|r| r.original == orig && r.corrected == corr)
        {
            let rec = &mut self.records[pos];
            rec.occurrence_count = rec.occurrence_count.saturating_add(1);
            rec.evidence_score = (rec.evidence_score + weight).max(0.0);
            rec.last_unix = now;
            rec.last_source = Some(ev.source);
            if let Some(bundle) = ev.app_bundle.map(str::trim).filter(|s| !s.is_empty()) {
                if !rec
                    .app_bundles
                    .iter()
                    .any(|b| b.eq_ignore_ascii_case(bundle))
                {
                    rec.app_bundles.push(bundle.to_string());
                }
            }
            pos
        } else {
            let mut app_bundles = Vec::new();
            if let Some(bundle) = ev.app_bundle.map(str::trim).filter(|s| !s.is_empty()) {
                app_bundles.push(bundle.to_string());
            }
            self.records.push(CorrectionRecord {
                id: Uuid::new_v4(),
                original: orig.to_string(),
                corrected: corr.to_string(),
                occurrence_count: 1,
                added_to_dictionary: false,
                last_unix: now,
                evidence_score: weight.max(0.0),
                promotion_tier: PromotionTier::None,
                app_bundles,
                last_source: Some(ev.source),
                suppressed: false,
            });
            self.records.len() - 1
        };
        Some(&self.records[idx])
    }

    /// Record a user revert: apply `-1.50`, permanently suppress `(original, corrected)`,
    /// and immediately disable matching `EntrySource::Learned` entries in `dict`.
    pub fn revert_and_suppress(
        &mut self,
        original: &str,
        corrected: &str,
        reason: impl Into<String>,
        dict: &mut CustomWordDictionary,
    ) -> bool {
        let orig = original.trim();
        let corr = corrected.trim();
        if orig.is_empty() || corr.is_empty() {
            return false;
        }
        let now = now_unix_secs();
        let reason_str = reason.into();
        if !self.is_suppressed(orig, corr) {
            self.suppressed_pairs.push(SuppressedPair {
                original: orig.to_string(),
                corrected: corr.to_string(),
                suppressed_unix: now,
                reason: reason_str,
            });
        }
        if let Some(rec) = self
            .records
            .iter_mut()
            .find(|r| r.original == orig && r.corrected == corr)
        {
            rec.evidence_score -= 1.50;
            rec.suppressed = true;
            rec.last_unix = now;
            rec.last_source = Some(CorrectionSignalSource::UserReverted);
            rec.promotion_tier = PromotionTier::None;
        }
        dict.disable_learned_pair(orig, corr);
        true
    }

    /// Promote records across two tiers:
    /// - `>= 0.50` → `EntryType::Prompt` (biasing + RAG)
    /// - `>= 1.00` → `EntryType::Replacement` (deterministic replacement)
    pub fn promote_ready_tiered(&mut self, dict: &mut CustomWordDictionary) -> PromotionStats {
        let mut stats = PromotionStats::default();
        for rec in &mut self.records {
            if rec.suppressed {
                continue;
            }
            let desired = rec.desired_tier();
            match desired {
                PromotionTier::Replacement if rec.promotion_tier != PromotionTier::Replacement => {
                    let existing_pos = dict
                        .entries
                        .iter()
                        .position(|e| e.original == rec.original);
                    match existing_pos {
                        Some(pos) => {
                            let existing = &mut dict.entries[pos];
                            if existing.source == EntrySource::Learned {
                                existing.entry_type = EntryType::Replacement;
                                existing.replacement = rec.corrected.clone();
                                existing.is_enabled = true;
                                merge_app_bundles(&mut existing.app_bundles, &rec.app_bundles);
                            }
                        }
                        None => {
                            let mut entry =
                                CustomWordEntry::replacement(&rec.original, &rec.corrected);
                            entry.source = EntrySource::Learned;
                            entry.app_bundles = rec.app_bundles.clone();
                            dict.add_entry(entry);
                        }
                    }
                    rec.promotion_tier = PromotionTier::Replacement;
                    rec.added_to_dictionary = true;
                    stats.promoted_replacement += 1;
                }
                PromotionTier::Prompt if rec.promotion_tier == PromotionTier::None => {
                    if !dict.entries.iter().any(|e| {
                        (e.is_prompt_entry() && e.original == rec.corrected)
                            || (e.is_replacement_entry() && e.replacement == rec.corrected)
                    }) {
                        let mut entry = CustomWordEntry::prompt(&rec.corrected);
                        entry.source = EntrySource::Learned;
                        entry.app_bundles = rec.app_bundles.clone();
                        dict.add_entry(entry);
                    }
                    rec.promotion_tier = PromotionTier::Prompt;
                    stats.promoted_prompt += 1;
                }
                _ => {}
            }
        }
        stats
    }

    /// Legacy helper: record a clear STT→final substitution (threshold 2).
    ///
    /// Only phonetic mishearings are stored (MishearingCheck). Content rewrites
    /// such as 週四→週三 never count toward the threshold.
    pub fn record_pair(&mut self, original: &str, corrected: &str) -> Option<&CorrectionRecord> {
        let Some((orig, corr)) = learnable_substitution(original, corrected) else {
            return None;
        };
        if self.is_suppressed(&orig, &corr) {
            return None;
        }
        let now = now_unix_secs();
        if let Some(existing) = self
            .records
            .iter_mut()
            .find(|r| r.original == orig && r.corrected == corr)
        {
            existing.occurrence_count = existing.occurrence_count.saturating_add(1);
            existing.evidence_score += 0.50;
            existing.last_unix = now;
        } else {
            self.records.push(CorrectionRecord {
                id: Uuid::new_v4(),
                original: orig,
                corrected: corr,
                occurrence_count: 1,
                added_to_dictionary: false,
                last_unix: now,
                evidence_score: 0.50,
                promotion_tier: PromotionTier::None,
                app_bundles: Vec::new(),
                last_source: None,
                suppressed: false,
            });
        }
        self.records.iter().find(|r| r.ready_for_learning())
    }

    /// Legacy helper: promote records that reached `Replacement` threshold into `dict`.
    pub fn promote_ready(&mut self, dict: &mut CustomWordDictionary) -> usize {
        let mut n = 0;
        for rec in &mut self.records {
            if rec.ready_for_learning() {
                let mut entry = CustomWordEntry::replacement(&rec.original, &rec.corrected);
                entry.source = EntrySource::Learned;
                entry.app_bundles = rec.app_bundles.clone();
                dict.add_entry(entry);
                rec.added_to_dictionary = true;
                rec.promotion_tier = PromotionTier::Replacement;
                n += 1;
            }
        }
        n
    }
}

fn merge_app_bundles(dst: &mut Vec<String>, src: &[String]) {
    for b in src {
        if !dst.iter().any(|eb| eb.eq_ignore_ascii_case(b)) {
            dst.push(b.clone());
        }
    }
}

/// Extract all phonetic mishearing hunks between two texts using multi-hunk LCS alignment.
pub fn learnable_substitutions(original: &str, edited: &str) -> Vec<AlignedHunk> {
    extract_aligned_hunks(original, edited)
        .into_iter()
        .filter(|h| is_likely_mishearing(&h.original, &h.corrected))
        .collect()
}

/// Infer a single substitution and keep it only when it looks like a mishearing.
pub fn learnable_substitution(original: &str, edited: &str) -> Option<(String, String)> {
    let (orig, corr) = infer_substitution(original, edited)?;
    if is_likely_mishearing(&orig, &corr) {
        return Some((orig, corr));
    }
    if let Some((wide_o, wide_c)) = widen_cjk_substitution(original, edited, &orig, &corr) {
        if is_likely_mishearing(&wide_o, &wide_c) {
            return Some((wide_o, wide_c));
        }
    }
    None
}

/// Single-character CJK diffs (`則`/`責`) expand to the preceding CJK syllable
/// (`當則`/`當責`) so a 2-char term can pass MishearingCheck without learning
/// a one-glyph global replace.
fn widen_cjk_substitution(
    original: &str,
    edited: &str,
    orig: &str,
    corr: &str,
) -> Option<(String, String)> {
    if orig.chars().count() > 1 && corr.chars().count() > 1 {
        return None;
    }
    let a: Vec<char> = original.chars().collect();
    let b: Vec<char> = edited.chars().collect();
    let mut i = 0usize;
    while i < a.len() && i < b.len() && a[i] == b[i] {
        i += 1;
    }
    if i == 0 || !is_chinese_character(a[i - 1]) {
        return None;
    }
    let orig_len = orig.chars().count();
    let corr_len = corr.chars().count();
    if i - 1 + orig_len > a.len() || i - 1 + corr_len > b.len() {
        return None;
    }
    let wide_o: String = a[i - 1..i - 1 + orig_len + 1].iter().collect();
    let wide_c: String = b[i - 1..i - 1 + corr_len + 1].iter().collect();
    if wide_o.chars().count() < 2 || wide_c.chars().count() < 2 {
        return None;
    }
    Some((wide_o, wide_c))
}

/// Longest shared prefix/suffix → a single substitution span.
pub fn infer_substitution(original: &str, edited: &str) -> Option<(String, String)> {
    if original == edited || original.is_empty() || edited.is_empty() {
        return None;
    }
    let a: Vec<char> = original.chars().collect();
    let b: Vec<char> = edited.chars().collect();
    let mut i = 0usize;
    while i < a.len() && i < b.len() && a[i] == b[i] {
        i += 1;
    }
    let mut ja = a.len();
    let mut jb = b.len();
    while ja > i && jb > i && a[ja - 1] == b[jb - 1] {
        ja -= 1;
        jb -= 1;
    }
    let orig: String = a[i..ja].iter().collect();
    let corr: String = b[i..jb].iter().collect();
    let orig = orig.trim();
    let corr = corr.trim();
    if orig.is_empty() || corr.is_empty() {
        return None;
    }
    if orig.chars().count() > 40 || corr.chars().count() > 40 {
        return None;
    }
    Some((orig.to_string(), corr.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_middle_substitution() {
        assert_eq!(
            infer_substitution("我們去台北開會", "我們去台南開會"),
            Some(("北".into(), "南".into()))
        );
        assert_eq!(infer_substitution("same", "same"), None);
    }

    #[test]
    fn threshold_two_promotes_mishearing_only() {
        let mut store = CorrectionStore::default();
        let mut dict = CustomWordDictionary::default();
        // 當則→當責 is a phonetic near-miss (widened from 則/責).
        assert!(store.record_pair("強調當則", "強調當責").is_none());
        assert!(store.record_pair("強調當則", "強調當責").is_some());
        assert_eq!(store.promote_ready(&mut dict), 1);
        assert_eq!(dict.apply_replacements("強調當則"), "強調當責");
        assert_eq!(store.promote_ready(&mut dict), 0);
    }

    #[test]
    fn content_rewrites_are_not_learned() {
        let mut store = CorrectionStore::default();
        assert!(store.record_pair("週四開會", "週三開會").is_none());
        assert!(store.record_pair("週四開會", "週三開會").is_none());
        assert!(store.record_pair("去台北", "去台南").is_none());
        assert!(store.record_pair("共5人", "共4人").is_none());
        assert!(store.record_pair("是不是會分段", "是否會分段").is_none());
        assert!(store.records.is_empty());
    }

    #[test]
    fn learnable_substitution_widens_single_cjk_glyph() {
        assert_eq!(
            learnable_substitution("強調當則", "強調當責"),
            Some(("當則".into(), "當責".into()))
        );
        assert_eq!(learnable_substitution("週四", "週三"), None);
    }

    #[test]
    fn ai_polish_low_and_high_confidence_tiered_promotion() {
        let mut store = CorrectionStore::default();
        let mut dict = CustomWordDictionary::default();

        // Style/content rewrites rejected even as AI polish references.
        assert!(store
            .record_evidence(EvidenceEvent {
                original: "是不是",
                corrected: "是否",
                source: CorrectionSignalSource::AiPolishReference,
                stt_min_prob: Some(0.40),
                app_bundle: None,
            })
            .is_none());
        assert!(store
            .record_evidence(EvidenceEvent {
                original: "週四",
                corrected: "週三",
                source: CorrectionSignalSource::AiPolishReference,
                stt_min_prob: Some(0.40),
                app_bundle: None,
            })
            .is_none());

        // Low-confidence AI polish (+0.45): 1st -> None, 2nd (0.90) -> Prompt, 3rd (1.35) -> Replacement.
        let ev_low = EvidenceEvent {
            original: "當則",
            corrected: "當責",
            source: CorrectionSignalSource::AiPolishReference,
            stt_min_prob: Some(0.42),
            app_bundle: Some("com.apple.Notes"),
        };
        store.record_evidence(ev_low.clone());
        assert_eq!(store.promote_ready_tiered(&mut dict).total(), 0);

        store.record_evidence(ev_low.clone());
        let s2 = store.promote_ready_tiered(&mut dict);
        assert_eq!(s2.promoted_prompt, 1);
        assert_eq!(s2.promoted_replacement, 0);
        assert!(dict
            .entries
            .iter()
            .any(|e| e.is_prompt_entry() && e.original == "當責" && e.source == EntrySource::Learned));

        store.record_evidence(ev_low);
        let s3 = store.promote_ready_tiered(&mut dict);
        assert_eq!(s3.promoted_replacement, 1);
        assert_eq!(dict.apply_replacements("推動當則文化"), "推動當責文化");

        // High-confidence AI polish (+0.20): 2 times = 0.40 -> NOT promoted to Prompt or Replacement.
        let ev_high = EvidenceEvent {
            original: "登塔",
            corrected: "燈塔",
            source: CorrectionSignalSource::AiPolishReference,
            stt_min_prob: Some(0.92),
            app_bundle: None,
        };
        store.record_evidence(ev_high.clone());
        store.record_evidence(ev_high);
        assert_eq!(store.promote_ready_tiered(&mut dict).total(), 0);
    }

    #[test]
    fn user_revert_disables_learned_entry_and_blocks_relearning() {
        let mut store = CorrectionStore::default();
        let mut dict = CustomWordDictionary::default();

        store.record_evidence(EvidenceEvent {
            original: "當則",
            corrected: "當責",
            source: CorrectionSignalSource::UserExplicit,
            stt_min_prob: None,
            app_bundle: None,
        });
        assert_eq!(store.promote_ready_tiered(&mut dict).promoted_replacement, 1);
        assert_eq!(dict.apply_replacements("當則"), "當責");

        // User reverts it: disabled in dictionary and suppressed permanently.
        assert!(store.revert_and_suppress("當則", "當責", "user reverted", &mut dict));
        assert_eq!(dict.apply_replacements("當則"), "當則");
        assert!(store.is_suppressed("當則", "當責"));

        // Further evidence for the suppressed pair is ignored.
        assert!(store
            .record_evidence(EvidenceEvent {
                original: "當則",
                corrected: "當責",
                source: CorrectionSignalSource::UserExplicit,
                stt_min_prob: None,
                app_bundle: None,
            })
            .is_none());
    }

    #[test]
    fn legacy_correction_history_json_migrates_cleanly() {
        let legacy = r#"{
            "records": [
                {
                    "id": "11111111-1111-1111-1111-111111111111",
                    "original": "當則",
                    "corrected": "當責",
                    "occurrenceCount": 2,
                    "addedToDictionary": true,
                    "lastUnix": 1700000000
                },
                {
                    "id": "22222222-2222-2222-2222-222222222222",
                    "original": "登塔",
                    "corrected": "燈塔",
                    "occurrenceCount": 1,
                    "addedToDictionary": false,
                    "lastUnix": 1700000001
                }
            ]
        }"#
        .as_bytes();
        let store = CorrectionStore::from_json_bytes(legacy).unwrap();
        assert_eq!(store.records[0].evidence_score, 1.0);
        assert_eq!(store.records[0].promotion_tier, PromotionTier::Replacement);
        assert_eq!(store.records[1].evidence_score, 0.25);
        assert_eq!(store.records[1].promotion_tier, PromotionTier::None);
    }

    #[test]
    fn migrating_legacy_single_occurrence_records_never_fills_the_dictionary() {
        // Pre-weighted-learning history: one sighting each, never promoted (the old rule
        // needed two). Loading it must not make every pair a Prompt dictionary entry.
        let legacy = r#"{
            "records": [
                {"original": "登塔", "corrected": "燈塔", "occurrenceCount": 1, "addedToDictionary": false, "lastUnix": 1700000001},
                {"original": "強調當則", "corrected": "強調當責", "occurrenceCount": 1, "addedToDictionary": false, "lastUnix": 1700000002}
            ]
        }"#
        .as_bytes();
        let mut store = CorrectionStore::from_json_bytes(legacy).unwrap();
        let mut dict = CustomWordDictionary::default();
        assert_eq!(store.promote_ready_tiered(&mut dict).total(), 0);
        assert!(dict.entries.is_empty(), "{:?}", dict.entries);
    }
}
