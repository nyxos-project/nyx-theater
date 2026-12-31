//! Smart Playlists, Auto-Generated Collections, Watchlist (My List), Pick-for-Me,
//! Upcoming Calendar and Library Insights.
use crate::{browse, catalog, playlist_store::Playlist, prefs, servers, widgets};
use gtk::prelude::*;
use nyx_media_model::{ExternalIds, ItemId, MediaItem, MediaKind, Metadata, ProviderKind, ServerId, TvContext, WatchState};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

pub const SMART_SERVER_ID: &str = "smart";

type SmartCollectionCache = Mutex<HashMap<String, (MediaItem, Vec<MediaItem>)>>;

static SMART_CACHE: OnceLock<SmartCollectionCache> = OnceLock::new();

pub fn is_smart_collection(id: &ItemId) -> bool {
    id.server.id == SMART_SERVER_ID && id.id.starts_with("smart:")
}

pub fn collection_title_key(title: &str) -> String {
    let t = title.trim().to_lowercase();
    t.strip_suffix(" collection").unwrap_or(&t).trim().to_string()
}

pub fn collection_categories(p: &prefs::Prefs) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "All collections".into())];
    if p.auto_collections_franchises {
        out.push(("cat:franchises".into(), "Franchises".into()));
    }
    if p.auto_collections_seasonal {
        out.push(("cat:holidays".into(), "Holidays".into()));
    }
    if p.auto_collections_directors {
        out.push(("cat:directors".into(), "Directors".into()));
        out.push(("cat:studios".into(), "Studios".into()));
    }
    if p.auto_collections_decades {
        out.push(("cat:decades".into(), "Decades".into()));
    }
    if p.auto_collections_quality {
        out.push(("cat:quality".into(), "4K & HDR".into()));
    }
    out
}

pub fn matches_collection_category(item: &MediaItem, filter: &str) -> bool {
    match filter {
        "" => true,
        "cat:franchises" => item.id.id.starts_with("smart:franchise:"),
        "cat:holidays" => item.id.id.starts_with("smart:holiday-"),
        "cat:directors" => item.id.id.starts_with("smart:director:"),
        "cat:studios" => item.id.id.starts_with("smart:studio:"),
        "cat:decades" => item.id.id.starts_with("smart:decade-"),
        "cat:quality" => matches!(item.id.id.as_str(), "smart:4k-uhd" | "smart:dolby-vision"),
        _ => true,
    }
}

fn smart_collection_item(slug: &str, title: &str, summary: &str, members: &[MediaItem]) -> MediaItem {
    MediaItem {
        id: ItemId {
            server: ServerId { provider: ProviderKind::Plex, id: SMART_SERVER_ID.into() },
            id: format!("smart:{slug}"),
        },
        library_id: "smart".into(),
        kind: MediaKind::Collection,
        title: title.into(),
        summary: summary.into(),
        year: None,
        external_ids: ExternalIds::default(),
        parent: None,
        series: None,
        season_number: None,
        episode_number: None,
        duration_ms: None,
        added_at: members.iter().filter_map(|m| m.added_at).max(),
        poster: None,
        backdrop: None,
        versions: vec![],
        watch: WatchState::default(),
        tv: TvContext::default(),
        metadata: Metadata {
            episode_count: Some(members.len() as u32),
            ..Default::default()
        },
    }
}

fn has_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let after = abs + needle.len();
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn dedup_movies(items: Vec<MediaItem>) -> Vec<MediaItem> {
    let mut best: HashMap<(String, Option<u32>), usize> = HashMap::new();
    let mut out: Vec<MediaItem> = Vec::with_capacity(items.len());
    for item in items {
        let key = (item.title.trim().to_lowercase(), item.year);
        if let Some(&idx) = best.get(&key) {
            let existing_has_art = out[idx].poster.is_some() && out[idx].backdrop.is_some();
            if !existing_has_art && (item.poster.is_some() || item.backdrop.is_some()) {
                out[idx] = item;
            }
        } else {
            best.insert(key, out.len());
            out.push(item);
        }
    }
    out
}

fn slugify(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

fn is_curated_short_match(t: &str, year: Option<u32>, pat: &str) -> bool {
    match pat {
        "cars" => t == "cars" || t == "cars 2" || t == "cars 3",
        "saw" => {
            t == "saw"
                || t == "saw 3d"
                || t == "saw x"
                || t == "saw legacy"
                || t.strip_prefix("saw ").is_some_and(|rest| {
                    matches!(
                        rest.split_whitespace().next(),
                        Some("2" | "3" | "4" | "5" | "6" | "7" | "8" | "ii" | "iii" | "iv" | "v" | "vi" | "vii" | "the")
                    )
                })
        }
        "taken" => t == "taken" || t == "taken 2" || t == "taken 3",
        "frozen" => t == "frozen" || t == "frozen ii" || t == "frozen 2" || t == "frozen iii",
        "scream" => {
            t == "scream"
                || t.strip_prefix("scream ").is_some_and(|rest| {
                    matches!(rest, "2" | "3" | "4" | "5" | "6" | "7" | "ii" | "iii" | "iv" | "v" | "vi" | "vii")
                })
        }
        "rocky" => {
            t == "rocky"
                || t == "rocky balboa"
                || t.strip_prefix("rocky ").is_some_and(|rest| matches!(rest, "2" | "3" | "4" | "5" | "ii" | "iii" | "iv" | "v"))
        }
        "creed" => t == "creed" || t == "creed ii" || t == "creed iii" || t == "creed 2" || t == "creed 3",
        "halloween" => {
            t == "halloween"
                || t == "halloween kills"
                || t == "halloween ends"
                || t == "halloween h20: 20 years later"
                || t == "halloween: resurrection"
                || t.starts_with("halloween ii")
                || t.starts_with("halloween iii")
                || t.starts_with("halloween 4")
                || t.starts_with("halloween 5")
                || t.starts_with("halloween:")
                || t.starts_with("halloween 2")
        }
        "predator" => {
            t == "predator"
                || t == "predators"
                || t == "the predator"
                || t.starts_with("predator ")
                || t.starts_with("predator:")
        }
        "prey" => t == "prey" && year == Some(2022),
        "logan" => t == "logan" && year == Some(2017),
        "thor" => t == "thor" || t.starts_with("thor:"),
        "avatar" => t == "avatar" || t.starts_with("avatar:"),
        "dune" => t == "dune" || t.starts_with("dune:") || t.starts_with("dune -"),
        "twilight" => t == "twilight" || t.starts_with("the twilight saga"),
        "tron" => t == "tron" || t.starts_with("tron:") || t.starts_with("tron "),
        "jumanji" => t == "jumanji" || t.starts_with("jumanji:") || t.starts_with("jumanji "),
        "rambo" => t == "rambo" || t.starts_with("rambo:") || t.starts_with("rambo "),
        "deadpool" => t == "deadpool" || t.starts_with("deadpool ") || t.starts_with("deadpool:"),
        "alien" => {
            t == "alien"
                || t == "aliens"
                || t == "alien 3"
                || t == "alien³"
                || t == "prometheus"
                || t == "alien resurrection"
                || t == "alien: resurrection"
                || t == "alien: covenant"
                || t == "alien: romulus"
                || t == "alien vs. predator"
                || t == "aliens vs. predator"
                || t == "aliens vs predator: requiem"
        }
        _ => false,
    }
}

fn extract_sequel_stem(title: &str) -> Option<(String, bool)> {
    let t = title.trim();
    if let Some((stem, _)) = t.split_once(": ") {
        let s = stem.trim();
        if s.len() >= 5 {
            return Some((s.to_string(), false));
        }
    }
    if let Some((stem, _)) = t.split_once(" - ") {
        let s = stem.trim();
        if s.len() >= 5 {
            return Some((s.to_string(), false));
        }
    }
    let tl = t.to_lowercase();
    for marker in [" part ", " chapter ", " vol. ", " vol ", " volume "] {
        if let Some(pos) = tl.find(marker) {
            let s = t[..pos].trim();
            if s.len() >= 5 {
                return Some((s.to_string(), true));
            }
        }
    }
    if let Some((stem, last)) = t.rsplit_once(' ') {
        let last_l = last.to_lowercase();
        let is_seq = matches!(last_l.as_str(), "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "ii" | "iii" | "iv" | "v" | "vi" | "vii" | "viii");
        if is_seq && stem.trim().len() >= 5 {
            return Some((stem.trim().to_string(), true));
        }
    }
    None
}

pub fn generate_collections(items: &[MediaItem], p: &prefs::Prefs) -> Vec<(MediaItem, Vec<MediaItem>)> {
    let mut out = Vec::new();
    let raw_movies: Vec<MediaItem> = items.iter().filter(|i| i.kind == MediaKind::Movie).cloned().collect();
    let movies = dedup_movies(raw_movies);
    let shows: Vec<&MediaItem> = items.iter().filter(|i| i.kind == MediaKind::Series).collect();

    if p.auto_collections_franchises {
        let mut by_franchise: BTreeMap<String, Vec<MediaItem>> = BTreeMap::new();
        let mut assigned: HashSet<(String, Option<u32>)> = HashSet::new();

        // Tier 1: Explicit collection metadata if populated.
        for m in &movies {
            if let Some(col) = m.metadata.collection.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let clean = col
                    .strip_suffix(" Collection")
                    .or_else(|| col.strip_suffix(" collection"))
                    .unwrap_or(col)
                    .trim();
                by_franchise.entry(clean.to_string()).or_default().push(m.clone());
                assigned.insert((m.title.trim().to_lowercase(), m.year));
            }
        }

        // Tier 2A: Curated canonical movie franchises.
        const CURATED: &[(&str, &[&str])] = &[
            ("Star Wars", &["star wars", "rogue one", "solo: a star wars"]),
            ("Harry Potter & Wizarding World", &["harry potter", "fantastic beasts"]),
            ("Middle-earth", &["lord of the rings", "the hobbit"]),
            ("Spider-Man", &["spider-man", "spiderman", "spider-verse"]),
            ("Batman & The Dark Knight", &["batman", "dark knight"]),
            ("The Avengers", &["avengers"]),
            ("Iron Man", &["iron man"]),
            ("Captain America", &["captain america"]),
            ("Thor", &["thor"]),
            ("Guardians of the Galaxy", &["guardians of the galaxy"]),
            ("X-Men", &["x-men", "the wolverine", "x-men origins: wolverine", "logan", "deadpool"]),
            ("Jurassic Park & World", &["jurassic park", "jurassic world"]),
            ("Fast & Furious", &["fast & furious", "fast and furious", "2 fast 2 furious", "fast five", "furious 7", "fate of the furious", "f9", "fast x", "hobbs & shaw"]),
            ("Mission: Impossible", &["mission: impossible", "mission impossible"]),
            ("John Wick", &["john wick"]),
            ("Die Hard", &["die hard"]),
            ("Toy Story", &["toy story"]),
            ("Indiana Jones", &["indiana jones", "raiders of the lost ark"]),
            ("The Matrix", &["the matrix", "matrix reloaded", "matrix revolutions", "matrix resurrections"]),
            ("Terminator", &["terminator"]),
            ("Alien", &["alien"]),
            ("Predator", &["predator", "prey"]),
            ("Rocky & Creed", &["rocky", "creed"]),
            ("Planet of the Apes", &["planet of the apes"]),
            ("Pirates of the Caribbean", &["pirates of the caribbean"]),
            ("Transformers", &["transformers", "bumblebee"]),
            ("Star Trek", &["star trek"]),
            ("James Bond (007)", &["007", "james bond", "casino royale", "quantum of solace", "skyfall", "spectre", "no time to die", "goldeneye", "goldfinger", "thunderball", "dr. no", "from russia with love", "live and let die", "moonraker", "octopussy", "tomorrow never dies", "die another day"]),
            ("Bourne", &["bourne identity", "bourne supremacy", "bourne ultimatum", "bourne legacy", "jason bourne"]),
            ("Mad Max", &["mad max", "furiosa"]),
            ("Shrek & Puss in Boots", &["shrek", "puss in boots"]),
            ("Despicable Me & Minions", &["despicable me", "minions"]),
            ("The Conjuring Universe", &["the conjuring", "annabelle", "the nun"]),
            ("Halloween Saga", &["halloween"]),
            ("Scream", &["scream"]),
            ("Saw", &["saw"]),
            ("Friday the 13th", &["friday the 13th"]),
            ("A Nightmare on Elm Street", &["nightmare on elm street"]),
            ("The Godfather", &["the godfather"]),
            ("Back to the Future", &["back to the future"]),
            ("Ghostbusters", &["ghostbusters"]),
            ("The Hunger Games", &["hunger games"]),
            ("Dune", &["dune"]),
            ("Avatar", &["avatar"]),
            ("Home Alone", &["home alone"]),
            ("Ice Age", &["ice age"]),
            ("Kung Fu Panda", &["kung fu panda"]),
            ("How to Train Your Dragon", &["how to train your dragon"]),
            ("Men in Black", &["men in black"]),
            ("Ocean's", &["ocean's eleven", "ocean's twelve", "ocean's thirteen", "ocean's eight", "ocean's 8", "ocean's 11"]),
            ("Bad Boys", &["bad boys"]),
            ("Lethal Weapon", &["lethal weapon"]),
            ("Beverly Hills Cop", &["beverly hills cop"]),
            ("Rush Hour", &["rush hour"]),
            ("The Hangover", &["the hangover"]),
            ("Jumanji", &["jumanji"]),
            ("Rambo", &["rambo", "first blood"]),
            ("Karate Kid", &["karate kid"]),
            ("Top Gun", &["top gun"]),
            ("Knives Out", &["knives out", "glass onion", "wake up dead man"]),
            ("Sonic the Hedgehog", &["sonic the hedgehog"]),
            ("The Incredibles", &["incredibles"]),
            ("Monsters, Inc.", &["monsters, inc", "monsters university"]),
            ("Cars", &["cars"]),
            ("Frozen", &["frozen"]),
            ("Inside Out", &["inside out"]),
            ("Finding Nemo & Dory", &["finding nemo", "finding dory"]),
            ("Hotel Transylvania", &["hotel transylvania"]),
            ("A Quiet Place", &["a quiet place"]),
            ("Insidious", &["insidious"]),
            ("Evil Dead", &["evil dead", "army of darkness"]),
            ("Final Destination", &["final destination"]),
            ("Taken", &["taken"]),
            ("The Equalizer", &["the equalizer"]),
            ("Kingsman", &["kingsman", "the king's man"]),
            ("National Treasure", &["national treasure"]),
            ("Night at the Museum", &["night at the museum"]),
            ("Now You See Me", &["now you see me"]),
            ("Blade Runner", &["blade runner"]),
            ("Tron", &["tron"]),
            ("28 Days Later", &["28 days later", "28 weeks later", "28 years later"]),
            ("Zombieland", &["zombieland"]),
            ("Paddington", &["paddington"]),
            ("Twilight", &["twilight"]),
        ];

        const GUARDED: &[&str] = &[
            "cars", "saw", "taken", "frozen", "scream", "rocky", "creed", "halloween",
            "predator", "prey", "logan", "thor", "avatar", "dune", "twilight", "tron",
            "jumanji", "rambo", "deadpool", "alien",
        ];

        for m in &movies {
            let key = (m.title.trim().to_lowercase(), m.year);
            if assigned.contains(&key) {
                continue;
            }
            let t = key.0.as_str();
            for &(fname, pats) in CURATED {
                let matched = pats.iter().any(|&p| {
                    if GUARDED.contains(&p) {
                        is_curated_short_match(t, m.year, p)
                    } else {
                        has_word(t, p)
                    }
                });
                if matched {
                    by_franchise.entry(fname.to_string()).or_default().push(m.clone());
                    assigned.insert(key);
                    break;
                }
            }
        }

        // Tier 2B: Automatic sequel-stem detection for remaining franchises.
        const STOP_STEMS: &[&str] = &[
            "the", "a", "an", "love", "home", "life", "night", "dark", "last", "dead",
            "bad", "good", "big", "little", "wild", "red", "black", "white", "blue",
            "man", "men", "woman", "girl", "boy", "house", "room", "world", "time",
            "day", "days", "year", "one", "two", "three", "four", "five", "new", "old",
            "true", "free", "real", "hard", "fast", "high", "low", "open", "next",
            "first", "second", "final", "blood", "fire", "ice", "war", "king", "queen",
            "american", "christmas", "halloween", "holiday", "holidays", "summer", "winter",
        ];
        struct StemBucket {
            display: String,
            items: Vec<MediaItem>,
            has_explicit_seq: bool,
            has_base: bool,
            has_sub: bool,
        }
        let mut stems: BTreeMap<String, StemBucket> = BTreeMap::new();
        for m in &movies {
            let key = (m.title.trim().to_lowercase(), m.year);
            if assigned.contains(&key) {
                continue;
            }
            if let Some((stem, explicit_seq)) = extract_sequel_stem(&m.title) {
                let sl = stem.to_lowercase();
                if STOP_STEMS.contains(&sl.as_str()) {
                    continue;
                }
                let entry = stems.entry(sl).or_insert_with(|| StemBucket {
                    display: stem.clone(),
                    items: Vec::new(),
                    has_explicit_seq: false,
                    has_base: false,
                    has_sub: false,
                });
                if stem.len() < entry.display.len() {
                    entry.display = stem;
                }
                entry.has_explicit_seq |= explicit_seq;
                entry.has_sub = true;
                entry.items.push(m.clone());
            } else {
                let sl = m.title.trim().to_lowercase();
                if sl.len() >= 5 && !STOP_STEMS.contains(&sl.as_str()) {
                    let entry = stems.entry(sl).or_insert_with(|| StemBucket {
                        display: m.title.trim().to_string(),
                        items: Vec::new(),
                        has_explicit_seq: false,
                        has_base: false,
                        has_sub: false,
                    });
                    entry.has_base = true;
                    entry.items.push(m.clone());
                }
            }
        }
        for (_, bucket) in stems {
            if bucket.items.len() >= 2 && (bucket.has_explicit_seq || (bucket.has_base && bucket.has_sub)) {
                by_franchise.entry(bucket.display).or_default().extend(bucket.items);
            }
        }

        let mut emitted: Vec<(String, Vec<MediaItem>)> = by_franchise
            .into_iter()
            .filter_map(|(name, members)| {
                let mut members = dedup_movies(members);
                if members.len() >= 2 {
                    members.sort_by_key(|m| (m.year, m.title.clone()));
                    Some((name, members))
                } else {
                    None
                }
            })
            .collect();
        emitted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

        for (name, members) in emitted {
            let slug = format!("franchise:{}", slugify(&name));
            let summary = format!("{} movies in this franchise.", members.len());
            out.push((smart_collection_item(&slug, &name, &summary, &members), members));
        }
    }

    if p.auto_collections_directors {
        let mut by_director: BTreeMap<String, Vec<MediaItem>> = BTreeMap::new();
        for m in &movies {
            for c in &m.metadata.credits {
                if c.department.eq_ignore_ascii_case("Directing") || c.role.eq_ignore_ascii_case("Director") {
                    by_director.entry(c.name.clone()).or_default().push(m.clone());
                }
            }
        }
        let mut sorted: Vec<_> = by_director.into_iter().filter(|(_, v)| v.len() >= 4).collect();
        sorted.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
        for (director, mut members) in sorted.into_iter().take(8) {
            members.sort_by_key(|m| (m.year, m.title.clone()));
            let slug = format!("director:{}", slugify(&director));
            let summary = format!("{} films directed by {director}.", members.len());
            out.push((smart_collection_item(&slug, &format!("Directed by {director}"), &summary, &members), members));
        }

        let mut by_studio: BTreeMap<String, Vec<MediaItem>> = BTreeMap::new();
        for m in movies.iter().chain(shows.iter().copied()) {
            for s in m.metadata.studios.iter().take(1) {
                if !s.is_empty() {
                    by_studio.entry(s.clone()).or_default().push(m.clone());
                }
            }
        }
        let mut studios: Vec<_> = by_studio.into_iter().filter(|(_, v)| v.len() >= 5).collect();
        studios.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
        for (studio, members) in studios.into_iter().take(6) {
            let slug = format!("studio:{}", slugify(&studio));
            let summary = format!("{} titles from {studio}.", members.len());
            out.push((smart_collection_item(&slug, &studio, &summary, &members), members));
        }
    }

    if p.auto_collections_quality {
        let uhd: Vec<MediaItem> = movies
            .iter()
            .filter(|m| m.versions.iter().any(|v| v.width.is_some_and(|w| w >= 3800) || v.height.is_some_and(|h| h >= 2000)))
            .cloned()
            .collect();
        if uhd.len() >= 3 {
            let summary = format!("{} movies available in 4K Ultra HD.", uhd.len());
            out.push((smart_collection_item("4k-uhd", "4K Showcase", &summary, &uhd), uhd));
        }
        let dovi: Vec<MediaItem> = movies
            .iter()
            .filter(|m| {
                m.versions.iter().any(|v| {
                    v.technical
                        .hdr
                        .as_deref()
                        .is_some_and(|h| h.to_lowercase().contains("dovi") || h.to_lowercase().contains("dolby"))
                })
            })
            .cloned()
            .collect();
        if dovi.len() >= 3 {
            let summary = format!("{} movies mastered in Dolby Vision.", dovi.len());
            out.push((smart_collection_item("dolby-vision", "Dolby Vision", &summary, &dovi), dovi));
        }
    }

    if p.auto_collections_decades {
        for decade in [2020u32, 2010, 2000, 1990, 1980] {
            let dec: Vec<MediaItem> = movies
                .iter()
                .filter(|m| m.year.is_some_and(|y| y >= decade && y <= decade + 9))
                .cloned()
                .collect();
            if dec.len() >= 4 {
                let summary = format!("{} movies from the {decade}s.", dec.len());
                out.push((smart_collection_item(&format!("decade-{decade}"), &format!("{decade}s Classics"), &summary, &dec), dec));
            }
        }
    }

    if p.auto_collections_seasonal {
        struct HolidaySpec {
            slug: &'static str,
            name: &'static str,
            desc: &'static str,
            exact_titles: &'static [&'static str],
            title_words: &'static [&'static str],
            summary_phrases: &'static [&'static str],
        }
        const HOLIDAYS: &[HolidaySpec] = &[
            HolidaySpec {
                slug: "holiday-christmas",
                name: "Christmas",
                desc: "Christmas classics and holiday favorites.",
                exact_titles: &["elf"],
                title_words: &[
                    "christmas", "santa claus", "santa clause", "grinch", "scrooge", "krampus",
                    "mistletoe", "frosty the snowman", "rudolph", "polar express", "jingle all the way",
                    "miracle on 34th", "home alone", "bad santa", "arthur christmas", "fred claus",
                    "four christmases", "deck the halls", "violent night", "klaus", "spirited",
                    "noelle", "white christmas", "it's a wonderful life", "love actually",
                    "the holiday", "holiday inn", "jingle jangle",
                ],
                summary_phrases: &["christmas eve", "santa claus", "north pole", "christmas spirit", "save christmas", "christmas miracle", "on christmas"],
            },
            HolidaySpec {
                slug: "holiday-halloween",
                name: "Halloween",
                desc: "Spooky classics and Halloween favorites.",
                exact_titles: &[],
                title_words: &[
                    "halloween", "hocus pocus", "trick 'r treat", "nightmare before christmas",
                    "beetlejuice", "addams family", "casper", "goosebumps", "monster house",
                    "frankenweenie", "corpse bride", "haunted mansion", "practical magic",
                    "sleepy hollow", "coraline", "paranorman", "hotel transylvania",
                    "pumpkinhead", "scary stories to tell in the dark",
                ],
                summary_phrases: &["halloween night", "on halloween", "trick-or-treat", "all hallows"],
            },
            HolidaySpec {
                slug: "holiday-thanksgiving",
                name: "Thanksgiving",
                desc: "Thanksgiving comedies and family gatherings.",
                exact_titles: &[],
                title_words: &[
                    "thanksgiving", "planes, trains and automobiles", "planes, trains & automobiles",
                    "free birds", "home for the holidays", "pieces of april",
                ],
                summary_phrases: &["thanksgiving day", "thanksgiving dinner", "on thanksgiving"],
            },
            HolidaySpec {
                slug: "holiday-valentines",
                name: "Valentine's Day",
                desc: "Valentine's Day romances and thrills.",
                exact_titles: &[],
                title_words: &["valentine's day", "valentine", "my bloody valentine", "be my valentine"],
                summary_phrases: &["valentine's day"],
            },
            HolidaySpec {
                slug: "holiday-new-years",
                name: "New Year's",
                desc: "Stories set around New Year's Eve.",
                exact_titles: &[],
                title_words: &["new year's eve", "new year's day"],
                summary_phrases: &["new year's eve"],
            },
            HolidaySpec {
                slug: "holiday-easter",
                name: "Easter",
                desc: "Easter and springtime favorites.",
                exact_titles: &["hop"],
                title_words: &["easter", "easter bunny", "easter parade", "peter rabbit"],
                summary_phrases: &["easter bunny", "easter sunday"],
            },
            HolidaySpec {
                slug: "holiday-july4",
                name: "Fourth of July",
                desc: "Fourth of July movies.",
                exact_titles: &[],
                title_words: &["fourth of july", "4th of july", "independence day"],
                summary_phrases: &["fourth of july", "4th of july"],
            },
        ];

        for spec in HOLIDAYS {
            let matched: Vec<MediaItem> = movies
                .iter()
                .filter(|m| {
                    let tl = m.title.trim().to_lowercase();
                    if spec.exact_titles.iter().any(|&ex| tl == ex)
                        || spec.title_words.iter().any(|w| has_word(&tl, w))
                    {
                        return true;
                    }
                    let sl = m.summary.to_lowercase();
                    spec.summary_phrases.iter().any(|p| has_word(&sl, p))
                })
                .cloned()
                .collect();
            let mut matched = dedup_movies(matched);
            if matched.len() >= 2 {
                matched.sort_by_key(|m| (m.year, m.title.clone()));
                out.push((smart_collection_item(spec.slug, spec.name, spec.desc, &matched), matched));
            }
        }
    }

    if let Ok(mut cache) = SMART_CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        cache.clear();
        for (col, members) in &out {
            cache.insert(col.id.id.clone(), (col.clone(), members.clone()));
        }
    }

    out
}

pub fn smart_collection_members(id: &ItemId) -> Option<(MediaItem, Vec<MediaItem>)> {
    if !is_smart_collection(id) {
        return None;
    }
    if let Ok(cache) = SMART_CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock()
        && let Some(hit) = cache.get(&id.id)
    {
        return Some(hit.clone());
    }
    let snap = catalog::snapshot();
    let items: Vec<MediaItem> = snap.items().cloned().collect();
    generate_collections(&items, &prefs::get()).into_iter().find(|(c, _)| c.id == *id)
}

pub fn smart_collection_preview_members(id: &ItemId) -> Vec<MediaItem> {
    let Some((_, members)) = smart_collection_members(id) else {
        return Vec::new();
    };
    members
        .into_iter()
        .filter(|m| !nyx_media_model::tv::posters(m).is_empty())
        .take(4)
        .collect()
}

pub fn smart_collection_backdrop(id: &ItemId) -> Option<(ServerId, String)> {
    let (_, members) = smart_collection_members(id)?;
    members
        .iter()
        .find_map(|m| m.backdrop.as_ref().map(|b| (m.id.server.clone(), b.clone())))
        .or_else(|| members.iter().find_map(|m| m.poster.as_ref().map(|p| (m.id.server.clone(), p.clone()))))
}

// ---------- Smart Playlists ----------

pub fn starter_smart_playlists() -> Vec<Playlist> {
    let f_4k = browse::State {
        filter: browse::Filter {
            watch: vec!["Unwatched".into()],
            quality: vec!["4K".into()],
            ..Default::default()
        },
        sort: "imdb".into(),
        descending: true,
        ..Default::default()
    };
    let f_quick = browse::State {
        filter: browse::Filter {
            watch: vec!["Unwatched".into()],
            runtime_max: Some(95),
            ..Default::default()
        },
        sort: "imdb".into(),
        descending: true,
        ..Default::default()
    };
    let f_acclaimed = browse::State {
        filter: browse::Filter {
            watch: vec!["Unwatched".into()],
            rating_source: "imdb".into(),
            rating_min: Some(78),
            ..Default::default()
        },
        sort: "imdb".into(),
        descending: true,
        ..Default::default()
    };
    let f_rewatch = browse::State {
        filter: browse::Filter {
            watch: vec!["Watched".into()],
            rating_source: "personal".into(),
            rating_min: Some(80),
            ..Default::default()
        },
        sort: "personal".into(),
        descending: true,
        ..Default::default()
    };
    vec![
        Playlist { id: "smart:unwatched-4k".into(), ..Playlist::new_smart("Unwatched 4K".into(), "movies".into(), f_4k) },
        Playlist { id: "smart:quick-watch".into(), ..Playlist::new_smart("Quick Watch (< 95m)".into(), "movies".into(), f_quick) },
        Playlist { id: "smart:acclaimed".into(), ..Playlist::new_smart("Critically Acclaimed".into(), "movies".into(), f_acclaimed) },
        Playlist { id: "smart:comfort".into(), ..Playlist::new_smart("Comfort Rewatches".into(), "movies".into(), f_rewatch) },
    ]
}

pub fn evaluate_smart_playlist(list: &Playlist) -> Vec<MediaItem> {
    let Some(rule) = &list.smart_rule else {
        return list.entries.iter().map(|e| servers::latest_watch(e.media.clone())).collect();
    };
    let page = list.smart_page.as_deref().unwrap_or("movies");
    let kind = match page {
        "tv" => Some(MediaKind::Series),
        "collections" => Some(MediaKind::Collection),
        _ => Some(MediaKind::Movie),
    };
    let online: Vec<ServerId> = servers::clients().into_iter().map(|c| c.server_id().clone()).collect();
    let snap = catalog::snapshot();
    let mut matched: Vec<MediaItem> = snap
        .iter()
        .filter_map(|group| {
            group
                .sources
                .iter()
                .find(|item| {
                    kind.is_none_or(|k| item.kind == k)
                        && servers::matches_filter(item, &rule.source)
                        && browse::matches(item, &rule.filter, &online)
                })
                .cloned()
        })
        .collect();
    browse::sort(&mut matched, rule);
    matched.truncate(100);
    matched
}

// ---------- Watchlist (My List) ----------

fn watchlist_path() -> PathBuf {
    nyx_core::paths::data_dir().join("watchlist.json")
}

pub fn watchlist_items() -> Vec<MediaItem> {
    let Ok(bytes) = std::fs::read(watchlist_path()) else {
        return vec![];
    };
    let saved = serde_json::from_slice::<Vec<MediaItem>>(&bytes).unwrap_or_default();
    let ids: std::collections::HashSet<_> = saved.iter().map(|i| i.id.clone()).collect();
    let live = if ids.is_empty() { vec![] } else { servers::matching(|i| ids.contains(&i.id)) };
    freshen(saved, live).into_iter().map(servers::latest_watch).collect()
}
/// Saved titles as the library has them now; the saved copy of one it doesn't have
/// (its server is offline, or it's gone).
fn freshen(saved: Vec<MediaItem>, live: Vec<MediaItem>) -> Vec<MediaItem> {
    let mut live: HashMap<ItemId, MediaItem> = live.into_iter().map(|i| (i.id.clone(), i)).collect();
    saved.into_iter().map(|item| live.remove(&item.id).unwrap_or(item)).collect()
}

fn save_watchlist(items: &[MediaItem]) {
    let path = watchlist_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(items) {
        let _ = nyx_core::cmd::atomic_write(&path, bytes);
    }
}

pub fn is_watchlisted(id: &ItemId) -> bool {
    watchlist_items().iter().any(|i| i.id == *id)
}

pub fn toggle_watchlist(item: MediaItem) -> bool {
    let mut items = watchlist_items();
    if let Some(pos) = items.iter().position(|i| i.id == item.id) {
        items.remove(pos);
        save_watchlist(&items);
        false
    } else {
        items.insert(0, item);
        save_watchlist(&items);
        true
    }
}

pub fn add_to_watchlist(new_items: &[MediaItem]) {
    let mut items = watchlist_items();
    for item in new_items {
        if !items.iter().any(|i| i.id == item.id) {
            items.insert(0, item.clone());
        }
    }
    save_watchlist(&items);
}

// ---------- Pick For Me ----------

pub fn open_pick_for_me_dialog() {
    let (dialog, body) = widgets::dialog("Pick for me", 540);
    crate::dialog_dismissal::add(&dialog, &body, "Close");

    let genres = {
        let snap = catalog::snapshot();
        let mut set = std::collections::BTreeSet::new();
        for item in snap.items().filter(|i| i.kind == MediaKind::Movie) {
            for g in &item.metadata.genres {
                if !g.is_empty() {
                    set.insert(g.clone());
                }
            }
        }
        let mut opts = vec![(String::new(), "Any genre".to_string())];
        opts.extend(set.into_iter().map(|g| (g.clone(), g)));
        opts
    };

    let controls = widgets::hbox(8);
    let genre_dd = widgets::dropdown(&genres, "");
    let runtime_opts = widgets::opts(&[("0", "Any length"), ("95", "≤ 95 min"), ("125", "≤ 2 hours")]);
    let runtime_dd = widgets::dropdown(&runtime_opts, "0");
    let unwatched_chk = gtk::CheckButton::with_label("Unwatched only");
    unwatched_chk.set_active(true);
    let roll_btn = gtk::Button::with_label("Pick 3");
    roll_btn.add_css_class("suggested-action");
    controls.append(&genre_dd);
    controls.append(&runtime_dd);
    controls.append(&unwatched_chk);
    controls.append(&roll_btn);
    body.append(&controls);

    let results_box = widgets::vbox(8);
    body.append(&results_box);

    let seed = std::rc::Rc::new(std::cell::Cell::new(
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64,
    ));

    let populate = {
        let genres = genres.clone();
        let runtime_opts = runtime_opts.clone();
        let genre_dd = genre_dd.clone();
        let runtime_dd = runtime_dd.clone();
        let unwatched_chk = unwatched_chk.clone();
        let results_box = results_box.clone();
        let dialog_w = dialog.downgrade();
        let seed = seed.clone();
        move || {
            while let Some(c) = results_box.first_child() {
                results_box.remove(&c);
            }
            let selected_genre = genres.get(genre_dd.selected() as usize).map(|(k, _)| k.as_str()).unwrap_or("");
            let max_min: u32 = runtime_opts
                .get(runtime_dd.selected() as usize)
                .and_then(|(k, _)| k.parse().ok())
                .unwrap_or(0);
            let unwatched = unwatched_chk.is_active();
            let snap = catalog::snapshot();
            let mut pool: Vec<MediaItem> = snap
                .items()
                .filter(|i| i.kind == MediaKind::Movie)
                .filter(|i| !unwatched || !i.watch.watched)
                .filter(|i| selected_genre.is_empty() || i.metadata.genres.iter().any(|g| g.eq_ignore_ascii_case(selected_genre)))
                .filter(|i| max_min == 0 || i.duration_ms.is_some_and(|d| d <= u64::from(max_min) * 60_000))
                .cloned()
                .collect();
            let s = seed.get().wrapping_add(1);
            seed.set(s);
            pool.sort_by_cached_key(|i| {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                i.id.hash(&mut h);
                s.hash(&mut h);
                h.finish()
            });
            let picks: Vec<MediaItem> = pool.into_iter().take(3).collect();
            if picks.is_empty() {
                results_box.append(&widgets::label("No movies match those criteria.", "dim"));
                return;
            }
            for item in &picks {
                let row = widgets::hbox(10);
                let title = widgets::label(
                    &format!(
                        "{}{}",
                        item.title,
                        item.year.map(|y| format!(" ({y})")).unwrap_or_default()
                    ),
                    "settings-option-title",
                );
                title.set_hexpand(true);
                title.set_ellipsize(gtk::pango::EllipsizeMode::End);
                row.append(&title);
                let details = gtk::Button::with_label("Details");
                let it = item.clone();
                let dw = dialog_w.clone();
                details.connect_clicked(move |_| {
                    if let Some(d) = dw.upgrade() {
                        d.close();
                    }
                    crate::library::show_detail(it.clone());
                });
                let play = gtk::Button::with_label("Play");
                play.add_css_class("suggested-action");
                let it = item.clone();
                let dw = dialog_w.clone();
                play.connect_clicked(move |_| {
                    if let Some(d) = dw.upgrade() {
                        d.close();
                    }
                    crate::library::play_item(&it, false);
                });
                row.append(&details);
                row.append(&play);
                results_box.append(&row);
            }
            if picks.len() > 1 {
                let queue_all = gtk::Button::with_label("Queue all 3 as double/triple feature");
                let dw = dialog_w.clone();
                queue_all.connect_clicked(move |_| {
                    if let Some(d) = dw.upgrade() {
                        d.close();
                    }
                    crate::playlists::play_items(picks.clone());
                });
                results_box.append(&queue_all);
            }
        }
    };

    populate();
    roll_btn.connect_clicked(move |_| populate());
    dialog.present();
}

// ---------- Upcoming Calendar ----------

#[derive(Clone)]
pub struct UpcomingEntry {
    pub date: String,
    pub title: String,
    pub subtitle: String,
    pub item: MediaItem,
}

pub fn upcoming_entries(items: &[MediaItem]) -> Vec<UpcomingEntry> {
    let mut entries = Vec::new();
    for item in items.iter().filter(|i| i.kind == MediaKind::Series) {
        if let Some(date) = &item.metadata.next_air_date
            && !date.is_empty()
        {
            entries.push(UpcomingEntry {
                date: date.clone(),
                title: item.title.clone(),
                subtitle: "Next episode airing".into(),
                item: item.clone(),
            });
        }
    }
    entries.sort_by(|a, b| a.date.cmp(&b.date));
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, kind: MediaKind, title: &str, year: Option<u32>, watched: bool) -> MediaItem {
        MediaItem {
            id: ItemId { server: ServerId { provider: ProviderKind::Plex, id: "s1".into() }, id: id.into() },
            library_id: "1".into(),
            kind,
            title: title.into(),
            summary: String::new(),
            year,
            external_ids: ExternalIds::default(),
            parent: None,
            series: None,
            season_number: None,
            episode_number: None,
            duration_ms: Some(6_000_000),
            added_at: None,
            poster: None,
            backdrop: None,
            versions: vec![],
            watch: WatchState { watched, ..Default::default() },
            tv: TvContext::default(),
            metadata: Metadata::default(),
        }
    }

    #[test]
    fn my_list_follows_the_library_and_keeps_what_it_lacks() {
        let saved = vec![sample("1", MediaKind::Movie, "Old name", None, false), sample("2", MediaKind::Movie, "Offline", None, false)];
        let live = vec![sample("1", MediaKind::Movie, "New name", Some(2020), true)];
        let shown = freshen(saved, live);
        assert_eq!(shown.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["New name", "Offline"]);
        assert!(shown[0].watch.watched);
    }
    #[test]
    fn generates_franchise_and_stats() {
        let mut m1 = sample("1", MediaKind::Movie, "Dune", Some(2021), true);
        m1.metadata.collection = Some("Dune Collection".into());
        m1.metadata.genres = vec!["Sci-Fi".into()];
        let mut m2 = sample("2", MediaKind::Movie, "Dune: Part Two", Some(2024), false);
        m2.metadata.collection = Some("Dune Collection".into());
        m2.metadata.genres = vec!["Sci-Fi".into()];
        let cols = generate_collections(&[m1, m2], &prefs::Prefs::default());
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0].0.title, "Dune");
        assert_eq!(cols[0].1.len(), 2);
    }

    #[test]
    fn generates_title_franchises_and_individual_holidays_strictly() {
        let p = prefs::Prefs {
            auto_collections_directors: false,
            auto_collections_quality: false,
            auto_collections_decades: false,
            ..Default::default()
        };

        let mut sw1 = sample("sw1", MediaKind::Movie, "Star Wars: Episode IV - A New Hope", Some(1977), false);
        let sw2 = sample("sw2", MediaKind::Movie, "Rogue One: A Star Wars Story", Some(2016), false);
        sw1.metadata.genres = vec!["Sci-Fi".into()];

        let alien1 = sample("a1", MediaKind::Movie, "Alien", Some(1979), false);
        let alien2 = sample("a2", MediaKind::Movie, "Aliens", Some(1986), false);
        let non_alien = sample("a3", MediaKind::Movie, "Alien Hunter", Some(2003), false);

        let hr1 = sample("h1", MediaKind::Movie, "Hellraiser", Some(1987), false);
        let hr2 = sample("h2", MediaKind::Movie, "Hellraiser: Bloodline", Some(1996), false);
        let hr3 = sample("h3", MediaKind::Movie, "Hellraiser III: Hell on Earth", Some(1992), false);

        let xmas1 = sample("c1", MediaKind::Movie, "Elf", Some(2003), false);
        let xmas2 = sample("c2", MediaKind::Movie, "The Polar Express", Some(2004), false);
        let not_elf = sample("c3", MediaKind::Movie, "Self/less", Some(2015), false);
        let mut family_only = sample("c4", MediaKind::Movie, "Some Random Family Movie", Some(2012), false);
        family_only.metadata.genres = vec!["Family".into()];

        let hal1 = sample("hl1", MediaKind::Movie, "Hocus Pocus", Some(1993), false);
        let hal2 = sample("hl2", MediaKind::Movie, "Beetlejuice", Some(1988), false);

        let cols = generate_collections(
            &[sw1, sw2, alien1, alien2, non_alien, hr1, hr2, hr3, xmas1, xmas2, not_elf, family_only, hal1, hal2],
            &p,
        );
        let names: Vec<&str> = cols.iter().map(|(c, _)| c.title.as_str()).collect();
        assert!(names.contains(&"Star Wars"), "missing Star Wars: {names:?}");
        assert!(names.contains(&"Alien"), "missing Alien: {names:?}");
        assert!(names.contains(&"Hellraiser"), "missing Hellraiser: {names:?}");
        assert!(names.contains(&"Christmas"), "missing Christmas: {names:?}");
        assert!(names.contains(&"Halloween"), "missing Halloween: {names:?}");
        assert!(!names.contains(&"Holiday Season"), "should not emit Holiday Season: {names:?}");

        let (_, alien_members) = cols.iter().find(|(c, _)| c.title == "Alien").unwrap();
        assert_eq!(alien_members.len(), 2);
        let (_, xmas_members) = cols.iter().find(|(c, _)| c.title == "Christmas").unwrap();
        assert_eq!(xmas_members.len(), 2);

        let cats = collection_categories(&p);
        assert!(cats.iter().any(|(k, v)| k == "cat:franchises" && v == "Franchises"));
        assert!(cats.iter().any(|(k, v)| k == "cat:holidays" && v == "Holidays"));
        let sw_col = cols.iter().find(|(c, _)| c.title == "Star Wars").unwrap().0.clone();
        let xmas_col = cols.iter().find(|(c, _)| c.title == "Christmas").unwrap().0.clone();
        assert!(matches_collection_category(&sw_col, "cat:franchises"));
        assert!(!matches_collection_category(&sw_col, "cat:holidays"));
        assert!(matches_collection_category(&xmas_col, "cat:holidays"));
    }
}
