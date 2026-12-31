pub use nyx_theme::ThemeMode;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub plex: Option<PlexSettings>,
    pub jellyfin: Option<JellyfinSettings>,
    pub seerr: Option<SeerrSettings>,
    pub seerr_prompt_dismissed: bool,
    pub client_id: String,
    pub mode: ThemeMode,
    pub theme: String,
    pub glow: bool,
    pub reduce_motion: bool,
    pub sidebar_collapsed: bool,
    pub last_section: String,
    pub volume: f64,
    pub muted: bool,
    pub time_left: bool,
    pub poster_size: String,
    pub seek_seconds: u32,
    pub list_views: std::collections::BTreeMap<String, bool>,
    pub restore_view: bool,
    pub last_library_page: String,
    pub library_filter: String,
    pub library_sort: String,
    pub browse: std::collections::BTreeMap<String, crate::browse::State>,
    pub tmdb_enabled: bool,
    pub mdblist_enabled: bool,
    pub metadata_language: String,
    pub metadata_region: String,
    pub reconciliation: nyx_media_model::Reconciliation,
    /// Play the next episode after a countdown when one ends.
    pub autoplay_next: bool,
    pub up_next_seconds: u32,
    /// Turn on the subtitle track the video or server marks as default.
    pub auto_subtitles: bool,
    /// Touchpad seeking goes the other way (for natural scrolling).
    pub swipe_reverse: bool,
    pub hwdec: String,
    pub preferred_audio_lang: String,
    pub preferred_sub_lang: String,
    pub skip_intro_mode: String,
    pub skip_intro_delay_secs: u32,
    pub skip_credits_mode: String,
    pub skip_credits_delay_secs: u32,
    pub sub_scale: f64,
    pub sub_pos: i64,
    pub auto_collections_franchises: bool,
    pub auto_collections_directors: bool,
    pub auto_collections_decades: bool,
    pub auto_collections_quality: bool,
    pub auto_collections_seasonal: bool,
    pub seerr_notified_fulfilled: Vec<u64>,
    /// How large converted video may be, as [`nyx_media_model::ConversionQuality::key`].
    pub conversion_quality: String,
    /// Speed and tracks chosen while watching each show.
    pub series: std::collections::BTreeMap<String, SeriesPrefs>,
}
/// A track by what it says it is, since its number differs between files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackPick {
    pub language: String,
    pub title: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeriesPrefs {
    /// When it was last changed (Unix seconds); the oldest shows are forgotten first.
    pub used: i64,
    pub speed: Option<f64>,
    pub subtitles_off: bool,
    pub audio: Option<TrackPick>,
    pub subtitle: Option<TrackPick>,
}
const MAX_SERIES: usize = 200;
pub fn series_key(item: &nyx_media_model::MediaItem) -> Option<String> {
    item.series.as_ref().map(|id| format!("{:?}:{}:{}", id.server.provider, id.server.id, id.id))
}
fn remember(all: &mut std::collections::BTreeMap<String, SeriesPrefs>, key: String, now: i64, change: impl FnOnce(&mut SeriesPrefs)) {
    let entry = all.entry(key).or_default();
    entry.used = now;
    change(entry);
    while all.len() > MAX_SERIES {
        let Some(oldest) = all.iter().min_by_key(|(_, s)| s.used).map(|(key, _)| key.clone()) else { break };
        all.remove(&oldest);
    }
}
/// Keep a choice made while watching `item` for the rest of its show.
pub fn remember_for_series(item: &nyx_media_model::MediaItem, change: impl FnOnce(&mut SeriesPrefs)) {
    let Some(key) = series_key(item) else { return };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    update(|p| remember(&mut p.series, key, now, change));
}
pub fn for_series(item: &nyx_media_model::MediaItem) -> Option<SeriesPrefs> {
    let key = series_key(item)?;
    get().series.get(&key).cloned()
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            plex: None,
            jellyfin: None,
            seerr: None,
            seerr_prompt_dismissed: false,
            client_id: String::new(),
            mode: ThemeMode::Omarchy,
            theme: "tokyo-night".into(),
            glow: true,
            reduce_motion: false,
            sidebar_collapsed: false,
            last_section: "home".into(),
            volume: 1.0,
            muted: false,
            time_left: false,
            poster_size: "medium".into(),
            seek_seconds: 5,
            list_views: Default::default(),
            restore_view: true,
            last_library_page: String::new(),
            library_filter: String::new(),
            library_sort: "title".into(),
            browse: Default::default(),
            tmdb_enabled: false,
            mdblist_enabled: false,
            metadata_language: "en-US".into(),
            metadata_region: "US".into(),
            reconciliation: Default::default(),
            autoplay_next: true,
            up_next_seconds: 10,
            auto_subtitles: false,
            swipe_reverse: false,
            hwdec: "auto-safe".into(),
            preferred_audio_lang: String::new(),
            preferred_sub_lang: String::new(),
            skip_intro_mode: "button".into(),
            skip_intro_delay_secs: 3,
            skip_credits_mode: "button".into(),
            skip_credits_delay_secs: 5,
            sub_scale: 1.0,
            sub_pos: 100,
            auto_collections_franchises: true,
            auto_collections_directors: true,
            auto_collections_decades: false,
            auto_collections_quality: true,
            auto_collections_seasonal: true,
            seerr_notified_fulfilled: Vec::new(),
            conversion_quality: nyx_media_model::ConversionQuality::default().key(),
            series: Default::default(),
        }
    }
}
nyx_core::prefs_store!(Prefs);

#[derive(Clone, Serialize, Deserialize)]
pub struct PlexSettings {
    pub address: String,
    pub name: String,
    pub server: nyx_media_model::ServerId,
    pub libraries: Vec<nyx_media_model::Library>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct JellyfinSettings {
    pub address: String,
    pub name: String,
    pub server: nyx_media_model::ServerId,
    pub libraries: Vec<nyx_media_model::Library>,
    pub user_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SeerrSettings {
    pub address: String,
    pub auth_mode: nyx_seerr::SeerrAuthMode,
    pub server: nyx_media_model::ServerId,
    pub user_id: Option<u64>,
    pub display_name: Option<String>,
    pub permissions: u64,
    pub server_version: Option<String>,
}

pub fn sanitized_volume(v: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 }
}
pub fn sanitized_up_next_seconds(s: u32) -> u32 {
    s.min(30)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn show_choices_round_trip_and_the_oldest_are_forgotten() {
        let mut p = Prefs::default();
        for n in 0..=MAX_SERIES {
            remember(&mut p.series, format!("show-{n}"), n as i64, |s| s.speed = Some(1.5));
        }
        assert_eq!(p.series.len(), MAX_SERIES);
        assert!(!p.series.contains_key("show-0"));
        remember(&mut p.series, "show-1".into(), 900, |s| s.audio = Some(TrackPick { language: "jpn".into(), title: "".into() }));
        remember(&mut p.series, "new".into(), 901, |s| s.subtitles_off = true);
        assert!(p.series.contains_key("show-1") && !p.series.contains_key("show-2"));
        let saved = serde_json::to_string(&p).unwrap();
        let loaded: Prefs = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.series, p.series);
        assert_eq!(loaded.series["show-1"].speed, Some(1.5));
        let old: Prefs = serde_json::from_str("{}").unwrap();
        assert!(old.series.is_empty());
        assert_eq!(old.conversion_quality, "1080p-8");
    }
    #[test]
    fn older_preferences_get_medium_posters_and_choices_round_trip() {
        let old: Prefs = serde_json::from_str("{}").unwrap();
        assert_eq!(old.poster_size, "medium");
        assert!(!old.auto_subtitles);
        for size in ["small", "medium", "large"] {
            let p = Prefs { poster_size: size.into(), ..Default::default() };
            let saved = serde_json::to_string(&p).unwrap();
            assert_eq!(serde_json::from_str::<Prefs>(&saved).unwrap().poster_size, size);
        }
    }
}

pub fn metadata_config() -> crate::metadata::Config {
    let p = get();
    crate::metadata::Config {
        tmdb: p.tmdb_enabled,
        mdblist: p.mdblist_enabled,
        language: p.metadata_language,
        region: p.metadata_region,
        epoch: 0,
    }
}
pub fn browse_state(page: &str) -> crate::browse::State {
    let p = get();
    p.browse.get(page).cloned().unwrap_or_else(|| match page {
        "search" => crate::browse::State {
            sort: "relevance".into(),
            descending: false,
            ..Default::default()
        },
        "collections" => crate::browse::State {
            sort: "title".into(),
            descending: false,
            ..Default::default()
        },
        _ => crate::browse::State {
            source: p.library_filter,
            sort: p.library_sort.clone(),
            descending: crate::browse::default_descending(&p.library_sort),
            ..Default::default()
        },
    })
}

pub fn startup_page(p: &Prefs) -> &str {
    if !p.restore_view {
        return "home";
    }
    let remembered = if p.last_library_page.is_empty() { &p.last_section } else { &p.last_library_page };
    if matches!(remembered.as_str(), "home" | "movies" | "tv" | "collections" | "discover" | "playlists") {
        remembered
    } else {
        "home"
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    #[test]
    fn home_choice_is_absolute_and_last_restores_a_safe_library_page() {
        let mut p =
            Prefs { restore_view: false, last_library_page: "tv".into(), last_section: "playing".into(), ..Default::default() };
        assert_eq!(startup_page(&p), "home");
        p.restore_view = true;
        assert_eq!(startup_page(&p), "tv");
        p.last_library_page.clear();
        assert_eq!(startup_page(&p), "home");
        p.last_section = "discover".into();
        assert_eq!(startup_page(&p), "discover");
    }
}
