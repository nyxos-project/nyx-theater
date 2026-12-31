//! Worker-owned view index. GTK submits only the newest request and renders one page.
use nyx_media_model::{
    index::{UnifiedItem, unify},
    *,
};
use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex},
};

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Home {
    pub featured: Option<MediaItem>,
    /// Home's hero: the newest titles you haven't started, `featured` first.
    #[serde(default)]
    pub fresh: Vec<MediaItem>,
    pub continuing: Vec<MediaItem>,
    pub movies: Vec<MediaItem>,
    pub tv: Vec<MediaItem>,
    #[serde(default)]
    pub tv_new: Vec<(ItemId, String)>,
    #[serde(default)]
    pub discovery: Vec<Vec<MediaItem>>,
}
pub const DISCOVERY_CATEGORIES: &[&str] = &[
    "Highly rated movies",
    "Highly rated shows",
    "Under 90 minutes",
    "Unwatched in 4K",
    "Recently released",
    "Completed shows",
    "Comedy night",
    "Action and adventure",
    "Documentaries",
    "Family night",
];
fn discovery(items: &[MediaItem], year: i64, seed: u64) -> Vec<Vec<MediaItem>> {
    use std::hash::{Hash, Hasher};
    let score = |i: &MediaItem| {
        i.metadata.ratings.iter().filter(|r| r.votes.is_none_or(|v| v >= 100)).map(|r| r.normalized()).max().unwrap_or(0)
    };
    let genre = |i: &MediaItem, names: &[&str]| i.metadata.genres.iter().any(|g| names.iter().any(|n| g.eq_ignore_ascii_case(n)));
    (0..DISCOVERY_CATEGORIES.len())
        .map(|category| {
            let mut titles: Vec<_> = items
                .iter()
                .filter(|i| matches!(i.kind, MediaKind::Movie | MediaKind::Series))
                .filter(|i| match category {
                    0 => i.kind == MediaKind::Movie && score(i) >= 75,
                    1 => i.kind == MediaKind::Series && score(i) >= 75,
                    2 => i.kind == MediaKind::Movie && i.duration_ms.is_some_and(|d| d > 0 && d < 90 * 60000),
                    3 => {
                        i.kind == MediaKind::Movie
                            && !i.watch.watched
                            && i.watch.position_ms == 0
                            && i.versions.iter().any(|v| v.height.is_some_and(|h| h >= 2000))
                    }
                    4 => i.year.is_some_and(|y| y as i64 >= year - 2 && y as i64 <= year),
                    5 => {
                        i.kind == MediaKind::Series
                            && i.metadata
                                .status
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case("ended") || s.eq_ignore_ascii_case("canceled"))
                    }
                    6 => genre(i, &["Comedy"]),
                    7 => genre(i, &["Action", "Adventure", "Action & Adventure"]),
                    8 => genre(i, &["Documentary", "Documentaries"]),
                    _ => genre(i, &["Family", "Kids"]),
                })
                .cloned()
                .collect();
            titles.sort_by_cached_key(|i| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                seed.hash(&mut h);
                i.id.hash(&mut h);
                h.finish()
            });
            if category < 2 {
                titles.sort_by_key(|i| std::cmp::Reverse(score(i)));
            }
            if category == 4 {
                titles.sort_by_key(|i| std::cmp::Reverse(i.year));
            }
            titles.truncate(18);
            titles
        })
        .collect()
}
/// Movies in progress and one episode per active TV series: either the most recently
/// active in-progress episode, or the next unwatched episode after the last finished one.
fn continuing_items(selected: &[MediaItem]) -> Vec<MediaItem> {
    let mut entries: Vec<(Option<i64>, MediaItem)> = Vec::new();
    let mut by_series: HashMap<&ItemId, Vec<&MediaItem>> = HashMap::new();
    for item in selected {
        match item.kind {
            MediaKind::Movie if item.resume_ms() > 0 => {
                entries.push((item.watch.updated_at, item.clone()));
            }
            MediaKind::Episode => {
                if let Some(series) = item.series.as_ref() {
                    by_series.entry(series).or_default().push(item);
                } else if item.resume_ms() > 0 {
                    entries.push((item.watch.updated_at, item.clone()));
                }
            }
            _ => {}
        }
    }
    for episodes in by_series.values() {
        let Some(active) = episodes
            .iter()
            .copied()
            .filter(|ep| ep.resume_ms() > 0 || (ep.watch.watched && ep.watch.updated_at.is_some()))
            .max_by_key(|ep| {
                (ep.watch.updated_at, ep.resume_ms() > 0, ep.season_number.unwrap_or(0), ep.episode_number.unwrap_or(0))
            })
        else {
            continue;
        };
        if active.resume_ms() > 0 {
            entries.push((active.watch.updated_at, active.clone()));
        } else if let (Some(s), Some(e)) = (active.season_number, active.episode_number) {
            let next = episodes
                .iter()
                .copied()
                .filter(|ep| !ep.watch.watched)
                .filter_map(|ep| {
                    let ns = ep.season_number.filter(|&ns| ns > 0)?;
                    let ne = ep.episode_number?;
                    ((ns, ne) > (s, e)).then_some(((ns, ne), ep))
                })
                .min_by_key(|(pos, _)| *pos)
                .map(|(_, ep)| ep);
            if let Some(next) = next {
                entries.push((active.watch.updated_at, next.clone()));
            }
        }
    }
    entries.sort_by(|(a_at, a), (b_at, b)| b_at.cmp(a_at).then_with(|| a.id.id.cmp(&b.id.id)));
    entries.truncate(12);
    entries.into_iter().map(|(_, item)| item).collect()
}
/// Up to four of the newest movies and shows, leaving out what Continue watching
/// already shows, those with a backdrop first.
fn fresh(home: &Home) -> Vec<MediaItem> {
    let started: std::collections::HashSet<_> =
        home.continuing.iter().flat_map(|i| [Some(i.id.clone()), i.series.clone()]).flatten().collect();
    let mut fresh: Vec<_> =
        home.movies.iter().chain(&home.tv).filter(|i| !started.contains(&i.id) && !i.watch.watched).cloned().collect();
    fresh.sort_by_key(|i| std::cmp::Reverse(i.added_at.max(i.metadata.latest_episode_added)));
    fresh.sort_by_key(|i| i.backdrop.is_none());
    fresh.truncate(4);
    fresh
}
pub struct Request {
    pub generation: u64,
    pub items: Option<Vec<MediaItem>>,
    /// Playback progress to lay over the catalog without sending it again.
    pub watch: Vec<(ItemId, WatchState)>,
    pub page: String,
    pub filter: String,
    pub query: String,
    pub search_scope: String,
    pub online: Vec<ServerId>,
    pub cache_scope: Option<String>,
    pub loading: bool,
    pub browse: crate::browse::State,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct View {
    pub generation: u64,
    pub page: String,
    pub items: Vec<MediaItem>,
    pub home: Option<Home>,
    /// Episodes a search found, shown apart from the movies and shows.
    #[serde(default)]
    pub episodes: Vec<MediaItem>,
}
impl View {
    pub fn is_current(&self, generation: u64, page: &str) -> bool {
        self.generation == generation && self.page == page
    }
}
#[derive(Default)]
struct Mailbox {
    request: Option<Request>,
    stopped: bool,
}
#[derive(Clone)]
pub struct Worker(Arc<(Mutex<Mailbox>, Condvar)>);
impl Worker {
    pub fn start() -> (Self, async_channel::Receiver<View>) {
        let worker = Self(Arc::new((Mutex::new(Mailbox::default()), Condvar::new())));
        let (tx, rx) = async_channel::unbounded();
        let mailbox = worker.0.clone();
        let (save_tx, save_rx) = async_channel::bounded::<(String, View)>(1);
        std::thread::spawn(move || {
            while let Ok((key, view)) = save_rx.recv_blocking() {
                crate::view_cache::save(&crate::view_cache::root(), &key, &view);
            }
        });
        std::thread::spawn(move || {
            let mut index = Index::default();
            let mut restored = std::collections::HashSet::new();
            let mut prepared: HashMap<String, View> = HashMap::new();
            let mut prepared_order = std::collections::VecDeque::<String>::new();
            loop {
                let request = {
                    let (lock, wake) = &*mailbox;
                    let mut state = lock.lock().unwrap();
                    while state.request.is_none() && !state.stopped {
                        state = wake.wait(state).unwrap();
                    }
                    if state.stopped {
                        break;
                    }
                    state.request.take().unwrap()
                };
                let scope = request.cache_scope.clone();
                let loading = request.loading;
                let root = crate::view_cache::root();
                let rebuilt = request.items.is_some();
                // Progress alone changes a few titles; keep Home's saved snapshot current too.
                let save = rebuilt || request.watch.is_empty() || request.page == "home";
                if rebuilt || !request.watch.is_empty() {
                    prepared.clear();
                    prepared_order.clear();
                }
                if let Some(key) = scope.as_ref()
                    && request.items.is_none()
                    && let Some(cached) = prepared.get(key)
                {
                    let mut view = cached.clone();
                    view.generation = request.generation;
                    let state = mailbox.0.lock().unwrap();
                    if !state.stopped && state.request.is_none() {
                        let _ = tx.try_send(view);
                    }
                    continue;
                }
                if index.groups.is_empty()
                    && let Some(key) = scope.as_ref().filter(|key| restored.insert((*key).clone()))
                    && let Some(cached) = crate::view_cache::load(&root, key, request.generation)
                {
                    let _ = tx.try_send(cached);
                }
                let view = index.prepare(request);
                if rebuilt {
                    crate::trim_heap();
                }
                let empty = view.items.is_empty()
                    && view.home.as_ref().is_none_or(|h| {
                        h.featured.is_none()
                            && h.continuing.is_empty()
                            && h.movies.is_empty()
                            && h.tv.is_empty()
                            && h.discovery.iter().all(Vec::is_empty)
                    });
                if loading && empty {
                    continue;
                }
                let state = mailbox.0.lock().unwrap();
                let current = !state.stopped && state.request.is_none();
                drop(state);
                if !current {
                    continue;
                }
                if let Some(key) = &scope {
                    if !prepared.contains_key(key) {
                        prepared_order.push_back(key.clone());
                    }
                    prepared.insert(key.clone(), view.clone());
                    while prepared_order.len() > 3 {
                        if let Some(old) = prepared_order.pop_front() {
                            prepared.remove(&old);
                        }
                    }
                }
                if tx.try_send(view.clone()).is_err() {
                    break;
                }
                if let Some(key) = scope.filter(|_| save) {
                    let _ = save_tx.try_send((key, view));
                }
            }
        });
        (worker, rx)
    }
    pub fn submit(&self, mut request: Request) {
        let mut state = self.0.0.lock().unwrap();
        if state.stopped {
            return;
        }
        if let Some(old) = state.request.as_mut()
            && request.items.is_none()
        {
            request.items = old.items.take();
            let mut watch = std::mem::take(&mut old.watch);
            watch.append(&mut request.watch);
            request.watch = watch;
        }
        state.request = Some(request);
        self.0.1.notify_one();
    }
    pub fn cancel(&self) {
        let mut state = self.0.0.lock().unwrap();
        state.stopped = true;
        state.request = None;
        self.0.1.notify_one();
    }
}
/// Immutable worker-built catalog: detail clicks clone an Arc, never the whole library.
#[derive(Clone, Default)]
pub struct Snapshot {
    groups: Vec<UnifiedItem>,
    by_id: HashMap<ItemId, usize>,
    episodes: HashMap<ItemId, Vec<(usize, usize)>>,
}
impl std::ops::Deref for Snapshot {
    type Target = [UnifiedItem];
    fn deref(&self) -> &Self::Target {
        &self.groups
    }
}
impl Snapshot {
    fn new(groups: Vec<UnifiedItem>) -> Self {
        let mut s = Self { groups, ..Default::default() };
        for (g, group) in s.groups.iter().enumerate() {
            for (n, item) in group.sources.iter().enumerate() {
                s.by_id.insert(item.id.clone(), g);
                if item.kind == MediaKind::Episode {
                    for parent in [item.series.as_ref(), item.parent.as_ref()].into_iter().flatten() {
                        s.episodes.entry(parent.clone()).or_default().push((g, n));
                    }
                }
            }
        }
        s
    }
    pub fn items(&self) -> impl Iterator<Item = &MediaItem> {
        self.groups.iter().flat_map(|g| g.sources.iter())
    }
    #[cfg(test)]
    pub fn of(items: Vec<MediaItem>) -> Self {
        Self::new(unify(items))
    }
    pub fn get(&self, id: &ItemId) -> Option<&MediaItem> {
        self.by_id.get(id).and_then(|&g| self.groups[g].sources.iter().find(|i| i.id == *id))
    }
    fn set_watch(&mut self, id: &ItemId, watch: &WatchState) {
        if let Some(&g) = self.by_id.get(id)
            && let Some(item) = self.groups[g].sources.iter_mut().find(|i| i.id == *id)
        {
            item.watch = watch.clone();
        }
    }
    pub fn sources(&self, item: &MediaItem) -> Vec<MediaItem> {
        let mut sources = self.by_id.get(&item.id).map(|&g| self.groups[g].sources.clone()).unwrap_or_default();
        if let Some(existing) = sources.iter_mut().find(|i| i.id == item.id) {
            *existing = item.clone();
        } else {
            sources.push(item.clone());
        }
        sources
    }
    pub fn episodes(&self, id: &ItemId) -> Vec<MediaItem> {
        self.episodes.get(id).into_iter().flatten().map(|&(g, n)| self.groups[g].sources[n].clone()).collect()
    }
}
static SNAPSHOT: std::sync::OnceLock<std::sync::RwLock<Arc<Snapshot>>> = std::sync::OnceLock::new();
pub fn snapshot() -> Arc<Snapshot> {
    SNAPSHOT.get_or_init(Default::default).read().unwrap().clone()
}
static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Changes when titles are added, changed or removed, not when only progress moves.
pub fn revision() -> u64 {
    REVISION.load(std::sync::atomic::Ordering::Acquire)
}
fn publish(snapshot: Arc<Snapshot>) {
    *SNAPSHOT.get_or_init(Default::default).write().unwrap() = snapshot;
    REVISION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}
const MAX_EPISODES: usize = 40;
#[derive(Default)]
struct Index {
    groups: Arc<Snapshot>,
    series: HashMap<ItemId, String>,
}
impl Index {
    /// Lay progress over the published snapshot in place. Only if a reader is still
    /// holding the old one does this copy it.
    fn patch_watch(&mut self, watch: &[(ItemId, WatchState)]) {
        let mut published = SNAPSHOT.get_or_init(Default::default).write().unwrap();
        *published = Arc::default();
        let mut snapshot = std::mem::take(&mut self.groups);
        if Arc::get_mut(&mut snapshot).is_none() {
            snapshot = Arc::new((*snapshot).clone());
        }
        let groups = Arc::get_mut(&mut snapshot).expect("an unshared snapshot");
        for (id, state) in watch {
            groups.set_watch(id, state);
        }
        *published = snapshot.clone();
        self.groups = snapshot;
    }
    /// How well an episode matches: its title, or its title and show together ("office
    /// dundies"). A show's name alone finds the show, not all its episodes.
    fn episode_rank(&self, item: &MediaItem, query: &str) -> Option<u8> {
        if item.kind != MediaKind::Episode {
            return None;
        }
        let title = item.title.to_lowercase();
        if title.contains(query) {
            return Some(if title == query { 0 } else { 1 + u8::from(!title.starts_with(query)) });
        }
        let show = item.series.as_ref().and_then(|id| self.series.get(id))?;
        let mut in_title = false;
        for word in query.split_whitespace() {
            if title.contains(word) {
                in_title = true;
            } else if !show.contains(word) {
                return None;
            }
        }
        (in_title && query.split_whitespace().any(|word| show.contains(word) && !title.contains(word))).then_some(3)
    }
    fn prepare(&mut self, request: Request) -> View {
        if let Some(mut items) = request.items {
            crate::metadata::submit(&items, &request.page);
            for item in &mut items {
                crate::metadata::apply(item);
            }
            crate::browse::aggregate_tv(&mut items);
            nyx_media_model::tv::enrich(&mut items);
            self.series =
                items.iter().filter(|i| i.kind == MediaKind::Series).map(|i| (i.id.clone(), i.title.to_lowercase())).collect();
            self.groups = Arc::new(Snapshot::new(unify(items)));
            publish(self.groups.clone());
        }
        if !request.watch.is_empty() {
            self.patch_watch(&request.watch);
        }
        let select = |group: &UnifiedItem, kind: Option<MediaKind>| {
            group
                .sources
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    kind.is_none_or(|kind| item.kind == kind)
                        && crate::servers::matches_filter(item, &request.filter)
                        && crate::browse::matches(item, &request.browse.filter, &request.online)
                })
                .min_by_key(|(index, item)| {
                    (
                        !request.online.contains(&item.id.server),
                        std::cmp::Reverse(item.resume_ms() > 0),
                        std::cmp::Reverse(item.watch.updated_at),
                        *index,
                    )
                })
                .map(|(_, item)| item.clone())
        };
        let mut view = View { generation: request.generation, page: request.page.clone(), items: vec![], home: None, episodes: vec![] };
        if matches!(request.page.as_str(), "home" | "discover") {
            let selected: Vec<_> = self.groups.iter().filter_map(|group| select(group, None)).collect();
            let mut home = Home { continuing: continuing_items(&selected), ..Default::default() };
            for (kind, items) in [(MediaKind::Movie, &mut home.movies), (MediaKind::Series, &mut home.tv)] {
                *items = self.groups.iter().filter_map(|group| select(group, Some(kind))).collect();
                items.sort_by_key(|i| std::cmp::Reverse(i.added_at));
                items.truncate(18);
            }
            let episodes: Vec<_> = selected.iter().filter(|i| i.kind == MediaKind::Episode).cloned().collect();
            if !episodes.is_empty() {
                let recent = nyx_media_model::tv::recently_added_shows(&episodes, &selected);
                home.tv_new = recent.iter().map(|(show, text)| (show.id.clone(), text.clone())).collect();
                home.tv = recent.into_iter().map(|(show, _)| show).collect();
            }
            if request.page == "discover" {
                let day =
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() / 86400;
                let daily = |i: &MediaItem| {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    i.id.hash(&mut h);
                    day.hash(&mut h);
                    h.finish()
                };
                home.continuing = selected
                    .iter()
                    .filter(|i| i.kind == MediaKind::Movie && !i.watch.watched && i.watch.position_ms == 0)
                    .cloned()
                    .collect();
                home.continuing.sort_by_key(daily);
                home.continuing.truncate(18);
                let started: std::collections::HashSet<_> = selected
                    .iter()
                    .filter(|i| i.kind == MediaKind::Episode && (i.watch.watched || i.watch.position_ms > 0))
                    .filter_map(|i| i.series.clone())
                    .collect();
                home.movies = selected
                    .iter()
                    .filter(|i| i.kind == MediaKind::Series && !i.watch.watched && !started.contains(&i.id))
                    .cloned()
                    .collect();
                home.movies.sort_by_key(daily);
                home.movies.truncate(18);
                // Gregorian average year avoids a new date dependency for an approximate decade filter.
                let year = 1970 + (day as i64 / 365);
                home.discovery = discovery(&selected, year, day);
                home.tv = selected
                    .into_iter()
                    .filter(|i| i.kind == MediaKind::Movie && i.year.is_some_and(|y| y as i64 <= year - 10))
                    .collect();
                home.tv.sort_by_key(daily);
                home.tv.truncate(18);
            }
            if request.page == "home" {
                home.fresh = fresh(&home);
                let shown: std::collections::HashSet<_> = home.fresh.iter().map(|i| i.id.clone()).collect();
                home.movies.retain(|i| !shown.contains(&i.id));
                home.tv.retain(|i| !shown.contains(&i.id));
            }
            home.featured = home.fresh.first().cloned();
            view.home = Some(home);
        } else {
            let kind = match request.page.as_str() {
                "movies" => Some(MediaKind::Movie),
                "tv" => Some(MediaKind::Series),
                "collections" => Some(MediaKind::Collection),
                _ => None,
            };
            view.items = self
                .groups
                .iter()
                .filter_map(|group| {
                    if request.page == "search" {
                        if request.query.is_empty() {
                            return None;
                        }
                        let sources: Vec<_> = group
                            .sources
                            .iter()
                            .filter(|i| {
                                i.title.to_lowercase().contains(&request.query)
                                    || i.series
                                        .as_ref()
                                        .and_then(|id| self.series.get(id))
                                        .is_some_and(|s| s.contains(&request.query))
                            })
                            .cloned()
                            .collect();
                        let kind = match request.search_scope.as_str() {
                            "movies" => Some(MediaKind::Movie),
                            "tv" => Some(MediaKind::Series),
                            "collections" => Some(MediaKind::Collection),
                            _ => None,
                        };
                        let sources = sources
                            .into_iter()
                            .filter(|i| kind.is_some() || matches!(i.kind, MediaKind::Movie | MediaKind::Series))
                            .collect();
                        select(&UnifiedItem { sources }, kind)
                    } else {
                        select(group, kind)
                    }
                })
                .collect();
            if request.page == "collections" {
                let library_items: Vec<_> = self
                    .groups
                    .iter()
                    .filter_map(|g| g.sources.iter().find(|i| !matches!(i.kind, MediaKind::Collection)).cloned())
                    .collect();
                let p = crate::prefs::get();
                let generated = crate::smart::generate_collections(&library_items, &p);
                for (col, _) in generated {
                    let key = crate::smart::collection_title_key(&col.title);
                    view.items.retain(|existing| {
                        crate::smart::is_smart_collection(&existing.id)
                            || crate::smart::collection_title_key(&existing.title) != key
                    });
                    if !request.query.is_empty() && !col.title.to_lowercase().contains(&request.query) {
                        continue;
                    }
                    if !view.items.iter().any(|existing| existing.id == col.id) {
                        view.items.push(col);
                    }
                }
                view.items.retain(|item| crate::smart::matches_collection_category(item, &request.filter));
            }
            if request.page == "search" && !request.query.is_empty() && !matches!(request.search_scope.as_str(), "movies" | "collections") {
                let mut found: Vec<_> = self
                    .groups
                    .iter()
                    .filter_map(|group| {
                        let rank = group.sources.iter().filter_map(|i| self.episode_rank(i, &request.query)).min()?;
                        Some((rank, select(group, Some(MediaKind::Episode))?))
                    })
                    .collect();
                found.sort_by_cached_key(|(rank, e)| {
                    let show = e.series.as_ref().and_then(|id| self.series.get(id)).cloned();
                    (*rank, show, crate::library::episode_order(e))
                });
                found.truncate(MAX_EPISODES);
                view.episodes = found.into_iter().map(|(_, episode)| episode).collect();
            }
            if request.page == "search" && request.browse.sort == "relevance" && !request.query.is_empty() {
                let q = &request.query;
                view.items.sort_by_cached_key(|i| {
                    let lower = i.title.to_lowercase();
                    let rank = if lower == *q {
                        0
                    } else if lower.starts_with(q) {
                        1
                    } else if lower.contains(q) {
                        2
                    } else {
                        3
                    };
                    (rank, crate::browse::title_sort_key(&i.title))
                });
            } else {
                crate::browse::sort(&mut view.items, &request.browse);
            }
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(generation: u64) -> Request {
        Request {
            generation,
            items: None,
            watch: vec![],
            page: "movies".into(),
            filter: String::new(),
            query: String::new(),
            search_scope: "home".into(),
            online: vec![],
            cache_scope: None,
            loading: false,
            browse: Default::default(),
        }
    }
    #[test]
    fn latest_request_preserves_pending_catalog_and_cancellation() {
        let mailbox = Worker(Arc::new((Mutex::new(Mailbox::default()), Condvar::new())));
        let mut first = request(1);
        first.items = Some(vec![]);
        mailbox.submit(first);
        mailbox.submit(request(2));
        let state = mailbox.0.0.lock().unwrap();
        assert_eq!(state.request.as_ref().unwrap().generation, 2);
        assert!(state.request.as_ref().unwrap().items.is_some());
        drop(state);
        mailbox.cancel();
        mailbox.submit(request(3));
        assert!(mailbox.0.0.lock().unwrap().request.is_none());
        let view = View { generation: 2, page: "movies".into(), items: vec![], home: None, episodes: vec![] };
        assert!(view.is_current(2, "movies"));
        assert!(!view.is_current(3, "movies"));
        assert!(!view.is_current(2, "home"));
    }
    #[test]
    fn prepares_large_catalog_without_building_hidden_pages() {
        let item = MediaItem {
            id: ItemId { server: ServerId { provider: ProviderKind::Plex, id: "fixture".into() }, id: "0".into() },
            library_id: "1".into(),
            kind: MediaKind::Movie,
            title: "Title".into(),
            tv: Default::default(),
            metadata: Default::default(),
            summary: String::new(),
            year: Some(2026),
            external_ids: ExternalIds::default(),
            parent: None,
            series: None,
            season_number: None,
            episode_number: None,
            duration_ms: Some(600000),
            added_at: Some(1),
            poster: None,
            backdrop: None,
            versions: vec![],
            watch: WatchState::default(),
        };
        let mut resumed_movie = item.clone();
        resumed_movie.watch.position_ms = 120000;
        resumed_movie.watch.watched = true;
        assert_eq!(continuing_items(&[resumed_movie.clone()]).len(), 1);
        resumed_movie.watch.position_ms = 590000;
        assert!(continuing_items(&[resumed_movie]).is_empty());
        for size in [3600, 20000] {
            let mut input = request(1);
            input.items = Some(
                (0..size)
                    .map(|n| {
                        let mut i = item.clone();
                        i.id.id = n.to_string();
                        i
                    })
                    .collect(),
            );
            input.page = "home".into();
            let now = std::time::Instant::now();
            let mut index = Index::default();
            let home = index.prepare(input);
            assert!(home.items.is_empty());
            let home = home.home.unwrap();
            assert_eq!(home.fresh.len(), 4);
            assert_eq!(home.featured.as_ref(), home.fresh.first());
            assert_eq!(home.movies.len(), 18 - 4, "the hero's titles aren't repeated in the row");
            let mut query = request(2);
            query.page = "search".into();
            query.query = "absent".into();
            assert!(index.prepare(query).items.is_empty());
            assert_eq!(index.prepare(request(3)).items.len(), size);
            eprintln!("Prepared {size} titles: {:?}", now.elapsed());
        }
        let mut index = Index::default();
        let mut input = request(4);
        input.items =
            Some((0..10).map(|n| MediaItem { id: ItemId { id: n.to_string(), ..item.id.clone() }, ..item.clone() }).collect());
        index.prepare(input);
        let mut progress = request(5);
        let id = ItemId { id: "7".into(), ..item.id.clone() };
        let watch = WatchState { position_ms: 42_000, watched: false, updated_at: Some(9) };
        progress.watch = vec![(id.clone(), watch.clone())];
        let view = index.prepare(progress);
        assert_eq!(index.groups.get(&id).unwrap().watch, watch);
        assert_eq!(view.items.iter().find(|i| i.id == id).unwrap().watch, watch);
    }
    #[test]
    fn search_finds_episodes_apart_from_shows() {
        let title = |kind: &str, id: &str, title: &str, show: Option<&str>| -> MediaItem {
            serde_json::from_value(serde_json::json!({
                "id": {"server": {"provider": "plex", "id": "s"}, "id": id}, "library_id": "1", "kind": kind, "title": title,
                "summary": "", "external_ids": {}, "versions": [], "watch": {"position_ms": 0, "watched": false},
                "series": show.map(|id| serde_json::json!({"server": {"provider": "plex", "id": "s"}, "id": id})),
                "season_number": show.map(|_| 1), "episode_number": show.and_then(|_| id.parse::<u32>().ok()),
            }))
            .unwrap()
        };
        let mut index = Index::default();
        let mut input = request(1);
        input.items = Some(vec![
            title("series", "50", "The Office", None),
            title("episode", "2", "The Dundies", Some("50")),
            title("episode", "3", "Office Olympics", Some("50")),
            title("movie", "9", "Dundies: the film", None),
        ]);
        index.prepare(input);
        let mut find = |query: &str| {
            let mut search = request(2);
            (search.page, search.query) = ("search".into(), query.into());
            let view = index.prepare(search);
            let titles = |items: Vec<MediaItem>| items.into_iter().map(|i| i.title).collect::<Vec<_>>();
            (titles(view.items), titles(view.episodes))
        };
        assert_eq!(find("dundies"), (vec!["Dundies: the film".into()], vec!["The Dundies".to_owned()]));
        assert_eq!(find("office dundies").1, ["The Dundies"]);
        assert_eq!(find("office"), (vec!["The Office".into()], vec!["Office Olympics".to_owned()]));
        assert!(find("absent").1.is_empty());
    }
    #[test]
    fn pending_progress_survives_a_newer_request() {
        let mailbox = Worker(Arc::new((Mutex::new(Mailbox::default()), Condvar::new())));
        let id = ItemId { server: ServerId { provider: ProviderKind::Plex, id: "s".into() }, id: "1".into() };
        let mut first = request(1);
        first.watch = vec![(id.clone(), WatchState::default())];
        mailbox.submit(first);
        mailbox.submit(request(2));
        assert_eq!(mailbox.0.0.lock().unwrap().request.as_ref().unwrap().watch.len(), 1);
    }
}

#[cfg(test)]
mod cached_check {
    use super::*;
    #[test]
    fn prepares_optional_read_only_cache_snapshot() {
        let Some(path) = std::env::var_os("THEATER_CATALOG_FIXTURE") else { return };
        let items: Vec<MediaItem> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let size = items.len();
        let now = std::time::Instant::now();
        let mut index = Index::default();
        let view = index.prepare(Request {
            generation: 1,
            items: Some(items),
            watch: vec![],
            page: "home".into(),
            filter: String::new(),
            query: String::new(),
            search_scope: "home".into(),
            online: vec![],
            cache_scope: None,
            loading: false,
            browse: Default::default(),
        });
        assert!(view.items.is_empty());
        assert!(view.home.unwrap().featured.is_some());
        eprintln!("Prepared cached Home from {size} records in {:?}", now.elapsed());
    }
}

#[cfg(test)]
mod detail_index_tests {
    use super::*;
    #[test]
    fn detail_lookup_keeps_full_selected_version_and_avoids_catalog_rebuilds() {
        let server = ServerId { provider: ProviderKind::Plex, id: "fixture".into() };
        let base =
            nyx_plex::parse_item(&serde_json::json!({"type":"movie","ratingKey":"1","title":"Title"}), &server, "1").unwrap();
        let items = (0..20000)
            .map(|n| {
                let mut i = base.clone();
                i.id.id = n.to_string();
                i
            })
            .collect::<Vec<_>>();
        let snapshot = Snapshot::new(unify(items));
        let mut selected = base;
        selected.summary = "Fresh details".into();
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            let sources = snapshot.sources(&selected);
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].summary, "Fresh details");
        }
        eprintln!("1000 indexed detail-source lookups in a 20,000-item library: {:?}", started.elapsed());
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    #[test]
    fn discovery_uses_root_titles_and_honors_watch_quality_and_genres() {
        let server = ServerId { provider: ProviderKind::Plex, id: "test".into() };
        let mut movie=nyx_plex::parse_item(&serde_json::json!({"type":"movie","ratingKey":"1","title":"Short comedy","duration":80*60000,"Genre":[{"tag":"Comedy"}],"Media":[{"height":2160,"Part":[]}]}),&server,"1").unwrap();
        let mut episode = movie.clone();
        episode.kind = MediaKind::Episode;
        episode.id.id = "2".into();
        let rows = discovery(&[movie.clone(), episode], 2026, 1);
        assert_eq!(rows[2].len(), 1);
        assert_eq!(rows[3].len(), 1);
        assert_eq!(rows[6].len(), 1);
        assert!(rows.iter().flatten().all(|i| i.kind != MediaKind::Episode));
        movie.watch.watched = true;
        assert!(discovery(&[movie], 2026, 1)[3].is_empty());
    }
}

#[cfg(test)]
mod continuing_tests {
    use super::*;

    fn ep(series: &str, id: &str, s: u32, e: u32, watch: WatchState) -> MediaItem {
        let server = ServerId { provider: ProviderKind::Plex, id: "test".into() };
        let mut item = nyx_plex::parse_item(
            &serde_json::json!({"type":"episode","ratingKey":id,"title":format!("Ep {s}x{e}"),"duration":3_600_000}),
            &server,
            "5",
        )
        .unwrap();
        item.series = Some(ItemId { server, id: series.into() });
        item.season_number = Some(s);
        item.episode_number = Some(e);
        item.watch = watch;
        item
    }

    #[test]
    fn advances_finished_episodes_skips_specials_and_deduplicates_per_series() {
        let server = ServerId { provider: ProviderKind::Plex, id: "test".into() };
        let mut movie = nyx_plex::parse_item(
            &serde_json::json!({"type":"movie","ratingKey":"100","title":"Movie","duration":6_000_000}),
            &server,
            "1",
        )
        .unwrap();
        movie.watch = WatchState { position_ms: 120_000, watched: false, updated_at: Some(200) };

        // Show A: finished S2E7 most recently (t=300) -> should show S2E8, ordered first.
        let a7 = ep("1", "107", 2, 7, WatchState { position_ms: 0, watched: true, updated_at: Some(300) });
        let a8 = ep("1", "108", 2, 8, WatchState::default());
        let a_special = ep("1", "1000", 0, 1, WatchState::default());

        // Show B: finished S1E10 (t=250) -> should advance across seasons to S2E1.
        let b10 = ep("2", "210", 1, 10, WatchState { position_ms: 0, watched: true, updated_at: Some(250) });
        let b21 = ep("2", "221", 2, 1, WatchState::default());

        // Show C: two in-progress episodes -> should collapse to the newest one (t=150).
        let c1 = ep("3", "301", 1, 2, WatchState { position_ms: 500_000, watched: false, updated_at: Some(150) });
        let c2 = ep("3", "302", 2, 1, WatchState { position_ms: 500_000, watched: false, updated_at: Some(100) });

        // Show D: finished final episode -> omitted.
        let d1 = ep("4", "401", 1, 1, WatchState { position_ms: 0, watched: true, updated_at: Some(400) });

        let items = vec![movie, a7, a8, a_special, b10, b21, c1, c2, d1];
        let ids: Vec<String> = continuing_items(&items).into_iter().map(|i| i.id.id).collect();
        assert_eq!(ids, vec!["108", "221", "100", "301"]);
    }
}
