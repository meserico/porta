//! The dialog that creates and edits connections. It works on a copy, written back only on save.
use crate::app::{App, argb};
use crate::{EditorData, Fields, Labels, Option as Choice, Overlay};
use porta_core::profile::{Profile, Protocol};
use porta_core::providers::{self, Field, Provider};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

pub fn protocol_choices() -> ModelRc<Choice> {
    ModelRc::new(VecModel::from_iter(providers::ALL.iter().map(|p| Choice { text: p.name.into(), dot: argb(p.accent) })))
}

impl App {
    pub fn setup_editor(self: &Rc<Self>) {
        let data = self.ui.global::<EditorData>();
        data.set_protocols(protocol_choices());
        let app = self.clone();
        data.on_set_protocol(move |i| app.editor_protocol(i as usize));
        let app = self.clone();
        data.on_cancel(move || app.dismiss());
        let app = self.clone();
        data.on_save(move |connect| app.editor_save(connect));
        let app = self.clone();
        data.on_browse_key(move || {
            let app = app.clone();
            app.clone().spawn(async move {
                let title = app.ui.global::<EditorData>().get_labels().key_file;
                if let Some(file) = app.file_dialog(&title).pick_file().await {
                    app.ui.global::<EditorData>().set_key_file(file.path().display().to_string().into());
                }
            });
        });
        let app = self.clone();
        data.on_delete(move || {
            let app = app.clone();
            app.clone().spawn(async move { app.editor_delete().await });
        });
    }

    pub fn edit(&self, existing: Option<Profile>) {
        let d = self.ui.global::<EditorData>();
        d.set_is_new(existing.is_none());
        let p = existing.unwrap_or_else(|| Profile { protocol: Protocol::Sftp, port: 22, ..Default::default() });
        let provider = providers::ALL.iter().position(|x| x.protocol == p.protocol).unwrap_or(0);
        d.set_name(p.name.as_str().into());
        d.set_host(p.host.as_str().into());
        d.set_port(if p.port == 0 { providers::ALL[provider].default_port } else { p.port }.to_string().into());
        d.set_username(p.username.as_str().into());
        d.set_password(p.password.as_str().into());
        d.set_root_path(p.root_path.as_str().into());
        d.set_bucket(p.bucket.as_str().into());
        d.set_region(p.region.as_str().into());
        d.set_endpoint(p.endpoint.as_str().into());
        d.set_domain(p.domain.as_str().into());
        d.set_key_file(p.key_file.as_str().into());
        d.set_client_id(p.client_id.as_str().into());
        d.set_client_secret(p.client_secret.as_str().into());
        d.set_accept_any(p.accept_any_certificate);
        d.set_encrypt(p.encryption_enabled);
        d.set_passphrase(p.encryption_passphrase.as_str().into());
        d.set_confirm(p.encryption_passphrase.as_str().into());
        d.set_error("".into());
        *self.editing.borrow_mut() = Some(p);
        self.show_provider(provider);
        self.ui.set_overlay(Overlay::Editor);
    }

    fn show_provider(&self, i: usize) {
        let p: &Provider = &providers::ALL[i];
        let d = self.ui.global::<EditorData>();
        d.set_protocol(i as i32);
        d.set_badge(p.badge.into());
        d.set_show(Fields {
            host: p.has(Field::Host),
            port: p.has(Field::Port),
            username: p.has(Field::Username),
            password: p.has(Field::Password),
            root_path: p.has(Field::RootPath),
            bucket: p.has(Field::Bucket),
            region: p.has(Field::Region),
            endpoint: p.has(Field::Endpoint),
            domain: p.has(Field::Domain),
            key_file: p.has(Field::KeyFile),
            client_id: p.has(Field::ClientId),
            client_secret: p.has(Field::ClientSecret),
            certificate: p.has(Field::AcceptAnyCertificate),
        });
        let key = |f| p.label_key(f).into();
        d.set_labels(Labels {
            username: key(Field::Username),
            password: key(Field::Password),
            bucket: key(Field::Bucket),
            endpoint: key(Field::Endpoint),
            key_file: key(Field::KeyFile),
            client_id: key(Field::ClientId),
            client_secret: key(Field::ClientSecret),
        });
    }

    fn editor_protocol(&self, i: usize) {
        let d = self.ui.global::<EditorData>();
        let old = &providers::ALL[d.get_protocol() as usize];
        // Keep a port the user typed, but not the default of the previous protocol.
        let port = d.get_port().parse::<u16>().unwrap_or(0);
        if port == 0 || port == old.default_port {
            d.set_port(providers::ALL[i].default_port.to_string().into());
        }
        self.show_provider(i);
    }

    fn editor_save(self: &Rc<Self>, connect: bool) {
        let d = self.ui.global::<EditorData>();
        if d.get_encrypt() && (d.get_passphrase().is_empty() || d.get_passphrase() != d.get_confirm()) {
            d.set_error(self.tr("Encryption.Mismatch").into());
            return;
        }
        let Some(mut p) = self.editing.borrow_mut().take() else { return };
        let provider = &providers::ALL[d.get_protocol() as usize];
        p.protocol = provider.protocol;
        p.host = d.get_host().trim().into();
        p.port = d.get_port().trim().parse().unwrap_or(provider.default_port);
        p.username = d.get_username().into();
        p.password = d.get_password().into();
        p.root_path = d.get_root_path().into();
        p.bucket = d.get_bucket().trim().into();
        p.region = d.get_region().trim().into();
        p.endpoint = d.get_endpoint().trim().into();
        p.domain = d.get_domain().into();
        p.key_file = d.get_key_file().into();
        p.client_id = d.get_client_id().trim().into();
        p.client_secret = d.get_client_secret().trim().into();
        p.accept_any_certificate = d.get_accept_any();
        p.encryption_enabled = d.get_encrypt();
        p.encryption_passphrase = d.get_passphrase().into();
        let fallbacks = [d.get_name().trim().to_string(), p.host.clone(), p.bucket.clone(), p.endpoint.clone(), provider.name.into()];
        p.name = fallbacks.into_iter().find(|n| !n.is_empty()).unwrap_or_default();
        // The token may have been renewed while the dialog was open.
        if let Some(saved) = self.store.lock().unwrap().get(p.id) {
            p.refresh_token = saved.refresh_token.clone();
        }

        let id = p.id;
        let saved = self.store.lock().unwrap().save(p);
        self.close_overlay();
        self.show_connections();
        if let Err(e) = saved {
            self.show_error(e.to_string());
            return;
        }
        // An open session still uses the old settings: open it again with the new ones.
        let was_open = self.close_session_of(id);
        if connect || was_open {
            self.connect(id);
        }
    }

    async fn editor_delete(self: &Rc<Self>) {
        let Some(p) = self.editing.borrow().clone() else { return };
        self.close_overlay();
        // Deleting also forgets the encryption passphrase, so it needs a confirmation.
        if !self.confirm(self.tr("Editor.Delete"), self.format("Dialog.DeleteConnection", &[&p.name])).await {
            // Back to the dialog, with what was typed.
            *self.editing.borrow_mut() = Some(p);
            self.ui.set_overlay(Overlay::Editor);
            return;
        }
        self.close_session_of(p.id);
        let removed = self.store.lock().unwrap().remove(p.id);
        self.show_connections();
        if let Err(e) = removed {
            self.show_error(e.to_string());
        }
    }
}
