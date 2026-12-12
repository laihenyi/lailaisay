//! Discover, catalog, and download ggml/gguf files for the settings model menu.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lailaisay_core::{models_dir, remapped_selected_whisper_model, LailaisaySettings};
use sha2::{Digest, Sha256};

const DEFAULT_HF_BASE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: &'static str,
    pub filename: &'static str,
    pub label: &'static str,
    pub size_hint: &'static str,
    pub min_bytes: u64,
}

pub const COHERE_Q8: CatalogEntry = CatalogEntry {
    id: "cohere-transcribe-2.0",
    filename: "cohere-transcribe-2.0-Q8_0.gguf",
    label: "Cohere Transcribe 2.0 Q8 · 準確模式（推薦）",
    size_hint: "~2.4 GB",
    min_bytes: 2_352_361_856,
};

pub const COHERE_NANO_Q8: CatalogEntry = CatalogEntry {
    id: "cohere-transcribe-2.0-nano",
    filename: lailaisay_core::paths::COHERE_NANO_Q8_FILENAME,
    label: "Cohere Transcribe 2.0 Nano Q8 · 極速模式",
    size_hint: "~528 MB",
    min_bytes: 527_797_280,
};

// Pin both Q8 conversions so a repository update cannot silently change the weights.
const FULL_REVISION: &str = "7218fde3c8766bdbc0bea5e1f9c34af6c76d1d85";
const FULL_SHA256: &str = "5541edf296d1c2eac72aa299d653ad750dc1161c8986e1a3df560c3f1507d9ca";
const NANO_REVISION: &str = "e964315c3683c5c767418452ccce0819f455ac11";
const NANO_SHA256: &str = "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89";
pub(crate) const BUNDLED_WHISPER_FILENAME: &str = "ggml-small-q5_1.bin";
const BUNDLED_WHISPER_BYTES: u64 = 190_085_487;

/// Downloadable whisper.cpp and transcribe.cpp weights.
pub const CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        id: "tiny",
        filename: "ggml-tiny.bin",
        label: "tiny",
        size_hint: "~75 MB",
        min_bytes: 10_000_000,
    },
    CatalogEntry {
        id: "base",
        filename: "ggml-base.bin",
        label: "base",
        size_hint: "~142 MB",
        min_bytes: 50_000_000,
    },
    CatalogEntry {
        id: "small",
        filename: "ggml-small.bin",
        label: "small",
        size_hint: "~466 MB",
        min_bytes: 100_000_000,
    },
    CatalogEntry {
        id: "medium",
        filename: "ggml-medium.bin",
        label: "medium",
        size_hint: "~1.5 GB",
        min_bytes: 500_000_000,
    },
    CatalogEntry {
        id: "large-v3",
        filename: "ggml-large-v3.bin",
        label: "large-v3",
        size_hint: "~2.9 GB",
        min_bytes: 1_000_000_000,
    },
    CatalogEntry {
        id: "large-v3-turbo",
        filename: "ggml-large-v3-turbo.bin",
        label: "large-v3-turbo",
        size_hint: "~1.6 GB",
        min_bytes: 500_000_000,
    },
    COHERE_Q8,
    COHERE_NANO_Q8,
    CatalogEntry {
        id: "qwen3-asr-1.7b",
        filename: "Qwen3-ASR-1.7B-Q4_K_M.gguf",
        label: "Qwen3-ASR 1.7B Q4 · 準確、快",
        size_hint: "~1.3 GB",
        min_bytes: 1_000_000_000,
    },
    CatalogEntry {
        id: "qwen3-asr-1.7b-q8",
        filename: "Qwen3-ASR-1.7B-Q8_0.gguf",
        label: "Qwen3-ASR 1.7B Q8",
        size_hint: "~2.2 GB",
        min_bytes: 1_500_000_000,
    },
    CatalogEntry {
        id: "qwen3-asr-0.6b",
        filename: "Qwen3-ASR-0.6B-Q8_0.gguf",
        label: "Qwen3-ASR 0.6B Q8 · 輕量",
        size_hint: "~850 MB",
        min_bytes: 600_000_000,
    },
    CatalogEntry {
        id: "qwen3-asr-0.6b-q4",
        filename: "Qwen3-ASR-0.6B-Q4_K_M.gguf",
        label: "Qwen3-ASR 0.6B Q4",
        size_hint: "~590 MB",
        min_bytes: 400_000_000,
    },
    CatalogEntry {
        id: "breeze-asr-25-q4",
        filename: "Breeze-ASR-25-Q4_K_M.gguf",
        label: "Breeze-ASR-25 Q4 · 台灣華語／中英夾雜",
        size_hint: "~1.0 GB",
        min_bytes: 800_000_000,
    },
    CatalogEntry {
        id: "breeze-asr-25-q8",
        filename: "Breeze-ASR-25-Q8_0.gguf",
        label: "Breeze-ASR-25 Q8 · 台灣華語高精度",
        size_hint: "~1.7 GB",
        min_bytes: 1_400_000_000,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSource {
    Local,
    Env,
    MacWhisper,
    Bundled,
}

impl ModelSource {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Local => "lailaisay",
            Self::Env => "TOK_WHISPER_MODEL",
            Self::MacWhisper => "MacWhisper",
            Self::Bundled => "內建",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundModel {
    pub path: PathBuf,
    pub source: ModelSource,
}

fn cohere_entry(path: &Path) -> Option<&'static CatalogEntry> {
    let filename = path.file_name()?;
    [&COHERE_Q8, &COHERE_NANO_Q8]
        .into_iter()
        .find(|entry| filename.eq_ignore_ascii_case(entry.filename))
}

fn supported_model_for(path: &Path, full_catalog: bool, cohere: bool) -> bool {
    // Windows ships the two Cohere Q8 models, without the Qwen/Breeze runtime.
    full_catalog
        || !lailaisay_stt::is_transcribe_cpp_model(path)
        || (cohere && cohere_entry(path).is_some())
}

pub(crate) fn supported_model(path: &Path) -> bool {
    supported_model_for(
        path,
        lailaisay_stt::transcribe_cpp_supported(),
        lailaisay_stt::cohere_supported(),
    )
}

/// Catalog entries this build can actually run.
pub fn visible_catalog() -> impl Iterator<Item = &'static CatalogEntry> {
    CATALOG
        .iter()
        .filter(|e| supported_model(Path::new(e.filename)))
}

pub fn catalog_by_id(id: &str) -> Option<&'static CatalogEntry> {
    CATALOG.iter().find(|e| e.id == id)
}

pub fn catalog_dest(entry: &CatalogEntry) -> PathBuf {
    models_dir().join(entry.filename)
}

pub fn catalog_url(entry: &CatalogEntry) -> String {
    let key = format!(
        "TOK_WHISPER_{}_URL",
        entry.id.replace('-', "_").to_ascii_uppercase()
    );
    if let Ok(u) = std::env::var(&key) {
        if !u.is_empty() {
            return u;
        }
    }
    if entry.id == "tiny" {
        if let Ok(u) = std::env::var("TOK_WHISPER_TINY_URL") {
            if !u.is_empty() {
                return u;
            }
        }
    }
    if let Some(url) = qwen_catalog_url(entry) {
        return url;
    }
    if let Some(url) = breeze_catalog_url(entry) {
        return url;
    }
    if let Some(url) = cohere_catalog_url(entry) {
        return url;
    }
    let base = std::env::var("TOK_WHISPER_MODEL_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_HF_BASE.into());
    format!("{}/{}", base.trim_end_matches('/'), entry.filename)
}

/// Qwen3-ASR GGUFs live in handy-computer's per-size repos, not in whisper.cpp's.
fn qwen_catalog_url(entry: &CatalogEntry) -> Option<String> {
    if !lailaisay_stt::is_qwen_asr_model(Path::new(entry.filename)) {
        return None;
    }
    let size = if entry.filename.contains("0.6B") {
        "0.6B"
    } else {
        "1.7B"
    };
    Some(format!(
        "https://huggingface.co/handy-computer/Qwen3-ASR-{size}-gguf/resolve/main/{}",
        entry.filename
    ))
}

/// MediaTek Research Breeze-ASR-25 GGUF conversions live in handy-computer's repo.
fn breeze_catalog_url(entry: &CatalogEntry) -> Option<String> {
    if !lailaisay_stt::is_breeze_asr_gguf_model(Path::new(entry.filename)) {
        return None;
    }
    Some(format!(
        "https://huggingface.co/handy-computer/Breeze-ASR-25-gguf/resolve/main/{}",
        entry.filename
    ))
}

/// The full and Nano Q8_0 conversions are hosted by different publishers.
fn cohere_catalog_url(entry: &CatalogEntry) -> Option<String> {
    if entry.id == COHERE_NANO_Q8.id {
        return Some(format!(
            "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/{NANO_REVISION}/{}",
            entry.filename
        ));
    }
    if entry.id != COHERE_Q8.id {
        return None;
    }
    Some(format!(
        "https://huggingface.co/Glimpse-Dictation/Cohere-Transcribe-2.0-gguf/resolve/{FULL_REVISION}/{}",
        entry.filename
    ))
}

pub fn catalog_is_downloaded(entry: &CatalogEntry) -> bool {
    file_looks_complete(&catalog_dest(entry), entry.min_bytes)
}

fn file_looks_complete(path: &Path, min_bytes: u64) -> bool {
    path.is_file()
        && std::fs::metadata(path)
            .map(|m| m.len() >= min_bytes)
            .unwrap_or(false)
}

pub fn is_whisper_weight(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "bin" | "gguf" | "ggml")
}

/// ggml / gguf (and legacy `.bin`) files in `dir`, sorted by file name.
pub fn list_whisper_models(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for ent in entries.flatten() {
        let path = ent.path();
        if path.is_file() && is_whisper_weight(&path) {
            out.push(path);
        }
    }
    out.sort();
    out
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn library_support_dir() -> PathBuf {
    home_dir().join("Library").join("Application Support")
}

pub fn macwhisper_models_dir() -> PathBuf {
    if let Ok(p) = std::env::var("TOK_MACWHISPER_MODELS_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    library_support_dir().join("MacWhisper").join("models")
}

pub(crate) fn usable_model_file(path: &Path) -> bool {
    if !supported_model(path) {
        return false;
    }
    if let Some(entry) = cohere_entry(path) {
        return file_looks_complete(path, entry.min_bytes);
    }
    if cfg!(all(windows, feature = "windows-cohere"))
        && path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(BUNDLED_WHISPER_FILENAME))
    {
        return valid_bundled_whisper(path);
    }
    path.is_file()
}

fn push_unique(out: &mut Vec<FoundModel>, path: PathBuf, source: ModelSource) {
    if !usable_model_file(&path) {
        return;
    }
    if out.iter().any(|e| e.path == path) {
        return;
    }
    out.push(FoundModel { path, source });
}

fn push_dir(out: &mut Vec<FoundModel>, dir: &Path, source: ModelSource) {
    for path in list_whisper_models(dir) {
        push_unique(out, path, source.clone());
    }
}

/// Local ggml/gguf files: lailaisay cache, `TOK_WHISPER_MODEL`, MacWhisper.
pub fn list_usable_models() -> Vec<FoundModel> {
    let mut out = Vec::new();
    push_dir(&mut out, &models_dir(), ModelSource::Local);

    if let Ok(env) = std::env::var("TOK_WHISPER_MODEL") {
        let p = PathBuf::from(env);
        if p.is_file() && is_whisper_weight(&p) {
            push_unique(&mut out, p, ModelSource::Env);
        } else if p.is_dir() {
            push_dir(&mut out, &p, ModelSource::Env);
        }
    }

    push_dir(&mut out, &macwhisper_models_dir(), ModelSource::MacWhisper);

    out.sort_by(|a, b| {
        a.source
            .tag()
            .cmp(b.source.tag())
            .then_with(|| a.path.file_name().cmp(&b.path.file_name()))
    });
    out
}

/// lailaisay cache plus env file (kept for older callers / tests).
pub fn list_available_models() -> Vec<PathBuf> {
    list_usable_models().into_iter().map(|m| m.path).collect()
}

pub fn friendly_model_label(model: &FoundModel) -> String {
    let name = model
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| model.path.display().to_string());
    let size = std::fs::metadata(&model.path)
        .map(|m| format!(" · {}", human_bytes(m.len())))
        .unwrap_or_default();
    let friendly = match name.as_str() {
        BUNDLED_WHISPER_FILENAME => "Whisper 備援 · Small Q5_1",
        "ggml-tiny.bin" => "Tiny · 快速測試",
        "ggml-base.bin" => "Base · 輕量",
        "ggml-small.bin" | "ggml-model-whisper-small.bin" => "Small · 速度與品質平衡",
        "ggml-medium.bin" => "Medium · 較高品質",
        "ggml-large-v3.bin" => "Large v3 · 高品質",
        "ggml-large-v3-turbo.bin" => "Large v3 Turbo · 高品質、較快速",
        _ => CATALOG
            .iter()
            .find(|e| e.filename.eq_ignore_ascii_case(&name))
            .map_or(name.as_str(), |e| e.label.trim_end_matches("（推薦）")),
    };
    format!("{} ({}){size}", friendly, model.source.tag())
}

pub fn human_bytes(n: u64) -> String {
    const GB: f64 = 1_000_000_000.0;
    const MB: f64 = 1_000_000.0;
    if n as f64 >= GB {
        format!("{:.1} GB", n as f64 / GB)
    } else if n as f64 >= MB {
        format!("{:.0} MB", n as f64 / MB)
    } else {
        format!("{n} B")
    }
}

/// Active whisper.cpp path: settings file, then `TOK_WHISPER_MODEL`, then first cache file.
///
/// MacWhisper small/tiny is remapped to a production weight in [`models_dir`]
/// when one exists, so a leftover `ggml-model-whisper-small.bin` path cannot
/// silently load even if that file is still on disk.
pub fn resolve_whisper_model(settings: &LailaisaySettings) -> Option<PathBuf> {
    resolve_with_bundled(settings, bundled_whisper_model)
}

fn resolve_with_bundled(
    settings: &LailaisaySettings,
    bundled: impl Fn() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let mut missing_cohere = false;
    if let Some(raw) = settings.selected_whisper_model.as_deref() {
        if !raw.is_empty() {
            let remapped = remapped_selected_whisper_model(raw);
            let candidate = remapped.as_deref().unwrap_or(raw);
            let as_is = PathBuf::from(candidate);
            if usable_model_file(&as_is) {
                return Some(as_is);
            }
            let in_dir = models_dir().join(candidate);
            if usable_model_file(&in_dir) {
                return Some(in_dir);
            }
            // Portable users can move the entire app, including the selected offline model.
            if as_is
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(BUNDLED_WHISPER_FILENAME))
            {
                if let Some(path) = bundled() {
                    return Some(path);
                }
            }
            missing_cohere = cohere_entry(&as_is).is_some();
        }
    }
    if let Ok(env) = std::env::var("TOK_WHISPER_MODEL") {
        let p = PathBuf::from(env);
        if usable_model_file(&p) && !(missing_cohere && lailaisay_stt::is_transcribe_cpp_model(&p))
        {
            return Some(p);
        }
    }
    // Do not skip the model picker on a clean install just because the Windows
    // package has a backup. Never replace the user's saved Cohere preference.
    whisper_fallback_model().or_else(|| if missing_cohere { bundled() } else { None })
}

fn valid_bundled_whisper(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == BUNDLED_WHISPER_BYTES)
}

fn bundled_whisper_next_to(exe: &Path) -> Option<PathBuf> {
    let path = exe.parent()?.join(BUNDLED_WHISPER_FILENAME);
    valid_bundled_whisper(&path).then_some(path)
}

/// Available for explicit selection and failure recovery only. Keep this
/// separate from list_usable_models so a fresh install still offers full Q8.
pub fn bundled_whisper_model() -> Option<PathBuf> {
    if cfg!(all(windows, feature = "windows-cohere")) {
        bundled_whisper_next_to(&std::env::current_exe().ok()?)
    } else {
        None
    }
}

/// First local model whisper.cpp can load (transcribe.cpp GGUF files are not whisper.cpp weights).
pub fn whisper_fallback_model() -> Option<PathBuf> {
    list_usable_models()
        .into_iter()
        .map(|m| m.path)
        .find(|p| !lailaisay_stt::is_transcribe_cpp_model(p))
}

pub fn tiny_model_path() -> PathBuf {
    models_dir().join("ggml-tiny.bin")
}

pub fn download_whisper_tiny() -> Result<PathBuf, String> {
    download_catalog_model("tiny")
}

/// Download a catalog ggml into [`models_dir`]. Does not commit the file.
pub fn download_catalog_model(id: &str) -> Result<PathBuf, String> {
    download_catalog_model_with(id, |_| {})
}

/// Bytes on disk so far, plus the server's total when the CDN told us.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DownloadProgress {
    pub done: u64,
    pub total: Option<u64>,
}

/// How often [`download_catalog_model_with`] samples the partial file.
const PROGRESS_TICK: Duration = Duration::from_millis(200);

/// Run on the download thread, never on the UI or per-utterance path.
fn verify_download(entry: &CatalogEntry, path: &Path) -> Result<(), String> {
    let (expected, name) = match entry.id {
        id if id == COHERE_Q8.id => (FULL_SHA256, "Cohere Q8"),
        id if id == COHERE_NANO_Q8.id => (NANO_SHA256, "Nano Q8"),
        _ => return Ok(()),
    };
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|e| e.to_string())?;
    if format!("{:x}", hash.finalize()) != expected {
        return Err(format!("{name} 模型檔驗證失敗，請重新下載。"));
    }
    Ok(())
}

/// [`download_catalog_model`] that reports progress while curl runs, so the
/// Settings and onboarding panes can draw a bar instead of a static 「下載中…」.
pub fn download_catalog_model_with(
    id: &str,
    mut report: impl FnMut(DownloadProgress),
) -> Result<PathBuf, String> {
    let entry = catalog_by_id(id).ok_or_else(|| format!("unknown catalog model {id:?}"))?;
    let dest = catalog_dest(entry);
    if file_looks_complete(&dest, entry.min_bytes) && verify_download(entry, &dest).is_ok() {
        return Ok(dest);
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if entry.id == "tiny" && !cfg!(windows) {
        if let Some(script) = find_download_script() {
            let status = Command::new("bash")
                .arg(&script)
                .env("TOK_MODELS_DIR", models_dir())
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() && dest.exists() {
                return Ok(dest);
            }
        }
    }
    download_to(entry, &catalog_url(entry), &dest, &mut report)?;
    Ok(dest)
}

fn curl_command() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Do not search the model directory for an executable. Avoid a console
        // flash on both the HEAD request and the actual download.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut cmd = Command::new(PathBuf::from(root).join("System32").join("curl.exe"));
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd
    }
    #[cfg(not(windows))]
    Command::new("curl")
}

fn download_to(
    entry: &CatalogEntry,
    url: &str,
    dest: &Path,
    report: &mut impl FnMut(DownloadProgress),
) -> Result<(), String> {
    // Each process owns its partial. Keep the previous file until a verified
    // replacement can be installed with a same-directory rename.
    let tmp = dest.with_extension(format!("{}.partial", uuid::Uuid::new_v4()));
    let result = download_partial(entry, url, &tmp, report).and_then(|len| {
        std::fs::rename(&tmp, dest).map_err(|err| {
            format!(
                "無法更新 {}，請確認檔案未被占用、資料夾可寫入後重試（{err}）。",
                entry.filename
            )
        })?;
        report(DownloadProgress {
            done: len,
            total: Some(len),
        });
        Ok(())
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn download_partial(
    entry: &CatalogEntry,
    url: &str,
    tmp: &Path,
    report: &mut impl FnMut(DownloadProgress),
) -> Result<u64, String> {
    report(DownloadProgress::default());
    let total = remote_content_length(url);
    // Windows curl versions differ in how they decode non-ASCII output
    // arguments. Rust sets the Unicode working directory, curl sees an ASCII name.
    let dir = tmp.parent().ok_or("找不到模型資料夾")?;
    let filename = tmp.file_name().ok_or("找不到模型檔名")?;
    let mut child = curl_command()
        .current_dir(dir)
        .args([
            "-fsL",
            "--retry",
            "3",
            "--retry-delay",
            "2",
            "--connect-timeout",
            "20",
            "--speed-limit",
            "1",
            "--speed-time",
            "60",
            "-o",
        ])
        .arg(filename)
        .arg("--")
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("無法啟動 curl，請確認系統已安裝 curl（{e}）。"))?;
    report(DownloadProgress { done: 0, total });
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None => {
                let done = std::fs::metadata(tmp).map(|m| m.len()).unwrap_or(0);
                report(DownloadProgress { done, total });
                std::thread::sleep(PROGRESS_TICK);
            }
        }
    };
    if !status.success() {
        return Err(format!(
            "無法下載 {}，請檢查網路連線與磁碟空間後重試（curl {status}）。",
            entry.filename
        ));
    }
    let len = std::fs::metadata(tmp).map(|m| m.len()).unwrap_or(0);
    if len < entry.min_bytes {
        return Err(format!(
            "{} 未下載完整（{} bytes，至少需要 {} bytes），請重新下載。",
            entry.filename, len, entry.min_bytes
        ));
    }
    verify_download(entry, tmp)?;
    Ok(len)
}

/// `Content-Length` of the final response (best effort: redirect hops and
/// missing headers just mean "no total", not a failed download).
fn remote_content_length(url: &str) -> Option<u64> {
    let started = Instant::now();
    let out = curl_command()
        .args(["-sIL", "--max-time", "15", "--", url])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || started.elapsed() > Duration::from_secs(20) {
        return None;
    }
    parse_content_length(&String::from_utf8_lossy(&out.stdout))
}

/// The last `content-length:` wins: with `-L` curl prints one header block per
/// hop and only the final one describes the file.
fn parse_content_length(headers: &str) -> Option<u64> {
    let mut total = None;
    for line in headers.lines() {
        if line.starts_with("HTTP/") {
            total = None;
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            total = value.trim().parse::<u64>().ok().filter(|n| *n > 0);
        }
    }
    total
}

fn find_download_script() -> Option<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let from_crate = manifest.join("../../scripts/download-whisper-tiny.sh");
    if from_crate.exists() {
        return Some(from_crate);
    }
    let mut dir = std::env::current_dir().ok()?;
    for _ in 0..8 {
        for rel in [
            "scripts/download-whisper-tiny.sh",
            "rust/scripts/download-whisper-tiny.sh",
        ] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn content_length_uses_the_last_hop_and_ignores_junk() {
        let headers = concat!(
            "HTTP/2 302\r\n",
            "location: https://cdn.example/x.gguf\r\n",
            "content-length: 0\r\n",
            "\r\n",
            "HTTP/2 200\r\n",
            "Content-Length: 1319830496\r\n",
        );
        assert_eq!(parse_content_length(headers), Some(1_319_830_496));
        assert_eq!(parse_content_length("HTTP/2 200\r\n"), None);
        assert_eq!(parse_content_length(
            "HTTP/2 302\r\ncontent-length: 151\r\n\r\nHTTP/2 200\r\ntransfer-encoding: chunked\r\n"
        ), None, "the redirect's length is not the model size");
        assert_eq!(parse_content_length("content-length: nonsense"), None);
        assert_eq!(parse_content_length(""), None);
    }

    #[test]
    fn qwen_catalog_entries_use_their_own_repos_and_never_whisper_urls() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut qwen = 0;
        let mut breeze = 0;
        let mut cohere = 0;
        for entry in CATALOG {
            let url = catalog_url(entry);
            if lailaisay_stt::is_qwen_asr_model(Path::new(entry.filename)) {
                qwen += 1;
                assert!(
                    url.contains("huggingface.co/handy-computer/Qwen3-ASR-")
                        && url.ends_with(entry.filename),
                    "{url}"
                );
            } else if lailaisay_stt::is_breeze_asr_gguf_model(Path::new(entry.filename)) {
                breeze += 1;
                assert!(
                    url.contains("huggingface.co/handy-computer/Breeze-ASR-25-gguf")
                        && url.ends_with(entry.filename),
                    "{url}"
                );
            } else if lailaisay_stt::is_cohere_transcribe_gguf_model(Path::new(entry.filename)) {
                cohere += 1;
                let repo = match entry.id {
                    "cohere-transcribe-2.0" => "Glimpse-Dictation/Cohere-Transcribe-2.0-gguf",
                    "cohere-transcribe-2.0-nano" => {
                        "handy-computer/cohere-transcribe-2.0-nano-gguf"
                    }
                    _ => panic!("unexpected Cohere model {}", entry.id),
                };
                assert!(
                    url.starts_with(&format!("https://huggingface.co/{repo}/resolve/"))
                        && url.ends_with(entry.filename),
                    "{url}"
                );
            } else {
                assert!(url.contains("ggerganov/whisper.cpp"), "{url}");
            }
        }
        assert_eq!(qwen, 4);
        assert_eq!(breeze, 2);
        assert_eq!(cohere, 2);
    }

    #[test]
    fn cohere_catalog_entry_is_gated_by_cohere_and_has_a_size_floor() {
        let c = catalog_by_id("cohere-transcribe-2.0").expect("cohere entry");
        assert_eq!(c.filename, "cohere-transcribe-2.0-Q8_0.gguf");
        // The real file is 2.35 GB; a truncated download must not count as installed.
        assert_eq!(c.min_bytes, 2_352_361_856);
        assert!(catalog_url(c).ends_with(&format!("/resolve/{FULL_REVISION}/{}", c.filename)));
        assert_eq!(
            visible_catalog().any(|e| e.id == c.id),
            lailaisay_stt::cohere_supported()
        );
        // Only one entry carries the recommendation label.
        assert_eq!(
            CATALOG.iter().filter(|e| e.label.contains("推薦")).count(),
            1
        );
        assert!(c.label.contains("推薦"));
    }

    #[test]
    fn nano_q8_is_an_optional_cohere_model_with_its_own_download() {
        let nano = catalog_by_id("cohere-transcribe-2.0-nano").expect("Nano Q8 in catalog");
        let full = catalog_by_id("cohere-transcribe-2.0").unwrap();
        assert_eq!(nano.filename, "cohere-transcribe-2.0-nano-Q8_0.gguf");
        assert_ne!(catalog_dest(nano), catalog_dest(full));
        assert_eq!(nano.size_hint, "~528 MB");
        assert_eq!(nano.min_bytes, 527_797_280);
        assert!(nano.label.contains("Nano Q8") && nano.label.contains("極速模式"));
        assert!(!nano.label.contains("推薦"));
        let url = catalog_url(nano);
        assert!(
            url.starts_with(
                "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/"
            ),
            "{url}"
        );
        assert!(url.ends_with(&format!("/{}", nano.filename)), "{url}");
        let path = Path::new(nano.filename);
        assert_eq!(
            lailaisay_stt::backend_for_model(path),
            lailaisay_stt::BackendKind::TranscribeCpp
        );
        let label = friendly_model_label(&FoundModel {
            path: path.to_owned(),
            source: ModelSource::Local,
        });
        assert!(
            label.contains("Nano Q8") && label.contains("極速模式"),
            "{label}"
        );
        assert_eq!(
            visible_catalog().any(|e| e.id == nano.id),
            lailaisay_stt::cohere_supported()
        );
    }

    #[test]
    fn nano_rejects_a_truncated_file_and_bad_download_hash() {
        let dir = std::env::temp_dir().join(format!("lailaisay-nano-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join(COHERE_NANO_Q8.filename);
        std::fs::write(&path, b"GGUF").unwrap();
        let valid = usable_model_file(&path);
        let result = verify_download(&COHERE_NANO_Q8, &path);
        let mut found = Vec::new();
        push_dir(&mut found, &dir, ModelSource::Local);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!valid && found.is_empty());
        assert!(result.unwrap_err().contains("驗證失敗"));
        assert!(!usable_model_file(&path));
    }

    #[test]
    fn menus_hide_qwen_when_the_build_cannot_run_it() {
        let shown = visible_catalog()
            .filter(|e| lailaisay_stt::is_qwen_asr_model(Path::new(e.filename)))
            .count();
        assert_eq!(
            shown,
            if lailaisay_stt::qwen_supported() {
                4
            } else {
                0
            }
        );
        // Whisper entries are always offered.
        assert!(visible_catalog().any(|e| e.id == "large-v3-turbo"));
    }

    #[test]
    fn windows_cohere_catalog_offers_only_the_two_q8_variants_and_whisper() {
        let expected = [
            "tiny",
            "base",
            "small",
            "medium",
            "large-v3",
            "large-v3-turbo",
            COHERE_Q8.id,
            COHERE_NANO_Q8.id,
        ];
        let windows: Vec<_> = CATALOG
            .iter()
            .filter(|entry| supported_model_for(Path::new(entry.filename), false, true))
            .map(|entry| entry.id)
            .collect();
        assert_eq!(windows, expected);
        assert!(!supported_model_for(
            Path::new("cohere-transcribe-2.0-Q4.gguf"),
            false,
            true
        ));
        assert!(supported_model_for(
            Path::new("COHERE-TRANSCRIBE-2.0-Q8_0.GGUF"),
            false,
            true
        ));
        assert!(!supported_model_for(
            Path::new(COHERE_Q8.filename),
            false,
            false
        ));
        if cfg!(all(windows, feature = "windows-cohere")) {
            assert_eq!(
                visible_catalog().map(|e| e.id).collect::<Vec<_>>(),
                expected
            );
            assert!(curl_command().get_program().eq_ignore_ascii_case(
                Path::new(&std::env::var_os("SystemRoot").unwrap())
                    .join("System32")
                    .join("curl.exe")
                    .as_os_str()
            ));
        } else {
            assert_eq!(bundled_whisper_model(), None);
        }
    }

    #[test]
    fn bundled_whisper_is_opt_in_or_a_last_resort_for_missing_cohere() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("語音 備援 {}", uuid::Uuid::new_v4()));
        let cache = root.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let exe = root.join("lailaisay-app.exe");
        let backup = root.join(BUNDLED_WHISPER_FILENAME);
        let bundled = || bundled_whisper_next_to(&exe);
        assert!(bundled().is_none());
        std::fs::write(&backup, b"short").unwrap();
        assert!(bundled().is_none(), "truncated backup");
        std::fs::File::create(&backup)
            .unwrap()
            .set_len(BUNDLED_WHISPER_BYTES)
            .unwrap();
        assert_eq!(bundled(), Some(backup.clone()));

        let prev_dir = std::env::var_os("TOK_MODELS_DIR");
        let prev_env = std::env::var_os("TOK_WHISPER_MODEL");
        let prev_mac = std::env::var_os("TOK_MACWHISPER_MODELS_DIR");
        std::env::set_var("TOK_MODELS_DIR", &cache);
        std::env::remove_var("TOK_WHISPER_MODEL");
        std::env::set_var("TOK_MACWHISPER_MODELS_DIR", root.join("none"));
        let mut settings = LailaisaySettings::default();
        let fresh = resolve_with_bundled(&settings, bundled);
        settings.selected_whisper_model = Some(backup.to_string_lossy().into_owned());
        let explicit = resolve_with_bundled(&settings, bundled);
        settings.selected_whisper_model = Some(
            root.join("old location")
                .join(BUNDLED_WHISPER_FILENAME)
                .to_string_lossy()
                .into_owned(),
        );
        let moved = resolve_with_bundled(&settings, bundled);
        let full = cache.join(COHERE_Q8.filename);
        settings.selected_whisper_model = Some(full.to_string_lossy().into_owned());
        let missing = resolve_with_bundled(&settings, bundled);
        std::fs::write(&full, b"truncated").unwrap();
        let truncated = resolve_with_bundled(&settings, bundled);
        let wrong_hash = verify_download(&COHERE_Q8, &full);
        let local = cache.join("ggml-small.bin");
        std::fs::write(&local, b"local").unwrap();
        let installed = resolve_with_bundled(&settings, bundled);
        restore_env("TOK_MODELS_DIR", prev_dir);
        restore_env("TOK_WHISPER_MODEL", prev_env);
        restore_env("TOK_MACWHISPER_MODELS_DIR", prev_mac);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(fresh, None, "fresh install must choose a model");
        assert_eq!(explicit, Some(backup.clone()));
        assert_eq!(moved, Some(backup.clone()));
        assert_eq!(missing, Some(backup.clone()));
        assert_eq!(truncated, Some(backup));
        assert!(wrong_hash.unwrap_err().contains("驗證失敗"));
        assert_eq!(installed, Some(local));
        assert_eq!(settings.selected_whisper_model.as_deref(), full.to_str());
    }

    #[test]
    fn curl_download_replaces_only_verified_files_under_unicode_paths() {
        // Serve an in-memory fixture on loopback. No network or model repository needed.
        use std::io::{BufRead, BufReader, Write};
        let root = std::env::temp_dir().join(format!("模型 下載 {}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let dest = root.join(COHERE_Q8.filename);
        std::fs::write(&dest, b"old").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(&stream).lines().map_while(Result::ok);
                let request = lines.next().unwrap();
                for _ in lines.take_while(|line| !line.is_empty()) {}
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n")
                    .unwrap();
                if request.starts_with("GET ") {
                    stream.write_all(b"GGUF").unwrap();
                }
            }
        });
        let bad_hash = CatalogEntry {
            min_bytes: 4,
            ..COHERE_Q8
        };
        let err = download_to(&bad_hash, &url, &dest, &mut |_| {}).unwrap_err();
        assert!(err.contains("驗證失敗"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            1,
            "failed partial left behind"
        );
        let small = CatalogEntry {
            min_bytes: 4,
            ..*catalog_by_id("small").unwrap()
        };
        let mut progress = Vec::new();
        download_to(&small, &url, &dest, &mut |tick| progress.push(tick)).unwrap();
        server.join().unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"GGUF");
        assert_eq!(
            progress.last(),
            Some(&DownloadProgress {
                done: 4,
                total: Some(4)
            })
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn whisper_fallback_never_returns_a_qwen_file() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("lailaisay-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Qwen3-ASR-0.6B-Q8_0.gguf"), b"x").unwrap();
        let prev_dir = std::env::var_os("TOK_MODELS_DIR");
        let prev_env = std::env::var_os("TOK_WHISPER_MODEL");
        let prev_mac = std::env::var_os("TOK_MACWHISPER_MODELS_DIR");
        std::env::set_var("TOK_MODELS_DIR", &dir);
        std::env::remove_var("TOK_WHISPER_MODEL");
        std::env::set_var("TOK_MACWHISPER_MODELS_DIR", dir.join("none"));
        assert_eq!(whisper_fallback_model(), None);
        std::fs::write(dir.join("ggml-tiny.bin"), b"x").unwrap();
        assert_eq!(
            whisper_fallback_model().and_then(|p| p.file_name().map(|n| n.to_owned())),
            Some("ggml-tiny.bin".into())
        );
        restore_env("TOK_MODELS_DIR", prev_dir);
        restore_env("TOK_WHISPER_MODEL", prev_env);
        restore_env("TOK_MACWHISPER_MODELS_DIR", prev_mac);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn restore_env(key: &str, prev: Option<std::ffi::OsString>) {
        match prev {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }

    #[test]
    fn catalog_covers_real_sizes_including_turbo() {
        let _g = ENV_LOCK.lock().unwrap();
        let previous = std::env::var_os("TOK_WHISPER_MODEL_BASE_URL");
        std::env::remove_var("TOK_WHISPER_MODEL_BASE_URL");
        let ids: Vec<_> = CATALOG.iter().map(|e| e.id).collect();
        assert!(ids.contains(&"tiny"));
        assert!(ids.contains(&"base"));
        assert!(ids.contains(&"small"));
        assert!(ids.contains(&"medium"));
        assert!(ids.contains(&"large-v3"));
        assert!(ids.contains(&"large-v3-turbo"));
        let large = catalog_by_id("large-v3").unwrap();
        assert!(catalog_url(large).contains("ggml-large-v3.bin"));
        let url = catalog_url(large);
        restore_env("TOK_WHISPER_MODEL_BASE_URL", previous);
        assert!(url.contains("huggingface.co"));
    }

    #[test]
    fn unknown_catalog_id_errors() {
        let err = download_catalog_model("not-a-model").unwrap_err();
        assert!(err.contains("unknown"), "{err}");
    }

    #[test]
    fn lists_ggml_and_gguf_only() {
        let dir = std::env::temp_dir().join(format!("lailaisay-models-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("ggml-tiny.bin"), b"x").unwrap();
        std::fs::write(dir.join("model.gguf"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let found = list_whisper_models(&dir);
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|p| p.ends_with("ggml-tiny.bin")));
        assert!(found.iter().any(|p| p.ends_with("model.gguf")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_prefers_settings_path() {
        let dir = std::env::temp_dir().join(format!("lailaisay-resolve-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let model = dir.join("picked.bin");
        std::fs::write(&model, b"x").unwrap();
        let mut s = LailaisaySettings::default();
        s.selected_whisper_model = Some(model.to_string_lossy().into());
        assert_eq!(resolve_whisper_model(&s), Some(model));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_remaps_macwhisper_small_to_turbo() {
        let _g = ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!(
            "lailaisay-resolve-mw-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let tok = root.join("tok");
        let mw = root.join("MacWhisper").join("models");
        let _ = std::fs::create_dir_all(&tok);
        let _ = std::fs::create_dir_all(&mw);
        let turbo = tok.join("ggml-large-v3-turbo.bin");
        let tiny = tok.join("ggml-tiny.bin");
        let small = mw.join("ggml-model-whisper-small.bin");
        std::fs::write(&turbo, b"turbo").unwrap();
        std::fs::write(&tiny, b"tiny").unwrap();
        std::fs::write(&small, b"small").unwrap();

        let prev_tok = std::env::var_os("TOK_MODELS_DIR");
        std::env::set_var("TOK_MODELS_DIR", &tok);

        let mut s = LailaisaySettings::default();
        s.selected_whisper_model = Some(small.to_string_lossy().into());
        assert_eq!(resolve_whisper_model(&s), Some(turbo.clone()));

        s.selected_whisper_model = Some(tiny.to_string_lossy().into());
        assert_eq!(
            resolve_whisper_model(&s),
            Some(tiny),
            "explicit lailaisay tiny must not be remapped"
        );

        restore_env("TOK_MODELS_DIR", prev_tok);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn available_models_includes_env_file() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("lailaisay-avail-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let extra = dir.join("env-model.gguf");
        std::fs::write(&extra, b"x").unwrap();
        let prev = std::env::var_os("TOK_WHISPER_MODEL");
        std::env::set_var("TOK_WHISPER_MODEL", &extra);
        let listed = list_available_models();
        assert!(
            listed.iter().any(|p| p == &extra),
            "expected {extra:?} in {listed:?}"
        );
        restore_env("TOK_WHISPER_MODEL", prev);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_macwhisper_and_dedupes() {
        let _g = ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("lailaisay-scan-{}", std::process::id()));
        let mw = root.join("macwhisper");
        let tok = root.join("tok");
        let _ = std::fs::create_dir_all(&mw);
        let _ = std::fs::create_dir_all(&tok);
        let small = mw.join("ggml-model-whisper-small.bin");
        std::fs::write(&small, vec![0u8; 64]).unwrap();
        let prev_mw = std::env::var_os("TOK_MACWHISPER_MODELS_DIR");
        let prev_tok = std::env::var_os("TOK_MODELS_DIR");
        std::env::set_var("TOK_MACWHISPER_MODELS_DIR", &mw);
        std::env::set_var("TOK_MODELS_DIR", &tok);

        let found = list_usable_models();
        assert!(
            found
                .iter()
                .any(|m| m.path == small && m.source == ModelSource::MacWhisper),
            "{found:?}"
        );
        let label = friendly_model_label(
            found
                .iter()
                .find(|m| m.path == small)
                .expect("macwhisper small"),
        );
        assert!(label.contains("MacWhisper"), "{label}");
        assert!(label.contains("Small · 速度與品質平衡"), "{label}");

        restore_env("TOK_MACWHISPER_MODELS_DIR", prev_mw);
        restore_env("TOK_MODELS_DIR", prev_tok);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_url_honors_base_override() {
        let _g = ENV_LOCK.lock().unwrap();
        let prev = std::env::var_os("TOK_WHISPER_MODEL_BASE_URL");
        std::env::set_var("TOK_WHISPER_MODEL_BASE_URL", "https://example.test/models");
        let url = catalog_url(catalog_by_id("small").unwrap());
        assert_eq!(url, "https://example.test/models/ggml-small.bin");
        restore_env("TOK_WHISPER_MODEL_BASE_URL", prev);
    }

    #[test]
    fn breeze_catalog_entries_use_breeze_repo_and_respect_feature_gate() {
        let q4 = catalog_by_id("breeze-asr-25-q4").expect("breeze q4");
        let q8 = catalog_by_id("breeze-asr-25-q8").expect("breeze q8");
        assert_eq!(
            catalog_url(q4),
            "https://huggingface.co/handy-computer/Breeze-ASR-25-gguf/resolve/main/Breeze-ASR-25-Q4_K_M.gguf"
        );
        assert_eq!(
            catalog_url(q8),
            "https://huggingface.co/handy-computer/Breeze-ASR-25-gguf/resolve/main/Breeze-ASR-25-Q8_0.gguf"
        );
        let visible_has_breeze = visible_catalog().any(|e| e.id == "breeze-asr-25-q4");
        assert_eq!(
            visible_has_breeze,
            lailaisay_stt::transcribe_cpp_supported()
        );
    }
}
