//! Incremental library sync. A library synced before asks its server only for what
//! changed since (metadata and watch state) and lays that over its snapshot. Removals
//! don't show up as changes, so the server's counts are compared with what the last sync
//! counted plus what's new; any difference, a manual refresh, or a day since the last
//! full sync fetches the whole library again.
use nyx_media_cache::SyncMarks;
use nyx_media_model::{ItemId, MediaItem};
use std::collections::HashMap;

/// The longest a library goes without a full sync.
pub const FULL_EVERY: i64 = 24 * 3600;
/// How far back past the last sync to ask, for server clocks that disagree with ours.
pub const SLACK: i64 = 600;
/// The least time between catalog rebuilds while a sync's batches arrive.
pub const BATCH_REFRESH: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, PartialEq)]
pub enum Plan {
    Full,
    /// Ask for changes after this time (Unix seconds).
    Since(i64),
}

/// How to sync a library with `kinds` counted kinds, given what the last sync left.
pub fn plan(marks: Option<&SyncMarks>, kinds: usize, now: i64, full: bool) -> Plan {
    match marks {
        Some(m)
            if !full
                && m.counts.len() == kinds
                && m.synced_at <= now
                && m.full_at <= now
                && now - m.full_at < FULL_EVERY =>
        {
            Plan::Since(m.synced_at.saturating_sub(SLACK).max(0))
        }
        _ => Plan::Full,
    }
}

/// Keep the last occurrence of each item when multiple change feeds return the same id.
pub fn dedup_changed(items: Vec<MediaItem>) -> Vec<MediaItem> {
    let mut index: HashMap<ItemId, usize> = HashMap::with_capacity(items.len());
    let mut out: Vec<MediaItem> = Vec::with_capacity(items.len());
    for item in items {
        if let Some(&pos) = index.get(&item.id) {
            out[pos] = item;
        } else {
            index.insert(item.id.clone(), out.len());
            out.push(item);
        }
    }
    out
}

/// Nothing was removed if every count grew by exactly the titles added.
pub fn nothing_removed(then: &[u64], now: &[u64], added: &[u64]) -> bool {
    then.len() == now.len()
        && now.len() == added.len()
        && then.iter().zip(added).zip(now).all(|((t, a), n)| t.checked_add(*a) == Some(*n))
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyx_media_model::{MediaKind, ProviderKind, ServerId};

    fn item(id: &str, kind: MediaKind, title: &str) -> MediaItem {
        MediaItem {
            id: ItemId { server: ServerId { provider: ProviderKind::Plex, id: "s".into() }, id: id.into() },
            library_id: "1".into(),
            kind,
            title: title.into(),
            tv: Default::default(),
            metadata: Default::default(),
            summary: String::new(),
            year: None,
            external_ids: Default::default(),
            parent: None,
            series: None,
            season_number: None,
            episode_number: None,
            duration_ms: None,
            added_at: None,
            poster: None,
            backdrop: None,
            versions: vec![],
            watch: Default::default(),
        }
    }

    #[test]
    fn plans_full_syncs_when_needed() {
        let marks = SyncMarks { synced_at: 5_000, full_at: 1_000, counts: vec![3] };
        assert_eq!(plan(Some(&marks), 1, 6_000, false), Plan::Since(5_000 - SLACK));
        assert_eq!(plan(Some(&marks), 1, 6_000, true), Plan::Full);
        assert_eq!(plan(None, 1, 6_000, false), Plan::Full);
        // Another kind count, a clock that went back, or a day since the full sync.
        assert_eq!(plan(Some(&marks), 3, 6_000, false), Plan::Full);
        assert_eq!(plan(Some(&marks), 1, 4_000, false), Plan::Full);
        assert_eq!(plan(Some(&marks), 1, 1_000 + FULL_EVERY, false), Plan::Full);
    }

    #[test]
    fn dedups_changed_items_keeping_last() {
        let changed = vec![
            item("2", MediaKind::Episode, "Pilot"),
            item("3", MediaKind::Episode, "Second"),
            item("3", MediaKind::Episode, "Second, watched"),
        ];
        let deduped = dedup_changed(changed);
        let titles: Vec<_> = deduped.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["Pilot", "Second, watched"]);
        assert!(nothing_removed(&[1, 0, 1], &[1, 0, 2], &[0, 0, 1]));
        assert!(!nothing_removed(&[1, 0, 2], &[1, 0, 2], &[0, 0, 1]));
        assert!(!nothing_removed(&[1], &[1, 0, 2], &[0, 0, 1]));
    }
}
