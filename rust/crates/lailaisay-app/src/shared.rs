//! Live settings + a **resident** STT backend (load on start / model change only).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use lailaisay_core::{
    clean_whisper_tokens, learnable_substitutions, personal_corpus_clips_dir,
    personal_corpus_manifest_path, should_skip_llm, whisper_decode_language, AlignedHunk,
    AppliedReplacement, BenchCase, CorrectionSignalSource, CorrectionStore, CustomWordDictionary,
    EvidenceEvent, LailaisaySettings, PhoneticGlossary, PromotionStats, UncertainSpan,
};
use lailaisay_stt::{open_backend, BackendKind, TranscribeOptions, Transcriber};

/// Maximum PCM samples kept in memory for the last utterance (5 min at 16 kHz).
const MAX_LAST_PCM_SAMPLES: usize = 16_000 * 300;

/// An AI-polish substitution awaiting post-paste verification before committing
/// as a weighted `AiPolishReference` signal.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingAiHunk {
    pub original: String,
    pub corrected: String,
    pub stt_min_prob: Option<f32>,
    pub app_bundle: Option<String>,
}

use crate::models::resolve_whisper_model;
use crate::pipeline::{
    open_stt, run_edit_pipeline, run_text_pipeline, whisper_prompt, whisper_vocabulary, AppContext,
};

pub enum Work {
    Transcribe(Vec<f32>),
    SpeakToEdit {
        pcm: Vec<f32>,
        selected: String,
    },
    /// Drop the cached decoder and load [`LailaisaySettings::selected_whisper_model`] again.
    ReloadModel,
}

pub struct SharedState {
    pub settings: LailaisaySettings,
    pub dictionary: CustomWordDictionary,
    pub glossary: PhoneticGlossary,
    pub status: String,
    stt: Option<Arc<dyn Transcriber>>,
    stt_path: Option<PathBuf>,
    pub stt_note: String,
    /// Why the selected GGUF model could not start (Whisper is used instead).
    pub stt_warning: String,
    stt_load_count: u32,
    pub last_stt: String,
    pub last_final: String,
    pub last_llm_note: Option<String>,
    /// Utterances finished this run (onboarding's trial step watches it).
    pub utterance_count: u64,
    /// The last utterance was Speak-to-Edit, not dictation. The 試用 step must
    /// not pass on an edited selection.
    pub last_utterance_from_edit: bool,
    /// Captured at hotkey-down so paste can restore focus after a long LLM.
    pub paste_target: Option<lailaisay_paste::PasteTarget>,
    /// Last dictated 16 kHz mono PCM (capped at 5 min; cleared on cancel).
    pub last_pcm_16k: Option<Vec<f32>>,
    /// Dictionary replacements applied during the last dictation (for revert detection).
    pub last_applied_replacements: Vec<AppliedReplacement>,
    /// Foreground bundle ID of the last dictation.
    pub last_app_bundle: Option<String>,
    /// AI polish hunks awaiting post-paste non-revert confirmation.
    pub pending_ai_hunks: Vec<PendingAiHunk>,
    /// Monotonic counter incremented when a non-empty dictation finishes pasting.
    pub post_paste_ready_seq: u64,
    /// Optional UI event-loop waker invoked when worker updates shared state.
    ui_waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl SharedState {
    pub fn from_context(ctx: AppContext) -> Self {
        Self {
            settings: ctx.settings,
            dictionary: ctx.dictionary,
            glossary: ctx.glossary,
            status: String::from("starting"),
            stt: None,
            stt_path: None,
            stt_note: String::from("not loaded"),
            stt_warning: String::new(),
            stt_load_count: 0,
            last_stt: String::new(),
            last_final: String::new(),
            last_llm_note: None,
            utterance_count: 0,
            last_utterance_from_edit: false,
            paste_target: None,
            last_pcm_16k: None,
            last_applied_replacements: Vec::new(),
            last_app_bundle: None,
            pending_ai_hunks: Vec::new(),
            post_paste_ready_seq: 0,
            ui_waker: None,
        }
    }

    pub fn set_ui_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.ui_waker = Some(waker);
    }

    /// True while the resident STT is the dummy placeholder (no model file,
    /// or the selected model failed to load), so an empty result means
    /// "download a model" rather than "no speech".
    pub fn stt_is_placeholder(&self) -> bool {
        self.stt_note.starts_with("dummy")
    }

    /// A real (non-dummy) decoder is resident. Onboarding's model step is done
    /// only when this is true, not merely when a model file exists.
    pub fn model_ready(&self) -> bool {
        self.stt.is_some() && !self.stt_is_placeholder()
    }

    /// Drop a stale "no model" status once a real model is resident.
    pub fn clear_no_model_status(&mut self) {
        if self.status == NO_MODEL_STATUS && !self.stt_is_placeholder() {
            self.set_status("idle");
        }
    }

    pub fn current_stt_note(&self) -> String {
        self.stt
            .as_ref()
            .and_then(|s| s.device_note())
            .map(|note| format!("device: {note}"))
            .unwrap_or_else(|| self.stt_note.clone())
    }

    pub fn app_context(&self) -> AppContext {
        AppContext {
            settings: self.settings.clone(),
            dictionary: self.dictionary.clone(),
            glossary: self.glossary.clone(),
            paste_target: self.paste_target.clone(),
        }
    }

    pub fn set_status(&mut self, s: impl Into<String>) {
        self.status = s.into();
    }

    /// Last utterance only (session memory). `raw` is pre-LLM local text.
    pub fn set_last_utterance(
        &mut self,
        raw: impl Into<String>,
        final_text: impl Into<String>,
        note: Option<String>,
    ) {
        self.record_utterance(raw, final_text, note, false);
    }

    /// Speak-to-Edit landed. Same bookkeeping as dictation, flagged so the
    /// onboarding trial can tell an edit from a dictation.
    pub fn set_last_edit(
        &mut self,
        raw: impl Into<String>,
        final_text: impl Into<String>,
        note: Option<String>,
    ) {
        self.record_utterance(raw, final_text, note, true);
    }

    fn record_utterance(
        &mut self,
        raw: impl Into<String>,
        final_text: impl Into<String>,
        note: Option<String>,
        from_edit: bool,
    ) {
        self.utterance_count += 1;
        self.last_utterance_from_edit = from_edit;
        self.last_stt = raw.into();
        self.last_final = final_text.into();
        self.last_llm_note = note;
    }

    pub fn stt_load_count(&self) -> u32 {
        self.stt_load_count
    }

    pub fn cached_model_path(&self) -> Option<&PathBuf> {
        self.stt_path.as_ref()
    }

    /// A failed load also caches the requested path. Repairing that file must
    /// invalidate the placeholder or Whisper fallback even if the path is unchanged.
    pub(crate) fn needs_reload_after_download(&self, path: &Path) -> bool {
        self.settings
            .selected_whisper_model
            .as_deref()
            .map(Path::new)
            == Some(path)
            && (!self.model_ready()
                || !self.stt_warning.is_empty()
                || self
                    .stt
                    .as_ref()
                    .is_some_and(|stt| stt.using_fallback_model())
                || self.stt_path.as_deref() != Some(path))
    }

    /// Load whisper.cpp (or dummy) once. No-ops when the resolved path is unchanged.
    pub fn ensure_stt(&mut self) {
        let want = resolve_whisper_model(&self.settings);
        if self.stt.is_some() && self.stt_path == want {
            return;
        }
        self.load_stt(want);
    }

    pub fn force_reload_stt(&mut self) {
        self.stt = None;
        self.stt_path = None;
        self.ensure_stt();
    }

    fn load_stt(&mut self, want: Option<PathBuf>) {
        self.stt_load_count += 1;
        self.stt_warning.clear();
        let (backend, note) = match want.as_deref() {
            Some(path) => match open_stt(Some(path)) {
                Ok(boxed) => {
                    #[cfg(all(windows, feature = "windows-cohere"))]
                    if self
                        .settings
                        .selected_whisper_model
                        .as_deref()
                        .is_some_and(|name| {
                            lailaisay_stt::is_cohere_transcribe_gguf_model(Path::new(name))
                        })
                        && !lailaisay_stt::is_transcribe_cpp_model(path)
                    {
                        self.stt_warning =
                            "所選的 Cohere 模型遺失或不完整，已使用 Whisper 備援。請重新下載模型。"
                                .into();
                    }
                    tracing::info!(
                        path = %path.display(),
                        "STT resident — reused for every utterance until the selected model changes"
                    );
                    (Arc::from(boxed), format!("resident: {}", path.display()))
                }
                Err(e) => {
                    // Keep dictation working if a transcribe.cpp model fails to load.
                    let fallback = lailaisay_stt::is_transcribe_cpp_model(path)
                        .then(crate::models::whisper_fallback_model)
                        .flatten()
                        .and_then(|fb| open_stt(Some(&fb)).ok().map(|b| (b, fb)));
                    if let Some((boxed, fb)) = fallback {
                        let label = if lailaisay_core::paths::is_cohere_nano_q8(path) {
                            "Cohere Transcribe Nano Q8"
                        } else if lailaisay_stt::is_cohere_transcribe_gguf_model(path) {
                            "Cohere Transcribe"
                        } else if lailaisay_stt::is_breeze_asr_gguf_model(path) {
                            "Breeze-ASR-25"
                        } else {
                            "Qwen3-ASR"
                        };
                        tracing::warn!(path = %path.display(), "{label} failed ({e}); using Whisper {}", fb.display());
                        self.stt_warning = format!("{label} 無法載入，已改用 Whisper：{e}");
                        (Arc::from(boxed), format!("resident: {}", fb.display()))
                    } else {
                        tracing::warn!(
                            path = %path.display(),
                            "could not load model ({e}); dummy STT until a working model is selected"
                        );
                        (
                            dummy_backend(),
                            format!("dummy (failed to load {}: {e})", path.display()),
                        )
                    }
                }
            },
            None => {
                tracing::info!(
                    "STT dummy (no ggml/gguf selected); stays loaded until you pick a model"
                );
                (dummy_backend(), "dummy (no model file)".into())
            }
        };
        self.stt = Some(backend);
        self.stt_path = want;
        self.stt_note = note;
    }
}

/// Status shown when dictation ran without a usable speech model.
pub const NO_MODEL_STATUS: &str = "no model";

fn dummy_backend() -> Arc<dyn Transcriber> {
    Arc::from(
        open_backend(BackendKind::Dummy, None, None)
            .expect("dummy STT backend is always available"),
    )
}

pub fn notify_ui(shared: &Arc<Mutex<SharedState>>) {
    let waker = shared.lock().ok().and_then(|g| g.ui_waker.clone());
    if let Some(wake) = waker {
        wake();
    }
}

pub fn set_shared_status(shared: &Arc<Mutex<SharedState>>, s: &str) {
    let waker = if let Ok(mut g) = shared.lock() {
        g.set_status(s);
        g.ui_waker.clone()
    } else {
        None
    };
    eprintln!("[lailaisay-app] {s}");
    if let Some(wake) = waker {
        wake();
    }
}

pub fn spawn_worker(shared: Arc<Mutex<SharedState>>, rx: mpsc::Receiver<Work>) {
    thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");
        rt.block_on(async move {
            while let Ok(work) = rx.recv() {
                let kind = match &work {
                    Work::ReloadModel => "reload model",
                    Work::SpeakToEdit { .. } => "speak to edit",
                    Work::Transcribe(_) => "transcribe",
                };
                eprintln!("[lailaisay-app] worker starting: {kind}");
                match work {
                    Work::ReloadModel => {
                        if let Ok(mut g) = shared.lock() {
                            g.force_reload_stt();
                            g.clear_no_model_status();
                        }
                        notify_ui(&shared);
                    }
                    Work::SpeakToEdit { pcm, selected } => {
                        let (stt, ctx) = {
                            let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                            g.ensure_stt();
                            (g.stt.clone(), g.app_context())
                        };
                        let prompt = whisper_prompt(&ctx);
                        let user_prompt = {
                            let s = ctx.settings.voice_recognition_prompt.trim();
                            (!s.is_empty()).then_some(s)
                        };
                        let vocab = whisper_vocabulary(&ctx);
                        let lang = whisper_decode_language(&ctx.settings);
                        let instruction = if let Some(stt) = stt {
                            let opts = TranscribeOptions {
                                language: lang.as_deref(),
                                initial_prompt: prompt.as_deref(),
                                user_prompt,
                                vocabulary: &vocab,
                                allow_beam_rescore: false,
                            };
                            match stt.transcribe_pcm16k_with(&pcm, &opts) {
                                Ok(t) => t.text,
                                Err(e) => {
                                    tracing::error!("stt: {e}");
                                    set_shared_status(&shared, &format!("辨識失敗：{e}"));
                                    continue;
                                }
                            }
                        } else {
                            std::env::var("TOK_DUMMY_TRANSCRIPT").unwrap_or_default()
                        };
                        set_shared_status(&shared, "enhancing");
                        match run_edit_pipeline(&selected, &instruction, &ctx).await {
                            Ok((text, note)) => {
                                if let Ok(mut g) = shared.lock() {
                                    g.set_last_edit(
                                        instruction.clone(),
                                        text.clone(),
                                        note.clone(),
                                    );
                                }
                                if let Some(n) = note {
                                    set_shared_status(&shared, &n);
                                } else {
                                    set_shared_status(&shared, "replaced");
                                }
                                tracing::info!("speak-to-edit result: {text}");
                            }
                            Err(e) => {
                                tracing::error!("speak-to-edit: {e}");
                                set_shared_status(&shared, &format!("error: {e}"));
                            }
                        }
                    }
                    Work::Transcribe(pcm) => {
                        let job_started = std::time::Instant::now();
                        let (stt, ctx, no_model, load_ms) = {
                            let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                            let t = std::time::Instant::now();
                            g.ensure_stt();
                            let load_ms = t.elapsed().as_millis();
                            (g.stt.clone(), g.app_context(), g.stt_is_placeholder(), load_ms)
                        };
                        let prompt = whisper_prompt(&ctx);
                        let user_prompt = {
                            let s = ctx.settings.voice_recognition_prompt.trim();
                            (!s.is_empty()).then_some(s)
                        };
                        let vocab = whisper_vocabulary(&ctx);
                        let lang = whisper_decode_language(&ctx.settings);
                        let stats =
                            lailaisay_stt::pcm_stats(&pcm, lailaisay_stt::WHISPER_SAMPLE_RATE);
                        let stt_started = std::time::Instant::now();
                        let transcript = if let Some(stt) = stt {
                            let opts = TranscribeOptions {
                                language: lang.as_deref(),
                                initial_prompt: prompt.as_deref(),
                                user_prompt,
                                vocabulary: &vocab,
                                allow_beam_rescore: ctx.settings.enable_beam_rescore,
                            };
                            match stt.transcribe_pcm16k_with(&pcm, &opts) {
                                Ok(t) => t,
                                Err(e) => {
                                    tracing::error!("stt: {e}");
                                    set_shared_status(&shared, &format!("辨識失敗：{e}"));
                                    continue;
                                }
                            }
                        } else {
                            lailaisay_stt::Transcript::with_single_segment(
                                std::env::var("TOK_DUMMY_TRANSCRIPT").unwrap_or_default(),
                                None,
                            )
                        };
                        let stt_ms = stt_started.elapsed().as_millis();
                        let audio_s = pcm.len() as f64 / lailaisay_stt::WHISPER_SAMPLE_RATE as f64;
                        tracing::info!(
                            target: "timing",
                            audio_s = format_args!("{audio_s:.2}"),
                            model_load_ms = load_ms,
                            stt_ms,
                            rtf = format_args!("{:.2}", stt_ms as f64 / 1000.0 / audio_s.max(0.001)),
                            "[timing] stt"
                        );
                        if transcript.segments.len() >= 2 {
                            tracing::info!(
                                n = transcript.segments.len(),
                                "pause punctuation from STT segments"
                            );
                            for (i, seg) in transcript.segments.iter().enumerate() {
                                let cleaned = clean_whisper_tokens(&seg.text);
                                let gap = transcript
                                    .segments
                                    .get(i + 1)
                                    .map(|next| (next.start - seg.end).max(0.0));
                                tracing::info!(
                                    i,
                                    start = seg.start,
                                    end = seg.end,
                                    ?gap,
                                    raw = %seg.text,
                                    cleaned = %cleaned,
                                    "STT segment"
                                );
                            }
                        }
                        if lailaisay_core::unusable_whisper_reason(&transcript.text).is_none()
                            && !should_skip_llm(&transcript.text, ctx.settings.ai_enhancement_mode)
                        {
                            set_shared_status(&shared, "enhancing");
                        }
                        match run_text_pipeline(&transcript, &ctx, true).await {
                            Ok(out) => {
                                let text = out.polished.clone();
                                let note = out.note.clone();
                                let app_bundle = ctx
                                    .paste_target
                                    .as_ref()
                                    .map(|t| t.bundle_id.clone())
                                    .filter(|s| !s.is_empty());
                                let uncertain_spans = transcript.uncertain_spans();
                                let ai_hunks = build_pending_ai_hunks(
                                    &out.local,
                                    &out.polished,
                                    &uncertain_spans,
                                    transcript.min_prob(),
                                    app_bundle.as_deref(),
                                );
                                let now_unix = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0);
                                let defer_ai_for_observer = cfg!(all(
                                    target_os = "macos",
                                    not(feature = "appstore")
                                )) && ctx.settings.observe_post_paste_corrections
                                    && !text.trim().is_empty();

                                if let Ok(mut g) = shared.lock() {
                                    g.set_last_utterance(
                                        out.local.clone(),
                                        out.polished.clone(),
                                        out.note.clone(),
                                    );
                                    g.last_pcm_16k = if pcm.len() <= MAX_LAST_PCM_SAMPLES {
                                        Some(pcm)
                                    } else {
                                        None
                                    };
                                    g.last_applied_replacements = out.applied_replacements.clone();
                                    g.last_app_bundle = app_bundle.clone();

                                    let mut dict_dirty = false;
                                    for ar in &out.applied_replacements {
                                        g.dictionary.record_hit(
                                            ar.entry_id,
                                            app_bundle.as_deref(),
                                            now_unix,
                                        );
                                        dict_dirty = true;
                                    }

                                    if ctx.settings.auto_learn_from_corrections {
                                        if defer_ai_for_observer {
                                            g.pending_ai_hunks = ai_hunks;
                                        } else {
                                            g.pending_ai_hunks.clear();
                                            let stats = commit_ai_polish_hunks(
                                                &ai_hunks,
                                                &mut g.dictionary,
                                            );
                                            if stats.total() > 0 {
                                                dict_dirty = true;
                                            }
                                        }
                                    } else {
                                        g.pending_ai_hunks.clear();
                                    }
                                    if dict_dirty {
                                        let _ = g
                                            .dictionary
                                            .save_path(&lailaisay_core::custom_words_path());
                                    }
                                    if !text.trim().is_empty() {
                                        g.post_paste_ready_seq =
                                            g.post_paste_ready_seq.wrapping_add(1);
                                    }
                                }
                                tracing::info!("result: {text}");
                                tracing::info!(
                                    target: "timing",
                                    total_ms = job_started.elapsed().as_millis(),
                                    "[timing] job total (load+stt+pipeline)"
                                );
                                if text.trim().is_empty() && no_model {
                                    set_shared_status(&shared, NO_MODEL_STATUS);
                                } else if text.trim().is_empty() {
                                    set_shared_status(
                                        &shared,
                                        lailaisay_stt::empty_speech_status(&stats),
                                    );
                                } else if let Some(n) = &note {
                                    set_shared_status(&shared, n);
                                } else {
                                    set_shared_status(&shared, "idle");
                                }
                            }
                            Err(e) => {
                                tracing::error!("pipeline: {e}");
                                set_shared_status(&shared, &format!("error: {e}"));
                            }
                        }
                    }
                }
                eprintln!("[lailaisay-app] worker completed: {kind}");
                notify_ui(&shared);
            }
            eprintln!("[lailaisay-app] worker stopped: command channel closed");
        });
    });
}

/// Extract phonetic `AlignedHunk`s from `local -> polished` and pair each with
/// its minimum overlapping acoustic token probability from `uncertain_spans`.
pub fn build_pending_ai_hunks(
    local: &str,
    polished: &str,
    uncertain_spans: &[UncertainSpan],
    transcript_min_prob: Option<f32>,
    app_bundle: Option<&str>,
) -> Vec<PendingAiHunk> {
    if local.trim().is_empty() || polished.trim().is_empty() || local == polished {
        return Vec::new();
    }
    learnable_substitutions(local, polished)
        .into_iter()
        .map(|h| {
            let prob = lookup_hunk_min_prob(&h, uncertain_spans, transcript_min_prob);
            PendingAiHunk {
                original: h.original,
                corrected: h.corrected,
                stt_min_prob: prob,
                app_bundle: app_bundle.map(str::to_string),
            }
        })
        .collect()
}

fn lookup_hunk_min_prob(
    hunk: &AlignedHunk,
    spans: &[UncertainSpan],
    fallback_min: Option<f32>,
) -> Option<f32> {
    let mut best: Option<f32> = None;
    for sp in spans {
        let overlaps_text = !sp.text.is_empty()
            && (sp.text.contains(&hunk.original) || hunk.original.contains(sp.text.as_str()));
        let overlaps_range =
            sp.char_start < hunk.orig_char_range.end && hunk.orig_char_range.start < sp.char_end;
        if overlaps_text || overlaps_range {
            best = Some(match best {
                Some(cur) => cur.min(sp.min_prob),
                None => sp.min_prob,
            });
        }
    }
    best.or(fallback_min)
}

/// Commit verified (non-reverted) AI-polish hunks into `CorrectionStore` and
/// promote any records crossing Prompt/Replacement tiers into `dict`.
pub fn commit_ai_polish_hunks(
    hunks: &[PendingAiHunk],
    dict: &mut CustomWordDictionary,
) -> PromotionStats {
    if hunks.is_empty() {
        return PromotionStats::default();
    }
    let mut store = CorrectionStore::load_default();
    let mut recorded = false;
    for h in hunks {
        if store
            .record_evidence(EvidenceEvent {
                original: &h.original,
                corrected: &h.corrected,
                source: CorrectionSignalSource::AiPolishReference,
                stt_min_prob: h.stt_min_prob,
                app_bundle: h.app_bundle.as_deref(),
            })
            .is_some()
        {
            recorded = true;
        }
    }
    if !recorded {
        return PromotionStats::default();
    }
    let stats = store.promote_ready_tiered(dict);
    let _ = store.save_default();
    stats
}

/// Append a user-verified `(pcm_16k, reference)` sample into `personal_corpus/`
/// and prune the oldest clips if the manifest exceeds `max_clips`.
pub fn append_personal_corpus_entry(
    pcm_16k: &[f32],
    reference: &str,
    max_clips: u32,
    tags: &[&str],
) -> std::io::Result<PathBuf> {
    let clips_dir = personal_corpus_clips_dir();
    std::fs::create_dir_all(&clips_dir)?;
    let id = uuid::Uuid::new_v4().to_string();
    let rel_audio = format!("clips/{id}.wav");
    let wav_path = clips_dir.join(format!("{id}.wav"));
    write_pcm16_wav(&wav_path, pcm_16k, lailaisay_stt::WHISPER_SAMPLE_RATE)?;

    let case = BenchCase {
        id: id.clone(),
        audio_path: Some(rel_audio),
        raw_stt: None,
        segments: Vec::new(),
        app_bundle: None,
        cursor_context: None,
        expected_local: reference.trim().to_string(),
        expected_final: Some(reference.trim().to_string()),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
    };
    let manifest_path = personal_corpus_manifest_path();
    if let Some(parent) = manifest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut lines: Vec<String> = if manifest_path.exists() {
        std::fs::read_to_string(&manifest_path)?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    let line = serde_json::to_string(&case)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    lines.push(line);

    let cap = max_clips.max(1) as usize;
    if lines.len() > cap {
        let drop_n = lines.len() - cap;
        for old in lines.drain(..drop_n) {
            if let Ok(old_case) = serde_json::from_str::<BenchCase>(&old) {
                if let Some(rel) = old_case.audio_path {
                    if let Some(parent) = manifest_path.parent() {
                        let _ = std::fs::remove_file(parent.join(rel));
                    }
                }
            }
        }
    }
    let mut f = std::fs::File::create(&manifest_path)?;
    for l in &lines {
        writeln!(f, "{l}")?;
    }
    Ok(wav_path)
}

fn write_pcm16_wav(path: &std::path::Path, samples: &[f32], sample_rate: u32) -> std::io::Result<()> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * 2;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * i16::MAX as f32).round() as i16;
        buf.extend_from_slice(&q.to_le_bytes());
    }
    std::fs::write(path, buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lailaisay_core::LailaisaySettings;

    fn empty_ctx() -> AppContext {
        AppContext {
            settings: LailaisaySettings::default(),
            dictionary: CustomWordDictionary::default(),
            glossary: PhoneticGlossary::default(),
            paste_target: None,
        }
    }

    #[test]
    fn ensure_stt_is_cached_until_resolved_path_changes() {
        let dir = std::env::temp_dir().join(format!("lailaisay-stt-cache-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"x").unwrap();

        let mut st = SharedState::from_context(empty_ctx());
        st.settings.selected_whisper_model = Some(a.to_string_lossy().into());
        st.ensure_stt();
        assert_eq!(st.stt_load_count(), 1);
        assert_eq!(st.cached_model_path(), Some(&a));
        st.ensure_stt();
        assert_eq!(st.stt_load_count(), 1, "must not re-init on every call");

        st.settings.selected_whisper_model = Some(b.to_string_lossy().into());
        st.ensure_stt();
        assert_eq!(st.stt_load_count(), 2);
        assert_eq!(st.cached_model_path(), Some(&b));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nano_repair_reloads_only_the_selected_unavailable_model() {
        let mut state = SharedState::from_context(empty_ctx());
        let nano = Path::new(crate::models::COHERE_NANO_Q8.filename);
        let full = Path::new(crate::models::COHERE_Q8.filename);
        state.settings.selected_whisper_model = Some(nano.to_string_lossy().into_owned());
        state.stt = Some(dummy_backend());
        state.stt_note = "dummy (failed to load)".into();
        state.stt_path = Some(nano.into());
        assert!(state.needs_reload_after_download(nano));
        assert!(!state.needs_reload_after_download(full));
        state.stt_note = "resident: ggml-tiny.bin".into();
        state.stt_warning = "已改用 Whisper".into();
        assert!(state.needs_reload_after_download(nano));
        state.stt_warning.clear();
        state.stt_path = Some(full.into());
        assert!(state.needs_reload_after_download(nano));
        state.stt_path = Some(nano.into());
        assert!(!state.needs_reload_after_download(nano));
    }

    #[test]
    fn no_model_status_tracks_placeholder_stt() {
        let mut st = SharedState::from_context(empty_ctx());
        st.stt_note = "dummy (no model file)".into();
        assert!(st.stt_is_placeholder());
        st.set_status(NO_MODEL_STATUS);
        st.clear_no_model_status();
        assert_eq!(st.status, NO_MODEL_STATUS, "still no model → keep hint");

        st.stt_note = "resident: /tmp/ggml-small.bin".into();
        assert!(!st.stt_is_placeholder());
        st.clear_no_model_status();
        assert_eq!(st.status, "idle");

        st.set_status("copied");
        st.clear_no_model_status();
        assert_eq!(st.status, "copied", "only the no-model hint is cleared");
    }

    #[test]
    fn last_utterance_starts_empty_and_stores_raw_and_final() {
        let mut st = SharedState::from_context(empty_ctx());
        assert!(st.last_stt.is_empty());
        assert!(st.last_final.is_empty());
        assert!(st.last_llm_note.is_none());
        st.set_last_utterance(
            "我舉個例子，比方說，一看電影，二爬山。",
            "我舉個例子，比方說：\n一、看電影\n二、爬山。",
            Some("pasted".into()),
        );
        assert_eq!(st.last_stt, "我舉個例子，比方說，一看電影，二爬山。");
        assert_eq!(
            st.last_final,
            "我舉個例子，比方說：\n一、看電影\n二、爬山。"
        );
        assert_eq!(st.last_llm_note.as_deref(), Some("pasted"));
        assert_ne!(
            st.last_stt, st.last_final,
            "生稿 and 定稿 must stay distinct for side-by-side"
        );
    }

    #[test]
    fn utterance_count_ticks_and_dummy_model_is_not_ready() {
        let mut st = SharedState::from_context(empty_ctx());
        assert_eq!(st.utterance_count, 0);
        assert!(!st.model_ready(), "nothing loaded yet");
        st.set_last_utterance("a", "b", None);
        st.set_last_utterance("", "", None);
        assert_eq!(st.utterance_count, 2);
        assert!(!st.last_utterance_from_edit, "dictation is not an edit");
        st.set_last_edit("我選的字", "改寫後的字", None);
        assert_eq!(st.utterance_count, 3);
        assert!(
            st.last_utterance_from_edit,
            "Speak-to-Edit must be distinguishable for the onboarding trial"
        );
        st.set_last_utterance("再說一句", "再說一句。", None);
        assert!(!st.last_utterance_from_edit, "dictation clears the flag");

        // A resident decoder that is only the dummy placeholder is not ready.
        st.stt = Some(Arc::new(lailaisay_stt::dummy::DummyTranscriber::new(None)));
        st.stt_note = "dummy (no model file)".into();
        assert!(!st.model_ready(), "dummy must not satisfy onboarding");
        st.stt_note = "resident: /tmp/ggml-small.bin".into();
        assert!(st.model_ready());
    }
}
