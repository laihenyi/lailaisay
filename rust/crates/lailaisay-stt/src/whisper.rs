#![cfg(feature = "whisper")]

use std::path::Path;
use std::sync::Mutex;

use lailaisay_core::{TranscriptionSegment, UncertainSpan, UNCERTAIN_PROB_THRESHOLD};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::{
    whisper_centiseconds_to_secs, Result, SttError, TranscribeOptions, Transcriber, Transcript,
};

/// whisper.cpp decoder. Load once, transcribe many files.
pub struct WhisperCppTranscriber {
    ctx: Mutex<WhisperContext>,
}

impl WhisperCppTranscriber {
    pub fn load(model: &Path) -> Result<Self> {
        Self::load_with_parameters(model, context_parameters())
    }

    pub fn load_with_parameters(
        model: &Path,
        params: WhisperContextParameters<'static>,
    ) -> Result<Self> {
        eprintln!(
            "[lailaisay-stt] whisper.cpp load {} use_gpu={} metal_feature={} (expect use gpu = 1 on Mac)",
            model.display(),
            params.use_gpu,
            cfg!(feature = "metal") || cfg!(target_os = "macos")
        );
        let ctx = WhisperContext::new_with_params(
            model.to_str().ok_or_else(|| {
                SttError::Whisper(format!("non-UTF8 model path: {}", model.display()))
            })?,
            params,
        )
        .map_err(|e| SttError::Whisper(e.to_string()))?;
        Ok(Self {
            ctx: Mutex::new(ctx),
        })
    }
}

/// whisper-rs 0.13.2 exposes `use_gpu` as a public field (no builder required).
/// Default is `cfg!(feature = "_gpu")`; Metal enables `_gpu`. We still set it
/// when this crate asked for GPU so a Mac `whisper` build cannot stay at 0.
pub fn context_parameters() -> WhisperContextParameters<'static> {
    let mut params = WhisperContextParameters::default();
    if crate::whisper_requests_gpu() {
        params.use_gpu = true;
    }
    params
}

impl Transcriber for WhisperCppTranscriber {
    fn transcribe_pcm16k(
        &self,
        samples: &[f32],
        language: Option<&str>,
        initial_prompt: Option<&str>,
    ) -> Result<Transcript> {
        self.transcribe_pcm16k_with(
            samples,
            &TranscribeOptions {
                language,
                initial_prompt,
                user_prompt: None,
                vocabulary: &[],
                allow_beam_rescore: false,
            },
        )
    }

    fn transcribe_pcm16k_with(
        &self,
        samples: &[f32],
        opts: &TranscribeOptions<'_>,
    ) -> Result<Transcript> {
        let language = opts.language;
        let initial_prompt = opts.initial_prompt;
        crate::audio::log_pcm_stats(samples);
        if let Err(e) = crate::audio::maybe_save_last_wav(samples) {
            eprintln!("[lailaisay-stt] last.wav: {e}");
        }
        let vad = crate::vad::trim_silence_16k(samples);
        if vad.is_all_silence {
            eprintln!("[lailaisay-stt] whisper skipped: VAD detected all silence");
            return Ok(Transcript::plain(
                String::new(),
                language.map(str::to_string),
            ));
        }
        eprintln!(
            "[lailaisay-stt] whisper language={} prompt_chars={} vad_samples={}/{}",
            language.unwrap_or("auto"),
            initial_prompt.map(|s| s.chars().count()).unwrap_or(0),
            vad.samples.len(),
            samples.len()
        );

        let ctx = self
            .ctx
            .lock()
            .map_err(|e| SttError::Whisper(e.to_string()))?;
        let mut state = ctx
            .create_state()
            .map_err(|e| SttError::Whisper(e.to_string()))?;

        let (pass1, pass1_ms) = run_whisper_pass(
            &mut state,
            &ctx,
            SamplingStrategy::Greedy { best_of: 1 },
            &vad.samples,
            &vad.spans,
            language,
            initial_prompt,
        )?;

        let mut final_transcript = pass1;
        if opts.allow_beam_rescore && !final_transcript.text.trim().is_empty() {
            let audio_secs = vad.samples.len() as f64 / crate::WHISPER_SAMPLE_RATE as f64;
            let total_chars = final_transcript.text.chars().count().max(1);
            let uncertain_chars: usize = final_transcript
                .uncertain_spans()
                .iter()
                .map(|s| s.text.chars().count())
                .sum();
            let uncertain_ratio = uncertain_chars as f32 / total_chars as f32;
            if crate::should_beam_rescore(
                final_transcript.min_prob(),
                uncertain_ratio,
                audio_secs,
                pass1_ms,
            ) {
                match run_whisper_pass(
                    &mut state,
                    &ctx,
                    SamplingStrategy::BeamSearch {
                        beam_size: 5,
                        patience: -1.0,
                    },
                    &vad.samples,
                    &vad.spans,
                    language,
                    initial_prompt,
                ) {
                    Ok((pass2, pass2_ms)) => {
                        let c1 = crate::BeamCandidate {
                            text: &final_transcript.text,
                            mean_prob: final_transcript.mean_prob(),
                            min_prob: final_transcript.min_prob(),
                        };
                        let c2 = crate::BeamCandidate {
                            text: &pass2.text,
                            mean_prob: pass2.mean_prob(),
                            min_prob: pass2.min_prob(),
                        };
                        let accepted = crate::accept_beam_rescore(&c1, &c2);
                        eprintln!(
                            "[lailaisay-stt] [timing] beam_rescore accepted={accepted} pass1_ms={pass1_ms} pass2_ms={pass2_ms} mean1={:?} mean2={:?} min1={:?} min2={:?}",
                            c1.mean_prob, c2.mean_prob, c1.min_prob, c2.min_prob
                        );
                        if accepted {
                            final_transcript = pass2;
                        }
                    }
                    Err(e) => {
                        eprintln!("[lailaisay-stt] beam_rescore pass2 failed (keeping pass1): {e}");
                    }
                }
            }
        }

        if let Some(line) = lailaisay_core::format_unusable_whisper_log(
            &final_transcript.text,
            language,
            initial_prompt.map(|s| s.chars().count()).unwrap_or(0),
        ) {
            eprintln!("{line}");
        }
        Ok(final_transcript)
    }
}

fn run_whisper_pass(
    state: &mut whisper_rs::WhisperState,
    ctx: &WhisperContext,
    strategy: SamplingStrategy,
    vad_samples: &[f32],
    vad_spans: &[crate::vad::SpeechSpan],
    language: Option<&str>,
    initial_prompt: Option<&str>,
) -> Result<(Transcript, u128)> {
    let mut params = FullParams::new(strategy);
    params.set_print_special(false);
    params.set_print_progress(true);
    params.set_print_realtime(false);
    // print_timestamps only affects C stderr when print_realtime is on.
    params.set_print_timestamps(false);
    // Segment t0/t1 come from whisper.cpp (centiseconds) without token-level
    // timestamps. Token timestamps leaked digits (`1` / `１`) into text.
    params.set_no_timestamps(false);
    params.set_token_timestamps(false);
    // Short digit / sequence clips: keep the first decode instead of
    // escalating temperature into CC / 字幕製作 hallucinations.
    params.set_suppress_blank(crate::whisper_decode::SUPPRESS_BLANK);
    params.set_suppress_non_speech_tokens(crate::whisper_decode::SUPPRESS_NON_SPEECH_TOKENS);
    params.set_no_speech_thold(crate::whisper_decode::NO_SPEECH_THOLD);
    params.set_logprob_thold(crate::whisper_decode::LOGPROB_THOLD);
    params.set_temperature(crate::whisper_decode::TEMPERATURE);
    params.set_temperature_inc(crate::whisper_decode::TEMPERATURE_INC);
    if let Some(lang) = language {
        // whisper.cpp wants "zh" not "zh-tw"; Traditional is a post-step.
        let short = lang.split(['-', '_']).next().unwrap_or(lang);
        params.set_language(Some(short));
    }
    if let Some(prompt) = initial_prompt {
        if !prompt.is_empty() {
            params.set_initial_prompt(prompt);
        }
    }

    let started = std::time::Instant::now();
    eprintln!(
        "[lailaisay-stt] starting Whisper inference ({} samples)",
        vad_samples.len()
    );
    state
        .full(params, vad_samples)
        .map_err(|e| SttError::Whisper(e.to_string()))?;

    let elapsed_ms = started.elapsed().as_millis();
    eprintln!(
        "[lailaisay-stt] Whisper inference completed in {:.2}s",
        elapsed_ms as f64 / 1000.0
    );
    let eot_id = ctx.token_eot();
    let n = state
        .full_n_segments()
        .map_err(|e| SttError::Whisper(e.to_string()))?;
    let mut text = String::new();
    let mut segments = Vec::new();
    for i in 0..n {
        let seg = match state.full_get_segment_text(i) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let t0 = state
            .full_get_segment_t0(i)
            .map(whisper_centiseconds_to_secs)
            .unwrap_or(0.0);
        let t1 = state
            .full_get_segment_t1(i)
            .map(whisper_centiseconds_to_secs)
            .unwrap_or(t0);
        let trimmed = seg.trim();
        if !trimmed.is_empty() {
            let (mean_prob, min_prob, uncertain_spans) =
                extract_whisper_segment_confidence(state, i, eot_id, trimmed);
            segments.push(
                TranscriptionSegment::new(trimmed.to_string(), t0, t1).with_confidence(
                    mean_prob,
                    min_prob,
                    uncertain_spans,
                ),
            );
            text.push_str(trimmed);
        }
    }
    crate::vad::remap_segments(&mut segments, vad_spans);
    Ok((
        Transcript {
            text: text.trim().to_string(),
            language: language.map(|s| s.to_string()),
            segments,
        },
        elapsed_ms,
    ))
}

/// Extract segment mean/min probabilities and contiguous low-confidence spans
/// from whisper.cpp tokens while handling multi-token byte-level UTF-8 CJK glyphs.
fn extract_whisper_segment_confidence(
    state: &whisper_rs::WhisperState,
    seg_idx: i32,
    eot_id: i32,
    trimmed_seg: &str,
) -> (Option<f32>, Option<f32>, Vec<UncertainSpan>) {
    let Ok(n_toks) = state.full_n_tokens(seg_idx) else {
        return (None, None, Vec::new());
    };
    let mut probs: Vec<f32> = Vec::new();
    let mut pieces: Vec<(String, f32)> = Vec::new();
    let mut pending_replacement_prob: Option<f32> = None;

    for t in 0..n_toks {
        let Ok(id) = state.full_get_token_id(seg_idx, t) else {
            continue;
        };
        if id >= eot_id {
            continue;
        }
        let Ok(prob) = state.full_get_token_prob(seg_idx, t) else {
            continue;
        };
        if !prob.is_finite() {
            continue;
        }
        let Ok(tok_text) = state.full_get_token_text_lossy(seg_idx, t) else {
            continue;
        };
        if tok_text.starts_with("<|") && tok_text.ends_with("|>") {
            continue;
        }
        probs.push(prob);
        if tok_text.contains('\u{FFFD}') {
            // Partial UTF-8 BPE byte of a multi-byte CJK char; merge consecutive
            // partial pieces and take the minimum probability across bytes.
            pending_replacement_prob = Some(match pending_replacement_prob {
                Some(prev) => prev.min(prob),
                None => prob,
            });
            continue;
        }
        if let Some(p) = pending_replacement_prob.take() {
            pieces.push(("\u{FFFD}".into(), p));
        }
        if !tok_text.is_empty() {
            pieces.push((tok_text, prob));
        }
    }
    if let Some(p) = pending_replacement_prob.take() {
        pieces.push(("\u{FFFD}".into(), p));
    }

    if probs.is_empty() {
        return (None, None, Vec::new());
    }
    let mean_prob = probs.iter().sum::<f32>() / probs.len() as f32;
    let min_prob = probs.iter().copied().reduce(f32::min).unwrap_or(mean_prob);

    // Map piece probabilities onto `trimmed_seg` characters sequentially.
    let seg_chars: Vec<char> = trimmed_seg.chars().collect();
    let mut char_probs = vec![mean_prob; seg_chars.len()];
    let mut cursor = 0usize;
    for (piece, p) in pieces {
        if cursor >= seg_chars.len() {
            break;
        }
        if piece == "\u{FFFD}" {
            char_probs[cursor] = p;
            cursor += 1;
            continue;
        }
        let piece_trim = if cursor == 0 {
            piece.trim_start()
        } else {
            piece.as_str()
        };
        let p_chars: Vec<char> = piece_trim.chars().collect();
        if p_chars.is_empty() {
            continue;
        }
        if cursor + p_chars.len() <= seg_chars.len()
            && seg_chars[cursor..cursor + p_chars.len()] == p_chars[..]
        {
            for slot in &mut char_probs[cursor..cursor + p_chars.len()] {
                *slot = p;
            }
            cursor += p_chars.len();
        } else if let Some(found) = (cursor..=seg_chars.len().saturating_sub(p_chars.len()))
            .find(|&pos| seg_chars[pos..pos + p_chars.len()] == p_chars[..])
        {
            for slot in &mut char_probs[found..found + p_chars.len()] {
                *slot = p;
            }
            cursor = found + p_chars.len();
        }
    }

    let spans = collect_uncertain_spans(&seg_chars, &char_probs);
    (Some(mean_prob), Some(min_prob), spans)
}

fn collect_uncertain_spans(seg_chars: &[char], char_probs: &[f32]) -> Vec<UncertainSpan> {
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < seg_chars.len() {
        if char_probs[i] >= UNCERTAIN_PROB_THRESHOLD || seg_chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        let mut min_p = char_probs[i];
        i += 1;
        while i < seg_chars.len() && char_probs[i] < UNCERTAIN_PROB_THRESHOLD {
            min_p = min_p.min(char_probs[i]);
            i += 1;
        }
        let text: String = seg_chars[start..i].iter().collect();
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            spans.push(UncertainSpan {
                text: trimmed.to_string(),
                char_start: start,
                char_end: i,
                min_prob: min_p,
            });
        }
    }
    spans
}
