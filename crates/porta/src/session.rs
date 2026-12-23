//! Open connections (tabs): navigation, listing, selection and file operations.
use crate::app::{App, argb};
use crate::{Action, Entry, Tab};
use porta_core::fs::{RemoteEntry, RemoteFs, list_sorted, path};
use porta_core::profile::Profile;
use porta_core::transfers::{Job, State, file_name};
use porta_core::{Error, i18n, known_hosts, providers};
use slint::{Model, ModelRc, VecModel};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct Session {
    pub id: u64,
    pub profile: Uuid,
    pub title: String,
    accent: u32,
    secure: bool,
    fs: Arc<dyn RemoteFs>,
    pub connected: bool,
    busy: bool,
    error: String,
    path: String,
    history: Vec<String>,
    filter: String,
    /// The whole folder, and the rows that pass the filter.
    all: Vec<RemoteEntry>,
    rows: Vec<usize>,
    /// Selected items, as indexes of `all`; `cursor` and `anchor` are rows.
    selected: HashSet<usize>,
    cursor: usize,
    anchor: usize,
    /// Only the latest navigation may update the view: slower, earlier ones are discarded.
    generation: u64,
    refresh_pending: bool,
    cancel: CancellationToken,
}

impl Session {
    fn apply_filter(&mut self) {
        let filter = self.filter.to_lowercase();
        self.rows = (0..self.all.len()).filter(|i| self.all[*i].name.to_lowercase().contains(&filter)).collect();
        // Hidden items must not take part in a deletion.
        let rows: HashSet<usize> = self.rows.iter().copied().collect();
        self.selected.retain(|i| rows.contains(i));
    }

    fn selection(&self) -> Vec<RemoteEntry> {
        self.rows.iter().filter(|i| self.selected.contains(i)).map(|i| self.all[*i].clone()).collect()
    }

    fn view(&self, i: usize) -> Entry {
        let e = &self.all[i];
        let ext = Path::new(&e.name).extension().map(|x| x.to_string_lossy().to_uppercase()).filter(|x| !e.is_dir && x.chars().count() <= 4).unwrap_or_default();
        // ".htaccess" is all extension for the badge, as it always was.
        let ext = if ext.is_empty() && !e.is_dir { e.name.strip_prefix('.').filter(|x| !x.contains('.') && x.chars().count() <= 4).map(str::to_uppercase).unwrap_or_default() } else { ext };
        Entry {
            name: e.name.as_str().into(),
            size: if e.is_dir { "—".into() } else { i18n::bytes(e.size).into() },
            modified: e.modified.map(i18n::date_time).unwrap_or_default().into(),
            ext: ext.into(),
            is_dir: e.is_dir,
            encrypted: e.encrypted,
            selected: self.selected.contains(&i),
        }
    }
}

/// Name for a local file. Remote names are untrusted: they must never leave the chosen folder.
fn safe_name(name: &str) -> Option<String> {
    let bad = |c: char| matches!(c, '/' | '\\' | '\0') || cfg!(windows) && (matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control());
    let name: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
    let name = if cfg!(windows) { name.trim_end_matches(['.', ' ']).to_string() } else { name };
    (!matches!(name.as_str(), "" | "." | "..")).then_some(name)
}

/// Folders (parents first) and files below a local folder. Links to folders are skipped: they can loop.
fn walk(local: PathBuf, remote: String, dirs: &mut Vec<String>, files: &mut Vec<(PathBuf, String)>) -> std::io::Result<()> {
    dirs.push(remote.clone());
    for e in std::fs::read_dir(&local)? {
        let e = e?;
        let target = path::join(&remote, &e.file_name().to_string_lossy());
        if e.file_type()?.is_dir() {
            walk(e.path(), target, dirs, files)?;
        } else if e.path().is_file() {
            files.push((e.path(), target));
        }
    }
    Ok(())
}

impl App {
    fn with<T>(&self, id: u64, f: impl FnOnce(&mut Session) -> T) -> Option<T> {
        self.sessions.borrow_mut().iter_mut().find(|s| s.id == id).map(f)
    }

    fn current_id(&self) -> Option<u64> {
        self.sessions.borrow().get(self.current.get()).map(|s| s.id)
    }

    /// Opens a connection, or shows it when it is already open.
    pub fn connect(self: &Rc<Self>, profile: Uuid) {
        if let Some(i) = self.sessions.borrow().iter().position(|s| s.profile == profile) {
            self.current.set(i);
        } else {
            let Some(mut p) = self.store.lock().unwrap().get(profile).cloned() else { return };
            p.last_used = Some(chrono::Local::now().fixed_offset());
            let opened = self.store.lock().unwrap().save(p.clone()).and_then(|()| providers::open(&p));
            match opened {
                Ok(fs) => self.add_session(p, fs),
                Err(e) => return self.show_error(self.format("Error.Connect", &[&e])),
            }
        }
        self.show_tabs();
    }

    fn add_session(self: &Rc<Self>, p: Profile, fs: Arc<dyn RemoteFs>) {
        let id = self.next_session.replace(self.next_session.get() + 1);
        self.sessions.borrow_mut().push(Session {
            id,
            profile: p.id,
            title: p.name,
            accent: providers::get(p.protocol).accent,
            secure: p.encryption_enabled,
            fs,
            connected: false,
            busy: true,
            error: String::new(),
            path: "/".into(),
            history: vec![],
            filter: String::new(),
            all: vec![],
            rows: vec![],
            selected: HashSet::new(),
            cursor: 0,
            anchor: 0,
            generation: 0,
            refresh_pending: false,
            cancel: CancellationToken::new(),
        });
        self.current.set(self.sessions.borrow().len() - 1);
        self.start(id);
    }

    /// Connects (again) and lists the folder the session is in.
    fn start(self: &Rc<Self>, id: u64) {
        let Some((fs, path, cancel)) = self.with(id, |s| {
            s.busy = true;
            s.error.clear();
            s.connected = false;
            (s.fs.clone(), s.path.clone(), s.cancel.clone())
        }) else {
            return;
        };
        self.show_session(id);
        let app = self.clone();
        self.spawn(async move {
            let result = loop {
                let (fs, cancel) = (fs.clone(), cancel.clone());
                let attempt = app.rt.spawn(async move {
                    tokio::select! {
                        _ = cancel.cancelled() => Err(Error::msg("Cancelled")),
                        r = async { fs.disconnect().await; fs.connect().await } => r,
                    }
                });
                match attempt.await.unwrap_or_else(|e| Err(Error::msg(e))) {
                    Err(Error::HostKey { host, port, fingerprint, changed }) if app.with(id, |_| ()).is_some() => {
                        let address = if port == 22 { host.clone() } else { format!("{host}:{port}") };
                        let text = app.format(if changed { "HostKey.Changed" } else { "HostKey.New" }, &[&address, &fingerprint]);
                        if !app.confirm(app.tr("HostKey.Title"), text).await {
                            break Err(Error::msg(app.tr("HostKey.Rejected")));
                        }
                        if let Err(e) = known_hosts::trust(&host, port, &fingerprint) {
                            break Err(e);
                        }
                    }
                    r => break r,
                }
            };
            let ok = result.is_ok();
            let open = app.with(id, |s| {
                s.connected = ok;
                s.busy = false;
                if let Err(e) = &result {
                    s.error = app.format("Error.Connect", &[e]);
                }
            });
            if open.is_none() {
                return;
            }
            app.show_connections();
            app.show_session(id);
            if ok {
                app.load(id, path, false);
            }
        });
    }

    /// Lists a folder. A quiet refresh keeps the view and the selection while it runs.
    fn load(self: &Rc<Self>, id: u64, dir: String, quiet: bool) {
        let Some((fs, cancel, generation)) = self
            .with(id, |s| {
                s.connected.then(|| {
                    s.generation += 1;
                    if !quiet {
                        s.busy = true;
                        s.error.clear();
                    }
                    (s.fs.clone(), s.cancel.clone(), s.generation)
                })
            })
            .flatten()
        else {
            return;
        };
        self.show_session(id);
        let app = self.clone();
        self.spawn(async move {
            let path = path::normalize(&dir);
            let listed = {
                let path = path.clone();
                app.rt.spawn(async move {
                    tokio::select! {
                        _ = cancel.cancelled() => Err(Error::msg("Cancelled")),
                        r = list_sorted(&*fs, &path) => r,
                    }
                })
            };
            let result = listed.await.unwrap_or_else(|e| Err(Error::msg(e)));
            let mut moved = false;
            app.with(id, |s| {
                if s.generation != generation {
                    return;
                }
                s.busy = false;
                match result {
                    Ok(items) => {
                        moved = s.path != path;
                        let keep: HashSet<String> = if moved { HashSet::new() } else { s.selected.iter().map(|i| s.all[*i].name.clone()).collect() };
                        s.selected = items.iter().enumerate().filter(|(_, e)| keep.contains(&e.name)).map(|(i, _)| i).collect();
                        s.all = items;
                        s.path = path;
                        if moved {
                            (s.cursor, s.anchor) = (0, 0);
                        }
                        s.apply_filter();
                    }
                    Err(_) if quiet => {}
                    Err(e) => s.error = e.to_string(),
                }
            });
            app.show_session(id);
            if moved && app.current_id() == Some(id) {
                app.ui.invoke_scroll_top();
            }
        });
    }

    fn navigate(self: &Rc<Self>, id: u64, dir: String) {
        self.with(id, |s| {
            if dir != s.path {
                s.history.push(s.path.clone());
            }
        });
        self.load(id, dir, false);
    }

    /// Refreshes a folder after changes made to it, at most every 300 ms.
    fn refresh_soon(self: &Rc<Self>, id: u64, dir: &str) {
        let wanted = self.with(id, |s| s.path == path::normalize(dir) && !std::mem::replace(&mut s.refresh_pending, true));
        if wanted != Some(true) {
            return;
        }
        let (app, dir) = (self.clone(), dir.to_string());
        slint::Timer::single_shot(Duration::from_millis(300), move || {
            if app.with(id, |s| { s.refresh_pending = false; s.path == path::normalize(&dir) }) == Some(true) {
                app.load(id, dir, true);
            }
        });
    }

    pub fn close_tab(self: &Rc<Self>, i: usize) {
        if i >= self.sessions.borrow().len() {
            return;
        }
        let s = self.sessions.borrow_mut().remove(i);
        // Stops the transfers of the session together with everything else it is doing.
        s.cancel.cancel();
        self.rt.spawn(async move { s.fs.disconnect().await });
        let current = self.current.get();
        let count = self.sessions.borrow().len();
        self.current.set(if i < current { current - 1 } else { current }.min(count.saturating_sub(1)));
        self.show_tabs();
        self.show_connections();
    }

    pub fn close_session_of(self: &Rc<Self>, profile: Uuid) -> bool {
        let i = self.sessions.borrow().iter().position(|s| s.profile == profile);
        if let Some(i) = i {
            self.close_tab(i);
        }
        i.is_some()
    }

    pub fn select_tab(self: &Rc<Self>, i: usize) {
        self.current.set(i);
        self.show_tabs();
    }

    pub fn show_tabs(&self) {
        let sessions = self.sessions.borrow();
        let tabs: Vec<Tab> = sessions.iter().map(|s| Tab { title: s.title.as_str().into(), accent: argb(s.accent) }).collect();
        self.ui.set_tabs(ModelRc::new(VecModel::from(tabs)));
        self.ui.set_current_tab(self.current.get() as i32);
        let id = sessions.get(self.current.get()).map(|s| s.id);
        drop(sessions);
        if let Some(id) = id {
            self.show_session(id);
        }
    }

    /// Updates the view, if the session is the visible one.
    pub fn show_session(&self, id: u64) {
        if self.current_id() != Some(id) {
            return;
        }
        let sessions = self.sessions.borrow();
        let Some(s) = sessions.iter().find(|s| s.id == id) else { return };
        let ui = &self.ui;
        ui.set_busy(s.busy);
        ui.set_error(s.error.as_str().into());
        ui.set_can_back(!s.history.is_empty());
        ui.set_can_up(s.path != "/");
        ui.set_secure(s.secure);
        ui.set_empty(s.rows.is_empty());
        ui.set_filter(s.filter.as_str().into());
        ui.set_items_label(self.format("Browser.Items", &[&s.rows.len()]).into());
        let crumbs = std::iter::once(s.title.as_str()).filter(|_| s.connected).chain(s.path.split('/').filter(|p| !p.is_empty() && s.connected));
        ui.set_crumbs(ModelRc::new(VecModel::from_iter(crumbs.map(Into::into))));
        self.entries.set_vec(s.rows.iter().map(|i| s.view(*i)).collect::<Vec<_>>());
    }

    fn show_selection(&self, id: u64) {
        let sessions = self.sessions.borrow();
        let Some(s) = sessions.iter().find(|s| s.id == id) else { return };
        for (row, i) in s.rows.iter().enumerate() {
            let selected = s.selected.contains(i);
            if let Some(mut e) = self.entries.row_data(row).filter(|e| e.selected != selected) {
                e.selected = selected;
                self.entries.set_row_data(row, e);
            }
        }
    }

    pub fn filter_changed(&self) {
        let Some(id) = self.current_id() else { return };
        let filter = self.ui.get_filter().to_string();
        self.with(id, |s| {
            s.filter = filter;
            s.apply_filter();
        });
        self.show_session(id);
        self.ui.invoke_scroll_top();
    }

    pub fn row_click(&self, row: usize, toggle: bool, extend: bool, right: bool) {
        let Some(id) = self.current_id() else { return };
        self.with(id, |s| {
            let Some(&i) = s.rows.get(row) else { return };
            if right {
                // The menu acts on the selection when it was opened on it.
                if !s.selected.contains(&i) {
                    s.selected = HashSet::from([i]);
                }
            } else if extend {
                let (a, b) = (s.anchor.min(row), s.anchor.max(row).min(s.rows.len() - 1));
                s.selected = s.rows[a.min(b)..=b].iter().copied().collect();
                s.cursor = row;
                return;
            } else if toggle {
                if !s.selected.remove(&i) {
                    s.selected.insert(i);
                }
            } else {
                s.selected = HashSet::from([i]);
            }
            (s.cursor, s.anchor) = (row, row);
        });
        self.show_selection(id);
    }

    pub fn row_move(&self, by: i32, extend: bool) {
        let Some(id) = self.current_id() else { return };
        let row = self.with(id, |s| {
            let last = s.rows.len().checked_sub(1)?;
            // The first key press selects the first row instead of skipping it.
            Some(if s.selected.is_empty() { 0 } else { s.cursor.saturating_add_signed(by as isize).min(last) })
        });
        if let Some(Some(row)) = row {
            self.row_click(row, false, extend, false);
            self.ui.invoke_reveal(row as i32);
        }
    }

    pub fn row_open(self: &Rc<Self>, row: i32) {
        let Some(id) = self.current_id() else { return };
        let entry = self
            .with(id, |s| {
                let row = if row < 0 { s.cursor } else { row as usize };
                s.rows.get(row).filter(|i| s.selected.contains(i)).map(|i| s.all[*i].clone())
            })
            .flatten();
        match entry {
            Some(e) if e.is_dir => self.navigate(id, e.path),
            Some(e) => self.download(id, vec![e]),
            None => {}
        }
    }

    pub fn crumb(self: &Rc<Self>, i: usize) {
        let Some(id) = self.current_id() else { return };
        let dir = self.with(id, |s| format!("/{}", s.path.split('/').filter(|p| !p.is_empty()).take(i).collect::<Vec<_>>().join("/")));
        self.navigate(id, dir.unwrap_or_default());
    }

    pub fn action(self: &Rc<Self>, action: Action) {
        let Some(id) = self.current_id() else { return };
        let Some((connected, failed, path, selection)) = self.with(id, |s| (s.connected, !s.error.is_empty(), s.path.clone(), s.selection())) else { return };
        match action {
            // After an error the connection may be gone, so it is made again.
            Action::Refresh if failed || !connected => self.start(id),
            _ if !connected => {}
            Action::Refresh => self.load(id, path, false),
            Action::Back => {
                if let Some(Some(dir)) = self.with(id, |s| s.history.pop()) {
                    self.load(id, dir, false);
                }
            }
            Action::Up => self.navigate(id, path::parent(&path).to_string()),
            Action::SelectAll => {
                self.with(id, |s| s.selected = s.rows.iter().copied().collect());
                self.show_selection(id);
            }
            Action::Download => self.download(id, selection),
            Action::Upload => {
                let app = self.clone();
                self.spawn(async move {
                    let dialog = app.file_dialog("Toolbar.Upload");
                    if let Some(files) = dialog.pick_files().await {
                        app.upload(id, files.iter().map(|f| f.path().to_path_buf()).collect()).await;
                    }
                });
            }
            Action::NewFolder => {
                let app = self.clone();
                self.spawn(async move {
                    let Some(name) = app.prompt(app.tr("Dialog.NewFolderTitle"), app.tr("Dialog.NewFolderPrompt"), "").await else { return };
                    let target = path::join(&path, &name);
                    app.operate(id, path, async move |fs| fs.create_dir(&target).await).await;
                });
            }
            Action::Rename => {
                let Some(entry) = selection.into_iter().next() else { return };
                let app = self.clone();
                self.spawn(async move {
                    let Some(name) = app.prompt(app.tr("Dialog.RenameTitle"), app.tr("Dialog.RenamePrompt"), &entry.name).await else { return };
                    if name != entry.name {
                        let target = path::join(&path, &name);
                        app.operate(id, path, async move |fs| fs.rename(&entry, &target).await).await;
                    }
                });
            }
            Action::Delete => {
                if selection.is_empty() {
                    return;
                }
                let app = self.clone();
                self.spawn(async move {
                    if !app.confirm(app.tr("Dialog.DeleteTitle"), app.format("Dialog.DeleteConfirm", &[&selection.len()])).await {
                        return;
                    }
                    let delete = async move |fs: Arc<dyn RemoteFs>| {
                        for e in &selection {
                            fs.delete(e).await?;
                        }
                        Ok(())
                    };
                    app.operate(id, path, delete).await;
                });
            }
        }
    }

    /// Runs a change in the background and lists the folder again, also after a partial failure.
    async fn operate<F>(self: &Rc<Self>, id: u64, dir: String, op: impl FnOnce(Arc<dyn RemoteFs>) -> F)
    where
        F: Future<Output = porta_core::Result<()>> + Send + 'static,
    {
        let Some((fs, cancel)) = self.with(id, |s| {
            s.busy = true;
            s.error.clear();
            (s.fs.clone(), s.cancel.clone())
        }) else {
            return;
        };
        self.show_session(id);
        let work = op(fs);
        let result = self.rt.spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => Ok(()),
                r = work => r,
            }
        });
        let result = result.await.unwrap_or_else(|e| Err(Error::msg(e)));
        self.with(id, |s| {
            s.busy = false;
            if let Err(e) = &result {
                s.error = match e {
                    Error::Exists(name) => self.format("Error.Exists", &[name]),
                    e => e.to_string(),
                };
            }
        });
        self.show_session(id);
        self.load(id, dir, result.is_err());
    }

    /// Files dropped on the window.
    pub fn drop_files(self: &Rc<Self>, files: Vec<PathBuf>) {
        if let Some(id) = self.current_id() {
            let app = self.clone();
            self.spawn(async move { app.upload(id, files).await });
        }
    }

    pub async fn upload(self: &Rc<Self>, id: u64, sources: Vec<PathBuf>) {
        let sources: Vec<(PathBuf, String)> = sources.into_iter().map(|p| { let n = file_name(&p); (p, n) }).filter(|(_, n)| !n.is_empty()).collect();
        let Some(Some((fs, cancel, dir, existing))) = self.with(id, |s| {
            s.connected.then(|| (s.fs.clone(), s.cancel.clone(), s.path.clone(), sources.iter().filter(|(_, n)| s.all.iter().any(|e| e.name == *n)).count()))
        }) else {
            return;
        };
        if existing > 0 && !self.confirm(self.tr("Dialog.OverwriteTitle"), self.format("Dialog.OverwriteConfirm", &[&existing])).await {
            return;
        }
        let target = dir.clone();
        let scan = self.rt.spawn_blocking(move || {
            let (mut dirs, mut files) = (vec![], vec![]);
            for (local, name) in sources {
                let remote = path::join(&target, &name);
                if local.is_dir() {
                    walk(local, remote, &mut dirs, &mut files)?;
                } else if local.is_file() {
                    files.push((local, remote));
                }
            }
            Ok::<_, std::io::Error>((dirs, files))
        });
        let (dirs, files) = match scan.await.map_err(std::io::Error::other).and_then(|r| r) {
            Ok(found) => found,
            Err(e) => return self.session_error(id, e.to_string()),
        };
        if !dirs.is_empty() {
            let (fs, cancel) = (fs.clone(), cancel.clone());
            let make = async move {
                for d in &dirs {
                    // It may exist already; if it cannot be made, the uploads into it report why.
                    let _ = fs.create_dir(d).await;
                }
            };
            let _ = self.rt.spawn(async move { tokio::select! { _ = cancel.cancelled() => {}, _ = make => {} } }).await;
            self.refresh_soon(id, &dir);
        }
        for (local, remote) in files {
            let parent = path::parent(&remote).to_string();
            let done = self.enqueue(fs.clone(), Job::Upload { local, remote }, cancel.child_token());
            let app = self.clone();
            self.spawn(async move {
                if done.await.is_ok_and(|s| s == State::Completed) {
                    app.refresh_soon(id, &parent);
                }
            });
        }
    }

    fn download(self: &Rc<Self>, id: u64, entries: Vec<RemoteEntry>) {
        if entries.is_empty() {
            return;
        }
        let app = self.clone();
        self.spawn(async move {
            let mut dialog = app.file_dialog("Toolbar.Download");
            if let Some(last) = app.settings.borrow().last_download_folder.as_ref().filter(|p| p.is_dir()) {
                dialog = dialog.set_directory(last);
            }
            let Some(folder) = dialog.pick_folder().await else { return };
            let folder = folder.path().to_path_buf();
            app.change_settings(|s| s.last_download_folder = Some(folder.clone()));
            app.download_to(id, entries, folder).await;
        });
    }

    pub async fn download_to(self: &Rc<Self>, id: u64, entries: Vec<RemoteEntry>, folder: PathBuf) {
        let Some((fs, cancel)) = self.with(id, |s| (s.fs.clone(), s.cancel.clone())) else { return };
        let mut pending: Vec<(RemoteEntry, PathBuf)> = entries.into_iter().rev().map(|e| (e, folder.clone())).collect();
        while let Some((entry, dir)) = pending.pop() {
            let Some(name) = safe_name(&entry.name) else { continue };
            let local = dir.join(name);
            if !entry.is_dir {
                drop(self.enqueue(fs.clone(), Job::Download { entry, local }, cancel.child_token()));
                continue;
            }
            let (fs, cancel) = (fs.clone(), cancel.clone());
            let listed = self.rt.spawn(async move {
                let list = async {
                    tokio::fs::create_dir_all(&local).await?;
                    Ok(list_sorted(&*fs, &entry.path).await?.into_iter().rev().map(|e| (e, local.clone())).collect::<Vec<_>>())
                };
                tokio::select! { _ = cancel.cancelled() => Ok(vec![]), r = list => r }
            });
            match listed.await.unwrap_or_else(|e| Err(Error::msg(e))) {
                Ok(children) => pending.extend(children),
                Err(e) => return self.session_error(id, e.to_string()),
            }
        }
    }

    fn session_error(&self, id: u64, error: String) {
        self.with(id, |s| s.error = error);
        self.show_session(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_names_stay_in_the_folder() {
        assert_eq!(safe_name("../../etc/passwd").as_deref(), Some(".._.._etc_passwd"));
        assert_eq!(safe_name("a\\b").as_deref(), Some("a_b"));
        assert_eq!((safe_name(".."), safe_name("."), safe_name("")), (None, None, None));
    }
}
