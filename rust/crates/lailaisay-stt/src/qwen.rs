//! Qwen3-ASR, Breeze-ASR-25 and Cohere Transcribe GGUF models through transcribe.cpp.
//!
//! The Mac host links transcribe.cpp dynamically. The Windows Cohere worker
//! links it in a separate process so its ggml cannot collide with Whisper's.
use std::path::Path;
use std::sync::Mutex;

use lailaisay_core::{TranscriptionSegment, UncertainSpan, UNCERTAIN_PROB_THRESHOLD};
use transcribe_cpp::{Feature, Model, RunExtension, RunOptions, Session, WhisperRunOptions};

use crate::{Result, SttError, TranscribeOptions, Transcriber, Transcript, WHISPER_SAMPLE_RATE};

fn error(e: impl std::fmt::Display) -> SttError {
    SttError::Whisper(e.to_string())
}

pub struct TranscribeCppTranscriber {
    // `Session` holds its own reference to the model; keep `Model` for feature probes.
    model: Model,
    session: Mutex<Session>,
    backend: String,
    is_breeze: bool,
    /// Log tag and device-note name of the loaded family.
    family: ModelFamily,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelFamily {
    Qwen3Asr,
    Breeze,
    Cohere,
    CohereNano,
}

impl ModelFamily {
    fn of(path: &Path) -> Self {
        if crate::is_breeze_asr_gguf_model(path) {
            Self::Breeze
        } else if lailaisay_core::paths::is_cohere_nano_q8(path) {
            Self::CohereNano
        } else if crate::is_cohere_transcribe_gguf_model(path) {
            Self::Cohere
        } else {
            Self::Qwen3Asr
        }
    }

    fn log_tag(self) -> &'static str {
        match self {
            Self::Qwen3Asr => "qwen3-asr",
            Self::Breeze => "breeze-asr-25",
            Self::Cohere => "cohere-transcribe",
            Self::CohereNano => "cohere-transcribe-nano",
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Qwen3Asr => "Qwen3-ASR",
            Self::Breeze => "Breeze-ASR-25",
            Self::Cohere => "Cohere Transcribe",
            Self::CohereNano => "Cohere Transcribe 2.0 Nano Q8",
        }
    }
}

/// Backward-compatible type alias.
pub type QwenTranscriber = TranscribeCppTranscriber;

impl TranscribeCppTranscriber {
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_with(path, &transcribe_cpp::ModelOptions::default(), false)
    }

    #[cfg(feature = "cohere-worker")]
    pub fn load_cohere(path: &Path, backend: transcribe_cpp::Backend) -> Result<Self> {
        let options = transcribe_cpp::ModelOptions {
            backend,
            ..Default::default()
        };
        Self::load_with(path, &options, true)
    }

    fn load_with(
        path: &Path,
        options: &transcribe_cpp::ModelOptions,
        cohere_only: bool,
    ) -> Result<Self> {
        let started = std::time::Instant::now();
        let family = ModelFamily::of(path);
        let is_breeze = family == ModelFamily::Breeze;
        let model = Model::load_with(path, options).map_err(error)?;
        if cohere_only {
            let expected = match family {
                ModelFamily::Cohere => "cohere-transcribe-2.0",
                ModelFamily::CohereNano => "cohere-transcribe-2.0-nano",
                _ => return Err(error("expected a Cohere Transcribe 2.0 model")),
            };
            if model.arch() != "cohere_v2" || model.variant() != expected {
                return Err(error(format!("model does not match {expected}")));
            }
        }
        let mut session = model.session().map_err(error)?;
        let backend = format!("{:?}", model.backend());
        // Keep GPU warmup. The isolated CPU worker can start directly on the
        // first recording instead of decoding a second of synthetic silence.
        if !cohere_only || options.backend != transcribe_cpp::Backend::Cpu {
            let silence = vec![0.0f32; WHISPER_SAMPLE_RATE as usize];
            let warmup = session.run(&silence, &RunOptions::default());
            if cohere_only {
                warmup.map_err(error)?;
            }
        }
        eprintln!(
            "[lailaisay-stt] {} load {} backend={backend} in {:.2}s",
            family.log_tag(),
            path.display(),
            started.elapsed().as_secs_f64()
        );
        Ok(Self {
            model,
            session: Mutex::new(session),
            backend,
            is_breeze,
            family,
        })
    }
}

impl Transcriber for TranscribeCppTranscriber {
    fn device_note(&self) -> Option<String> {
        Some(format!("{} · {}", self.family.display_name(), self.backend))
    }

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
            eprintln!("[lailaisay-stt] qwen3-asr skipped: VAD detected all silence");
            return Ok(Transcript::plain(
                String::new(),
                language.map(str::to_string),
            ));
        }

        let mut options = RunOptions::default();
        // "zh-TW" → "zh"; Traditional output is a post-step, as with Whisper.
        options.language = language
            .map(|l| l.split(['-', '_']).next().unwrap_or(l).to_string())
            .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("auto"));
        if self.is_breeze {
            // Breeze-ASR-25 is Whisper-large-v2 architecture inside transcribe.cpp.
            // transcribe-cpp forbids combining WhisperRunOptions::initial_prompt
            // with RunOptions::prompt/vocabulary, so leave prompt/vocabulary unset here.
            options.family = Some(RunExtension::Whisper(WhisperRunOptions {
                initial_prompt: initial_prompt
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned),
                temperature: Some(crate::whisper_decode::TEMPERATURE),
                temperature_inc: Some(crate::whisper_decode::TEMPERATURE_INC),
                no_speech_thold: Some(crate::whisper_decode::NO_SPEECH_THOLD),
                logprob_thold: Some(crate::whisper_decode::LOGPROB_THOLD),
                ..Default::default()
            }));
        } else {
            // Qwen3-ASR puts both `options.vocabulary` and `options.prompt` into its LLM
            // system message. Never forward Whisper's "會議紀錄… 以下內容可能提及：…" prose
            // into `options.prompt` (it causes 0.6B/1.7B to echo the whole dictionary on
            // hesitation/breath!). Only pass explicit user free-text `user_prompt` and
            // attach space-joined `vocabulary` once at least 0.40s of voiced speech exists.
            if let Some(prompt) = opts.user_prompt.map(str::trim).filter(|p| !p.is_empty()) {
                if self.model.supports(Feature::ContextPrompt) {
                    options.prompt = Some(prompt.to_string());
                }
            }
            let voiced_samples: usize = vad.spans.iter().map(|s| s.len()).sum();
            let min_vocab_samples = (WHISPER_SAMPLE_RATE as usize * 2) / 5; // 0.40s
            if voiced_samples >= min_vocab_samples
                && !opts.vocabulary.is_empty()
                && self.model.supports(Feature::Vocabulary)
            {
                options.vocabulary = opts.vocabulary.iter().take(20).cloned().collect();
            }
        }

        // Fast-path preservation: single-clause clips (and Breeze-ASR-25 which
        // emits native Whisper segments) run in a single session.run() call.
        let clause_groups = if self.is_breeze {
            Vec::new()
        } else {
            crate::vad::clause_groups(
                &vad.spans,
                (WHISPER_SAMPLE_RATE as usize) / 2, // 0.50s pause threshold
                8,
            )
        };
        let started = std::time::Instant::now();
        let mut session = self.session.lock().map_err(error)?;

        let (text, segments) = if clause_groups.len() <= 1 {
            let result = session.run(&vad.samples, &options).map_err(error)?;
            let mut segs = segments_from_transcribe_cpp(&result, vad.samples.len());
            crate::vad::remap_segments(&mut segs, &vad.spans);
            let joined = if !segs.is_empty() {
                segs.iter().map(|s| s.text.as_str()).collect::<String>()
            } else {
                result.text.trim().to_string()
            };
            (joined, segs)
        } else {
            let mut segs = Vec::with_capacity(clause_groups.len());
            let mut joined = String::new();
            for (orig_start, orig_end) in clause_groups {
                let slice = &samples[orig_start..orig_end.min(samples.len())];
                if slice.is_empty() {
                    continue;
                }
                let result = session.run(slice, &options).map_err(error)?;
                let seg_text = result.text.trim().to_string();
                if seg_text.is_empty() {
                    continue;
                }
                let (mean_prob, min_prob, spans) =
                    confidence_from_tokens(&result.tokens, None, &seg_text);
                let t0 = orig_start as f64 / WHISPER_SAMPLE_RATE as f64;
                let t1 = orig_end as f64 / WHISPER_SAMPLE_RATE as f64;
                joined.push_str(&seg_text);
                segs.push(
                    TranscriptionSegment::new(seg_text, t0, t1).with_confidence(
                        mean_prob,
                        min_prob,
                        spans,
                    ),
                );
            }
            (joined, segs)
        };
        eprintln!(
            "[lailaisay-stt] {} inference {:.3}s segments={} vocab={}",
            self.family.log_tag(),
            started.elapsed().as_secs_f64(),
            segments.len(),
            options.vocabulary.len()
        );
        Ok(Transcript {
            text,
            language: language.map(str::to_string),
            segments,
        })
    }
}

fn segments_from_transcribe_cpp(
    result: &transcribe_cpp::Transcript,
    trimmed_sample_len: usize,
) -> Vec<TranscriptionSegment> {
    if !result.segments.is_empty() {
        let mut out = Vec::with_capacity(result.segments.len());
        for (idx, seg) in result.segments.iter().enumerate() {
            let trimmed = seg.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (mean_prob, min_prob, spans) =
                confidence_from_tokens(&result.tokens, Some(idx as i32), trimmed);
            let t0 = (seg.t0_ms.max(0) as f64) / 1000.0;
            let t1 = (seg.t1_ms.max(seg.t0_ms) as f64) / 1000.0;
            out.push(
                TranscriptionSegment::new(trimmed.to_string(), t0, t1).with_confidence(
                    mean_prob,
                    min_prob,
                    spans,
                ),
            );
        }
        if !out.is_empty() {
            return out;
        }
    }
    let text = result.text.trim().to_string();
    if text.is_empty() {
        return Vec::new();
    }
    let (mean_prob, min_prob, spans) = confidence_from_tokens(&result.tokens, None, &text);
    let duration = trimmed_sample_len as f64 / WHISPER_SAMPLE_RATE as f64;
    vec![TranscriptionSegment::new(text, 0.0, duration).with_confidence(mean_prob, min_prob, spans)]
}

fn confidence_from_tokens(
    tokens: &[transcribe_cpp::Token],
    seg_filter: Option<i32>,
    trimmed_text: &str,
) -> (Option<f32>, Option<f32>, Vec<UncertainSpan>) {
    let mut probs = Vec::new();
    let mut pieces: Vec<(&str, f32)> = Vec::new();
    for tok in tokens {
        if let Some(want_seg) = seg_filter {
            if tok.seg_index != want_seg {
                continue;
            }
        }
        if !tok.p.is_finite() || tok.p <= 0.0 {
            continue;
        }
        probs.push(tok.p);
        if !tok.text.is_empty() {
            pieces.push((tok.text.as_str(), tok.p));
        }
    }
    if probs.is_empty() {
        return (None, None, Vec::new());
    }
    let mean_prob = probs.iter().sum::<f32>() / probs.len() as f32;
    let min_prob = probs.iter().copied().reduce(f32::min).unwrap_or(mean_prob);

    let chars: Vec<char> = trimmed_text.chars().collect();
    let mut char_probs = vec![mean_prob; chars.len()];
    let mut cursor = 0usize;
    for (piece, p) in pieces {
        let p_chars: Vec<char> = piece.trim().chars().collect();
        if p_chars.is_empty() || cursor >= chars.len() {
            continue;
        }
        if let Some(found) = (cursor..=chars.len().saturating_sub(p_chars.len()))
            .find(|&pos| chars[pos..pos + p_chars.len()] == p_chars[..])
        {
            for slot in &mut char_probs[found..found + p_chars.len()] {
                *slot = p;
            }
            cursor = found + p_chars.len();
        }
    }

    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if char_probs[i] >= UNCERTAIN_PROB_THRESHOLD || chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        let mut min_p = char_probs[i];
        i += 1;
        while i < chars.len() && char_probs[i] < UNCERTAIN_PROB_THRESHOLD {
            min_p = min_p.min(char_probs[i]);
            i += 1;
        }
        let span_text: String = chars[start..i].iter().collect();
        let span_trim = span_text.trim();
        if !span_trim.is_empty() {
            spans.push(UncertainSpan {
                text: span_trim.to_string(),
                char_start: start,
                char_end: i,
                min_prob: min_p,
            });
        }
    }
    (Some(mean_prob), Some(min_prob), spans)
}
