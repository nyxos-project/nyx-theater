//! Cross-provider availability resolution between Plex, Jellyfin, and Seerr.
use crate::catalog;
use nyx_media_model::{
    MediaItem, MediaKind, ProviderKind,
    index::{normalize_imdb_id, normalize_numeric_id},
};
use nyx_seerr::{SeerrMediaInfo, SeerrMediaStatus, SeerrRequestStatus, SeerrSearchResults, SeerrSeasonInfo};

#[derive(Debug, Clone)]
pub enum ActionState {
    Available,
    PendingApproval {
        request_id: Option<u64>,
    },
    ApprovedProcessing {
        request_id: Option<u64>,
        label: String,
    },
    PartiallyAvailable {
        missing_seasons: Vec<SeerrSeasonInfo>,
        pending_request_id: Option<u64>,
    },
    RequestProblem {
        request_id: Option<u64>,
        label: &'static str,
    },
    Requestable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBadge {
    pub label: &'static str,
    pub css_class: &'static str,
}

pub fn normalize_title(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn years_compatible(a: Option<u32>, b: Option<u32>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.abs_diff(y) <= 1,
        _ => true,
    }
}

pub fn find_match<'a, I>(target: &MediaItem, candidates: I) -> Option<&'a MediaItem>
where
    I: IntoIterator<Item = &'a MediaItem>,
{
    let candidates: Vec<&'a MediaItem> = candidates.into_iter().collect();
    if let Some(tid) = normalize_numeric_id(&target.external_ids.tmdb)
        && let Some(m) = candidates
            .iter()
            .copied()
            .find(|c| c.kind == target.kind && normalize_numeric_id(&c.external_ids.tmdb).as_deref() == Some(&tid))
    {
        return Some(m);
    }
    if let Some(tvdb) = normalize_numeric_id(&target.external_ids.tvdb)
        && let Some(m) = candidates
            .iter()
            .copied()
            .find(|c| c.kind == target.kind && normalize_numeric_id(&c.external_ids.tvdb).as_deref() == Some(&tvdb))
    {
        return Some(m);
    }
    if let Some(imdb) = normalize_imdb_id(&target.external_ids.imdb)
        && let Some(m) = candidates
            .iter()
            .copied()
            .find(|c| c.kind == target.kind && normalize_imdb_id(&c.external_ids.imdb).as_deref() == Some(&imdb))
    {
        return Some(m);
    }
    let norm = normalize_title(&target.title);
    candidates.into_iter().find(|c| {
        c.kind == target.kind && normalize_title(&c.title) == norm && years_compatible(target.year, c.year)
    })
}

/// Find all matching playable Plex/Jellyfin copies in the live catalog snapshot.
pub fn find_in_library(target: &MediaItem) -> Vec<MediaItem> {
    if target.id.server.provider != ProviderKind::Seerr {
        return vec![target.clone()];
    }
    if !matches!(target.kind, MediaKind::Movie | MediaKind::Series) {
        return vec![];
    }
    let snap = catalog::snapshot();
    let items = snap.items();
    let Some(matched) = find_match(target, items) else {
        return vec![];
    };
    snap.sources(matched)
        .into_iter()
        .filter(|s| s.id.server.provider != ProviderKind::Seerr)
        .collect()
}

pub fn resolve_action_state(
    library_sources: &[MediaItem],
    seerr_info: Option<&SeerrMediaInfo>,
    seasons: &[SeerrSeasonInfo],
) -> ActionState {
    let missing_seasons: Vec<_> = seasons
        .iter()
        .filter(|s| s.media_status == SeerrMediaStatus::Unknown && s.request_status.is_none())
        .cloned()
        .collect();

    if !library_sources.is_empty() {
        return ActionState::Available;
    }

    let Some(info) = seerr_info else {
        return ActionState::Requestable;
    };

    if let Some(pending) = info.requests.iter().find(|r| r.status == SeerrRequestStatus::Pending)
        && info.status != SeerrMediaStatus::PartiallyAvailable
    {
        return ActionState::PendingApproval { request_id: Some(pending.id) };
    }
    if info.status == SeerrMediaStatus::Pending {
        return ActionState::PendingApproval { request_id: info.requests.first().map(|r| r.id) };
    }

    if let Some(approved) = info.requests.iter().find(|r| r.status == SeerrRequestStatus::Approved)
        && info.status != SeerrMediaStatus::PartiallyAvailable
    {
        return ActionState::ApprovedProcessing { request_id: Some(approved.id), label: "Processing".into() };
    }
    if info.status == SeerrMediaStatus::Processing {
        return ActionState::ApprovedProcessing { request_id: info.requests.first().map(|r| r.id), label: "Processing".into() };
    }

    if info.status == SeerrMediaStatus::PartiallyAvailable {
        let pending_id = info
            .requests
            .iter()
            .find(|r| matches!(r.status, SeerrRequestStatus::Pending | SeerrRequestStatus::Approved))
            .map(|r| r.id);
        return ActionState::PartiallyAvailable { missing_seasons, pending_request_id: pending_id };
    }

    if let Some(problem) = info
        .requests
        .iter()
        .find(|r| matches!(r.status, SeerrRequestStatus::Declined | SeerrRequestStatus::Failed))
    {
        return ActionState::RequestProblem { request_id: Some(problem.id), label: problem.status.label() };
    }

    if info.status == SeerrMediaStatus::Available {
        return ActionState::Requestable;
    }

    ActionState::Requestable
}

pub fn badge_for(item: &MediaItem) -> Option<StatusBadge> {
    if item.id.server.provider != ProviderKind::Seerr {
        return None;
    }
    let sources = find_in_library(item);
    if !sources.is_empty() {
        let has_plex = sources.iter().any(|s| s.id.server.provider == ProviderKind::Plex);
        let has_jf = sources.iter().any(|s| s.id.server.provider == ProviderKind::Jellyfin);
        let label = match (has_plex, has_jf) {
            (true, true) => "In Library",
            (true, false) => "In Plex",
            (false, true) => "In Jellyfin",
            _ => "Available",
        };
        return Some(StatusBadge { label, css_class: "available" });
    }
    let info = crate::seerr::cached_media_info(&item.id)?;
    match info.status {
        SeerrMediaStatus::Available => Some(StatusBadge { label: "Available", css_class: "available" }),
        SeerrMediaStatus::Pending => Some(StatusBadge { label: "Pending", css_class: "pending" }),
        SeerrMediaStatus::Processing => Some(StatusBadge { label: "Processing", css_class: "processing" }),
        SeerrMediaStatus::PartiallyAvailable => Some(StatusBadge { label: "Partial", css_class: "partial" }),
        _ => {
            if let Some(req) = info.requests.first() {
                match req.status {
                    SeerrRequestStatus::Declined => Some(StatusBadge { label: "Declined", css_class: "problem" }),
                    SeerrRequestStatus::Failed => Some(StatusBadge { label: "Failed", css_class: "problem" }),
                    SeerrRequestStatus::Pending => Some(StatusBadge { label: "Pending", css_class: "pending" }),
                    SeerrRequestStatus::Approved => Some(StatusBadge { label: "Processing", css_class: "processing" }),
                    SeerrRequestStatus::Completed => Some(StatusBadge { label: "Available", css_class: "available" }),
                }
            } else {
                None
            }
        }
    }
}

pub fn merge_search_results(library: Vec<MediaItem>, seerr: SeerrSearchResults) -> (Vec<MediaItem>, usize) {
    let mut merged = library;
    let mut seerr_added = 0usize;
    for item in seerr.movies.into_iter().chain(seerr.shows) {
        if find_match(&item, &merged).is_none() {
            merged.push(item);
            seerr_added += 1;
        }
    }
    (merged, seerr_added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyx_media_model::{ExternalIds, ItemId, ServerId, WatchState};

    fn item(provider: ProviderKind, kind: MediaKind, title: &str, year: Option<u32>, tmdb: Option<&str>) -> MediaItem {
        MediaItem {
            id: ItemId { server: ServerId { provider, id: "s".into() }, id: title.into() },
            library_id: "1".into(),
            kind,
            title: title.into(),
            tv: Default::default(),
            metadata: Default::default(),
            summary: String::new(),
            year,
            external_ids: ExternalIds { tmdb: tmdb.map(String::from), imdb: None, tvdb: None },
            parent: None,
            series: None,
            season_number: None,
            episode_number: None,
            duration_ms: None,
            added_at: None,
            poster: None,
            backdrop: None,
            versions: vec![],
            watch: WatchState::default(),
        }
    }

    #[test]
    fn deduplicates_search_results_by_ids_and_title_year() {
        let lib_movie = item(ProviderKind::Plex, MediaKind::Movie, "Dune", Some(2021), Some("438631"));
        let seerr_dup_id = item(ProviderKind::Seerr, MediaKind::Movie, "Dune: Part One", Some(2021), Some("00438631"));
        let seerr_dup_title = item(ProviderKind::Seerr, MediaKind::Movie, "Dune!", Some(2022), None);
        let seerr_new = item(ProviderKind::Seerr, MediaKind::Series, "Severance", Some(2022), Some("95396"));
        let (merged, seerr_added) = merge_search_results(
            vec![lib_movie],
            SeerrSearchResults { movies: vec![seerr_dup_id, seerr_dup_title], shows: vec![seerr_new], ..Default::default() },
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(seerr_added, 1);
        assert_eq!(merged[0].id.server.provider, ProviderKind::Plex);
        assert_eq!(merged[1].title, "Severance");
    }

    #[test]
    fn resolves_action_states_accurately() {
        let plex = item(ProviderKind::Plex, MediaKind::Movie, "Inception", Some(2010), Some("27205"));
        assert!(matches!(resolve_action_state(&[plex], None, &[]), ActionState::Available));
        let info = SeerrMediaInfo {
            id: Some(1),
            tmdb_id: 27205,
            tvdb_id: None,
            status: SeerrMediaStatus::Available,
            requests: vec![],
            season_statuses: Default::default(),
        };
        assert!(matches!(resolve_action_state(&[], Some(&info), &[]), ActionState::Requestable));
    }
}
