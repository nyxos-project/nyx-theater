//! Right-edge A–Z quick-jump rail modeled on Nexus TV's LibraryPage alpha rail.
use crate::browse;
use gtk::{gdk, glib, prelude::*};
use nyx_media_model::MediaItem;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

pub fn letters(descending: bool) -> Vec<char> {
    let mut out = Vec::with_capacity(27);
    if descending {
        out.extend(('A'..='Z').rev());
        out.push('#');
    } else {
        out.push('#');
        out.extend('A'..='Z');
    }
    out
}

pub fn build_index(items: &[MediaItem], descending: bool) -> (Vec<char>, HashMap<char, u32>) {
    let order = letters(descending);
    let mut map = HashMap::new();
    for (idx, item) in items.iter().enumerate() {
        let bucket = browse::alpha_bucket(&item.title);
        map.entry(bucket).or_insert(idx as u32);
    }
    (order, map)
}

pub fn nearest_index(order: &[char], map: &HashMap<char, u32>, target: char) -> Option<u32> {
    if let Some(&idx) = map.get(&target) {
        return Some(idx);
    }
    let pos = order.iter().position(|&c| c == target)?;
    for &c in &order[pos + 1..] {
        if let Some(&idx) = map.get(&c) {
            return Some(idx);
        }
    }
    for &c in order[..pos].iter().rev() {
        if let Some(&idx) = map.get(&c) {
            return Some(idx);
        }
    }
    None
}

#[derive(Clone)]
pub struct AlphaRail {
    pub root: gtk::Box,
    state: Rc<RefCell<RailState>>,
}

struct RailState {
    order: Vec<char>,
    map: HashMap<char, u32>,
    buttons: HashMap<char, gtk::Button>,
    active: Option<char>,
    on_jump: Rc<dyn Fn(u32)>,
}

impl AlphaRail {
    pub fn new(on_jump: impl Fn(u32) + 'static) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 1);
        root.add_css_class("theater-alpha-rail");
        root.set_halign(gtk::Align::End);
        root.set_valign(gtk::Align::Center);
        root.set_margin_end(6);
        root.set_visible(false);

        let state = Rc::new(RefCell::new(RailState {
            order: letters(false),
            map: HashMap::new(),
            buttons: HashMap::new(),
            active: None,
            on_jump: Rc::new(on_jump),
        }));

        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        let jump_at = {
            let root = root.downgrade();
            let state = state.clone();
            move |y: f64| {
                let Some(root) = root.upgrade() else { return };
                let h = root.height() as f64;
                if h <= 0.0 {
                    return;
                }
                let s = state.borrow();
                if s.order.is_empty() {
                    return;
                }
                let ratio = (y / h).clamp(0.0, 0.9999);
                let slot = (ratio * s.order.len() as f64) as usize;
                let letter = s.order[slot.min(s.order.len() - 1)];
                if let Some(idx) = nearest_index(&s.order, &s.map, letter) {
                    let on_jump = s.on_jump.clone();
                    drop(s);
                    on_jump(idx);
                }
            }
        };
        let jump_start = jump_at.clone();
        let drag_start_y = Rc::new(std::cell::Cell::new(0.0));
        let start_y = drag_start_y.clone();
        drag.connect_drag_begin(move |_, _, y| {
            start_y.set(y);
            jump_start(y);
        });
        drag.connect_drag_update(move |_, _, dy| {
            jump_at(drag_start_y.get() + dy);
        });
        root.add_controller(drag);

        Self { root, state }
    }

    pub fn update(&self, items: &[MediaItem], visible: bool, descending: bool) {
        if !visible || items.len() < 15 {
            self.root.set_visible(false);
            return;
        }
        let (order, map) = build_index(items, descending);
        while let Some(child) = self.root.first_child() {
            self.root.remove(&child);
        }
        let mut s = self.state.borrow_mut();
        s.buttons.clear();
        let on_jump = s.on_jump.clone();
        for &letter in &order {
            let btn = gtk::Button::with_label(&letter.to_string());
            btn.add_css_class("flat");
            btn.set_focus_on_click(false);
            let idx = nearest_index(&order, &map, letter);
            if !map.contains_key(&letter) {
                btn.add_css_class("empty");
            }
            btn.set_tooltip_text(Some(&format!("Jump to {letter}")));
            if let Some(target_idx) = idx {
                let on_jump = on_jump.clone();
                btn.connect_clicked(move |_| on_jump(target_idx));
            } else {
                btn.set_sensitive(false);
            }
            self.root.append(&btn);
            s.buttons.insert(letter, btn);
        }
        s.order = order;
        s.map = map;
        let first_letter = items.first().map(|i| browse::alpha_bucket(&i.title));
        drop(s);
        self.set_active(first_letter);
        self.root.set_visible(true);
    }

    pub fn set_active(&self, letter: Option<char>) {
        let mut s = self.state.borrow_mut();
        if s.active == letter {
            return;
        }
        if let Some(prev) = s.active
            && let Some(btn) = s.buttons.get(&prev)
        {
            btn.remove_css_class("active");
        }
        s.active = letter;
        if let Some(next) = letter
            && let Some(btn) = s.buttons.get(&next)
        {
            btn.add_css_class("active");
        }
    }
}

pub fn attach_jump_top(overlay: &gtk::Overlay, scroll: &gtk::ScrolledWindow) -> gtk::Button {
    let btn = gtk::Button::from_icon_name("go-up-symbolic");
    btn.add_css_class("theater-jump-top");
    btn.set_tooltip_text(Some("Back to top"));
    btn.update_property(&[gtk::accessible::Property::Label("Back to top")]);
    btn.set_halign(gtk::Align::End);
    btn.set_valign(gtk::Align::End);
    btn.set_margin_end(20);
    btn.set_margin_bottom(20);
    btn.set_visible(false);
    btn.set_focus_on_click(false);

    let vadj = scroll.vadjustment();
    let weak_btn = btn.downgrade();
    vadj.connect_value_changed(move |adj| {
        if let Some(btn) = weak_btn.upgrade() {
            btn.set_visible(adj.value() > 400.0);
        }
    });

    let scroll_weak = scroll.downgrade();
    btn.connect_clicked(move |_| {
        if let Some(scroll) = scroll_weak.upgrade() {
            scroll_to(&scroll, 0.0);
        }
    });

    overlay.add_overlay(&btn);
    btn
}

pub fn scroll_to(scroll: &gtk::ScrolledWindow, target: f64) {
    let adj = scroll.vadjustment();
    let end = target.clamp(adj.lower(), (adj.upper() - adj.page_size()).max(adj.lower()));
    if crate::prefs::get().reduce_motion {
        adj.set_value(end);
        return;
    }
    let start = adj.value();
    if (start - end).abs() < 1.0 {
        adj.set_value(end);
        return;
    }
    let begun = std::cell::Cell::new(None::<i64>);
    scroll.add_tick_callback(move |_, clock| {
        let now = clock.frame_time();
        let t0 = begun.get().unwrap_or(now);
        begun.set(Some(t0));
        let t = ((now - t0) as f64 / 220_000.0).min(1.0);
        adj.set_value(start + (end - start) * (1.0 - (1.0 - t).powi(3)));
        if t >= 1.0 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyx_media_model::{ExternalIds, ItemId, MediaKind, ProviderKind, ServerId, WatchState};

    fn item(title: &str) -> MediaItem {
        MediaItem {
            id: ItemId { server: ServerId { provider: ProviderKind::Plex, id: "s".into() }, id: title.into() },
            library_id: "1".into(),
            kind: MediaKind::Movie,
            title: title.into(),
            tv: Default::default(),
            metadata: Default::default(),
            summary: String::new(),
            year: None,
            external_ids: ExternalIds::default(),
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
    fn builds_ascending_and_descending_alpha_indices() {
        let asc = vec![item("2001: A Space Odyssey"), item("Alien"), item("The Matrix"), item("Zorro")];
        let (order, map) = build_index(&asc, false);
        assert_eq!(order[0], '#');
        assert_eq!(order[1], 'A');
        assert_eq!(map.get(&'#'), Some(&0));
        assert_eq!(map.get(&'A'), Some(&1));
        assert_eq!(map.get(&'M'), Some(&2));
        assert_eq!(map.get(&'Z'), Some(&3));
        assert_eq!(nearest_index(&order, &map, 'B'), Some(2));

        let desc: Vec<_> = asc.into_iter().rev().collect();
        let (order_d, map_d) = build_index(&desc, true);
        assert_eq!(order_d[0], 'Z');
        assert_eq!(order_d[26], '#');
        assert_eq!(map_d.get(&'Z'), Some(&0));
        assert_eq!(map_d.get(&'#'), Some(&3));
    }
}
