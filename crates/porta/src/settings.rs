//! User preferences and the settings dialog.
use crate::app::App;
use crate::{Option as Choice, Overlay, SettingsData};
use porta_core::paths;
use porta_core::update::{Phase, VERSION};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::path::PathBuf;
use std::rc::Rc;

/// Same file and names as the .NET versions.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    /// None follows the language of the system.
    pub language: Option<String>,
    pub theme: String,
    pub max_concurrent_transfers: usize,
    pub last_download_folder: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { language: None, theme: "System".into(), max_concurrent_transfers: 3, last_download_folder: None }
    }
}

const THEMES: [&str; 3] = ["System", "Light", "Dark"];

fn file() -> PathBuf {
    paths::data_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        let mut s: Self = std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).ok()).unwrap_or_default();
        s.max_concurrent_transfers = s.max_concurrent_transfers.clamp(1, 10);
        s
    }

    fn theme_index(&self) -> usize {
        THEMES.iter().position(|t| *t == self.theme).unwrap_or(0)
    }
}

impl App {
    pub fn change_settings(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.borrow_mut();
        f(&mut s);
        // Preferences are best effort: a read-only disk must not stop Porta.
        if let Ok(json) = serde_json::to_vec_pretty(&*s) {
            let _ = paths::write_private(&file(), &json);
        }
    }

    pub fn setup_settings(self: &Rc<Self>) {
        let data = self.ui.global::<SettingsData>();
        data.set_folder(paths::languages_dir().display().to_string().into());
        let choices: Vec<_> = self.i18n.borrow().languages().iter().map(|l| Choice { text: l.native_name.as_str().into(), dot: Default::default() }).collect();
        data.set_languages(ModelRc::new(VecModel::from(choices)));

        let app = self.clone();
        data.on_set_language(move |i| {
            let code = app.i18n.borrow().languages()[i as usize].code.clone();
            app.change_settings(|s| s.language = Some(code.clone()));
            app.set_language(&code);
        });
        let app = self.clone();
        data.on_set_theme(move |i| {
            app.change_settings(|s| s.theme = THEMES[i as usize].into());
            app.apply_theme();
        });
        let app = self.clone();
        data.on_set_concurrency(move |n| {
            let n = n.clamp(1, 10) as usize;
            app.change_settings(|s| s.max_concurrent_transfers = n);
            app.queue.set_max(n);
        });
        let app = self.clone();
        data.on_check_updates(move || {
            let updater = app.updater.clone();
            app.rt.spawn(async move { updater.check().await });
        });
        data.on_open_folder(|| {
            let _ = open::that_detached(paths::languages_dir());
        });
    }

    pub fn show_settings(&self) {
        let data = self.ui.global::<SettingsData>();
        data.set_language(self.i18n.borrow().current_index() as i32);
        data.set_theme(self.settings.borrow().theme_index() as i32);
        data.set_concurrency(self.settings.borrow().max_concurrent_transfers as i32);
        self.refresh_update_status();
        self.ui.set_overlay(Overlay::Settings);
    }

    pub fn apply_theme(&self) {
        let dark = match self.settings.borrow().theme_index() {
            0 => self.ui.get_system_dark(),
            i => i == 2,
        };
        self.ui.global::<crate::Ui>().set_dark(dark);
        self.ui.global::<SettingsData>().set_theme(self.settings.borrow().theme_index() as i32);
    }

    /// Status line of the settings and notification in the corner.
    pub fn refresh_update_status(&self) {
        let s = self.updater.status();
        let i18n = self.i18n.borrow();
        let text = match s.phase {
            Phase::Checking => i18n.tr("Update.Checking").to_string(),
            Phase::Downloading => i18n.format("Update.Downloading", &[&s.version]),
            Phase::Ready => i18n.format("Update.Ready", &[&s.version]),
            Phase::Available => i18n.format("Update.Available", &[&s.version]),
            Phase::Failed => i18n.format("Update.Failed", &[&s.error]),
            Phase::Idle | Phase::UpToDate => i18n.format("Update.UpToDate", &[&VERSION]),
        };
        let data = self.ui.global::<SettingsData>();
        data.set_checking(matches!(s.phase, Phase::Checking | Phase::Downloading));
        data.set_update_status(text.as_str().into());

        let ready = s.phase == Phase::Ready;
        self.ui.set_toast((ready || s.phase == Phase::Available) && *self.dismissed_update.borrow() != s.version);
        self.ui.set_toast_message(text.into());
        self.ui.set_toast_action(i18n.tr(if ready { "Update.Restart" } else { "Update.Download" }).into());
    }
}
