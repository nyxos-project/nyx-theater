use crate::models::*;
use nyx_media_model::*;
use serde_json::Value;
use std::collections::HashMap;

fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty() && *s != "null").map(String::from)
}

pub(crate) fn valid_tmdb_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains("..")
        && !path.contains(['?', '#', '\\'])
        && !path.contains("://")
        && !path.chars().any(char::is_control)
}

fn tmdb_path(v: &Value, key: &str) -> Option<String> {
    opt_str(v, key).filter(|p| valid_tmdb_path(p))
}

pub fn status(v: &Value) -> Result<SeerrStatusResult, SeerrError> {
    if !v.is_object() {
        return Err(SeerrError::Unavailable("Invalid status payload".into()));
    }
    Ok(SeerrStatusResult {
        version: opt_str(v, "version").unwrap_or_else(|| "unknown".into()),
        commit_tag: opt_str(v, "commitTag"),
        update_available: v["updateAvailable"].as_bool().unwrap_or(false),
    })
}

pub fn user(v: &Value) -> Result<SeerrUser, SeerrError> {
    if !v.is_object() {
        return Err(SeerrError::Unavailable("Invalid user payload".into()));
    }
    let id = v["id"].as_u64().ok_or_else(|| SeerrError::AuthExpired("No authenticated Seerr user".into()))?;
    let display_name = opt_str(v, "displayName")
        .or_else(|| opt_str(v, "plexUsername"))
        .or_else(|| opt_str(v, "jellyfinUsername"))
        .or_else(|| opt_str(v, "username"))
        .or_else(|| opt_str(v, "email"))
        .unwrap_or_else(|| "Seerr User".into());
    Ok(SeerrUser {
        id,
        display_name,
        email: opt_str(v, "email"),
        plex_username: opt_str(v, "plexUsername"),
        permissions: v["permissions"].as_u64().unwrap_or(0),
        avatar: opt_str(v, "avatar"),
    })
}

pub fn genres(v: &Value) -> Vec<SeerrGenre> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let id = g["id"].as_u64().filter(|&n| n > 0)?;
            let name = opt_str(g, "name")?;
            Some(SeerrGenre { id, name })
        })
        .collect()
}

pub fn discover_items(
    v: &Value,
    server: &ServerId,
    forced_kind: Option<MediaKind>,
    genre_map: &HashMap<u64, String>,
) -> (Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>) {
    let mut items = Vec::new();
    let mut info_map = HashMap::new();
    for r in v["results"].as_array().into_iter().flatten() {
        if forced_kind.is_none()
            && let Some(mt) = opt_str(r, "mediaType")
            && mt != "movie"
            && mt != "tv"
        {
            continue;
        }
        let Some(item) = summary_item(r, server, forced_kind, genre_map) else { continue };
        let tmdb_id = item.external_ids.tmdb.as_deref().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        if let Some(info) = media_info(&r["mediaInfo"], tmdb_id, None) {
            info_map.insert(item.id.clone(), info);
        }
        items.push(item);
    }
    (items, info_map)
}

pub fn search_results(v: &Value, server: &ServerId, genre_map: &HashMap<u64, String>) -> SeerrSearchResults {
    let mut out = SeerrSearchResults::default();
    for r in v["results"].as_array().into_iter().flatten() {
        let Some(mt) = opt_str(r, "mediaType") else { continue };
        if mt != "movie" && mt != "tv" {
            continue;
        }
        let Some(item) = summary_item(r, server, None, genre_map) else { continue };
        let tmdb_id = item.external_ids.tmdb.as_deref().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        if let Some(info) = media_info(&r["mediaInfo"], tmdb_id, None) {
            out.media_info.insert(item.id.clone(), info);
        }
        match item.kind {
            MediaKind::Movie => out.movies.push(item),
            MediaKind::Series => out.shows.push(item),
            _ => {}
        }
    }
    out
}

pub fn summary_item(
    r: &Value,
    server: &ServerId,
    forced_kind: Option<MediaKind>,
    genre_map: &HashMap<u64, String>,
) -> Option<MediaItem> {
    let tmdb_id = r["id"].as_u64().filter(|&n| n > 0)?;
    let kind = forced_kind.unwrap_or_else(|| match opt_str(r, "mediaType").as_deref() {
        Some("movie") => MediaKind::Movie,
        Some("tv") => MediaKind::Series,
        _ => {
            if r.get("firstAirDate").is_some_and(|v| !v.is_null()) || r.get("name").is_some_and(|v| !v.is_null()) {
                MediaKind::Series
            } else {
                MediaKind::Movie
            }
        }
    });
    let title = if kind == MediaKind::Series {
        opt_str(r, "name")
            .or_else(|| opt_str(r, "originalName"))
            .or_else(|| opt_str(r, "title"))
            .unwrap_or_else(|| "Untitled".into())
    } else {
        opt_str(r, "title")
            .or_else(|| opt_str(r, "originalTitle"))
            .or_else(|| opt_str(r, "name"))
            .unwrap_or_else(|| "Untitled".into())
    };
    let date_str = if kind == MediaKind::Series { opt_str(r, "firstAirDate") } else { opt_str(r, "releaseDate") };
    let year = date_str.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse::<u32>().ok());
    let genres: Vec<String> = r["genreIds"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|id| id.as_u64().and_then(|n| genre_map.get(&n).cloned())).collect())
        .unwrap_or_else(|| r["genres"].as_array().into_iter().flatten().filter_map(|g| opt_str(g, "name")).collect());

    let mut ratings = Vec::new();
    if let Some(vote) = r["voteAverage"].as_f64().filter(|v| v.is_finite() && *v > 0.0 && *v <= 10.0) {
        ratings.push(Rating {
            source: "tmdb".into(),
            value: (vote * 100.0).round() as u32,
            scale: 1000,
            votes: r["voteCount"].as_u64().filter(|&n| n > 0),
            url: Some(format!("https://www.themoviedb.org/{}/{tmdb_id}", if kind == MediaKind::Series { "tv" } else { "movie" })),
            fetched_at: 0,
        });
    }

    let prefix = if kind == MediaKind::Series { "tv" } else { "movie" };
    Some(MediaItem {
        id: ItemId { server: server.clone(), id: format!("{prefix}:{tmdb_id}") },
        library_id: "seerr".into(),
        kind,
        title,
        tv: TvContext::default(),
        metadata: Metadata {
            genres,
            release_date: date_str,
            ratings,
            original_language: opt_str(r, "originalLanguage"),
            ..Default::default()
        },
        summary: opt_str(r, "overview").unwrap_or_default(),
        year,
        external_ids: ExternalIds { tmdb: Some(tmdb_id.to_string()), imdb: None, tvdb: None },
        parent: None,
        series: None,
        season_number: None,
        episode_number: None,
        duration_ms: None,
        added_at: None,
        poster: tmdb_path(r, "posterPath"),
        backdrop: tmdb_path(r, "backdropPath"),
        versions: Vec::new(),
        watch: WatchState::default(),
    })
}

fn parse_credits(v: &Value) -> Vec<Credit> {
    let mut credits = Vec::new();
    let c = &v["credits"];
    for person in c["cast"].as_array().into_iter().flatten().take(20) {
        if let Some(name) = opt_str(person, "name") {
            credits.push(Credit {
                name,
                role: opt_str(person, "character").unwrap_or_else(|| "Cast".into()),
                department: "Cast".into(),
                tmdb_id: person["id"].as_u64(),
                photo: tmdb_path(person, "profilePath"),
            });
        }
    }
    for person in c["crew"].as_array().into_iter().flatten() {
        let job = opt_str(person, "job").unwrap_or_default();
        let department = match job.as_str() {
            "Director" => "Directing",
            "Writer" | "Screenplay" | "Story" => "Writing",
            "Producer" | "Executive Producer" => "Production",
            _ => continue,
        };
        if let Some(name) = opt_str(person, "name") {
            credits.push(Credit {
                name,
                role: job,
                department: department.into(),
                tmdb_id: person["id"].as_u64(),
                photo: tmdb_path(person, "profilePath"),
            });
        }
    }
    credits
}

fn parse_trailers(v: &Value) -> Vec<String> {
    v["relatedVideos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|vid| opt_str(vid, "site").is_some_and(|s| s.eq_ignore_ascii_case("YouTube")))
        .filter(|vid| matches!(opt_str(vid, "type").as_deref(), Some("Trailer" | "Teaser") | None))
        .filter_map(|vid| opt_str(vid, "url").or_else(|| opt_str(vid, "key").map(|k| format!("https://www.youtube.com/watch?v={k}"))))
        .filter(|u| u.starts_with("https://"))
        .take(4)
        .collect()
}

pub fn movie_details(v: &Value, server: &ServerId) -> Option<SeerrDetailBundle> {
    if !v.is_object() {
        return None;
    }
    let tmdb_id = v["id"].as_u64().filter(|&n| n > 0)?;
    let mut item = summary_item(v, server, Some(MediaKind::Movie), &HashMap::new())?;
    let runtime_min = v["runtime"].as_u64().filter(|&m| m > 0);
    item.duration_ms = runtime_min.map(|m| m * 60_000);
    item.external_ids.imdb = opt_str(v, "imdbId").or_else(|| opt_str(&v["externalIds"], "imdbId"));
    item.metadata.tagline = opt_str(v, "tagline").unwrap_or_default();
    item.metadata.status = opt_str(v, "status");
    item.metadata.studios = v["productionCompanies"].as_array().into_iter().flatten().filter_map(|c| opt_str(c, "name")).collect();
    item.metadata.countries = v["productionCountries"].as_array().into_iter().flatten().filter_map(|c| opt_str(c, "name")).collect();
    item.metadata.credits = parse_credits(v);
    item.metadata.trailers = parse_trailers(v);

    let recommendations: Vec<MediaItem> = v["recommendations"]["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| summary_item(r, server, Some(MediaKind::Movie), &HashMap::new()))
        .take(20)
        .collect();
    item.metadata.recommendations = recommendations
        .iter()
        .filter_map(|r| {
            Some(RelatedTitle {
                tmdb_id: r.external_ids.tmdb.as_deref()?.parse().ok()?,
                title: r.title.clone(),
                year: r.year,
                series: false,
                character: String::new(),
            })
        })
        .collect();

    let info = media_info(&v["mediaInfo"], tmdb_id, None);
    Some(SeerrDetailBundle { item, media_info: info, seasons: Vec::new(), recommendations })
}

pub fn tv_details(v: &Value, server: &ServerId) -> Option<SeerrDetailBundle> {
    if !v.is_object() {
        return None;
    }
    let tmdb_id = v["id"].as_u64().filter(|&n| n > 0)?;
    let mut item = summary_item(v, server, Some(MediaKind::Series), &HashMap::new())?;
    let ext = &v["externalIds"];
    let tvdb_id = ext["tvdbId"].as_u64().filter(|&n| n > 0);
    item.external_ids.tvdb = tvdb_id.map(|n| n.to_string());
    item.external_ids.imdb = opt_str(ext, "imdbId");

    let info = media_info(&v["mediaInfo"], tmdb_id, tvdb_id);
    let mut request_by_season: HashMap<u32, SeerrRequestStatus> = HashMap::new();
    if let Some(info) = &info {
        for req in &info.requests {
            for &s in &req.seasons {
                request_by_season.insert(s, req.status);
            }
        }
    }

    let seasons: Vec<SeerrSeasonInfo> = v["seasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let num = s["seasonNumber"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0)?;
            let media_status = info.as_ref().and_then(|i| i.season_statuses.get(&num).copied()).unwrap_or(SeerrMediaStatus::Unknown);
            Some(SeerrSeasonInfo {
                season_number: num,
                name: opt_str(s, "name").unwrap_or_else(|| format!("Season {num}")),
                episode_count: s["episodeCount"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
                air_date: opt_str(s, "airDate"),
                poster_path: tmdb_path(s, "posterPath"),
                media_status,
                request_status: request_by_season.get(&num).copied(),
            })
        })
        .collect();

    let season_count =
        (!seasons.is_empty()).then_some(seasons.len() as u32).or_else(|| v["numberOfSeasons"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0));
    item.metadata.tagline = opt_str(v, "tagline").unwrap_or_default();
    item.metadata.status = opt_str(v, "status");
    item.metadata.season_count = season_count;
    item.metadata.episode_count = v["numberOfEpisodes"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0);
    item.metadata.networks = v["networks"].as_array().into_iter().flatten().filter_map(|n| opt_str(n, "name")).collect();
    item.metadata.studios = item.metadata.networks.clone();
    item.metadata.credits = parse_credits(v);
    item.metadata.trailers = parse_trailers(v);

    let recommendations: Vec<MediaItem> = v["recommendations"]["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| summary_item(r, server, Some(MediaKind::Series), &HashMap::new()))
        .take(20)
        .collect();
    item.metadata.recommendations = recommendations
        .iter()
        .filter_map(|r| {
            Some(RelatedTitle {
                tmdb_id: r.external_ids.tmdb.as_deref()?.parse().ok()?,
                title: r.title.clone(),
                year: r.year,
                series: true,
                character: String::new(),
            })
        })
        .collect();

    Some(SeerrDetailBundle { item, media_info: info, seasons, recommendations })
}

pub fn media_info(v: &Value, fallback_tmdb_id: u64, fallback_tvdb_id: Option<u64>) -> Option<SeerrMediaInfo> {
    if !v.is_object() {
        return None;
    }
    let tmdb_id = v["tmdbId"].as_u64().filter(|&n| n > 0).unwrap_or(fallback_tmdb_id);
    let tvdb_id = v["tvdbId"].as_u64().filter(|&n| n > 0).or(fallback_tvdb_id);
    let status = SeerrMediaStatus::from_code(v["status"].as_i64().unwrap_or(1));
    let mut season_statuses = HashMap::new();
    for s in v["seasons"].as_array().into_iter().flatten() {
        if let Some(num) = s["seasonNumber"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0) {
            season_statuses.insert(num, SeerrMediaStatus::from_code(s["status"].as_i64().unwrap_or(1)));
        }
    }
    let requests = v["requests"].as_array().into_iter().flatten().filter_map(request).collect();
    Some(SeerrMediaInfo { id: v["id"].as_u64().filter(|&n| n > 0), tmdb_id, tvdb_id, status, requests, season_statuses })
}

pub fn requests(v: &Value) -> Vec<SeerrRequest> {
    v["results"].as_array().into_iter().flatten().filter_map(request).collect()
}

pub fn request(v: &Value) -> Option<SeerrRequest> {
    if !v.is_object() {
        return None;
    }
    let id = v["id"].as_u64().filter(|&n| n > 0)?;
    let kind = match opt_str(v, "type").or_else(|| opt_str(&v["media"], "mediaType")).as_deref() {
        Some("tv") => MediaKind::Series,
        _ => MediaKind::Movie,
    };
    let media = &v["media"];
    let tmdb_id = media["tmdbId"].as_u64().filter(|&n| n > 0).or_else(|| v["tmdbId"].as_u64().filter(|&n| n > 0)).unwrap_or(0);
    let tvdb_id = media["tvdbId"].as_u64().filter(|&n| n > 0);
    let status = SeerrRequestStatus::from_code(v["status"].as_i64().unwrap_or(1));
    let media_status = SeerrMediaStatus::from_code(media["status"].as_i64().unwrap_or(1));
    let seasons = v["seasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["seasonNumber"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0))
        .collect();
    let title = opt_str(media, "title")
        .or_else(|| opt_str(media, "name"))
        .unwrap_or_else(|| if kind == MediaKind::Series { format!("TV Show #{tmdb_id}") } else { format!("Movie #{tmdb_id}") });
    let year = opt_str(media, "releaseDate")
        .or_else(|| opt_str(media, "firstAirDate"))
        .and_then(|d| d.get(..4).and_then(|y| y.parse::<u32>().ok()));
    let rb = &v["requestedBy"];
    let requested_by = opt_str(rb, "displayName").or_else(|| opt_str(rb, "plexUsername")).or_else(|| opt_str(rb, "username"));
    Some(SeerrRequest {
        id,
        media_kind: kind,
        tmdb_id,
        tvdb_id,
        title,
        year,
        poster_path: tmdb_path(media, "posterPath"),
        backdrop_path: tmdb_path(media, "backdropPath"),
        status,
        media_status,
        seasons,
        requested_by,
        created_at: opt_str(v, "createdAt"),
        is_4k: v["is4k"].as_bool().unwrap_or(false),
    })
}
