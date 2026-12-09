//! One Jellyfin account; transport and SQLite stay on workers.
use crate::{
    credentials, library, prefs,
    servers::{self, Catalog},
    window,
};
use gtk::{glib, prelude::*};
use nyx_jellyfin::Client;
use nyx_media_model::*;
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
#[derive(Default)]
struct State {
    client: Option<Client>,
    catalog: Catalog,
    generation: u64,
    cancelled: Arc<AtomicBool>,
    busy: bool,
    error: Option<String>,
}
thread_local! {static STATE:RefCell<State>=RefCell::new(State::default());}
pub fn client() -> Option<Client> {
    STATE.with(|s| s.borrow().client.clone())
}
pub fn items() -> Vec<MediaItem> {
    STATE.with(|s| s.borrow().catalog.items.clone())
}
pub fn with_items<R>(f: impl FnOnce(&[MediaItem]) -> R) -> R {
    STATE.with(|s| f(&s.borrow().catalog.items))
}
pub fn latest_watch(item: MediaItem) -> MediaItem {
    STATE.with(|s| s.borrow().catalog.latest(item))
}
pub fn details_watch(item: &MediaItem, children: &[MediaItem], started: i64) {
    STATE.with(|s| s.borrow_mut().catalog.confirmed(item, children, started))
}
pub fn playback_watch(item: MediaItem, revision: i64) {
    if !prefs::get().jellyfin.is_some_and(|p| p.server == item.id.server) {
        return;
    }
    let (id, watch) = (item.id.clone(), item.watch.clone());
    if STATE.with(|s| s.borrow_mut().catalog.record(item, revision)) {
        library::watch_changed(id, watch)
    }
}
pub fn connection_state() -> crate::servers::ConnectionState {
    STATE.with(|s| {
        let s = s.borrow();
        let connected = s.client.is_some();
        let message = if !connected && s.error.as_deref() == Some("Server is offline") {
            "Jellyfin is offline · cached titles remain available".into()
        } else if let Some(error) = &s.error {
            format!("Jellyfin: {error}")
        } else if connected && s.busy {
            "Jellyfin connected · loading library…".into()
        } else if connected {
            "Jellyfin connected".into()
        } else if s.busy {
            "Connecting to Jellyfin…".into()
        } else {
            "Jellyfin is offline · cached titles remain available".into()
        };
        crate::servers::ConnectionState { provider: nyx_media_model::ProviderKind::Jellyfin, connected, busy: s.busy, message }
    })
}
fn begin() -> (u64, Arc<AtomicBool>) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.cancelled.store(true, Ordering::Relaxed);
        s.cancelled = Arc::new(AtomicBool::new(false));
        s.generation = s.generation.wrapping_add(1);
        s.busy = true;
        s.error = None;
        (s.generation, s.cancelled.clone())
    })
}
pub fn cancel() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.cancelled.store(true, Ordering::Relaxed);
        s.generation += 1;
        s.busy = false;
    })
}
enum SyncOutcome {
    Incremental { changed: Vec<MediaItem>, continuing: Vec<MediaItem> },
    Full(Vec<MediaItem>),
}
// Short-lived channel messages; the large one (a client and its libraries) comes once.
#[allow(clippy::large_enum_variant)]
enum Update {
    /// A library that couldn't be loaded: its title and why.
    Skipped(String, String),
    Cached(Vec<MediaItem>),
    Ready(Client, Vec<Library>),
    Batch(Vec<MediaItem>),
    Finished(Result<SyncOutcome, ProviderError>),
}
fn scope(items: &mut [MediaItem], known: &[MediaItem]) {
    let libraries: std::collections::HashMap<_, _> = known.iter().map(|i| (&i.id, &i.library_id)).collect();
    for item in items {
        if item.library_id.is_empty()
            && let Some(library) = libraries.get(&item.id).or_else(|| item.series.as_ref().and_then(|id| libraries.get(id)))
        {
            item.library_id = (*library).clone()
        }
    }
}
/// At startup: libraries synced recently fetch only what changed.
pub fn start() {
    sync(false);
}
/// The whole of every library.
pub fn refresh() {
    sync(true);
}
struct IncrementalDelta {
    changed: Vec<MediaItem>,
    counts: Vec<u64>,
}
/// What changed in `library` since `since`, without re-reading or rewriting unchanged
/// rows in SQLite; None when something was removed and only a full fetch will do.
/// Jellyfin counts a library's titles as one kind.
fn incremental(
    client: &Client,
    cache: &nyx_media_cache::Cache,
    library: &Library,
    marks: &nyx_media_cache::SyncMarks,
    since: i64,
    cancelled: &AtomicBool,
) -> Result<Option<IncrementalDelta>, ProviderError> {
    let mut changed = vec![];
    for field in [nyx_jellyfin::ChangeField::Metadata, nyx_jellyfin::ChangeField::Watched] {
        let mut next = None;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err(ProviderError::Failed("Refresh cancelled".into()));
            }
            let page = client.changed_page(&library.id, field, since, next.as_deref())?;
            changed.extend(page.items);
            if changed.len() > servers::MAX_TITLES {
                return Ok(None);
            }
            next = page.next;
            if next.is_none() {
                break;
            }
        }
    }
    let changed = crate::sync::dedup_changed(changed);
    let mut existing = cache
        .item_ids(client.server_id(), &library.id)
        .map_err(|_| ProviderError::Failed("Could not read the Jellyfin library cache".into()))?;
    let mut added = 0u64;
    for item in &changed {
        if existing.insert(item.id.id.clone()) {
            added += 1;
        }
    }
    let now = vec![client.count(&library.id)?];
    Ok(crate::sync::nothing_removed(&marks.counts, &now, &[added]).then_some(IncrementalDelta { changed, counts: now }))
}
fn sync(full: bool) {
    let Some(settings) = prefs::get().jellyfin else { return };
    let (generation, cancelled) = begin();
    let started = servers::revision();
    let device = prefs::get().client_id;
    let server = settings.server.clone();
    let (send, receive) = async_channel::bounded(2);
    std::thread::spawn(move || {
        let publish = |update| send.send_blocking(update).map_err(|_| ProviderError::Failed("Refresh cancelled".into()));
        let result = (|| {
            let mut cache = servers::database()?;
            if let Ok(items) = cache.all_items(&settings.server) {
                publish(Update::Cached(items))?
            }
            if cancelled.load(Ordering::Relaxed) {
                return Err(ProviderError::Failed("Refresh cancelled".into()));
            }
            let secret = credentials::load_for("jellyfin", &settings.address)?;
            let client = Client::connect(&settings.address, secret, &settings.user_id, &device)?;
            if client.server_id() != &settings.server {
                return Err(ProviderError::Failed(
                    "The Jellyfin server identity changed. Reconnect to choose the server.".into(),
                ));
            }
            let libraries = client.list_libraries()?;
            let keep: Vec<&str> = libraries.iter().map(|l| l.id.as_str()).collect();
            let _ = cache.prune_libraries(client.server_id(), &keep);
            publish(Update::Ready(client.clone(), libraries.clone()))?;
            let continuing = client.continue_page().map(|page| page.items).unwrap_or_default();
            let mut all_incremental = true;
            let mut inc_changed = Vec::new();
            let mut inc_libraries = Vec::new();
            let mut skipped_libraries = Vec::new();
            let mut all = vec![];
            for library in &libraries {
                let marks = cache.sync_marks(client.server_id(), &library.id).ok().flatten();
                let sync_started = crate::sync::now_secs();
                let loaded = (|| {
                    if let (crate::sync::Plan::Since(since), Some(marks)) =
                        (crate::sync::plan(marks.as_ref(), 1, sync_started, full), &marks)
                        && let Some(delta) = incremental(&client, &cache, library, marks, since, &cancelled)?
                    {
                        if !delta.changed.is_empty() {
                            publish(Update::Batch(delta.changed.clone()))?;
                        }
                        return Ok((delta.changed, delta.counts, false));
                    }
                    let mut items = vec![];
                    let mut pending = vec![];
                    let mut next = None;
                    loop {
                        if cancelled.load(Ordering::Relaxed) {
                            return Err(ProviderError::Failed("Refresh cancelled".into()));
                        }
                        let page = client.library_page(&library.id, next.as_deref())?;
                        pending.extend(page.items.iter().cloned());
                        items.extend(page.items);
                        if items.len() > servers::MAX_TITLES {
                            return Err(ProviderError::Failed(format!("more than {} titles", servers::MAX_TITLES)));
                        }
                        if (next.is_none() || pending.len() >= 500 || page.next.is_none()) && !pending.is_empty() {
                            publish(Update::Batch(std::mem::take(&mut pending)))?
                        }
                        next = page.next;
                        if next.is_none() {
                            // Without a count the next sync is a full one again.
                            let counts = client.count(&library.id).map(|n| vec![n]).unwrap_or_default();
                            return Ok((items, counts, true));
                        }
                    }
                })();
                if cancelled.load(Ordering::Relaxed) {
                    return Err(ProviderError::Failed("Refresh cancelled".into()));
                }
                let (items, counts, was_full) = match loaded {
                    Ok(loaded) => loaded,
                    Err(e @ (ProviderError::AuthenticationRequired | ProviderError::Offline)) => return Err(e),
                    // One library failing keeps the others; its cached titles stay.
                    Err(e) => {
                        publish(Update::Skipped(library.title.clone(), e.to_string()))?;
                        if all_incremental {
                            skipped_libraries.push(library.id.clone());
                        } else {
                            all.extend(cache.items(client.server_id(), &library.id).unwrap_or_default());
                        }
                        continue;
                    }
                };
                if was_full {
                    let new_marks = nyx_media_cache::SyncMarks { synced_at: sync_started, full_at: sync_started, counts };
                    cache
                        .replace_library_with_marks(client.server_id(), &library.id, &items, started, Some(&new_marks))
                        .map_err(|_| ProviderError::Failed("Could not save the Jellyfin library cache".into()))?;
                    if all_incremental {
                        for prev in inc_libraries.iter().chain(skipped_libraries.iter()) {
                            all.extend(cache.items(client.server_id(), prev).unwrap_or_default());
                        }
                        inc_changed.clear();
                        inc_libraries.clear();
                        skipped_libraries.clear();
                        all_incremental = false;
                    }
                    all.extend(items);
                } else {
                    let full_at = marks.map_or(sync_started, |m| m.full_at);
                    let new_marks = nyx_media_cache::SyncMarks { synced_at: sync_started, full_at, counts };
                    cache
                        .patch_library_with_marks(client.server_id(), &library.id, &items, None, started, Some(&new_marks))
                        .map_err(|_| ProviderError::Failed("Could not save the Jellyfin library cache".into()))?;
                    if all_incremental {
                        inc_changed.extend(items);
                        inc_libraries.push(library.id.clone());
                    } else {
                        all.extend(cache.items(client.server_id(), &library.id).unwrap_or_default());
                    }
                }
            }
            if all_incremental {
                inc_changed.extend(cache.playback_since(client.server_id(), started).map_err(|_| ProviderError::InvalidResponse)?);
                return Ok(SyncOutcome::Incremental { changed: inc_changed, continuing });
            }
            let mut continuing = continuing;
            scope(&mut continuing, &all);
            let mut catalog = Catalog::default();
            catalog.merge(all);
            let mut positions: std::collections::HashMap<_, _> =
                catalog.items.iter().enumerate().map(|(i, item)| (item.id.clone(), i)).collect();
            for item in continuing {
                if let Some(&idx) = positions.get(&item.id) {
                    let existing = &catalog.items[idx].watch;
                    if item.watch.updated_at > existing.updated_at
                        || (item.watch.updated_at == existing.updated_at && item.watch.position_ms > existing.position_ms)
                    {
                        catalog.items[idx].watch = item.watch;
                    }
                } else {
                    positions.insert(item.id.clone(), catalog.items.len());
                    catalog.items.push(item);
                }
            }
            for overlay in cache.playback_since(client.server_id(), started).map_err(|_| ProviderError::InvalidResponse)? {
                if let Some(&idx) = positions.get(&overlay.id) {
                    catalog.items[idx].watch = overlay.watch;
                } else {
                    positions.insert(overlay.id.clone(), catalog.items.len());
                    catalog.items.push(overlay);
                }
            }
            Ok(SyncOutcome::Full(catalog.items))
        })();
        let _ = publish(Update::Finished(result));
    });
    glib::spawn_future_local(async move {
        let mut connected = false;
        let mut shown = std::time::Instant::now();
        while let Ok(update) = receive.recv().await {
            if STATE.with(|s| s.borrow().generation) != generation || !prefs::get().jellyfin.is_some_and(|p| p.server == server) {
                break;
            }
            let done = matches!(&update, Update::Finished(_));
            match update {
                Update::Skipped(title, why) => {
                    window::status(&format!("Couldn't refresh the Jellyfin library {title} ({why}); keeping its cached titles"))
                }
                Update::Cached(items) => STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    if s.catalog.items.is_empty() {
                        s.catalog.items = items
                    }
                }),
                Update::Ready(client, libraries) => {
                    prefs::update(|p| {
                        p.jellyfin = Some(prefs::JellyfinSettings {
                            address: client.address(),
                            name: client.name.clone(),
                            server: server.clone(),
                            libraries,
                            user_id: client.user_id().into(),
                        })
                    });
                    let had_items = STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        s.client = Some(client);
                        !s.catalog.items.is_empty()
                    });
                    connected = true;
                    crate::artwork::retry_visible();
                    crate::playlists::on_connection_changed();
                    window::status("Jellyfin connected · loading libraries…");
                    if had_items {
                        continue;
                    }
                }
                Update::Batch(mut items) => {
                    STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        scope(&mut items, &s.catalog.items);
                        s.catalog.merge(items)
                    });
                    window::status("Jellyfin connected · loading libraries…");
                    // Each refresh rebuilds the whole catalog, so batches only show now and then.
                    if shown.elapsed() < crate::sync::BATCH_REFRESH {
                        continue;
                    }
                }
                Update::Finished(result) => {
                    STATE.with(|s| s.borrow_mut().busy = false);
                    let mut needs_refresh = true;
                    match result {
                        Ok(SyncOutcome::Incremental { changed, mut continuing }) => {
                            needs_refresh = STATE.with(|s| {
                                let mut state = s.borrow_mut();
                                scope(&mut continuing, &state.catalog.items);
                                let mut any = state.catalog.finish_incremental(&server, changed, None, started);
                                let mut extra = Vec::new();
                                for item in continuing {
                                    if state.catalog.watch.get(&item.id).is_some_and(|(rev, _)| *rev > started) {
                                        continue;
                                    }
                                    if let Some(pos) = state.catalog.items.iter().position(|i| i.id == item.id) {
                                        let existing = &mut state.catalog.items[pos];
                                        if item.watch.updated_at > existing.watch.updated_at
                                            || (item.watch.updated_at == existing.watch.updated_at
                                                && item.watch.position_ms > existing.watch.position_ms)
                                        {
                                            existing.watch = item.watch;
                                            any = true;
                                        }
                                    } else {
                                        extra.push(item);
                                    }
                                }
                                if !extra.is_empty() {
                                    state.catalog.merge(extra);
                                    any = true;
                                }
                                any
                            });
                            window::status("Jellyfin libraries updated");
                        }
                        Ok(SyncOutcome::Full(items)) => {
                            STATE.with(|s| s.borrow_mut().catalog.finish(&server, items, started));
                            crate::trim_heap();
                            window::status("Jellyfin libraries updated")
                        }
                        Err(error) => {
                            STATE.with(|s| s.borrow_mut().error = Some(error.to_string()));
                            if !connected || error == ProviderError::AuthenticationRequired {
                                STATE.with(|s| s.borrow_mut().client = None)
                            }
                            window::status(&format!("{error} · keeping loaded and cached Jellyfin titles"))
                        }
                    }
                    if needs_refresh {
                        library::refresh();
                    }
                    break;
                }
            }
            shown = std::time::Instant::now();
            library::refresh();
            if done {
                break;
            }
        }
    });
}
pub fn disconnect() {
    let Some(settings) = prefs::get().jellyfin else { return };
    let (generation, _) = begin();
    let server = settings.server.clone();
    nyx_core::cmd::background(
        move || {
            let _ = servers::database().map(|mut db| db.delete_server(&server));
            credentials::delete_for("jellyfin", &settings.address)
        },
        move |result| {
            if STATE.with(|s| s.borrow().generation) != generation {
                return;
            }
            STATE.with(|s| s.borrow_mut().busy = false);
            match result {
                Ok(()) => {
                    window::stop_server(&settings.server);
                    prefs::update(|p| p.jellyfin = None);
                    window::update_servers();
                    STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        s.catalog = Catalog::default();
                        s.client = None;
                        s.error = None;
                    });
                    crate::playlists::on_connection_changed();
                    crate::settings::refresh_if_open();
                    library::refresh();
                    window::status("Jellyfin disconnected")
                }
                Err(error) => window::status(&error.to_string()),
            }
        },
    );
}
pub fn connect_dialog() {
    let (dialog, card) = crate::widgets::dialog("Connect Jellyfin", 520);
    let address = gtk::Entry::new();
    address.set_placeholder_text(Some("https://server-address/jellyfin"));
    address.set_text(&prefs::get().jellyfin.map(|p| p.address).unwrap_or_default());
    let username = gtk::Entry::new();
    username.set_placeholder_text(Some("Username"));
    let password = gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text("Password").build();
    for (label, field) in [
        ("Server address", address.clone().upcast::<gtk::Widget>()),
        ("Username", username.clone().upcast()),
        ("Password", password.clone().upcast()),
    ] {
        card.append(&crate::widgets::label(label, "settings-option-title"));
        card.append(&field)
    }
    let message =
        crate::widgets::label("Sign in to your Jellyfin server. The access token is stored in your desktop keyring.", "dim");
    message.set_wrap(true);
    card.append(&message);
    let actions = crate::widgets::hbox(8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Not now");
    let connect = gtk::Button::with_label("Connect");
    connect.add_css_class("suggested-action");
    actions.append(&cancel);
    actions.append(&connect);
    card.append(&actions);
    let alive = Arc::new(AtomicBool::new(true));
    let a = alive.clone();
    dialog.connect_close_request(move |_| {
        a.store(false, Ordering::Relaxed);
        glib::Propagation::Proceed
    });
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close()
        }
    });
    let weak = dialog.downgrade();
    connect.connect_clicked(move |button| {
        let address = address.text().to_string();
        let username = username.text().trim().to_owned();
        let secret = password.text().to_string();
        password.set_text("");
        if username.is_empty() {
            message.set_text("Enter your Jellyfin username.");
            return;
        }
        button.set_sensitive(false);
        message.set_text("Connecting to Jellyfin…");
        let button = button.downgrade();
        let message = message.clone();
        let alive = alive.clone();
        let weak = weak.clone();
        let device = prefs::get().client_id;
        nyx_core::cmd::background(
            move || {
                let (client, token) = Client::authenticate(&address, &username, &secret, &device)?;
                let libraries = client.list_libraries()?;
                if !alive.load(Ordering::Relaxed) {
                    return Err(ProviderError::Failed("Sign-in cancelled".into()));
                }
                credentials::save_for("jellyfin", &client.address(), &token)?;
                Ok::<_, ProviderError>((client, libraries))
            },
            move |result| {
                let Some(dialog) = weak.upgrade() else { return };
                if !dialog.is_visible() {
                    return;
                }
                match result {
                    Ok((client, libraries)) => {
                        let server = client.server_id().clone();
                        let old = prefs::get().jellyfin;
                        let changed = old.as_ref().is_some_and(|p| p.server != server || p.user_id != client.user_id());
                        if changed && let Some(old) = old {
                            window::stop_server(&old.server);
                            let old_addr = old.address;
                            let old_server = old.server;
                            std::thread::spawn(move || {
                                let _ = credentials::delete_for("jellyfin", &old_addr);
                                if let Ok(mut db) = servers::database() {
                                    let _ = db.delete_server(&old_server);
                                }
                            });
                            STATE.with(|s| s.borrow_mut().catalog = Catalog::default())
                        }
                        prefs::update(|p| {
                            p.jellyfin = Some(prefs::JellyfinSettings {
                                address: client.address(),
                                name: client.name.clone(),
                                server,
                                libraries,
                                user_id: client.user_id().into(),
                            })
                        });
                        STATE.with(|s| s.borrow_mut().client = Some(client));
                        dialog.close();
                        nyx_ui::settings_card::close();
                        crate::playlists::on_connection_changed();
                        window::update_servers();
                        refresh();
                    }
                    Err(error) => {
                        message.set_text(&error.to_string());
                        if let Some(button) = button.upgrade() {
                            button.set_sensitive(true)
                        }
                    }
                }
            },
        );
    });
    dialog.present();
}
