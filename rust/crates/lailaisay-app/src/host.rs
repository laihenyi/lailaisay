//! eframe host: settings window + tray / global hotkey / resident STT
//! (macOS CGEvent tap, Windows WH_KEYBOARD_LL).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use lailaisay_core::hotkey::RECORD_START_DELAY_SECS;
use lailaisay_core::settings_path;

#[allow(dead_code)] // used from end_recording (live tap on macOS / Windows)
use crate::desktop::stop_and_dispatch;
use crate::desktop::{should_convert_minimize_to_hide, should_hide_to_tray};
use crate::mic_start::{delayed_start_still_wanted, tail_stop_still_valid, TAIL_HANGOVER_MS};
#[cfg(feature = "mic")]
use crate::mic_start::start_live_recorder_on_this_thread;
use crate::models::download_catalog_model_with;
use crate::pipeline::load_app_context;
use crate::session::{Session, SessionAction};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::settings_ui::tray_glyph_from_status;
use crate::onboarding::{self, Platform, Step};
use crate::settings_ui::{
    fallback_json_path, load_imported_dictionary, pick_json_file, reload_dictionary_from_disk,
    reveal_dictionary_in_file_manager, DictionaryReload, FormAction, RevealOutcome, SettingsForm,
    SettingsView, OnboardingAction, OnboardingView,
};
use crate::shared::{set_shared_status, spawn_worker, SharedState, Work};

#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::desktop::{build_tray, status_icon};
#[cfg(target_os = "macos")]
use crate::macos_runtime::{apply_activation_policy, workspace_frontmost};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use lailaisay_core::HotKeyProcessor;
#[cfg(all(target_os = "macos", feature = "appstore"))]
use lailaisay_input::{MacOsCarbonHotkey, MICROPHONE_HELP};
#[cfg(all(target_os = "macos", not(feature = "appstore")))]
use lailaisay_input::{MacOsEventTap, ACCESSIBILITY_HELP, MICROPHONE_HELP};
/// Global hotkey source on macOS: CGEvent tap, or Carbon hot keys in the sandboxed App Store build.
#[cfg(all(target_os = "macos", not(feature = "appstore")))]
type MacHotkeySource = MacOsEventTap;
#[cfg(all(target_os = "macos", feature = "appstore"))]
type MacHotkeySource = MacOsCarbonHotkey;
#[cfg(target_os = "windows")]
use lailaisay_input::{WindowsEventTap, WINDOWS_HOTKEY_HELP, WINDOWS_MICROPHONE_HELP};
#[cfg(all(target_os = "macos", not(feature = "appstore")))]
use lailaisay_paste::PASTE_TCC_HELP;
#[cfg(target_os = "windows")]
use lailaisay_paste::WINDOWS_PASTE_HELP;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use tray_icon::menu::{MenuEvent, MenuId, MenuItem};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use tray_icon::TrayIcon;

type UiWaker = Arc<dyn Fn() + Send + Sync>;

#[cfg(any(target_os = "macos", target_os = "windows"))]
type MenuForwardSlot = Mutex<Option<(mpsc::Sender<MenuEvent>, UiWaker)>>;

#[cfg(any(target_os = "macos", target_os = "windows"))]
static MENU_FORWARDER: std::sync::OnceLock<MenuForwardSlot> = std::sync::OnceLock::new();

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn install_menu_forwarder(tx: mpsc::Sender<MenuEvent>, waker: UiWaker) {
    let slot = MENU_FORWARDER.get_or_init(|| {
        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            let wake = MENU_FORWARDER.get().and_then(|m| {
                let guard = m.lock().ok()?;
                let (ref sender, ref w) = *guard.as_ref()?;
                let _ = sender.send(ev);
                Some(w.clone())
            });
            if let Some(w) = wake {
                w();
            }
        }));
        Mutex::new(None)
    });
    if let Ok(mut g) = slot.lock() {
        *g = Some((tx, waker));
    }
}

/// Tracks the last glyph and text applied to the OS tray / menu bar so
/// unchanged frames never rebuild the RGBA icon or force AppKit relayout.
#[allow(dead_code)] // exercised in unit tests on Linux, live on macOS / Windows
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TraySyncCache {
    last_glyph: Option<crate::settings_ui::TrayGlyph>,
    last_label: String,
}

#[allow(dead_code)]
impl TraySyncCache {
    pub(crate) fn diff(
        &mut self,
        glyph: crate::settings_ui::TrayGlyph,
        label: &str,
    ) -> (bool, bool) {
        let glyph_changed = self.last_glyph != Some(glyph);
        if glyph_changed {
            self.last_glyph = Some(glyph);
        }
        let label_changed = self.last_label != label;
        if label_changed {
            self.last_label.clear();
            self.last_label.push_str(label);
        }
        (glyph_changed, label_changed)
    }
}

/// Schedule the next timed repaint only when an animation or periodic probe is
/// actively needed. Returning `None` puts winit into `ControlFlow::Wait` (~0% CPU)
/// until an OS event or `ui_waker` (`request_repaint`) wakes the loop.
pub(crate) fn next_repaint_delay(
    hud_recording: bool,
    post_paste_observing: bool,
    onboarding_visible: bool,
    tap_retry_pending: bool,
) -> Option<Duration> {
    if hud_recording {
        Some(Duration::from_millis(33))
    } else if post_paste_observing || onboarding_visible {
        Some(Duration::from_millis(500))
    } else if tap_retry_pending {
        Some(Duration::from_secs(2))
    } else {
        None
    }
}

#[allow(dead_code)] // constructed from the macOS / Windows tap path
enum Fire {
    DelayedStart,
    TailStop(u64),
}

enum DownloadMsg {
    Progress(crate::models::DownloadProgress),
    Done {
        selected_at_start: String,
        result: Result<std::path::PathBuf, String>,
    },
}

pub struct RuntimeOpts {
    pub enable_tap: bool,
    pub show_settings: bool,
}

/// Resolve tray / Settings launch from persisted settings plus `--settings`.
pub fn runtime_opts_from_settings(
    settings: &lailaisay_core::LailaisaySettings,
    enable_tap: bool,
    force_settings: bool,
) -> RuntimeOpts {
    RuntimeOpts {
        enable_tap,
        show_settings: settings.show_settings_on_launch(force_settings),
    }
}

pub fn run() -> Result<()> {
    let settings = lailaisay_core::LailaisaySettings::for_launch(&settings_path());
    run_with(runtime_opts_from_settings(&settings, true, false))
}

pub fn run_with(mut opts: RuntimeOpts) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if let Some(hint) = crate::macos_runtime::permission_app_hint() {
            eprintln!("[lailaisay-app] {hint}");
        }
        #[cfg(not(feature = "appstore"))]
        {
            eprintln!("{ACCESSIBILITY_HELP}");
            eprintln!("{PASTE_TCC_HELP}");
        }
        eprintln!("{MICROPHONE_HELP}");
        #[cfg(feature = "appstore")]
        eprintln!(
            "[lailaisay-app] App Store build: Carbon hotkey, clipboard output (Cmd+V to paste)."
        );
    }
    #[cfg(target_os = "windows")]
    {
        eprintln!("lailaisay (Windows). Settings + notification-area tray + WH_KEYBOARD_LL.");
        eprintln!("{WINDOWS_HOTKEY_HELP}");
        eprintln!("{WINDOWS_MICROPHONE_HELP}");
        eprintln!("{WINDOWS_PASTE_HELP}");
    }

    let mut ctx = load_app_context()?;
    // First GUI launch: persist onboarding so later starts stay in the tray.
    if let Err(e) = ctx.settings.complete_onboarding(&settings_path()) {
        tracing::warn!("could not persist hasCompletedOnboarding ({e})");
    }
    let form = SettingsForm::from_settings(&ctx.settings);
    let shared = Arc::new(Mutex::new(SharedState::from_context(ctx)));
    {
        let mut g = shared.lock().map_err(|e| anyhow!("shared lock: {e}"))?;
        g.ensure_stt();
        eprintln!("[lailaisay-app] STT: {}", g.stt_note);
        let probe = onboarding::Probe::read(g.model_ready());
        if onboarding::needs_wizard(Platform::current(), &probe, g.settings.onboarding_pending) {
            opts.show_settings = true;
        }
    }

    let (work_tx, work_rx) = mpsc::channel::<Work>();
    spawn_worker(shared.clone(), work_rx);

    let start_visible = opts.show_settings;
    let native = eframe::NativeOptions {
        viewport: crate::settings_ui::settings_viewport_builder().with_visible(start_visible),
        persist_window: false,
        ..Default::default()
    };

    let shared_for_app = shared;
    let result = eframe::run_native(
        "lailaisay",
        native,
        Box::new(move |cc| {
            install_lailaisay_visuals(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let waker: UiWaker = Arc::new(move || ctx.request_repaint());
            if let Ok(mut g) = shared_for_app.lock() {
                g.set_ui_waker(waker.clone());
            }
            // Ensure the first frame runs `did_init` even when launched hidden.
            cc.egui_ctx.request_repaint();
            Ok(Box::new(LailaisayHost::new_with_waker(
                opts,
                shared_for_app,
                work_tx,
                form,
                Some(waker),
            )))
        }),
    )
    .map_err(|e| anyhow!("eframe: {e}"));
    eprintln!("[lailaisay-app] GUI event loop returned: {result:?}");
    result
}

#[cfg(all(target_os = "macos", not(feature = "appstore")))]
const POST_PASTE_WINDOW: Duration = Duration::from_secs(12);
#[cfg(all(target_os = "macos", not(feature = "appstore")))]
const POST_PASTE_POLL: Duration = Duration::from_secs(2);

#[cfg(all(target_os = "macos", not(feature = "appstore")))]
struct PostPasteObserver {
    baseline_bundle: String,
    baseline_value: String,
    latest_value: String,
    applied_replacements: Vec<lailaisay_core::AppliedReplacement>,
    pending_ai_hunks: Vec<crate::shared::PendingAiHunk>,
    started_at: Instant,
    last_poll_at: Instant,
}

#[allow(dead_code)] // tap / delayed-start fields are live on macOS
struct LailaisayHost {
    opts: RuntimeOpts,
    shared: Arc<Mutex<SharedState>>,
    work_tx: mpsc::Sender<Work>,
    form: SettingsForm,
    settings_visible: bool,
    should_quit: bool,
    did_init: bool,
    #[cfg(target_os = "macos")]
    was_app_active: Option<bool>,
    session: Session,
    cancel_start: Arc<AtomicBool>,
    fire_tx: mpsc::Sender<Fire>,
    fire_rx: mpsc::Receiver<Fire>,
    rec_started_at: Option<Instant>,
    tail_seq: u64,
    tail_pending: Option<Option<String>>,
    download_tx: mpsc::Sender<DownloadMsg>,
    download_rx: mpsc::Receiver<DownloadMsg>,
    #[cfg(feature = "mic")]
    live: Option<lailaisay_stt::record::LiveRecorder>,
    #[cfg(target_os = "macos")]
    tap: Option<MacHotkeySource>,
    #[cfg(target_os = "windows")]
    tap: Option<WindowsEventTap>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    tray: Option<TrayIcon>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    status_item: Option<MenuItem>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    settings_id: Option<MenuId>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    quick_fix_id: Option<MenuId>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    edit_help_id: Option<MenuId>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    quit_id: Option<MenuId>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    menu_tx: mpsc::Sender<MenuEvent>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    menu_rx: mpsc::Receiver<MenuEvent>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    tray_cache: TraySyncCache,
    ui_waker: Option<UiWaker>,
    #[cfg(all(target_os = "macos", not(feature = "appstore")))]
    post_paste_observer: Option<PostPasteObserver>,
    #[cfg(all(target_os = "macos", not(feature = "appstore")))]
    last_observed_seq: u64,
    pending_is_edit: bool,
    edit_selection: Option<String>,
    onboarding_active: bool,
    onboarding_welcome_seen: bool,
    onboarding_done_screen: bool,
    trial_baseline: Option<u64>,
    probe_cache: Option<(Instant, onboarding::Probe)>,
    reminder: bool,
    onboarding_dismissed: bool,
    #[cfg(all(target_os = "macos", not(feature = "appstore")))]
    tap_retry_at: Option<Instant>,
}

impl LailaisayHost {
    #[allow(dead_code)] // kept for tests that do not construct an egui Context
    fn new(
        opts: RuntimeOpts,
        shared: Arc<Mutex<SharedState>>,
        work_tx: mpsc::Sender<Work>,
        form: SettingsForm,
    ) -> Self {
        Self::new_with_waker(opts, shared, work_tx, form, None)
    }

    fn new_with_waker(
        opts: RuntimeOpts,
        shared: Arc<Mutex<SharedState>>,
        work_tx: mpsc::Sender<Work>,
        form: SettingsForm,
        ui_waker: Option<UiWaker>,
    ) -> Self {
        let (hotkey, edit_hotkey, double_tap) = {
            let g = shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.settings.hotkey.clone(),
                g.settings.edit_hotkey.clone(),
                g.settings.use_double_tap_only,
            )
        };
        let (fire_tx, fire_rx) = mpsc::channel();
        let (download_tx, download_rx) = mpsc::channel();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let (menu_tx, menu_rx) = mpsc::channel();
        let mut form = form;
        if let Ok(g) = shared.lock() {
            form.load_dictionary(&g.dictionary);
        }
        let mut host = Self {
            settings_visible: opts.show_settings,
            should_quit: false,
            did_init: false,
            #[cfg(target_os = "macos")]
            was_app_active: None,
            session: Session::with_edit_hotkey(hotkey, double_tap, edit_hotkey),
            cancel_start: Arc::new(AtomicBool::new(false)),
            fire_tx,
            fire_rx,
            rec_started_at: None,
            tail_seq: 0,
            tail_pending: None,
            download_tx,
            download_rx,
            opts,
            shared,
            work_tx,
            form,
            #[cfg(feature = "mic")]
            live: None,
            #[cfg(target_os = "macos")]
            tap: None,
            #[cfg(target_os = "windows")]
            tap: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            tray: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            status_item: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            settings_id: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            quick_fix_id: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            edit_help_id: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            quit_id: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            menu_tx,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            menu_rx,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            tray_cache: TraySyncCache::default(),
            ui_waker,
            #[cfg(all(target_os = "macos", not(feature = "appstore")))]
            post_paste_observer: None,
            #[cfg(all(target_os = "macos", not(feature = "appstore")))]
            last_observed_seq: 0,
            pending_is_edit: false,
            edit_selection: None,
            onboarding_active: false,
            onboarding_welcome_seen: false,
            onboarding_done_screen: false,
            trial_baseline: None,
            probe_cache: None,
            reminder: false,
            onboarding_dismissed: std::env::var("TOK_INITIAL_PANE")
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false),
            #[cfg(all(target_os = "macos", not(feature = "appstore")))]
            tap_retry_at: None,
        };
        host.refresh_onboarding();
        host
    }

    #[allow(dead_code)] // tray 「開啟設定」 on macOS / Windows; Linux starts visible
    fn open_settings(&mut self, ctx: &egui::Context) {
        self.open_settings_at(ctx, None);
    }

    #[allow(dead_code)] // tray 「修正上一句並學習…」 opens Dict pane directly
    fn open_settings_at(
        &mut self,
        ctx: &egui::Context,
        pane: Option<crate::settings_ui::SettingsSection>,
    ) {
        // Hiding the window does not stop the worker. Keep its progress and
        // selection so reopening cannot start a second write to the same file.
        if !self.form.downloading {
            if let Ok(g) = self.shared.lock() {
                self.form = SettingsForm::from_settings(&g.settings);
                self.form.load_dictionary(&g.dictionary);
            }
        }
        if let Some(p) = pane {
            self.form.pane = p;
            self.onboarding_dismissed = true;
        }
        self.refresh_onboarding();
        self.settings_visible = true;
        #[cfg(target_os = "macos")]
        {
            self.was_app_active = None;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Hide-to-tray: `orderOut` / `Visible(false)`, not OS miniaturize.
    /// Dock reactivation and HUD `orderFront` restore miniaturized windows.
    fn hide_settings_to_tray(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        self.settings_visible = false;
    }

    fn handle_form_action(&mut self, action: FormAction) {
        match action {
            FormAction::None => {}
            FormAction::Save => self.save_settings(),
            FormAction::DownloadCatalog => self.start_catalog_download(),
            FormAction::Quit => {
                eprintln!("[lailaisay-app] exit requested: settings Quit button");
                self.should_quit = true;
            }
            FormAction::SaveDictionary => {
                let _ = self.save_dictionary();
            }
            FormAction::PromoteLast => self.promote_last_correction(),
            FormAction::RefreshOllama => {
                // Only reachable from the polish pane; guarded so the App
                // Store build never contacts Ollama even in principle.
                if crate::settings_ui::ai_polish_supported() {
                    self.refresh_ollama_models();
                }
            }
            FormAction::CopyLastRaw => self.copy_last_raw(),
            FormAction::RevealDictionary => self.reveal_dictionary(),
            FormAction::ReloadDictionary => self.reload_dictionary(),
            FormAction::ImportDictionary => self.import_dictionary(),
            FormAction::ExportDictionary => self.export_dictionary(),
            FormAction::ApplyQuickFix => self.apply_quick_fix(),
            FormAction::SuppressLearned(id) => self.suppress_learned_entry(id),
        }
    }

    fn copy_last_raw(&mut self) {
        let raw = self
            .shared
            .lock()
            .map(|g| g.last_stt.clone())
            .unwrap_or_default();
        if raw.trim().is_empty() {
            self.form.save_message = "尚無生稿。請先說一次。".into();
            return;
        }
        match lailaisay_paste::copy_text(&raw) {
            Ok(()) => self.form.save_message = "已複製生稿".into(),
            Err(e) => self.form.save_message = format!("複製失敗：{e}"),
        }
    }

    fn refresh_ollama_models(&mut self) {
        self.form.ollama_refresh_message = "正在查詢 Ollama /api/tags…".into();
        match lailaisay_enhance::list_ollama_models_blocking(None) {
            Ok(models) => {
                self.form.ollama_reachable = Some(true);
                if models.is_empty() {
                    self.form.ollama_models.clear();
                    self.form.ollama_refresh_message =
                        "Ollama 已連線，但 /api/tags 沒有模型。可手動輸入 selectedAiModel。".into();
                } else {
                    self.form.ollama_models = models;
                    self.form.ollama_refresh_message =
                        format!("已載入 {} 個 Ollama 模型", self.form.ollama_models.len());
                }
            }
            Err(e) => {
                self.form.ollama_reachable = Some(false);
                self.form.ollama_models.clear();
                self.form.ollama_refresh_message = format!("Ollama 未連線（維持文字欄）：{e}");
            }
        }
    }

    fn save_dictionary(&mut self) -> bool {
        let dict = self.form.dictionary.clone();
        match dict.save_path(&lailaisay_core::custom_words_path()) {
            Ok(()) => {
                if let Ok(mut g) = self.shared.lock() {
                    g.dictionary = dict;
                }
                self.form.save_message = format!(
                    "已儲存辭典，共 {} 條規則",
                    self.form.dictionary.entries.len()
                );
                true
            }
            Err(e) => {
                if let Ok(g) = self.shared.lock() {
                    self.form.load_dictionary(&g.dictionary);
                }
                self.form.save_message = format!("辭典儲存失敗：{e}（已保留原規則）");
                false
            }
        }
    }

    fn apply_dictionary(&mut self, dict: lailaisay_core::CustomWordDictionary, message: String) {
        self.form.load_dictionary(&dict);
        self.form.dictionary_undo = None;
        if let Ok(mut g) = self.shared.lock() {
            g.dictionary = dict;
        }
        self.form.save_message = message;
    }

    fn reload_dictionary(&mut self) {
        match reload_dictionary_from_disk() {
            Ok(DictionaryReload::Loaded(dict)) => {
                let n = dict.entries.len();
                self.apply_dictionary(dict, format!("已重新載入，目前 {n} 條規則"));
            }
            Ok(DictionaryReload::Missing) => {
                self.apply_dictionary(
                    lailaisay_core::CustomWordDictionary::default(),
                    "找不到字典檔，已載入 0 條規則".into(),
                );
            }
            Err(e) => self.form.save_message = e,
        }
    }

    fn reveal_dictionary(&mut self) {
        match reveal_dictionary_in_file_manager(
            &lailaisay_core::custom_words_path(),
            &self.form.dictionary,
        ) {
            Ok(RevealOutcome::Revealed) => {
                self.form.save_message = "已在 Finder 顯示".into();
            }
            Ok(RevealOutcome::CreatedAndRevealed) => {
                self.form.save_message = "已建立字典檔並在 Finder 顯示".into();
            }
            Err(e) => self.form.save_message = e,
        }
    }

    fn import_dictionary(&mut self) {
        let Some(path) = pick_json_file("匯入自訂辭典", false)
            .or_else(|| fallback_json_path(&self.form.dict_file_path, true))
        else {
            if cfg!(target_os = "linux") {
                self.form.save_message = "未選擇檔案。可貼上 JSON 路徑後再按匯入。".into();
            }
            return;
        };
        match load_imported_dictionary(&path) {
            Ok(imported) => {
                self.form.dictionary_undo = Some(self.form.dictionary.clone());
                let stats = self.form.dictionary.merge_by_original(imported);
                if self.save_dictionary() {
                    self.form.save_message = format!(
                        "已匯入並合併，新增 {} 條、更新 {} 條",
                        stats.added, stats.updated
                    );
                }
            }
            Err(e) => self.form.save_message = e,
        }
    }

    fn export_dictionary(&mut self) {
        let Some(path) = pick_json_file("匯出自訂辭典", true)
            .or_else(|| fallback_json_path(&self.form.dict_file_path, false))
        else {
            if cfg!(target_os = "linux") {
                self.form.save_message = "未選擇檔案。可貼上儲存路徑後再按匯出。".into();
            }
            return;
        };
        match self.form.dictionary.save_path(&path) {
            Ok(()) => {
                self.form.save_message = format!("已匯出 {}", path.display());
            }
            Err(e) => self.form.save_message = format!("匯出失敗：{e}"),
        }
    }

    fn promote_last_correction(&mut self) {
        let (stt, final_text) = {
            let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (g.last_stt.clone(), g.last_final.clone())
        };
        if stt.is_empty() || final_text.is_empty() || stt == final_text {
            self.form.save_message = "尚無 STT→定稿可加入。請先說一次。".into();
            return;
        }
        let hunks = lailaisay_core::learnable_substitutions(&stt, &final_text);
        if !hunks.is_empty() {
            self.form.dictionary_undo = Some(self.form.dictionary.clone());
            for h in hunks {
                let mut e = lailaisay_core::CustomWordEntry::replacement(h.original, h.corrected);
                e.source = lailaisay_core::EntrySource::Learned;
                self.form.dictionary.add_entry(e);
            }
            self.save_dictionary();
        } else if let Some((orig, corr)) = lailaisay_core::infer_substitution(&stt, &final_text) {
            let mut e = lailaisay_core::CustomWordEntry::replacement(orig, corr);
            e.source = lailaisay_core::EntrySource::Learned;
            self.form.dictionary_undo = Some(self.form.dictionary.clone());
            self.form.dictionary.add_entry(e);
            self.save_dictionary();
        } else {
            self.form.save_message = "上次變更不是明確的單一代換。".into();
        }
    }

    fn apply_quick_fix(&mut self) {
        let draft = self.form.quick_fix_draft.trim().to_string();
        if draft.is_empty() {
            return;
        }
        let (last_final, applied_repls, app_bundle, pcm, max_clips, save_corpus_setting) = {
            let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.last_final.clone(),
                g.last_applied_replacements.clone(),
                g.last_app_bundle.clone(),
                g.last_pcm_16k.clone(),
                g.settings.personal_corpus_max_clips,
                g.settings.save_personal_corpus,
            )
        };
        if last_final.trim().is_empty() || draft == last_final.trim() {
            self.form.save_message = "文字未變更。".into();
            return;
        }

        let hunks = lailaisay_core::extract_aligned_hunks(last_final.trim(), &draft);
        let mut store = lailaisay_core::CorrectionStore::load_default();
        self.form.dictionary_undo = Some(self.form.dictionary.clone());
        let mut reverted = 0usize;
        let mut learned_events = 0usize;

        for h in &hunks {
            let is_revert = applied_repls.iter().any(|ar| {
                ar.source == lailaisay_core::EntrySource::Learned
                    && ar.replacement == h.original
                    && ar.original == h.corrected
            });
            if is_revert {
                if store.revert_and_suppress(
                    &h.corrected,
                    &h.original,
                    "quick_fix_revert",
                    &mut self.form.dictionary,
                ) {
                    reverted += 1;
                }
            } else if store
                .record_evidence(lailaisay_core::EvidenceEvent {
                    original: &h.original,
                    corrected: &h.corrected,
                    source: lailaisay_core::CorrectionSignalSource::UserExplicit,
                    stt_min_prob: None,
                    app_bundle: app_bundle.as_deref(),
                })
                .is_some()
            {
                learned_events += 1;
            }
        }
        let promo = store.promote_ready_tiered(&mut self.form.dictionary);
        let _ = store.save_default();
        self.save_dictionary();

        let _ = lailaisay_paste::copy_text(&draft);
        if let Ok(mut g) = self.shared.lock() {
            g.last_final = draft.clone();
            g.pending_ai_hunks.clear();
        }
        self.form.quick_fix_source = draft.clone();

        let mut corpus_note = String::new();
        if (self.form.quick_fix_save_corpus || save_corpus_setting) && pcm.is_some() {
            if let Some(samples) = pcm.as_deref() {
                if crate::shared::append_personal_corpus_entry(
                    samples,
                    &draft,
                    max_clips,
                    &["quick_fix"],
                )
                .is_ok()
                {
                    corpus_note = "；已存入本機語料".into();
                }
            }
        }

        self.form.save_message = if reverted > 0 {
            format!(
                "已複製修正文字，停用並封鎖 {reverted} 條誤學規則、學習 {} 條規則{corpus_note}",
                promo.total().max(learned_events)
            )
        } else if promo.total() > 0 || learned_events > 0 {
            format!(
                "已複製修正文字，並學習 {} 條規則{corpus_note}",
                promo.total().max(learned_events)
            )
        } else {
            format!("已複製修正文字（無符合近音規則）{corpus_note}")
        };
    }

    fn suppress_learned_entry(&mut self, id: uuid::Uuid) {
        let Some(entry) = self
            .form
            .dictionary
            .entries
            .iter()
            .find(|e| e.id == id)
            .cloned()
        else {
            return;
        };
        self.form.dictionary_undo = Some(self.form.dictionary.clone());
        let mut store = lailaisay_core::CorrectionStore::load_default();
        store.revert_and_suppress(
            &entry.original,
            &entry.replacement,
            "user_suppressed",
            &mut self.form.dictionary,
        );
        self.form.dictionary.disable_entry(id);
        let _ = store.save_default();
        self.save_dictionary();
        self.form.save_message = format!(
            "已停用並封鎖「{} → {}」，不會再自動重學",
            entry.original, entry.replacement
        );
    }

    fn save_settings(&mut self) {
        if let Some(error) = self.form.validation_error() {
            self.form.save_message = format!("儲存失敗：{error}");
            return;
        }
        let mut settings = {
            let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            g.settings.clone()
        };
        let old_model = settings.selected_whisper_model.clone();
        let old_hotkey = settings.hotkey.clone();
        let old_edit = settings.edit_hotkey.clone();
        let old_double = settings.use_double_tap_only;
        self.form.apply_to(&mut settings);
        if let Some(m) = settings.selected_whisper_model.as_deref() {
            if self.form.selected_model.trim() != m {
                self.form.selected_model = m.to_string();
            }
        }
        match settings.save_path(&settings_path()) {
            Ok(()) => {
                let model_changed = settings.selected_whisper_model != old_model;
                let hotkey_changed = settings.hotkey != old_hotkey
                    || settings.edit_hotkey != old_edit
                    || settings.use_double_tap_only != old_double;
                {
                    let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                    g.settings = settings.clone();
                    g.dictionary = self.form.dictionary.clone();
                }

                if hotkey_changed && !self.session.recording {
                    self.session = Session::with_edit_hotkey(
                        settings.hotkey.clone(),
                        settings.use_double_tap_only,
                        settings.edit_hotkey.clone(),
                    );
                } else if hotkey_changed {
                    self.session.processor.hotkey = settings.hotkey.clone();
                    self.session.processor.use_double_tap_only = settings.use_double_tap_only;
                    self.session.edit_processor.hotkey = settings.edit_hotkey.clone();
                }
                #[cfg(target_os = "macos")]
                {
                    apply_activation_policy(settings.show_dock_icon);
                }
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                {
                    if let Some(tap) = self.tap.as_mut() {
                        tap.set_hotkey(settings.hotkey.clone(), settings.use_double_tap_only);
                        if crate::settings_ui::speak_to_edit_supported() {
                            tap.set_edit_hotkey(settings.edit_hotkey.clone());
                        }
                    }
                }
                #[cfg(all(target_os = "macos", feature = "appstore"))]
                {
                    if let Some(err) = self.tap.as_ref().and_then(|t| t.last_error()) {
                        self.form.save_message = format!("已儲存設定，但熱鍵未生效：{err}");
                        set_shared_status(&self.shared, "hotkey unavailable");
                        self.form.mark_clean();
                        return;
                    }
                }
                if model_changed {
                    let _ = self.work_tx.send(Work::ReloadModel);
                    self.form.download_message = "正在背景載入所選模型，完成後即可使用。".into();
                }
                // Dictionary SaveDictionary / PromoteLast do not call this.
                self.form.mark_clean();
                self.form.save_message = "已儲存設定".into();
            }
            Err(e) => {
                self.form.save_message = format!("儲存失敗：{e}");
            }
        }
    }

    fn start_catalog_download(&mut self) {
        if self.form.downloading {
            return;
        }
        let Some(entry) = self.form.catalog_entry() else {
            return;
        };
        let selected_at_start = self.form.selected_model.clone();
        self.form.downloading = true;
        self.form.download_message = format!("正在下載 {}…", entry.label);
        self.form.download_progress = None;
        let tx = self.download_tx.clone();
        let waker = self.ui_waker.clone();
        thread::spawn(move || {
            let result = download_catalog_model_with(entry.id, |progress| {
                let _ = tx.send(DownloadMsg::Progress(progress));
                if let Some(ref w) = waker {
                    w();
                }
            });
            let _ = tx.send(DownloadMsg::Done {
                selected_at_start,
                result,
            });
            if let Some(ref w) = waker {
                w();
            }
        });
    }

    /// Drain progress ticks and the final result. Progress frames arrive every
    /// 200 ms; the bar repaints on the host's normal frame loop.
    fn poll_download(&mut self) {
        loop {
            match self.download_rx.try_recv() {
                Ok(DownloadMsg::Progress(progress)) => {
                    self.form.download_progress = Some(progress);
                }
                Ok(DownloadMsg::Done {
                    selected_at_start,
                    result,
                }) => {
                    self.form.download_progress = None;
                    self.finish_download(&selected_at_start, result);
                    return;
                }
                Err(_) => return,
            }
        }
    }

    fn finish_download(
        &mut self,
        selected_at_start: &str,
        result: Result<std::path::PathBuf, String>,
    ) {
        self.form.downloading = false;
        match result {
            Ok(path) => {
                // With no usable model loaded, activate the download right
                // away so the next hold-to-talk works without a separate
                // 儲存設定 step. Never auto-save other pending edits.
                let clean = !self.form.is_dirty();
                if !self.form.select_download(selected_at_start, &path) {
                    return;
                }
                let (activate, retry) = {
                    let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        clean && g.stt_is_placeholder(),
                        g.needs_reload_after_download(&path),
                    )
                };
                if retry {
                    let _ = self.work_tx.send(Work::ReloadModel);
                    self.form.download_message = "下載完成，正在重新載入所選模型。".into();
                } else if activate {
                    self.save_settings();
                    self.form.download_message = format!(
                        "已下載並啟用 {}，背景載入完成後即可按住說話。",
                        path.display()
                    );
                } else {
                    self.form.download_message =
                        format!("已下載 {}，按「儲存設定」後啟用。", path.display());
                }
            }
            Err(e) => {
                self.form.download_message = format!("下載失敗：{e}");
            }
        }
    }

    /// Permissions and model readiness, re-read at most every 500 ms (the TCC
    /// probes call into the OS).
    fn onboarding_probe(&mut self) -> onboarding::Probe {
        if let Some((at, probe)) = self.probe_cache {
            if at.elapsed() < Duration::from_millis(500) {
                return probe;
            }
        }
        let ready = self.shared.lock().map(|g| g.model_ready()).unwrap_or(false);
        let probe = onboarding::Probe::read(ready);
        self.probe_cache = Some((Instant::now(), probe));
        probe
    }

    fn trial_pending(&self) -> bool {
        self.shared
            .lock()
            .map(|g| g.settings.onboarding_pending)
            .unwrap_or(false)
    }

    /// Decide whether the wizard is owed (launch, tray 開啟設定).
    fn refresh_onboarding(&mut self) {
        let probe = self.onboarding_probe();
        let needed = onboarding::needs_wizard(Platform::current(), &probe, self.trial_pending());
        self.onboarding_active = onboarding::wizard_should_open(needed, self.onboarding_dismissed);
        self.onboarding_done_screen = false;
        self.trial_baseline = None;
        self.reminder = false;
        if self.onboarding_active && !self.form.downloading {
            self.form.selected_catalog_id = onboarding::recommended_model_id().to_string();
        }
    }

    /// The step on screen. `None` is the 完成 screen.
    fn onboarding_step(&mut self) -> Option<Step> {
        if self.onboarding_done_screen {
            return None;
        }
        let probe = self.onboarding_probe();
        let steps = onboarding::remaining_steps(
            Platform::current(),
            &probe,
            self.trial_pending(),
            self.onboarding_welcome_seen,
        );
        match steps.first().copied() {
            Some(step) => Some(step),
            None => {
                self.onboarding_done_screen = true;
                None
            }
        }
    }

    fn hotkey_live(&self) -> bool {
        #[cfg(all(target_os = "macos", feature = "appstore"))]
        {
            self.tap.as_ref().is_some_and(|t| t.last_error().is_none())
        }
        #[cfg(all(target_os = "macos", not(feature = "appstore")))]
        {
            self.tap.is_some()
        }
        #[cfg(target_os = "windows")]
        {
            self.tap.is_some()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            true
        }
    }

    /// Per-frame: retry the hotkey tap once permissions arrive, detect a
    /// passed trial, keep the tray reminder current.
    fn poll_onboarding(&mut self) {
        if !self.onboarding_active
            && !self.reminder
            && self.hotkey_live()
            && !self.settings_visible
            && !self.trial_pending()
        {
            return;
        }
        // Before any early return: a wizard closed with the window's X still
        // owes setup, so the tray has to keep saying 需要設定.
        let probe = self.onboarding_probe();
        self.reminder = onboarding::needs_wizard(Platform::current(), &probe, self.trial_pending());
        #[cfg(all(target_os = "macos", not(feature = "appstore")))]
        if self.opts.enable_tap && self.tap.is_none() {
            let due = self.tap_retry_at.map_or(true, |at| Instant::now() >= at);
            if due
                && probe.accessibility == lailaisay_input::GrantStatus::Granted
                && probe.input_monitoring == lailaisay_input::GrantStatus::Granted
            {
                self.tap_retry_at = Some(Instant::now() + Duration::from_secs(3));
                self.start_macos_tap();
            }
        }
        if !self.onboarding_active {
            return;
        }
        if self.onboarding_done_screen {
            return;
        }
        if self.onboarding_step() != Some(Step::Trial) {
            self.trial_baseline = None;
            return;
        }
        let (count, last_final, from_edit) = match self.shared.lock() {
            Ok(g) => (g.utterance_count, g.last_final.clone(), g.last_utterance_from_edit),
            Err(_) => return,
        };
        let baseline = *self.trial_baseline.get_or_insert(count);
        if onboarding::trial_passed(baseline, count, &last_final, from_edit) {
            if let Ok(mut g) = self.shared.lock() {
                if let Err(e) = g.settings.finish_onboarding(&settings_path()) {
                    tracing::warn!("could not persist onboarding completion ({e})");
                }
            }
            self.onboarding_done_screen = true;
            self.probe_cache = None;
        }
    }

    fn handle_onboarding_action(&mut self, ctx: &egui::Context, action: OnboardingAction) {
        match action {
            OnboardingAction::None => {}
            OnboardingAction::Next => self.onboarding_welcome_seen = true,
            OnboardingAction::Download => self.start_catalog_download(),
            OnboardingAction::UseModel(path) => {
                self.form.selected_model = path;
                self.save_settings();
                // save_settings reloads only when the path changed; retry the
                // same (possibly broken) file explicitly.
                let _ = self.work_tx.send(Work::ReloadModel);
                self.probe_cache = None;
            }
            OnboardingAction::Relaunch => {
                #[cfg(target_os = "macos")]
                match crate::macos_runtime::relaunch_app() {
                    Ok(()) => self.should_quit = true,
                    Err(e) => {
                        self.form.permissions_open_message = format!("無法重新啟動：{e}");
                    }
                }
            }
            OnboardingAction::Later | OnboardingAction::Finish => {
                if action == OnboardingAction::Later {
                    self.onboarding_dismissed = true;
                }
                self.onboarding_active = false;
                self.onboarding_done_screen = false;
                self.probe_cache = None;
                if self.tray_is_up() {
                    self.hide_settings_to_tray(ctx);
                }
            }
        }
    }

    fn poll_session(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            // Drain the tap first so `self.tap` is not borrowed while we
            // mutate `self.session` / call `apply_session_action`.
            let pending = match self.tap.as_mut() {
                Some(tap) => drain_tap_messages(|| tap.recv_message()),
                None => Vec::new(),
            };
            for msg in pending {
                let action = if msg.edit_output.is_some() && !self.session.recording {
                    self.session
                        .handle_edit_output(msg.edit_output, msg.edit_state.unwrap_or(msg.state))
                } else {
                    self.session.handle_output(msg.output, msg.state)
                };
                self.apply_session_action(action);
            }
        }
        while let Ok(fire_msg) = self.fire_rx.try_recv() {
            match fire_msg {
                Fire::DelayedStart => {
                    if !delayed_start_still_wanted(self.cancel_start.load(Ordering::SeqCst)) {
                        continue;
                    }
                    self.session.recording = true;
                    self.session.pending_start = false;
                    if self.rec_started_at.is_none() {
                        self.rec_started_at = Some(Instant::now());
                    }
                    #[cfg(feature = "mic")]
                    if self.live.is_none() {
                        self.begin_recording();
                    }
                    #[cfg(not(feature = "mic"))]
                    self.begin_recording();
                }
                Fire::TailStop(seq) => {
                    if tail_stop_still_valid(seq, self.tail_seq) {
                        self.flush_pending_tail();
                        self.sync_status_feedback();
                    }
                }
            }
        }
    }

    #[allow(dead_code)] // hotkey path on macOS / Windows
    fn flush_pending_tail(&mut self) {
        if let Some(edit_sel) = self.tail_pending.take() {
            self.tail_seq = self.tail_seq.wrapping_add(1);
            stop_and_dispatch(
                &self.work_tx,
                &self.shared,
                &mut self.rec_started_at,
                0.0,
                edit_sel,
                #[cfg(feature = "mic")]
                &mut self.live,
            );
        }
    }

    #[allow(dead_code)] // CGEvent tap → session on macOS
    fn apply_session_action(&mut self, action: SessionAction) {
        match action {
            SessionAction::ArmDelayedStart => {
                #[cfg(all(target_os = "macos", not(feature = "appstore")))]
                self.flush_post_paste_observer();
                self.flush_pending_tail();
                self.pending_is_edit = self.session.recording_edit;
                // Open capture immediately on key-down so the first 200ms syllable
                // is never lost; CancelDelayedStart discards it if double-tap cancels.
                self.show_hold_feedback();
                if self.pending_is_edit && !self.capture_edit_selection() {
                    self.session.recording = false;
                    self.session.pending_start = false;
                    self.session.recording_edit = false;
                    self.sync_status_feedback();
                    return;
                }
                self.capture_paste_target();
                self.rec_started_at = Some(Instant::now());
                self.begin_recording();
                self.cancel_start.store(false, Ordering::SeqCst);
                let cancel = self.cancel_start.clone();
                let fire = self.fire_tx.clone();
                let waker = self.ui_waker.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs_f64(RECORD_START_DELAY_SECS));
                    if !cancel.load(Ordering::SeqCst) {
                        let _ = fire.send(Fire::DelayedStart);
                        if let Some(ref w) = waker {
                            w();
                        }
                    }
                });
            }
            SessionAction::CancelDelayedStart => {
                self.cancel_start.store(true, Ordering::SeqCst);
                self.tail_seq = self.tail_seq.wrapping_add(1);
                self.tail_pending = None;
                self.rec_started_at = None;
                #[cfg(feature = "mic")]
                if let Some(r) = self.live.take() {
                    r.cancel();
                }
                if let Ok(mut g) = self.shared.lock() {
                    g.last_pcm_16k = None;
                }
                set_shared_status(&self.shared, "idle");
                self.sync_status_feedback();
            }
            SessionAction::StartNow => {
                #[cfg(all(target_os = "macos", not(feature = "appstore")))]
                self.flush_post_paste_observer();
                self.flush_pending_tail();
                self.pending_is_edit = self.session.recording_edit;
                self.show_hold_feedback();
                if self.pending_is_edit && !self.capture_edit_selection() {
                    self.session.recording = false;
                    self.session.recording_edit = false;
                    self.sync_status_feedback();
                    return;
                }
                self.capture_paste_target();
                self.cancel_start.store(true, Ordering::SeqCst);
                self.rec_started_at = Some(Instant::now());
                #[cfg(feature = "mic")]
                if self.live.is_none() {
                    self.begin_recording();
                }
                #[cfg(not(feature = "mic"))]
                self.begin_recording();
            }
            SessionAction::Stop => {
                self.cancel_start.store(true, Ordering::SeqCst);
                let minimum = self
                    .shared
                    .lock()
                    .map(|g| g.settings.minimum_key_time)
                    .unwrap_or(0.2);
                self.end_recording(minimum);
                self.sync_status_feedback();
            }
            SessionAction::Cancel => {
                self.cancel_start.store(true, Ordering::SeqCst);
                self.tail_seq = self.tail_seq.wrapping_add(1);
                self.tail_pending = None;
                self.rec_started_at = None;
                #[cfg(feature = "mic")]
                if let Some(r) = self.live.take() {
                    r.cancel();
                }
                if let Ok(mut g) = self.shared.lock() {
                    g.last_pcm_16k = None;
                }
                set_shared_status(&self.shared, "idle");
                self.sync_status_feedback();
            }
            SessionAction::None => {}
        }
    }

    fn capture_paste_target(&mut self) {
        #[allow(unused_mut)] // NSWorkspace fill is macOS-only
        let mut target = lailaisay_paste::capture_frontmost_target().unwrap_or_default();
        #[cfg(target_os = "macos")]
        if target.bundle_id.is_empty() {
            if let Some((bid, name)) = workspace_frontmost() {
                target.bundle_id = bid;
                if target.app_name.is_none() && !name.is_empty() {
                    target.app_name = Some(name);
                }
            }
        }
        if target.is_empty() {
            eprintln!("[lailaisay-app] paste target at hotkey-down: (none)");
            if let Ok(mut g) = self.shared.lock() {
                g.paste_target = None;
            }
            return;
        }
        eprintln!("[lailaisay-app] paste target at hotkey-down: {target}");
        if let Ok(mut g) = self.shared.lock() {
            g.paste_target = Some(target);
        }
    }

    fn capture_edit_selection(&mut self) -> bool {
        match lailaisay_paste::read_selected_text() {
            Ok(Some(s)) if !s.trim().is_empty() => {
                self.edit_selection = Some(s);
                set_shared_status(&self.shared, "speak-to-edit recording");
                true
            }
            _ => {
                set_shared_status(&self.shared, "Speak to Edit: no selection");
                self.edit_selection = None;
                false
            }
        }
    }

    fn show_hold_feedback(&mut self) {
        if let Some(status) = self.session.hold_feedback_status() {
            set_shared_status(&self.shared, status);
        } else {
            set_shared_status(
                &self.shared,
                crate::session::armed_hold_status(self.pending_is_edit),
            );
        }
        self.sync_status_feedback();
    }

    fn sync_status_feedback(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        self.sync_tray_status();
    }

    fn tray_is_up(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            self.tray.is_some()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            false
        }
    }

    fn begin_recording(&mut self) {
        let missing = self
            .shared
            .lock()
            .map(|g| g.paste_target.is_none())
            .unwrap_or(true);
        if missing {
            self.capture_paste_target();
        }
        // Status + tray first so set_icon is not stuck behind cpal device open.
        // LiveRecorder / cpal Stream is !Send on macOS — open on this thread.
        self.show_hold_feedback();
        #[cfg(feature = "mic")]
        self.open_mic_on_ui_thread();
    }

    /// After tray/status is already Active. Blocks this thread on device open;
    /// does not move the recorder across threads.
    #[cfg(feature = "mic")]
    fn open_mic_on_ui_thread(&mut self) {
        if let Some(old) = self.live.take() {
            let _ = old.stop();
        }
        match start_live_recorder_on_this_thread() {
            Ok(rec) => self.live = Some(rec),
            Err(e) => {
                tracing::error!("mic start: {e}");
                set_shared_status(&self.shared, "mic error");
                self.sync_status_feedback();
            }
        }
    }

    #[allow(dead_code)] // hotkey release on macOS / Windows
    fn end_recording(&mut self, minimum: f64) {
        let edit_sel = if self.pending_is_edit {
            self.edit_selection.take()
        } else {
            None
        };
        self.pending_is_edit = false;
        let elapsed = self
            .rec_started_at
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        if elapsed > 0.0 && elapsed < minimum {
            tracing::info!("discarded hold shorter than minimum_key_time ({elapsed:.2}s)");
            self.rec_started_at = None;
            #[cfg(feature = "mic")]
            if let Some(r) = self.live.take() {
                r.cancel();
            }
            set_shared_status(&self.shared, "idle");
            return;
        }
        set_shared_status(&self.shared, "transcribing");
        self.tail_seq = self.tail_seq.wrapping_add(1);
        let seq = self.tail_seq;
        self.tail_pending = Some(edit_sel);
        let fire = self.fire_tx.clone();
        let waker = self.ui_waker.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(TAIL_HANGOVER_MS));
            let _ = fire.send(Fire::TailStop(seq));
            if let Some(ref w) = waker {
                w();
            }
        });
    }

    #[cfg(target_os = "macos")]
    #[cfg(all(target_os = "macos", not(feature = "appstore")))]
    fn start_macos_tap(&mut self) {
        let (hotkey, edit_hotkey, double_tap) = {
            let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.settings.hotkey.clone(),
                g.settings.edit_hotkey.clone(),
                g.settings.use_double_tap_only,
            )
        };
        match MacOsEventTap::with_processor(HotKeyProcessor::new(hotkey.clone(), double_tap)) {
            Ok(t) => {
                t.set_hotkey(hotkey, double_tap);
                t.set_edit_hotkey(edit_hotkey);
                if let Some(w) = self.ui_waker.clone() {
                    t.set_waker(w);
                }
                self.tap = Some(t);
                set_shared_status(&self.shared, "idle");
                eprintln!("[lailaisay-app] CGEvent tap running. Default/settings hotkey active.");
            }
            Err(e) => {
                eprintln!("[lailaisay-app] hotkey tap disabled: {e}");
                eprintln!(
                    "[lailaisay-app] tray stays up. Grant Accessibility + Input Monitoring, then Quit and relaunch."
                );
                set_shared_status(&self.shared, "needs Accessibility");
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn init_macos(&mut self, ctx: &egui::Context) {
        let show_dock = {
            let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            g.settings.show_dock_icon
        };
        apply_activation_policy(show_dock);
        self.attach_tray();
        if self.settings_visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        // Ask for microphone consent up front so the app is listed under
        // Privacy & Security → Microphone before the first recording. macOS
        // only shows the dialog while the decision is NotDetermined.
        if lailaisay_input::should_request_microphone(lailaisay_input::microphone_grant()) {
            lailaisay_input::request_microphone_access();
        }

        if self.opts.enable_tap {
            #[cfg(feature = "appstore")]
            let (hotkey, edit_hotkey, double_tap) = {
                let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.settings.hotkey.clone(),
                    g.settings.edit_hotkey.clone(),
                    g.settings.use_double_tap_only,
                )
            };
            #[cfg(not(feature = "appstore"))]
            self.start_macos_tap();
            #[cfg(feature = "appstore")]
            match MacOsCarbonHotkey::with_processor(HotKeyProcessor::new(
                hotkey.clone(),
                double_tap,
            )) {
                Ok(mut t) => {
                    t.set_hotkey(hotkey.clone(), double_tap);
                    if let Some(w) = self.ui_waker.clone() {
                        t.set_waker(w);
                    }
                    // Speak-to-Edit needs Accessibility; not in the sandbox.
                    let _ = edit_hotkey;
                    match t.last_error() {
                        None => {
                            set_shared_status(&self.shared, "idle");
                            eprintln!(
                                "[lailaisay-app] Carbon hotkey registered ({hotkey}); sandbox build, clipboard output."
                            );
                        }
                        Some(err) => {
                            eprintln!("[lailaisay-app] Carbon hotkey not registered: {err}");
                            set_shared_status(&self.shared, "hotkey unavailable");
                        }
                    }
                    self.tap = Some(t);
                }
                Err(e) => {
                    eprintln!("[lailaisay-app] Carbon hotkey handler failed: {e}");
                    set_shared_status(&self.shared, "hotkey unavailable");
                }
            }
        } else {
            eprintln!("[lailaisay-app] --no-tap: tray only, no CGEvent tap.");
            set_shared_status(&self.shared, "no-tap");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn attach_tray(&mut self) {
        match build_tray() {
            Ok((t, status_i, sid, qfid, eid, qid)) => {
                self.tray = Some(t);
                self.status_item = Some(status_i);
                self.settings_id = Some(sid);
                self.quick_fix_id = Some(qfid);
                self.edit_help_id = Some(eid);
                self.quit_id = Some(qid);
                if let Some(w) = self.ui_waker.clone() {
                    install_menu_forwarder(self.menu_tx.clone(), w);
                }
            }
            Err(e) => {
                eprintln!("============================================================");
                eprintln!("[lailaisay-app] MENU EXTRA / TRAY FAILED: {e}");
                eprintln!("[lailaisay-app] There is no status-item menu. Settings is opening");
                eprintln!("[lailaisay-app] so you are not left with a blank window.");
                eprintln!("[lailaisay-app] Close Settings quits when the tray is missing.");
                eprintln!("============================================================");
                self.settings_visible = true;
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn init_windows(&mut self, ctx: &egui::Context) {
        self.attach_tray();
        if self.settings_visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        if self.opts.enable_tap {
            let (hotkey, edit_hotkey, double_tap) = {
                let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.settings.hotkey.clone(),
                    g.settings.edit_hotkey.clone(),
                    g.settings.use_double_tap_only,
                )
            };
            match WindowsEventTap::with_processor(HotKeyProcessor::new(hotkey.clone(), double_tap))
            {
                Ok(t) => {
                    t.set_hotkey(hotkey, double_tap);
                    t.set_edit_hotkey(edit_hotkey);
                    if let Some(w) = self.ui_waker.clone() {
                        t.set_waker(w);
                    }
                    self.tap = Some(t);
                    set_shared_status(&self.shared, "idle");
                    eprintln!(
                        "[lailaisay-app] WH_KEYBOARD_LL running. Hold the settings hotkey (Win+Shift+Space by default)."
                    );
                }
                Err(e) => {
                    eprintln!("[lailaisay-app] keyboard hook disabled: {e}");
                    eprintln!(
                        "[lailaisay-app] tray stays up. Allow lailaisay in antivirus / ransomware protection, then 結束 lailaisay and relaunch."
                    );
                    set_shared_status(&self.shared, "hook failed");
                }
            }
        } else {
            eprintln!("[lailaisay-app] --no-tap: tray + Settings only, no WH_KEYBOARD_LL.");
            set_shared_status(&self.shared, "no-tap");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn poll_tray_menu(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        while let Ok(ev) = self.menu_rx.try_recv() {
            events.push(ev);
        }
        let rx = MenuEvent::receiver();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        for ev in events {
            if self.settings_id.as_ref() == Some(&ev.id) {
                self.open_settings(ctx);
            } else if self.quick_fix_id.as_ref() == Some(&ev.id) {
                self.open_settings_at(ctx, Some(crate::settings_ui::SettingsSection::Dict));
            } else if self.edit_help_id.as_ref() == Some(&ev.id) {
                set_shared_status(&self.shared, crate::desktop::tray_edit_label());
                self.open_settings(ctx);
            } else if self.quit_id.as_ref() == Some(&ev.id) {
                eprintln!("[lailaisay-app] exit requested: tray Quit menu");
                self.should_quit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    #[cfg(all(target_os = "macos", not(feature = "appstore")))]
    fn poll_post_paste_observer(&mut self) {
        let now = Instant::now();
        // Check if a new dictation finished pasting.
        let new_ready = self
            .shared
            .lock()
            .ok()
            .and_then(|g| {
                if g.post_paste_ready_seq != self.last_observed_seq {
                    Some((
                        g.post_paste_ready_seq,
                        g.settings.auto_learn_from_corrections
                            && g.settings.observe_post_paste_corrections,
                        g.last_applied_replacements.clone(),
                        g.pending_ai_hunks.clone(),
                    ))
                } else {
                    None
                }
            });

        if let Some((seq, enabled, applied, pending_ai)) = new_ready {
            // Flush any previous observer first.
            self.flush_post_paste_observer();
            self.last_observed_seq = seq;

            if enabled {
                if let Some(snap) = lailaisay_paste::read_focused_field_snapshot() {
                    if !lailaisay_paste::is_ax_flaky_terminal_bundle(&snap.bundle_id) {
                        self.post_paste_observer = Some(PostPasteObserver {
                            baseline_bundle: snap.bundle_id,
                            baseline_value: snap.value.clone(),
                            latest_value: snap.value,
                            applied_replacements: applied,
                            pending_ai_hunks: pending_ai,
                            started_at: now,
                            last_poll_at: now,
                        });
                    } else if let Ok(mut g) = self.shared.lock() {
                        let stats =
                            crate::shared::commit_ai_polish_hunks(&pending_ai, &mut g.dictionary);
                        g.pending_ai_hunks.clear();
                        if stats.total() > 0 {
                            let _ = g
                                .dictionary
                                .save_path(&lailaisay_core::custom_words_path());
                        }
                    }
                } else if let Ok(mut g) = self.shared.lock() {
                    let stats =
                        crate::shared::commit_ai_polish_hunks(&pending_ai, &mut g.dictionary);
                    g.pending_ai_hunks.clear();
                    if stats.total() > 0 {
                        let _ = g
                            .dictionary
                            .save_path(&lailaisay_core::custom_words_path());
                    }
                }
            }
        }

        let should_flush = if let Some(obs) = self.post_paste_observer.as_mut() {
            if now.duration_since(obs.last_poll_at) >= POST_PASTE_POLL {
                obs.last_poll_at = now;
                match lailaisay_paste::read_focused_field_snapshot() {
                    Some(snap) if snap.bundle_id == obs.baseline_bundle => {
                        obs.latest_value = snap.value;
                        now.duration_since(obs.started_at) >= POST_PASTE_WINDOW
                    }
                    _ => true,
                }
            } else {
                now.duration_since(obs.started_at) >= POST_PASTE_WINDOW
            }
        } else {
            false
        };

        if should_flush {
            self.flush_post_paste_observer();
        }
    }

    #[cfg(all(target_os = "macos", not(feature = "appstore")))]
    fn flush_post_paste_observer(&mut self) {
        let Some(mut obs) = self.post_paste_observer.take() else {
            return;
        };
        if let Some(snap) = lailaisay_paste::read_focused_field_snapshot() {
            if snap.bundle_id == obs.baseline_bundle {
                obs.latest_value = snap.value;
            }
        }
        let user_hunks = if obs.latest_value != obs.baseline_value {
            lailaisay_core::extract_aligned_hunks(&obs.baseline_value, &obs.latest_value)
        } else {
            Vec::new()
        };

        let mut store = lailaisay_core::CorrectionStore::load_default();
        let mut dict_dirty = false;
        let mut store_dirty = false;

        if let Ok(mut g) = self.shared.lock() {
            let mut reverted_ai: Vec<(String, String)> = Vec::new();
            for h in &user_hunks {
                let reverted_learned = obs.applied_replacements.iter().any(|ar| {
                    ar.source == lailaisay_core::EntrySource::Learned
                        && ar.replacement == h.original
                        && ar.original == h.corrected
                });
                let reverted_pending_ai = obs
                    .pending_ai_hunks
                    .iter()
                    .any(|ai| ai.corrected == h.original && ai.original == h.corrected);

                if reverted_learned || reverted_pending_ai {
                    if store.revert_and_suppress(
                        &h.corrected,
                        &h.original,
                        "post_paste_revert",
                        &mut g.dictionary,
                    ) {
                        store_dirty = true;
                        dict_dirty = true;
                        if reverted_pending_ai {
                            reverted_ai.push((h.corrected.clone(), h.original.clone()));
                        }
                    }
                } else if store
                    .record_evidence(lailaisay_core::EvidenceEvent {
                        original: &h.original,
                        corrected: &h.corrected,
                        source: lailaisay_core::CorrectionSignalSource::UserPostPaste,
                        stt_min_prob: None,
                        app_bundle: Some(obs.baseline_bundle.as_str()),
                    })
                    .is_some()
                {
                    store_dirty = true;
                }
            }

            // Commit remaining non-reverted AI polish hunks.
            for ai in &obs.pending_ai_hunks {
                if reverted_ai
                    .iter()
                    .any(|(o, c)| o == &ai.original && c == &ai.corrected)
                {
                    continue;
                }
                if store
                    .record_evidence(lailaisay_core::EvidenceEvent {
                        original: &ai.original,
                        corrected: &ai.corrected,
                        source: lailaisay_core::CorrectionSignalSource::AiPolishReference,
                        stt_min_prob: ai.stt_min_prob,
                        app_bundle: ai.app_bundle.as_deref(),
                    })
                    .is_some()
                {
                    store_dirty = true;
                }
            }

            if store_dirty {
                let stats = store.promote_ready_tiered(&mut g.dictionary);
                if stats.total() > 0 {
                    dict_dirty = true;
                }
                let _ = store.save_default();
            }
            if dict_dirty {
                let _ = g
                    .dictionary
                    .save_path(&lailaisay_core::custom_words_path());
                self.form.load_dictionary(&g.dictionary);
            }
            g.pending_ai_hunks.clear();
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn sync_tray_status(&mut self) {
        let status = self
            .shared
            .lock()
            .map(|g| g.status.clone())
            .unwrap_or_else(|_| "…".into());
        let suffix = if self.reminder {
            format!("（{}）", onboarding::TRAY_REMINDER)
        } else {
            String::new()
        };
        let glyph = tray_glyph_from_status(&status);
        let label = format!("lailaisay — {status}{suffix}");
        let (glyph_changed, label_changed) = self.tray_cache.diff(glyph, &label);
        if !glyph_changed && !label_changed {
            return;
        }
        if let Some(t) = self.tray.as_mut() {
            if label_changed {
                let _ = t.set_tooltip(Some(label.clone()));
            }
            if glyph_changed {
                let _ = t.set_icon(Some(status_icon(glyph)));
            }
        }
        if label_changed {
            if let Some(item) = self.status_item.as_ref() {
                let _ = item.set_text(label);
            }
        }
    }

    /// Floating lamp follows the same shared status string as the tray.
    /// Independent of Settings visibility so hold-to-talk is visible over Safari.
    fn sync_status_hud(&self, ctx: &egui::Context) {
        let status = self
            .shared
            .lock()
            .map(|g| g.status.clone())
            .unwrap_or_else(|_| "…".into());
        crate::status_hud::sync_floating_hud(ctx, &status);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn drain_tap_messages<E>(
    mut recv: impl FnMut() -> std::result::Result<Option<lailaisay_input::TapMessage>, E>,
) -> Vec<lailaisay_input::TapMessage> {
    let mut pending = Vec::new();
    while let Ok(Some(msg)) = recv() {
        pending.push(msg);
    }
    pending
}

fn install_lailaisay_visuals(ctx: &egui::Context) {
    // Always Dark — no system auto-detect. Content pane sets SURFACE itself.
    crate::theme::apply_visuals(ctx);
}

/// Paint whenever we intend to show Settings, or the OS left a window on screen.
pub(crate) fn should_paint_settings(settings_visible: bool, os_window_visible: bool) -> bool {
    settings_visible || os_window_visible
}

pub(crate) fn should_force_hide_viewport(settings_visible: bool, should_quit: bool) -> bool {
    !settings_visible && !should_quit
}

fn os_window_looks_visible(ctx: &egui::Context) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = ctx;
        crate::macos_runtime::is_settings_window_visible()
    }
    #[cfg(not(target_os = "macos"))]
    {
        ctx.input(|i| {
            let v = i.viewport();
            if v.minimized.unwrap_or(false) {
                return false;
            }
            v.focused.unwrap_or(false)
        })
    }
}

impl eframe::App for LailaisayHost {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        crate::theme::clear_color()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.did_init {
            self.did_init = true;
            #[cfg(target_os = "macos")]
            self.init_macos(ctx);
            #[cfg(target_os = "windows")]
            self.init_windows(ctx);
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            set_shared_status(&self.shared, "idle");
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        self.poll_tray_menu(ctx);

        self.poll_download();
        self.poll_onboarding();
        self.poll_session();
        #[cfg(all(target_os = "macos", not(feature = "appstore")))]
        self.poll_post_paste_observer();

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        self.sync_tray_status();

        if ctx.input(|i| i.viewport().close_requested()) {
            eprintln!(
                "[lailaisay-app] viewport close requested: explicit_quit={} tray_available={}",
                self.should_quit,
                self.tray_is_up()
            );
            if should_hide_to_tray(self.should_quit, self.tray_is_up()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.hide_settings_to_tray(ctx);
            }
        }

        let os_minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if should_convert_minimize_to_hide(
            self.settings_visible,
            os_minimized,
            self.should_quit,
            self.tray_is_up(),
        ) {
            eprintln!("[lailaisay-app] minimize → hide-to-tray (settings_visible=false)");
            self.hide_settings_to_tray(ctx);
        }

        if self.should_quit {
            #[cfg(all(target_os = "macos", not(feature = "appstore")))]
            self.flush_post_paste_observer();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        let os_visible = os_window_looks_visible(ctx);
        if should_force_hide_viewport(self.settings_visible, self.should_quit)
            && (os_visible || os_minimized)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }

        // After hide-to-tray so a miniaturized window is not orderBack'd.
        #[cfg(target_os = "macos")]
        if self.settings_visible || self.was_app_active != Some(false) {
            crate::macos_runtime::yield_inactive_settings_window(
                &mut self.was_app_active,
                self.settings_visible,
            );
        }

        // After hide-to-tray so HUD show cannot activate a miniaturized Settings.
        self.sync_status_hud(ctx);

        // Never leave a visible viewport unpainted (macOS used to show a black frame).
        if should_paint_settings(self.settings_visible, os_visible) {
            self.paint_settings(ctx);
        }

        let status = self
            .shared
            .lock()
            .map(|g| g.status.clone())
            .unwrap_or_default();
        let hud_recording = crate::status_hud::hud_is_recording(&status);
        #[cfg(all(target_os = "macos", not(feature = "appstore")))]
        let post_paste_observing = self.post_paste_observer.is_some();
        #[cfg(not(all(target_os = "macos", not(feature = "appstore"))))]
        let post_paste_observing = false;
        #[cfg(all(target_os = "macos", not(feature = "appstore")))]
        let tap_retry_pending = self.opts.enable_tap && self.tap.is_none();
        #[cfg(not(all(target_os = "macos", not(feature = "appstore"))))]
        let tap_retry_pending = false;

        if let Some(delay) = next_repaint_delay(
            hud_recording,
            post_paste_observing,
            self.onboarding_active && self.settings_visible,
            tap_retry_pending,
        ) {
            ctx.request_repaint_after(delay);
        }
    }
}

impl LailaisayHost {
    fn paint_settings(&mut self, ctx: &egui::Context) {
        crate::theme::paint_shell_frame(ctx);
        if self.onboarding_active {
            let step = self.onboarding_step();
            let probe = self.onboarding_probe();
            let (stt_warning, stt_note, status, last_final, count) = match self.shared.lock() {
                Ok(g) => (
                    g.stt_warning.clone(),
                    g.stt_note.clone(),
                    g.status.clone(),
                    g.last_final.clone(),
                    g.utterance_count,
                ),
                Err(_) => Default::default(),
            };
            let shown_final = match self.trial_baseline {
                Some(base) if count > base => last_final,
                _ => String::new(),
            };
            let hotkey_label = self.form.hotkey_label();
            let view = OnboardingView {
                step,
                platform: Platform::current(),
                probe,
                stt_warning: &stt_warning,
                stt_note: &stt_note,
                last_final: &shown_final,
                status: &status,
                hotkey_label: &hotkey_label,
                hotkey_live: self.hotkey_live(),
            };
            let action = self.form.show_onboarding(ctx, &view);
            self.handle_onboarding_action(ctx, action);
            return;
        }
        let (stt_note, stt_warning, status, last_llm, last_raw, last_final) = match self.shared.lock() {
            Ok(g) => (
                g.current_stt_note(),
                g.stt_warning.clone(),
                g.status.clone(),
                g.last_llm_note.clone().unwrap_or_default(),
                g.last_stt.clone(),
                g.last_final.clone(),
            ),
            Err(_) => Default::default(),
        };
        let action = self.form.show_window(
            ctx,
            &SettingsView {
                live_status: &status,
                stt_note: &stt_note,
                stt_warning: &stt_warning,
                last_llm: if last_llm.is_empty() {
                    None
                } else {
                    Some(last_llm.as_str())
                },
                last_raw: &last_raw,
                last_final: &last_final,
            },
        );
        self.handle_form_action(action);
    }
}

/// Split-borrow pattern used by the macOS tap poll (collect, then apply).
/// Kept here so Linux CI type-checks the same two-step apply the Mac build uses.
#[cfg(test)]
fn apply_collected_tap_events(
    session: &mut Session,
    pending: Vec<(
        Option<lailaisay_core::HotKeyOutput>,
        lailaisay_core::HotKeyState,
    )>,
) -> Vec<SessionAction> {
    let mut actions = Vec::new();
    for (output, state) in pending {
        let action = session.handle_output(output, state);
        actions.push(action);
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_ui::{SETTINGS_INNER_SIZE, SETTINGS_MAX_SIZE, SETTINGS_MIN_SIZE};
    use lailaisay_core::{
        HotKey, HotKeyOutput, HotKeyState, Key, LailaisaySettings, Modifier, Modifiers,
    };

    #[test]
    fn nano_download_survives_reopening_settings_from_tray() {
        use crate::models::{DownloadProgress, COHERE_NANO_Q8};
        let settings = LailaisaySettings::default();
        let opts = runtime_opts_from_settings(&settings, false, true);
        let form = SettingsForm::from_settings(&settings);
        let state = SharedState::from_context(crate::pipeline::AppContext {
            settings,
            dictionary: Default::default(),
            glossary: Default::default(),
            paste_target: None,
        });
        let (tx, _rx) = mpsc::channel();
        let mut host = LailaisayHost::new(opts, Arc::new(Mutex::new(state)), tx, form);
        let progress = DownloadProgress {
            done: 123,
            total: Some(COHERE_NANO_Q8.min_bytes),
        };
        host.form.selected_catalog_id = COHERE_NANO_Q8.id.into();
        host.form.downloading = true;
        host.form.download_progress = Some(progress);
        let ctx = egui::Context::default();
        host.hide_settings_to_tray(&ctx);
        host.open_settings(&ctx);
        assert!(host.form.downloading);
        assert_eq!(host.form.selected_catalog_id, COHERE_NANO_Q8.id);
        assert_eq!(host.form.download_progress, Some(progress));
    }

    #[test]
    fn collected_tap_events_apply_without_overlapping_borrows() {
        let mut session = Session::new(
            HotKey {
                key: Some(Key::A),
                modifiers: Modifiers::new([Modifier::Command]),
            },
            false,
        );
        session.processor.set_now(0.0);
        let pending = vec![(
            Some(HotKeyOutput::StartRecording),
            HotKeyState::PressAndHold { start_time: 0.0 },
        )];
        let actions = apply_collected_tap_events(&mut session, pending);
        assert_eq!(actions, vec![SessionAction::ArmDelayedStart]);
        assert!(session.pending_start);
        assert!(!session.recording);
        let status = session.hold_feedback_status().expect("armed hold status");
        assert_eq!(status, "recording");
        assert_eq!(
            crate::settings_ui::tray_glyph_from_status(status),
            crate::settings_ui::TrayGlyph::Active
        );
        assert!(delayed_start_still_wanted(false));
        assert!(
            !delayed_start_still_wanted(true),
            "CancelDelayedStart / StartNow must skip a queued DelayedStart"
        );
    }

    #[test]
    fn runtime_opts_follow_settings_minimize_onboarding_and_cli() {
        let mut settings = LailaisaySettings::default();
        assert!(settings.minimize_to_menu_bar_on_launch);
        assert!(!settings.has_completed_onboarding);

        let first = runtime_opts_from_settings(&settings, true, false);
        assert!(first.enable_tap);
        assert!(
            first.show_settings,
            "first-run still opens Settings so TCC / model pick is not locked out"
        );

        settings.has_completed_onboarding = true;
        let hidden = runtime_opts_from_settings(&settings, true, false);
        assert!(
            !hidden.show_settings,
            "later launches with minimize=true stay in the tray"
        );

        let forced = runtime_opts_from_settings(&settings, false, true);
        assert!(!forced.enable_tap);
        assert!(forced.show_settings, "--settings forces Settings open");

        settings.minimize_to_menu_bar_on_launch = false;
        let shown = runtime_opts_from_settings(&settings, true, false);
        assert!(shown.show_settings);

        let dir =
            std::env::temp_dir().join(format!("lailaisay-app-launch-opts-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("hex_settings.json");
        std::fs::write(
            &path,
            r#"{"minimizeToMenuBarOnLaunch":true,"hasCompletedOnboarding":false}"#,
        )
        .unwrap();
        let loaded = LailaisaySettings::for_launch(&path);
        let from_file = runtime_opts_from_settings(&loaded, true, false);
        assert!(
            !from_file.show_settings,
            "existing hex_settings.json with minimize=true must not pop Settings"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_viewport_matches_design_size() {
        assert_eq!(SETTINGS_INNER_SIZE, [760.0, 760.0]);
        assert_eq!(SETTINGS_MIN_SIZE, [640.0, 600.0]);
        assert!(SETTINGS_MAX_SIZE[0] > SETTINGS_INNER_SIZE[0]);
        assert!(SETTINGS_MAX_SIZE[1] > SETTINGS_INNER_SIZE[1]);
        let vp = crate::settings_ui::settings_viewport_builder();
        // egui 0.32: titlebar_shown=false → winit titlebar_transparent=true
        assert_eq!(vp.titlebar_shown, Some(false));
        assert_eq!(vp.titlebar_buttons_shown, Some(true));
        assert_eq!(vp.fullsize_content_view, Some(true));
        assert_eq!(vp.title_shown, Some(false));
        assert_eq!(vp.inner_size, Some(egui::vec2(760.0, 760.0)));
        assert_eq!(vp.min_inner_size, Some(egui::vec2(640.0, 600.0)));
    }

    #[test]
    fn visible_window_always_paints_and_hidden_forces_hide() {
        assert!(should_paint_settings(true, false));
        assert!(should_paint_settings(false, true));
        assert!(should_paint_settings(true, true));
        assert!(!should_paint_settings(false, false));
        assert!(should_force_hide_viewport(false, false));
        assert!(!should_force_hide_viewport(true, false));
        assert!(!should_force_hide_viewport(false, true));
        assert!(
            should_hide_to_tray(false, true),
            "Windows/macOS close hides Settings when the tray is up"
        );
        assert!(
            !should_hide_to_tray(false, false),
            "close must quit when there is no tray (Linux --settings, or tray-create failed)"
        );
    }

    #[test]
    fn minimize_is_hide_to_tray_settings_visible_false() {
        use crate::desktop::{
            may_show_settings_viewport, settings_deactivate_action, SettingsDeactivateAction,
        };

        assert!(
            should_convert_minimize_to_hide(true, true, false, true),
            "yellow button / OS miniaturize ≡ hide-to-tray"
        );
        // After conversion the host stores settings_visible = false and
        // force-hides every frame. Visible(true) is only open_settings.
        let settings_visible = false;
        assert!(should_force_hide_viewport(settings_visible, false));
        assert!(
            !may_show_settings_viewport(settings_visible),
            "Visible(true) is blocked until open_settings"
        );
        assert_eq!(
            settings_deactivate_action(false, true),
            SettingsDeactivateAction::OrderOut,
            "LINE / Safari switch must not orderBack a hidden Settings window"
        );
        assert!(
            !should_convert_minimize_to_hide(false, true, false, true),
            "already hidden: do not treat leftover miniaturize as a new show"
        );
        assert!(
            runtime_opts_from_settings(
                &{
                    let mut s = LailaisaySettings::default();
                    s.has_completed_onboarding = true;
                    s
                },
                true,
                false
            )
            .show_settings
                == false,
            "launch minimize (#37) starts with the same hidden intent"
        );
    }

    #[test]
    fn floating_hud_follows_status_when_settings_is_hidden() {
        assert!(!should_paint_settings(false, false));
        assert!(crate::status_hud::hud_visible("recording"));
        assert!(crate::status_hud::hud_visible("transcribing"));
        assert!(crate::status_hud::hud_visible("enhancing"));
        assert!(!crate::status_hud::hud_visible("idle"));
        assert!(!crate::status_hud::hud_visible("pasted"));
    }

    #[test]
    fn tray_sync_cache_skips_unchanged_icon_and_label() {
        use crate::settings_ui::TrayGlyph;

        let mut cache = TraySyncCache::default();
        assert_eq!(cache.diff(TrayGlyph::Idle, "lailaisay — idle"), (true, true));
        assert_eq!(
            cache.diff(TrayGlyph::Idle, "lailaisay — idle"),
            (false, false),
            "identical status must not reset NSStatusItem icon or tooltip"
        );
        assert_eq!(
            cache.diff(TrayGlyph::Idle, "lailaisay — pasted"),
            (false, true),
            "same glyph with new text must not rebuild RGBA icon"
        );
        assert_eq!(
            cache.diff(TrayGlyph::Active, "lailaisay — recording"),
            (true, true)
        );
        assert_eq!(
            cache.diff(TrayGlyph::Active, "lailaisay — recording"),
            (false, false)
        );
    }

    #[test]
    fn next_repaint_delay_sleeps_when_idle() {
        assert_eq!(next_repaint_delay(false, false, false, false), None);
        assert_eq!(
            next_repaint_delay(true, false, false, false),
            Some(Duration::from_millis(33))
        );
        assert_eq!(
            next_repaint_delay(false, true, false, false),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            next_repaint_delay(false, false, true, false),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            next_repaint_delay(false, false, false, true),
            Some(Duration::from_secs(2))
        );
    }
}
