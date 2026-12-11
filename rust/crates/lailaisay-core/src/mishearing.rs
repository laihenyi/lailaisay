//! Gate auto-learned dictionary entries: only phonetic mishearings, not rewrites.
//!
//! 借鑑 typefree 開源 MishearingCheck 哲學（kdsz001/typefree MishearingCheck.swift）：
//! 讀音相近才學（玉米→域名）；改內容／選意思（週四→週三、他→她）不學。
//! lailaisay-owned rewrite using the `pinyin` crate — not a GPL Swift port.

use crate::chinese::is_chinese_character;
use crate::phonetic::{char_phonetic_distance, tones_agree, zh_tw_pinyin_readings};

/// Longest side (in characters) of a learnable pair. A dictionary term is a word or a short
/// phrase; anything sentence-sized is a rewrite and must never become a dictionary entry.
const MAX_LEARNED_UNIT_CHARS: usize = 12;

/// Max Latin/pinyin edit-distance ÷ longer length (typefree `maxLatinDifference`).
const MAX_LATIN_DIFFERENCE: f64 = 0.5;

/// Meaning-bearing homophones: swapping them is choosing sense, not fixing ASR.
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

/// Common colloquial <-> formal style rewrites that AI polish frequently performs.
/// Never learn these as ASR mishearings in either direction.
const STYLE_REWRITE_PAIRS: &[(&str, &str)] = &[
    ("是不是", "是否"),
    ("因為", "由於"),
    ("但是", "然而"),
    ("所以", "因此"),
    ("可以", "能夠"),
    ("沒有", "無"),
    ("非常", "十分"),
    ("然後", "接著"),
    ("就是", "即"),
    ("看一下", "檢視"),
    ("測試一下", "測試"),
];

const CHINESE_NUMERALS: &[char] = &[
    '零', '〇', '一', '二', '兩', '三', '四', '五', '六', '七', '八', '九', '十', '百', '千',
    '萬', '億', '壹', '貳', '參', '肆', '伍', '陸', '柒', '捌', '玖', '拾',
];

fn is_style_rewrite_pair(old: &str, new: &str) -> bool {
    STYLE_REWRITE_PAIRS
        .iter()
        .any(|&(a, b)| (old == a && new == b) || (old == b && new == a))
}

fn is_calendar_or_numeral_swap(old: &str, new: &str) -> bool {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    if a.len() != b.len() {
        return false;
    }
    let mut diff_count = 0usize;
    let mut all_numeral_or_day = true;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if x == y {
            continue;
        }
        diff_count += 1;
        let x_num = CHINESE_NUMERALS.contains(&x) || matches!(x, '日' | '天' | '末');
        let y_num = CHINESE_NUMERALS.contains(&y) || matches!(y, '日' | '天' | '末');
        if !(x_num && y_num) {
            all_numeral_or_day = false;
            break;
        }
    }
    diff_count > 0 && all_numeral_or_day
}

/// True when `old` → `new` looks like a speech-recognition mishearing.
pub fn is_likely_mishearing(old: &str, new: &str) -> bool {
    let old = old.trim();
    let new = new.trim();
    if old.is_empty() || new.is_empty() || old == new {
        return false;
    }
    if old.chars().count() > MAX_LEARNED_UNIT_CHARS || new.chars().count() > MAX_LEARNED_UNIT_CHARS
    {
        return false;
    }
    if is_style_rewrite_pair(old, new) || is_calendar_or_numeral_swap(old, new) {
        return false;
    }
    if digits_key(old) != digits_key(new) {
        return false;
    }

    let a = units_of(old);
    let b = units_of(new);
    if a.is_empty() || b.is_empty() || a == b {
        return false;
    }

    if a.iter().all(|u| u.is_han) && b.iter().all(|u| u.is_han) {
        // Pure CJK: same length, each changed syllable sounds alike.
        // A single-character global replace is too dangerous to learn.
        if a.len() != b.len() || a.len() < 2 {
            return false;
        }
        let mut changed = false;
        for (x, y) in a.iter().zip(b.iter()) {
            if x.ch == y.ch {
                continue;
            }
            changed = true;
            if is_meaningful_homophone(x.ch, y.ch) || !tones_agree(&[x.ch], &[y.ch]) {
                return false;
            }
            if char_phonetic_distance(x.ch, y.ch) > 0.35 {
                return false;
            }
        }
        return changed;
    }

    let s: String = a.iter().map(|u| u.sound.as_str()).collect();
    let t: String = b.iter().map(|u| u.sound.as_str()).collect();
    if s == t || s.is_empty() || t.is_empty() {
        return false;
    }
    let distance = edit_distance(&s, &t) as f64;
    let longer = s.chars().count().max(t.chars().count()) as f64;
    distance / longer <= MAX_LATIN_DIFFERENCE
}

fn digits_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_digit() || ('０'..='９').contains(c))
        .map(|c| {
            if ('０'..='９').contains(&c) {
                char::from(b'0' + (c as u32 - '０' as u32) as u8)
            } else {
                c
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Unit {
    ch: char,
    sound: String,
    is_han: bool,
}

fn units_of(text: &str) -> Vec<Unit> {
    let mut result = Vec::new();
    let mut latin = String::new();
    let flush = |latin: &mut String, result: &mut Vec<Unit>| {
        if let Some(first) = latin.chars().next() {
            result.push(Unit {
                ch: first,
                sound: latin.to_ascii_lowercase(),
                is_han: false,
            });
        }
        latin.clear();
    };
    for ch in text.chars() {
        if is_chinese_character(ch) {
            flush(&mut latin, &mut result);
            result.push(Unit {
                ch,
                sound: pinyin_key(ch),
                is_han: true,
            });
        } else if ch.is_ascii_alphanumeric() {
            latin.push(ch);
        } else {
            flush(&mut latin, &mut result);
        }
    }
    flush(&mut latin, &mut result);
    result
}

fn pinyin_key(ch: char) -> String {
    zh_tw_pinyin_readings(ch)
        .into_iter()
        .next()
        .unwrap_or_default()
}

fn is_meaningful_homophone(a: char, b: char) -> bool {
    MEANINGFUL_HOMOPHONES
        .iter()
        .any(|set| set.contains(&a) && set.contains(&b))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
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

    #[test]
    fn learns_phonetic_near_misses() {
        assert!(is_likely_mishearing("當則", "當責"));
        assert!(is_likely_mishearing("登塔學校", "燈塔學校"));
        assert!(is_likely_mishearing("玉米", "域名"));
        assert!(is_likely_mishearing("OpenWrt", "OpenWiki"));
    }

    #[test]
    fn rejects_content_rewrites_and_sense_swaps() {
        assert!(!is_likely_mishearing("週四", "週三"));
        assert!(!is_likely_mishearing("周四", "周三"));
        assert!(!is_likely_mishearing("共5", "共4"));
        assert!(!is_likely_mishearing("共五", "共四"));
        assert!(!is_likely_mishearing("他", "她"));
        assert!(!is_likely_mishearing("他們", "她們"));
        assert!(!is_likely_mishearing("測試一下", "要求後續變更"));
        assert!(!is_likely_mishearing("台北", "台南"));
        assert!(!is_likely_mishearing("是不是", "是否"));
        assert!(!is_likely_mishearing("same", "same"));
        assert!(!is_likely_mishearing("", "當責"));
        assert!(!is_likely_mishearing("馬路", "慢路"));
        assert!(!is_likely_mishearing("因為", "由於"));
        assert!(!is_likely_mishearing("但是", "然而"));
        assert!(!is_likely_mishearing("所以", "因此"));
        assert!(!is_likely_mishearing("看一下", "檢視"));
        assert!(!is_likely_mishearing("測試一下", "測試"));
        assert!(!is_likely_mishearing("禮拜四", "禮拜五"));
        assert!(!is_likely_mishearing("三月", "四月"));
        assert!(!is_likely_mishearing("十個", "四個"));
    }

    #[test]
    fn rejects_same_syllable_swaps_that_change_the_tone() {
        // 時間 shí jiān / 實踐 shí jiàn: AI polish once rewrote one as the other and the
        // pair was learned as a "mishearing"; they are different words.
        assert!(!is_likely_mishearing("時間", "實踐"));
        assert!(!is_likely_mishearing("實踐", "時間"));
        assert!(!is_likely_mishearing("事件", "實踐"));
        // Same tone, same syllable, different character stays learnable.
        assert!(is_likely_mishearing("十件", "實踐"));
    }

    #[test]
    fn rejects_whole_sentences_as_learnable_terms() {
        // A dictionary term is a word or short phrase; a sentence-sized pair is a rewrite.
        assert!(is_likely_mishearing("當則", "當責"));
        assert!(!is_likely_mishearing(
            "我們強調當則的文化精神需要大家一起推動",
            "我們強調當責的文化精神需要大家一起推動"
        ));
    }
}
