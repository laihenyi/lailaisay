//! Personal Voice Dojo prompt generator (100% local, zero network).
//!
//! Generates short, natural Taiwan-Mandarin practice sentences targeting:
//! 1. High-frequency mishearings & suppressed pairs from `CorrectionStore`
//! 2. User-defined / learned terms from `CustomWordDictionary`
//! 3. Curated Taiwan-Mandarin phonetic contrasts (`zh/z`, `n/l`, `an/ang`, heteronyms)
//! 4. Mixed Chinese + English code-switching sentences

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::corrections::CorrectionStore;
use crate::custom_words::{CustomWordDictionary, EntrySource, EntryType};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DojoCategory {
    FrequentCorrection,
    CustomVocabulary,
    ZhTwPhonetic,
    MixedCodeSwitch,
}

impl DojoCategory {
    pub fn zh_label(self) -> &'static str {
        match self {
            Self::FrequentCorrection => "高頻錯詞",
            Self::CustomVocabulary => "專有名詞",
            Self::ZhTwPhonetic => "台灣華語近音",
            Self::MixedCodeSwitch => "中英夾雜",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DojoPrompt {
    pub id: String,
    pub category: DojoCategory,
    pub target_terms: Vec<String>,
    pub sentence: String,
    pub note: String,
}

const BASELINE_PROMPTS: &[(DojoCategory, &[&str], &str, &str)] = &[
    (
        DojoCategory::ZhTwPhonetic,
        &["行動方案", "協調領導人"],
        "請協調領導人確認本週的行動方案，讓團隊建立一致的執行節奏。",
        "破音字（調／行）與常見教育領導詞彙",
    ),
    (
        DojoCategory::ZhTwPhonetic,
        &["個人成長", "燈塔學校"],
        "燈塔學校重視每位老師與學生的個人成長，持續追蹤關鍵成果。",
        "平翹舌與鼻音韻尾（燈／登、成長）",
    ),
    (
        DojoCategory::ZhTwPhonetic,
        &["台南", "蘭嶼", "南港"],
        "下週三先去南港開會，週五再到台南拜訪夥伴，年底規劃去蘭嶼。",
        "台灣常見 n/l 與前後鼻音地名對照",
    ),
    (
        DojoCategory::MixedCodeSwitch,
        &["Qwen3-ASR", "Whisper", "macOS"],
        "我們在 macOS 上實測 Qwen3-ASR 跟 Whisper 的辨識速度，確認繁體中文輸出穩定。",
        "中英夾雜與技術專詞切換",
    ),
    (
        DojoCategory::MixedCodeSwitch,
        &["7個習慣", "OpenWrt", "Claude"],
        "今天整理7個習慣的課程講義，下午再檢查 OpenWrt 設定並請 Claude 協助審閱。",
        "數字＋中文量詞與英文品牌詞混讀",
    ),
    (
        DojoCategory::ZhTwPhonetic,
        &["會計", "音樂", "重新"],
        "會計部門已經重新核對預算，音樂會場地與流程也全部確認完畢。",
        "台灣常用破音字（會計／音樂／重新）",
    ),
];

/// Generate up to `count` deduplicated practice prompts prioritized for personal
/// STT acoustic adaptation and golden corpus collection.
pub fn generate_dojo_prompts(
    store: &CorrectionStore,
    dict: &CustomWordDictionary,
    count: usize,
) -> Vec<DojoPrompt> {
    if count == 0 {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(count);
    let mut seen_terms: HashSet<String> = HashSet::new();
    let mut seen_sentences: HashSet<String> = HashSet::new();

    // 1. Prioritize frequent corrections (highest evidence / occurrence first).
    let mut records: Vec<_> = store.records.iter().collect();
    records.sort_by(|a, b| {
        b.occurrence_count
            .cmp(&a.occurrence_count)
            .then_with(|| {
                b.evidence_score
                    .partial_cmp(&a.evidence_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.corrected.cmp(&b.corrected))
    });

    for (idx, rec) in records.into_iter().enumerate() {
        if out.len() >= count {
            break;
        }
        let target = rec.corrected.trim();
        let orig = rec.original.trim();
        if target.is_empty() || !seen_terms.insert(target.to_string()) {
            continue;
        }
        let sentence = format!("請確認今天的重點項目包含「{target}」，避免把{target}說成其他詞。");
        if !seen_sentences.insert(sentence.clone()) {
            continue;
        }
        let note = if rec.suppressed {
            format!("曾封鎖誤判：區分「{orig}」與「{target}」的發音")
        } else {
            format!("高頻易混淆：曾誤辨為「{orig}」（累計 {} 次）", rec.occurrence_count)
        };
        out.push(DojoPrompt {
            id: format!("corr-{}", idx + 1),
            category: DojoCategory::FrequentCorrection,
            target_terms: vec![target.to_string()],
            sentence,
            note,
        });
    }

    // 2. Include suppressed pairs that might not have a record entry.
    for (idx, sup) in store.suppressed_pairs.iter().enumerate() {
        if out.len() >= count {
            break;
        }
        let orig = sup.original.trim();
        let corr = sup.corrected.trim();
        if orig.is_empty() || corr.is_empty() {
            continue;
        }
        let key = format!("{orig}/{corr}");
        if !seen_terms.insert(key) {
            continue;
        }
        let sentence = format!("這段內容需要清楚區分「{orig}」和「{corr}」，請依照原本意思自然唸出。");
        if !seen_sentences.insert(sentence.clone()) {
            continue;
        }
        out.push(DojoPrompt {
            id: format!("sup-{}", idx + 1),
            category: DojoCategory::FrequentCorrection,
            target_terms: vec![orig.to_string(), corr.to_string()],
            sentence,
            note: "對比已封鎖的易誤判詞組".into(),
        });
    }

    // 3. Prioritize enabled custom dictionary terms (pinned / learned / high hits first).
    let mut dict_entries: Vec<_> = dict
        .entries
        .iter()
        .filter(|e| e.is_enabled)
        .collect();
    dict_entries.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| (b.source == EntrySource::Learned).cmp(&(a.source == EntrySource::Learned)))
            .then_with(|| b.hit_count.cmp(&a.hit_count))
            .then_with(|| a.original.cmp(&b.original))
    });

    for (idx, entry) in dict_entries.into_iter().enumerate() {
        if out.len() >= count {
            break;
        }
        let term = match entry.entry_type {
            EntryType::Prompt => entry.original.trim(),
            EntryType::Replacement => entry.replacement.trim(),
        };
        if term.chars().count() < 2 || !seen_terms.insert(term.to_string()) {
            continue;
        }
        let sentence = format!("我們這週持續推進「{term}」相關工作，請把{term}的進度整理成摘要。");
        if !seen_sentences.insert(sentence.clone()) {
            continue;
        }
        out.push(DojoPrompt {
            id: format!("vocab-{}", idx + 1),
            category: DojoCategory::CustomVocabulary,
            target_terms: vec![term.to_string()],
            sentence,
            note: "自訂辭典專有名詞聲學練習".into(),
        });
    }

    // 4. Fill remaining slots with curated Taiwan-Mandarin & code-switching baselines.
    for (idx, &(cat, terms, sentence, note)) in BASELINE_PROMPTS.iter().enumerate() {
        if out.len() >= count {
            break;
        }
        if !seen_sentences.insert(sentence.to_string()) {
            continue;
        }
        out.push(DojoPrompt {
            id: format!("base-{}", idx + 1),
            category: cat,
            target_terms: terms.iter().map(|s| (*s).to_string()).collect(),
            sentence: sentence.to_string(),
            note: note.to_string(),
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corrections::{CorrectionSignalSource, EvidenceEvent};
    use crate::custom_words::CustomWordEntry;

    #[test]
    fn empty_inputs_return_curated_zh_tw_baselines() {
        let prompts =
            generate_dojo_prompts(&CorrectionStore::default(), &CustomWordDictionary::default(), 5);
        assert_eq!(prompts.len(), 5);
        assert!(prompts
            .iter()
            .any(|p| p.category == DojoCategory::ZhTwPhonetic));
        assert!(prompts
            .iter()
            .any(|p| p.category == DojoCategory::MixedCodeSwitch));
    }

    #[test]
    fn prioritizes_frequent_corrections_and_custom_vocab_without_duplicates() {
        let mut store = CorrectionStore::default();
        store.record_evidence(EvidenceEvent {
            original: "當則",
            corrected: "當責",
            source: CorrectionSignalSource::UserExplicit,
            stt_min_prob: None,
            app_bundle: None,
        });
        let mut dict = CustomWordDictionary::default();
        dict.add_entry(CustomWordEntry::prompt("當責")); // overlaps with correction -> deduped
        let mut pinned = CustomWordEntry::prompt("來來說");
        pinned.pinned = true;
        dict.add_entry(pinned);

        let prompts = generate_dojo_prompts(&store, &dict, 5);
        assert_eq!(prompts.len(), 5);
        assert_eq!(prompts[0].category, DojoCategory::FrequentCorrection);
        assert!(prompts[0].sentence.contains("當責"));
        assert_eq!(prompts[1].category, DojoCategory::CustomVocabulary);
        assert!(prompts[1].sentence.contains("來來說"));

        let sentences: HashSet<&str> = prompts.iter().map(|p| p.sentence.as_str()).collect();
        assert_eq!(sentences.len(), prompts.len());
    }
}
