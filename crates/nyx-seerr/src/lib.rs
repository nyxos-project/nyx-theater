//! Seerr (Overseerr / Jellyseerr / Seerr) transport and parsers.
//! Credentials (`connect.sid` cookie or scoped API key) are injected only for the configured origin.
pub mod models;
pub mod parser;

pub use models::*;
use nyx_media_model::{ItemId, MediaItem, MediaKind, ProviderKind, Secret, ServerId};
use reqwest::{
    blocking::{Client as Http, Response},
    header::{COOKIE, HeaderMap, HeaderValue},
    redirect,
};
use serde_json::{Value, json};
use std::{collections::HashMap, io::Read, sync::OnceLock, time::Duration};
use url::Url;

const MAX_BODY: u64 = 8 * 1024 * 1024;

#[derive(Clone)]
pub enum SeerrAuth {
    Cookie(Secret),
    ApiKey(Secret),
}

#[derive(Clone)]
pub struct Client {
    base: Url,
    server: ServerId,
    auth: Option<SeerrAuth>,
}

fn shared_http() -> Result<&'static Http, SeerrError> {
    static HTTP: OnceLock<Http> = OnceLock::new();
    if let Some(c) = HTTP.get() {
        return Ok(c);
    }
    let client = Http::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .redirect(redirect::Policy::none())
        .build()
        .map_err(|e| SeerrError::Unavailable(format!("HTTP client error: {e}")))?;
    Ok(HTTP.get_or_init(|| client))
}

fn probe_http() -> Result<&'static Http, SeerrError> {
    static HTTP: OnceLock<Http> = OnceLock::new();
    if let Some(c) = HTTP.get() {
        return Ok(c);
    }
    let client = Http::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5))
        .redirect(redirect::Policy::none())
        .build()
        .map_err(|e| SeerrError::Unavailable(format!("HTTP probe error: {e}")))?;
    Ok(HTTP.get_or_init(|| client))
}

fn tmdb_http() -> Result<&'static Http, SeerrError> {
    static HTTP: OnceLock<Http> = OnceLock::new();
    if let Some(c) = HTTP.get() {
        return Ok(c);
    }
    let client = Http::builder()
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| SeerrError::Unavailable(format!("TMDB HTTP error: {e}")))?;
    Ok(HTTP.get_or_init(|| client))
}

/// Normalize user-supplied Seerr URLs (LAN IPs, HTTPS, Tailscale hostnames/IPs).
pub fn normalize_server_url(raw: &str) -> Result<Url, SeerrError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(SeerrError::BadRequest("Enter a valid Seerr URL (e.g. http://192.168.1.20:5055)".into()));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let is_local = lower.starts_with("192.168.")
            || lower.starts_with("10.")
            || lower.starts_with("100.")
            || lower.starts_with("127.")
            || lower.starts_with("localhost")
            || lower.contains(".local")
            || lower.contains(":5055");
        if is_local { format!("http://{trimmed}") } else { format!("https://{trimmed}") }
    };
    let mut url = Url::parse(&with_scheme).map_err(|_| SeerrError::BadRequest("Enter a valid Seerr URL".into()))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(SeerrError::BadRequest("Use an HTTP or HTTPS Seerr URL without embedded credentials or queries".into()));
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}

fn extract_message(raw: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(raw).ok()?;
    v["message"].as_str().or_else(|| v["error"].as_str()).map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn extract_sid_cookie(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(reqwest::header::SET_COOKIE) {
        if let Ok(s) = val.to_str() {
            let first = s.split(';').next().unwrap_or("").trim();
            if first.starts_with("connect.sid=") {
                return Some(first.to_owned());
            }
        }
    }
    None
}

fn read_response(resp: std::result::Result<Response, reqwest::Error>) -> Result<(Value, Option<String>), SeerrError> {
    let resp = resp.map_err(|e| SeerrError::Unavailable(format!("Cannot reach Seerr server: {e}")))?;
    let status = resp.status().as_u16();
    let cookie = extract_sid_cookie(resp.headers());
    let mut bytes = Vec::new();
    resp.take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| SeerrError::Unavailable(format!("Failed reading Seerr response: {e}")))?;
    if bytes.len() as u64 > MAX_BODY {
        return Err(SeerrError::Unavailable("Seerr response exceeded size limit".into()));
    }
    match status {
        200..=299 => {
            if bytes.iter().all(|b| b.is_ascii_whitespace()) {
                return Ok((json!({}), cookie));
            }
            let parsed: Value = serde_json::from_slice(&bytes)
                .map_err(|_| SeerrError::Unavailable("Unexpected response from Seerr".into()))?;
            Ok((parsed, cookie))
        }
        401 => Err(SeerrError::AuthExpired(extract_message(&bytes).unwrap_or_else(|| "Invalid or expired Seerr session".into()))),
        403 => Err(SeerrError::PermissionDenied(extract_message(&bytes).unwrap_or_else(|| "Insufficient Seerr permissions".into()))),
        409 => Err(SeerrError::DuplicateRequest(extract_message(&bytes).unwrap_or_else(|| "Request already exists".into()))),
        400 => Err(SeerrError::BadRequest(extract_message(&bytes).unwrap_or_else(|| "Invalid request".into()))),
        404 => Err(SeerrError::NotFound(extract_message(&bytes).unwrap_or_else(|| "Title not found on Seerr".into()))),
        _ => Err(SeerrError::Unavailable(extract_message(&bytes).unwrap_or_else(|| format!("Seerr returned HTTP {status}")))),
    }
}

impl Client {
    pub fn unauthenticated(raw_url: &str) -> Result<Self, SeerrError> {
        let base = normalize_server_url(raw_url)?;
        let server = ServerId { provider: ProviderKind::Seerr, id: "default".into() };
        Ok(Self { base, server, auth: None })
    }

    pub fn new(raw_url: &str, auth: SeerrAuth) -> Result<Self, SeerrError> {
        let base = normalize_server_url(raw_url)?;
        let server = ServerId { provider: ProviderKind::Seerr, id: "default".into() };
        Ok(Self { base, server, auth: Some(auth) })
    }

    pub fn address(&self) -> String {
        self.base.to_string().trim_end_matches('/').to_owned()
    }

    pub fn server_id(&self) -> &ServerId {
        &self.server
    }

    fn api_url(&self, path: &str, query: &[(&str, String)]) -> Result<Url, SeerrError> {
        let clean = path.trim_start_matches('/');
        let mut u = self.base.join(&format!("api/v1/{clean}")).map_err(|_| SeerrError::BadRequest("Invalid Seerr API path".into()))?;
        if u.origin() != self.base.origin() {
            return Err(SeerrError::BadRequest("Cross-origin redirect rejected".into()));
        }
        if !query.is_empty() {
            let mut pairs = u.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        Ok(u)
    }

    fn headers(&self, target: &Url, include_auth: bool) -> Result<HeaderMap, SeerrError> {
        let mut h = HeaderMap::new();
        h.insert("Accept", HeaderValue::from_static("application/json"));
        if include_auth && target.origin() == self.base.origin() && let Some(auth) = &self.auth {
            match auth {
                SeerrAuth::Cookie(secret) => {
                    let mut v = HeaderValue::from_str(secret.expose())
                        .map_err(|_| SeerrError::AuthExpired("Invalid session cookie".into()))?;
                    v.set_sensitive(true);
                    h.insert(COOKIE, v);
                }
                SeerrAuth::ApiKey(secret) => {
                    let mut v = HeaderValue::from_str(secret.expose())
                        .map_err(|_| SeerrError::AuthExpired("Invalid API key".into()))?;
                    v.set_sensitive(true);
                    h.insert("X-Api-Key", v);
                }
            }
        }
        Ok(h)
    }

    fn get(&self, path: &str, query: &[(&str, String)], auth: bool, probe: bool) -> Result<Value, SeerrError> {
        let url = self.api_url(path, query)?;
        let h = self.headers(&url, auth)?;
        let http = if probe { probe_http()? } else { shared_http()? };
        Ok(read_response(http.get(url).headers(h).send())?.0)
    }

    fn post(&self, path: &str, body: &Value, auth: bool) -> Result<(Value, Option<String>), SeerrError> {
        let url = self.api_url(path, &[])?;
        let h = self.headers(&url, auth)?;
        read_response(shared_http()?.post(url).headers(h).json(body).send())
    }

    fn delete(&self, path: &str) -> Result<(), SeerrError> {
        let url = self.api_url(path, &[])?;
        let h = self.headers(&url, true)?;
        read_response(shared_http()?.delete(url).headers(h).send())?;
        Ok(())
    }

    pub fn test_connection(raw_url: &str) -> Result<SeerrStatusResult, SeerrError> {
        Self::unauthenticated(raw_url)?.status()
    }

    pub fn status(&self) -> Result<SeerrStatusResult, SeerrError> {
        parser::status(&self.get("status", &[], false, true)?)
    }

    pub fn auth_plex(raw_url: &str, plex_token: &Secret) -> Result<(Self, SeerrUser, Secret, SeerrStatusResult), SeerrError> {
        let unauth = Self::unauthenticated(raw_url)?;
        let st = unauth.status()?;
        let (json, cookie) = unauth.post("auth/plex", &json!({ "authToken": plex_token.expose() }), false)?;
        let sid = cookie.ok_or_else(|| SeerrError::Unavailable("Seerr did not return a session cookie".into()))?;
        let secret = Secret::new(sid).map_err(|e| SeerrError::Unavailable(e.to_string()))?;
        let user = parser::user(&json)?;
        let client = Self::new(raw_url, SeerrAuth::Cookie(secret.clone()))?;
        Ok((client, user, secret, st))
    }

    pub fn auth_local(raw_url: &str, email: &str, password: &str) -> Result<(Self, SeerrUser, Secret, SeerrStatusResult), SeerrError> {
        let unauth = Self::unauthenticated(raw_url)?;
        let st = unauth.status()?;
        let (json, cookie) = unauth.post("auth/local", &json!({ "email": email.trim(), "password": password }), false)?;
        let sid = cookie.ok_or_else(|| SeerrError::Unavailable("Seerr did not return a session cookie".into()))?;
        let secret = Secret::new(sid).map_err(|e| SeerrError::Unavailable(e.to_string()))?;
        let user = parser::user(&json)?;
        let client = Self::new(raw_url, SeerrAuth::Cookie(secret.clone()))?;
        Ok((client, user, secret, st))
    }

    pub fn auth_jellyfin(raw_url: &str, username: &str, password: &str) -> Result<(Self, SeerrUser, Secret, SeerrStatusResult), SeerrError> {
        let unauth = Self::unauthenticated(raw_url)?;
        let st = unauth.status()?;
        let (json, cookie) =
            unauth.post("auth/jellyfin", &json!({ "username": username.trim(), "password": password }), false)?;
        let sid = cookie.ok_or_else(|| SeerrError::Unavailable("Seerr did not return a session cookie".into()))?;
        let secret = Secret::new(sid).map_err(|e| SeerrError::Unavailable(e.to_string()))?;
        let user = parser::user(&json)?;
        let client = Self::new(raw_url, SeerrAuth::Cookie(secret.clone()))?;
        Ok((client, user, secret, st))
    }

    pub fn auth_api_key(raw_url: &str, api_key: &str) -> Result<(Self, SeerrUser, Secret, SeerrStatusResult), SeerrError> {
        let key = api_key.trim();
        if key.is_empty() {
            return Err(SeerrError::BadRequest("API key cannot be empty".into()));
        }
        let secret = Secret::new(key.to_owned()).map_err(|e| SeerrError::BadRequest(e.to_string()))?;
        let client = Self::new(raw_url, SeerrAuth::ApiKey(secret.clone()))?;
        let st = client.status()?;
        let user = client.me()?;
        Ok((client, user, secret, st))
    }

    pub fn me(&self) -> Result<SeerrUser, SeerrError> {
        parser::user(&self.get("auth/me", &[], true, false)?)
    }

    pub fn logout(&self) {
        let _ = self.post("auth/logout", &json!({}), true);
    }

    pub fn movie_genres(&self) -> Result<Vec<SeerrGenre>, SeerrError> {
        Ok(parser::genres(&self.get("genres/movie", &[], true, false)?))
    }

    pub fn tv_genres(&self) -> Result<Vec<SeerrGenre>, SeerrError> {
        Ok(parser::genres(&self.get("genres/tv", &[], true, false)?))
    }

    pub fn trending(&self, page: u32, genres: &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError> {
        Ok(parser::discover_items(&self.get("discover/trending", &[("page", page.to_string())], true, false)?, &self.server, None, genres))
    }

    pub fn popular_movies(&self, page: u32, genres: &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError> {
        Ok(parser::discover_items(&self.get("discover/movies", &[("page", page.to_string())], true, false)?, &self.server, Some(MediaKind::Movie), genres))
    }

    pub fn popular_tv(&self, page: u32, genres: &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError> {
        Ok(parser::discover_items(&self.get("discover/tv", &[("page", page.to_string())], true, false)?, &self.server, Some(MediaKind::Series), genres))
    }

    pub fn upcoming_movies(&self, page: u32, genres: &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError> {
        Ok(parser::discover_items(&self.get("discover/movies/upcoming", &[("page", page.to_string())], true, false)?, &self.server, Some(MediaKind::Movie), genres))
    }

    pub fn upcoming_tv(&self, page: u32, genres: &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError> {
        Ok(parser::discover_items(&self.get("discover/tv/upcoming", &[("page", page.to_string())], true, false)?, &self.server, Some(MediaKind::Series), genres))
    }

    pub fn movies_by_genre(&self, genre_id: u64, page: u32, genres: &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError> {
        Ok(parser::discover_items(&self.get(&format!("discover/movies/genre/{genre_id}"), &[("page", page.to_string())], true, false)?, &self.server, Some(MediaKind::Movie), genres))
    }

    pub fn tv_by_genre(&self, genre_id: u64, page: u32, genres: &HashMap<u64, String>) -> Result<(Vec<MediaItem>, HashMap<ItemId, SeerrMediaInfo>), SeerrError> {
        Ok(parser::discover_items(&self.get(&format!("discover/tv/genre/{genre_id}"), &[("page", page.to_string())], true, false)?, &self.server, Some(MediaKind::Series), genres))
    }

    pub fn search(&self, query: &str, page: u32, genres: &HashMap<u64, String>) -> Result<SeerrSearchResults, SeerrError> {
        let v = self.get("search", &[("query", query.to_owned()), ("page", page.to_string())], true, false)?;
        Ok(parser::search_results(&v, &self.server, genres))
    }

    pub fn movie_details(&self, tmdb_id: u64) -> Result<SeerrDetailBundle, SeerrError> {
        let v = self.get(&format!("movie/{tmdb_id}"), &[], true, false)?;
        parser::movie_details(&v, &self.server).ok_or_else(|| SeerrError::NotFound("Movie not found on Seerr".into()))
    }

    pub fn tv_details(&self, tmdb_id: u64) -> Result<SeerrDetailBundle, SeerrError> {
        let v = self.get(&format!("tv/{tmdb_id}"), &[], true, false)?;
        parser::tv_details(&v, &self.server).ok_or_else(|| SeerrError::NotFound("TV show not found on Seerr".into()))
    }

    pub fn requests(&self, take: u32, skip: u32, filter: &str, requested_by: Option<u64>) -> Result<Vec<SeerrRequest>, SeerrError> {
        let mut q = vec![
            ("take", take.to_string()),
            ("skip", skip.to_string()),
            ("filter", filter.to_owned()),
            ("sort", "added".to_owned()),
        ];
        if let Some(id) = requested_by {
            q.push(("requestedBy", id.to_string()));
        }
        Ok(parser::requests(&self.get("request", &q, true, false)?))
    }

    pub fn request_movie(&self, tmdb_id: u64) -> Result<SeerrRequest, SeerrError> {
        let body = json!({
            "mediaType": "movie",
            "mediaId": tmdb_id,
            "is4k": false,
        });
        let (v, _) = self.post("request", &body, true)?;
        parser::request(&v).ok_or_else(|| SeerrError::Unavailable("Unexpected response creating request".into()))
    }

    pub fn request_tv(&self, tmdb_id: u64, seasons: &[u32], tvdb_id: Option<u64>) -> Result<SeerrRequest, SeerrError> {
        if seasons.is_empty() {
            return Err(SeerrError::BadRequest("Select at least one season".into()));
        }
        let mut body = json!({
            "mediaType": "tv",
            "mediaId": tmdb_id,
            "seasons": seasons,
            "is4k": false,
        });
        if let Some(tvdb) = tvdb_id.filter(|&n| n > 0) {
            body["tvdbId"] = json!(tvdb);
        }
        let (v, _) = self.post("request", &body, true)?;
        parser::request(&v).ok_or_else(|| SeerrError::Unavailable("Unexpected response creating TV request".into()))
    }

    pub fn cancel_request(&self, request_id: u64) -> Result<(), SeerrError> {
        self.delete(&format!("request/{request_id}"))
    }

    /// Fetch TMDB artwork directly using an unauthenticated client (never leaks Seerr credentials).
    pub fn artwork(path: &str, width: u32, _height: u32) -> Result<Vec<u8>, SeerrError> {
        if !parser::valid_tmdb_path(path) {
            return Err(SeerrError::BadRequest("Invalid TMDB artwork path".into()));
        }
        let size = if width >= 900 {
            "w1280"
        } else if width >= 400 {
            "w780"
        } else {
            "w500"
        };
        let url = format!("https://image.tmdb.org/t/p/{size}{path}");
        let resp = tmdb_http()?.get(&url).send().map_err(|e| SeerrError::Unavailable(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(SeerrError::NotFound("Artwork not found".into()));
        }
        let mut bytes = Vec::new();
        resp.take(MAX_BODY + 1).read_to_end(&mut bytes).map_err(|e| SeerrError::Unavailable(e.to_string()))?;
        if bytes.len() as u64 > MAX_BODY {
            return Err(SeerrError::Unavailable("Artwork too large".into()));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn normalizes_urls_and_rejects_unsafe_ones() {
        assert_eq!(normalize_server_url("192.168.1.20:5055").unwrap().as_str(), "http://192.168.1.20:5055/");
        assert_eq!(normalize_server_url("seerr.ts.net").unwrap().as_str(), "https://seerr.ts.net/");
        assert_eq!(normalize_server_url("100.64.1.2:5055").unwrap().as_str(), "http://100.64.1.2:5055/");
        assert_eq!(normalize_server_url("https://media.example.com/seerr/").unwrap().as_str(), "https://media.example.com/seerr/");
        assert!(normalize_server_url("").is_err());
        assert!(normalize_server_url("ftp://seerr.example.com").is_err());
        assert!(normalize_server_url("https://user:pass@seerr.example.com").is_err());
    }

    #[test]
    fn validates_tmdb_artwork_paths() {
        assert!(parser::valid_tmdb_path("/abc123.jpg"));
        assert!(!parser::valid_tmdb_path("https://evil.test/a.jpg"));
        assert!(!parser::valid_tmdb_path("//evil.test/a.jpg"));
        assert!(!parser::valid_tmdb_path("/../secret"));
        assert!(!parser::valid_tmdb_path("/a.jpg?token=1"));
    }

    #[test]
    fn auth_discover_search_details_and_request_lifecycle() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            for _ in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut headers_txt = String::new();
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                    headers_txt.push_str(&line);
                }
                let mut body_buf = vec![0u8; content_len];
                if content_len > 0 {
                    std::io::Read::read_exact(&mut reader, &mut body_buf).unwrap();
                }
                let parts: Vec<_> = first.split_whitespace().collect();
                let method = parts[0];
                let path_q = parts[1];
                let (path, _) = path_q.split_once('?').unwrap_or((path_q, ""));
                let (status, extra_hdr, body) = match (method, path) {
                    ("GET", "/api/v1/status") => (200, "", json!({"version": "2.3.0", "updateAvailable": false}).to_string()),
                    ("POST", "/api/v1/auth/plex") => (
                        200,
                        "Set-Cookie: connect.sid=s%3Afixture; Path=/; HttpOnly\r\n",
                        json!({"id": 7, "displayName": "Ken", "permissions": 32}).to_string(),
                    ),
                    ("GET", "/api/v1/discover/trending") => {
                        assert!(headers_txt.contains("connect.sid=s%3Afixture"));
                        (
                            200,
                            "",
                            json!({"results": [
                                {"id": 550, "mediaType": "movie", "title": "Fight Club", "releaseDate": "1999-10-15", "voteAverage": 8.4, "posterPath": "/p.jpg", "mediaInfo": {"status": 5}},
                                {"id": 999, "mediaType": "person", "name": "Brad Pitt"}
                            ]})
                            .to_string(),
                        )
                    }
                    ("GET", "/api/v1/search") => (
                        200,
                        "",
                        json!({"results": [
                            {"id": 1396, "mediaType": "tv", "name": "Breaking Bad", "firstAirDate": "2008-01-20", "posterPath": "/bb.jpg", "mediaInfo": {"status": 4}}
                        ]})
                        .to_string(),
                    ),
                    ("GET", "/api/v1/tv/1396") => (
                        200,
                        "",
                        json!({
                            "id": 1396,
                            "name": "Breaking Bad",
                            "firstAirDate": "2008-01-20",
                            "externalIds": {"tvdbId": 81189, "imdbId": "tt0903747"},
                            "seasons": [{"seasonNumber": 0, "name": "Specials"}, {"seasonNumber": 1, "name": "Season 1", "episodeCount": 7}],
                            "mediaInfo": {"status": 1, "seasons": [{"seasonNumber": 1, "status": 1}], "requests": []},
                            "relatedVideos": [{"site": "YouTube", "type": "Trailer", "key": "HhesaQXLuRY"}]
                        })
                        .to_string(),
                    ),
                    ("POST", "/api/v1/request") => {
                        let req_json: Value = serde_json::from_slice(&body_buf).unwrap();
                        assert_eq!(req_json["is4k"], false);
                        assert_eq!(req_json["mediaType"], "tv");
                        (
                            201,
                            "",
                            json!({"id": 42, "type": "tv", "status": 1, "tmdbId": 1396, "seasons": [{"seasonNumber": 1}], "media": {"status": 2, "tmdbId": 1396}})
                                .to_string(),
                        )
                    }
                    ("DELETE", "/api/v1/request/42") => (204, "", String::new()),
                    ("GET", "/api/v1/request/42") => (404, "", json!({"message": "Not found"}).to_string()),
                    other => panic!("Unexpected request: {other:?}"),
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_hdr}Connection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        let plex_tok = Secret::new("plex-secret".into()).unwrap();
        let (client, user, _cookie, st) = Client::auth_plex(&address, &plex_tok).unwrap();
        assert_eq!(st.version, "2.3.0");
        assert_eq!(user.display_name, "Ken");

        let (trending, info) = client.trending(1, &HashMap::new()).unwrap();
        assert_eq!(trending.len(), 1);
        assert_eq!(trending[0].title, "Fight Club");
        assert_eq!(info[&trending[0].id].status, SeerrMediaStatus::Available);

        let search = client.search("breaking", 1, &HashMap::new()).unwrap();
        assert_eq!(search.shows.len(), 1);
        assert_eq!(search.shows[0].title, "Breaking Bad");

        let tv = client.tv_details(1396).unwrap();
        assert_eq!(tv.seasons.len(), 1);
        assert_eq!(tv.seasons[0].season_number, 1);
        assert_eq!(tv.item.metadata.trailers, vec!["https://www.youtube.com/watch?v=HhesaQXLuRY"]);

        let req = client.request_tv(1396, &[1], Some(81189)).unwrap();
        assert_eq!(req.id, 42);
        assert_eq!(req.status, SeerrRequestStatus::Pending);

        client.cancel_request(42).unwrap();
        assert!(matches!(client.get("request/42", &[], true, false), Err(SeerrError::NotFound(_))));
        handle.join().unwrap();
    }
}
