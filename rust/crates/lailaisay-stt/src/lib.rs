//! Local speech-to-text.
//!
//! Rust adapters for whisper.cpp, ggml model files and fixture transcription.
//!
//! The `whisper` cargo feature compiles whisper.cpp. On **macOS** that also
//! enables the Metal backend (`whisper-rs/metal`) so `use gpu = 1`. Default
//! builds use the **sidecar / dummy** backend so `cargo test` and Linux CI
//! stay light.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lailaisay_core::{TranscriptionSegment, UncertainSpan};
use thiserror::Error;

pub mod audio;
pub use audio::{
    empty_speech_status, last_wav_destination_from, log_pcm_stats, maybe_save_last_wav, pcm_stats,
    resample_sinc, resample_to_16k, PcmStats, SHORT_HOLD_SECS, SILENT_PEAK, WHISPER_SAMPLE_RATE,
};
pub mod dummy;
#[cfg(feature = "gpu-probe")]
pub mod gpu_probe;
#[cfg(feature = "process-whisper")]
pub mod process_whisper;
#[cfg(feature = "process-whisper")]
pub(crate) mod sidecar;
#[cfg(feature = "mic")]
pub mod record;
pub mod vad;
pub mod worker_protocol;

#[cfg(feature = "whisper")]
pub mod whisper;

#[cfg(any(all(feature = "qwen", target_os = "macos"), feature = "cohere-worker"))]
pub mod qwen;

/// The in-process Mac backend supports the full GGUF catalog.
pub const fn transcribe_cpp_supported() -> bool {
    cfg!(all(feature = "qwen", target_os = "macos"))
}

/// The isolated Windows backend is intentionally limited to Cohere Transcribe 2.0.
pub const fn cohere_supported() -> bool {
    transcribe_cpp_supported() || cfg!(all(windows, feature = "process-cohere"))
}

/// Backward-compatible alias for [`transcribe_cpp_supported`].
pub const fn qwen_supported() -> bool {
    transcribe_cpp_supported()
}

/// Qwen3-ASR GGUF files (transcribe.cpp), as opposed to whisper.cpp ggml/gguf weights.
/// Detected by file name (`Qwen3-ASR-*.gguf`), the same names the catalog downloads.
pub fn is_qwen_asr_model(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            let n = n.to_ascii_lowercase();
            n.starts_with("qwen3-asr") && n.ends_with(".gguf")
        })
        .unwrap_or(false)
}

/// MediaTek Research Breeze-ASR-25 GGUF files (Whisper-large-v2 architecture
/// converted for transcribe.cpp, e.g. `Breeze-ASR-25-Q4_K_M.gguf`).
pub fn is_breeze_asr_gguf_model(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            let n = n.to_ascii_lowercase();
            n.starts_with("breeze-asr") && n.ends_with(".gguf")
        })
        .unwrap_or(false)
}

/// Cohere Transcribe GGUF files for transcribe.cpp (`cohere-transcribe-2.0-Q8_0.gguf`,
/// architecture `cohere_v2`, needs transcribe-cpp >= 0.6).
pub fn is_cohere_transcribe_gguf_model(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            let n = n.to_ascii_lowercase();
            n.starts_with("cohere-transcribe") && n.ends_with(".gguf")
        })
        .unwrap_or(false)
}

/// Any model file loaded via the bundled `transcribe.cpp` runtime (Qwen3-ASR, Breeze-ASR-25
/// or Cohere Transcribe GGUF).
pub fn is_transcribe_cpp_model(path: &Path) -> bool {
    is_qwen_asr_model(path) || is_breeze_asr_gguf_model(path) || is_cohere_transcribe_gguf_model(path)
}

#[derive(Debug, Error)]
pub enum SttError {
    #[error("audio error: {0}")]
    Audio(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("whisper error: {0}")]
    Whisper(String),
    #[error("no speech-to-text backend available (set --backend dummy, or build with --features whisper and pass --model)")]
    NoBackend,
    #[error("recording error: {0}")]
    Record(String),
}

pub type Result<T> = std::result::Result<T, SttError>;

#[derive(Debug, Clone)]
pub struct Transcript {
    pub text: String,
    pub language: Option<String>,
    /// Whisper (or dummy) segments with start/end seconds for pause punctuation.
    pub segments: Vec<TranscriptionSegment>,
}

impl Transcript {
    /// Raw text only — no STT segments (`post_process` skips VAD punctuation).
    pub fn plain(text: impl Into<String>, language: Option<String>) -> Self {
        Self {
            text: text.into(),
            language,
            segments: Vec::new(),
        }
    }

    /// Dummy / sidecar: one segment so clause-boundary fallback still runs.
    pub fn with_single_segment(text: impl Into<String>, language: Option<String>) -> Self {
        let text = text.into();
        let segments = if text.is_empty() {
            Vec::new()
        } else {
            vec![TranscriptionSegment::new(text.clone(), 0.0, 1.0)]
        };
        Self {
            text,
            language,
            segments,
        }
    }

    /// Non-empty STT segments for `post_process` (pause punctuation).
    pub fn post_process_segments(&self) -> Option<&[TranscriptionSegment]> {
        if self.segments.is_empty() {
            None
        } else {
            Some(self.segments.as_slice())
        }
    }

    /// Mean acoustic probability across segments that reported confidence.
    pub fn mean_prob(&self) -> Option<f32> {
        let mut sum = 0.0f32;
        let mut count = 0usize;
        for seg in &self.segments {
            if let Some(p) = seg.mean_prob.or(seg.min_prob) {
                sum += p;
                count += 1;
            }
        }
        (count > 0).then(|| sum / count as f32)
    }

    /// Minimum acoustic probability across segments that reported confidence.
    pub fn min_prob(&self) -> Option<f32> {
        self.segments
            .iter()
            .filter_map(|s| s.min_prob.or(s.mean_prob))
            .reduce(f32::min)
    }

    /// Flatten segment-level uncertain spans into `self.text` character offsets.
    pub fn uncertain_spans(&self) -> Vec<UncertainSpan> {
        let mut out = Vec::new();
        let mut char_offset = 0usize;
        for seg in &self.segments {
            for sp in &seg.uncertain_spans {
                out.push(UncertainSpan {
                    text: sp.text.clone(),
                    char_start: char_offset + sp.char_start,
                    char_end: char_offset + sp.char_end,
                    min_prob: sp.min_prob,
                });
            }
            char_offset += seg.text.chars().count();
        }
        out
    }
}

/// Extended per-utterance STT options (vocabulary hints, beam rescore toggle).
#[derive(Debug, Clone, Default)]
pub struct TranscribeOptions<'a> {
    pub language: Option<&'a str>,
    /// Whisper/Breeze previous-text initial prompt (may include digit bias + glossary sentence).
    pub initial_prompt: Option<&'a str>,
    /// User-written free-text prompt only (no Whisper boilerplate); used by Qwen3-ASR.
    pub user_prompt: Option<&'a str>,
    pub vocabulary: &'a [String],
    pub allow_beam_rescore: bool,
}

pub trait Transcriber: Send + Sync {
    fn device_note(&self) -> Option<String> {
        None
    }

    /// True after a resident decoder has had to switch to its backup model.
    fn using_fallback_model(&self) -> bool {
        false
    }

    fn transcribe_pcm16k(
        &self,
        samples: &[f32],
        language: Option<&str>,
        initial_prompt: Option<&str>,
    ) -> Result<Transcript>;

    fn transcribe_pcm16k_with(
        &self,
        samples: &[f32],
        opts: &TranscribeOptions<'_>,
    ) -> Result<Transcript> {
        self.transcribe_pcm16k(samples, opts.language, opts.initial_prompt)
    }

    fn transcribe_wav(
        &self,
        path: &Path,
        language: Option<&str>,
        initial_prompt: Option<&str>,
    ) -> Result<Transcript> {
        let samples = audio::load_wav_mono16k(path)?;
        self.transcribe_pcm16k(&samples, language, initial_prompt)
    }

    fn transcribe_wav_with(
        &self,
        path: &Path,
        opts: &TranscribeOptions<'_>,
    ) -> Result<Transcript> {
        let samples = audio::load_wav_mono16k(path)?;
        self.transcribe_pcm16k_with(&samples, opts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Dummy,
    Whisper,
    /// Qwen3-ASR GGUF via transcribe.cpp (`qwen` feature, macOS).
    Qwen,
    /// Generalized transcribe.cpp GGUF backend (e.g. Breeze-ASR-25 on macOS).
    TranscribeCpp,
}

impl BackendKind {
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "dummy" | "fixture" => Some(Self::Dummy),
            "whisper" | "whisper.cpp" | "whisper-cpp" => Some(Self::Whisper),
            "qwen" | "qwen3-asr" => Some(Self::Qwen),
            "breeze" | "breeze-asr" | "cohere" | "cohere-transcribe" | "transcribe-cpp" => {
                Some(Self::TranscribeCpp)
            }
            _ => None,
        }
    }
}

/// Choose a backend. `dummy` always works. `whisper` requires the feature + a model file.
pub fn open_backend(
    kind: BackendKind,
    model: Option<&Path>,
    sidecar_root: Option<&Path>,
) -> Result<Box<dyn Transcriber>> {
    match kind {
        BackendKind::Dummy => Ok(Box::new(dummy::DummyTranscriber::new(sidecar_root))),
        BackendKind::Qwen | BackendKind::TranscribeCpp => {
            let path = model.ok_or_else(|| {
                SttError::Whisper("pass --model / path to a Qwen3-ASR, Breeze-ASR-25 or Cohere Transcribe .gguf file".into())
            })?;
            #[cfg(all(windows, feature = "process-cohere"))]
            if is_cohere_transcribe_gguf_model(path) {
                return Ok(Box::new(process_whisper::ProcessTranscriber::load_cohere(
                    path,
                    &[],
                )?));
            }
            open_qwen(path)
        }
        BackendKind::Whisper => {
            #[cfg(feature = "whisper")]
            {
                let path = model.ok_or_else(|| {
                    SttError::Whisper("pass --model / path to a ggml/gguf Whisper file".into())
                })?;
                #[cfg(all(target_os = "windows", feature = "process-whisper"))]
                {
                    Ok(Box::new(process_whisper::ProcessTranscriber::load(path)?))
                }
                #[cfg(not(all(target_os = "windows", feature = "process-whisper")))]
                {
                    Ok(Box::new(whisper::WhisperCppTranscriber::load(path)?))
                }
            }
            #[cfg(not(feature = "whisper"))]
            {
                let _ = model;
                Err(SttError::Whisper(
                    "lailaisay-stt was built without the `whisper` feature. Rebuild with `--features whisper`."
                        .into(),
                ))
            }
        }
    }
}

#[cfg(all(feature = "qwen", target_os = "macos"))]
fn open_qwen(path: &Path) -> Result<Box<dyn Transcriber>> {
    Ok(Box::new(qwen::QwenTranscriber::load(path)?))
}

#[cfg(not(all(feature = "qwen", target_os = "macos")))]
fn open_qwen(_path: &Path) -> Result<Box<dyn Transcriber>> {
    Err(SttError::Whisper(
        "此版本未包含所選 GGUF 模型的辨識引擎。".into(),
    ))
}

/// The backend a model file needs: Qwen3-ASR / Breeze-ASR-25 GGUF vs. whisper.cpp.
pub fn backend_for_model(path: &Path) -> BackendKind {
    if is_qwen_asr_model(path) {
        BackendKind::Qwen
    } else if is_breeze_asr_gguf_model(path) || is_cohere_transcribe_gguf_model(path) {
        BackendKind::TranscribeCpp
    } else {
        BackendKind::Whisper
    }
}

/// Auto: whisper (or Qwen3-ASR, by file name) if a model path exists, otherwise dummy.
pub fn open_auto(
    model: Option<&Path>,
    sidecar_root: Option<&Path>,
) -> Result<Box<dyn Transcriber>> {
    if let Some(path) = model {
        if path.exists() {
            return open_backend(backend_for_model(path), Some(path), sidecar_root);
        }
    }
    if let Ok(env) = std::env::var("TOK_WHISPER_MODEL") {
        let path = PathBuf::from(env);
        if path.exists() {
            return open_backend(backend_for_model(&path), Some(&path), sidecar_root);
        }
    }
    open_backend(BackendKind::Dummy, None, sidecar_root)
}

/// Delay before the mic actually starts, allowing a 200 ms double-tap window.
pub fn record_start_delay() -> Duration {
    Duration::from_millis(200)
}

/// Whether the whisper.cpp context should request a GPU.
///
/// True for every macOS `whisper` build (Metal is compiled in automatically)
/// and when the explicit `metal` feature is on.
pub fn whisper_requests_gpu() -> bool {
    cfg!(all(feature = "whisper", target_os = "macos")) || cfg!(feature = "metal")
}

/// whisper.cpp segment timestamps are centiseconds (`t0`/`t1`).
pub fn whisper_centiseconds_to_secs(cs: i64) -> f64 {
    cs as f64 / 100.0
}

/// Decode knobs for short numeric utterances. Applied in `whisper` when that
/// feature is on. Exposed so tests can lock the values without compiling
/// whisper.cpp.
///
/// Short digit clips often fail `no_speech` / logprob gates, then temperature
/// fallbacks hallucinate `(CC)` / 字幕製作. Keep the first greedy pass.
/// Summary of one Whisper pass for confidence-gated beam-rescore arbitration.
#[derive(Debug, Clone, Copy)]
pub struct BeamCandidate<'a> {
    pub text: &'a str,
    pub mean_prob: Option<f32>,
    pub min_prob: Option<f32>,
}

/// Gate second-pass Whisper Beam Search (`beam_size = 5`) so slow CPUs, long
/// clips, and already-confident utterances pay zero extra latency.
pub fn should_beam_rescore(
    pass1_min_prob: Option<f32>,
    uncertain_char_ratio: f32,
    audio_secs: f64,
    pass1_ms: u128,
) -> bool {
    if !(audio_secs > 0.0 && audio_secs <= 15.0) {
        return false;
    }
    if pass1_ms > 2500 {
        return false;
    }
    let rtf = (pass1_ms as f64 / 1000.0) / audio_secs.max(0.1);
    if rtf > 0.60 {
        return false;
    }
    pass1_min_prob.is_some_and(|p| p < 0.55) || uncertain_char_ratio >= 0.15
}

/// Strict anti-regression gate deciding whether Pass 2 (Beam Search) replaces Pass 1 (Greedy).
pub fn accept_beam_rescore(pass1: &BeamCandidate<'_>, pass2: &BeamCandidate<'_>) -> bool {
    let t2 = pass2.text.trim();
    if t2.is_empty() {
        return false;
    }
    if lailaisay_core::unusable_whisper_reason(t2).is_some()
        || lailaisay_core::is_likely_hallucination(t2)
    {
        return false;
    }
    let len1 = pass1.text.trim().chars().count();
    let len2 = t2.chars().count();
    if len1 >= 4 {
        let ratio = len2 as f64 / len1 as f64;
        if !(0.60..=1.50).contains(&ratio) {
            return false;
        }
    }
    let mean1 = pass1.mean_prob.unwrap_or(0.0);
    let mean2 = pass2.mean_prob.unwrap_or(0.0);
    let min1 = pass1.min_prob.unwrap_or(0.0);
    let min2 = pass2.min_prob.unwrap_or(0.0);

    (mean2 >= mean1 + 0.03) || (min2 >= min1 + 0.08 && mean2 + 0.01 >= mean1)
}

pub mod whisper_decode {
    pub const NO_SPEECH_THOLD: f32 = 0.4;
    pub const LOGPROB_THOLD: f32 = -1.5;
    pub const TEMPERATURE: f32 = 0.0;
    pub const TEMPERATURE_INC: f32 = 0.0;
    pub const SUPPRESS_NON_SPEECH_TOKENS: bool = true;
    pub const SUPPRESS_BLANK: bool = true;
}

#[cfg(test)]
mod timestamp_tests {
    use super::whisper_centiseconds_to_secs;

    #[test]
    fn qwen_models_are_routed_by_file_name() {
        use std::path::Path;
        assert!(crate::is_qwen_asr_model(Path::new("/m/Qwen3-ASR-1.7B-Q4_K_M.gguf")));
        assert!(crate::is_qwen_asr_model(Path::new("qwen3-asr-0.6b-q8_0.GGUF")));
        assert!(!crate::is_qwen_asr_model(Path::new("/m/ggml-large-v3-turbo.bin")));
        assert!(!crate::is_qwen_asr_model(Path::new("/m/Qwen3-ASR-1.7B.safetensors")));
        assert_eq!(
            crate::backend_for_model(Path::new("Qwen3-ASR-0.6B-Q8_0.gguf")),
            crate::BackendKind::Qwen
        );
        assert_eq!(
            crate::backend_for_model(Path::new("ggml-tiny.bin")),
            crate::BackendKind::Whisper
        );
        assert!(crate::is_breeze_asr_gguf_model(Path::new(
            "/m/Breeze-ASR-25-Q4_K_M.gguf"
        )));
        assert!(crate::is_transcribe_cpp_model(Path::new(
            "Breeze-ASR-25-Q8_0.gguf"
        )));
        assert!(!crate::is_breeze_asr_gguf_model(Path::new(
            "Breeze-ASR-25.bin"
        )));
        assert_eq!(
            crate::backend_for_model(Path::new("Breeze-ASR-25-Q4_K_M.gguf")),
            crate::BackendKind::TranscribeCpp
        );
        assert_eq!(
            crate::BackendKind::parse("breeze"),
            Some(crate::BackendKind::TranscribeCpp)
        );
    }

    #[test]
    fn cohere_transcribe_models_are_routed_to_transcribe_cpp_by_file_name() {
        use std::path::Path;
        assert!(crate::is_cohere_transcribe_gguf_model(Path::new(
            "/m/cohere-transcribe-2.0-Q8_0.gguf"
        )));
        assert!(crate::is_cohere_transcribe_gguf_model(Path::new(
            "Cohere-Transcribe-2.0-nano-Q8_0.GGUF"
        )));
        assert!(!crate::is_cohere_transcribe_gguf_model(Path::new(
            "cohere-transcribe-2.0.safetensors"
        )));
        assert!(!crate::is_cohere_transcribe_gguf_model(Path::new(
            "Qwen3-ASR-1.7B-Q4_K_M.gguf"
        )));
        assert!(crate::is_transcribe_cpp_model(Path::new(
            "cohere-transcribe-2.0-Q8_0.gguf"
        )));
        assert_eq!(
            crate::backend_for_model(Path::new("cohere-transcribe-2.0-Q8_0.gguf")),
            crate::BackendKind::TranscribeCpp
        );
        assert_eq!(
            crate::BackendKind::parse("cohere"),
            Some(crate::BackendKind::TranscribeCpp)
        );
    }

    #[test]
    fn centiseconds_convert_like_whisper_rs_docs() {
        assert!((whisper_centiseconds_to_secs(0) - 0.0).abs() < f64::EPSILON);
        assert!((whisper_centiseconds_to_secs(150) - 1.5).abs() < f64::EPSILON);
        assert!((whisper_centiseconds_to_secs(250) - 2.5).abs() < f64::EPSILON);
    }

    #[test]
    fn gpu_request_matches_macos_whisper_or_metal_feature() {
        assert_eq!(
            crate::whisper_requests_gpu(),
            cfg!(all(feature = "whisper", target_os = "macos")) || cfg!(feature = "metal")
        );
        #[cfg(not(any(feature = "whisper", feature = "metal")))]
        assert!(
            !crate::whisper_requests_gpu(),
            "Linux CI default features must not request a GPU"
        );
    }

    #[test]
    fn post_process_segments_skips_empty() {
        let empty = super::Transcript::plain("hi", None);
        assert!(empty.post_process_segments().is_none());
        let one = super::Transcript::with_single_segment("你好", Some("zh".into()));
        assert_eq!(one.post_process_segments().map(|s| s.len()), Some(1));
    }

    #[test]
    fn digit_friendly_decode_knobs_prefer_first_greedy_pass() {
        use crate::whisper_decode;
        assert!(whisper_decode::NO_SPEECH_THOLD < 0.6);
        assert!(whisper_decode::LOGPROB_THOLD < -1.0);
        assert_eq!(whisper_decode::TEMPERATURE, 0.0);
        assert_eq!(whisper_decode::TEMPERATURE_INC, 0.0);
        assert!(whisper_decode::SUPPRESS_NON_SPEECH_TOKENS);
        assert!(whisper_decode::SUPPRESS_BLANK);
    }

    #[test]
    fn beam_rescore_gate_respects_duration_rtf_and_confidence() {
        // Short, fast, low-confidence -> triggers.
        assert!(crate::should_beam_rescore(Some(0.45), 0.05, 4.0, 600));
        // Short, fast, high uncertain-char ratio -> triggers.
        assert!(crate::should_beam_rescore(Some(0.62), 0.20, 4.0, 600));
        // High confidence & low uncertain ratio -> skips.
        assert!(!crate::should_beam_rescore(Some(0.88), 0.02, 4.0, 600));
        // Long audio (>15s) -> skips.
        assert!(!crate::should_beam_rescore(Some(0.30), 0.40, 16.0, 1000));
        // Slow CPU (>2500ms) -> skips.
        assert!(!crate::should_beam_rescore(Some(0.30), 0.40, 10.0, 2600));
        // Slow RTF (>0.60) -> skips.
        assert!(!crate::should_beam_rescore(Some(0.30), 0.40, 2.0, 1500));
    }

    #[test]
    fn beam_rescore_accept_blocks_hallucination_and_length_drift() {
        use crate::{accept_beam_rescore, BeamCandidate};
        let p1 = BeamCandidate {
            text: "我們推動登塔學校計畫",
            mean_prob: Some(0.70),
            min_prob: Some(0.42),
        };
        let good = BeamCandidate {
            text: "我們推動燈塔學校計畫",
            mean_prob: Some(0.82),
            min_prob: Some(0.68),
        };
        assert!(accept_beam_rescore(&p1, &good));

        // Min-prob jump (+0.10) with near-equal mean -> accept.
        let min_jump = BeamCandidate {
            text: "我們推動燈塔學校計畫",
            mean_prob: Some(0.70),
            min_prob: Some(0.55),
        };
        assert!(accept_beam_rescore(&p1, &min_jump));

        // Hallucination -> reject even with high prob.
        let hall = BeamCandidate {
            text: "請不吝點讚訂閱轉發打賞支持明鏡與點點欄目",
            mean_prob: Some(0.99),
            min_prob: Some(0.95),
        };
        assert!(!accept_beam_rescore(&p1, &hall));

        // Empty or severe truncation/expansion -> reject.
        let empty = BeamCandidate {
            text: "   ",
            mean_prob: Some(0.99),
            min_prob: Some(0.99),
        };
        assert!(!accept_beam_rescore(&p1, &empty));
        let truncated = BeamCandidate {
            text: "我們",
            mean_prob: Some(0.95),
            min_prob: Some(0.90),
        };
        assert!(!accept_beam_rescore(&p1, &truncated));
    }

    #[test]
    fn worker_protocol_request_beam_rescore_is_backward_compatible() {
        use crate::worker_protocol::Request;
        let legacy = r#"{"samples":[0.0],"language":"zh","prompt":null}"#;
        let req: Request = serde_json::from_str(legacy).unwrap();
        assert_eq!(req.allow_beam_rescore, None);

        let with_beam = Request {
            samples: vec![0.0],
            language: Some("zh".into()),
            prompt: None,
            user_prompt: None,
            vocabulary: Vec::new(),
            allow_beam_rescore: Some(true),
        };
        let json = serde_json::to_string(&with_beam).unwrap();
        assert!(json.contains("allow_beam_rescore"));
        let round: Request = serde_json::from_str(&json).unwrap();
        assert_eq!(round.allow_beam_rescore, Some(true));
    }
}
