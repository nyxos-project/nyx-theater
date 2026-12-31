//! Native provider-independent library views built from the shared Media Player cards.
use crate::{artwork, plex, prefs, servers, widgets, window};
use gtk::{gio, glib, prelude::*};
use nyx_media_model::index::edition_key;
use nyx_media_model::{MediaItem, MediaKind, PlaybackMode, PlaybackRequest, ProviderError, ProviderKind};
use nyx_ui::media::{self, Artwork, PosterCard};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};
#[derive(Clone)]
struct GridPage {
    root: gtk::Overlay,
    store: gio::ListStore,
    view: gtk::GridView,
    list: gtk::ListView,
    scroll: gtk::ScrolledWindow,
    list_scroll: gtk::ScrolledWindow,
    stack: gtk::Stack,
    view_toggle: gtk::Button,
    alpha: crate::alpha_rail::AlphaRail,
    jump_top: gtk::Button,
    empty_label: gtk::Label,
    empty_clear: gtk::Button,
    list_key: String,
    scroll_top_pending: Rc<Cell<bool>>,
    /// The search page's episodes, under its movies and shows.
    episodes: gtk::Box,
}

impl GridPage {
    fn active_scroll(&self) -> &gtk::ScrolledWindow {
        if self.stack.visible_child_name().as_deref() == Some("list") {
            &self.list_scroll
        } else {
            &self.scroll
        }
    }
}

struct Ui {
    grids: HashMap<&'static str, GridPage>,
    details: widgets::Page,
    details_stack: gtk::Stack,
    collection_page: gtk::Box,
    watchlist_page: widgets::Page,
    upcoming_page: widgets::Page,
    filter: String,
    sort: String,
    query: String,
    search_scope: String,
    filters: HashMap<&'static str, gtk::DropDown>,
    worker: crate::catalog::Worker,
    generation: u64,
    page: String,
    dirty: bool,
    scheduled: bool,
    requested: bool,
    server_scope: String,
    home_data: crate::catalog::Home,
    home_parts: Vec<gtk::Box>,
    home_scroll: gtk::ScrolledWindow,
    discover_scroll: gtk::ScrolledWindow,
    discover_prompt: gtk::Box,
    discover_chips: gtk::Box,
    discover_seerr_parts: Vec<gtk::Box>,
    discover_mode: String,
    discover_genre: Option<(u64, String)>,
    discover_seerr: Option<crate::seerr::DiscoverFeeds>,
    discover_seerr_key: String,
    discover_parts: Vec<gtk::Box>,
    discover_data: crate::catalog::Home,
    seerr_search: Option<(String, nyx_seerr::SeerrSearchResults)>,
    seerr_search_timer: Option<glib::SourceId>,
    seerr_search_gen: u64,
    /// Progress waiting to go to the catalog worker with the next request.
    watch: Vec<(nyx_media_model::ItemId, nyx_media_model::WatchState)>,
}
/// The details page on screen: its title, the children shown, and the season picked.
type Rendered = (MediaItem, Vec<MediaItem>, Option<u32>);
thread_local! {
    static FILTERS_UPDATING: Cell<bool> = const { Cell::new(false) };
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static DETAIL_GENERATION: Cell<u64> = const { Cell::new(0) };
    static RENDERED: RefCell<Option<Rendered>> = const { RefCell::new(None) };
    static CURRENT: RefCell<Option<MediaItem>> = const { RefCell::new(None) };
    static HISTORY: RefCell<Vec<MediaItem>> = const { RefCell::new(Vec::new()) };
    static TOOLBAR_REFRESH: RefCell<Vec<gtk::Widget>> = const { RefCell::new(Vec::new()) };
    static BULK_MODE: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
    static BULK_SELECTED: RefCell<HashMap<String, std::collections::HashSet<nyx_media_model::ItemId>>> = RefCell::new(HashMap::new());
    static BULK_CARDS: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Widget>>>> = RefCell::new(HashMap::new());
    static BULK_UI: RefCell<HashMap<String, (gtk::Box, gtk::Label, gtk::ToggleButton)>> = RefCell::new(HashMap::new());
}
fn bulk_active_for(page: &str) -> bool {
    matches!(page, "movies" | "tv") && BULK_MODE.with(|m| m.borrow().get(page).copied().unwrap_or(false))
}
fn refresh_bulk_ui(page: &str) {
    let count = BULK_SELECTED.with(|s| s.borrow().get(page).map_or(0, std::collections::HashSet::len));
    let active = bulk_active_for(page);
    BULK_UI.with(|u| {
        if let Some((bar, label, _)) = u.borrow().get(page) {
            bar.set_visible(active);
            label.set_text(&format!("{count} selected"));
        }
    });
}
/// Turning the Select button off does the rest.
fn exit_bulk_mode(page: &str) {
    let toggle = BULK_UI.with(|u| u.borrow().get(page).map(|(_, _, toggle)| toggle.clone()));
    if let Some(toggle) = toggle {
        toggle.set_active(false);
    }
}
fn bulk_selected(page: &str, id: &nyx_media_model::ItemId) -> bool {
    BULK_SELECTED.with(|s| s.borrow().get(page).is_some_and(|ids| ids.contains(id)))
}
/// Outline a chosen card, remembering it so turning Select off can clear it (the grid
/// keeps the cards of unchanged titles, so they aren't drawn again).
fn highlight(page: &str, card: &gtk::Widget) {
    card.add_css_class("selected");
    BULK_CARDS.with(|c| {
        let mut cards = c.borrow_mut();
        let cards = cards.entry(page.to_owned()).or_default();
        cards.retain(|c| c.upgrade().is_some());
        cards.push(card.downgrade());
    });
}
fn bulk_toggle_or_open(item: MediaItem, widget: &gtk::Widget) {
    let page = window::page();
    if bulk_active_for(&page) {
        let selected_now = BULK_SELECTED.with(|s| {
            let mut map = s.borrow_mut();
            let set = map.entry(page.clone()).or_default();
            if set.contains(&item.id) {
                set.remove(&item.id);
                false
            } else {
                set.insert(item.id.clone());
                true
            }
        });
        if selected_now {
            highlight(&page, widget);
        } else {
            widget.remove_css_class("selected");
        }
        refresh_bulk_ui(&page);
    } else {
        show_detail(item);
    }
}
thread_local! {
    static NARROW: Cell<bool> = const { Cell::new(false) };
    /// Which of Home's new titles the hero shows.
    static HERO: Cell<usize> = const { Cell::new(0) };
}
/// A narrow window drops the grid pages' Refresh (the sidebar has one), so their
/// controls fit a tiled half, and Home's hero and a title's page get smaller.
pub fn set_narrow(narrow: bool) {
    TOOLBAR_REFRESH.with(|r| r.borrow().iter().for_each(|w| w.set_visible(!narrow)));
    if NARROW.replace(narrow) == narrow {
        return;
    }
    show_hero(HERO.get());
    if let Some((item, children, _)) = RENDERED.with(|r| r.borrow_mut().take()) {
        detail(item, children);
    }
}
pub(crate) fn poster_card(item: &MediaItem, parent_count: bool) -> (Artwork, PosterCard) {
    let (art, card) = card(item, parent_count, crate::presentation::width());
    crate::presentation::register(&art, &card);
    (art, card)
}
/// A poster in a row, which sizes it with the row rather than to the poster size.
pub(crate) fn shelf_poster(shelf: &crate::shelf::Shelf, item: &MediaItem, parent_count: bool) -> gtk::Box {
    let (art, card) = card(item, parent_count, crate::presentation::row_width());
    artwork::load_poster(&art, item, 420, 630);
    media::set_progress(
        &card.strip,
        item.duration_ms.filter(|d| *d > 0).map_or(0.0, |d| (item.watch.position_ms as f64 / d as f64).clamp(0.0, 1.0)),
    );
    let size = crate::presentation::sizer(&art, &card);
    shelf.track(&card.root, move |w| {
        size(w);
    });
    card.root
}
fn card(item: &MediaItem, parent_count: bool, width: i32) -> (Artwork, PosterCard) {
    let art = Artwork::new(width, width * 3 / 2, "video-x-generic-symbolic");
    let card = PosterCard::new(&art.root, width);
    let play = gtk::Button::new();
    play.add_css_class("theater-poster-play");
    play.set_tooltip_text(Some("Play now"));
    play.update_property(&[gtk::accessible::Property::Label("Play now")]);
    play.set_halign(gtk::Align::Center);
    play.set_valign(gtk::Align::Center);
    let selected = item.clone();
    play.connect_clicked(move |_| {
        if selected.id.server.provider == ProviderKind::Seerr {
            if let Some(lib_item) = crate::availability::find_in_library(&selected).into_iter().next() {
                if !play_item(&lib_item, false) {
                    window::status("No playable video is available.");
                }
            } else {
                show_detail(selected.clone());
            }
            return;
        }
        if !play_item(&selected, false) {
            window::status("No playable video is available.");
        }
    });
    art.root.add_overlay(&play);
    if let Some(badge) = crate::availability::badge_for(item) {
        let lbl = gtk::Label::new(Some(badge.label));
        lbl.add_css_class("seerr-badge");
        lbl.add_css_class(badge.css_class);
        lbl.set_halign(gtk::Align::End);
        lbl.set_valign(gtk::Align::Start);
        lbl.set_margin_top(6);
        lbl.set_margin_end(6);
        lbl.set_can_target(false);
        art.root.add_overlay(&lbl);
    }
    let selected = item.clone();
    let root = card.root.downgrade();
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_PRIMARY);
    click.connect_released(move |_, _, x, y| {
        let Some(root) = root.upgrade() else { return };
        let button = root
            .pick(x, y, gtk::PickFlags::DEFAULT)
            .is_some_and(|w| w.is::<gtk::Button>() || w.ancestor(gtk::Button::static_type()).is_some());
        if !button {
            bulk_toggle_or_open(selected.clone(), root.upcast_ref());
        }
    });
    card.root.add_controller(click);
    attach_item_menu(&card.root, item, true);
    let count = match item.kind {
        MediaKind::Series | MediaKind::Season => item.metadata.unwatched_episodes,
        MediaKind::Episode if parent_count => item.tv.unwatched_episodes,
        _ => None,
    };
    let watched = if let Some(count) = count { count == 0 } else { item.watch.watched };
    media::set_badge(&card.badge, watched, count.unwrap_or(0) as usize);
    if let Some(count) = count.filter(|n| *n > 0) {
        let description = format!("{count} unwatched episode{}", if count == 1 { "" } else { "s" });
        card.badge.update_property(&[gtk::accessible::Property::Label(&description)]);
        card.root.set_tooltip_text(Some(&description));
    }

    let (title, subtitle, detail) = nyx_media_model::tv::labels(item);
    card.title.set_text(&title);
    card.title.set_tooltip_text(Some(&title));
    card.meta.set_text(&subtitle);
    if !detail.is_empty() {
        let label = widgets::label(&detail, "card-meta");
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(1);
        card.root.append(&label);
    }
    (art, card)
}
fn grid(key: &str) -> GridPage {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let factory = gtk::SignalListItemFactory::new();
    let poster_page = key.to_owned();
    factory.connect_bind(move |_, obj| {
        let row = obj.downcast_ref::<gtk::ListItem>().expect("grid item");
        let Some(value) = row.item().and_downcast::<glib::BoxedAnyObject>() else { return };
        let item = value.borrow::<MediaItem>();
        let (art, card) = poster_card(&item, false);
        media::set_progress(
            &card.strip,
            item.duration_ms.filter(|n| *n > 0).map_or(0.0, |d| (item.watch.position_ms as f64 / d as f64).clamp(0.0, 1.0)),
        );
        artwork::load_poster(&art, &item, 420, 630);
        if bulk_selected(&poster_page, &item.id) {
            highlight(&poster_page, card.root.upcast_ref());
        }
        row.set_child(Some(&card.root));
    });
    factory.connect_unbind(|_, obj| {
        if let Some(row) = obj.downcast_ref::<gtk::ListItem>() {
            row.set_child(None::<&gtk::Widget>);
        }
    });
    let view = gtk::GridView::new(Some(gtk::NoSelection::new(Some(store.clone()))), Some(factory));
    view.add_css_class("poster-grid");
    view.set_min_columns(2);
    view.set_max_columns(12);
    view.set_single_click_activate(false);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .vexpand(true)
        .hexpand(true)
        .child(&view)
        .build();
    let list_factory = gtk::SignalListItemFactory::new();
    let list_page = key.to_owned();
    list_factory.connect_bind(move |_, obj| {
        let row = obj.downcast_ref::<gtk::ListItem>().expect("list item");
        let Some(value) = row.item().and_downcast::<glib::BoxedAnyObject>() else { return };
        let item = value.borrow::<MediaItem>();
        let card = list_card(&item);
        if bulk_selected(&list_page, &item.id) {
            highlight(&list_page, card.upcast_ref());
        }
        row.set_child(Some(&card));
    });
    list_factory.connect_unbind(|_, obj| {
        if let Some(row) = obj.downcast_ref::<gtk::ListItem>() {
            row.set_child(None::<&gtk::Widget>);
        }
    });
    let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(store.clone()))), Some(list_factory));
    list.add_css_class("theater-media-list");
    let list_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .vexpand(true)
        .hexpand(true)
        .min_content_height(400)
        .child(&list)
        .build();

    let empty_box = widgets::vbox(12);
    empty_box.set_valign(gtk::Align::Center);
    empty_box.set_halign(gtk::Align::Center);
    empty_box.set_vexpand(true);
    let empty_icon = gtk::Image::from_icon_name("edit-find-symbolic");
    empty_icon.set_pixel_size(40);
    empty_icon.add_css_class("dim");
    empty_box.append(&empty_icon);
    let empty_label = widgets::label("No matching titles", "dim");
    empty_box.append(&empty_label);
    let empty_clear = gtk::Button::with_label("Clear filters");
    empty_clear.set_halign(gtk::Align::Center);
    let page_clear = key.to_owned();
    empty_clear.connect_clicked(move |_| {
        let mut s = prefs::browse_state(&page_clear);
        s.filter = crate::browse::Filter::default();
        s.source.clear();
        set_browse(&page_clear, s);
        crate::browse_ui::sync(&page_clear);
        update_filters();
    });
    empty_box.append(&empty_clear);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.set_hexpand(true);
    stack.add_named(&scroll, Some("posters"));
    stack.add_named(&list_scroll, Some("list"));
    stack.add_named(&empty_box, Some("empty"));
    let list_key = key.to_owned();
    let initial_list = prefs::get().list_views.get(&list_key).copied().unwrap_or(false);
    stack.set_visible_child_name(if initial_list { "list" } else { "posters" });

    let view_toggle = nyx_ui::widgets::icon_button(
        if initial_list { "view-grid-symbolic" } else { "view-list-symbolic" },
        if initial_list { "Switch to poster grid" } else { "Switch to list view" },
    );
    let switch_stack = stack.downgrade();
    let list_key_btn = list_key.clone();
    view_toggle.connect_clicked(move |btn| {
        let Some(switch_stack) = switch_stack.upgrade() else { return };
        if switch_stack.visible_child_name().as_deref() == Some("empty") {
            return;
        }
        let show_list = switch_stack.visible_child_name().as_deref() != Some("list");
        switch_stack.set_visible_child_name(if show_list { "list" } else { "posters" });
        btn.set_icon_name(if show_list { "view-grid-symbolic" } else { "view-list-symbolic" });
        btn.set_tooltip_text(Some(if show_list { "Switch to poster grid" } else { "Switch to list view" }));
        prefs::update(|p| {
            p.list_views.insert(list_key_btn.clone(), show_list);
        });
    });

    let alpha = {
        let view_w = view.downgrade();
        let list_w = list.downgrade();
        let stack_w = stack.downgrade();
        crate::alpha_rail::AlphaRail::new(move |idx| {
            let Some(stack) = stack_w.upgrade() else { return };
            if stack.visible_child_name().as_deref() == Some("list") {
                if let Some(list) = list_w.upgrade() {
                    list.scroll_to(idx, gtk::ListScrollFlags::NONE, None);
                }
            } else if let Some(view) = view_w.upgrade() {
                view.scroll_to(idx, gtk::ListScrollFlags::NONE, None);
            }
        })
    };

    let content = widgets::hbox(4);
    content.set_vexpand(true);
    content.set_hexpand(true);
    content.append(&stack);
    content.append(&alpha.root);

    let root = gtk::Overlay::new();
    root.set_vexpand(true);
    root.set_hexpand(true);
    root.set_child(Some(&content));
    let jump_top = crate::alpha_rail::attach_jump_top(&root, &scroll);

    for scroller in [&scroll, &list_scroll] {
        let vadj = scroller.vadjustment();
        let jump_w = jump_top.downgrade();
        let alpha_c = alpha.clone();
        let store_w = store.downgrade();
        let stack_w = stack.downgrade();
        let this_scroll = scroller.downgrade();
        vadj.connect_value_changed(move |adj| {
            let Some(stack) = stack_w.upgrade() else { return };
            let is_list = stack.visible_child_name().as_deref() == Some("list");
            let active_is_list = this_scroll.upgrade().is_some_and(|s| s == *stack.child_by_name("list").unwrap().downcast_ref::<gtk::ScrolledWindow>().unwrap());
            if is_list != active_is_list {
                return;
            }
            if let Some(btn) = jump_w.upgrade() {
                btn.set_visible(adj.value() > 400.0);
            }
            if alpha_c.root.is_visible()
                && let Some(store) = store_w.upgrade()
            {
                let n = store.n_items() as usize;
                if n > 0 {
                    let max = (adj.upper() - adj.page_size()).max(1.0);
                    let frac = (adj.value() / max).clamp(0.0, 1.0);
                    let idx = ((frac * (n - 1) as f64).round() as u32).min((n - 1) as u32);
                    if let Some(obj) = store.item(idx).and_downcast::<glib::BoxedAnyObject>() {
                        let letter = crate::browse::alpha_bucket(&obj.borrow::<MediaItem>().title);
                        alpha_c.set_active(Some(letter));
                    }
                }
            }
        });
    }
    let jump_w = jump_top.downgrade();
    let scroll_w = scroll.downgrade();
    let list_scroll_w = list_scroll.downgrade();
    let stack_w = stack.downgrade();
    jump_top.connect_clicked(move |_| {
        let Some(stack) = stack_w.upgrade() else { return };
        if stack.visible_child_name().as_deref() == Some("list") {
            if let Some(s) = list_scroll_w.upgrade() {
                crate::alpha_rail::scroll_to(&s, 0.0);
            }
        } else if let Some(s) = scroll_w.upgrade() {
            crate::alpha_rail::scroll_to(&s, 0.0);
        }
        let _ = &jump_w;
    });

    GridPage {
        root,
        store,
        view,
        list,
        scroll,
        list_scroll,
        stack,
        view_toggle,
        alpha,
        jump_top,
        empty_label,
        empty_clear,
        list_key,
        scroll_top_pending: Rc::new(Cell::new(false)),
        episodes: widgets::vbox(0),
    }
}
pub fn list_card(item: &MediaItem) -> gtk::Box {
    let row = widgets::hbox(14);
    row.add_css_class("theater-list-card");
    row.add_css_class("poster-card");
    let art = Artwork::new(64, 96, "video-x-generic-symbolic");
    artwork::load_poster(&art, item, 128, 192);
    art.root.add_overlay(&media::hover_play());
    let play = gtk::Button::new();
    play.add_css_class("theater-poster-play");
    play.set_tooltip_text(Some("Play now"));
    play.update_property(&[gtk::accessible::Property::Label("Play now")]);
    play.set_halign(gtk::Align::Center);
    play.set_valign(gtk::Align::Center);
    let selected = item.clone();
    play.connect_clicked(move |_| {
        if selected.id.server.provider == ProviderKind::Seerr {
            if let Some(lib_item) = crate::availability::find_in_library(&selected).into_iter().next() {
                if !play_item(&lib_item, false) {
                    window::status("No playable video is available.");
                }
            } else {
                show_detail(selected.clone());
            }
            return;
        }
        if !play_item(&selected, false) {
            window::status("No playable video is available.");
        }
    });
    art.root.add_overlay(&play);
    if let Some(badge) = crate::availability::badge_for(item) {
        let lbl = gtk::Label::new(Some(badge.label));
        lbl.add_css_class("seerr-badge");
        lbl.add_css_class(badge.css_class);
        lbl.set_halign(gtk::Align::End);
        lbl.set_valign(gtk::Align::Start);
        lbl.set_margin_top(4);
        lbl.set_margin_end(4);
        lbl.set_can_target(false);
        art.root.add_overlay(&lbl);
    }
    row.append(&art.root);

    let text = widgets::vbox(4);
    text.add_css_class("theater-list-details");
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let (title, subtitle, episode) = nyx_media_model::tv::labels(item);
    let title_label = widgets::label(&title, "theater-list-title");
    title_label.set_max_width_chars(1);
    title_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&title_label);

    let year_str = item.year.map(|y| y.to_string()).unwrap_or_default();
    let show_year = !year_str.is_empty() && !subtitle.contains(&year_str);
    let runtime_str = item.duration_ms.filter(|d| *d >= 60_000).map(|d| format!("{} min", d / 60_000)).unwrap_or_default();
    let rating_str = crate::browse::rating(item, "imdb")
        .or_else(|| item.metadata.ratings.first())
        .map(|r| format!("★ {:.1}", r.normalized() as f64 / 10.0))
        .unwrap_or_default();
    let res_str = item
        .versions
        .iter()
        .find_map(|v| {
            let q = match (v.width, v.height) {
                (Some(w), _) if w >= 3800 => Some("4K"),
                (_, Some(h)) if h >= 2000 => Some("4K"),
                (Some(w), _) if w >= 1900 => Some("1080p"),
                (_, Some(h)) if h >= 1000 => Some("1080p"),
                _ => None,
            };
            q.map(str::to_string)
        })
        .unwrap_or_default();
    let facts = [subtitle, episode, if show_year { year_str } else { String::new() }, runtime_str, rating_str, res_str]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if !facts.is_empty() {
        let facts_label = widgets::label(&facts, "theater-list-meta");
        facts_label.set_max_width_chars(1);
        facts_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&facts_label);
    }
    let trimmed_summary = item.summary.trim();
    if !trimmed_summary.is_empty() {
        let summary = widgets::label(trimmed_summary, "theater-list-summary");
        summary.set_wrap(true);
        summary.set_max_width_chars(1);
        summary.set_lines(2);
        summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&summary);
    }
    row.append(&text);

    if item.watch.watched {
        let done = gtk::Image::from_icon_name("object-select-symbolic");
        done.add_css_class("dim");
        done.set_valign(gtk::Align::Center);
        done.set_margin_end(6);
        done.set_tooltip_text(Some("Watched"));
        row.append(&done);
    } else if let Some(unwatched) = item.metadata.unwatched_episodes.filter(|n| *n > 0) {
        let badge = widgets::label(&format!("{unwatched}"), "badge");
        badge.set_valign(gtk::Align::Center);
        badge.set_margin_end(6);
        badge.set_tooltip_text(Some(&format!("{unwatched} unwatched")));
        row.append(&badge);
    }

    let selected = item.clone();
    let row_weak = row.downgrade();
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_PRIMARY);
    click.connect_released(move |_, _, x, y| {
        let Some(row) = row_weak.upgrade() else { return };
        let on_btn = row
            .pick(x, y, gtk::PickFlags::DEFAULT)
            .is_some_and(|w| w.is::<gtk::Button>() || w.ancestor(gtk::Button::static_type()).is_some());
        if !on_btn {
            bulk_toggle_or_open(selected.clone(), row.upcast_ref());
        }
    });
    row.add_controller(click);
    attach_item_menu(&row, item, true);
    row
}
fn set(store: &gio::ListStore, items: Vec<MediaItem>) {
    let old: Vec<_> = (0..store.n_items()).filter_map(|n| store.item(n).and_downcast::<glib::BoxedAnyObject>()).collect();
    let prefix = old.iter().zip(&items).take_while(|(a, b)| *a.borrow::<MediaItem>() == **b).count();
    let suffix =
        old[prefix..].iter().rev().zip(items[prefix..].iter().rev()).take_while(|(a, b)| *a.borrow::<MediaItem>() == **b).count();
    let old_by_id: HashMap<_, _> =
        old[prefix..old.len() - suffix].iter().map(|obj| (obj.borrow::<MediaItem>().id.clone(), obj.clone())).collect();
    let data: Vec<_> = items[prefix..items.len() - suffix]
        .iter()
        .map(|item| {
            old_by_id
                .get(&item.id)
                .filter(|obj| *obj.borrow::<MediaItem>() == *item)
                .cloned()
                .unwrap_or_else(|| glib::BoxedAnyObject::new(item.clone()))
        })
        .collect();
    if prefix + suffix != old.len() || !data.is_empty() {
        store.splice(prefix as u32, (old.len() - prefix - suffix) as u32, &data);
    }
}
pub fn build(stack: &gtk::Stack) {
    ROWS.with(|r| r.borrow_mut().clear());
    crate::rating_icons::install();
    let home = widgets::page("home");
    let home_overlay = gtk::Overlay::new();
    home_overlay.set_vexpand(true);
    home_overlay.set_hexpand(true);
    home_overlay.set_child(Some(&home.root));
    crate::alpha_rail::attach_jump_top(&home_overlay, &home.root);
    stack.add_named(&home_overlay, Some("home"));

    let discover = widgets::page("discover");
    let discover_overlay = gtk::Overlay::new();
    discover_overlay.set_vexpand(true);
    discover_overlay.set_hexpand(true);
    discover_overlay.set_child(Some(&discover.root));
    crate::alpha_rail::attach_jump_top(&discover_overlay, &discover.root);
    stack.add_named(&discover_overlay, Some("discover"));

    let discover_prompt = widgets::vbox(0);
    discover.body.append(&discover_prompt);
    let discover_chips = widgets::hbox(8);
    discover_chips.add_css_class("discover-chips");
    let discover_bar = widgets::hbox(8);
    discover_bar.set_hexpand(true);
    discover_bar.append(&discover_chips);
    let d_spacer = widgets::hbox(0);
    d_spacer.set_hexpand(true);
    discover_bar.append(&d_spacer);
    let pick_btn = widgets::labeled_button("media-playlist-shuffle-symbolic", "Pick for me");
    pick_btn.add_css_class("flat");
    pick_btn.connect_clicked(|_| crate::smart::open_pick_for_me_dialog());
    discover_bar.append(&pick_btn);
    discover.body.append(&discover_bar);
    let discover_seerr_parts: Vec<_> = (0..6).map(|_| widgets::vbox(12)).collect();
    for part in &discover_seerr_parts {
        discover.body.append(part);
    }
    let discover_parts: Vec<_> = (0..3 + crate::catalog::DISCOVERY_CATEGORIES.len()).map(|_| widgets::vbox(12)).collect();
    for part in &discover_parts {
        discover.body.append(part);
    }
    crate::playlists::build(stack);
    prefs::update(|p| {
        p.library_filter.clear();
        for key in ["movies", "tv", "search"] {
            if let Some(st) = p.browse.get_mut(key) {
                st.source.clear();
            }
        }
    });
    let mut grids = HashMap::new();
    let mut filters = HashMap::new();
    for id in ["movies", "tv", "collections", "search"] {
        let page = widgets::vbox(0);
        let toolbar = widgets::hbox(8);
        toolbar.add_css_class("toolbar");
        if id == "collections" {
            let options = servers::filters_for(id);
            let filter = widgets::dropdown(&options, &prefs::browse_state(id).source);
            filter.set_tooltip_text(Some("Filter by collection category"));
            fit_dropdown(&filter);
            filter.connect_selected_notify(move |dd| {
                if FILTERS_UPDATING.with(|u| u.get()) {
                    return;
                }
                let key = servers::filters_for(id).get(dd.selected() as usize).map(|(key, _)| key.clone()).unwrap_or_default();
                let mut state = prefs::browse_state(id);
                state.source = key;
                set_browse(id, state);
            });
            toolbar.append(&filter);
            filters.insert(id, filter.clone());
        }
        let chips = crate::browse_ui::controls(id, &toolbar);
        let grid_page = grid(id);
        let spacer = widgets::hbox(0);
        spacer.set_hexpand(true);
        toolbar.append(&spacer);
        let bulk_bar_opt = if matches!(id, "movies" | "tv") {
            let select_btn = gtk::ToggleButton::with_label("Select");
            select_btn.set_tooltip_text(Some("Select multiple items for bulk actions"));
            select_btn.add_css_class("flat");
            let p_id = id.to_string();
            select_btn.connect_toggled(move |btn| {
                let active = btn.is_active();
                BULK_MODE.with(|m| m.borrow_mut().insert(p_id.clone(), active));
                if !active {
                    BULK_SELECTED.with(|s| s.borrow_mut().remove(&p_id));
                    let cards = BULK_CARDS.with(|c| c.borrow_mut().remove(&p_id)).unwrap_or_default();
                    cards.iter().filter_map(|c| c.upgrade()).for_each(|c| c.remove_css_class("selected"));
                }
                refresh_bulk_ui(&p_id);
            });
            toolbar.append(&select_btn);
            let bar = widgets::hbox(8);
            bar.add_css_class("theater-bulk-bar");
            bar.set_visible(false);
            let count_lbl = widgets::label("0 selected", "dim");
            bar.append(&count_lbl);
            let spacer_b = widgets::hbox(0);
            spacer_b.set_hexpand(true);
            bar.append(&spacer_b);
            let selected_items = {
                let p_id = id.to_string();
                move || -> Vec<MediaItem> {
                    let ids = BULK_SELECTED.with(|s| s.borrow().get(&p_id).cloned().unwrap_or_default());
                    UI.with(|u| {
                        let Some(u) = u.borrow().as_ref().and_then(|u| u.grids.get(p_id.as_str())).cloned() else {
                            return vec![];
                        };
                        (0..u.store.n_items())
                            .filter_map(|i| u.store.item(i).and_downcast::<glib::BoxedAnyObject>())
                            .map(|o| o.borrow::<MediaItem>().clone())
                            .filter(|item| ids.contains(&item.id))
                            .collect()
                    })
                }
            };
            let mw = gtk::Button::with_label("Mark watched");
            let get_mw = selected_items.clone();
            let p_mw = id.to_string();
            mw.connect_clicked(move |_| {
                for item in get_mw() {
                    set_watched(&item, true);
                }
                exit_bulk_mode(&p_mw);
            });
            bar.append(&mw);
            let mu = gtk::Button::with_label("Mark unwatched");
            let get_mu = selected_items.clone();
            let p_mu = id.to_string();
            mu.connect_clicked(move |_| {
                for item in get_mu() {
                    set_watched(&item, false);
                }
                exit_bulk_mode(&p_mu);
            });
            bar.append(&mu);
            let wl = gtk::Button::with_label("Add to My List");
            let get_wl = selected_items.clone();
            let p_wl = id.to_string();
            wl.connect_clicked(move |_| {
                let items = get_wl();
                let n = items.len();
                crate::smart::add_to_watchlist(&items);
                window::status(&format!("Added {n} item(s) to My List"));
                exit_bulk_mode(&p_wl);
            });
            bar.append(&wl);
            let pl = gtk::Button::with_label("Add to playlist…");
            let get_pl = selected_items;
            let p_pl = id.to_string();
            pl.connect_clicked(move |_| {
                let items = get_pl();
                if !items.is_empty() {
                    crate::playlists::add_dialog(items);
                }
                exit_bulk_mode(&p_pl);
            });
            bar.append(&pl);
            let done = gtk::Button::with_label("Done");
            done.add_css_class("suggested-action");
            let p_done = id.to_string();
            done.connect_clicked(move |_| exit_bulk_mode(&p_done));
            bar.append(&done);
            BULK_UI.with(|u| {
                u.borrow_mut().insert(id.to_string(), (bar.clone(), count_lbl, select_btn));
            });
            Some(bar)
        } else {
            None
        };
        toolbar.append(&grid_page.view_toggle);
        let refresh = nyx_ui::chrome::status_action("view-refresh-symbolic", "Refresh libraries", servers::refresh);
        toolbar.append(&refresh);
        TOOLBAR_REFRESH.with(|r| r.borrow_mut().push(refresh.upcast()));
        page.append(&toolbar);
        page.append(&chips);
        page.append(&grid_page.root);
        if id == "search" {
            grid_page.episodes.add_css_class("theater-search-episodes");
            page.append(&grid_page.episodes);
        }
        if let Some(bulk_bar) = bulk_bar_opt {
            page.append(&bulk_bar);
        }
        grids.insert(id, grid_page);
        stack.add_named(&page, Some(id));
    }
    let details = widgets::page("details");
    let collection_page = widgets::vbox(0);
    collection_page.set_vexpand(true);
    collection_page.set_hexpand(true);
    let details_stack = gtk::Stack::new();
    details_stack.set_vexpand(true);
    details_stack.set_hexpand(true);
    details_stack.add_named(&details.root, Some("standard"));
    details_stack.add_named(&collection_page, Some("collection"));
    stack.add_named(&details_stack, Some("details"));
    let watchlist_page = widgets::page("watchlist");
    stack.add_named(&watchlist_page.root, Some("watchlist"));
    let upcoming_page = widgets::page("upcoming");
    stack.add_named(&upcoming_page.root, Some("upcoming"));
    let home_parts: Vec<_> = (0..7).map(|_| widgets::vbox(12)).collect();
    for part in &home_parts {
        home.body.append(part);
    }
    let (worker, receive) = crate::catalog::Worker::start();
    UI.with(|u| {
        *u.borrow_mut() = Some(Ui {
            grids,
            details,
            details_stack,
            collection_page,
            watchlist_page,
            upcoming_page,
            filter: String::new(),
            sort: prefs::get().library_sort,
            query: String::new(),
            search_scope: "home".into(),
            filters,
            worker,
            generation: 0,
            page: "home".into(),
            dirty: true,
            scheduled: false,
            requested: false,
            server_scope: String::new(),
            home_data: Default::default(),
            home_parts,
            home_scroll: home.root,
            discover_scroll: discover.root,
            discover_prompt,
            discover_chips,
            discover_seerr_parts,
            discover_mode: "all".into(),
            discover_genre: None,
            discover_seerr: None,
            discover_seerr_key: String::new(),
            discover_parts,
            discover_data: Default::default(),
            seerr_search: None,
            seerr_search_timer: None,
            seerr_search_gen: 0,
            watch: Vec::new(),
        });
    });
    glib::spawn_future_local(async move {
        while let Ok(view) = receive.recv().await {
            if crate::window::is_closing() {
                break;
            }
            let grid_page = UI.with(|u| {
                let u = u.borrow();
                let u = u.as_ref()?;
                if !view.is_current(u.generation, &u.page) {
                    return None;
                }
                Some(u.grids.get(view.page.as_str()).cloned())
            });
            match grid_page {
                Some(Some(gp)) => {
                    let mut items = view.items;
                    let episodes = view.episodes;
                    if view.page == "search" {
                        let seerr_cached = UI.with(|u| {
                            let u = u.borrow();
                            let u = u.as_ref()?;
                            u.seerr_search
                                .as_ref()
                                .filter(|(q, _)| q == &u.query)
                                .map(|(_, r)| (u.filter.clone(), r.clone()))
                        });
                        if let Some((filter, seerr_res)) = seerr_cached {
                            if filter == "provider:seerr" {
                                items = seerr_res.movies.into_iter().chain(seerr_res.shows).collect();
                            } else {
                                let (merged, _) = crate::availability::merge_search_results(items, seerr_res);
                                items = merged;
                            }
                        }
                    }
                    let browse_state = prefs::browse_state(&view.page);
                    let selected_sort = &browse_state.sort;
                    let sourced = matches!(
                        selected_sort.as_str(),
                        "imdb" | "tmdb" | "rt_critic" | "rt_audience" | "metacritic" | "critic" | "audience"
                    );
                    let rated = items
                        .iter()
                        .filter(|i| {
                            if sourced {
                                crate::browse::rating(i, selected_sort).is_some()
                            } else {
                                !i.metadata.ratings.is_empty()
                            }
                        })
                        .count();
                    crate::browse_ui::count(&view.page, items.len() + episodes.len(), rated);
                    if view.page == "search" {
                        // With only episodes to show, they take the page.
                        gp.root.set_visible(!items.is_empty() || episodes.is_empty());
                        let count = episodes.len();
                        let names: Vec<_> = episodes.iter().map(|e| (e.id.clone(), e.title.clone())).collect();
                        if let Some(shelf) = row(&gp.episodes, "Episodes", episodes, Cards::Stills, Some(&names)) {
                            shelf.set_sub(&count.to_string());
                        }
                    }
                    if items.is_empty() {
                        let has_filters = browse_state.filter != crate::browse::Filter::default() || !browse_state.source.is_empty();
                        let msg = if view.page == "search" {
                            let q = UI.with(|u| u.borrow().as_ref().map(|u| u.query.clone()).unwrap_or_default());
                            if q.is_empty() {
                                "Type above to search your libraries".to_string()
                            } else {
                                format!("No results for “{q}”")
                            }
                        } else if has_filters {
                            format!("No {} match your filters", match view.page.as_str() {
                                "movies" => "movies",
                                "tv" => "shows",
                                "collections" => "collections",
                                _ => "titles",
                            })
                        } else {
                            format!("No {} in your library yet", match view.page.as_str() {
                                "movies" => "movies",
                                "tv" => "shows",
                                "collections" => "collections",
                                _ => "titles",
                            })
                        };
                        gp.empty_label.set_text(&msg);
                        gp.empty_clear.set_visible(has_filters);
                        gp.stack.set_visible_child_name("empty");
                        gp.alpha.update(&[], false, false);
                        gp.jump_top.set_visible(false);
                        set(&gp.store, items);
                    } else {
                        let show_list = prefs::get().list_views.get(&gp.list_key).copied().unwrap_or(false);
                        gp.stack.set_visible_child_name(if show_list { "list" } else { "posters" });
                        let show_alpha = matches!(view.page.as_str(), "movies" | "tv" | "collections")
                            && matches!(selected_sort.as_str(), "" | "title");
                        let first_letter = items.first().map(|i| crate::browse::alpha_bucket(&i.title));
                        gp.alpha.update(&items, show_alpha, browse_state.descending);
                        gp.jump_top.set_margin_end(if gp.alpha.root.is_visible() { 44 } else { 20 });
                        set(&gp.store, items);
                        if gp.scroll_top_pending.replace(false) {
                            let gp_top = gp.clone();
                            glib::idle_add_local_once(move || {
                                gp_top.scroll.vadjustment().set_value(0.0);
                                gp_top.list_scroll.vadjustment().set_value(0.0);
                                if gp_top.stack.visible_child_name().as_deref() == Some("list") {
                                    gp_top.list.scroll_to(0, gtk::ListScrollFlags::NONE, None);
                                } else {
                                    gp_top.view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
                                }
                                gp_top.alpha.set_active(first_letter);
                            });
                        }
                    }
                    crate::rating_index::ensure(&view.page, &prefs::browse_state(&view.page).sort);
                }
                Some(None) => {
                    if let Some(home) = view.home {
                        if view.page == "discover" {
                            render_discover(home);
                        } else {
                            render_home(home);
                        }
                    }
                }
                None => {}
            }
            count_library();
        }
    });
    let notifications = crate::metadata::start(prefs::metadata_config());
    glib::spawn_future_local(async move {
        while notifications.recv().await.is_ok() {
            if window::is_closing() {
                break;
            }
            refresh();
            crate::rich_details::refresh_current();
        }
    });
    refresh();
}
/// The sidebar's counts, once per catalog the worker publishes.
fn count_library() {
    thread_local! {
        static COUNTED: RefCell<(std::sync::Weak<crate::catalog::Snapshot>, [bool; 5])> =
            const { RefCell::new((std::sync::Weak::new(), [false; 5])) };
    }
    let snapshot = crate::catalog::snapshot();
    let p = prefs::get();
    let smart_flags = [
        p.auto_collections_franchises,
        p.auto_collections_directors,
        p.auto_collections_quality,
        p.auto_collections_decades,
        p.auto_collections_seasonal,
    ];
    if COUNTED.with(|c| {
        let (old, flags) = &*c.borrow();
        *flags == smart_flags && old.upgrade().is_some_and(|old| std::sync::Arc::ptr_eq(&old, &snapshot))
    }) {
        return;
    }
    COUNTED.with(|c| *c.borrow_mut() = (std::sync::Arc::downgrade(&snapshot), smart_flags));
    let mut counts = window::Counts::default();
    let mut library_items = Vec::new();
    let mut server_col_keys = Vec::new();
    for group in snapshot.iter() {
        let kind = |k: MediaKind| group.sources.iter().any(|i| i.kind == k);
        counts.movies += kind(MediaKind::Movie) as u64;
        counts.shows += kind(MediaKind::Series) as u64;
        if let Some(col) = group.sources.iter().find(|i| i.kind == MediaKind::Collection) {
            server_col_keys.push(crate::smart::collection_title_key(&col.title));
        }
        if let Some(item) = group.sources.iter().find(|i| !matches!(i.kind, MediaKind::Collection)) {
            library_items.push(item.clone());
        }
    }
    let generated = crate::smart::generate_collections(&library_items, &p);
    let smart_keys: std::collections::HashSet<String> =
        generated.iter().map(|(c, _)| crate::smart::collection_title_key(&c.title)).collect();
    counts.collections =
        server_col_keys.into_iter().filter(|k| !smart_keys.contains(k)).count() as u64 + generated.len() as u64;
    window::set_counts(counts);
}
pub fn search(query: &str, scope: &str) {
    let trimmed = query.trim().to_lowercase();
    let trigger_seerr = UI.with(|u| {
        let mut u = u.borrow_mut();
        let u = u.as_mut()?;
        u.query = trimmed.clone();
        u.search_scope = scope.into();
        if let Some(timer) = u.seerr_search_timer.take() {
            timer.remove();
        }
        u.seerr_search_gen = u.seerr_search_gen.wrapping_add(1);
        if let Some(gp) = u.grids.get("search") {
            gp.scroll_top_pending.set(true);
            gp.active_scroll().vadjustment().set_value(0.0);
        }
        if trimmed.is_empty() || !crate::seerr::is_configured() {
            u.seerr_search = None;
            return None;
        }
        Some((trimmed.clone(), u.seerr_search_gen))
    });
    if let Some((q, search_gen)) = trigger_seerr {
        let timer = glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
            UI.with(|u| {
                if let Some(u) = u.borrow_mut().as_mut() {
                    u.seerr_search_timer = None;
                }
            });
            let Some(client) = crate::seerr::client() else { return };
            let q_bg = q.clone();
            nyx_core::cmd::background(
                move || crate::seerr::search_sync(&client, &q_bg),
                move |res| {
                    if let Ok(results) = res {
                        let apply = UI.with(|u| {
                            let mut u = u.borrow_mut();
                            let Some(u) = u.as_mut() else { return false };
                            if u.seerr_search_gen != search_gen || u.query != q {
                                return false;
                            }
                            u.seerr_search = Some((q, results));
                            u.page == "search"
                        });
                        if apply {
                            refresh_grids();
                        }
                    }
                },
            );
        });
        UI.with(|u| {
            if let Some(u) = u.borrow_mut().as_mut() {
                u.seerr_search_timer = Some(timer);
            }
        });
    }
    refresh_grids();
}
fn refresh_grids() {
    schedule(false);
}
pub fn show(page: &str) {
    UI.with(|u| {
        if let Some(u) = u.borrow_mut().as_mut() {
            u.page = page.into();
            if matches!(page, "movies" | "tv" | "collections" | "search") {
                let state = prefs::browse_state(page);
                u.filter = if page == "collections" { state.source } else { String::new() };
                u.sort = state.sort;
            } else {
                u.filter.clear();
            }
        }
    });
    crate::rating_index::ensure(page, &prefs::browse_state(page).sort);
    crate::browse_ui::sync(page);
    match page {
        "watchlist" => render_watchlist(),
        "upcoming" => render_upcoming(),
        _ => {}
    }
    schedule(false);
}
fn render_watchlist() {
    let Some(body) = UI.with(|u| u.borrow().as_ref().map(|u| u.watchlist_page.body.clone())) else {
        return;
    };
    clear(&body);
    let items = crate::smart::watchlist_items();
    let header = widgets::hbox(12);
    let title = widgets::label(&format!("My List · {} title(s)", items.len()), "theater-page-title");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    header.append(&title);
    let pick = widgets::labeled_button("media-playlist-shuffle-symbolic", "Pick for me");
    pick.connect_clicked(|_| crate::smart::open_pick_for_me_dialog());
    header.append(&pick);
    body.append(&header);
    if items.is_empty() {
        body.append(&widgets::empty_state(
            "theater-bookmark-symbolic",
            "Nothing saved to My List yet",
            "Save movies and shows to watch later from their details page or right-click menu.",
            None,
        ));
        return;
    }
    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .homogeneous(false)
        .row_spacing(18)
        .column_spacing(18)
        .build();
    for item in items {
        let (art, card) = poster_card(&item, true);
        crate::artwork::load_poster(&art, &item, 420, 630);
        flow.insert(&card.root, -1);
    }
    body.append(&flow);
}
fn render_upcoming() {
    let Some((body, seerr_feeds)) = UI.with(|u| {
        u.borrow().as_ref().map(|u| (u.upcoming_page.body.clone(), u.discover_seerr.clone()))
    }) else {
        return;
    };
    clear(&body);
    let mut library_items: Vec<MediaItem> = crate::catalog::snapshot()
        .iter()
        .filter_map(|g| g.sources.first().cloned())
        .collect();
    if let Some(feeds) = seerr_feeds {
        library_items.extend(feeds.upcoming_movies);
        library_items.extend(feeds.upcoming_tv);
    }
    let entries = crate::smart::upcoming_entries(&library_items);
    let header = widgets::label("Upcoming Releases", "theater-page-title");
    header.set_xalign(0.0);
    body.append(&header);
    if entries.is_empty() {
        body.append(&widgets::empty_state(
            "theater-calendar-symbolic",
            "No upcoming releases queued",
            "Connect Seerr or browse upcoming titles in Discover to populate your release calendar.",
            None,
        ));
        return;
    }
    let list = widgets::vbox(6);
    for entry in entries {
        let row = widgets::hbox(12);
        row.add_css_class("theater-calendar-row");
        let date = widgets::label(&entry.date, "dim");
        date.set_width_chars(12);
        date.set_xalign(0.0);
        row.append(&date);
        let title = widgets::label(&entry.title, "");
        title.set_hexpand(true);
        title.set_xalign(0.0);
        row.append(&title);
        let sub_lbl = widgets::label(&entry.subtitle, "dim");
        row.append(&sub_lbl);
        let btn = gtk::Button::new();
        btn.add_css_class("flat");
        btn.set_child(Some(&row));
        let item = entry.item;
        btn.connect_clicked(move |_| show_detail(item.clone()));
        list.append(&btn);
    }
    body.append(&list);
}
pub fn cancel() {
    RENDERED.with(|r| r.borrow_mut().take());
    crate::metadata::cancel();
    crate::rating_index::cancel();
    DETAIL_GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    CURRENT.with(|c| c.borrow_mut().take());
    HISTORY.with(|h| h.borrow_mut().clear());
    UI.with(|u| {
        if let Some(u) = u.borrow_mut().as_mut() {
            u.generation += 1;
            u.worker.cancel();
        }
    });
}
fn schedule(changed: bool) {
    if window::is_closing() {
        return;
    }
    let schedule = UI.with(|u| {
        let mut u = u.borrow_mut();
        let Some(u) = u.as_mut() else {
            return false;
        };
        let p = prefs::get();
        let scope = serde_json::to_string(&(p.plex.map(|p| p.server), p.jellyfin.map(|p| p.server))).unwrap_or_default();
        if !changed || scope != u.server_scope {
            u.generation = u.generation.wrapping_add(1);
        }
        u.server_scope = scope;
        u.dirty |= changed;
        if u.scheduled {
            return false;
        }
        u.scheduled = true;
        true
    });
    if schedule {
        let delay = UI.with(|u| if u.borrow().as_ref().is_some_and(|u| u.requested) { 40 } else { 0 });
        glib::timeout_add_local_once(std::time::Duration::from_millis(delay), || {
            if window::is_closing() {
                return;
            }
            update_filters();
            let options = UI.with(|u| {
                let mut u = u.borrow_mut();
                let u = u.as_mut()?;
                u.scheduled = false;
                if !matches!(u.page.as_str(), "home" | "discover" | "movies" | "tv" | "collections" | "search") {
                    return None;
                }
                u.requested = true;
                let items = u.dirty.then(servers::items);
                u.dirty = false;
                let watch = std::mem::take(&mut u.watch);
                let online =
                    [plex::client().map(|c| c.server_id().clone()), crate::jellyfin::client().map(|c| c.server_id().clone())]
                        .into_iter()
                        .flatten()
                        .collect();
                Some((
                    u.worker.clone(),
                    crate::catalog::Request {
                        generation: u.generation,
                        items,
                        watch,
                        page: u.page.clone(),
                        filter: u.filter.clone(),
                        query: u.query.clone(),
                        search_scope: u.search_scope.clone(),
                        online,
                        cache_scope: (u.page != "search").then(|| {
                            let p = prefs::get();
                            serde_json::to_string(&(
                                4,
                                prefs::browse_state(&u.page),
                                p.plex.map(|p| p.server),
                                p.jellyfin.map(|p| p.server),
                                &u.page,
                                &u.filter,
                                &u.sort,
                                &u.query,
                            ))
                            .unwrap_or_default()
                        }),
                        browse: prefs::browse_state(&u.page),
                        loading: servers::connection_states().iter().any(|s| s.busy || !s.connected),
                    },
                ))
            });
            if let Some((worker, request)) = options {
                worker.submit(request);
            }
        });
    }
}
thread_local! {
    static WATCH_DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Progress since the last refresh, and whether any of it needs a full rebuild.
    static WATCH_PENDING: RefCell<Vec<(nyx_media_model::ItemId, nyx_media_model::WatchState)>> = const { RefCell::new(Vec::new()) };
    static WATCH_FULL: Cell<bool> = const { Cell::new(false) };
    /// When watch changes last refreshed the library, and whether one is waiting.
    static WATCH_REFRESHED: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    static WATCH_WAITING: Cell<bool> = const { Cell::new(false) };
}
/// Seconds between library refreshes for watch progress. Playback reports every 10 s.
const WATCH_REFRESH_SECS: u64 = 2;
pub fn watch_changed(id: nyx_media_model::ItemId, watch: nyx_media_model::WatchState) {
    // Watched or unwatched changes a show's counts, and a title the catalog doesn't
    // have yet must be added; only a full rebuild does either.
    let progress_only = crate::catalog::snapshot().get(&id).is_some_and(|item| item.watch.watched == watch.watched);
    if progress_only {
        WATCH_PENDING.with(|p| p.borrow_mut().push((id, watch)));
    } else {
        WATCH_FULL.set(true);
    }
    WATCH_DIRTY.with(|dirty| dirty.set(true));
    if window::page() == "playing" || WATCH_WAITING.with(Cell::get) {
        return;
    }
    let since = WATCH_REFRESHED.with(Cell::get).map(|t| t.elapsed().as_secs());
    match since {
        Some(s) if s < WATCH_REFRESH_SECS => {
            WATCH_WAITING.with(|w| w.set(true));
            glib::timeout_add_seconds_local_once((WATCH_REFRESH_SECS - s) as u32, || {
                WATCH_WAITING.with(|w| w.set(false));
                if window::page() != "playing" {
                    WATCH_REFRESHED.with(|t| t.set(Some(std::time::Instant::now())));
                    refresh_watch();
                }
            });
        }
        _ => {
            WATCH_REFRESHED.with(|t| t.set(Some(std::time::Instant::now())));
            refresh_watch();
        }
    }
}
pub fn refresh_watch() {
    if !WATCH_DIRTY.with(|dirty| dirty.replace(false)) {
        return;
    }
    let pending = WATCH_PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    if WATCH_FULL.replace(false) {
        refresh();
    } else {
        UI.with(|u| {
            if let Some(u) = u.borrow_mut().as_mut() {
                u.watch.extend(pending);
            }
        });
        schedule(false);
    }
    let current = CURRENT.with(|c| c.borrow().clone());
    if let Some(item) = current.filter(|i| matches!(i.kind, MediaKind::Movie | MediaKind::Episode)) {
        let item = servers::latest_watch(item);
        CURRENT.with(|c| *c.borrow_mut() = Some(item.clone()));
        detail(item, vec![]);
    }
}
pub fn refresh() {
    UI.with(|u| {
        if let Some(u) = u.borrow_mut().as_mut() {
            u.discover_seerr_key.clear();
            u.discover_seerr = None;
        }
    });
    count_library();
    update_filters();
    schedule(true);
}
fn update_filters() {
    let filters = UI.with(|u| u.borrow().as_ref().map(|u| u.filters.clone()));
    let Some(filters) = filters else { return };
    FILTERS_UPDATING.with(|updating| updating.set(true));
    for (page, filter) in filters {
        let key = if page == "discover" { prefs::get().library_filter } else { prefs::browse_state(page).source };
        let options = servers::filters_for(page);
        let selected = options.iter().position(|(id, _)| id == &key).unwrap_or(0);
        if selected == 0 && !key.is_empty() {
            if page == "discover" {
                prefs::update(|p| p.library_filter.clear());
            } else {
                prefs::update(|p| {
                    if let Some(s) = p.browse.get_mut(page) {
                        s.source.clear();
                    }
                });
            }
            UI.with(|u| {
                if let Some(u) = u.borrow_mut().as_mut()
                    && u.page == page
                {
                    u.filter.clear();
                }
            });
        }
        let names: Vec<_> = options.into_iter().map(|(_, label)| label).collect();
        let current: Vec<String> = filter
            .model()
            .map(|m| {
                (0..m.n_items())
                    .filter_map(|i| m.item(i).and_downcast::<gtk::StringObject>().map(|s| s.string().to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if current != names {
            let strings: Vec<&str> = names.iter().map(String::as_str).collect();
            filter.set_model(Some(&gtk::StringList::new(&strings)));
        }
        filter.set_selected(selected as u32);
    }
    FILTERS_UPDATING.with(|updating| updating.set(false));
}
fn clear(body: &gtk::Box) {
    while let Some(child) = body.first_child() {
        body.remove(&child);
    }
}
fn render_discover(data: crate::catalog::Home) {
    let state = UI.with(|u| {
        let mut u = u.borrow_mut();
        let u = u.as_mut()?;
        let old = std::mem::replace(&mut u.discover_data, data.clone());
        Some((
            u.discover_prompt.clone(),
            u.discover_chips.clone(),
            u.discover_seerr_parts.clone(),
            u.discover_mode.clone(),
            u.discover_genre.clone(),
            u.discover_seerr.clone(),
            u.discover_seerr_key.clone(),
            u.discover_parts.clone(),
            old,
        ))
    });
    let Some((
        prompt_box,
        chips_box,
        seerr_parts,
        mode,
        genre,
        seerr_feeds,
        seerr_key,
        parts,
        old,
    )) = state
    else {
        return;
    };

    clear(&prompt_box);
    if !crate::seerr::is_configured() && !prefs::get().seerr_prompt_dismissed {
        let banner = widgets::hbox(12);
        banner.add_css_class("seerr-prompt");
        let icon = gtk::Image::from_icon_name("network-server-symbolic");
        banner.append(&icon);
        let msg = widgets::label("Connect Seerr to discover trending titles and request movies & shows.", "");
        msg.set_hexpand(true);
        msg.set_wrap(true);
        msg.set_xalign(0.0);
        banner.append(&msg);
        let connect = gtk::Button::with_label("Connect Seerr");
        connect.add_css_class("suggested-action");
        connect.connect_clicked(|_| crate::seerr::connect_dialog());
        banner.append(&connect);
        let dismiss = gtk::Button::with_label("Dismiss");
        dismiss.connect_clicked(|_| {
            prefs::update(|p| p.seerr_prompt_dismissed = true);
            let data = UI.with(|u| u.borrow().as_ref().map(|u| u.discover_data.clone()));
            if let Some(d) = data {
                render_discover(d);
            }
        });
        banner.append(&dismiss);
        prompt_box.append(&banner);
        prompt_box.set_visible(true);
    } else {
        prompt_box.set_visible(false);
    }

    clear(&chips_box);
    let seerr_on = crate::seerr::is_configured();
    for (chip_id, label) in [
        ("all", "All"),
        ("movies", "Movies"),
        ("tv", "TV Shows"),
        ("library", "In Library"),
    ] {
        let btn = gtk::Button::with_label(label);
        if mode == chip_id {
            btn.add_css_class("active");
        }
        let target = chip_id.to_string();
        btn.connect_clicked(move |_| {
            let data = UI.with(|u| {
                let mut u = u.borrow_mut();
                let u = u.as_mut()?;
                u.discover_mode = target.clone();
                Some(u.discover_data.clone())
            });
            if let Some(d) = data {
                render_discover(d);
            }
        });
        chips_box.append(&btn);
    }
    if seerr_on {
        let genre_label = if mode == "genre" {
            genre.as_ref().map(|(_, n)| format!("Genre: {n} ▾")).unwrap_or_else(|| "Genre ▾".into())
        } else {
            "Genre ▾".into()
        };
        let genre_btn = gtk::Button::with_label(&genre_label);
        if mode == "genre" {
            genre_btn.add_css_class("active");
        }
        genre_btn.connect_clicked(|btn| {
            let Some(client) = crate::seerr::client() else { return };
            let btn_w = btn.downgrade();
            nyx_core::cmd::background(
                move || crate::seerr::all_genres_sync(&client),
                move |genres| {
                    let Some(btn) = btn_w.upgrade() else { return };
                    let entries: Vec<_> = genres
                        .into_iter()
                        .take(30)
                        .map(|g| {
                            let name = g.name.clone();
                            let id = g.id;
                            nyx_ui::menu::item(&g.name, move || {
                                let data = UI.with(|u| {
                                    let mut u = u.borrow_mut();
                                    let u = u.as_mut()?;
                                    u.discover_mode = "genre".into();
                                    u.discover_genre = Some((id, name.clone()));
                                    Some(u.discover_data.clone())
                                });
                                if let Some(d) = data {
                                    render_discover(d);
                                }
                            })
                        })
                        .collect();
                    if !entries.is_empty() {
                        nyx_ui::menu::popup_below(&btn, entries);
                    }
                },
            );
        });
        chips_box.append(&genre_btn);

        let req_btn = gtk::Button::with_label("My Requests");
        if mode == "requests" {
            req_btn.add_css_class("active");
        }
        req_btn.connect_clicked(|_| {
            let data = UI.with(|u| {
                let mut u = u.borrow_mut();
                let u = u.as_mut()?;
                u.discover_mode = "requests".into();
                Some(u.discover_data.clone())
            });
            if let Some(d) = data {
                render_discover(d);
            }
        });
        chips_box.append(&req_btn);
    }

    let wanted_key = if !seerr_on || mode == "library" {
        String::new()
    } else if mode == "genre" {
        format!("genre:{}", genre.as_ref().map(|(id, _)| *id).unwrap_or(0))
    } else {
        mode.clone()
    };

    if !wanted_key.is_empty()
        && seerr_key != wanted_key
        && let Some(client) = crate::seerr::client()
    {
            let req_key = wanted_key.clone();
            let req_mode = mode.clone();
            let req_genre = genre.as_ref().map(|(id, _)| *id).unwrap_or(0);
            UI.with(|u| {
                if let Some(u) = u.borrow_mut().as_mut() {
                    u.discover_seerr_key = req_key.clone();
                }
            });
            nyx_core::cmd::background(
                move || match req_mode.as_str() {
                    "movies" => crate::seerr::fetch_discover_movies(&client, false),
                    "tv" => crate::seerr::fetch_discover_shows(&client, false),
                    "genre" if req_genre > 0 => crate::seerr::fetch_discover_genre(&client, req_genre, false),
                    "requests" => crate::seerr::fetch_my_requests(&client, None),
                    _ => crate::seerr::fetch_discover_all(&client, false),
                },
                move |res| {
                    if let Ok(feeds) = res {
                        let current = UI.with(|u| {
                            let mut u = u.borrow_mut();
                            let u = u.as_mut()?;
                            if u.discover_seerr_key != req_key {
                                return None;
                            }
                            u.discover_seerr = Some(feeds);
                            Some(u.discover_data.clone())
                        });
                        if let Some(d) = current {
                            render_discover(d);
                        }
                    }
                },
            );
    }

    for part in &seerr_parts {
        clear(part);
        part.set_visible(false);
    }
    if !wanted_key.is_empty() && seerr_key == wanted_key
        && let Some(feeds) = seerr_feeds
    {
        let mut shelves: Vec<(&str, Vec<MediaItem>)> = Vec::new();
        if !feeds.trending.is_empty() {
            shelves.push(("Trending on Seerr", feeds.trending));
        }
        if !feeds.popular_movies.is_empty() {
            shelves.push(("Popular movies", feeds.popular_movies));
        }
        if !feeds.popular_tv.is_empty() {
            shelves.push(("Popular TV shows", feeds.popular_tv));
        }
        if !feeds.upcoming_movies.is_empty() {
            shelves.push(("Upcoming movies", feeds.upcoming_movies));
        }
        if !feeds.upcoming_tv.is_empty() {
            shelves.push(("Upcoming TV", feeds.upcoming_tv));
        }
        if !feeds.genre_movies.is_empty() {
            shelves.push(("Genre movies", feeds.genre_movies));
        }
        if !feeds.genre_tv.is_empty() {
            shelves.push(("Genre TV", feeds.genre_tv));
        }
        if !feeds.my_requests.is_empty() {
            crate::seerr::notify_fulfilled_requests(&feeds.my_requests);
            if mode == "requests" {
                let mut pending = 0usize;
                let mut processing = 0usize;
                let mut available = 0usize;
                for r in &feeds.my_requests {
                    match r.media_status {
                        nyx_seerr::SeerrMediaStatus::Available => available += 1,
                        nyx_seerr::SeerrMediaStatus::Processing | nyx_seerr::SeerrMediaStatus::PartiallyAvailable => processing += 1,
                        _ => pending += 1,
                    }
                }
                let summary = widgets::label(
                    &format!("Requests: {} total  ·  Pending: {pending}  ·  Processing: {processing}  ·  Available: {available}", feeds.my_requests.len()),
                    "dim",
                );
                summary.set_xalign(0.0);
                seerr_parts[0].append(&summary);
                seerr_parts[0].set_visible(true);
            }
            let req_items = feeds.my_requests.iter().map(crate::seerr::request_to_media_item).collect();
            shelves.push(("My requests", req_items));
        }
        for (idx, (heading, items)) in shelves.into_iter().take(seerr_parts.len()).enumerate() {
            ROWS.with(|r| {
                r.borrow_mut().remove(heading);
            });
            row(&seerr_parts[idx], heading, items, Cards::Posters, None);
        }
    }

    let show_library = matches!(mode.as_str(), "all" | "movies" | "tv" | "library");
    for (index, title, items, previous) in [
        (0, "Unwatched movies", &data.continuing, &old.continuing),
        (1, "Shows to start", &data.movies, &old.movies),
        (2, "Rediscover older movies", &data.tv, &old.tv),
    ] {
        let visible = show_library
            && match mode.as_str() {
                "movies" => index == 0 || index == 2,
                "tv" => index == 1,
                _ => true,
            };
        if visible {
            if items != previous || parts[index].first_child().is_none() {
                row(&parts[index], title, items.clone(), Cards::Posters, None);
            }
            parts[index].set_visible(!items.is_empty());
        } else {
            parts[index].set_visible(false);
        }
    }
    for (index, title) in crate::catalog::DISCOVERY_CATEGORIES.iter().enumerate() {
        let items = data.discovery.get(index).cloned().unwrap_or_default();
        let previous = old.discovery.get(index).cloned().unwrap_or_default();
        if show_library {
            if items != previous || parts[index + 3].first_child().is_none() {
                row(&parts[index + 3], title, items.clone(), Cards::Posters, None);
            }
            parts[index + 3].set_visible(!items.is_empty());
        } else {
            parts[index + 3].set_visible(false);
        }
    }
}
fn render_home(data: crate::catalog::Home) {
    let state = UI.with(|u| {
        let mut u = u.borrow_mut();
        let u = u.as_mut()?;
        let old = std::mem::replace(&mut u.home_data, data.clone());
        Some((u.home_parts.clone(), old))
    });
    let Some((parts, old)) = state else {
        return;
    };
    clear(&parts[0]);
    if !servers::any_configured() {
        let state = widgets::empty_state(
            "network-server-symbolic",
            "Your movies and shows, together.",
            "Connect Plex or Jellyfin to browse and play your library.",
            None,
        );
        // The two choices side by side under the message.
        let choices = widgets::hbox(8);
        choices.set_halign(gtk::Align::Center);
        choices.set_margin_top(8);
        let plex = gtk::Button::with_label("Connect Plex");
        plex.add_css_class("suggested-action");
        plex.connect_clicked(|_| plex::connect_dialog());
        let jellyfin = gtk::Button::with_label("Connect Jellyfin");
        jellyfin.add_css_class("suggested-action");
        jellyfin.connect_clicked(|_| crate::jellyfin::connect_dialog());
        choices.append(&plex);
        choices.append(&jellyfin);
        state.append(&choices);
        parts[0].append(&state);
    } else {
        // Only a server that needs you (offline, signed out) gets a line here; what's
        // connecting or loading shows at the sidebar's foot.
        for state in servers::connection_states().into_iter().filter(|s| !s.connected && !s.busy) {
            let line = widgets::hbox(8);
            line.add_css_class("theater-server-problem");
            let text = widgets::label(&state.message, "dim");
            text.set_wrap(true);
            text.set_hexpand(true);
            line.append(&text);
            let provider = state.provider;
            let retry = widgets::labeled_button("view-refresh-symbolic", "Try again");
            retry.connect_clicked(move |_| match provider {
                ProviderKind::Plex => plex::refresh(),
                ProviderKind::Jellyfin => crate::jellyfin::refresh(),
                ProviderKind::Seerr => crate::seerr::refresh(),
            });
            line.append(&retry);
            let login = widgets::labeled_button("network-server-symbolic", "Sign in again");
            login.connect_clicked(move |_| match provider {
                ProviderKind::Plex => plex::connect_dialog(),
                ProviderKind::Jellyfin => crate::jellyfin::connect_dialog(),
                ProviderKind::Seerr => crate::seerr::connect_dialog(),
            });
            line.append(&login);
            parts[0].append(&line);
        }
    }
    // Empty, it takes no room (the page's spacing would push the hero down).
    parts[0].set_visible(parts[0].first_child().is_some());
    if data.fresh != old.fresh || parts[1].first_child().is_none() {
        if data.fresh.first().map(|i| &i.id) != old.fresh.first().map(|i| &i.id) {
            HERO.set(0);
        }
        render_hero(&parts[1], &data);
    }
    for (index, heading, current, previous, cards, more) in [
        (2, "Continue watching", &data.continuing, &old.continuing, Cards::Stills, None),
        (3, "Recently added movies", &data.movies, &old.movies, Cards::Posters, Some(("All movies", "movies"))),
        (4, "Recently added TV", &data.tv, &old.tv, Cards::Posters, Some(("All shows", "tv"))),
    ] {
        if current != previous || (index == 4 && data.tv_new != old.tv_new) || parts[index].first_child().is_none() {
            let descriptions = if index == 4 { Some(data.tv_new.as_slice()) } else { None };
            if let Some(shelf) = row(&parts[index], heading, current.clone(), cards, descriptions) {
                if let Some((label, page)) = more {
                    shelf.set_more(label, move || window::navigate(page));
                }
                if index == 2 {
                    let n = current.len();
                    shelf.set_sub(&format!("{n} in progress"));
                }
            }
        }
    }
    let wl = crate::smart::watchlist_items();
    if !wl.is_empty() {
        if let Some(shelf) = row(&parts[5], "My List", wl, Cards::Posters, None) {
            shelf.set_more("All saved", || window::navigate("watchlist"));
        }
        parts[5].set_visible(true);
    } else {
        parts[5].set_visible(false);
    }
    clear(&parts[6]);
    let snap = crate::catalog::snapshot();
    let anchor = snap
        .iter()
        .filter_map(|g| g.sources.first())
        .filter(|i| i.watch.watched && matches!(i.kind, MediaKind::Movie | MediaKind::Series))
        .max_by_key(|i| i.watch.updated_at)
        .cloned();
    if let Some(anchor) = anchor {
        let anchor_dirs: Vec<&str> = anchor
            .metadata
            .credits
            .iter()
            .filter(|c| c.department.eq_ignore_ascii_case("Directing") || c.role.eq_ignore_ascii_case("Director"))
            .map(|c| c.name.as_str())
            .collect();
        let mut recs: Vec<MediaItem> = snap
            .iter()
            .filter_map(|g| g.sources.first())
            .filter(|i| {
                i.id != anchor.id
                    && !i.watch.watched
                    && matches!(i.kind, MediaKind::Movie | MediaKind::Series)
                    && (i.metadata.genres.iter().any(|g| anchor.metadata.genres.contains(g))
                        || i.metadata.credits.iter().any(|c| anchor_dirs.contains(&c.name.as_str())))
            })
            .take(16)
            .cloned()
            .collect();
        if !recs.is_empty() {
            recs.truncate(16);
            let heading = format!("Because you watched {}", anchor.title);
            ROWS.with(|r| r.borrow_mut().retain(|key, _| !key.starts_with("Because you watched ") || *key == heading));
            row(&parts[6], &heading, recs, Cards::Posters, None);
            parts[6].set_visible(true);
        } else {
            parts[6].set_visible(false);
        }
    } else {
        parts[6].set_visible(false);
    }
}
fn render_hero(part: &gtk::Box, data: &crate::catalog::Home) {
    clear(part);
    let index = HERO.get().min(data.fresh.len().saturating_sub(1));
    if let Some(item) = data.fresh.get(index) {
        part.append(&hero(item, data.fresh.len(), index));
    } else if servers::any_configured() && data.continuing.is_empty() && data.movies.is_empty() && data.tv.is_empty() {
        part.append(&widgets::label("Your library will appear here as it loads.", "dim"));
    }
    part.set_visible(part.first_child().is_some());
}
/// Show the `index`th new title in Home's hero.
fn show_hero(index: usize) {
    HERO.set(index);
    if let Some((part, data)) = UI.with(|u| u.borrow().as_ref().map(|u| (u.home_parts[1].clone(), u.home_data.clone()))) {
        render_hero(&part, &data);
    }
}
/// "1 h 58 min"; "52 min".
fn runtime(ms: u64) -> String {
    let minutes = ms.div_ceil(60_000);
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}
/// The score to show beside a star: IMDb's, else TMDB's, else the first out of ten.
fn star_rating(item: &MediaItem) -> Option<String> {
    let ratings = &item.metadata.ratings;
    ["imdb", "tmdb"]
        .iter()
        .find_map(|s| ratings.iter().find(|r| r.source == *s))
        .or_else(|| ratings.iter().find(|r| r.scale == 1000))
        .map(|r| format!("{:.1}", r.value as f64 / 100.0))
}
/// Where a title is: "on Plex and Jellyfin", "on Plex".
fn servers_line(item: &MediaItem) -> String {
    let providers: Vec<_> = logical_sources(item).iter().map(|s| s.id.server.provider).chain([item.id.server.provider]).collect();
    let names: Vec<_> = [(ProviderKind::Plex, "Plex"), (ProviderKind::Jellyfin, "Jellyfin")]
        .into_iter()
        .filter(|(p, _)| providers.contains(p))
        .map(|(_, name)| name)
        .collect();
    format!("on {}", names.join(" and "))
}
/// The year, length (or seasons), genre and certification, as one line.
pub(crate) fn facts_line(item: &MediaItem, genres: usize) -> String {
    let mut facts = vec![];
    if item.kind == MediaKind::Episode {
        if let Some(s) = item.season_number {
            facts.push(format!("Season {s}"));
        }
        if let Some(e) = item.episode_number {
            facts.push(format!("Episode {e}"));
        }
    }
    facts.extend(item.year.map(|y| y.to_string()));
    match item.kind {
        MediaKind::Series => {
            facts.extend(item.metadata.season_count.map(|n| format!("{n} season{}", if n == 1 { "" } else { "s" })))
        }
        MediaKind::Movie | MediaKind::Episode => facts.extend(item.duration_ms.filter(|d| *d > 0).map(runtime)),
        _ => {}
    }
    facts.extend(item.metadata.certification.clone());
    if !item.metadata.genres.is_empty() {
        facts.push(item.metadata.genres.iter().take(genres).cloned().collect::<Vec<_>>().join(", "));
    }
    facts.join(" · ")
}
fn hero(item: &MediaItem, count: usize, index: usize) -> gtk::Overlay {
    let narrow = NARROW.get();
    let height = if narrow { 230 } else { 290 };
    let art = Artwork::new(1, height, "video-display-symbolic");
    art.root.add_css_class("theater-hero");
    art.root.add_css_class("theater-hero-home");
    art.root.set_hexpand(true);
    art.root.set_halign(gtk::Align::Fill);
    art.picture.set_size_request(-1, -1);
    art.picture.set_hexpand(true);
    art.picture.set_halign(gtk::Align::Fill);
    art.placeholder.set_size_request(-1, height);
    artwork::load(&art, &item.id.server, item.backdrop.as_deref().or(item.poster.as_deref()), 1280, 720);
    let shade = widgets::vbox(0);
    shade.add_css_class("theater-hero-shade");
    shade.set_can_target(false);
    shade.set_hexpand(true);
    shade.set_vexpand(true);
    art.root.add_overlay(&shade);
    let content = widgets::vbox(6);
    content.add_css_class("theater-hero-content");
    content.set_valign(gtk::Align::End);
    content.set_halign(gtk::Align::Start);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let added = item.added_at.max(item.metadata.latest_episode_added).unwrap_or(0);
    let lead = if now - added < 7 * 86400 { "New this week" } else { "Recently added" };
    content.append(&widgets::label(&format!("{lead} · {}", servers_line(item)).to_uppercase(), "theater-eyebrow"));
    let title = widgets::label(&item.title, "theater-hero-title");
    title.set_wrap(true);
    title.set_lines(2);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_max_width_chars(28);
    content.append(&title);
    let meta = widgets::hbox(4);
    meta.add_css_class("theater-hero-meta");
    let facts = facts_line(item, 1);
    meta.append(&widgets::label(&facts, ""));
    if let Some(score) = star_rating(item) {
        if !facts.is_empty() {
            meta.append(&widgets::label("·", ""));
        }
        let star = gtk::Image::from_icon_name("starred-symbolic");
        star.add_css_class("theater-star");
        star.set_pixel_size(13);
        meta.append(&star);
        meta.append(&widgets::label(&score, ""));
    }
    content.append(&meta);
    if !narrow && !item.summary.is_empty() {
        let summary = widgets::label(&item.summary, "theater-hero-summary");
        summary.set_wrap(true);
        summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
        summary.set_lines(2);
        summary.set_max_width_chars(62);
        content.append(&summary);
    }
    let buttons = widgets::hbox(8);
    buttons.add_css_class("theater-hero-buttons");
    let play = widgets::labeled_button("media-playback-start-symbolic", if item.resume_ms() > 0 { "Resume" } else { "Play" });
    play.add_css_class("suggested-action");
    let current = item.clone();
    play.connect_clicked(move |_| {
        if !play_item(&current, false) {
            show_detail(current.clone());
        }
    });
    buttons.append(&play);
    let details = widgets::labeled_button("theater-info-symbolic", "Details");
    let current = item.clone();
    details.connect_clicked(move |_| show_detail(current.clone()));
    buttons.append(&details);
    if !narrow && matches!(item.kind, MediaKind::Movie | MediaKind::Episode) {
        let add = widgets::labeled_button("list-add-symbolic", "Add to playlist");
        let current = item.clone();
        add.connect_clicked(move |_| crate::playlists::add_dialog(vec![current.clone()]));
        buttons.append(&add);
    }
    content.append(&buttons);
    art.root.add_overlay(&content);
    if count > 1 {
        let dots = widgets::hbox(6);
        dots.add_css_class("theater-hero-dots");
        dots.set_halign(gtk::Align::End);
        dots.set_valign(gtk::Align::End);
        for n in 0..count {
            let dot = gtk::Button::new();
            dot.add_css_class("hero-dot");
            if n == index {
                dot.add_css_class("active");
            }
            dot.set_valign(gtk::Align::Center);
            let name = format!("Show new title {} of {count}", n + 1);
            dot.set_tooltip_text(Some(&name));
            dot.update_property(&[gtk::accessible::Property::Label(&name)]);
            dot.connect_clicked(move |_| show_hero(n));
            dots.append(&dot);
        }
        art.root.add_overlay(&dots);
    }
    attach_item_menu(&art.root, item, true);
    art.root
}
/// A wide still for Continue watching: how far you got and the time left.
/// A wide card; with `name`, that leads and an episode's show goes under it.
fn still_card(item: &MediaItem, name: &str) -> (gtk::Widget, impl Fn(i32) + 'static) {
    let art = Artwork::new(240, 135, "video-x-generic-symbolic");
    art.root.add_css_class("theater-still");
    let keys = match item.kind {
        MediaKind::Episode => [item.poster.clone(), item.backdrop.clone()],
        _ => [item.backdrop.clone(), item.poster.clone()],
    };
    artwork::load_keys(&art, &item.id.server, keys.into_iter().flatten().collect(), 640, 360);
    let shade = widgets::vbox(0);
    shade.add_css_class("still-shade");
    shade.set_can_target(false);
    shade.set_hexpand(true);
    shade.set_vexpand(true);
    art.root.add_overlay(&shade);
    let resuming = item.resume_ms() > 0;
    let play = gtk::Button::from_icon_name("media-playback-start-symbolic");
    play.add_css_class("still-play");
    play.set_halign(gtk::Align::End);
    play.set_valign(gtk::Align::Start);
    let action = if resuming { "Resume" } else { "Play" };
    play.set_tooltip_text(Some(action));
    play.update_property(&[gtk::accessible::Property::Label(action)]);
    let selected = item.clone();
    play.connect_clicked(move |_| {
        if selected.id.server.provider == ProviderKind::Seerr {
            if let Some(lib_item) = crate::availability::find_in_library(&selected).into_iter().next() {
                if !play_item(&lib_item, false) {
                    window::status("No playable video is available.");
                }
            } else {
                show_detail(selected.clone());
            }
            return;
        }
        if !play_item(&selected, false) {
            window::status("No playable video is available.");
        }
    });
    art.root.add_overlay(&play);
    if resuming {
        let again = gtk::Button::from_icon_name("view-refresh-symbolic");
        again.add_css_class("still-play");
        again.add_css_class("still-again");
        again.set_halign(gtk::Align::End);
        again.set_valign(gtk::Align::Start);
        again.set_margin_end(36);
        again.set_tooltip_text(Some("Play from start"));
        again.update_property(&[gtk::accessible::Property::Label("Play from start")]);
        let selected = item.clone();
        again.connect_clicked(move |_| {
            if !play_item(&selected, true) {
                window::status("No playable video is available.");
            }
        });
        art.root.add_overlay(&again);
    }
    if let Some(badge) = crate::availability::badge_for(item) {
        let lbl = gtk::Label::new(Some(badge.label));
        lbl.add_css_class("seerr-badge");
        lbl.add_css_class(badge.css_class);
        lbl.set_halign(gtk::Align::End);
        lbl.set_valign(gtk::Align::Start);
        lbl.set_margin_top(6);
        lbl.set_margin_end(6);
        lbl.set_can_target(false);
        art.root.add_overlay(&lbl);
    }
    let text = widgets::vbox(1);
    text.add_css_class("still-text");
    text.set_valign(gtk::Align::End);
    text.set_can_target(false);
    let (title, _, _) = nyx_media_model::tv::labels(item);
    let show = (!name.is_empty()).then(|| title.clone());
    let name = widgets::label(if name.is_empty() { &title } else { name }, "still-title");
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.set_max_width_chars(1);
    text.append(&name);
    let left = item
        .duration_ms
        .map(|d| d.saturating_sub(item.watch.position_ms))
        .filter(|l| *l > 0)
        .map(|l| if resuming { format!("{} left", runtime(l)) } else { runtime(l) });
    let place = match (item.season_number, item.episode_number) {
        (Some(s), Some(e)) if item.kind == MediaKind::Episode => Some(format!("S{s} · E{e}")),
        _ => item.year.map(|y| y.to_string()),
    };
    let sub = widgets::label(&show.into_iter().chain(place).chain(left).collect::<Vec<_>>().join(" · "), "still-sub");
    sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
    sub.set_max_width_chars(1);
    text.append(&sub);
    art.root.add_overlay(&text);
    if resuming {
        let progress = gtk::ProgressBar::new();
        progress.add_css_class("still-progress");
        progress.set_valign(gtk::Align::End);
        progress.set_can_target(false);
        progress.set_fraction(
            item.duration_ms.filter(|d| *d > 0).map_or(0.0, |d| (item.watch.position_ms as f64 / d as f64).clamp(0.0, 1.0)),
        );
        art.root.add_overlay(&progress);
    }
    let selected = item.clone();
    let root = art.root.downgrade();
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_PRIMARY);
    click.connect_released(move |_, _, x, y| {
        let Some(root) = root.upgrade() else { return };
        let button = root
            .pick(x, y, gtk::PickFlags::DEFAULT)
            .is_some_and(|w| w.is::<gtk::Button>() || w.ancestor(gtk::Button::static_type()).is_some());
        if !button {
            bulk_toggle_or_open(selected.clone(), root.upcast_ref());
        }
    });
    art.root.add_controller(click);
    attach_item_menu(&art.root, item, true);
    let (root, picture, placeholder) = (art.root.downgrade(), art.picture.downgrade(), art.placeholder.downgrade());
    let size = move |w: i32| {
        let h = w * 9 / 16;
        if let (Some(root), Some(picture), Some(placeholder)) = (root.upgrade(), picture.upgrade(), placeholder.upgrade()) {
            root.set_size_request(w, h);
            picture.set_size_request(w, h);
            placeholder.set_size_request(w, h);
        }
    };
    (art.root.upcast(), size)
}
#[derive(Clone, Copy, PartialEq)]
enum Cards {
    Posters,
    Stills,
}
struct HomeRow {
    shelf: crate::shelf::Shelf,
    cards: HashMap<nyx_media_model::ItemId, (MediaItem, String, gtk::Widget)>,
}
thread_local! { static ROWS: RefCell<HashMap<String, HomeRow>> = RefCell::new(HashMap::new()); }
/// Fill `body`'s row of cards, keeping the cards that haven't changed.
fn row(
    body: &gtk::Box,
    heading: &str,
    items: Vec<MediaItem>,
    style: Cards,
    descriptions: Option<&[(nyx_media_model::ItemId, String)]>,
) -> Option<crate::shelf::Shelf> {
    body.set_visible(!items.is_empty());
    ROWS.with(|rows| {
        let mut rows = rows.borrow_mut();
        let row = rows.entry(heading.into()).or_insert_with(|| {
            let shelf = match style {
                Cards::Stills => crate::shelf::Shelf::new(heading, 14, || 240),
                Cards::Posters => crate::shelf::Shelf::new(heading, 14, crate::presentation::row_width),
            };
            body.append(&shelf.root);
            HomeRow { shelf, cards: HashMap::new() }
        });
        // The part may have been emptied, or be a new window's, since the last render.
        if row.shelf.root.parent().as_ref() != Some(body.upcast_ref()) {
            row.shelf.root.unparent();
            body.append(&row.shelf.root);
        }
        let mut previous: Option<gtk::Widget> = None;
        let mut cards = HashMap::new();
        for item in items {
            let description = descriptions
                .and_then(|d| d.iter().find(|(id, _)| *id == item.id).map(|(_, text)| text.clone()))
                .unwrap_or_default();
            let old = row.cards.remove(&item.id);
            let card = if old.as_ref().is_some_and(|(old, text, _)| old == &item && text == &description) {
                old.unwrap().2
            } else {
                if let Some((_, _, old)) = old {
                    row.shelf.content.remove(&old);
                }
                let card: gtk::Widget = match style {
                    Cards::Stills => {
                        let (card, size) = still_card(&item, &description);
                        row.shelf.track(&card, size);
                        card
                    }
                    Cards::Posters => {
                        let card = shelf_poster(&row.shelf, &item, true);
                        if !description.is_empty() {
                            let caption = widgets::label(&description, "card-meta");
                            caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
                            caption.set_max_width_chars(1);
                            card.append(&caption);
                        }
                        card.upcast()
                    }
                };
                row.shelf.content.append(&card);
                card
            };
            row.shelf.content.reorder_child_after(&card, previous.as_ref());
            previous = Some(card.clone());
            cards.insert(item.id.clone(), (item, description, card));
        }
        for (_, (_, _, old)) in row.cards.drain() {
            row.shelf.content.remove(&old);
        }
        row.cards = cards;
        Some(row.shelf.clone())
    })
}
pub fn show_detail(item: MediaItem) {
    if item.id.server.provider == ProviderKind::Seerr
        && let Some(lib_item) = crate::availability::find_in_library(&item).into_iter().next()
    {
        show_detail(lib_item);
        return;
    }
    if window::page() != "details" {
        HISTORY.with(|h| h.borrow_mut().clear());
        CURRENT.with(|c| c.borrow_mut().take());
    }
    crate::metadata::prioritize(item.clone());
    let item = servers::latest_watch(item);
    CURRENT.with(|current| {
        if let Some(previous) = current.borrow_mut().replace(item.clone())
            && previous.id != item.id
        {
            HISTORY.with(|h| h.borrow_mut().push(previous));
        }
    });
    let generation = DETAIL_GENERATION.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    });
    window::navigate("details");
    if crate::smart::is_smart_collection(&item.id)
        && let Some((col, members)) = crate::smart::smart_collection_members(&item.id)
    {
        detail(col, members);
        window::status("");
        return;
    }
    detail(item.clone(), vec![]);
    if item.id.server.provider == ProviderKind::Seerr {
        let Some(client) = crate::seerr::client() else {
            window::status("Seerr is offline.");
            return;
        };
        window::status("Loading Seerr details…");
        let item_bg = item.clone();
        nyx_core::cmd::background(
            move || crate::seerr::details_bundle_sync(&client, &item_bg),
            move |res| {
                if DETAIL_GENERATION.with(|g| g.get()) != generation || window::is_closing() {
                    return;
                }
                match res {
                    Ok(bundle) => {
                        window::status("");
                        detail_seerr(bundle);
                    }
                    Err(e) => window::status(&e.to_string()),
                }
            },
        );
        return;
    }
    window::status("Loading details…");
    let client = servers::client(&item.id.server);
    let online = client.is_some();
    let id = item.id.clone();
    let started = servers::revision();
    let (send, receive) = async_channel::bounded(2);
    std::thread::spawn(move || {
        let mut cache = servers::database().ok();
        if let Some((full, children)) = cache.as_ref().and_then(|cache| cache.details(&item.id).ok().flatten())
            && send.send_blocking(Ok((full, children, true))).is_err()
        {
            return;
        }
        let result = (|| {
            let client = client.ok_or(ProviderError::Offline)?;
            let mut full = client.detail(&item.id)?;
            if full.library_id.is_empty() {
                full.library_id = item.library_id;
            }
            let mut children = vec![];
            if matches!(full.kind, MediaKind::Series | MediaKind::Season | MediaKind::Collection) {
                let mut next = None;
                loop {
                    if send.is_closed() {
                        return Err(ProviderError::Failed("Details cancelled".into()));
                    }
                    let page = client.child_page(&full.id, &full.library_id, next.as_deref())?;
                    children.extend(page.items);
                    next = page.next;
                    if children.len() > 50_000 {
                        return Err(ProviderError::InvalidResponse);
                    }
                    if next.is_none() {
                        break;
                    }
                }
                children.sort_by_key(|i| (i.season_number, i.episode_number));
            }
            if let Some(cache) = &mut cache {
                let _ = cache.save_details(&full, &children, started);
            }
            crate::metadata::store_provider_ratings(std::slice::from_ref(&full));
            Ok((full, children, false))
        })();
        let _ = send.send_blocking(result);
    });
    glib::spawn_future_local(async move {
        let mut cached = false;
        while let Ok(result) = receive.recv().await {
            if DETAIL_GENERATION.with(|g| g.get()) != generation
                || !CURRENT.with(|c| c.borrow().as_ref().is_some_and(|i| i.id == id))
                || !servers::configured(&id.server)
            {
                break;
            }
            match result {
                Ok((item, children, from_cache)) => {
                    cached |= from_cache;
                    if !from_cache {
                        servers::details_watch(&item, &children, started);
                    }
                    CURRENT.with(|c| *c.borrow_mut() = Some(item.clone()));
                    detail(item, children);
                    window::status(if from_cache {
                        if online {
                            "Showing cached details · refreshing…"
                        } else {
                            "Server is offline · showing cached details"
                        }
                    } else {
                        "Details updated"
                    });
                }
                Err(error) => {
                    window::status(&if cached { format!("{error} · showing cached details") } else { error.to_string() })
                }
            }
        }
    });
}
pub fn back() {
    DETAIL_GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    let previous = HISTORY.with(|h| h.borrow_mut().pop());
    CURRENT.with(|c| c.borrow_mut().take());
    if let Some(item) = previous {
        show_detail(item);
    } else {
        window::back_from_details();
    }
}
fn detail(mut item: MediaItem, children: Vec<MediaItem>) {
    crate::metadata::apply(&mut item);
    let item = servers::latest_watch(item);
    let rendered = (item.clone(), children.clone(), crate::metadata::personal(&item));
    if RENDERED.with(|r| r.borrow().as_ref() == Some(&rendered)) {
        return;
    }
    RENDERED.with(|r| *r.borrow_mut() = Some(rendered));
    CURRENT.with(|c| *c.borrow_mut() = Some(item.clone()));
    let ui_pages = UI.with(|u| {
        u.borrow().as_ref().map(|u| (u.details.body.clone(), u.details_stack.clone(), u.collection_page.clone()))
    });
    let Some((body, details_stack, collection_page)) = ui_pages else { return };
    if item.kind == MediaKind::Collection {
        details_stack.set_visible_child_name("collection");
        clear(&collection_page);
        let header_overlay = gtk::Overlay::new();
        header_overlay.add_css_class("theater-collection-header");
        let back = nyx_ui::media::Artwork::new(1, 164, "video-display-symbolic");
        back.root.add_css_class("theater-backdrop");
        back.root.set_hexpand(true);
        back.root.set_halign(gtk::Align::Fill);
        back.picture.set_size_request(-1, -1);
        back.picture.set_hexpand(true);
        back.placeholder.set_size_request(-1, 164);
        if crate::smart::is_smart_collection(&item.id) {
            if let Some((srv, key)) = crate::smart::smart_collection_backdrop(&item.id) {
                crate::artwork::load(&back, &srv, Some(&key), 1280, 720);
            }
        } else {
            crate::artwork::load(&back, &item.id.server, item.backdrop.as_deref().or(item.poster.as_deref()), 1280, 720);
        }
        header_overlay.set_child(Some(&back.root));
        let shade = widgets::vbox(0);
        shade.add_css_class("theater-collection-shade");
        shade.set_size_request(-1, 164);
        shade.set_can_target(false);
        header_overlay.add_overlay(&shade);

        let fg = widgets::hbox(18);
        fg.set_margin_start(24);
        fg.set_margin_end(24);
        fg.set_margin_top(16);
        fg.set_margin_bottom(16);
        fg.set_valign(gtk::Align::Center);
        let poster = nyx_ui::media::Artwork::new(88, 132, "theater-layers-symbolic");
        poster.root.add_css_class("theater-detail-poster");
        poster.root.set_valign(gtk::Align::Center);
        crate::artwork::load_poster(&poster, &item, 420, 630);
        fg.append(&poster.root);

        let info = widgets::vbox(4);
        info.set_hexpand(true);
        info.set_valign(gtk::Align::Center);
        let title_lbl = widgets::label(&item.title, "theater-collection-title");
        title_lbl.set_xalign(0.0);
        title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        info.append(&title_lbl);

        let members_watch: Vec<MediaItem> = children.into_iter().map(servers::latest_watch).collect();
        let sub_text = if item.summary.is_empty() {
            format!("{} titles", members_watch.len())
        } else {
            format!("{} titles · {}", members_watch.len(), item.summary)
        };
        let sub_lbl = widgets::label(&sub_text, "theater-collection-sub");
        sub_lbl.set_xalign(0.0);
        sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        info.append(&sub_lbl);

        let actions = widgets::hbox(8);
        actions.set_margin_top(6);
        let playable: Vec<MediaItem> = members_watch
            .iter()
            .filter(|m| matches!(m.kind, MediaKind::Movie | MediaKind::Episode) && !m.versions.is_empty())
            .cloned()
            .collect();
        let play_all = widgets::labeled_button("media-playback-start-symbolic", "Play all");
        play_all.add_css_class("suggested-action");
        play_all.set_sensitive(!playable.is_empty());
        let p_all = playable.clone();
        play_all.connect_clicked(move |_| crate::playlists::play_items(p_all.clone()));
        actions.append(&play_all);

        let shuffle = widgets::labeled_button("media-playlist-shuffle-symbolic", "Shuffle");
        shuffle.set_sensitive(playable.len() > 1);
        let p_shuf = playable;
        shuffle.connect_clicked(move |_| {
            let mut items = p_shuf.clone();
            let mut seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.subsec_nanos() as u64 | 1);
            for i in (1..items.len()).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let j = (seed as usize) % (i + 1);
                items.swap(i, j);
            }
            crate::playlists::play_items(items);
        });
        actions.append(&shuffle);

        let spacer = widgets::hbox(0);
        spacer.set_hexpand(true);
        actions.append(&spacer);

        let gp = grid("collection_contents");
        gp.root.set_vexpand(true);
        gp.root.set_hexpand(true);
        set(&gp.store, members_watch.clone());

        let sort_opts = widgets::opts(&[
            ("year_asc", "Release year ↑"),
            ("year_desc", "Release year ↓"),
            ("title", "Title (A–Z)"),
            ("rating", "Rating"),
        ]);
        let sort_dd = widgets::dropdown(&sort_opts, "year_asc");
        let store_sort = gp.store.clone();
        let base_items = Rc::new(members_watch);
        sort_dd.connect_selected_notify(move |dd| {
            let mut sorted = (*base_items).clone();
            match dd.selected() {
                1 => sorted.sort_by(|a, b| b.year.cmp(&a.year).then_with(|| a.title.cmp(&b.title))),
                2 => sorted.sort_by_key(|a| a.title.to_lowercase()),
                3 => sorted.sort_by(|a, b| {
                    let ra = a.metadata.ratings.first().map_or(0, |r| r.value);
                    let rb = b.metadata.ratings.first().map_or(0, |r| r.value);
                    rb.cmp(&ra).then_with(|| a.title.cmp(&b.title))
                }),
                _ => sorted.sort_by(|a, b| a.year.cmp(&b.year).then_with(|| a.title.cmp(&b.title))),
            }
            set(&store_sort, sorted);
        });
        actions.append(&sort_dd);
        actions.append(&gp.view_toggle);

        info.append(&actions);
        fg.append(&info);
        header_overlay.add_overlay(&fg);
        header_overlay.set_measure_overlay(&fg, true);
        collection_page.append(&header_overlay);
        collection_page.append(&gp.root);
        return;
    }
    details_stack.set_visible_child_name("standard");
    while let Some(child) = body.first_child() {
        body.remove(&child);
    }
    // Back is in the header, so the backdrop starts at the top of the page.
    let top = crate::rich_details::top(&item, NARROW.get());
    attach_item_menu(&top.root, &item, false);
    body.append(&top.root);
    detail_actions(&top, &item);
    crate::rich_details::about(&body, &item);
    crate::rich_details::television(&body, &item, &children);
    if !children.is_empty() {
        let section = widgets::vbox(10);
        section.add_css_class("theater-content-section");
        if matches!(item.kind, MediaKind::Series | MediaKind::Season) {
            section.append(&widgets::label(if item.kind == MediaKind::Series { "Seasons" } else { "Episodes" }, "shelf-title"));
        }
        let view_key = match item.kind {
            MediaKind::Collection => "collection_contents",
            MediaKind::Series => "show_contents",
            _ => "season_contents",
        };
        let gp = grid(view_key);
        gp.scroll.set_min_content_height(460);
        set(&gp.store, children.into_iter().map(servers::latest_watch).collect());
        section.append(&gp.root);
        body.append(&section);
    }
    crate::rich_details::people(&body, &item);
    crate::rich_details::related(&body, &item);
    crate::rich_details::media(&body, &logical_sources(&item));
}
/// The audio a copy carries, by its best track's codec.
fn audio_name(codecs: &[String]) -> Option<&'static str> {
    const NAMES: [(&str, &str); 9] = [
        ("truehd", "Dolby TrueHD"),
        ("eac3", "Dolby Digital Plus"),
        ("dts", "DTS"),
        ("dca", "DTS"),
        ("ac3", "Dolby Digital"),
        ("flac", "FLAC"),
        ("opus", "Opus"),
        ("aac", "AAC"),
        ("mp3", "MP3"),
    ];
    NAMES.iter().find(|(codec, _)| codecs.iter().any(|c| c.eq_ignore_ascii_case(codec))).map(|(_, name)| *name)
}
/// "4K · HDR · Dolby TrueHD" for a copy.
fn quality(version: &nyx_media_model::MediaVersion) -> String {
    let resolution = version.height.map(|h| match h {
        1600.. => "4K",
        1000.. => "1080p",
        700.. => "720p",
        _ => "SD",
    });
    let hdr = version.technical.hdr.as_deref().filter(|h| !h.eq_ignore_ascii_case("sdr"));
    [resolution, hdr, audio_name(&version.technical.audio_codecs), version.edition.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}
/// Which copy Play picks, in words: its quality, where it comes from, how it plays.
fn copy_line(item: &MediaItem, choice: &PlaybackChoice) -> String {
    let escape = |s: &str| glib::markup_escape_text(s).to_string();
    let Some((source, version)) = resolve_choice(item, choice) else {
        return escape("No copy of this edition is online right now");
    };
    let version = source.versions.iter().find(|v| v.id == version);
    let quality = version.map(quality).filter(|q| !q.is_empty()).unwrap_or_else(|| "Original".into());
    let how = match choice {
        PlaybackChoice::Automatic(_) => "plays directly",
        PlaybackChoice::Source(..) => "this copy",
    };
    format!("<span weight=\"500\">{}</span> from {} · {how}", escape(&quality), escape(&source_label(&source)))
}
fn pick_random_item(items: &[MediaItem]) -> Option<&MediaItem> {
    if items.is_empty() {
        return None;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize)
        .unwrap_or(0);
    Some(&items[nanos % items.len()])
}
/// Season and episode order, with specials (season 0) after everything else.
pub fn episode_order(e: &MediaItem) -> (bool, Option<u32>, Option<u32>) {
    (e.season_number.unwrap_or(0) == 0, e.season_number, e.episode_number)
}
fn series_episodes_sync_or_bg(series: MediaItem, queue_unwatched: bool) -> Option<Vec<MediaItem>> {
    let cached_children = RENDERED.with(|r| {
        r.borrow()
            .as_ref()
            .filter(|(parent, _, _)| parent.id == series.id)
            .map(|(_, children, _)| children.clone())
    });
    if let Some(children) = cached_children
        && children.iter().any(|c| c.kind == MediaKind::Episode)
    {
        let mut eps: Vec<_> = children.into_iter().filter(|c| c.kind == MediaKind::Episode).collect();
        eps.sort_by_key(episode_order);
        if queue_unwatched {
            let unwatched: Vec<_> = eps.into_iter().filter(|e| !e.watch.watched).collect();
            if unwatched.is_empty() {
                window::status("All episodes are already watched.");
            } else {
                crate::playlists::play_items(unwatched);
            }
            return None;
        }
        return Some(eps);
    }
    let Some(client) = servers::client(&series.id.server) else {
        window::status("Server is offline.");
        return None;
    };
    window::status(if queue_unwatched { "Loading unwatched episodes…" } else { "Picking an episode…" });
    let lib_id = series.library_id.clone();
    nyx_core::cmd::background(
        move || {
            let mut eps = Vec::new();
            let mut next = None;
            let mut seasons = Vec::new();
            loop {
                let page = client.child_page(&series.id, &lib_id, next.as_deref())?;
                for item in page.items {
                    if item.kind == MediaKind::Episode {
                        eps.push(item);
                    } else if item.kind == MediaKind::Season {
                        seasons.push(item);
                    }
                }
                next = page.next;
                if next.is_none() {
                    break;
                }
            }
            for season in seasons {
                let mut s_next = None;
                loop {
                    let page = client.child_page(&season.id, &lib_id, s_next.as_deref())?;
                    eps.extend(page.items.into_iter().filter(|i| i.kind == MediaKind::Episode));
                    s_next = page.next;
                    if s_next.is_none() {
                        break;
                    }
                }
            }
            eps.sort_by_key(episode_order);
            Ok::<_, ProviderError>(eps)
        },
        move |res| match res {
            Ok(eps) => {
                if queue_unwatched {
                    let unwatched: Vec<_> = eps.into_iter().filter(|e| !e.watch.watched).collect();
                    if unwatched.is_empty() {
                        window::status("All episodes are already watched.");
                    } else {
                        crate::playlists::play_items(unwatched);
                    }
                } else if let Some(ep) = pick_random_item(&eps) {
                    if !play_item(ep, false) {
                        window::status("No playable episode is available.");
                    }
                } else {
                    window::status("No episodes found.");
                }
            }
            Err(e) => window::status(&e.to_string()),
        },
    );
    None
}
/// Play, Trailer, Mark watched, Add to playlist and ⋯, and which copy plays.
fn detail_actions(top: &crate::rich_details::Top, item: &MediaItem) {
    let actions = &top.actions;
    let playable = matches!(item.kind, MediaKind::Movie | MediaKind::Episode) && !item.versions.is_empty();
    if matches!(item.kind, MediaKind::Series | MediaKind::Season) {
        let play = widgets::labeled_button("media-playback-start-symbolic", "Play next");
        play.add_css_class("suggested-action");
        let selected = item.clone();
        play.connect_clicked(move |_| {
            if !play_item(&selected, false) {
                window::status("No playable episode is available.");
            }
        });
        actions.append(&play);
        if item.kind == MediaKind::Series && item.id.server.provider != ProviderKind::Seerr {
            let rand_btn = widgets::labeled_button("media-playlist-shuffle-symbolic", "Random episode");
            let selected_r = item.clone();
            rand_btn.connect_clicked(move |_| {
                let eps = series_episodes_sync_or_bg(selected_r.clone(), false);
                if let Some(eps) = eps {
                    if let Some(ep) = pick_random_item(&eps) {
                        if !play_item(ep, false) {
                            window::status("No playable episode is available.");
                        }
                    } else {
                        window::status("No playable episode found.");
                    }
                }
            });
            actions.append(&rand_btn);
            let queue_btn = widgets::labeled_button("view-list-symbolic", "Queue unwatched");
            let selected_q = item.clone();
            queue_btn.connect_clicked(move |_| {
                let _ = series_episodes_sync_or_bg(selected_q.clone(), true);
            });
            actions.append(&queue_btn);
        }
        if item.kind == MediaKind::Series
            && item.id.server.provider != ProviderKind::Seerr
            && crate::seerr::is_configured()
            && crate::seerr::is_online()
            && crate::seerr::tmdb_id_of(item).is_some()
        {
            let req_missing = widgets::labeled_button("list-add-symbolic", "Request missing seasons");
            let selected = item.clone();
            req_missing.connect_clicked(move |btn| {
                let Some(client) = crate::seerr::client() else { return };
                btn.set_sensitive(false);
                let btn_w = btn.downgrade();
                let item_bg = selected.clone();
                let item_ui = selected.clone();
                nyx_core::cmd::background(
                    move || crate::seerr::details_bundle_sync(&client, &item_bg),
                    move |res| {
                        if let Some(b) = btn_w.upgrade() {
                            b.set_sensitive(true);
                        }
                        match res {
                            Ok(bundle) => {
                                crate::seerr::season_picker_dialog(&item_ui, &bundle.seasons, || {
                                    rerender_current();
                                });
                            }
                            Err(e) => window::status(&e.to_string()),
                        }
                    },
                );
            });
            actions.append(&req_missing);
        }
    }
    let choices = Rc::new(if playable { playback_choices(item) } else { vec![] });
    let version = Rc::new(Cell::new(0usize));
    let progress = |v: usize, item: &MediaItem, choices: &[(String, PlaybackChoice)]| {
        choices.get(v).is_some_and(|(_, choice)| choice_has_progress(item, choice))
    };
    if playable {
        let resume = progress(0, item, &choices);
        let play = widgets::labeled_button("media-playback-start-symbolic", if resume { "Resume" } else { "Play" });
        play.add_css_class("suggested-action");
        let (i, v, c) = (item.clone(), version.clone(), choices.clone());
        play.connect_clicked(move |_| {
            if let Some((_, choice)) = c.get(v.get()) {
                start_choice(&i, choice, false, "auto");
            }
        });
        actions.append(&play);
        let card = widgets::hbox(8);
        card.add_css_class("theater-copy");
        card.set_halign(gtk::Align::Start);
        let icon = gtk::Image::from_icon_name("video-display-symbolic");
        card.append(&icon);
        let line = widgets::label("", "theater-copy-text");
        line.set_hexpand(true);
        line.set_ellipsize(gtk::pango::EllipsizeMode::End);
        if let Some((_, choice)) = choices.first() {
            line.set_markup(&copy_line(item, choice));
        }
        card.append(&line);
        let copies = choices.iter().filter(|(_, c)| matches!(c, PlaybackChoice::Source(..))).count();
        if choices.len() > 1 && copies > 1 {
            let pick = gtk::Button::new();
            pick.add_css_class("theater-copy-pick");
            let face = widgets::hbox(6);
            face.append(&gtk::Label::new(Some(&format!("{copies} versions"))));
            face.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
            pick.set_child(Some(&face));
            pick.set_tooltip_text(Some("Choose the copy and edition that plays"));
            let play_label = play.child().and_downcast::<gtk::Box>().and_then(|b| b.last_child()).and_downcast::<gtk::Label>();
            let (i, v, c, line) = (item.clone(), version.clone(), choices.clone(), line.downgrade());
            pick.connect_clicked(move |pick| {
                let entries = c
                    .iter()
                    .enumerate()
                    .map(|(n, (label, _))| {
                        let (i, v, c, line, play_label) = (i.clone(), v.clone(), c.clone(), line.clone(), play_label.clone());
                        nyx_ui::menu::check(label, n == v.get(), move |_| {
                            v.set(n);
                            if let (Some(line), Some((_, choice))) = (line.upgrade(), c.get(n)) {
                                line.set_markup(&copy_line(&i, choice));
                            }
                            if let Some(label) = &play_label {
                                label.set_text(if progress(n, &i, &c) { "Resume" } else { "Play" });
                            }
                        })
                    })
                    .collect();
                nyx_ui::menu::popup_below(pick, entries);
            });
            card.append(&pick);
        }
        top.source.append(&card);
    }
    let provider_trailers: Vec<_> =
        item.metadata.provider_trailers.iter().filter(|t| t.versions.iter().any(|v| !v.parts.is_empty())).cloned().collect();
    let links: Vec<_> = item.metadata.trailers.iter().filter(|u| crate::metadata::safe_link(u)).take(2).cloned().collect();
    if let Some(trailer) = provider_trailers.first().cloned() {
        let button = widgets::labeled_button("theater-film-symbolic", "Trailer");
        button.set_tooltip_text(Some(&trailer.title));
        button.connect_clicked(move |_| play_trailer(&trailer));
        actions.append(&button);
    } else if let Some(url) = links.first().cloned() {
        let button = widgets::labeled_button("theater-film-symbolic", "Trailer");
        button.set_tooltip_text(Some("Watch the trailer in your browser"));
        button.connect_clicked(move |_| open_link(&url));
        actions.append(&button);
    }
    if matches!(item.kind, MediaKind::Movie | MediaKind::Episode | MediaKind::Season | MediaKind::Series) {
        actions.append(&watched_button(item));
    }
    if matches!(item.kind, MediaKind::Movie | MediaKind::Series) {
        let saved = crate::smart::is_watchlisted(&item.id);
        let wl_btn = widgets::labeled_button(
            "theater-bookmark-symbolic",
            if saved { "In My List" } else { "My List" },
        );
        wl_btn.set_tooltip_text(Some(if saved { "Remove from My List" } else { "Save to My List" }));
        let selected = item.clone();
        wl_btn.connect_clicked(move |btn| {
            let now_saved = crate::smart::toggle_watchlist(selected.clone());
            if let Some(box_w) = btn.child().and_downcast::<gtk::Box>() {
                if let Some(img) = box_w.first_child().and_downcast::<gtk::Image>() {
                    img.set_icon_name(Some("theater-bookmark-symbolic"));
                }
                if let Some(lbl) = box_w.last_child().and_downcast::<gtk::Label>() {
                    lbl.set_text(if now_saved { "In My List" } else { "My List" });
                }
            }
            btn.set_tooltip_text(Some(if now_saved { "Remove from My List" } else { "Save to My List" }));
            window::status(if now_saved { "Added to My List" } else { "Removed from My List" });
            render_watchlist();
        });
        actions.append(&wl_btn);
    }
    if matches!(item.kind, MediaKind::Movie | MediaKind::Episode) {
        let add = widgets::labeled_button("list-add-symbolic", "Add to playlist");
        add.add_css_class("ghost");
        if NARROW.get() {
            add.set_child(Some(&gtk::Image::from_icon_name("list-add-symbolic")));
            add.set_tooltip_text(Some("Add to a playlist"));
        }
        let selected = item.clone();
        add.connect_clicked(move |_| crate::playlists::add_dialog(vec![selected.clone()]));
        actions.append(&add);
    }
    if item.kind == MediaKind::Episode
        && let Some(show) = episode_show(item)
    {
        let button = widgets::labeled_button("go-up-symbolic", "Go to show");
        button.connect_clicked(move |_| show_detail(show.clone()));
        actions.append(&button);
    }
    if item.kind == MediaKind::Series {
        let sources = logical_sources(item);
        let card = widgets::hbox(8);
        card.add_css_class("theater-copy");
        card.set_halign(gtk::Align::Start);
        card.append(&gtk::Image::from_icon_name("network-server-symbolic"));
        let line = widgets::label(&format!("On {}", source_label(item)), "theater-copy-text");
        line.set_hexpand(true);
        line.set_ellipsize(gtk::pango::EllipsizeMode::End);
        card.append(&line);
        if sources.len() > 1 {
            let pick = gtk::Button::new();
            pick.add_css_class("theater-copy-pick");
            let face = widgets::hbox(6);
            face.append(&gtk::Label::new(Some(&format!("{} sources", sources.len()))));
            face.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
            pick.set_child(Some(&face));
            pick.set_tooltip_text(Some("Library source"));
            let current = item.id.clone();
            pick.connect_clicked(move |pick| {
                let entries = sources
                    .iter()
                    .map(|source| {
                        let s = source.clone();
                        let here = s.id == current;
                        nyx_ui::menu::check(&source_label(&s), here, move |_| {
                            if !here {
                                show_detail(s.clone());
                            }
                        })
                    })
                    .collect();
                nyx_ui::menu::popup_below(pick, entries);
            });
            card.append(&pick);
        }
        top.source.append(&card);
    }
    let more = nyx_ui::widgets::icon_button("view-more-horizontal-symbolic", "Play from start, copy title, refresh details");
    let (i, v, c) = (item.clone(), version.clone(), choices.clone());
    more.connect_clicked(move |more| {
        let mut entries = vec![];
        if let Some((_, choice)) = c.get(v.get()) {
            if choice_has_progress(&i, choice) {
                let (i, c, v) = (i.clone(), c.clone(), v.clone());
                entries.push(nyx_ui::menu::item("Play from start", move || {
                    if let Some((_, choice)) = c.get(v.get()) {
                        start_choice(&i, choice, true, "auto");
                    }
                }));
            }
            for (label, mode) in [("Play with Direct Play", "direct"), ("Play transcoded · 1080p", "transcode")] {
                let (i, c, v) = (i.clone(), c.clone(), v.clone());
                entries.push(nyx_ui::menu::item(label, move || {
                    if let Some((_, choice)) = c.get(v.get()) {
                        start_choice(&i, choice, false, mode);
                    }
                }));
            }
            entries.push(nyx_ui::menu::separator());
        }
        let first_shown = !provider_trailers.is_empty();
        for trailer in provider_trailers.iter().skip(1) {
            let t = trailer.clone();
            entries.push(nyx_ui::menu::item(&format!("Trailer · {}", trailer.title), move || play_trailer(&t)));
        }
        for (n, url) in links.iter().enumerate().skip(usize::from(!first_shown)) {
            let url = url.clone();
            let label = if n == 0 { "Trailer in your browser".to_string() } else { format!("Trailer {} in your browser", n + 1) };
            entries.push(nyx_ui::menu::item(&label, move || open_link(&url)));
        }
        let title = i.title.clone();
        let display = more.display();
        entries.push(nyx_ui::menu::item("Copy title", move || {
            display.clipboard().set_text(&title);
            window::status("Copied title");
        }));
        let item = i.clone();
        entries.push(nyx_ui::menu::item("Refresh details", move || show_detail(item.clone())));
        nyx_ui::menu::popup_below(more, entries);
    });
    actions.append(&more);
    top.source.set_visible(top.source.first_child().is_some());
}
fn open_link(url: &str) {
    gtk::UriLauncher::new(url).launch(window::window().as_ref(), None::<&gio::Cancellable>, |result| {
        if let Err(e) = result {
            window::status(&e.to_string());
        }
    });
}
fn logical_sources(item: &MediaItem) -> Vec<MediaItem> {
    crate::catalog::snapshot().sources(item).into_iter().filter(|i| servers::configured(&i.id.server)).collect()
}

fn source_label(item: &MediaItem) -> String {
    let provider = match item.id.server.provider {
        ProviderKind::Plex => "Plex",
        ProviderKind::Jellyfin => "Jellyfin",
        ProviderKind::Seerr => return "Seerr".to_string(),
    };
    let library = prefs::get()
        .plex
        .filter(|p| p.server == item.id.server)
        .and_then(|p| p.libraries.into_iter().find(|library| library.id == item.library_id))
        .map(|library| library.title);
    let library = library.or_else(|| {
        prefs::get()
            .jellyfin
            .filter(|p| p.server == item.id.server)
            .and_then(|p| p.libraries.into_iter().find(|l| l.id == item.library_id))
            .map(|l| l.title)
    });
    library.map(|library| format!("{provider} · {library}")).unwrap_or_else(|| provider.to_owned())
}
// The same constrained label factory as the library filter; long source names ellipsize.
pub(crate) fn fit_dropdown(dd: &gtk::DropDown) {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, row| {
        let row = row.downcast_ref::<gtk::ListItem>().expect("dropdown item");
        let label = gtk::Label::new(None);
        label.set_max_width_chars(22);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        row.set_child(Some(&label));
    });
    factory.connect_bind(|_, row| {
        let row = row.downcast_ref::<gtk::ListItem>().expect("dropdown item");
        if let (Some(value), Some(label)) =
            (row.item().and_downcast::<gtk::StringObject>(), row.child().and_downcast::<gtk::Label>())
        {
            label.set_text(&value.string());
            label.set_tooltip_text(Some(&value.string()));
        }
    });
    dd.set_factory(Some(&factory));
}
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum PlaybackChoice {
    Automatic(String),
    Source(MediaItem, String),
}
fn playback_choices(item: &MediaItem) -> Vec<(String, PlaybackChoice)> {
    let mut sources = logical_sources(item);
    sources.sort_by_key(|source| servers::client(&source.id.server).is_none());
    let mut choices = vec![];
    let mut editions = std::collections::HashSet::new();
    for source in &sources {
        for version in &source.versions {
            if version.parts.is_empty() {
                continue;
            }
            let key = edition_key(version.edition.as_deref());
            if editions.insert(key.clone()) {
                choices.push((
                    format!("Automatic · {}", version.edition.as_deref().unwrap_or("Original")),
                    PlaybackChoice::Automatic(key),
                ));
            }
        }
    }
    let mut labels = HashMap::<String, usize>::new();
    for source in sources {
        for version in &source.versions {
            if version.parts.is_empty() {
                continue;
            }
            let mut label = [
                source_label(&source),
                version.edition.clone().unwrap_or_else(|| "Original".into()),
                version.height.map(|height| format!("{height}p")).unwrap_or_default(),
                version.video_codec.clone().unwrap_or_default(),
                if version.parts.len() > 1 { format!("{} parts", version.parts.len()) } else { Default::default() },
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            let copies = labels.entry(label.clone()).or_default();
            *copies += 1;
            if *copies > 1 {
                label.push_str(&format!(" · Copy {}", copies));
            }
            choices.push((label, PlaybackChoice::Source(source.clone(), version.id.clone())));
        }
    }
    choices
}
fn resolve_choice(item: &MediaItem, choice: &PlaybackChoice) -> Option<(MediaItem, String)> {
    match choice {
        PlaybackChoice::Source(source, version) => Some((source.clone(), version.clone())),
        PlaybackChoice::Automatic(edition) => {
            let mut candidates = vec![];
            for (index, source) in logical_sources(item).into_iter().map(servers::latest_watch).enumerate() {
                for (version_index, version) in source.versions.iter().enumerate() {
                    if servers::client(&source.id.server).is_some()
                        && !version.parts.is_empty()
                        && edition_key(version.edition.as_deref()) == *edition
                    {
                        let resume = source.resume_ms() > 0;
                        let rank = (
                            std::cmp::Reverse(resume),
                            std::cmp::Reverse(if resume { source.watch.updated_at } else { None }),
                            source.id != item.id,
                            index,
                            version_index,
                        );
                        candidates.push((rank, source.clone(), version.id.clone()));
                    }
                }
            }
            candidates.into_iter().min_by_key(|(rank, _, _)| *rank).map(|(_, source, version)| (source, version))
        }
    }
}
fn choice_has_progress(item: &MediaItem, choice: &PlaybackChoice) -> bool {
    resolve_choice(item, choice).map(|(source, _)| servers::latest_watch(source)).is_some_and(|source| source.resume_ms() > 0)
}
struct Fallback {
    sources: Vec<(MediaItem, String)>,
    from_start: bool,
    mode: String,
}
thread_local! {static FALLBACK:RefCell<Option<Fallback>>=const{RefCell::new(None)};}
pub fn clear_fallback() {
    FALLBACK.with(|state| state.borrow_mut().take());
}
pub fn try_next_source(position_ms: u64) -> bool {
    let next = FALLBACK.with(|state| {
        let mut state = state.borrow_mut();
        let fallback = state.as_mut()?;
        while !fallback.sources.is_empty() {
            let (source, version) = fallback.sources.remove(0);
            if servers::client(&source.id.server).is_some() {
                return Some((source, version, fallback.from_start, fallback.mode.clone()));
            }
        }
        *state = None;
        None
    });
    if let Some((source, version, from_start, mode)) = next {
        start_playback(source, version, from_start, &mode, Some(position_ms));
        true
    } else {
        false
    }
}
fn start_choice(item: &MediaItem, choice: &PlaybackChoice, from_start: bool, mode: &str) {
    crate::playlists::clear_queue();
    window::enter_player();
    start_selected(item, choice, from_start, mode);
}
/// The episode after `episode` in its series, on the same server: the next number in
/// its season, else the first of a later season (specials, season 0, aren't next).
pub fn next_episode(episode: &MediaItem) -> Option<MediaItem> {
    episode_neighbor(episode, 1)
}

/// The episode before `episode` in its series, on the same server: the previous number
/// in its season, else the last of an earlier season (specials, season 0, aren't previous).
pub fn previous_episode(episode: &MediaItem) -> Option<MediaItem> {
    episode_neighbor(episode, -1)
}

/// Whether there's an episode to step to. The player asks several times a second, so the
/// answer is kept until the library changes.
pub fn has_neighbor(episode: &MediaItem, delta: isize) -> bool {
    type Known = (u64, nyx_media_model::ItemId, [Option<bool>; 2]);
    thread_local! { static KNOWN: RefCell<Option<Known>> = const { RefCell::new(None) }; }
    if episode.kind != MediaKind::Episode {
        return false;
    }
    let (revision, slot) = (crate::catalog::revision(), usize::from(delta > 0));
    KNOWN.with(|known| {
        let mut known = known.borrow_mut();
        if !known.as_ref().is_some_and(|(at, id, _)| *at == revision && *id == episode.id) {
            *known = Some((revision, episode.id.clone(), [None; 2]));
        }
        let answers = &mut known.as_mut().expect("just set").2;
        *answers[slot].get_or_insert_with(|| episode_neighbor(episode, delta).is_some())
    })
}
fn episode_neighbor(episode: &MediaItem, delta: isize) -> Option<MediaItem> {
    if episode.kind != MediaKind::Episode || (delta != 1 && delta != -1) {
        return None;
    }
    let series = episode.series.as_ref()?;
    let here = (episode.season_number?, episode.episode_number?);
    let candidates = servers::matching(|i| i.kind == MediaKind::Episode && i.series.as_ref() == Some(series) && i.id.server == episode.id.server)
        .into_iter()
        .filter_map(|i| Some(((i.season_number?, i.episode_number?), i)))
        .filter(|((s, _), _)| *s > 0 || here.0 == 0)
        .filter(|(at, _)| if delta > 0 { *at > here } else { *at < here });
    if delta > 0 {
        candidates.min_by_key(|(at, _)| *at).map(|(_, i)| i)
    } else {
        candidates.max_by_key(|(at, _)| *at).map(|(_, i)| i)
    }
}

/// After an episode ends: offer the next one, playing it after a countdown. False when
/// there's nothing to offer, or you've already said no.
pub fn up_next(finished: &MediaItem) -> bool {
    if !prefs::get().autoplay_next || crate::window::up_next_dismissed() {
        return false;
    }
    let Some(next) = next_episode(finished) else { return false };
    crate::window::show_up_next(next);
    true
}

fn episode_show(episode: &MediaItem) -> Option<MediaItem> {
    let series_id = episode.series.as_ref()?;
    crate::catalog::snapshot()
        .items()
        .find(|item| item.id == *series_id && item.kind == MediaKind::Series)
        .cloned()
        .or_else(|| servers::matching(|item| item.id == *series_id && item.kind == MediaKind::Series).into_iter().next())
}

fn attach_item_menu(widget: &impl IsA<gtk::Widget>, item: &MediaItem, show_details: bool) {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    let selected = item.clone();
    click.connect_pressed(move |gesture, _, x, y| {
        if let Some(anchor) = gesture.widget() {
            show_item_menu(&anchor, x, y, selected.clone(), show_details);
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    });
    widget.add_controller(click);
}

fn menu_action(popover: &gtk::Popover, menu: &gtk::Box, label: &str, action: impl Fn() + 'static) {
    let button = gtk::Button::with_label(label);
    button.add_css_class("flat");
    button.add_css_class("menu-item");
    if let Some(label) = button.child().and_downcast::<gtk::Label>() {
        label.set_xalign(0.0);
    }
    let popover = popover.clone();
    button.connect_clicked(move |_| {
        popover.popdown();
        action();
    });
    menu.append(&button);
}

fn show_item_menu(anchor: &gtk::Widget, x: f64, y: f64, item: MediaItem, show_details: bool) {
    let popover = gtk::Popover::new();
    popover.set_has_arrow(false);
    popover.set_parent(anchor);
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.add_css_class("menu-popover");
    let menu = widgets::vbox(2);
    menu.add_css_class("theater-item-menu");
    popover.set_child(Some(&menu));
    let weak_anchor = anchor.downgrade();
    popover.connect_closed(move |popover| {
        let popover = popover.clone();
        let weak_anchor = weak_anchor.clone();
        glib::idle_add_local_once(move || {
            if weak_anchor.upgrade().is_some() {
                popover.unparent();
            }
        });
    });
    if item.id.server.provider == ProviderKind::Seerr && crate::availability::find_in_library(&item).is_empty() {
        if item.kind == MediaKind::Movie
            && let Some(tmdb_id) = crate::seerr::tmdb_id_of(&item)
        {
            let title = item.title.clone();
            let it = item.clone();
            menu_action(&popover, &menu, "Request movie", move || {
                let title_req = title.clone();
                let title_ok = title.clone();
                let it_cb = it.clone();
                crate::seerr::request_movie_async(tmdb_id, title_req, move |res| match res {
                    Ok(_) => {
                        window::status(&format!("Requested {title_ok}"));
                        if current().is_some_and(|c| c.id == it_cb.id) {
                            show_detail(it_cb);
                        }
                    }
                    Err(e) => window::status(&e),
                });
            });
        } else if item.kind == MediaKind::Series {
            let it = item.clone();
            menu_action(&popover, &menu, "Request seasons…", move || {
                show_detail(it.clone());
            });
        }
    } else if matches!(item.kind, MediaKind::Movie | MediaKind::Episode | MediaKind::Series | MediaKind::Season) {
        let label = if item.kind == MediaKind::Series || item.kind == MediaKind::Season {
            "Play next"
        } else if item.resume_ms() > 0 {
            "Resume"
        } else {
            "Play"
        };
        let selected = item.clone();
        menu_action(&popover, &menu, label, move || {
            if !play_item(&selected, false) {
                window::status("No playable video is available.");
            }
        });
        if item.resume_ms() > 0 && matches!(item.kind, MediaKind::Movie | MediaKind::Episode) {
            let selected = item.clone();
            menu_action(&popover, &menu, "Play from start", move || {
                if !play_item(&selected, true) {
                    window::status("No playable video is available.");
                }
            });
        }
        if matches!(item.kind, MediaKind::Movie | MediaKind::Episode) {
            let selected = item.clone();
            menu_action(&popover, &menu, "Add to playlist…", move || {
                crate::playlists::add_dialog(vec![selected.clone()]);
            });
        }
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let watched = item.watch.watched;
        let selected = item.clone();
        menu_action(&popover, &menu, if watched { "Mark unwatched" } else { "Mark watched" }, move || {
            set_watched(&selected, !watched);
        });
        if matches!(item.kind, MediaKind::Movie | MediaKind::Series) {
            let saved = crate::smart::is_watchlisted(&item.id);
            let selected_wl = item.clone();
            menu_action(&popover, &menu, if saved { "Remove from My List" } else { "Add to My List" }, move || {
                let now_saved = crate::smart::toggle_watchlist(selected_wl.clone());
                window::status(if now_saved { "Added to My List" } else { "Removed from My List" });
                render_watchlist();
            });
        }
    }
    if show_details {
        let selected = item.clone();
        menu_action(
            &popover,
            &menu,
            if item.kind == MediaKind::Collection { "Open collection" } else { "Show details" },
            move || {
                show_detail(selected.clone());
            },
        );
    }
    if item.kind == MediaKind::Episode
        && let Some(show) = episode_show(&item)
    {
        menu_action(&popover, &menu, "Go to show", move || show_detail(show.clone()));
    }
    let display = anchor.display();
    menu_action(&popover, &menu, "Copy title", move || {
        display.clipboard().set_text(&item.title);
        window::status("Copied title");
    });
    popover.popup();
}

/// A button that marks `item` watched or unwatched on its server (a series or season
/// with all its episodes; the server does that).
fn watched_button(item: &MediaItem) -> gtk::Button {
    let watched = item.watch.watched;
    let b = widgets::labeled_button(
        if watched { "edit-undo-symbolic" } else { "object-select-symbolic" },
        if watched { "Mark unwatched" } else { "Mark watched" },
    );
    let item = item.clone();
    b.connect_clicked(move |b| {
        b.set_sensitive(false);
        set_watched(&item, !watched);
    });
    b
}

/// Mark `item` watched (or not) on its server, then update the library with what the
/// server reports.
pub fn set_watched(item: &MediaItem, watched: bool) {
    let Some(client) = servers::client(&item.id.server) else {
        window::status("This server is offline. Reconnect to change watch state.");
        return;
    };
    let (id, library) = (item.id.clone(), item.library_id.clone());
    let revision = servers::revision();
    let state = nyx_media_model::WatchState { position_ms: 0, watched, updated_at: None };
    nyx_core::cmd::background(
        move || {
            let mut result = client.apply_watch(&id, &state)?;
            if result.library_id.is_empty() {
                result.library_id = library;
            }
            if let Ok(cache) = servers::database() {
                let _ = cache.record_playback(&result, revision);
            }
            Ok::<_, ProviderError>(result)
        },
        move |result| match result {
            Ok(item) => {
                window::status(if watched { "Marked watched" } else { "Marked unwatched" });
                servers::playback_watch(item, revision);
                rerender_current();
                if window::page() == "watchlist" {
                    render_watchlist();
                }
            }
            Err(e) => window::status(&e.to_string()),
        },
    );
}

/// Play `item` with its first playable source, from the start or resuming; false when
/// none is online. (Nyx Assistant's `theater.play`.)
pub fn play_item(item: &MediaItem, from_start: bool) -> bool {
    if item.kind == MediaKind::Series {
        return crate::control::next_up(item).is_some_and(|episode| play_item(&episode, from_start));
    }
    if item.kind == MediaKind::Season {
        let mut episodes = crate::catalog::snapshot().episodes(&item.id);
        episodes.sort_by_key(|e| e.episode_number);
        let next = episodes
            .iter()
            .filter(|e| e.resume_ms() > 0)
            .max_by_key(|e| e.watch.updated_at)
            .cloned()
            .or_else(|| episodes.into_iter().find(|e| !e.watch.watched));
        return next.is_some_and(|episode| play_item(&episode, from_start));
    }
    crate::playlists::clear_queue();
    match playback_choices(item).first() {
        Some((_, choice)) if resolve_choice(item, choice).is_some() => {
            window::enter_player();
            start_selected(item, choice, from_start, "auto");
            true
        }
        _ => false,
    }
}

/// Play what follows, or a playlist's entry, wherever you are: full screen if you're
/// watching, in the mini-player if you're browsing.
pub fn play_queued(item: &MediaItem) -> bool {
    if let Some((_, choice)) = playback_choices(item).first()
        && resolve_choice(item, choice).is_some()
    {
        start_selected(item, choice, false, "auto");
        return true;
    }
    false
}
/// The last title started, so a failed one can be tried again.
#[derive(Clone)]
struct Retry {
    item: MediaItem,
    choice: PlaybackChoice,
    from_start: bool,
    mode: String,
    /// It played before failing, so trying again picks up where it stopped.
    opened: bool,
}
thread_local! {static RETRY:RefCell<Option<Retry>>=const{RefCell::new(None)};}
pub fn forget_retry() {
    RETRY.with(|r| r.borrow_mut().take());
}
pub fn can_retry() -> bool {
    RETRY.with(|r| r.borrow().is_some())
}
pub fn playback_opened() {
    RETRY.with(|r| {
        if let Some(r) = r.borrow_mut().as_mut() {
            r.opened = true;
        }
    });
}
pub fn retry() {
    if let Some(r) = RETRY.with(|r| r.borrow().clone()) {
        start_selected(&r.item, &r.choice, r.from_start && !r.opened, &r.mode);
    }
}
fn start_selected(item: &MediaItem, choice: &PlaybackChoice, from_start: bool, mode: &str) {
    clear_fallback();
    RETRY.with(|r| {
        *r.borrow_mut() =
            Some(Retry { item: item.clone(), choice: choice.clone(), from_start, mode: mode.into(), opened: false })
    });
    if let Some((source, version)) = resolve_choice(item, choice) {
        if let PlaybackChoice::Automatic(edition) = choice {
            let mut remaining = vec![];
            for candidate in logical_sources(item) {
                for candidate_version in &candidate.versions {
                    if edition_key(candidate_version.edition.as_deref()) == *edition
                        && !candidate_version.parts.is_empty()
                        && (candidate.id != source.id || candidate_version.id != version)
                    {
                        remaining.push((candidate.clone(), candidate_version.id.clone()));
                    }
                }
            }
            remaining.truncate(63);
            FALLBACK.with(|state| *state.borrow_mut() = Some(Fallback { sources: remaining, from_start, mode: mode.into() }));
        }
        start_playback(source, version, from_start, mode, None);
    } else {
        window::playback_failed("No playable source is available for this edition.");
    }
}
fn start_playback(item: MediaItem, version: String, from_start: bool, choice: &str, resume: Option<u64>) {
    let item = servers::latest_watch(item);
    let Some(client) = servers::client(&item.id.server) else {
        window::playback_failed("This source is offline. Reconnect or choose another source.");
        return;
    };
    if client.server_id() != &item.id.server {
        window::playback_failed("The selected source is offline. Choose another source.");
        return;
    }
    let Some(request_id) = window::begin_playback_request(item.id.server.clone(), &item.title) else { return };
    window::status(&format!("Opening {} video…", client.label()));
    let resume_ms = resume.unwrap_or(if from_start { 0 } else { item.resume_ms() });
    let mode = if choice == "transcode" { PlaybackMode::Transcode } else { PlaybackMode::Direct };
    let auto_transcode = choice == "auto";
    let (c, i, selected) = (client.clone(), item.clone(), version.clone());
    let quality = crate::playback::conversion_quality();
    let audio = prefs::for_series(&item).as_ref().and_then(crate::playback::audio_language);
    nyx_core::cmd::background(
        move || {
            let resolve = |mode| {
                c.resolve(PlaybackRequest {
                    burn_subtitle: None,
                    quality,
                    audio: audio.clone(),
                    item: i.id.clone(),
                    version_id: selected.clone(),
                    position_ms: resume_ms.saturating_sub(3000),
                    mode,
                })
            };
            match resolve(mode) {
                Err(_) if auto_transcode && mode == PlaybackMode::Direct => resolve(PlaybackMode::Transcode),
                result => result,
            }
        },
        move |result| match result {
            Ok(source) => window::play_remote(source, item, client, resume_ms, version, auto_transcode, request_id),
            Err(e) => {
                if window::accepts_playback_request(request_id) && !try_next_source(resume_ms) {
                    window::playback_failed(&e.to_string());
                }
            }
        },
    );
}

pub fn scroll_edge(top: bool) {
    UI.with(|u| {
        let u = u.borrow();
        let Some(u) = u.as_ref() else { return };
        let scroll = match u.page.as_str() {
            "home" => &u.home_scroll,
            "discover" => &u.discover_scroll,
            other => match u.grids.get(other) {
                Some(gp) => gp.active_scroll(),
                None => return,
            },
        };
        let adj = scroll.vadjustment();
        let target = if top { 0.0 } else { (adj.upper() - adj.page_size()).max(0.0) };
        crate::alpha_rail::scroll_to(scroll, target);
    });
}

pub fn set_browse(page: &str, mut state: crate::browse::State) {
    if page != "collections" {
        state.source.clear();
    }
    prefs::update(|p| {
        p.browse.insert(page.into(), state.clone());
    });
    UI.with(|u| {
        if let Some(u) = u.borrow_mut().as_mut() {
            if u.page == page {
                u.filter = if page == "collections" { state.source } else { String::new() };
                u.sort = state.sort;
            }
            if let Some(gp) = u.grids.get(page) {
                gp.scroll_top_pending.set(true);
                gp.active_scroll().vadjustment().set_value(0.0);
            }
        }
    });
    crate::rating_index::ensure(page, &prefs::browse_state(page).sort);
    refresh_grids();
}
pub fn current() -> Option<MediaItem> {
    CURRENT.with(|c| c.borrow().clone())
}
pub fn rerender_current() {
    let Some(prev) = current() else { return };
    if prev.id.server.provider == ProviderKind::Seerr {
        return;
    }
    let mut item = servers::latest_watch(prev.clone());
    crate::metadata::apply(&mut item);
    let personal = crate::metadata::personal(&item);
    let changed = RENDERED.with(|r| {
        r.borrow()
            .as_ref()
            .is_none_or(|(old_item, _, old_personal)| old_item != &item || *old_personal != personal)
    });
    if changed && window::page() == "details" {
        RENDERED.with(|r| r.borrow_mut().take());
        show_detail_cached(item);
    }
}

fn detail_seerr(bundle: nyx_seerr::SeerrDetailBundle) {
    let mut item = bundle.item;
    crate::metadata::apply(&mut item);
    RENDERED.with(|r| *r.borrow_mut() = Some((item.clone(), vec![], crate::metadata::personal(&item))));
    CURRENT.with(|c| *c.borrow_mut() = Some(item.clone()));
    let ui_pages = UI.with(|u| u.borrow().as_ref().map(|u| (u.details.body.clone(), u.details_stack.clone())));
    let Some((body, details_stack)) = ui_pages else { return };
    details_stack.set_visible_child_name("standard");
    while let Some(child) = body.first_child() {
        body.remove(&child);
    }
    let top = crate::rich_details::top(&item, NARROW.get());
    attach_item_menu(&top.root, &item, false);
    body.append(&top.root);
    let action_state =
        crate::availability::resolve_action_state(&[], bundle.media_info.as_ref(), &bundle.seasons);
    let add_cancel = |actions: &gtk::Box, req_id: Option<u64>, it: &MediaItem| {
        if let Some(req_id) = req_id {
            let cancel = widgets::labeled_button("edit-delete-symbolic", "Cancel request");
            let it = it.clone();
            cancel.connect_clicked(move |b| {
                b.set_sensitive(false);
                let bw = b.downgrade();
                let it = it.clone();
                crate::seerr::cancel_request_async(req_id, move |res| {
                    if let Some(b) = bw.upgrade() {
                        b.set_sensitive(true);
                    }
                    match res {
                        Ok(()) => {
                            window::status("Request cancelled");
                            show_detail(it);
                        }
                        Err(e) => window::status(&e),
                    }
                });
            });
            actions.append(&cancel);
        }
    };
    match action_state {
        crate::availability::ActionState::Requestable => {
            if item.kind == MediaKind::Movie
                && let Some(tmdb_id) = crate::seerr::tmdb_id_of(&item)
            {
                let btn = widgets::labeled_button("list-add-symbolic", "Request");
                btn.add_css_class("suggested-action");
                let it = item.clone();
                btn.connect_clicked(move |b| {
                    b.set_sensitive(false);
                    let bw = b.downgrade();
                    let it = it.clone();
                    crate::seerr::request_movie_async(tmdb_id, it.title.clone(), move |res| {
                        if let Some(b) = bw.upgrade() {
                            b.set_sensitive(true);
                        }
                        match res {
                            Ok(_) => {
                                window::status(&format!("Requested {}", it.title));
                                show_detail(it);
                            }
                            Err(e) => window::status(&e),
                        }
                    });
                });
                top.actions.append(&btn);
            } else if item.kind == MediaKind::Series {
                let btn = widgets::labeled_button("list-add-symbolic", "Request seasons…");
                btn.add_css_class("suggested-action");
                let it = item.clone();
                let seasons = bundle.seasons.clone();
                btn.connect_clicked(move |_| {
                    let it2 = it.clone();
                    crate::seerr::season_picker_dialog(&it, &seasons, move || {
                        show_detail(it2.clone());
                    });
                });
                top.actions.append(&btn);
            }
        }
        crate::availability::ActionState::PartiallyAvailable { missing_seasons, pending_request_id } => {
            let pill = widgets::label("Partially available", "seerr-badge partial");
            pill.set_valign(gtk::Align::Center);
            top.actions.append(&pill);
            if !missing_seasons.is_empty() {
                let btn = widgets::labeled_button("list-add-symbolic", "Request missing seasons…");
                btn.add_css_class("suggested-action");
                let it = item.clone();
                let seasons = bundle.seasons.clone();
                btn.connect_clicked(move |_| {
                    let it2 = it.clone();
                    crate::seerr::season_picker_dialog(&it, &seasons, move || {
                        show_detail(it2.clone());
                    });
                });
                top.actions.append(&btn);
            }
            add_cancel(&top.actions, pending_request_id, &item);
        }
        crate::availability::ActionState::PendingApproval { request_id } => {
            let pill = widgets::label("Pending approval", "seerr-badge requested");
            pill.set_valign(gtk::Align::Center);
            top.actions.append(&pill);
            add_cancel(&top.actions, request_id, &item);
        }
        crate::availability::ActionState::ApprovedProcessing { request_id, label } => {
            let pill = widgets::label(&label, "seerr-badge processing");
            pill.set_valign(gtk::Align::Center);
            top.actions.append(&pill);
            add_cancel(&top.actions, request_id, &item);
        }
        crate::availability::ActionState::RequestProblem { request_id, label } => {
            let pill = widgets::label(label, "seerr-badge partial");
            pill.set_valign(gtk::Align::Center);
            top.actions.append(&pill);
            add_cancel(&top.actions, request_id, &item);
        }
        crate::availability::ActionState::Available => {}
    }
    crate::rich_details::about(&body, &item);
    crate::rich_details::people(&body, &item);
    if !bundle.recommendations.is_empty() {
        detail_row(&body, "Recommended", bundle.recommendations);
    }
}
fn show_detail_cached(mut item: MediaItem) {
    crate::metadata::apply(&mut item);
    CURRENT.with(|c| *c.borrow_mut() = Some(item.clone()));
    let id = item.id.clone();
    let generation = DETAIL_GENERATION.with(|g| g.get());
    nyx_core::cmd::background(
        move || {
            servers::database()
                .ok()
                .and_then(|db| db.details(&id).ok().flatten())
                .map(|(_, children)| children)
                .unwrap_or_default()
        },
        move |children| {
            if DETAIL_GENERATION.with(|g| g.get()) == generation
                && CURRENT.with(|c| c.borrow().as_ref().is_some_and(|i| i.id == item.id))
                && window::page() == "details"
            {
                detail(item, children);
            }
        },
    );
}
pub fn detail_row(body: &gtk::Box, title: &str, items: Vec<MediaItem>) {
    if items.is_empty() {
        return;
    }
    let shelf = crate::shelf::Shelf::new(title, 14, crate::presentation::row_width);
    shelf.root.add_css_class("theater-content-section");
    for item in items.into_iter().take(24) {
        let card = shelf_poster(&shelf, &item, false);
        shelf.content.append(&card);
    }
    body.append(&shelf.root);
}
pub fn detail_generation() -> u64 {
    DETAIL_GENERATION.with(|g| g.get())
}
pub fn begin_person() -> Option<(gtk::Box, u64)> {
    RENDERED.with(|r| r.borrow_mut().take());
    DETAIL_GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    if let Some(item) = CURRENT.with(|c| c.borrow_mut().take()) {
        HISTORY.with(|h| h.borrow_mut().push(item));
    }
    let body = UI.with(|u| u.borrow().as_ref().map(|u| u.details.body.clone()))?;
    clear(&body);
    window::navigate("details");
    Some((body, detail_generation()))
}

pub fn play_trailer(item: &MediaItem) {
    if !play_item(item, false) {
        window::status("This trailer is unavailable from the current server.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn specials_come_after_every_season() {
        let episode = |season: u32, number: u32| {
            serde_json::from_value::<MediaItem>(serde_json::json!({
                "id": {"server": {"provider": "plex", "id": "s"}, "id": format!("{season}-{number}")},
                "library_id": "1", "kind": "episode", "title": "", "summary": "",
                "season_number": season, "episode_number": number,
                "external_ids": {}, "versions": [], "watch": {"position_ms": 0, "watched": false},
            }))
            .unwrap()
        };
        let mut all = [episode(0, 1), episode(2, 1), episode(1, 2), episode(1, 1)];
        all.sort_by_key(episode_order);
        let order: Vec<_> = all.iter().map(|e| (e.season_number.unwrap(), e.episode_number.unwrap())).collect();
        assert_eq!(order, [(1, 1), (1, 2), (2, 1), (0, 1)]);
    }
}
