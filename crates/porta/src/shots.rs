//! Renders every screen to image files (PORTA_SHOTS=folder), to compare them with a reference.
//! With PORTA_SHOTS_LANGS=en-US,it-IT it renders the website's screens instead, in those languages
//! (see site/shots.py).
use crate::app::App;
use crate::{Overlay, Transfer};
use porta_core::profile::{Profile, Protocol};
use slint::{ComponentHandle, Global};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

pub fn start(app: Rc<App>, dir: PathBuf) {
    let a = app.clone();
    app.spawn(async move {
        match std::env::var("PORTA_SHOTS_LANGS") {
            Ok(langs) => site(&a, &dir, &langs).await,
            Err(_) => run(&a, &dir).await,
        }
        let _ = slint::quit_event_loop();
    });
}

async fn wait(app: &App, ms: u64) {
    let _ = app.rt.spawn(tokio::time::sleep(Duration::from_millis(ms))).await;
}

async fn shot(app: &App, dir: &Path, name: &str) {
    wait(app, 120).await;
    let Ok(image) = app.ui.window().take_snapshot() else { return eprintln!("{name}: no snapshot") };
    let mut data = format!("P7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n", image.width(), image.height()).into_bytes();
    data.extend_from_slice(image.as_bytes());
    let _ = std::fs::write(dir.join(format!("{name}.pam")), data);
}

fn row(name: &str, upload: bool, progress: f32, state: &str, error: &str) -> Transfer {
    Transfer {
        id: 0,
        name: name.into(),
        upload,
        progress,
        state: format!("Transfers.{state}").into(),
        active: matches!(state, "Running" | "Queued"),
        error: error.into(),
    }
}

async fn site(app: &Rc<App>, dir: &Path, langs: &str) {
    let find = |p: Protocol| app.store.lock().unwrap().profiles().iter().find(|x| x.protocol == p).cloned().expect("sample connection");
    let ui = &app.ui;
    wait(app, 500).await;
    while !app.sessions.borrow().is_empty() {
        app.close_tab(0);
    }
    for p in [Protocol::Sftp, Protocol::AmazonS3, Protocol::GoogleDrive] {
        ui.set_selected_connection(find(p).id.to_string().into());
        app.connect(find(p).id);
        wait(app, 450).await;
    }
    app.transfers.set_vec([
        row("Homepage.fig", true, 64.0, "Running", ""),
        row("Product demo.mp4", false, 38.0, "Running", ""),
        row("Brand guidelines.pdf", true, 100.0, "Completed", ""),
        row("Q4 Roadmap.pptx", false, 100.0, "Completed", ""),
        row("Team offsite 01.heic", true, 0.0, "Queued", ""),
    ]);
    for lang in langs.split(',') {
        app.set_language(lang);
        for theme in ["light", "dark"] {
            app.settings.borrow_mut().theme = if theme == "dark" { "Dark" } else { "Light" }.into();
            app.apply_theme();
            app.select_tab(2);
            ui.set_active_transfers(0);
            shot(app, dir, &format!("browse-{lang}-{theme}")).await;
            ui.set_active_transfers(3);
            ui.set_transfers_open(true);
            shot(app, dir, &format!("transfers-{lang}-{theme}")).await;
            ui.set_transfers_open(false);
            app.edit(Some(find(Protocol::AmazonS3)));
            wait(app, 100).await;
            ui.set_shot(1);
            shot(app, dir, &format!("editor-{lang}-{theme}")).await;
            ui.set_shot(0);
            wait(app, 60).await;
            app.dismiss();
        }
    }
}

async fn run(app: &Rc<App>, dir: &Path) {
    let find = |p: Protocol| -> Profile { app.store.lock().unwrap().profiles().iter().find(|x| x.protocol == p).cloned().expect("sample connection") };
    let ui = &app.ui;
    app.set_language("en-US");
    wait(app, 500).await;
    for theme in ["Dark", "Light"] {
        let t = theme.to_lowercase();
        app.settings.borrow_mut().theme = theme.into();
        app.apply_theme();
        while !app.sessions.borrow().is_empty() {
            app.close_tab(0);
        }
        ui.set_selected_connection("".into());
        shot(app, dir, &format!("{t}-welcome")).await;
        for p in [Protocol::Sftp, Protocol::AmazonS3, Protocol::GoogleDrive] {
            ui.set_selected_connection(find(p).id.to_string().into());
            app.connect(find(p).id);
            wait(app, 450).await;
        }
        shot(app, dir, &format!("{t}-browse")).await;
        app.row_click(1, false, false, false);
        app.row_click(4, true, false, false);
        shot(app, dir, &format!("{t}-selected")).await;
        app.select_tab(1);
        shot(app, dir, &format!("{t}-encrypted")).await;

        let rows = [row("catalog.zip", true, 42.0, "Running", ""), row("report.pdf", false, 100.0, "Completed", ""), row("broken.bin", false, 10.0, "Failed", "Connection reset"), row("later.txt", true, 0.0, "Queued", "")];
        app.transfers.set_vec(rows);
        ui.set_active_transfers(2);
        ui.set_transfers_open(true);
        shot(app, dir, &format!("{t}-transfers")).await;
        ui.set_transfers_open(false);

        for (kind, name) in [(0, "settings"), (2, "settings-combo"), (1, "settings-lang")] {
            app.show_settings();
            app.settings.borrow_mut().theme = "System".into();
            crate::SettingsData::get(ui).set_theme(0);
            wait(app, 100).await;
            ui.set_shot(kind);
            shot(app, dir, &format!("{t}-{name}")).await;
            app.settings.borrow_mut().theme = theme.into();
            ui.set_shot(0);
            wait(app, 60).await;
            app.dismiss();
        }
        ui.set_shot(0);
        ui.set_overlay(Overlay::About);
        shot(app, dir, &format!("{t}-about")).await;
        app.dismiss();
        for (name, title, text) in [("prompt", "New folder", "Folder name"), ("confirm", "Delete", "Delete 2 selected items? This cannot be undone.")] {
            let a = app.clone();
            app.spawn(async move {
                if name == "prompt" { a.prompt(title.into(), text.into(), "docs").await.map(drop) } else { a.confirm(title.into(), text.into()).await.then_some(()) };
            });
            shot(app, dir, &format!("{t}-{name}")).await;
            app.dismiss();
        }
        for (kind, name, profile) in
            [(0, "editor-s3", Some(Protocol::AmazonS3)), (1, "editor-s3-end", Some(Protocol::AmazonS3)), (0, "editor-sftp", Some(Protocol::Sftp)), (0, "editor-new", None), (2, "editor-combo", None), (1, "editor-new-end", None)]
        {
            app.edit(profile.map(find));
            wait(app, 100).await;
            ui.set_shot(kind);
            shot(app, dir, &format!("{t}-{name}")).await;
            ui.set_shot(0);
            wait(app, 60).await;
            app.dismiss();
        }
    }
    app.set_language("ar");
    shot(app, dir, "arabic").await;
}
