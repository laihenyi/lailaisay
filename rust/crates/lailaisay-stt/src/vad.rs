//! Pure-Rust adaptive energy + zero-crossing-rate (ZCR) VAD pre-trimmer.
//!
//! Works across every target (macOS, Windows, Linux, App Store) without external
//! neural VAD runtimes. Trims leading/trailing dead air and compresses long
//! internal silences while preserving exact sample-to-timestamp remapping so
//! pause punctuation in `lailaisay_core::punctuated_text` receives real pauses.

use lailaisay_core::TranscriptionSegment;

use crate::audio::{pcm_stats, SILENT_PEAK, WHISPER_SAMPLE_RATE};

const FRAME_SAMPLES: usize = 320; // 20 ms @ 16 kHz
const HOP_SAMPLES: usize = 160; // 10 ms @ 16 kHz
const PAD_SAMPLES: usize = 4_800; // 300 ms pre/post speech pad
const MERGE_GAP_SAMPLES: usize = 9_600; // merge pauses < 0.60 s
const COMPRESSED_GAP_SAMPLES: usize = 4_800; // collapse >= 0.60 s pauses to 0.30 s
const SHORT_BYPASS_SAMPLES: usize = 16_000; // < 1.0 s skips trimming once voiced speech is verified
const MIN_SPEECH_SAMPLES: usize = 960; // 60 ms minimum voiced burst (rejects key clicks / mic pops)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechSpan {
    pub orig_start_sample: usize,
    pub orig_end_sample: usize,
    pub trimmed_start_sample: usize,
}

impl SpeechSpan {
    pub fn len(&self) -> usize {
        self.orig_end_sample.saturating_sub(self.orig_start_sample)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone)]
pub struct VadTrimResult {
    pub samples: Vec<f32>,
    pub spans: Vec<SpeechSpan>,
    pub original_duration_secs: f64,
    pub is_all_silence: bool,
}

fn identity_result(samples: &[f32], is_all_silence: bool) -> VadTrimResult {
    let n = samples.len();
    let spans = if n == 0 || is_all_silence {
        Vec::new()
    } else {
        vec![SpeechSpan {
            orig_start_sample: 0,
            orig_end_sample: n,
            trimmed_start_sample: 0,
        }]
    };
    VadTrimResult {
        samples: if is_all_silence {
            Vec::new()
        } else {
            samples.to_vec()
        },
        spans,
        original_duration_secs: n as f64 / WHISPER_SAMPLE_RATE as f64,
        is_all_silence,
    }
}

/// Trim leading/trailing silence and compress long internal pauses on 16 kHz mono PCM.
pub fn trim_silence_16k(samples: &[f32]) -> VadTrimResult {
    let n = samples.len();
    if n == 0 {
        return identity_result(samples, true);
    }
    let stats = pcm_stats(samples, WHISPER_SAMPLE_RATE);
    if stats.peak < SILENT_PEAK || n < FRAME_SAMPLES {
        return identity_result(samples, true);
    }

    let mut frame_rms = Vec::new();
    let mut frame_zcr = Vec::new();
    let mut pos = 0usize;
    while pos + FRAME_SAMPLES <= n {
        let frame = &samples[pos..pos + FRAME_SAMPLES];
        let mut sum_sq = 0.0f32;
        let mut crossings = 0usize;
        let mut prev = frame[0];
        for &s in frame {
            sum_sq += s * s;
            if (prev >= 0.0 && s < 0.0) || (prev < 0.0 && s >= 0.0) {
                crossings += 1;
            }
            prev = s;
        }
        frame_rms.push((sum_sq / FRAME_SAMPLES as f32).sqrt());
        frame_zcr.push(crossings as f32 / FRAME_SAMPLES as f32);
        pos += HOP_SAMPLES;
    }

    if frame_rms.is_empty() {
        return identity_result(samples, true);
    }

    let mut sorted_rms = frame_rms.clone();
    sorted_rms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p15_idx = ((sorted_rms.len() - 1) as f32 * 0.15).round() as usize;
    // Cap noise-floor estimate at 0.008 so continuous soft speech cannot raise
    // the threshold above itself, while ambient room tone stays below threshold.
    let floor = sorted_rms[p15_idx].clamp(0.0015, 0.008);
    let strong_th = (3.0 * floor).max(0.010);
    let soft_th = (1.8 * floor).max(0.006);

    let mut raw_ranges: Vec<(usize, usize)> = Vec::new();
    let mut in_speech = false;
    let mut seg_start = 0usize;
    for (idx, (&rms, &zcr)) in frame_rms.iter().zip(frame_zcr.iter()).enumerate() {
        let voiced = rms > strong_th || (rms > soft_th && (0.02..=0.45).contains(&zcr));
        if voiced && !in_speech {
            in_speech = true;
            seg_start = idx * HOP_SAMPLES;
        } else if !voiced && in_speech {
            in_speech = false;
            let seg_end = (idx * HOP_SAMPLES + FRAME_SAMPLES).min(n);
            raw_ranges.push((seg_start, seg_end));
        }
    }
    if in_speech {
        raw_ranges.push((seg_start, n));
    }

    // Drop brief mechanical key-click / mic-pop transients (< 60 ms).
    raw_ranges.retain(|&(s, e)| e.saturating_sub(s) >= MIN_SPEECH_SAMPLES);

    if raw_ranges.is_empty() {
        // No sustained speech frames found (hesitation / room noise / key click only).
        return identity_result(samples, true);
    }
    if n < SHORT_BYPASS_SAMPLES {
        // Short clip with confirmed voiced speech: keep untrimmed.
        return identity_result(samples, false);
    }

    // Apply pre/post pad and merge gaps < MERGE_GAP_SAMPLES.
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in raw_ranges {
        let ps = s.saturating_sub(PAD_SAMPLES);
        let pe = (e + PAD_SAMPLES).min(n);
        if let Some(last) = merged.last_mut() {
            if ps <= last.1.saturating_add(MERGE_GAP_SAMPLES) {
                last.1 = last.1.max(pe);
                continue;
            }
        }
        merged.push((ps, pe));
    }

    let mut out_samples = Vec::with_capacity(n);
    let mut spans = Vec::with_capacity(merged.len());
    for (i, (orig_start, orig_end)) in merged.into_iter().enumerate() {
        if i > 0 {
            out_samples.resize(out_samples.len() + COMPRESSED_GAP_SAMPLES, 0.0);
        }
        let trimmed_start = out_samples.len();
        out_samples.extend_from_slice(&samples[orig_start..orig_end]);
        spans.push(SpeechSpan {
            orig_start_sample: orig_start,
            orig_end_sample: orig_end,
            trimmed_start_sample: trimmed_start,
        });
    }

    VadTrimResult {
        samples: out_samples,
        spans,
        original_duration_secs: n as f64 / WHISPER_SAMPLE_RATE as f64,
        is_all_silence: false,
    }
}

/// Map a timestamp (seconds) in the trimmed buffer back to real original-audio seconds.
pub fn remap_timestamp(trimmed_secs: f64, spans: &[SpeechSpan]) -> f64 {
    if spans.is_empty() {
        return trimmed_secs.max(0.0);
    }
    let sample = (trimmed_secs.max(0.0) * WHISPER_SAMPLE_RATE as f64).round() as usize;
    for (idx, sp) in spans.iter().enumerate() {
        let t_start = sp.trimmed_start_sample;
        let t_end = t_start + sp.len();
        if sample < t_start {
            // Inside compressed silence gap before `sp`: interpolate between previous span end and `sp.orig_start`.
            if idx == 0 {
                return sp.orig_start_sample as f64 / WHISPER_SAMPLE_RATE as f64;
            }
            let prev = &spans[idx - 1];
            let prev_t_end = prev.trimmed_start_sample + prev.len();
            let t_gap = t_start.saturating_sub(prev_t_end).max(1);
            let frac = (sample.saturating_sub(prev_t_end)) as f64 / t_gap as f64;
            let orig_gap = sp.orig_start_sample.saturating_sub(prev.orig_end_sample) as f64;
            let mapped = prev.orig_end_sample as f64 + frac * orig_gap;
            return mapped / WHISPER_SAMPLE_RATE as f64;
        }
        if sample <= t_end {
            let offset = sample - t_start;
            return (sp.orig_start_sample + offset) as f64 / WHISPER_SAMPLE_RATE as f64;
        }
    }
    let last = spans.last().unwrap();
    let tail = sample.saturating_sub(last.trimmed_start_sample + last.len());
    (last.orig_end_sample + tail) as f64 / WHISPER_SAMPLE_RATE as f64
}

/// Remap every segment's `start`/`end` from trimmed coordinates to real-world seconds.
pub fn remap_segments(segments: &mut [TranscriptionSegment], spans: &[SpeechSpan]) {
    if spans.is_empty() {
        return;
    }
    for seg in segments {
        let s = remap_timestamp(seg.start, spans);
        let e = remap_timestamp(seg.end, spans).max(s);
        seg.start = s;
        seg.end = e;
    }
}

/// Group speech spans separated by pauses `>= min_gap_samples` into clause ranges
/// `(orig_start_sample, orig_end_sample)` capped at `max_groups` by merging
/// adjacent pairs with the smallest silence gaps first (never dropping tail spans).
pub fn clause_groups(
    spans: &[SpeechSpan],
    min_gap_samples: usize,
    max_groups: usize,
) -> Vec<(usize, usize)> {
    if spans.is_empty() || max_groups == 0 {
        return Vec::new();
    }
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for sp in spans {
        if let Some(last) = groups.last_mut() {
            let gap = sp.orig_start_sample.saturating_sub(last.1);
            if gap < min_gap_samples {
                last.1 = last.1.max(sp.orig_end_sample);
                continue;
            }
        }
        groups.push((sp.orig_start_sample, sp.orig_end_sample));
    }
    while groups.len() > max_groups {
        let mut best_idx = 0usize;
        let mut best_gap = usize::MAX;
        for i in 0..groups.len() - 1 {
            let gap = groups[i + 1].0.saturating_sub(groups[i].1);
            if gap < best_gap {
                best_gap = gap;
                best_idx = i;
            }
        }
        let next_end = groups[best_idx + 1].1;
        groups[best_idx].1 = next_end;
        groups.remove(best_idx + 1);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(len: usize, amp: f32) -> Vec<f32> {
        (0..len)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 300.0 * (i as f32) / 16_000.0).sin())
            .collect()
    }

    #[test]
    fn trims_leading_trailing_silence_and_remaps_internal_pause() {
        // 1.5s silence + 0.5s speech + 1.5s silence + 0.5s speech + 1.5s silence = 5.5s
        let mut pcm = vec![0.0f32; 24_000];
        pcm.extend(tone(8_000, 0.25));
        pcm.extend(vec![0.0f32; 24_000]);
        pcm.extend(tone(8_000, 0.25));
        pcm.extend(vec![0.0f32; 24_000]);

        let res = trim_silence_16k(&pcm);
        assert!(!res.is_all_silence);
        assert_eq!(res.spans.len(), 2, "two distinct speech bursts");
        assert!(res.samples.len() < pcm.len(), "dead air must be trimmed");

        let s0_end_trimmed =
            (res.spans[0].trimmed_start_sample + res.spans[0].len()) as f64 / 16_000.0;
        let s1_start_trimmed = res.spans[1].trimmed_start_sample as f64 / 16_000.0;
        let mut segs = vec![
            TranscriptionSegment::new("第一句", 0.0, s0_end_trimmed),
            TranscriptionSegment::new("第二句", s1_start_trimmed, s1_start_trimmed + 0.5),
        ];
        remap_segments(&mut segs, &res.spans);
        let real_gap = segs[1].start - segs[0].end;
        // Original silence was 1.5s minus 0.3s+0.3s pads = ~0.9s real gap between padded spans
        assert!(real_gap > 0.75, "expected restored pause gap > 0.75s, got {real_gap:.3}s");
    }

    #[test]
    fn short_clip_bypasses_trimming_and_pure_silence_is_flagged() {
        let short_voiced = tone(8_000, 0.2); // 0.5s
        let res = trim_silence_16k(&short_voiced);
        assert!(!res.is_all_silence);
        assert_eq!(res.samples.len(), short_voiced.len());

        let silent = vec![0.0f32; 32_000];
        let s_res = trim_silence_16k(&silent);
        assert!(s_res.is_all_silence);
        assert!(s_res.samples.is_empty());
    }

    #[test]
    fn hesitation_room_noise_with_key_click_is_flagged_as_all_silence() {
        // Both short (0.6s) and longer (2.0s) hesitation with room noise (0.003) + 15ms key click (0.08)
        for total_samples in [9_600usize, 32_000usize] {
            let mut pcm: Vec<f32> = (0..total_samples)
                .map(|i| 0.003 * (2.0 * std::f32::consts::PI * 180.0 * (i as f32) / 16_000.0).sin())
                .collect();
            // 15ms mechanical key-down click (240 samples)
            for s in &mut pcm[160..400] {
                *s = 0.08;
            }
            let res = trim_silence_16k(&pcm);
            assert!(
                res.is_all_silence,
                "hesitation clip ({total_samples} samples) with only room noise + key click must be all-silence"
            );
            assert!(res.samples.is_empty());
        }
    }

    #[test]
    fn clause_groups_merges_smallest_gaps_without_dropping_tail() {
        let spans: Vec<SpeechSpan> = (0..12)
            .map(|i| {
                let start = i * 32_000;
                SpeechSpan {
                    orig_start_sample: start,
                    orig_end_sample: start + 16_000,
                    trimmed_start_sample: i * 20_000,
                }
            })
            .collect();
        let groups = clause_groups(&spans, 8_000, 8);
        assert_eq!(groups.len(), 8);
        assert_eq!(groups.first().unwrap().0, spans.first().unwrap().orig_start_sample);
        assert_eq!(groups.last().unwrap().1, spans.last().unwrap().orig_end_sample);
    }
}
