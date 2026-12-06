//! Core lailaisay pipeline: settings, hotkey state machine, and post-STT text work.
//!
//! This crate is pure Rust and is the part that `cargo test` must always cover.

pub mod chinese;
pub mod corrections;
pub mod custom_words;
pub mod diff_align;
pub mod dojo;
pub mod error;
pub mod eval;
pub mod hallucination;
pub mod hotkey;
pub mod mishearing;
pub mod output_language_command;
pub mod paths;
pub mod phonetic;
pub mod pipeline;
pub mod punctuation;
pub mod settings;
pub mod text;
pub mod tokens;

pub use chinese::{contains_chinese, is_chinese_character, to_traditional};
pub use corrections::{
    infer_substitution, learnable_substitution, learnable_substitutions, CorrectionRecord,
    CorrectionSignalSource, CorrectionStore, EvidenceEvent, PromotionStats, PromotionTier,
    SuppressedPair, AI_POLISH_LOW_CONF_THRESHOLD, LEARNING_THRESHOLD, PROMPT_PROMOTION_THRESHOLD,
    REPLACEMENT_PROMOTION_THRESHOLD,
};
pub use custom_words::{
    estimate_whisper_tokens, is_unsafe_digit_list_to_punctuation, AppliedReplacement,
    CustomWordDictionary, CustomWordEntry, DictionaryMergeStats, EntrySource, EntryType,
    VocabSelectionContext, POLISH_VOCAB_MAX_TERMS, WHISPER_PROMPT_MAX_TERMS,
    WHISPER_PROMPT_TOKEN_BUDGET,
};
pub use diff_align::{extract_aligned_hunks, AlignedHunk};
pub use dojo::{generate_dojo_prompts, DojoCategory, DojoPrompt};
pub use error::LailaisayError;
pub use eval::{
    aggregate_report, check_regression, evaluate_sample, evaluate_sample_against,
    load_bench_manifest, parse_bench_manifest, tokenize_mixed, BenchCase, BenchSegment,
    ConfusionPair, EditCounts, EvalNormalizeOptions, EvalReport, EvalToken, LatencySummary,
    RegressionResult, SampleEval, SampleTiming, TagMetrics,
};
pub use hallucination::{
    format_unusable_whisper_log, is_dictionary_dump, is_likely_hallucination, strip_prompt_echo,
    unusable_whisper_reason,
};
pub use hotkey::{
    HotKey, HotKeyOutput, HotKeyProcessor, HotKeyState, Key, KeyEvent, Modifier, Modifiers,
};
pub use mishearing::is_likely_mishearing;
pub use output_language_command::{
    apply_spoken_translate_command, detect_output_language_command, CommandPosition, LanguageCue,
    SpokenTranslateCommand, LANGUAGE_CUES,
};
pub use paths::{
    copy_ggml_if_dest_empty, correction_history_path, custom_words_path,
    migrate_legacy_macos_models, models_dir, personal_corpus_clips_dir, personal_corpus_dir,
    personal_corpus_manifest_path, phonetic_glossary_path, remapped_legacy_whisper_model,
    remapped_macwhisper_weak_model, remapped_selected_whisper_model, settings_path,
    windows_app_data_dir_from, LEGACY_MACOS_SUPPORT_NAME, MACOS_BUNDLE_ID, WINDOWS_APP_DIR,
};
pub use phonetic::{
    char_phonetic_distance, coarse_fuzzy_syllable, syllable_phonetic_distance,
    zh_tw_pinyin_readings, PhoneticGlossary, PhoneticMatcher, PhoneticUnit, TermOrigin,
    HIGH_CONFIDENCE_THRESHOLD, LOW_CONFIDENCE_THRESHOLD,
};
pub use pipeline::{
    apply_post_llm_terms, apply_post_llm_terms_traced, assemble_dictate_user_message,
    assemble_dictate_user_message_ex, build_ask_prompt, build_edit_prompt,
    build_enhancement_prompt, build_enhancement_prompt_ex, effective_output_language,
    llm_rejected_as_translation, needs_mixed_language_preserve, polish_few_shot_enabled,
    post_process, post_process_traced, post_process_with_context, prepare_dictate_text,
    should_skip_llm, should_translate_output, structure_spoken_lists, whisper_decode_language,
    whisper_initial_prompt, whisper_initial_prompt_with_budget, EnhancementPromptOptions,
    PostProcessOptions, LANGUAGE_LOCK_SUFFIX, LLM_MIN_CHARS, MIXED_LANGUAGE_PRESERVE,
    POLISH_FEWSHOT_ZH, RAW_TRANSCRIPT_CLOSE, RAW_TRANSCRIPT_OPEN, RAW_TRANSCRIPT_PREAMBLE,
    WHISPER_EN_DIGIT_PROMPT, WHISPER_ZH_DIGIT_PROMPT,
};
pub use punctuation::{
    punctuated_text, sanitize_transcription_segments, TranscriptionSegment, UncertainSpan,
    UNCERTAIN_PROB_THRESHOLD,
};
pub use settings::{
    is_stock_enhancement_prompt, AiEnhancementMode, AiPolishStyle, AiProviderType,
    LailaisaySettings, ModelWarmStatus, OutputStyle, DEFAULT_ENHANCEMENT_PROMPT,
    LEGACY_DEFAULT_ENHANCEMENT_PROMPT,
};
pub use text::{detect_language, TextProcessingOptions, TextProcessor};
pub use tokens::{
    arabicize_spoken_number_text, clean_whisper_tokens, is_spoken_number_text,
    is_timestamp_junk_segment,
};
