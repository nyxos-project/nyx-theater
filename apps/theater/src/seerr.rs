//! Seerr session management, TTL feed cache, request deduplication, and dialogs.
use crate::{credentials, prefs, servers, widgets, window};
use gtk::{glib, prelude::*};
use nyx_media_model::{ItemId, MediaItem, MediaKind, ProviderKind, Secret, ServerId};
use nyx_seerr::{
    Client, SeerrAuth, SeerrAuthMode, SeerrDetailBundle, SeerrError, SeerrGenre, SeerrMediaInfo, SeerrMediaStatus,
    SeerrRequest, SeerrRequestStatus, SeerrSearchResults, SeerrSeasonInfo,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const FEED_TTL: Duration = Duration::from_secs(120);
const GENRE_TTL: Duration = Duration::from_secs(1800);

#[derive(Default)]
struct State {
    client: Option<Client>,
    busy: bool,
    error: Option<String>,
    auth_expired: bool,
    generation: u64,
}

#[derive(Clone)]
struct FeedEntry {
    items: Vec<MediaItem>,
    fetched_at: Instant,
}

#[derive(Default)]
struct Cache {
    rows: HashMap<String, FeedEntry>,
    movie_genres: HashMap<u64, String>,
    tv_genres: HashMap<u64, String>,
    genres_at: Option<Instant>,
    media_info: HashMap<ItemId, SeerrMediaInfo>,
    summary: HashMap<String, MediaItem>,
    in_flight: HashSet<String>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn cache() -> &'static RwLock<Cache> {
    static CACHE: OnceLock<RwLock<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(Cache::default()))
}

pub fn is_configured() -> bool {
    prefs::get().seerr.is_some()
}

pub fn is_online() -> bool {
    STATE.with(|s| s.borrow().client.is_some() && !s.borrow().auth_expired)
}

pub fn client() -> Option<Client> {
    STATE.with(|s| s.borrow().client.clone())
}

pub fn cached_media_info(id: &ItemId) -> Option<SeerrMediaInfo> {
    cache().read().ok()?.media_info.get(id).cloned()
}

pub fn clear_caches() {
    if let Ok(mut c) = cache().write() {
        c.rows.clear();
        c.movie_genres.clear();
        c.tv_genres.clear();
        c.genres_at = None;
        c.media_info.clear();
        c.summary.clear();
        c.in_flight.clear();
    }
}

pub fn connection_state() -> servers::ConnectionState {
    STATE.with(|s| {
        let s = s.borrow();
        let connected = s.client.is_some() && !s.auth_expired;
        let version = prefs::get().seerr.and_then(|cfg| cfg.server_version);
        let message = if s.auth_expired {
            "Seerr session expired — sign in again".into()
        } else if let Some(err) = &s.error {
            format!("Seerr: {err}")
        } else if connected {
            match version {
                Some(v) if !v.is_empty() => format!("Seerr {v} connected"),
                _ => "Seerr connected".into(),
            }
        } else if s.busy {
            "Connecting to Seerr…".into()
        } else {
            "Seerr is offline".into()
        };
        servers::ConnectionState { provider: ProviderKind::Seerr, connected, busy: s.busy, message }
    })
}

fn begin() -> u64 {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.generation = s.generation.wrapping_add(1);
        s.busy = true;
        s.error = None;
        s.generation
    })
}

pub fn cancel() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.generation = s.generation.wrapping_add(1);
        s.busy = false;
    });
}

fn build_client(settings: &prefs::SeerrSettings, secret: Secret) -> Result<Client, SeerrError> {
    let auth = match settings.auth_mode {
        SeerrAuthMode::ApiKey => SeerrAuth::ApiKey(secret),
        SeerrAuthMode::Plex | SeerrAuthMode::Jellyfin | SeerrAuthMode::Local => SeerrAuth::Cookie(secret),
    };
    Client::new(&settings.address, auth)
}

pub fn start() {
    verify_session(false);
}

pub fn refresh() {
    if let Ok(mut c) = cache().write() {
        c.rows.clear();
    }
    verify_session(true);
}

fn verify_session(notify_discover: bool) {
    let Some(settings) = prefs::get().seerr else { return };
    let generation = begin();
    let address = settings.address.clone();
    nyx_core::cmd::background(
        move || {
            let secret = credentials::load_seerr(&address)
                .map_err(|e| SeerrError::AuthExpired(e.to_string()))?;
            let client = build_client(&settings, secret)?;
            let st = client.status()?;
            let user = client.me()?;
            Ok::<_, SeerrError>((client, st, user))
        },
        move |result| {
            let current = STATE.with(|s| s.borrow().generation == generation);
            if !current {
                return;
            }
            STATE.with(|s| s.borrow_mut().busy = false);
            match result {
                Ok((client, st, user)) => {
                    prefs::update(|p| {
                        if let Some(cfg) = &mut p.seerr {
                            cfg.user_id = Some(user.id);
                            cfg.display_name = Some(user.display_name);
                            cfg.permissions = user.permissions;
                            cfg.server_version = Some(st.version);
                        }
                    });
                    let client_bg = client.clone();
                    let uid = user.id;
                    STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        s.client = Some(client);
                        s.auth_expired = false;
                        s.error = None;
                    });
                    window::update_servers();
                    nyx_core::cmd::background(
                        move || fetch_my_requests(&client_bg, Some(uid)),
                        |res| {
                            if let Ok(feeds) = res {
                                notify_fulfilled_requests(&feeds.my_requests);
                            }
                        },
                    );
                    if notify_discover {
                        crate::library::refresh();
                    }
                }
                Err(err @ SeerrError::AuthExpired(_)) => {
                    STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        s.client = None;
                        s.auth_expired = true;
                        s.error = Some(err.to_string());
                    });
                    window::update_servers();
                    window::status("Seerr session expired — sign in again in Settings");
                }
                Err(err) => {
                    STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        s.client = None;
                        s.auth_expired = false;
                        s.error = Some(err.to_string());
                    });
                    window::update_servers();
                }
            }
        },
    );
}

pub fn disconnect() {
    let Some(settings) = prefs::get().seerr else { return };
    let generation = begin();
    let client = client();
    nyx_core::cmd::background(
        move || {
            if let Some(c) = client {
                c.logout();
            }
            credentials::delete_seerr(&settings.address)
        },
        move |result| {
            if STATE.with(|s| s.borrow().generation) != generation {
                return;
            }
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.busy = false;
                s.client = None;
                s.auth_expired = false;
                s.error = None;
            });
            clear_caches();
            match result {
                Ok(()) => {
                    prefs::update(|p| p.seerr = None);
                    crate::settings::refresh_if_open();
                    window::update_servers();
                    crate::library::refresh();
                    window::status("Seerr disconnected");
                }
                Err(e) => window::status(&e.to_string()),
            }
        },
    );
}

fn note_error(err: &SeerrError) {
    if matches!(err, SeerrError::AuthExpired(_)) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.auth_expired = true;
            s.error = Some(err.to_string());
        });
        glib::idle_add_local_once(window::update_servers);
    }
}

fn ensure_genres(client: &Client) -> HashMap<u64, String> {
    if let Ok(c) = cache().read()
        && c.genres_at.is_some_and(|t| t.elapsed() < GENRE_TTL)
        && (!c.movie_genres.is_empty() || !c.tv_genres.is_empty())
    {
        let mut combined = c.movie_genres.clone();
        combined.extend(c.tv_genres.iter().map(|(&k, v)| (k, v.clone())));
        return combined;
    }
    let mg: HashMap<u64, String> = client.movie_genres().unwrap_or_default().into_iter().map(|g| (g.id, g.name)).collect();
    let tg: HashMap<u64, String> = client.tv_genres().unwrap_or_default().into_iter().map(|g| (g.id, g.name)).collect();
    let mut combined = mg.clone();
    combined.extend(tg.iter().map(|(&k, v)| (k, v.clone())));
    if let Ok(mut c) = cache().write() {
        if !mg.is_empty() {
            c.movie_genres = mg;
        }
        if !tg.is_empty() {
            c.tv_genres = tg;
        }
        c.genres_at = Some(Instant::now());
    }
    combined
}

pub fn all_genres_sync(client: &Client) -> Vec<SeerrGenre> {
    let map = ensure_genres(client);
    let mut out: Vec<_> = map.into_iter().map(|(id, name)| SeerrGenre { id, name }).collect();
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

fn cached_feed(
    client: &Client,
    key: &str,
    force: bool,
    fetch: impl FnOnce(&Client, &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError>,
) -> Result<Vec<MediaItem>, SeerrError> {
    if !force
        && let Ok(c) = cache().read()
        && let Some(entry) = c.rows.get(key)
        && entry.fetched_at.elapsed() < FEED_TTL
    {
        return Ok(entry.items.clone());
    }
    let genres = ensure_genres(client);
    let (items, info) = fetch(client, &genres).inspect_err(note_error)?;
    if let Ok(mut c) = cache().write() {
        c.media_info.extend(info);
        c.rows.insert(key.to_owned(), FeedEntry { items: items.clone(), fetched_at: Instant::now() });
    }
    Ok(items)
}

#[derive(Clone, Default)]
pub struct DiscoverFeeds {
    pub trending: Vec<MediaItem>,
    pub popular_movies: Vec<MediaItem>,
    pub popular_tv: Vec<MediaItem>,
    pub upcoming_movies: Vec<MediaItem>,
    pub upcoming_tv: Vec<MediaItem>,
    pub genre_movies: Vec<MediaItem>,
    pub genre_tv: Vec<MediaItem>,
    pub my_requests: Vec<SeerrRequest>,
}

pub fn fetch_discover_all(client: &Client, force: bool) -> Result<DiscoverFeeds, SeerrError> {
    std::thread::scope(|s| {
        let t = s.spawn(|| cached_feed(client, "trending", force, |c, g| c.trending(1, g)));
        let pm = s.spawn(|| cached_feed(client, "popular_movies", force, |c, g| c.popular_movies(1, g)));
        let pt = s.spawn(|| cached_feed(client, "popular_tv", force, |c, g| c.popular_tv(1, g)));
        let um = s.spawn(|| cached_feed(client, "upcoming_movies", force, |c, g| c.upcoming_movies(1, g)));
        let ut = s.spawn(|| cached_feed(client, "upcoming_tv", force, |c, g| c.upcoming_tv(1, g)));
        let results = [
            t.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into()))),
            pm.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into()))),
            pt.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into()))),
            um.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into()))),
            ut.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into()))),
        ];
        if let Some(Err(e)) = results.iter().find(|r| matches!(r, Err(SeerrError::AuthExpired(_)))) {
            return Err(e.clone());
        }
        if results.iter().all(Result::is_err) {
            return Err(results.into_iter().find_map(Result::err).unwrap());
        }
        let [t, pm, pt, um, ut] = results;
        Ok(DiscoverFeeds {
            trending: t.unwrap_or_default(),
            popular_movies: pm.unwrap_or_default(),
            popular_tv: pt.unwrap_or_default(),
            upcoming_movies: um.unwrap_or_default(),
            upcoming_tv: ut.unwrap_or_default(),
            ..Default::default()
        })
    })
}

pub fn fetch_discover_movies(client: &Client, force: bool) -> Result<DiscoverFeeds, SeerrError> {
    std::thread::scope(|s| {
        let pm = s.spawn(|| cached_feed(client, "popular_movies", force, |c, g| c.popular_movies(1, g)));
        let um = s.spawn(|| cached_feed(client, "upcoming_movies", force, |c, g| c.upcoming_movies(1, g)));
        let pm = pm.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into())))?;
        let um = um.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into())))?;
        Ok(DiscoverFeeds { popular_movies: pm, upcoming_movies: um, ..Default::default() })
    })
}

pub fn fetch_discover_shows(client: &Client, force: bool) -> Result<DiscoverFeeds, SeerrError> {
    std::thread::scope(|s| {
        let pt = s.spawn(|| cached_feed(client, "popular_tv", force, |c, g| c.popular_tv(1, g)));
        let ut = s.spawn(|| cached_feed(client, "upcoming_tv", force, |c, g| c.upcoming_tv(1, g)));
        let pt = pt.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into())))?;
        let ut = ut.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into())))?;
        Ok(DiscoverFeeds { popular_tv: pt, upcoming_tv: ut, ..Default::default() })
    })
}

pub fn fetch_discover_genre(client: &Client, genre_id: u64, force: bool) -> Result<DiscoverFeeds, SeerrError> {
    std::thread::scope(|s| {
        let gm = s.spawn(|| cached_feed(client, &format!("genre_m_{genre_id}"), force, |c, g| c.movies_by_genre(genre_id, 1, g)));
        let gt = s.spawn(|| cached_feed(client, &format!("genre_t_{genre_id}"), force, |c, g| c.tv_by_genre(genre_id, 1, g)));
        let gm = gm.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into()))).unwrap_or_default();
        let gt = gt.join().unwrap_or_else(|_| Err(SeerrError::Unavailable("Worker panicked".into()))).unwrap_or_default();
        Ok(DiscoverFeeds { genre_movies: gm, genre_tv: gt, ..Default::default() })
    })
}

pub fn notify_fulfilled_requests(reqs: &[SeerrRequest]) {
    let already = prefs::get().seerr_notified_fulfilled;
    let mut newly_fulfilled = Vec::new();
    for req in reqs {
        if req.tmdb_id == 0 || already.contains(&req.tmdb_id) {
            continue;
        }
        let available = req.media_status == nyx_seerr::SeerrMediaStatus::Available
            || !crate::availability::find_in_library(&request_to_media_item(req)).is_empty();
        if available {
            newly_fulfilled.push((req.tmdb_id, req.title.clone()));
        }
    }
    if newly_fulfilled.is_empty() {
        return;
    }
    prefs::update(|p| {
        for (id, _) in &newly_fulfilled {
            if !p.seerr_notified_fulfilled.contains(id) {
                p.seerr_notified_fulfilled.push(*id);
            }
        }
        if p.seerr_notified_fulfilled.len() > 500 {
            let drain = p.seerr_notified_fulfilled.len() - 500;
            p.seerr_notified_fulfilled.drain(0..drain);
        }
    });
    if let Some((_, title)) = newly_fulfilled.first() {
        if newly_fulfilled.len() == 1 {
            window::status(&format!("{title} is now available in your library!"));
        } else {
            window::status(&format!("{} requested titles are now available in your library!", newly_fulfilled.len()));
        }
    }
}

pub fn fetch_my_requests(client: &Client, user_id: Option<u64>) -> Result<DiscoverFeeds, SeerrError> {
    let mut reqs = client.requests(50, 0, "all", user_id).inspect_err(note_error)?;
    for req in &mut reqs {
        if req.tmdb_id == 0 {
            continue;
        }
        let key = format!("{}:{}", if req.media_kind == MediaKind::Series { "tv" } else { "movie" }, req.tmdb_id);
        if let Some(cached) = cache().read().ok().and_then(|c| c.summary.get(&key).cloned()) {
            req.title = cached.title;
            req.year = cached.year.or(req.year);
            req.poster_path = cached.poster.or_else(|| req.poster_path.clone());
            req.backdrop_path = cached.backdrop.or_else(|| req.backdrop_path.clone());
            continue;
        }
        let needs_meta =
            req.poster_path.is_none() || req.title.starts_with("Movie #") || req.title.starts_with("TV Show #");
        if !needs_meta {
            continue;
        }
        let bundle = if req.media_kind == MediaKind::Series {
            client.tv_details(req.tmdb_id).ok()
        } else {
            client.movie_details(req.tmdb_id).ok()
        };
        if let Some(bundle) = bundle {
            let item = bundle.item;
            req.title = item.title.clone();
            req.year = item.year.or(req.year);
            req.poster_path = item.poster.clone().or_else(|| req.poster_path.clone());
            req.backdrop_path = item.backdrop.clone().or_else(|| req.backdrop_path.clone());
            if let Ok(mut c) = cache().write() {
                if let Some(info) = bundle.media_info {
                    c.media_info.insert(item.id.clone(), info);
                }
                c.summary.insert(key, item);
            }
        }
    }
    Ok(DiscoverFeeds { my_requests: reqs, ..Default::default() })
}

pub fn request_to_media_item(req: &SeerrRequest) -> MediaItem {
    let prefix = if req.media_kind == MediaKind::Series { "tv" } else { "movie" };
    let server = ServerId { provider: ProviderKind::Seerr, id: "default".into() };
    MediaItem {
        id: ItemId { server, id: format!("{prefix}:{}", req.tmdb_id) },
        library_id: "seerr".into(),
        kind: req.media_kind,
        title: req.title.clone(),
        tv: Default::default(),
        metadata: Default::default(),
        summary: String::new(),
        year: req.year,
        external_ids: nyx_media_model::ExternalIds {
            tmdb: (req.tmdb_id > 0).then(|| req.tmdb_id.to_string()),
            tvdb: req.tvdb_id.map(|n| n.to_string()),
            imdb: None,
        },
        parent: None,
        series: None,
        season_number: None,
        episode_number: None,
        duration_ms: None,
        added_at: None,
        poster: req.poster_path.clone(),
        backdrop: req.backdrop_path.clone(),
        versions: Vec::new(),
        watch: Default::default(),
    }
}

pub fn search_sync(client: &Client, query: &str) -> Result<SeerrSearchResults, SeerrError> {
    let genres = ensure_genres(client);
    let res = client.search(query, 1, &genres).inspect_err(note_error)?;
    if let Ok(mut c) = cache().write() {
        c.media_info.extend(res.media_info.clone());
    }
    Ok(res)
}

pub fn tmdb_id_of(item: &MediaItem) -> Option<u64> {
    item.external_ids
        .tmdb
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or_else(|| item.id.id.split_once(':').and_then(|(_, n)| n.parse::<u64>().ok()))
}

pub fn details_bundle_sync(client: &Client, item: &MediaItem) -> Result<SeerrDetailBundle, SeerrError> {
    let tmdb_id = tmdb_id_of(item).ok_or_else(|| SeerrError::BadRequest(format!("Missing TMDB ID for {}", item.title)))?;
    let bundle = match item.kind {
        MediaKind::Series => client.tv_details(tmdb_id),
        _ => client.movie_details(tmdb_id),
    }
    .inspect_err(note_error)?;
    if let Ok(mut c) = cache().write()
        && let Some(info) = &bundle.media_info
    {
        c.media_info.insert(bundle.item.id.clone(), info.clone());
    }
    Ok(bundle)
}

pub fn request_movie_async(tmdb_id: u64, title: String, on_done: impl FnOnce(Result<SeerrRequest, String>) + 'static) {
    let Some(client) = client() else {
        on_done(Err("Seerr is not connected".into()));
        return;
    };
    let lock = format!("movie:{tmdb_id}");
    if let Ok(mut c) = cache().write()
        && !c.in_flight.insert(lock.clone())
    {
        on_done(Err("Request already in progress".into()));
        return;
    }
    nyx_core::cmd::background(
        move || {
            let res = client.request_movie(tmdb_id).map_err(|e| {
                note_error(&e);
                e.to_string()
            });
            if let Ok(mut c) = cache().write() {
                c.in_flight.remove(&lock);
                if res.is_ok() {
                    c.rows.clear();
                }
            }
            res
        },
        move |res| {
            if res.is_ok() {
                window::status(&format!("Requested {title}"));
            }
            on_done(res);
        },
    );
}

pub fn request_tv_async(
    tmdb_id: u64,
    seasons: Vec<u32>,
    tvdb_id: Option<u64>,
    title: String,
    on_done: impl FnOnce(Result<SeerrRequest, String>) + 'static,
) {
    let Some(client) = client() else {
        on_done(Err("Seerr is not connected".into()));
        return;
    };
    let lock = format!("tv:{tmdb_id}");
    if let Ok(mut c) = cache().write()
        && !c.in_flight.insert(lock.clone())
    {
        on_done(Err("Request already in progress".into()));
        return;
    }
    let count = seasons.len();
    nyx_core::cmd::background(
        move || {
            let res = client.request_tv(tmdb_id, &seasons, tvdb_id).map_err(|e| {
                note_error(&e);
                e.to_string()
            });
            if let Ok(mut c) = cache().write() {
                c.in_flight.remove(&lock);
                if res.is_ok() {
                    c.rows.clear();
                }
            }
            res
        },
        move |res| {
            if res.is_ok() {
                window::status(&format!("Requested {count} season{} of {title}", if count == 1 { "" } else { "s" }));
            }
            on_done(res);
        },
    );
}

pub fn cancel_request_async(request_id: u64, on_done: impl FnOnce(Result<(), String>) + 'static) {
    let Some(client) = client() else {
        on_done(Err("Seerr is not connected".into()));
        return;
    };
    nyx_core::cmd::background(
        move || {
            let res = client.cancel_request(request_id).map_err(|e| {
                note_error(&e);
                e.to_string()
            });
            if res.is_ok()
                && let Ok(mut c) = cache().write()
            {
                c.rows.clear();
            }
            res
        },
        move |res| {
            if res.is_ok() {
                window::status("Request cancelled");
            }
            on_done(res);
        },
    );
}

pub fn season_picker_dialog(item: &MediaItem, seasons: &[SeerrSeasonInfo], on_done: impl Fn() + 'static) {
    let Some(tmdb_id) = tmdb_id_of(item) else {
        window::status("Missing TMDB ID for this show");
        return;
    };
    if seasons.is_empty() {
        window::status("No season information available");
        return;
    }
    let tvdb_id = item.external_ids.tvdb.as_deref().and_then(|s| s.trim().parse::<u64>().ok());
    let (dialog, body) = widgets::dialog(&format!("Request Seasons — {}", item.title), 480);
    body.append(&widgets::label("Choose which seasons to request in Seerr.", "dim"));

    let selected = Arc::new(Mutex::new(HashSet::<u32>::new()));
    let mut requestable_checks: Vec<(u32, gtk::CheckButton)> = Vec::new();
    for s in seasons {
        if s.media_status == SeerrMediaStatus::Unknown && s.request_status.is_none() {
            selected.lock().unwrap().insert(s.season_number);
        }
    }

    let list = widgets::vbox(4);
    list.add_css_class("group-list");
    for s in seasons {
        let can_request = s.media_status == SeerrMediaStatus::Unknown && s.request_status.is_none();
        let detail = if s.episode_count > 0 { format!("{} episodes", s.episode_count) } else { String::new() };
        if can_request {
            let check = gtk::CheckButton::new();
            check.set_active(true);
            requestable_checks.push((s.season_number, check.clone()));
            list.append(&widgets::row(&s.name, &detail, Some(check.upcast_ref())));
        } else {
            let status_text = if s.media_status == SeerrMediaStatus::Available {
                "Available"
            } else if s.request_status == Some(SeerrRequestStatus::Pending) {
                "Pending"
            } else if s.media_status == SeerrMediaStatus::Processing
                || s.request_status == Some(SeerrRequestStatus::Approved)
            {
                "Processing"
            } else if s.media_status == SeerrMediaStatus::PartiallyAvailable {
                "Partial"
            } else {
                "Requested"
            };
            let badge = widgets::label(status_text, "dim");
            list.append(&widgets::row(&s.name, &detail, Some(badge.upcast_ref())));
        }
    }

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(320)
        .child(&list)
        .build();
    body.append(&scroll);

    let msg = widgets::label("", "dim");
    msg.set_wrap(true);
    body.append(&msg);

    let footer = widgets::hbox(8);
    if requestable_checks.len() > 1 {
        let all_btn = gtk::Button::with_label("Select all");
        all_btn.add_css_class("flat");
        let checks = requestable_checks.clone();
        all_btn.connect_clicked(move |_| {
            for (_, c) in &checks {
                c.set_active(true);
            }
        });
        let none_btn = gtk::Button::with_label("Clear");
        none_btn.add_css_class("flat");
        let checks = requestable_checks.clone();
        none_btn.connect_clicked(move |_| {
            for (_, c) in &checks {
                c.set_active(false);
            }
        });
        footer.append(&all_btn);
        footer.append(&none_btn);
    }
    let spacer = widgets::hbox(0);
    spacer.set_hexpand(true);
    footer.append(&spacer);

    let cancel = gtk::Button::with_label("Cancel");
    let weak_d = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(d) = weak_d.upgrade() {
            d.close();
        }
    });
    footer.append(&cancel);

    let submit = gtk::Button::with_label(&format!("Submit ({})", selected.lock().unwrap().len()));
    submit.add_css_class("suggested-action");
    submit.set_sensitive(!selected.lock().unwrap().is_empty());

    for (num, check) in &requestable_checks {
        let num = *num;
        let selected = selected.clone();
        let submit_weak = submit.downgrade();
        check.connect_toggled(move |c| {
            let mut s = selected.lock().unwrap();
            if c.is_active() {
                s.insert(num);
            } else {
                s.remove(&num);
            }
            if let Some(btn) = submit_weak.upgrade() {
                let len = s.len();
                btn.set_label(&if len == 0 { "Select a season".into() } else { format!("Submit ({len})") });
                btn.set_sensitive(len > 0);
            }
        });
    }

    let title = item.title.clone();
    let weak_d = dialog.downgrade();
    let on_done = std::rc::Rc::new(RefCell::new(Some(on_done)));
    submit.connect_clicked(move |btn| {
        let mut seasons: Vec<u32> = selected.lock().unwrap().iter().copied().collect();
        seasons.sort_unstable();
        if seasons.is_empty() {
            return;
        }
        btn.set_sensitive(false);
        msg.set_text("Submitting request…");
        let weak_d = weak_d.clone();
        let msg = msg.clone();
        let btn_weak = btn.downgrade();
        let on_done = on_done.clone();
        request_tv_async(tmdb_id, seasons, tvdb_id, title.clone(), move |res| match res {
            Ok(_) => {
                if let Some(d) = weak_d.upgrade() {
                    d.close();
                }
                if let Some(cb) = on_done.borrow_mut().take() {
                    cb();
                }
            }
            Err(e) => {
                msg.set_text(&e);
                if let Some(btn) = btn_weak.upgrade() {
                    btn.set_sensitive(true);
                }
            }
        });
    });
    footer.append(&submit);
    body.append(&footer);
    dialog.present();
}

pub fn connect_dialog() {
    let (dialog, body) = widgets::dialog("Connect Seerr", 480);
    let alive = Arc::new(AtomicBool::new(true));
    let live = alive.clone();
    dialog.connect_close_request(move |_| {
        live.store(false, Ordering::Relaxed);
        glib::Propagation::Proceed
    });

    body.append(&widgets::label(
        "Connect your Overseerr, Jellyseerr, or Seerr instance to discover and request movies and shows.",
        "dim",
    ));

    let current = prefs::get().seerr;
    let url_entry = gtk::Entry::new();
    url_entry.set_placeholder_text(Some("http://192.168.1.20:5055 or https://seerr.example.com"));
    if let Some(cfg) = &current {
        url_entry.set_text(&cfg.address);
    }
    body.append(&url_entry);

    let has_plex_account = credentials::load_account().is_ok();
    let mut modes = Vec::new();
    if has_plex_account {
        modes.push(("plex", "Plex account"));
    }
    modes.push(("local", "Seerr account"));
    modes.push(("jellyfin", "Jellyfin account"));
    modes.push(("api_key", "API key"));

    let initial_mode = current
        .as_ref()
        .map(|c| match c.auth_mode {
            SeerrAuthMode::Plex if has_plex_account => "plex",
            SeerrAuthMode::Jellyfin => "jellyfin",
            SeerrAuthMode::ApiKey => "api_key",
            _ => "local",
        })
        .unwrap_or(if has_plex_account { "plex" } else { "local" });

    let mode_dd = widgets::dropdown(
        &modes.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect::<Vec<_>>(),
        initial_mode,
    );
    body.append(&widgets::row("Sign in with", "Plex SSO is recommended when available", Some(mode_dd.upcast_ref())));

    let user_entry = gtk::Entry::new();
    user_entry.set_placeholder_text(Some("Email or username"));
    let pass_entry = gtk::PasswordEntry::new();
    pass_entry.set_show_peek_icon(true);
    pass_entry.set_placeholder_text(Some("Password"));
    let key_entry = gtk::PasswordEntry::new();
    key_entry.set_show_peek_icon(true);
    key_entry.set_placeholder_text(Some("Scoped API key"));

    let auth_box = widgets::vbox(8);
    auth_box.append(&user_entry);
    auth_box.append(&pass_entry);
    auth_box.append(&key_entry);
    body.append(&auth_box);

    let sync_fields = {
        let user_entry = user_entry.clone();
        let pass_entry = pass_entry.clone();
        let key_entry = key_entry.clone();
        let modes = modes.clone();
        move |idx: u32| {
            let key = modes.get(idx as usize).map(|(k, _)| *k).unwrap_or("local");
            user_entry.set_visible(matches!(key, "local" | "jellyfin"));
            pass_entry.set_visible(matches!(key, "local" | "jellyfin"));
            key_entry.set_visible(key == "api_key");
            user_entry.set_placeholder_text(Some(if key == "jellyfin" {
                "Jellyfin username"
            } else {
                "Email or username"
            }));
        }
    };
    sync_fields(mode_dd.selected());
    {
        let sync_fields = sync_fields.clone();
        mode_dd.connect_selected_notify(move |dd| sync_fields(dd.selected()));
    }

    let message = widgets::label("", "dim");
    message.set_wrap(true);
    body.append(&message);

    let buttons = widgets::hbox(8);
    let test_btn = gtk::Button::with_label("Test URL");
    let spacer = widgets::hbox(0);
    spacer.set_hexpand(true);
    let cancel_btn = gtk::Button::with_label("Cancel");
    let connect_btn = gtk::Button::with_label("Connect");
    connect_btn.add_css_class("suggested-action");
    buttons.append(&test_btn);
    buttons.append(&spacer);
    buttons.append(&cancel_btn);
    buttons.append(&connect_btn);
    body.append(&buttons);

    let weak_d = dialog.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(d) = weak_d.upgrade() {
            d.close();
        }
    });

    {
        let url_entry = url_entry.clone();
        let message = message.clone();
        let alive = alive.clone();
        test_btn.connect_clicked(move |btn| {
            let raw = url_entry.text().to_string();
            btn.set_sensitive(false);
            message.set_text("Testing Seerr connection…");
            let btn_w = btn.downgrade();
            let msg = message.clone();
            let alive = alive.clone();
            nyx_core::cmd::background(
                move || Client::test_connection(&raw).map_err(|e| e.to_string()),
                move |res| {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(b) = btn_w.upgrade() {
                        b.set_sensitive(true);
                    }
                    match res {
                        Ok(st) => msg.set_text(&format!("Reachable · Seerr {}", st.version)),
                        Err(e) => msg.set_text(&e),
                    }
                },
            );
        });
    }

    let weak_d = dialog.downgrade();
    let run_connect = {
        let url_entry = url_entry.clone();
        let user_entry = user_entry.clone();
        let pass_entry = pass_entry.clone();
        let key_entry = key_entry.clone();
        let mode_dd = mode_dd.clone();
        let message = message.clone();
        let connect_btn = connect_btn.clone();
        move || {
            let raw_url = url_entry.text().to_string();
            let mode_key = modes.get(mode_dd.selected() as usize).map(|(k, _)| *k).unwrap_or("local");
            let user_val = user_entry.text().to_string();
            let pass_val = pass_entry.text().to_string();
            let key_val = key_entry.text().to_string();
            pass_entry.set_text("");
            key_entry.set_text("");

            connect_btn.set_sensitive(false);
            message.set_text("Connecting to Seerr…");
            let btn_w = connect_btn.downgrade();
            let msg = message.clone();
            let alive_bg = alive.clone();
            let alive_ui = alive.clone();
            let weak_d = weak_d.clone();

            nyx_core::cmd::background(
                move || -> Result<(SeerrAuthMode, Client, nyx_seerr::SeerrUser, nyx_seerr::SeerrStatusResult), String> {
                    let (auth_mode, (client, user, secret, st)) = match mode_key {
                        "plex" => {
                            let plex_token = credentials::load_account().map_err(|e| e.to_string())?;
                            (SeerrAuthMode::Plex, Client::auth_plex(&raw_url, &plex_token).map_err(|e| e.to_string())?)
                        }
                        "jellyfin" => {
                            if user_val.trim().is_empty() {
                                return Err("Enter your Jellyfin username.".into());
                            }
                            (
                                SeerrAuthMode::Jellyfin,
                                Client::auth_jellyfin(&raw_url, &user_val, &pass_val).map_err(|e| e.to_string())?,
                            )
                        }
                        "api_key" => (
                            SeerrAuthMode::ApiKey,
                            Client::auth_api_key(&raw_url, &key_val).map_err(|e| e.to_string())?,
                        ),
                        _ => {
                            if user_val.trim().is_empty() {
                                return Err("Enter your Seerr email or username.".into());
                            }
                            (SeerrAuthMode::Local, Client::auth_local(&raw_url, &user_val, &pass_val).map_err(|e| e.to_string())?)
                        }
                    };
                    if !alive_bg.load(Ordering::Relaxed) {
                        return Err("Sign-in cancelled".into());
                    }
                    credentials::save_seerr(&client.address(), &secret).map_err(|e| e.to_string())?;
                    Ok((auth_mode, client, user, st))
                },
                move |res| {
                    if !alive_ui.load(Ordering::Relaxed) {
                        return;
                    }
                    match res {
                        Ok((auth_mode, client, user, st)) => {
                            let address = client.address();
                            let server = client.server_id().clone();
                            prefs::update(|p| {
                                p.seerr = Some(prefs::SeerrSettings {
                                    address,
                                    auth_mode,
                                    server,
                                    user_id: Some(user.id),
                                    display_name: Some(user.display_name.clone()),
                                    permissions: user.permissions,
                                    server_version: Some(st.version),
                                });
                            });
                            clear_caches();
                            STATE.with(|s| {
                                let mut s = s.borrow_mut();
                                s.client = Some(client);
                                s.auth_expired = false;
                                s.error = None;
                            });
                            if let Some(d) = weak_d.upgrade() {
                                d.close();
                            }
                            crate::settings::refresh_if_open();
                            window::update_servers();
                            crate::library::refresh();
                            window::status(&format!("Connected to Seerr as {}", user.display_name));
                        }
                        Err(e) => {
                            msg.set_text(&e);
                            if let Some(b) = btn_w.upgrade() {
                                b.set_sensitive(true);
                            }
                        }
                    }
                },
            );
        }
    };

    {
        let run = run_connect.clone();
        connect_btn.connect_clicked(move |_| run());
    }
    {
        let run = run_connect.clone();
        pass_entry.connect_activate(move |_| run());
    }
    {
        let run = run_connect;
        key_entry.connect_activate(move |_| run());
    }

    dialog.present();
}
