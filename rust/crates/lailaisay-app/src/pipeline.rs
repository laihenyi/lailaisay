//! Same post-STT path as `lailaisay-cli`: local filters → optional LLM → paste/copy.

use std::path::{Path, PathBuf};

use anyhow::Result;
use lailaisay_core::{
    apply_post_llm_terms_traced, custom_words_path, phonetic_glossary_path, post_process,
    post_process_traced, settings_path, whisper_initial_prompt_with_budget, AiEnhancementMode,
    AppliedReplacement, CustomWordDictionary, LailaisaySettings, PhoneticGlossary,
    PostProcessOptions, UncertainSpan, VocabSelectionContext, WHISPER_PROMPT_MAX_TERMS,
    WHISPER_PROMPT_TOKEN_BUDGET,
};
#[cfg(not(feature = "appstore"))]
use lailaisay_core::{OutputStyle, POLISH_VOCAB_MAX_TERMS};
#[cfg(not(feature = "appstore"))]
use lailaisay_enhance::{enhance_edit, enhance_with_hints};
use lailaisay_paste::PasteTarget;
use lailaisay_stt::{open_auto, open_backend, BackendKind, Transcriber, Transcript};

pub struct AppContext {
    pub settings: LailaisaySettings,
    pub dictionary: CustomWordDictionary,
    pub glossary: PhoneticGlossary,
    /// Frontmost app at hotkey-down (restored before paste after a long LLM).
    pub paste_target: Option<PasteTarget>,
}

/// The Mac App Store build ships no LLM polish at all: dictation stays fully
/// local, so no user data is ever sent to a third-party AI service. Enforced
/// on every launch so a settings file carried over from another distribution
/// cannot enable it. Developer ID / Windows builds are unchanged.
pub fn apply_distribution_defaults(settings: &mut LailaisaySettings) {
    if lailaisay_paste::is_app_store_build() {
        settings.ai_enhancement_mode = lailaisay_core::AiEnhancementMode::Off;
        settings.observe_post_paste_corrections = false;
    }
}

/// Load settings + bundled dictionaries. A missing file uses defaults.
/// A corrupt settings file is warned and replaced with defaults so `--once`
/// still works on a first-time machine.
pub fn load_app_context() -> Result<AppContext> {
    let migrated = lailaisay_core::migrate_legacy_macos_models();
    if migrated > 0 {
        eprintln!(
            "[lailaisay-app] copied {migrated} ggml/gguf file(s) from ~/Library/Application Support/{} to {}/",
            lailaisay_core::LEGACY_MACOS_SUPPORT_NAME,
            lailaisay_core::MACOS_BUNDLE_ID
        );
    }
    let path = settings_path();
    if path.exists() {
        if let Err(e) = LailaisaySettings::load_path(&path) {
            tracing::warn!(
                path = %path.display(),
                "settings unreadable ({e}); using defaults"
            );
        }
    }
    // Existing file → onboarding complete so minimize-to-tray is honored.
    // Missing / unreadable file stays first-run (Settings opens once).
    let mut settings = LailaisaySettings::for_launch(&path);
    apply_distribution_defaults(&mut settings);
    if let Some((old, next)) = settings.apply_whisper_model_remap() {
        let reason = if old.contains(lailaisay_core::LEGACY_MACOS_SUPPORT_NAME) {
            lailaisay_core::LEGACY_MACOS_SUPPORT_NAME
        } else {
            "MacWhisper small/tiny"
        };
        eprintln!(
            "[lailaisay-app] selectedWhisperModel still pointed at {reason} ({old}) — using {next}"
        );
        if path.exists() {
            if let Err(e) = settings.save_path(&path) {
                tracing::warn!(
                    path = %path.display(),
                    "could not persist remapped selectedWhisperModel ({e})"
                );
            }
        }
    }
    let dictionary = load_dictionary()?;
    let glossary = load_glossary()?;
    Ok(AppContext {
        settings,
        dictionary,
        glossary,
        paste_target: None,
    })
}

/// `--once` first smoke: never call Ollama/Groq unless the user passed `--enhance`.
pub fn disable_llm_for_once(ctx: &mut AppContext) {
    ctx.settings.ai_enhancement_mode = AiEnhancementMode::Off;
}

/// Resolve the checked-in fixture from the crate, `rust/`, or any parent cwd.
pub fn find_sample_wav() -> Option<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let from_crate = manifest.join("../../fixtures/sample.wav");
    if from_crate.exists() {
        return Some(from_crate);
    }
    let mut dir = std::env::current_dir().ok()?;
    for _ in 0..10 {
        for rel in ["fixtures/sample.wav", "rust/fixtures/sample.wav"] {
            let p = dir.join(rel);
            if p.exists() {
                return Some(p);
            }
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

pub fn open_backend_kind(
    kind: BackendKind,
    model: Option<&Path>,
    sidecar: Option<&Path>,
) -> Result<Box<dyn Transcriber>> {
    Ok(open_backend(kind, model, sidecar)?)
}

/// Default dictionaries compiled into the binary. The packaged app has no
/// repository checkout next to it, and the App Store sandbox returns EPERM
/// (not NotFound) for a repo path that happens to exist on the build machine.
const DEFAULT_CUSTOM_WORDS_JSON: &[u8] = include_bytes!("../../../data/DefaultCustomWords.json");
const DEFAULT_PHONETIC_GLOSSARY_JSON: &[u8] =
    include_bytes!("../../../data/DefaultPhoneticGlossary.json");

fn load_dictionary() -> Result<CustomWordDictionary> {
    let path = custom_words_path();
    if path.exists() {
        return Ok(CustomWordDictionary::load_path(&path)?);
    }
    Ok(CustomWordDictionary::from_json_bytes(
        DEFAULT_CUSTOM_WORDS_JSON,
    )?)
}

fn load_glossary() -> Result<PhoneticGlossary> {
    let path = phonetic_glossary_path();
    if path.exists() {
        return Ok(PhoneticGlossary::load_path(&path)?);
    }
    Ok(PhoneticGlossary::from_json_bytes(
        DEFAULT_PHONETIC_GLOSSARY_JSON,
    )?)
}

fn vocab_context(ctx: &AppContext) -> VocabSelectionContext<'_> {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    VocabSelectionContext {
        app_bundle: ctx
            .paste_target
            .as_ref()
            .map(|t| t.bundle_id.as_str())
            .filter(|s| !s.is_empty()),
        cursor_context: None,
        now_unix,
    }
}

pub fn whisper_prompt(ctx: &AppContext) -> Option<String> {
    let vctx = vocab_context(ctx);
    whisper_initial_prompt_with_budget(&ctx.settings, &ctx.dictionary, &vctx)
}

/// Top-K canonical dictionary terms for STT backends supporting vocabulary hints (e.g. Qwen3-ASR).
pub fn whisper_vocabulary(ctx: &AppContext) -> Vec<String> {
    let vctx = vocab_context(ctx);
    ctx.dictionary.top_k_terms(
        &vctx,
        WHISPER_PROMPT_MAX_TERMS,
        Some(WHISPER_PROMPT_TOKEN_BUDGET),
    )
}

pub fn open_stt(model: Option<&std::path::Path>) -> Result<Box<dyn Transcriber>> {
    open_auto_stt(model, None)
}

/// The tray and the packaged --once smoke test must take the same Windows route.
/// Keep the user's preferred path unchanged when a backup is needed.
pub fn open_auto_stt(model: Option<&Path>, sidecar: Option<&Path>) -> Result<Box<dyn Transcriber>> {
    #[cfg(all(windows, feature = "windows-cohere"))]
    {
        let from_env = std::env::var_os("TOK_WHISPER_MODEL").map(PathBuf::from);
        use lailaisay_stt::process_whisper::ProcessTranscriber;
        if let Some(path) = model.or(from_env.as_deref()) {
            let bundled = crate::models::bundled_whisper_model();
            if lailaisay_stt::is_cohere_transcribe_gguf_model(path) {
                let backups: Vec<_> = crate::models::whisper_fallback_model()
                    .into_iter()
                    .chain(bundled)
                    .collect();
                return Ok(Box::new(ProcessTranscriber::load_cohere(path, &backups)?));
            }
            if path.is_file() && !lailaisay_stt::is_transcribe_cpp_model(path) {
                return Ok(Box::new(ProcessTranscriber::load_whisper(
                    path,
                    bundled.as_deref(),
                )?));
            }
        }
    }
    Ok(open_auto(model, sidecar)?)
}

/// Dictate pipeline result. `local` is the pre-LLM body shown as 辨識生稿.
#[derive(Debug, Clone)]
pub struct TextPipelineOutcome {
    /// STT + local filters (fillers, glossary, pause punctuation). Never pasted.
    pub local: String,
    /// Polished (or local fallback) body that is pasted / copied.
    pub polished: String,
    pub note: Option<String>,
    /// Dictionary replacements that fired during this utterance (for hit tracking & revert checks).
    pub applied_replacements: Vec<AppliedReplacement>,
}

#[cfg(not(feature = "appstore"))]
async fn run_dictate_enhancement(
    local: &str,
    ctx: &AppContext,
    app_bundle: Option<&str>,
    uncertain_spans: &[UncertainSpan],
) -> lailaisay_enhance::EnhanceOutcome {
    let vocab = ctx
        .dictionary
        .select_polish_vocabulary(app_bundle, None, POLISH_VOCAB_MAX_TERMS);
    enhance_with_hints(
        local,
        &ctx.settings,
        OutputStyle::General,
        vocab.as_deref(),
        uncertain_spans,
    )
    .await
    .unwrap_or_else(|e| {
        tracing::warn!("enhancement skipped: {e}");
        lailaisay_enhance::EnhanceOutcome {
            text: local.to_string(),
            note: Some(e.to_string()),
        }
    })
}

#[cfg(feature = "appstore")]
async fn run_dictate_enhancement(
    local: &str,
    _ctx: &AppContext,
    _app_bundle: Option<&str>,
    _uncertain_spans: &[UncertainSpan],
) -> lailaisay_enhance::EnhanceOutcome {
    let (text, _) = lailaisay_core::apply_spoken_translate_command(local);
    lailaisay_enhance::EnhanceOutcome { text, note: None }
}

#[cfg(not(feature = "appstore"))]
async fn run_edit_enhancement(
    selected: &str,
    instruction: &str,
    settings: &LailaisaySettings,
) -> lailaisay_enhance::EnhanceOutcome {
    enhance_edit(selected, instruction, settings)
        .await
        .unwrap_or_else(|e| lailaisay_enhance::EnhanceOutcome {
            text: selected.to_string(),
            note: Some(e.to_string()),
        })
}

#[cfg(feature = "appstore")]
async fn run_edit_enhancement(
    selected: &str,
    _instruction: &str,
    _settings: &LailaisaySettings,
) -> lailaisay_enhance::EnhanceOutcome {
    lailaisay_enhance::EnhanceOutcome {
        text: selected.to_string(),
        note: Some("App Store 版不支援選取改寫".into()),
    }
}

pub async fn run_text_pipeline(
    transcript: &Transcript,
    ctx: &AppContext,
    paste: bool,
) -> Result<TextPipelineOutcome> {
    let t_local = std::time::Instant::now();
    let app_bundle = ctx
        .paste_target
        .as_ref()
        .map(|t| t.bundle_id.as_str())
        .filter(|s| !s.is_empty());
    let (local, mut applied_replacements) = post_process_traced(
        &transcript.text,
        PostProcessOptions {
            settings: &ctx.settings,
            dictionary: &ctx.dictionary,
            glossary: &ctx.glossary,
            segments: transcript.post_process_segments(),
        },
        app_bundle,
    );
    tracing::info!(?local, "local pipeline");
    let local_ms = t_local.elapsed().as_millis();

    let t_enhance = std::time::Instant::now();
    let uncertain_spans = transcript.uncertain_spans();
    let outcome = run_dictate_enhancement(&local, ctx, app_bundle, &uncertain_spans).await;
    if let Some(note) = &outcome.note {
        tracing::warn!("{note}");
    }

    let enhance_ms = t_enhance.elapsed().as_millis();

    // Post-LLM local term correction (dictionary + glossary), then numeral norms.
    // Proper nouns the model rewrote are restored; 國字 numerals become Arabic.
    let (polished, post_applied) =
        apply_post_llm_terms_traced(&outcome.text, &ctx.dictionary, &ctx.glossary);
    for ar in post_applied {
        if !applied_replacements
            .iter()
            .any(|existing| existing.entry_id == ar.entry_id)
        {
            applied_replacements.push(ar);
        }
    }
    let mut note = outcome.note;
    if polished.trim().is_empty() {
        let lang = lailaisay_core::whisper_decode_language(&ctx.settings);
        let prompt = whisper_prompt(ctx);
        if let Some(line) = lailaisay_core::format_unusable_whisper_log(
            &transcript.text,
            lang.as_deref(),
            prompt.as_deref().map(|s| s.chars().count()).unwrap_or(0),
        ) {
            eprintln!("{line}");
            tracing::warn!("{line}");
        }
        if paste {
            eprintln!("[lailaisay-app] empty transcript — skip paste/clipboard");
        }
        if paste && note.is_none() {
            note = Some("no speech".into());
        }
    }
    let t_paste = std::time::Instant::now();
    let did_paste = paste && !polished.trim().is_empty();
    if paste && !polished.trim().is_empty() {
        match lailaisay_paste::paste_text_to(&polished, &ctx.settings, ctx.paste_target.as_ref()) {
            Ok(()) => {
                tracing::info!(
                    target = %ctx
                        .paste_target
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "frontmost".into()),
                    "pasted"
                );
                note = Some(success_status("pasted", note));
            }
            Err(lailaisay_paste::PasteError::CopyOnlyFallback(host))
                if lailaisay_paste::is_app_store_build() =>
            {
                tracing::info!(host, "copied to clipboard (sandbox build)");
                eprintln!("[lailaisay-app] copied to clipboard — press Cmd+V in the target app.");
                note = Some(success_status("copied", note));
            }
            Err(e) => {
                tracing::warn!("paste failed (clipboard still holds text): {e}");
                eprintln!(
                    "[lailaisay-app] PASTE FAILED — transcription is on the clipboard. Cmd+V in the target app."
                );
                let fail = format!("paste failed — clipboard has text ({e})");
                note = Some(match note {
                    Some(n) => format!("{n}; {fail}"),
                    None => fail,
                });
            }
        }
    }
    tracing::info!(
        target: "timing",
        local_ms,
        enhance_ms,
        paste_ms = if did_paste { t_paste.elapsed().as_millis() } else { 0 },
        "[timing] pipeline"
    );
    Ok(TextPipelineOutcome {
        local,
        polished,
        note,
        applied_replacements,
    })
}

/// Status after a successful paste / copy. The text reached the user, so the
/// success word leads and wins in `status_appearance`; an enhancement note
/// (e.g. "Ollama unavailable — local filters only") is kept as a suffix
/// instead of turning a working dictation into a red 錯誤.
fn success_status(success: &str, note: Option<String>) -> String {
    match note {
        Some(n) if !n.trim().is_empty() => format!("{success}; {n}"),
        _ => success.to_string(),
    }
}

/// Speak-to-Edit: STT instruction + selected text → LLM rewrite → replace selection.
pub async fn run_edit_pipeline(
    selected: &str,
    instruction: &str,
    ctx: &AppContext,
) -> Result<(String, Option<String>)> {
    let instruction = post_process(
        instruction,
        PostProcessOptions {
            settings: &ctx.settings,
            dictionary: &ctx.dictionary,
            glossary: &ctx.glossary,
            segments: None,
        },
    );
    if selected.trim().is_empty() {
        return Ok((String::new(), Some("Speak to Edit: no selection".into())));
    }
    if instruction.trim().is_empty() {
        return Ok((String::new(), Some("no speech".into())));
    }
    let outcome = run_edit_enhancement(selected, &instruction, &ctx.settings).await;
    match lailaisay_paste::replace_selected_text_to(
        &outcome.text,
        &ctx.settings,
        ctx.paste_target.as_ref(),
    ) {
        Ok(()) => tracing::info!("replaced selection"),
        Err(e) => tracing::warn!("replace selection: {e}"),
    }
    Ok((outcome.text, outcome.note))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lailaisay_core::TranscriptionSegment;

    #[test]
    fn finds_checked_in_sample_wav() {
        let wav = find_sample_wav().expect("fixtures/sample.wav in the repo");
        assert!(wav.ends_with("sample.wav"), "{}", wav.display());
        let side = wav.with_file_name("sample.transcript.txt");
        assert!(side.exists(), "dummy sidecar missing: {}", side.display());
    }

    #[test]
    fn distribution_defaults_gate_appstore_features() {
        let mut s = LailaisaySettings::default();
        s.ai_enhancement_mode = AiEnhancementMode::Smart;
        s.observe_post_paste_corrections = true;
        apply_distribution_defaults(&mut s);
        if lailaisay_paste::is_app_store_build() {
            assert_eq!(s.ai_enhancement_mode, AiEnhancementMode::Off);
            assert!(!s.observe_post_paste_corrections);
        } else {
            assert_eq!(s.ai_enhancement_mode, AiEnhancementMode::Smart);
            assert!(s.observe_post_paste_corrections);
        }
    }

    fn test_ctx() -> AppContext {
        let mut settings = LailaisaySettings::default();
        settings.ai_enhancement_mode = AiEnhancementMode::Off;
        AppContext {
            settings,
            dictionary: CustomWordDictionary::default(),
            glossary: PhoneticGlossary::default(),
            paste_target: None,
        }
    }

    #[tokio::test]
    async fn once_pipeline_filters_sample() {
        let ctx = test_ctx();
        let out = run_text_pipeline(
            &Transcript::plain("嗯，那個，我們去台北 不是 去台南。Thank you.", None),
            &ctx,
            false,
        )
        .await
        .unwrap()
        .polished;
        assert!(!out.contains("嗯"), "{out}");
        assert!(!out.to_lowercase().contains("thank you"), "{out}");
    }

    #[tokio::test]
    async fn multi_segment_inserts_pause_punctuation() {
        let ctx = test_ctx();
        let transcript = Transcript {
            text: "今天天氣很好我們出去玩吧".into(),
            language: Some("zh".into()),
            segments: vec![
                TranscriptionSegment::new("今天天氣很好", 0.0, 1.5),
                TranscriptionSegment::new("我們出去玩吧", 2.5, 4.0),
            ],
        };
        let out = run_text_pipeline(&transcript, &ctx, false)
            .await
            .unwrap()
            .polished;
        assert!(
            out.contains('。') || out.contains('，'),
            "expected pause punctuation from 2 segments: {out}"
        );
        assert!(out.contains("今天天氣很好"), "{out}");
    }

    #[tokio::test]
    async fn timestamp_junk_in_segments_does_not_survive() {
        let ctx = test_ctx();
        let transcript = Transcript {
            text: "今天天氣很好<|1.00|><|0.00|>很適合出去走一走".into(),
            language: Some("zh".into()),
            segments: vec![
                TranscriptionSegment::new("今天天氣很好<|1.00|>", 0.0, 1.5),
                TranscriptionSegment::new("<|0.00|>", 1.55, 1.6),
                TranscriptionSegment::new("很適合出去走一走", 2.5, 4.0),
            ],
        };
        let out = run_text_pipeline(&transcript, &ctx, false)
            .await
            .unwrap()
            .polished;
        assert!(!out.contains('１'), "{out}");
        assert!(
            out.contains('，') || out.contains('。'),
            "expected pause punctuation: {out}"
        );
    }

    #[tokio::test]
    async fn numeric_variants_survive_complete_local_pipeline() {
        let ctx = test_ctx();
        for (number, expected_digits) in [
            ("１", "1"),
            ("1.28", "128"),
            ("0.00", "000"),
            ("123", "123"),
            ("１、２、３、４", "1234"),
        ] {
            let transcript = Transcript {
                text: number.into(),
                language: Some("zh".into()),
                segments: vec![TranscriptionSegment::new(number, 0.0, 1.0)],
            };
            let out = run_text_pipeline(&transcript, &ctx, false).await.unwrap();
            assert!(!out.polished.is_empty(), "number was removed: {number}");
            let actual: String = out
                .polished
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect();
            assert_eq!(actual, expected_digits, "{number}: {}", out.polished);
        }
    }

    #[tokio::test]
    async fn spoken_digit_segments_reach_clipboard() {
        let ctx = test_ctx();
        let transcript = Transcript {
            text: "1 2 3 4 5 6".into(),
            language: Some("zh".into()),
            segments: vec![
                TranscriptionSegment::new("1", 0.0, 0.15),
                TranscriptionSegment::new("2", 0.2, 0.35),
                TranscriptionSegment::new("3", 0.4, 0.55),
                TranscriptionSegment::new("4", 0.6, 0.75),
                TranscriptionSegment::new("5", 0.8, 0.95),
                TranscriptionSegment::new("6", 1.0, 1.15),
            ],
        };
        let out = run_text_pipeline(&transcript, &ctx, false)
            .await
            .unwrap()
            .polished;
        assert!(
            !out.is_empty() && out.contains('1') && out.contains('6'),
            "spoken digit list must not be dropped as timestamp junk: {out:?}"
        );
    }

    #[tokio::test]
    async fn standalone_number_sequences_reach_local_draft() {
        let ctx = test_ctx();
        for (raw, expected) in [
            ("1,2,3,4,5,6,7", "1,2,3,4,5,6,7"),
            ("一二三四五六七", "1234567"),
            ("一、二、三", "1、2、3"),
            ("一、三、五、七、九", "1、3、5、7、9"),
            ("one, two, three", "one, two, three"),
        ] {
            let out = run_text_pipeline(&Transcript::plain(raw, Some("zh".into())), &ctx, false)
                .await
                .unwrap();
            assert_eq!(
                out.local, expected,
                "local 辨識生稿 for {raw}: {:?}",
                out.local
            );
            assert_eq!(
                out.polished, expected,
                "paste body for {raw}: {:?}",
                out.polished
            );
            assert!(!out.polished.is_empty(), "{raw}");
        }
        let mixed = run_text_pipeline(
            &Transcript::plain("今天開會討論1,2,3,4,5,6,7", Some("zh".into())),
            &ctx,
            false,
        )
        .await
        .unwrap();
        assert!(
            mixed.local.contains("今天開會") && mixed.local.contains("7"),
            "{}",
            mixed.local
        );
        let prose = run_text_pipeline(
            &Transcript::plain("今天天氣一五八", Some("zh".into())),
            &ctx,
            false,
        )
        .await
        .unwrap();
        assert!(prose.local.contains("今天天氣一五八"), "{}", prose.local);
        for idiom in ["一模一樣", "三心二意", "萬一"] {
            let out = run_text_pipeline(&Transcript::plain(idiom, Some("zh".into())), &ctx, false)
                .await
                .unwrap();
            assert!(
                out.local.contains(idiom),
                "idiom {idiom} was rewritten: {}",
                out.local
            );
        }
        let spoken = run_text_pipeline(
            &Transcript::plain("預算大概三千六塊", Some("zh".into())),
            &ctx,
            false,
        )
        .await
        .unwrap();
        assert_eq!(spoken.local, "預算大概3600塊");
        assert_eq!(spoken.polished, "預算大概3600塊");
        let range = run_text_pipeline(
            &Transcript::plain("兩到三次", Some("zh".into())),
            &ctx,
            false,
        )
        .await
        .unwrap();
        assert_eq!(range.local, "2到3次");
        let cc = run_text_pipeline(&Transcript::plain("(CC)", Some("zh".into())), &ctx, false)
            .await
            .unwrap();
        assert!(cc.local.is_empty(), "{}", cc.local);
    }

    #[tokio::test]
    async fn dummy_sidecar_single_segment_still_filters_sample() {
        let wav = find_sample_wav().expect("fixtures/sample.wav in the repo");
        let stt = open_backend(BackendKind::Dummy, None, wav.parent()).expect("dummy backend");
        let transcript = stt.transcribe_wav(&wav, Some("zh"), None).expect("sidecar");
        assert_eq!(transcript.segments.len(), 1);
        let ctx = test_ctx();
        let out = run_text_pipeline(&transcript, &ctx, false)
            .await
            .unwrap()
            .polished;
        assert!(
            out == "去台南。" || out == "去臺南。",
            "dummy sidecar + single segment must match --once: {out:?}"
        );
    }

    #[test]
    fn embedded_default_dictionaries_parse() {
        let dict = CustomWordDictionary::from_json_bytes(DEFAULT_CUSTOM_WORDS_JSON).unwrap();
        assert!(!dict.entries.is_empty());
        let glossary = PhoneticGlossary::from_json_bytes(DEFAULT_PHONETIC_GLOSSARY_JSON).unwrap();
        assert!(!glossary.is_empty());
    }

    #[tokio::test]
    async fn speak_to_edit_empty_selection_is_noop() {
        let ctx = test_ctx();
        let (text, note) = run_edit_pipeline("", "make shorter", &ctx).await.unwrap();
        assert!(text.is_empty(), "{text}");
        assert!(note.unwrap().contains("no selection"));
    }

    #[tokio::test]
    async fn empty_transcript_does_not_paste() {
        let ctx = test_ctx();
        let out = run_text_pipeline(&Transcript::plain("", None), &ctx, true)
            .await
            .unwrap();
        let text = out.polished;
        let note = out.note;
        assert!(text.is_empty(), "{text:?}");
        let note = note.expect("empty STT should set a status, not a successful paste");
        assert!(
            note.contains("no speech"),
            "must not report pasted/clipboard for 0 chars: {note}"
        );
        assert!(!note.to_ascii_lowercase().contains("pasted"), "{note}");
        assert!(!note.to_ascii_lowercase().contains("clipboard"), "{note}");
    }

    #[test]
    fn default_settings_pin_whisper_language_and_dummy_records_it() {
        let ctx = test_ctx();
        let lang = lailaisay_core::whisper_decode_language(&ctx.settings);
        assert_eq!(lang.as_deref(), Some("zh"));
        let prompt = whisper_prompt(&ctx).expect("default zh sends a digit-biasing prompt");
        assert!(
            prompt.contains("一二三") && prompt.contains('1'),
            "{prompt}"
        );
        let arabic_at = prompt.find("1 2 3").expect("arabic in whisper prompt");
        let chinese_at = prompt.find("一二三").expect("chinese in whisper prompt");
        assert!(arabic_at < chinese_at, "{prompt}");
        let stt = open_backend(BackendKind::Dummy, None, None).expect("dummy");
        let t = stt
            .transcribe_pcm16k(&[0.0; 800], lang.as_deref(), Some(prompt.as_str()))
            .unwrap();
        assert_eq!(t.language.as_deref(), Some("zh"));
    }

    #[tokio::test]
    async fn off_pipeline_strips_spoken_translate_command() {
        let ctx = test_ctx();
        let out = run_text_pipeline(
            &Transcript::plain("今天天氣很好，用英文", None),
            &ctx,
            false,
        )
        .await
        .unwrap()
        .polished;
        assert!(!out.contains("用英文"), "{out}");
        assert!(out.contains("天氣很好"), "{out}");
    }

    #[tokio::test]
    async fn off_pipeline_leaves_negated_translate_command() {
        let ctx = test_ctx();
        let out = run_text_pipeline(
            &Transcript::plain("這段話不要翻譯成英文", None),
            &ctx,
            false,
        )
        .await
        .unwrap()
        .polished;
        assert!(out.contains("不要翻譯成英文"), "{out}");
    }

    #[tokio::test]
    async fn speak_to_edit_empty_instruction_skips_replace() {
        let ctx = test_ctx();
        let (text, note) = run_edit_pipeline("selected text", "", &ctx).await.unwrap();
        assert!(text.is_empty(), "{text}");
        assert_eq!(note.as_deref(), Some("no speech"));
    }

    #[tokio::test]
    async fn pipeline_exposes_local_pre_llm_and_final() {
        let ctx = test_ctx();
        let out = run_text_pipeline(
            &Transcript::plain("嗯，那個，我們去台北 不是 去台南。Thank you.", None),
            &ctx,
            false,
        )
        .await
        .unwrap();
        assert!(
            !out.local.contains("嗯") && !out.local.to_lowercase().contains("thank you"),
            "local must be STT + filters, not raw Whisper: {}",
            out.local
        );
        assert_eq!(
            out.polished, out.local,
            "LLM Off: 定稿 equals 生稿 (local fallback)"
        );
        assert!(
            out.local.contains("台南") || out.local.contains("臺南"),
            "{}",
            out.local
        );
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn success_status_keeps_note_as_suffix() {
        assert_eq!(success_status("copied", None), "copied");
        assert_eq!(success_status("pasted", Some(" ".into())), "pasted");
        assert_eq!(
            success_status(
                "copied",
                Some("Ollama unavailable — local filters only".into())
            ),
            "copied; Ollama unavailable — local filters only"
        );
    }

    #[test]
    fn distribution_defaults_turn_polish_off_only_for_app_store() {
        // Even a settings file that asked for polish must stay local in the
        // App Store build.
        let mut s = LailaisaySettings::default();
        s.ai_enhancement_mode = lailaisay_core::AiEnhancementMode::Smart;
        apply_distribution_defaults(&mut s);
        if lailaisay_paste::is_app_store_build() {
            assert_eq!(
                s.ai_enhancement_mode,
                lailaisay_core::AiEnhancementMode::Off
            );
        } else {
            assert_eq!(
                s.ai_enhancement_mode,
                lailaisay_core::AiEnhancementMode::Smart
            );
        }
    }
}
