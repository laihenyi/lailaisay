//! Windows native decoders are isolated from the tray. A failed worker is reaped
//! before the exact same audio is passed to the next device or backup model.
use crate::{
    sidecar::{error, Session},
    worker_protocol::Request,
    Result, Transcriber, Transcript,
};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Worker {
    CohereVulkan,
    CohereAvx2,
    CohereCpu,
    WhisperVulkan,
    WhisperAvx2,
    WhisperCpu,
}

impl Worker {
    fn cohere_order(avx2: bool) -> &'static [Self] {
        if avx2 {
            &[Self::CohereVulkan, Self::CohereAvx2, Self::CohereCpu]
        } else {
            &[Self::CohereVulkan, Self::CohereCpu]
        }
    }

    fn filename(self) -> &'static str {
        match self {
            Self::CohereVulkan => "lailaisay-cohere-vulkan.exe",
            Self::CohereAvx2 => "lailaisay-cohere-avx2.exe",
            Self::CohereCpu => "lailaisay-cohere-cpu.exe",
            Self::WhisperVulkan => "lailaisay-whisper-vulkan.exe",
            Self::WhisperAvx2 => "lailaisay-whisper-avx2.exe",
            Self::WhisperCpu => "lailaisay-whisper-cpu.exe",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::CohereVulkan => "Cohere GPU Vulkan",
            Self::CohereAvx2 => "Cohere CPU AVX2",
            Self::CohereCpu => "Cohere CPU 相容模式",
            Self::WhisperVulkan => "Whisper GPU Vulkan",
            Self::WhisperAvx2 => "Whisper CPU AVX2",
            Self::WhisperCpu => "Whisper CPU 相容模式",
        }
    }
    fn gpu(self) -> bool {
        matches!(self, Self::WhisperVulkan | Self::CohereVulkan)
    }
}

struct Candidate {
    worker: Worker,
    executable: PathBuf,
    model: PathBuf,
}

impl Candidate {
    fn new(dir: &Path, worker: Worker, model: &Path) -> Self {
        Self {
            worker,
            executable: dir.join(worker.filename()),
            model: model.to_owned(),
        }
    }
}

struct State {
    session: Option<Session>,
    next: usize,
    active: usize,
    failures: Vec<String>,
}

pub struct ProcessTranscriber {
    candidates: Vec<Candidate>,
    state: Mutex<State>,
    note: Mutex<String>,
    fallback: AtomicBool,
}

fn app_dir() -> Result<PathBuf> {
    std::env::current_exe()?
        .parent()
        .map(Path::to_owned)
        .ok_or_else(|| error("application directory missing"))
}

/// Runtime CPU checks include OS support for the vector register state.
pub fn cpu_supports_avx2() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::is_x86_feature_detected!("avx2")
            && std::is_x86_feature_detected!("fma")
            && std::is_x86_feature_detected!("f16c")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

fn add_whisper(candidates: &mut Vec<Candidate>, dir: &Path, model: &Path) {
    candidates.push(Candidate::new(dir, Worker::WhisperVulkan, model));
    if cpu_supports_avx2() {
        candidates.push(Candidate::new(dir, Worker::WhisperAvx2, model));
    }
    candidates.push(Candidate::new(dir, Worker::WhisperCpu, model));
}

impl ProcessTranscriber {
    pub fn load(model: &Path) -> Result<Self> {
        Self::load_whisper(model, None)
    }

    pub fn load_whisper(model: &Path, backup: Option<&Path>) -> Result<Self> {
        Self::whisper_in(&app_dir()?, model, backup)
    }

    fn whisper_in(dir: &Path, model: &Path, backup: Option<&Path>) -> Result<Self> {
        if !model.is_file() {
            return Err(error(format!("model missing: {}", model.display())));
        }
        if !dir.join(Worker::WhisperCpu.filename()).is_file() {
            return Err(error(
                "缺少 lailaisay-whisper-cpu.exe，請解壓縮完整 lailaisay 套件",
            ));
        }
        let mut candidates = Vec::new();
        add_whisper(&mut candidates, dir, model);
        if let Some(path) =
            backup.filter(|p| *p != model && p.is_file() && !crate::is_transcribe_cpp_model(p))
        {
            add_whisper(&mut candidates, dir, path);
        }
        Ok(Self::new(candidates))
    }

    pub fn load_cohere(model: &Path, backups: &[PathBuf]) -> Result<Self> {
        Self::cohere_in(&app_dir()?, model, backups)
    }

    fn cohere_in(dir: &Path, model: &Path, backups: &[PathBuf]) -> Result<Self> {
        if !crate::is_cohere_transcribe_gguf_model(model) {
            return Err(error("expected a Cohere Transcribe model"));
        }
        let workers = Worker::cohere_order(cpu_supports_avx2());
        let mut candidates: Vec<_> = workers
            .iter()
            .map(|&worker| Candidate::new(dir, worker, model))
            .collect();
        for path in backups {
            if path.is_file()
                && !crate::is_transcribe_cpp_model(path)
                && !candidates.iter().any(|c| c.model == *path)
            {
                add_whisper(&mut candidates, dir, path);
            }
        }
        if !model.is_file() && candidates.len() == workers.len() {
            return Err(error(
                "找不到 Cohere 模型或可用的 Whisper 備援，請重新下載模型。",
            ));
        }
        Ok(Self::new(candidates))
    }

    fn new(candidates: Vec<Candidate>) -> Self {
        let engine = match candidates[0].worker {
            Worker::CohereVulkan | Worker::CohereAvx2 | Worker::CohereCpu => "Cohere",
            _ => "Whisper",
        };
        let initial = format!("{engine} · 首次辨識偵測 GPU，無法使用時改用 CPU");
        Self {
            candidates,
            state: Mutex::new(State {
                session: None,
                next: 0,
                active: 0,
                failures: Vec::new(),
            }),
            note: Mutex::new(initial),
            fallback: AtomicBool::new(false),
        }
    }
}

impl Transcriber for ProcessTranscriber {
    fn device_note(&self) -> Option<String> {
        self.note.lock().ok().map(|s| s.clone())
    }
    fn using_fallback_model(&self) -> bool {
        self.fallback.load(Ordering::Relaxed)
    }
    fn transcribe_pcm16k(
        &self,
        samples: &[f32],
        language: Option<&str>,
        initial_prompt: Option<&str>,
    ) -> Result<Transcript> {
        self.transcribe_pcm16k_with(
            samples,
            &crate::TranscribeOptions {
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
        opts: &crate::TranscribeOptions<'_>,
    ) -> Result<Transcript> {
        let request = serde_json::to_string(&Request {
            samples: samples.to_vec(),
            language: opts.language.map(str::to_owned),
            prompt: opts.initial_prompt.map(str::to_owned),
            user_prompt: opts.user_prompt.map(str::to_owned),
            vocabulary: opts.vocabulary.to_owned(),
            allow_beam_rescore: opts.allow_beam_rescore.then_some(true),
        })
        .map_err(error)?;
        let mut state = self.state.lock().map_err(error)?;
        loop {
            if state.session.is_none() {
                if state.next >= self.candidates.len() {
                    let note = format!(
                        "辨識引擎皆失敗：{}。請檢查模型後重試。",
                        state.failures.join("；")
                    );
                    // End this request, but allow a corrected installation to recover on the next one.
                    state.next = 0;
                    state.failures.clear();
                    *self.note.lock().map_err(error)? = note.clone();
                    return Err(error(note));
                }
                state.active = state.next;
                state.next += 1;
                let candidate = &self.candidates[state.active];
                let label = candidate.worker.label();
                *self.note.lock().map_err(error)? = format!(
                    "正在嘗試 {label}{}",
                    if state.failures.is_empty() {
                        ""
                    } else {
                        "（前一引擎失敗，改用下一引擎）"
                    }
                );
                eprintln!("[lailaisay-stt] trying {label}");
                if !candidate.model.is_file() {
                    state.failures.push(format!("{label}: 找不到模型"));
                    continue;
                }
                match Session::start(Command::new(&candidate.executable).arg(&candidate.model)) {
                    Ok(session) => state.session = Some(session),
                    Err(e) => {
                        eprintln!("[lailaisay-stt] {label} unavailable: {e}; trying next backend");
                        state.failures.push(format!("{label}: {e}"));
                        continue;
                    }
                }
            }
            let candidate = &self.candidates[state.active];
            let timeout = Duration::from_secs(if candidate.worker.gpu() { 120 } else { 600 });
            let label = candidate.worker.label();
            let session = state.session.as_mut().unwrap();
            match session.transcribe(&request, timeout) {
                Ok(t) => {
                    let fallback = candidate.model != self.candidates[0].model;
                    self.fallback.store(fallback, Ordering::Relaxed);
                    let mut note = if label.contains(&session.device) {
                        label.to_owned()
                    } else {
                        format!("{label} · {}", session.device)
                    };
                    if fallback {
                        let name = candidate
                            .model
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy();
                        let primary =
                            if crate::is_cohere_transcribe_gguf_model(&self.candidates[0].model) {
                                "Cohere"
                            } else {
                                "原選用的 Whisper 模型"
                            };
                        note = format!("{primary} 無法使用，已回退至 {label}（{name}）");
                    } else if !state.failures.is_empty() {
                        note.push_str(" · GPU 或加速模式不可用，已回退至相容裝置");
                    }
                    eprintln!("[lailaisay-stt] {note}");
                    *self.note.lock().map_err(error)? = note;
                    return Ok(t);
                }
                Err(e) => {
                    eprintln!("[lailaisay-stt] {label} inference failed: {e}; retrying same audio on next backend");
                    state.failures.push(format!("{label}: {e}"));
                    state.session = None; // Kill and reap before allocating the next model.
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
    fn transcriber(model: PathBuf, candidates: Vec<(&'static str, PathBuf)>) -> ProcessTranscriber {
        std::fs::write(&model, b"fixture").unwrap();
        ProcessTranscriber::new(
            candidates
                .into_iter()
                .map(|(label, executable)| Candidate {
                    worker: if label == "GPU Vulkan" {
                        Worker::WhisperVulkan
                    } else {
                        Worker::WhisperCpu
                    },
                    executable,
                    model: model.clone(),
                })
                .collect(),
        )
    }
    const CPU: &str = r#"echo '{"Ready":{"device":"CPU fixture"}}'
while IFS= read -r line; do
  echo '{"Transcript":{"text":"一二三","language":"zh","segments":[["一二三",0.0,1.5]]}}'
done"#;
    #[test]
    fn native_gpu_exit_retries_same_request_and_reuses_cpu() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = script(
            dir.path(),
            "gpu",
            "echo '{\"Ready\":{\"device\":\"GPU fixture\"}}'\nread line\nexit 7",
        );
        let request_log = dir.path().join("request.json");
        let cpu_body = CPU.replace(
            "  echo",
            &format!(
                "  printf '%s' \"$line\" > '{}'\n  echo",
                request_log.display()
            ),
        );
        let cpu = script(dir.path(), "cpu", &cpu_body);
        let stt = transcriber(
            dir.path().join("model"),
            vec![("GPU Vulkan", gpu), ("CPU", cpu)],
        );
        for _ in 0..2 {
            let t = stt
                .transcribe_pcm16k(&[0.25, 0.5], Some("zh"), Some("數字"))
                .unwrap();
            assert_eq!(t.text, "一二三");
            assert_eq!(t.segments[0].end, 1.5);
        }
        let forwarded: Request =
            serde_json::from_str(&std::fs::read_to_string(request_log).unwrap()).unwrap();
        assert_eq!(forwarded.samples, vec![0.25, 0.5]);
        assert_eq!(forwarded.language.as_deref(), Some("zh"));
        assert_eq!(forwarded.prompt.as_deref(), Some("數字"));
        assert_eq!(stt.state.lock().unwrap().failures.len(), 1);
        assert!(stt.device_note().unwrap().contains("已回退"));
    }
    #[test]
    fn missing_gpu_loader_and_worker_do_not_prevent_cpu_transcription() {
        let dir = tempfile::tempdir().unwrap();
        let cpu = script(dir.path(), "cpu", CPU);
        let stt = transcriber(
            dir.path().join("model"),
            vec![("GPU Vulkan", dir.path().join("missing")), ("CPU", cpu)],
        );
        assert_eq!(
            stt.transcribe_pcm16k(&[0.5], None, None).unwrap().text,
            "一二三"
        );
    }
    #[test]
    fn cohere_avx2_is_gated_and_retries_the_same_audio_on_the_portable_cpu() {
        use Worker::{CohereAvx2, CohereCpu, CohereVulkan};
        assert_eq!(Worker::cohere_order(false), &[CohereVulkan, CohereCpu]);
        let workers = Worker::cohere_order(true);
        assert_eq!(workers, &[CohereVulkan, CohereAvx2, CohereCpu]);
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let model = dir.join("cohere-transcribe-2.0-nano-Q8_0.gguf");
        std::fs::write(&model, b"fixture").unwrap();
        script(
            dir,
            CohereAvx2.filename(),
            r#"echo '{"Ready":{"device":"AVX2"}}'
read -r line
printf %s "$line" > "$1.avx2"
exit 7"#,
        );
        let portable = CPU.replace("  echo", "  printf %s \"$line\" > \"$1.cpu\"\n  echo");
        script(dir, CohereCpu.filename(), &portable);
        let stt = ProcessTranscriber::new(
            workers
                .iter()
                .map(|&worker| Candidate::new(dir, worker, &model))
                .collect(),
        );
        let t = stt
            .transcribe_pcm16k(&[0.25, 0.5], Some("zh"), None)
            .unwrap();
        assert_eq!(t.text, "一二三");
        assert!(!stt.using_fallback_model());
        assert!(stt.device_note().unwrap().contains("Cohere CPU 相容模式"));
        assert_eq!(
            std::fs::read(model.with_extension("gguf.avx2")).unwrap(),
            std::fs::read(model.with_extension("gguf.cpu")).unwrap()
        );
    }

    #[test]
    fn cohere_gpu_exit_reuses_audio_on_cpu_before_whisper_and_keeps_silence_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let model = dir.join("cohere-transcribe-2.0-nano-Q8_0.gguf");
        let backup = dir.join("ggml-small-q5_1.bin");
        std::fs::write(&model, b"nano").unwrap();
        std::fs::write(&backup, b"backup").unwrap();
        script(
            dir,
            Worker::CohereVulkan.filename(),
            r#"echo '{"Ready":{"device":"Vulkan"}}'
read -r line
printf %s "$line" > "$1.gpu"
exit 7"#,
        );
        script(
            dir,
            Worker::CohereCpu.filename(),
            r#"echo '{"Ready":{"device":"Nano"}}'
while IFS= read -r line; do
  printf %s "$line" > "$1.cpu"
  echo '{"Transcript":{"text":"","language":"zh","segments":[]}}'
done"#,
        );
        script(dir, Worker::WhisperCpu.filename(), CPU);
        let stt = ProcessTranscriber::cohere_in(dir, &model, &[backup]).unwrap();
        let t = stt
            .transcribe_pcm16k(&[0.0, 0.0], Some("zh"), None)
            .unwrap();
        assert!(t.text.is_empty(), "silence must not trigger Whisper");
        assert!(!stt.using_fallback_model());
        assert!(stt.device_note().unwrap().contains("Cohere CPU"));
        assert_eq!(
            std::fs::read(model.with_extension("gguf.gpu")).unwrap(),
            std::fs::read(model.with_extension("gguf.cpu")).unwrap()
        );
    }

    #[test]
    fn cohere_failure_preserves_request_and_switches_to_bundled_whisper_if_local_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("語音 模型");
        std::fs::create_dir(&dir).unwrap();
        let model = dir.join("cohere-transcribe-2.0-Q8_0.gguf");
        let local = dir.join("ggml-small.bin");
        let bundled = dir.join("ggml-small-q5_1.bin");
        for p in [&model, &local, &bundled] {
            std::fs::write(p, b"fixture").unwrap();
        }
        script(
            &dir,
            Worker::CohereCpu.filename(),
            r#"echo '{"Ready":{"device":"CPU"}}'
read -r line
printf %s "$line" > "$1.request"
echo '{"Error":"model inference error"}'"#,
        );
        let whisper = format!(
            r#"echo "$1" >> "$(dirname "$1")/opened"
case "$1" in *small.bin) echo '{{"Error":"broken file"}}'; exit 1;; esac
{}"#,
            CPU.replace("  echo", "  printf %s \"$line\" > \"$1.request\"\n  echo")
        );
        script(&dir, Worker::WhisperCpu.filename(), &whisper);
        let stt = ProcessTranscriber::cohere_in(
            &dir,
            &model,
            &[
                local.clone(),
                model.clone(),
                bundled.clone(),
                bundled.clone(),
            ],
        )
        .unwrap();
        let vocab = ["測試".to_owned()];
        let opts = crate::TranscribeOptions {
            language: Some("zh"),
            initial_prompt: Some("數字"),
            user_prompt: Some("台灣"),
            vocabulary: &vocab,
            allow_beam_rescore: true,
        };
        for _ in 0..2 {
            let t = stt.transcribe_pcm16k_with(&[0.25, 0.5], &opts).unwrap();
            assert_eq!(t.text, "一二三");
            assert!(stt.using_fallback_model());
        }
        assert_eq!(
            std::fs::read_to_string(dir.join("opened")).unwrap(),
            format!("{}\n{}\n", local.display(), bundled.display())
        );
        let actual = std::fs::read(bundled.with_extension("bin.request")).unwrap();
        assert_eq!(
            std::fs::read(model.with_extension("gguf.request")).unwrap(),
            actual
        );
        let forwarded: Request = serde_json::from_slice(&actual).unwrap();
        assert_eq!(forwarded.samples, [0.25, 0.5]);
        assert_eq!(forwarded.prompt.as_deref(), Some("數字"));
        assert_eq!(forwarded.user_prompt.as_deref(), Some("台灣"));
        assert_eq!(forwarded.vocabulary, vocab);
        assert_eq!(forwarded.allow_beam_rescore, Some(true));
        assert!(stt.device_note().unwrap().contains("ggml-small-q5_1.bin"));
    }

    #[test]
    fn no_cohere_workers_uses_local_whisper_without_modifying_primary() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let model = dir.join("cohere-transcribe-2.0-Q8_0.gguf");
        let local = dir.join("ggml-small.bin");
        std::fs::write(&model, b"full").unwrap();
        std::fs::write(&local, b"small").unwrap();
        script(dir, Worker::WhisperCpu.filename(), CPU);
        let stt = ProcessTranscriber::cohere_in(dir, &model, &[local]).unwrap();
        assert_eq!(
            stt.transcribe_pcm16k(&[0.2], None, None).unwrap().text,
            "一二三"
        );
        assert!(stt.device_note().unwrap().contains("ggml-small.bin"));
        assert_eq!(std::fs::read(&model).unwrap(), b"full");
        assert!(
            ProcessTranscriber::cohere_in(dir, &dir.join("Qwen3-ASR-1.7B-Q8_0.gguf"), &[]).is_err()
        );
        std::fs::remove_file(model.clone()).unwrap();
        assert!(ProcessTranscriber::cohere_in(dir, &model, &[]).is_err());
    }

    #[test]
    fn worker_timeout_is_bounded_and_drop_reaps_child() {
        let dir = tempfile::tempdir().unwrap();
        let hung = script(
            dir.path(),
            "hung",
            "echo '{\"Ready\":{\"device\":\"GPU\"}}'\nwhile IFS= read -r line; do :; done",
        );
        let mut session = Session::start(Command::new(&hung).arg("unused")).unwrap();
        assert!(session.transcribe("{}", Duration::from_millis(20)).is_err());
        session.child.kill().unwrap();
        assert!(session.child.wait().unwrap().code().is_none());
    }
    #[test]
    fn all_backends_failing_returns_error_instead_of_empty_success() {
        let dir = tempfile::tempdir().unwrap();
        let broken = script(dir.path(), "broken", "exit 9");
        let stt = transcriber(dir.path().join("model"), vec![("CPU", broken)]);
        assert!(stt.transcribe_pcm16k(&[0.1], None, None).is_err());
        assert!(stt.device_note().unwrap().contains("皆失敗"));
        script(dir.path(), "broken", CPU);
        assert_eq!(
            stt.transcribe_pcm16k(&[0.1], None, None).unwrap().text,
            "一二三"
        );
    }

    #[test]
    fn damaged_local_whisper_still_reaches_the_bundled_model() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let local = dir.join("ggml-small.bin");
        let backup = dir.join("ggml-small-q5_1.bin");
        std::fs::write(&local, b"broken").unwrap();
        std::fs::write(&backup, b"fixture").unwrap();
        script(
            dir,
            Worker::WhisperCpu.filename(),
            &format!("case \"$1\" in *small.bin) exit 1;; esac\n{CPU}"),
        );
        let stt = ProcessTranscriber::whisper_in(dir, &local, Some(&backup)).unwrap();
        assert_eq!(
            stt.transcribe_pcm16k(&[0.5], None, None).unwrap().text,
            "一二三"
        );
        assert!(stt.using_fallback_model());
        let note = stt.device_note().unwrap();
        assert!(note.contains("ggml-small-q5_1.bin") && !note.contains("Cohere"));
    }

    #[test]
    fn worker_protocol_roundtrips_confidence_and_legacy_replies() {
        let dir = tempfile::tempdir().unwrap();
        let conf_body = r#"echo '{"Ready":{"device":"CPU fixture"}}'
while IFS= read -r line; do
  echo '{"Transcript":{"text":"強調當則","language":"zh","segments":[["強調當則",0.0,1.2]],"segment_confidence":[{"mean_prob":0.82,"min_prob":0.41,"uncertain_spans":[{"text":"當則","charStart":2,"charEnd":4,"minProb":0.41}]}]}}'
done"#;
        let cpu = script(dir.path(), "cpu-conf", conf_body);
        let stt = transcriber(dir.path().join("model"), vec![("CPU", cpu)]);
        let t = stt
            .transcribe_pcm16k_with(
                &[0.1, 0.2],
                &crate::TranscribeOptions {
                    language: Some("zh"),
                    initial_prompt: None,
                    user_prompt: None,
                    vocabulary: &[],
                    allow_beam_rescore: true,
                },
            )
            .unwrap();
        assert_eq!(t.text, "強調當則");
        assert_eq!(t.segments[0].mean_prob, Some(0.82));
        assert_eq!(t.min_prob(), Some(0.41));
        assert_eq!(t.uncertain_spans().len(), 1);
        assert_eq!(t.uncertain_spans()[0].text, "當則");
    }
}
