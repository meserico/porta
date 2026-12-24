//! State of the application and glue between the interface and the core. Everything here lives on
//! the interface thread; network and disk work runs on the tokio runtime.
use crate::settings::Settings;
use crate::session::Session;
use crate::{Connection, Entry, I18n, MainWindow, Overlay, PromptData, Transfer, UpdateWindow, editor, installer, instance};
use porta_core::i18n::{Localizer, system_language};
use porta_core::profile::{Profile, ProfileStore, Protocol};
use porta_core::fs::RemoteFs;
use porta_core::transfers::{Direction, Job, State, TransferQueue, Update};
use porta_core::update::{Pending, Phase, Updater};
use porta_core::{demo, oauth, paths, providers};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::fmt::Display;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct App {
    pub ui: MainWindow,
    pub rt: tokio::runtime::Handle,
    pub i18n: RefCell<Localizer>,
    pub settings: RefCell<Settings>,
    pub store: Arc<Mutex<ProfileStore>>,
    pub queue: Arc<TransferQueue>,
    pub updater: Arc<Updater>,
    pub dismissed_update: RefCell<String>,
    pub editing: RefCell<Option<Profile>>,
    pub sessions: RefCell<Vec<Session>>,
    pub current: Cell<usize>,
    pub next_session: Cell<u64>,
    pub entries: Rc<VecModel<Entry>>,
    pub transfers: Rc<VecModel<Transfer>>,
    totals: RefCell<HashMap<i32, u64>>,
    /// Cancels single transfers.
    cancels: RefCell<HashMap<i32, CancellationToken>>,
    answer: RefCell<Option<oneshot::Sender<bool>>>,
    overlay_closed: Notify,
    dropped: RefCell<Vec<PathBuf>>,
    quitting: Cell<bool>,
    #[cfg(target_os = "linux")]
    shadow: RefCell<Option<crate::shadow::Shadow>>,
}

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

/// Runs something on the interface thread, from any thread.
fn on_ui(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || APP.with(|a| if let Some(a) = a.get() { f(a) }));
}

pub fn argb(rgb: u32) -> slint::Color {
    slint::Color::from_argb_encoded(0xFF00_0000 | rgb)
}

pub fn run(rt: tokio::runtime::Handle) -> Result<(), Box<dyn std::error::Error>> {
    let instance = if demo::is_enabled() { None } else { Some(instance::acquire()) };
    if let Some(None) = instance {
        return Ok(()); // the window of the running Porta has been shown
    }
    let settings = Settings::load();
    let mut i18n = Localizer::load(Some(paths::languages_dir()));
    i18n.set_language(settings.language.as_deref().unwrap_or(&system_language()));

    let self_update = installer::can_install();
    let updater = Updater::new(self_update, || on_ui(|a| a.refresh_update_status()));
    // An update downloaded during an earlier session is installed before the app opens.
    let mut update_error = None;
    if self_update && !demo::is_enabled() && let Some(pending) = updater.pending() {
        let message = i18n.format("Update.Installing", &[&pending.version]);
        match install(&rt, pending, &updater, message)? {
            None => return Ok(()),
            Some(e) => update_error = Some(i18n.format("Update.Failed", &[&e])),
        }
    }

    let mut store = match ProfileStore::open_default() {
        Ok(s) => s,
        Err(e) => {
            // Starting with an empty list would hide the problem and endanger the saved data.
            rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("Porta").set_description(e.to_string()).show();
            return Err(e.into());
        }
    };
    if demo::is_enabled() {
        demo::seed(&mut store)?;
    }
    let load_error = store.load_error.clone();

    let ui = MainWindow::new()?;
    let app = Rc::new(App {
        queue: TransferQueue::new(settings.max_concurrent_transfers, |u| on_ui(move |a| a.transfer_update(u))),
        ui,
        rt,
        i18n: RefCell::new(i18n),
        settings: RefCell::new(settings),
        store: Arc::new(Mutex::new(store)),
        updater,
        dismissed_update: RefCell::default(),
        editing: RefCell::default(),
        sessions: RefCell::default(),
        current: Cell::new(0),
        next_session: Cell::new(1),
        entries: Rc::default(),
        transfers: Rc::default(),
        totals: RefCell::default(),
        cancels: RefCell::default(),
        answer: RefCell::default(),
        overlay_closed: Notify::new(),
        dropped: RefCell::default(),
        quitting: Cell::new(false),
        #[cfg(target_os = "linux")]
        shadow: RefCell::default(),
    });
    APP.with(|a| a.set(app.clone())).map_err(|_| "already running")?;
    app.setup();
    #[cfg(target_os = "linux")]
    {
        *app.shadow.borrow_mut() = crate::shadow::Shadow::new(&app.ui);
    }
    app.ui.show()?;
    if let Some(Some(instance)) = &instance {
        instance.listen(|| on_ui(|a| a.show_window()));
    }

    if let Some(e) = update_error.or(load_error) {
        app.show_error(e);
    }
    if demo::is_enabled() {
        app.start_demo();
    } else {
        app.rt.spawn(app.updater.clone().run());
    }
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("PORTA_SHOTS") {
        crate::shots::start(app.clone(), dir.into());
    }
    slint::run_event_loop()?;
    // Ends every transfer; the runtime then removes their partial files.
    let open = app.sessions.borrow().len();
    for i in (0..open).rev() {
        app.close_tab(i);
    }
    Ok(())
}

/// Installs an update behind a small progress window. Returns the error, or None when Porta must exit.
fn install(rt: &tokio::runtime::Handle, pending: Pending, updater: &Arc<Updater>, message: String) -> Result<Option<String>, slint::PlatformError> {
    let window = UpdateWindow::new()?;
    window.set_message(message.into());
    window.show()?;
    let updater = updater.clone();
    let result = Arc::new(Mutex::new(None));
    let slot = result.clone();
    rt.spawn_blocking(move || {
        let r = installer::install(&pending, &updater).err();
        if r.is_some() {
            // A broken package must not block every start: it is downloaded again later.
            updater.clear();
        }
        *slot.lock().unwrap() = r;
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop_until_quit()?;
    window.hide()?;
    let error = result.lock().unwrap().take();
    Ok(error)
}

impl App {
    pub fn spawn(&self, f: impl Future<Output = ()> + 'static) {
        let _ = slint::spawn_local(f);
    }

    pub fn tr(&self, key: &str) -> String {
        self.i18n.borrow().tr(key).to_string()
    }

    pub fn format(&self, key: &str, args: &[&dyn Display]) -> String {
        self.i18n.borrow().format(key, args)
    }

    fn setup(self: &Rc<Self>) {
        let ui = &self.ui;
        ui.set_mac(cfg!(target_os = "macos"));
        ui.set_entries(self.entries.clone().into());
        ui.set_transfers(self.transfers.clone().into());
        ui.set_protocols(editor::protocol_choices());
        ui.global::<I18n>().on_tr(|key, _| APP.with(|a| a.get().map_or(key.clone(), |a| a.i18n.borrow().tr(&key).into())));
        self.setup_settings();
        self.setup_editor();
        self.show_language();
        self.apply_theme();
        self.show_connections();

        macro_rules! on {
            ($event:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let $app = self.clone();
                ui.$event(move |$($arg),*| $body);
            }};
        }
        on!(on_system_dark_changed, |app| app.apply_theme());
        on!(on_select_connection, |app, id| app.select_connection(&id));
        on!(on_connect, |app, id| if let Ok(id) = Uuid::parse_str(&id) { app.connect(id) });
        on!(on_edit, |app, id| {
            let profile = Uuid::parse_str(&id).ok().and_then(|id| app.store.lock().unwrap().get(id).cloned());
            if profile.is_some() {
                app.edit(profile);
            }
        });
        on!(on_new_connection, |app| app.edit(None));
        on!(on_search_changed, |app| app.show_connections());
        on!(on_select_tab, |app, i| app.select_tab(i as usize));
        on!(on_close_tab, |app, i| app.close_tab(i as usize));
        on!(on_browse, |app, action| app.action(action));
        on!(on_crumb, |app, i| app.crumb(i as usize));
        on!(on_filter_changed, |app| app.filter_changed());
        on!(on_row_click, |app, row, toggle, extend, right| app.row_click(row as usize, toggle, extend, right));
        on!(on_row_open, |app, row| app.row_open(row));
        on!(on_row_move, |app, by, extend| app.row_move(by, extend));
        on!(on_clear_transfers, |app| app.clear_transfers());
        on!(on_cancel_transfer, |app, id| if let Some(c) = app.cancels.borrow().get(&id) { c.cancel() });
        on!(on_show_settings, |app| app.show_settings());
        on!(on_dismiss, |app| app.dismiss());
        on!(on_toast_clicked, |app| app.update_clicked());
        on!(on_toast_dismissed, |app| {
            *app.dismissed_update.borrow_mut() = app.updater.status().version;
            app.refresh_update_status();
        });
        on!(on_minimize, |app| app.ui.window().set_minimized(true));
        on!(on_maximize, |app| app.ui.window().set_maximized(!app.ui.window().is_maximized()));
        on!(on_quit, |app| app.request_quit());
        let app = self.clone();
        ui.global::<PromptData>().on_done(move |ok| {
            // An empty name is not an answer.
            let data = app.ui.global::<PromptData>();
            if ok && !data.get_confirmation() && data.get_text().trim().is_empty() {
                return;
            }
            let answer = app.answer.borrow_mut().take();
            app.close_overlay();
            if let Some(a) = answer {
                let _ = a.send(ok);
            }
        });
        let app = self.clone();
        ui.window().on_close_requested(move || {
            app.request_quit();
            CloseRequestResponse::KeepWindowShown
        });
        let app = self.clone();
        ui.window().on_winit_window_event(move |_, event| {
            match event {
                WindowEvent::HoveredFile(_) => app.ui.set_drag_over(app.accepts_files()),
                WindowEvent::HoveredFileCancelled => app.ui.set_drag_over(false),
                WindowEvent::DroppedFile(path) => app.file_dropped(path.clone()),
                #[cfg(target_os = "linux")]
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Focused(_) => {
                    app.update_shadow();
                    // The maximized state can change a moment after the size.
                    for ms in [60, 300] {
                        slint::Timer::single_shot(Duration::from_millis(ms), || on_ui(|a| a.update_shadow()));
                    }
                }
                _ => {}
            }
            EventResult::Propagate
        });

        let store = self.store.clone();
        let open_browser = |url: &str| {
            let _ = open::that_detached(url);
        };
        oauth::setup(open_browser, move |id, token| {
            let _ = store.lock().unwrap().set_refresh_token(id, token);
        });
    }

    #[cfg(target_os = "linux")]
    fn update_shadow(&self) {
        if let Some(s) = self.shadow.borrow().as_ref() {
            s.update(&self.ui);
        }
    }

    fn accepts_files(&self) -> bool {
        self.ui.get_overlay() == Overlay::None && self.sessions.borrow().get(self.current.get()).is_some_and(|s| s.connected)
    }

    /// Several files arrive one by one: they are uploaded together a moment later.
    fn file_dropped(self: &Rc<Self>, path: PathBuf) {
        self.ui.set_drag_over(false);
        if !self.accepts_files() {
            return;
        }
        self.dropped.borrow_mut().push(path);
        if self.dropped.borrow().len() == 1 {
            let app = self.clone();
            slint::Timer::single_shot(Duration::from_millis(50), move || {
                let files = app.dropped.take();
                app.drop_files(files);
            });
        }
    }

    // ── Language ──

    fn show_window(&self) {
        self.ui.window().set_minimized(false);
        self.ui.window().with_winit_window(|w| w.focus_window());
    }

    pub fn set_language(&self, code: &str) {
        self.i18n.borrow_mut().set_language(code);
        self.show_language();
        self.refresh_update_status();
        self.show_tabs();
    }

    fn show_language(&self) {
        let i18n = self.i18n.borrow();
        self.ui.global::<crate::Ui>().set_rtl(i18n.current().rtl);
        self.ui.global::<crate::SettingsData>().set_language(i18n.current_index() as i32);
        self.ui.set_version(i18n.format("About.Version", &[&porta_core::update::VERSION]).into());
        let strings = self.ui.global::<I18n>();
        strings.set_rev(strings.get_rev() + 1);
    }

    // ── Connections ──

    pub fn show_connections(&self) {
        let search = self.ui.get_search().to_lowercase();
        let store = self.store.lock().unwrap();
        let sessions = self.sessions.borrow();
        let mut list: Vec<Connection> = store
            .profiles()
            .iter()
            .map(|p| {
                let provider = providers::get(p.protocol);
                let endpoint = p.endpoint.trim_start_matches("https://").trim_start_matches("http://");
                // Never show a connection string: it contains the account key.
                let endpoint = if p.protocol == Protocol::AzureBlob { "" } else { endpoint };
                let detail = [p.host.as_str(), &p.bucket, endpoint].into_iter().find(|d| !d.is_empty()).unwrap_or_default();
                Connection {
                    id: p.id.to_string().into(),
                    name: p.name.as_str().into(),
                    subtitle: if detail.is_empty() { provider.name.into() } else { format!("{} · {detail}", provider.name).into() },
                    badge: provider.badge.into(),
                    accent: argb(provider.accent),
                    encrypted: p.encryption_enabled,
                    connected: sessions.iter().any(|s| s.profile == p.id && s.connected),
                }
            })
            .filter(|c| c.name.to_lowercase().contains(&search) || c.subtitle.to_lowercase().contains(&search))
            .collect();
        list.sort_by_cached_key(|c| c.name.to_lowercase());
        self.ui.set_has_connections(!store.profiles().is_empty());
        self.ui.set_connections(ModelRc::new(VecModel::from(list)));
    }

    fn select_connection(self: &Rc<Self>, id: &SharedString) {
        self.ui.set_selected_connection(id.clone());
        let open = Uuid::parse_str(id).ok().and_then(|id| self.sessions.borrow().iter().position(|s| s.profile == id));
        if let Some(i) = open {
            self.select_tab(i);
        }
    }

    // ── Dialogs ──

    pub fn close_overlay(&self) {
        self.ui.set_overlay(Overlay::None);
        self.ui.invoke_focus_list();
        self.overlay_closed.notify_one();
    }

    /// Closes the visible dialog as cancelled.
    pub fn dismiss(&self) {
        let answer = self.answer.borrow_mut().take();
        self.close_overlay();
        if let Some(a) = answer {
            let _ = a.send(false);
        }
    }

    async fn ask(&self, title: String, message: String, text: &str, confirmation: bool) -> bool {
        // Questions of background work wait until the user has finished with the open dialog.
        while self.ui.get_overlay() != Overlay::None {
            self.overlay_closed.notified().await;
        }
        let (tx, rx) = oneshot::channel();
        *self.answer.borrow_mut() = Some(tx);
        let data = self.ui.global::<PromptData>();
        data.set_title(title.into());
        data.set_message(message.into());
        data.set_text(text.into());
        data.set_confirmation(confirmation);
        self.ui.set_overlay(Overlay::Prompt);
        rx.await.unwrap_or(false)
    }

    pub async fn prompt(&self, title: String, message: String, initial: &str) -> Option<String> {
        self.ask(title, message, initial, false).await.then(|| self.ui.global::<PromptData>().get_text().trim().to_string())
    }

    pub async fn confirm(&self, title: String, message: String) -> bool {
        self.ask(title, message, "", true).await
    }

    pub fn file_dialog(&self, title: &str) -> rfd::AsyncFileDialog {
        rfd::AsyncFileDialog::new().set_title(self.tr(title)).set_parent(&self.ui.window().window_handle())
    }

    pub fn show_error(self: &Rc<Self>, message: String) {
        let app = self.clone();
        self.spawn(async move {
            app.confirm(app.tr("Status.Error"), message).await;
        });
    }

    // ── Transfers ──

    /// Starts a transfer; its row appears with the first update of the queue.
    pub fn enqueue(&self, fs: Arc<dyn RemoteFs>, job: Job, cancel: CancellationToken) -> oneshot::Receiver<State> {
        let (queue, id) = (self.queue.clone(), self.queue.next_id());
        self.cancels.borrow_mut().insert(id as i32, cancel.clone());
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let _ = tx.send(queue.run(id, fs, job, cancel).await);
        });
        rx
    }

    fn transfer_update(&self, update: Update) {
        let edit = |id: u64, f: &dyn Fn(&mut Transfer)| {
            if let Some(row) = self.transfers.iter().position(|t| t.id == id as i32) {
                let mut t = self.transfers.row_data(row).expect("row exists");
                f(&mut t);
                self.transfers.set_row_data(row, t);
            }
        };
        match update {
            Update::Added { id, direction, name, total } => {
                self.totals.borrow_mut().insert(id as i32, total);
                self.transfers.insert(
                    0,
                    Transfer {
                        id: id as i32,
                        name: name.into(),
                        upload: direction == Direction::Upload,
                        progress: 0.0,
                        state: "Transfers.Queued".into(),
                        active: true,
                        error: Default::default(),
                    },
                );
            }
            Update::Progress { id, bytes } => {
                let total = self.totals.borrow().get(&(id as i32)).copied().unwrap_or(0);
                if total > 0 {
                    edit(id, &|t| t.progress = (bytes as f64 * 100.0 / total as f64).min(100.0) as f32);
                }
                return;
            }
            Update::State { id, state, error } => {
                if !state.is_active() {
                    self.cancels.borrow_mut().remove(&(id as i32));
                    self.totals.borrow_mut().remove(&(id as i32));
                }
                edit(id, &|t| {
                    t.state = format!("Transfers.{state:?}").into();
                    t.active = state.is_active();
                    t.error = error.as_deref().unwrap_or_default().into();
                    if state == State::Completed {
                        t.progress = 100.0;
                    }
                });
            }
        }
        self.ui.set_active_transfers(self.transfers.iter().filter(|t| t.active).count() as i32);
    }

    fn clear_transfers(&self) {
        let active: Vec<Transfer> = self.transfers.iter().filter(|t| t.active).collect();
        self.transfers.set_vec(active);
    }

    // ── Updates and exit ──

    fn update_clicked(self: &Rc<Self>) {
        let status = self.updater.status();
        if status.phase != Phase::Ready {
            let _ = open::that_detached(status.page);
        } else if self.ui.get_active_transfers() > 0 {
            // Restarting would interrupt the transfers: show them instead.
            self.ui.set_transfers_open(true);
        } else if let Some(pending) = self.updater.pending() {
            let Ok(window) = UpdateWindow::new() else { return };
            window.set_message(self.format("Update.Installing", &[&pending.version]).into());
            let _ = window.show();
            let _ = self.ui.hide();
            let app = self.clone();
            self.spawn(async move {
                let updater = app.updater.clone();
                // The new version is started before this one ends, and must not be sent back to it.
                instance::ending(true);
                let done = app.rt.spawn_blocking(move || installer::install(&pending, &updater)).await;
                instance::ending(!matches!(done, Ok(Err(_)) | Err(_)));
                match done.map_err(|e| e.to_string()).and_then(|r| r) {
                    Ok(()) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(e) => {
                        let _ = app.ui.show();
                        let _ = window.hide();
                        app.show_error(app.format("Update.Failed", &[&e]));
                    }
                }
            });
        }
    }

    fn request_quit(self: &Rc<Self>) {
        if self.ui.get_active_transfers() == 0 {
            let _ = slint::quit_event_loop();
        } else if !self.quitting.replace(true) {
            let app = self.clone();
            self.spawn(async move {
                app.dismiss();
                if app.confirm("Porta".into(), app.tr("Dialog.QuitTransfers")).await {
                    let _ = slint::quit_event_loop();
                }
                app.quitting.set(false);
            });
        }
    }

    // ── Demo mode ──

    fn start_demo(self: &Rc<Self>) {
        let store = self.store.lock().unwrap();
        let find = |p: Protocol| store.profiles().iter().find(|x| x.protocol == p).cloned();
        let encrypted = store.profiles().iter().find(|p| p.encryption_enabled).cloned();
        let open: Vec<Profile> = match demo::scenario() {
            // Several tabs, with the richest listing in front.
            Some("browse") => [Protocol::Sftp, Protocol::AmazonS3, Protocol::GoogleDrive].into_iter().filter_map(find).collect(),
            Some("encrypted") => encrypted.clone().into_iter().collect(),
            _ => vec![],
        };
        drop(store);
        for p in open {
            self.ui.set_selected_connection(p.id.to_string().into());
            self.connect(p.id);
        }
        if demo::scenario() == Some("editor") && encrypted.is_some() {
            self.edit(encrypted);
            // The demo shows the encryption settings at the end of the form.
            let ui = self.ui.as_weak();
            slint::Timer::single_shot(Duration::from_millis(100), move || if let Some(ui) = ui.upgrade() { ui.set_shot(1) });
        }
    }
}
