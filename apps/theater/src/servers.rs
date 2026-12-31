//! Shared provider routing; source identity prevents cross-server credential use.
use crate::{jellyfin, plex, prefs, seerr};
use nyx_media_model::*;
use std::collections::HashMap;
#[derive(Clone)]
pub enum Client {
    Plex(nyx_plex::Client),
    Jellyfin(nyx_jellyfin::Client),
}
impl Client {
    pub fn playlists(&self, cursor: Option<&str>) -> Result<Page<MediaPlaylist>, ProviderError> {
        match self {
            Self::Plex(c) => c.playlists(cursor),
            Self::Jellyfin(c) => c.playlists(cursor),
        }
    }
    pub fn playlist_items(&self, playlist: &ItemId, cursor: Option<&str>) -> Result<Page<MediaItem>, ProviderError> {
        match self {
            Self::Plex(c) => c.playlist_items(playlist, cursor),
            Self::Jellyfin(c) => c.playlist_items(playlist, cursor),
        }
    }

    pub fn discard_session(self, session: String, mode: PlaybackMode) {
        std::thread::spawn(move || {
            if mode == PlaybackMode::Transcode {
                let _ = self.stop_transcode(&session);
            }
            if let Self::Jellyfin(client) = self {
                client.forget_session(&session);
            }
        });
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::Plex(_) => "Plex",
            Self::Jellyfin(_) => "Jellyfin",
        }
    }
    pub fn server_id(&self) -> &ServerId {
        match self {
            Self::Plex(c) => c.server_id(),
            Self::Jellyfin(c) => c.server_id(),
        }
    }
    pub fn detail(&self, item: &ItemId) -> Result<MediaItem, ProviderError> {
        match self {
            Self::Plex(c) => c.detail(item),
            Self::Jellyfin(c) => c.detail(item),
        }
    }
    pub fn child_page(&self, item: &ItemId, library: &str, cursor: Option<&str>) -> Result<Page<MediaItem>, ProviderError> {
        match self {
            Self::Plex(c) => c.child_page(item, library, cursor),
            Self::Jellyfin(c) => c.child_page(item, library, cursor),
        }
    }
    pub fn resolve(&self, request: PlaybackRequest) -> Result<PlaybackSource, ProviderError> {
        match self {
            Self::Plex(c) => c.resolve(request),
            Self::Jellyfin(c) => c.resolve(request),
        }
    }
    pub fn timeline(&self, progress: PlaybackProgress) -> Result<(), ProviderError> {
        match self {
            Self::Plex(c) => c.timeline(progress),
            Self::Jellyfin(c) => c.timeline(progress),
        }
    }
    pub fn stop_transcode(&self, session: &str) -> Result<(), ProviderError> {
        match self {
            Self::Plex(c) => c.stop_transcode(session),
            Self::Jellyfin(c) => c.stop_transcode(session),
        }
    }
    pub fn apply_watch(&self, item: &ItemId, state: &WatchState) -> Result<MediaItem, ProviderError> {
        match self {
            Self::Plex(client) => client.apply_watch(item, state),
            Self::Jellyfin(client) => client.apply_watch(item, state),
        }
    }
    pub fn subtitle(&self, url: &str) -> Result<String, ProviderError> {
        match self {
            Self::Plex(_) => Err(ProviderError::Unsupported),
            Self::Jellyfin(client) => client.subtitle(url),
        }
    }
    pub fn preview(&self, path: &str) -> Result<Vec<u8>, ProviderError> {
        match self {
            Self::Plex(c) => c.preview(path),
            Self::Jellyfin(c) => c.preview(path),
        }
    }
    pub fn artwork(&self, key: &str, width: u32, height: u32) -> Result<Vec<u8>, ProviderError> {
        match self {
            Self::Plex(c) => c.artwork(key, width, height),
            Self::Jellyfin(c) => c.artwork(key, width, height),
        }
    }
}
pub fn client(server: &ServerId) -> Option<Client> {
    match server.provider {
        ProviderKind::Plex => plex::client().filter(|c| c.server_id() == server).map(Client::Plex),
        ProviderKind::Jellyfin => jellyfin::client().filter(|c| c.server_id() == server).map(Client::Jellyfin),
        ProviderKind::Seerr => None,
    }
}
pub fn configured(server: &ServerId) -> bool {
    let p = prefs::get();
    p.plex.is_some_and(|p| p.server == *server)
        || p.jellyfin.is_some_and(|p| p.server == *server)
        || p.seerr.is_some_and(|s| s.server == *server)
}
pub fn any_configured() -> bool {
    let p = prefs::get();
    p.plex.is_some() || p.jellyfin.is_some()
}
pub fn items() -> Vec<MediaItem> {
    plex::items().into_iter().chain(jellyfin::items()).collect()
}
/// The titles `keep` accepts, copying only those, not the whole library.
pub fn matching(keep: impl Fn(&MediaItem) -> bool) -> Vec<MediaItem> {
    let mut found = plex::with_items(|items| items.iter().filter(|i| keep(i)).cloned().collect::<Vec<_>>());
    found.extend(jellyfin::with_items(|items| items.iter().filter(|i| keep(i)).cloned().collect::<Vec<_>>()));
    found
}
pub fn latest_watch(item: MediaItem) -> MediaItem {
    match item.id.server.provider {
        ProviderKind::Plex => plex::latest_watch(item),
        ProviderKind::Jellyfin => jellyfin::latest_watch(item),
        ProviderKind::Seerr => item,
    }
}
pub fn details_watch(item: &MediaItem, children: &[MediaItem], started: i64) {
    match item.id.server.provider {
        ProviderKind::Plex => plex::details_watch(item, children, started),
        ProviderKind::Jellyfin => jellyfin::details_watch(item, children, started),
        ProviderKind::Seerr => {}
    }
}
pub fn playback_watch(item: MediaItem, revision: i64) {
    match item.id.server.provider {
        ProviderKind::Plex => plex::playback_watch(item, revision),
        ProviderKind::Jellyfin => jellyfin::playback_watch(item, revision),
        ProviderKind::Seerr => {}
    }
}
pub fn refresh() {
    plex::refresh();
    jellyfin::refresh();
    seerr::refresh();
}
pub fn start() {
    plex::start();
    jellyfin::start();
    seerr::start();
}
pub fn cancel() {
    crate::reconcile::cancel();
    plex::cancel();
    jellyfin::cancel();
    seerr::cancel();
}
pub use plex::{database, revision};
/// The most titles of one kind a library page loop takes before giving up on that
/// library (a safety stop against a server that pages forever).
pub const MAX_TITLES: usize = 500_000;
pub fn library_key(server: &ServerId, library: &str) -> String {
    serde_json::to_string(&(server, library)).unwrap_or_default()
}
pub fn provider_key(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Plex => "provider:plex",
        ProviderKind::Jellyfin => "provider:jellyfin",
        ProviderKind::Seerr => "provider:seerr",
    }
}
pub fn filters_for(page: &str) -> Vec<(String, String)> {
    filters_for_with_prefs(&prefs::get(), page)
}

fn filters_for_with_prefs(p: &prefs::Prefs, page: &str) -> Vec<(String, String)> {
    if page == "collections" {
        return crate::smart::collection_categories(p);
    }
    let all_label = match page {
        "movies" => "All movies",
        "tv" => "All shows",
        "discover" => "All libraries",
        _ => "All sources",
    };
    let mut filters = vec![(String::new(), all_label.into())];
    add_provider_filters(&mut filters, page, p.plex.as_ref().map(|s| (&s.server, s.libraries.as_slice(), "Plex")));
    add_provider_filters(
        &mut filters,
        page,
        p.jellyfin.as_ref().map(|s| (&s.server, s.libraries.as_slice(), "Jellyfin")),
    );
    if page == "search" && p.seerr.is_some() {
        filters.push((provider_key(ProviderKind::Seerr).into(), "Seerr".into()));
    }
    filters
}

fn add_provider_filters(
    filters: &mut Vec<(String, String)>,
    page: &str,
    entry: Option<(&ServerId, &[nyx_media_model::Library], &str)>,
) {
    let Some((server, libraries, label)) = entry else { return };
    let matching: Vec<_> = libraries
        .iter()
        .filter(|l| match page {
            "movies" => l.kind == MediaKind::Movie,
            "tv" => l.kind == MediaKind::Series,
            "discover" => matches!(l.kind, MediaKind::Movie | MediaKind::Series),
            _ => true,
        })
        .collect();
    if matching.is_empty() {
        return;
    }
    if matching.len() == 1 && page != "search" {
        filters.push((library_key(server, &matching[0].id), format!("{label} · {}", matching[0].title)));
    } else {
        filters.push((provider_key(server.provider).into(), label.into()));
        filters.extend(matching.into_iter().map(|l| (library_key(server, &l.id), format!("{label} · {}", l.title))));
    }
}
pub enum ParsedFilter {
    All,
    Provider(ProviderKind),
    Library(ServerId, String),
}
pub fn parse_filter(filter: &str) -> ParsedFilter {
    match filter {
        "" => ParsedFilter::All,
        "provider:plex" => ParsedFilter::Provider(ProviderKind::Plex),
        "provider:jellyfin" => ParsedFilter::Provider(ProviderKind::Jellyfin),
        "provider:seerr" => ParsedFilter::Provider(ProviderKind::Seerr),
        other => serde_json::from_str::<(ServerId, String)>(other)
            .map(|(s, l)| ParsedFilter::Library(s, l))
            .unwrap_or(ParsedFilter::All),
    }
}
pub fn matches_parsed_filter(item: &MediaItem, filter: &ParsedFilter) -> bool {
    match filter {
        ParsedFilter::All => true,
        ParsedFilter::Provider(p) => item.id.server.provider == *p,
        ParsedFilter::Library(s, l) => item.id.server == *s && item.library_id == *l,
    }
}
pub fn matches_filter(item: &MediaItem, filter: &str) -> bool {
    if filter.starts_with("cat:") {
        return true;
    }
    matches_parsed_filter(item, &parse_filter(filter))
}

/// Watch overlays are shared policy, never synchronization between providers.
#[derive(Default)]
pub struct Catalog {
    pub items: Vec<MediaItem>,
    pub watch: HashMap<ItemId, (i64, WatchState)>,
    pub watch_floor: i64,
    /// Where each id is in `items`, as of the last `merge`/`record`/`finish`; checked
    /// before use, since `items` is also set directly.
    index: HashMap<ItemId, usize>,
}
impl Catalog {
    fn position(&self, id: &ItemId) -> Option<usize> {
        match self.index.get(id) {
            Some(&i) if self.items.get(i).is_some_and(|x| x.id == *id) => Some(i),
            _ => self.items.iter().position(|i| i.id == *id),
        }
    }
    fn reindex(&mut self) {
        self.index = self.items.iter().enumerate().map(|(i, item)| (item.id.clone(), i)).collect();
    }
    pub fn latest(&self, mut item: MediaItem) -> MediaItem {
        if let Some((_, watch)) = self.watch.get(&item.id) {
            item.watch = watch.clone();
        }
        item
    }
    pub fn confirmed(&mut self, item: &MediaItem, children: &[MediaItem], started: i64) {
        for media in std::iter::once(item).chain(children.iter()) {
            if self.watch.get(&media.id).is_some_and(|(revision, _)| *revision > started) {
                continue;
            }
            if let Some(entry) = self.watch.get_mut(&media.id) {
                *entry = (started, media.watch.clone())
            }
            if let Some(index) = self.position(&media.id) {
                self.items[index].watch = media.watch.clone()
            }
        }
    }
    pub fn record(&mut self, item: MediaItem, revision: i64) -> bool {
        if revision <= self.watch_floor || self.watch.get(&item.id).is_some_and(|(old, _)| *old > revision) {
            return false;
        }
        self.watch.insert(item.id.clone(), (revision, item.watch.clone()));
        if let Some(i) = self.position(&item.id) {
            self.items[i].watch = item.watch
        } else {
            self.index.insert(item.id.clone(), self.items.len());
            self.items.push(item)
        }
        true
    }
    pub fn merge(&mut self, items: Vec<MediaItem>) {
        if self.index.len() != self.items.len() {
            self.reindex();
        }
        for mut item in items {
            if let Some((_, watch)) = self.watch.get(&item.id) {
                item.watch = watch.clone()
            }
            if let Some(index) = self.position(&item.id) {
                self.items[index] = item
            } else {
                self.index.insert(item.id.clone(), self.items.len());
                self.items.push(item)
            }
        }
    }
    pub fn finish(&mut self, server: &ServerId, items: Vec<MediaItem>, started: i64) {
        self.watch_floor = started;
        self.watch.retain(|id, (revision, _)| id.server == *server && *revision > started);
        let recent: Vec<_> = self.items.iter().filter(|i| self.watch.contains_key(&i.id)).cloned().collect();
        self.items.clear();
        self.reindex();
        self.merge(items);
        for item in recent {
            if self.position(&item.id).is_none() {
                self.index.insert(item.id.clone(), self.items.len());
                self.items.push(item);
            }
        }
    }
    /// Apply an incremental sync in place without cloning/replacing unchanged titles.
    /// Returns true if any title or collection changed.
    pub fn finish_incremental(
        &mut self,
        server: &ServerId,
        changed: Vec<MediaItem>,
        collections: Option<(&[String], Vec<MediaItem>)>,
        started: i64,
    ) -> bool {
        self.watch_floor = started;
        self.watch.retain(|id, (revision, _)| id.server == *server && *revision > started);
        let mut any = false;
        if let Some((libraries, cols)) = collections {
            let mut old: Vec<&MediaItem> = self
                .items
                .iter()
                .filter(|i| i.id.server == *server && i.kind == MediaKind::Collection && libraries.contains(&i.library_id))
                .collect();
            old.sort_by(|a, b| a.id.id.cmp(&b.id.id));
            let mut new_sorted: Vec<&MediaItem> = cols.iter().collect();
            new_sorted.sort_by(|a, b| a.id.id.cmp(&b.id.id));
            if old != new_sorted {
                self.items.retain(|i| {
                    !(i.id.server == *server && i.kind == MediaKind::Collection && libraries.contains(&i.library_id))
                });
                self.items.extend(cols);
                self.reindex();
                any = true;
            }
        }
        for mut item in changed {
            if let Some((_, watch)) = self.watch.get(&item.id) {
                item.watch = watch.clone();
            }
            if let Some(i) = self.position(&item.id) {
                if self.items[i] != item {
                    self.items[i] = item;
                    any = true;
                }
            } else {
                self.index.insert(item.id.clone(), self.items.len());
                self.items.push(item);
                any = true;
            }
        }
        any
    }
}

pub struct ConnectionState {
    pub provider: ProviderKind,
    pub connected: bool,
    pub busy: bool,
    pub message: String,
}
pub fn connection_states() -> Vec<ConnectionState> {
    let p = prefs::get();
    p.plex
        .map(|_| plex::connection_state())
        .into_iter()
        .chain(p.jellyfin.map(|_| jellyfin::connection_state()))
        .chain(p.seerr.map(|_| seerr::connection_state()))
        .collect()
}

pub fn clients() -> Vec<Client> {
    [plex::client().map(Client::Plex), jellyfin::client().map(Client::Jellyfin)].into_iter().flatten().collect()
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    fn sample_prefs() -> prefs::Prefs {
        let plex_server = ServerId { provider: ProviderKind::Plex, id: "p1".into() };
        let jf_server = ServerId { provider: ProviderKind::Jellyfin, id: "j1".into() };
        prefs::Prefs {
            plex: Some(prefs::PlexSettings {
                address: "http://plex".into(),
                name: "Plex".into(),
                server: plex_server,
                libraries: vec![
                    nyx_media_model::Library { id: "1".into(), title: "Movies".into(), kind: MediaKind::Movie },
                    nyx_media_model::Library { id: "2".into(), title: "4K Movies".into(), kind: MediaKind::Movie },
                    nyx_media_model::Library { id: "3".into(), title: "TV Shows".into(), kind: MediaKind::Series },
                ],
            }),
            jellyfin: Some(prefs::JellyfinSettings {
                address: "http://jf".into(),
                name: "Jellyfin".into(),
                server: jf_server,
                libraries: vec![
                    nyx_media_model::Library { id: "m1".into(), title: "Films".into(), kind: MediaKind::Movie },
                    nyx_media_model::Library { id: "t1".into(), title: "Series".into(), kind: MediaKind::Series },
                    nyx_media_model::Library { id: "c1".into(), title: "Collections".into(), kind: MediaKind::Collection },
                ],
                user_id: "u1".into(),
            }),
            seerr: Some(prefs::SeerrSettings {
                address: "http://seerr".into(),
                auth_mode: nyx_seerr::SeerrAuthMode::ApiKey,
                server: ServerId { provider: ProviderKind::Seerr, id: "s1".into() },
                user_id: None,
                display_name: None,
                permissions: 0,
                server_version: None,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn filters_for_excludes_wrong_library_kinds_and_seerr() {
        let p = sample_prefs();
        let movies: Vec<_> = filters_for_with_prefs(&p, "movies").into_iter().map(|(_, l)| l).collect();
        assert_eq!(movies, vec!["All movies", "Plex", "Plex · Movies", "Plex · 4K Movies", "Jellyfin · Films"]);

        let tv: Vec<_> = filters_for_with_prefs(&p, "tv").into_iter().map(|(_, l)| l).collect();
        assert_eq!(tv, vec!["All shows", "Plex · TV Shows", "Jellyfin · Series"]);

        let collections: Vec<_> = filters_for_with_prefs(&p, "collections").into_iter().map(|(_, l)| l).collect();
        assert_eq!(
            collections,
            vec!["All collections", "Franchises", "Holidays", "Directors", "Studios", "4K & HDR"]
        );

        let discover: Vec<_> = filters_for_with_prefs(&p, "discover").into_iter().map(|(_, l)| l).collect();
        assert!(!discover.iter().any(|l| l == "Seerr" || l.contains("Collections")));

        let search: Vec<_> = filters_for_with_prefs(&p, "search").into_iter().map(|(_, l)| l).collect();
        assert!(search.iter().any(|l| l == "Seerr"));
    }
}
