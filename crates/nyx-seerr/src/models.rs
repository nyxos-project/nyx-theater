use nyx_media_model::{ItemId, MediaItem, MediaKind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeerrAuthMode {
    Plex,
    Jellyfin,
    Local,
    ApiKey,
}

impl SeerrAuthMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Plex => "Plex account",
            Self::Jellyfin => "Jellyfin account",
            Self::Local => "Seerr account",
            Self::ApiKey => "API key",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SeerrMediaStatus {
    #[default]
    Unknown = 1,
    Pending = 2,
    Processing = 3,
    PartiallyAvailable = 4,
    Available = 5,
    Deleted = 6,
}

impl SeerrMediaStatus {
    pub fn from_code(code: i64) -> Self {
        match code {
            2 => Self::Pending,
            3 => Self::Processing,
            4 => Self::PartiallyAvailable,
            5 => Self::Available,
            6 => Self::Deleted,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SeerrRequestStatus {
    #[default]
    Pending = 1,
    Approved = 2,
    Declined = 3,
    Failed = 4,
    Completed = 5,
}

impl SeerrRequestStatus {
    pub fn from_code(code: i64) -> Self {
        match code {
            2 => Self::Approved,
            3 => Self::Declined,
            4 => Self::Failed,
            5 => Self::Completed,
            _ => Self::Pending,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending Approval",
            Self::Approved => "Approved",
            Self::Declined => "Declined",
            Self::Failed => "Failed",
            Self::Completed => "Available",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeerrSeasonInfo {
    pub season_number: u32,
    pub name: String,
    pub episode_count: u32,
    pub air_date: Option<String>,
    pub poster_path: Option<String>,
    pub media_status: SeerrMediaStatus,
    pub request_status: Option<SeerrRequestStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeerrRequest {
    pub id: u64,
    pub media_kind: MediaKind,
    pub tmdb_id: u64,
    pub tvdb_id: Option<u64>,
    pub title: String,
    pub year: Option<u32>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub status: SeerrRequestStatus,
    pub media_status: SeerrMediaStatus,
    pub seasons: Vec<u32>,
    pub requested_by: Option<String>,
    pub created_at: Option<String>,
    pub is_4k: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeerrMediaInfo {
    pub id: Option<u64>,
    pub tmdb_id: u64,
    pub tvdb_id: Option<u64>,
    pub status: SeerrMediaStatus,
    pub requests: Vec<SeerrRequest>,
    pub season_statuses: HashMap<u32, SeerrMediaStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeerrGenre {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeerrStatusResult {
    pub version: String,
    pub commit_tag: Option<String>,
    pub update_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeerrUser {
    pub id: u64,
    pub display_name: String,
    pub email: Option<String>,
    pub plex_username: Option<String>,
    pub permissions: u64,
    pub avatar: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SeerrDetailBundle {
    pub item: MediaItem,
    pub media_info: Option<SeerrMediaInfo>,
    pub seasons: Vec<SeerrSeasonInfo>,
    pub recommendations: Vec<MediaItem>,
}

#[derive(Debug, Clone, Default)]
pub struct SeerrSearchResults {
    pub movies: Vec<MediaItem>,
    pub shows: Vec<MediaItem>,
    pub media_info: HashMap<ItemId, SeerrMediaInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeerrError {
    Unavailable(String),
    AuthExpired(String),
    PermissionDenied(String),
    DuplicateRequest(String),
    BadRequest(String),
    NotFound(String),
}

impl std::fmt::Display for SeerrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(msg)
            | Self::AuthExpired(msg)
            | Self::PermissionDenied(msg)
            | Self::DuplicateRequest(msg)
            | Self::BadRequest(msg)
            | Self::NotFound(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for SeerrError {}
