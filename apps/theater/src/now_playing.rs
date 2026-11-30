//! Media Player's shared controls, wired to Theater's player session.
use crate::{playback::Playback, prefs, widgets, window};
use gtk::{gdk, glib, prelude::*};
use nyx_media_model::{MediaItem, MediaKind};
use nyx_playback::controls::{self, OsdControls, SeekWidgets, choice, fill_menu};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

/// Touchpad seeking: seconds per unit of horizontal scroll.
const SECS_PER_UNIT: f64 = 0.3;

#[derive(Default)]
struct Swipe {
    active: bool,
    /// Some(true) when seeking sideways, Some(false) for volume.
    sideways: Option<bool>,
    dx: f64,
    dy: f64,
    start_pos: f64,
    start_vol: f64,
    target: f64,
    last_seek: Option<Instant>,
    generation: u32,
}

fn finish_swipe(player: &Rc<RefCell<Playback>>, swipe: &RefCell<Swipe>) {
    let s = std::mem::take(&mut *swipe.borrow_mut());
    if s.active && s.sideways == Some(true) && player.borrow().has_video() {
        player.borrow().seek(s.target);
    }
    swipe.borrow_mut().generation = s.generation;
}

fn on_swipe(player: &Rc<RefCell<Playback>>, swipe: &Rc<RefCell<Swipe>>, flash: &Rc<dyn Fn(&str)>, dx: f64, dy: f64) {
    {
        let mut s = swipe.borrow_mut();
        if !s.active {
            *s = Swipe {
                active: true,
                start_pos: player.borrow().position,
                start_vol: prefs::get().volume,
                generation: s.generation,
                ..Default::default()
            };
        }
        s.dx += dx;
        s.dy += dy;
        if s.sideways.is_none() && (s.dx.abs() > 6.0 || s.dy.abs() > 6.0) {
            s.sideways = Some(s.dx.abs() >= s.dy.abs());
        }
    }
    let (sideways, sdx, sdy, start_pos, start_vol, last) = {
        let s = swipe.borrow();
        (s.sideways, s.dx, s.dy, s.start_pos, s.start_vol, s.last_seek)
    };
    match sideways {
        Some(true) if player.borrow().has_video() => {
            let dir = if prefs::get().swipe_reverse { 1.0 } else { -1.0 };
            let d = player.borrow().duration();
            let target = (start_pos + dir * sdx * SECS_PER_UNIT).clamp(0.0, if d > 0.5 { d - 0.5 } else { f64::MAX });
            swipe.borrow_mut().target = target;
            let delta = target - start_pos;
            let sign = if delta >= 0.0 { "+" } else { "−" };
            flash(&format!("{sign}{} · {}", controls::time(delta.abs()), controls::time(target)));
            if last.is_none_or(|t| t.elapsed() > Duration::from_millis(150)) {
                swipe.borrow_mut().last_seek = Some(Instant::now());
                player.borrow().seek_fast(target);
            }
        }
        Some(false) => {
            let v = (start_vol - sdy * 0.004).clamp(0.0, 1.0);
            player.borrow().set_volume(v);
            flash(&format!("Volume {:.0}%", v * 100.0));
        }
        _ => {}
    }
    // Finish shortly after the fingers stop, in case no scroll-end comes.
    let g = {
        let mut s = swipe.borrow_mut();
        s.generation = s.generation.wrapping_add(1);
        s.generation
    };
    let (p, sw) = (player.clone(), swipe.clone());
    glib::timeout_add_local_once(Duration::from_millis(300), move || {
        if sw.borrow().generation == g {
            finish_swipe(&p, &sw);
        }
    });
}

fn osd_labels(title: &str, media: Option<&MediaItem>) -> (String, String) {
    match media {
        Some(item) if item.kind == MediaKind::Episode => {
            let code = match (item.season_number, item.episode_number) {
                (Some(s), Some(e)) => format!("S{s} · E{e}"),
                (Some(s), None) => format!("S{s}"),
                (None, Some(e)) => format!("E{e}"),
                (None, None) => String::new(),
            };
            let show = item.tv.series_title.as_deref().filter(|s| !s.is_empty());
            match show {
                Some(show) => {
                    let episode = (!item.title.is_empty() && item.title != show).then_some(item.title.as_str());
                    let sub = [(!code.is_empty()).then_some(code.as_str()), episode]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · ");
                    (show.to_string(), sub)
                }
                None => (title.to_string(), code),
            }
        }
        Some(item) => (item.title.clone(), item.year.map(|y| y.to_string()).unwrap_or_default()),
        None => (title.to_string(), String::new()),
    }
}

pub fn build(player: &Rc<RefCell<Playback>>) -> gtk::Overlay {
    controls::install_icons();
    let overlay = gtk::Overlay::new();
    overlay.add_css_class("player-stage");
    overlay.set_vexpand(true);
    overlay.set_hexpand(true);
    overlay.set_overflow(gtk::Overflow::Hidden);
    // Holds the keyboard focus on this page so Space reaches the player, not the search field.
    overlay.set_focusable(true);
    let picture = gtk::Picture::for_paintable(&nyx_playback::video::paintable());
    picture.set_content_fit(gtk::ContentFit::Contain);
    picture.set_can_shrink(true);
    picture.set_hexpand(true);
    picture.set_vexpand(true);
    picture.add_css_class("video-surface");
    overlay.set_child(Some(&picture));
    let top = widgets::vbox(2);
    top.add_css_class("osd-top");
    top.set_valign(gtk::Align::Start);
    let title = widgets::label("", "osd-title");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let subtitle = widgets::label("", "osd-subtitle");
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
    top.append(&title);
    top.append(&subtitle);
    overlay.add_overlay(&top);

    let flash_label = widgets::label("", "osd-flash");
    flash_label.add_css_class("mono");
    flash_label.set_halign(gtk::Align::Center);
    flash_label.set_valign(gtk::Align::Start);
    flash_label.set_can_target(false);
    flash_label.set_visible(false);
    overlay.add_overlay(&flash_label);
    let flash_gen = Rc::new(Cell::new(0_u32));
    let flash: Rc<dyn Fn(&str)> = {
        let label = flash_label.clone();
        let generation = flash_gen.clone();
        Rc::new(move |text: &str| {
            if !label.is_mapped() {
                return;
            }
            label.set_text(text);
            label.set_visible(true);
            let g = generation.get().wrapping_add(1);
            generation.set(g);
            let (label, generation) = (label.clone(), generation.clone());
            glib::timeout_add_local_once(Duration::from_millis(1100), move || {
                if generation.get() == g {
                    label.set_visible(false);
                }
            });
        })
    };

    let seek = SeekWidgets::new();
    let options = prefs::get();
    let controls = OsdControls::new(&seek.root, options.volume, 1.0, options.muted);
    controls.audio.set_tooltip_text(Some("Audio track"));
    controls.shape.set_tooltip_text(Some("Picture: shape and fill"));
    controls.speed.set_tooltip_text(Some("Speed"));
    controls.prev.connect_clicked(|_| crate::playlists::advance(-1));
    controls.next.connect_clicked(|_| crate::playlists::advance(1));
    controls.prev.set_sensitive(false);
    controls.next.set_sensitive(false);
    overlay.add_overlay(&controls.root);
    for (button, action) in [(&controls.play, 0), (&controls.back, 1), (&controls.fwd, 2), (&controls.mute, 3)] {
        let p = player.clone();
        button.connect_clicked(move |_| {
            let p = p.borrow();
            match action {
                0 => p.toggle(),
                1 => p.seek_by(-(prefs::get().seek_seconds as f64)),
                2 => p.seek_by(prefs::get().seek_seconds as f64),
                _ => p.toggle_mute(),
            }
        });
    }
    controls.full.connect_clicked(|_| window::toggle_fullscreen());
    let p = player.clone();
    controls.close.connect_clicked(move |_| {
        p.borrow_mut().close();
        window::leave_fullscreen();
        window::navigate("home");
    });
    let p = player.clone();
    controls.volume.connect_change_value(move |_, _, value| {
        p.borrow().set_volume(value);
        glib::Propagation::Proceed
    });
    let dragging = Rc::new(Cell::new(0_u32));
    let last_preview = Rc::new(Cell::new(None::<std::time::Instant>));
    let d = dragging.clone();
    let p = player.clone();
    let pos = seek.pos.clone();
    let preview = last_preview.clone();
    seek.seek.connect_change_value(move |_, _, value| {
        let generation = d.get().wrapping_add(1);
        d.set(generation);
        pos.set_text(&controls::time(value));
        if preview.get().is_none_or(|last| last.elapsed() >= Duration::from_millis(40)) {
            p.borrow().seek_fast(value);
            preview.set(Some(std::time::Instant::now()));
        }
        let (d, p) = (d.clone(), p.clone());
        glib::timeout_add_local_once(Duration::from_millis(150), move || {
            if d.get() == generation {
                d.set(0);
                p.borrow().seek(value);
            }
        });
        glib::Propagation::Proceed
    });
    let release = gtk::GestureClick::new();
    let (d, p, scale) = (dragging.clone(), player.clone(), seek.seek.clone());
    release.connect_released(move |_, _, _, _| {
        if d.get() != 0 {
            d.set(0);
            p.borrow().seek(scale.value());
        }
    });
    seek.seek.add_controller(release);
    let click = gtk::GestureClick::new();
    click.connect_released(|_, _, _, _| prefs::update(|p| p.time_left = !p.time_left));
    seek.dur.add_controller(click);

    let p = player.clone();
    fill_menu(&controls.speed, move |content, pop| {
        content.append(&widgets::label("SPEED", "popover-heading"));
        for speed in [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
            let (p, pop) = (p.clone(), pop.clone());
            let selected = (p.borrow().number("speed") - speed).abs() < 0.01;
            content.append(&choice(&format!("{speed}×"), if speed == 1.0 { "normal" } else { "" }, selected, move || {
                p.borrow().set_number("speed", speed);
                pop.popdown();
            }));
        }
        content.append(&widgets::label("SEEK JUMP", "popover-heading"));
        for seconds in [5, 10, 30, 60] {
            let pop = pop.clone();
            content.append(&choice(&format!("{seconds} seconds"), "", prefs::get().seek_seconds == seconds, move || {
                prefs::update(|p| p.seek_seconds = seconds);
                pop.popdown();
            }));
        }
    });
    for (button, kind, heading, property) in
        [(&controls.audio, "audio", "SOUND", "aid"), (&controls.subs, "sub", "SUBTITLES", "sid")]
    {
        let p = player.clone();
        fill_menu(button, move |content, pop| {
            content.append(&widgets::label(heading, "popover-heading"));
            let tracks = p.borrow().tracks.as_array().cloned().unwrap_or_default();
            let tracks: Vec<_> = tracks.iter().filter(|t| t["type"].as_str() == Some(kind)).collect();
            if kind == "sub" {
                let selected = !p.borrow().subtitles_burned() && !tracks.iter().any(|t| t["selected"].as_bool() == Some(true));
                let (p, pop) = (p.clone(), pop.clone());
                content.append(&choice("Off", "", selected, move || {
                    p.borrow_mut().choose_track(property, "no");
                    pop.popdown();
                }));
            }
            let external = if kind == "sub" { p.borrow().subtitle_options() } else { vec![] };
            if tracks.is_empty() && external.is_empty() {
                content.append(&widgets::label(if kind == "audio" { "No sound" } else { "No subtitles" }, "dim"));
            }
            for (id, title, language, selected) in external {
                let (p, pop) = (p.clone(), pop.clone());
                content.append(&choice(&title, &language, selected, move || {
                    crate::playback::Playback::select_external_subtitle(&p, id);
                    pop.popdown();
                }));
            }
            for track in tracks {
                let id = track["id"].as_i64().unwrap_or_default().to_string();
                let label =
                    track["title"].as_str().or(track["lang"].as_str()).map(String::from).unwrap_or_else(|| format!("Track {id}"));
                let selected = track["selected"].as_bool().unwrap_or(false);
                let (p, pop) = (p.clone(), pop.clone());
                content.append(&choice(&label, track["codec"].as_str().unwrap_or_default(), selected, move || {
                    p.borrow_mut().choose_track(property, &id);
                    pop.popdown();
                }));
            }
        });
    }
    let p = player.clone();
    fill_menu(&controls.chapters, move |content, pop| {
        content.append(&widgets::label("CHAPTERS", "popover-heading"));
        let chapters = p.borrow().chapters.as_array().cloned().unwrap_or_default();
        let current = chapters.iter().rposition(|c| c["time"].as_f64().unwrap_or_default() <= p.borrow().position + 0.5);
        for (index, chapter) in chapters.iter().enumerate() {
            let time = chapter["time"].as_f64().unwrap_or_default();
            let title = chapter["title"].as_str().map(String::from).unwrap_or_else(|| format!("Chapter {}", index + 1));
            let (p, pop) = (p.clone(), pop.clone());
            content.append(&choice(&title, &controls::time(time), current == Some(index), move || {
                p.borrow().seek(time);
                pop.popdown();
            }));
        }
    });
    let fill = Rc::new(Cell::new(false));
    let (p, pic) = (player.clone(), picture.clone());
    fill_menu(&controls.shape, move |content, pop| {
        content.append(&widgets::label("SHAPE", "popover-heading"));
        for (ratio, label) in [("-1", "As made"), ("16:9", "16:9"), ("4:3", "4:3"), ("2.35:1", "2.35:1"), ("1:1", "Square")] {
            let (p, pop) = (p.clone(), pop.clone());
            content.append(&choice(label, "", false, move || {
                p.borrow().set_string("video-aspect-override", ratio);
                pop.popdown();
            }));
        }
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let (fill, pic, pop) = (fill.clone(), pic.clone(), pop.clone());
        content.append(&choice("Fill the window", "crop", fill.get(), move || {
            fill.set(!fill.get());
            pic.set_content_fit(if fill.get() { gtk::ContentFit::Cover } else { gtk::ContentFit::Contain });
            pop.popdown();
        }));
    });
    let weak = Rc::downgrade(player);
    let subtitle_player = Rc::downgrade(player);
    let (surface, panel) = (overlay.clone(), controls.root.clone());
    let place_subs: Rc<dyn Fn(bool)> = Rc::new(move |shown| {
        let Some(p) = subtitle_player.upgrade() else { return };
        let p = p.borrow();
        let (vw, vh) = (p.number("dwidth"), p.number("dheight"));
        let (w, h) = (surface.width() as f64, surface.height() as f64);
        let top = panel.compute_bounds(&surface).map(|b| b.y() as f64);
        let position = if let (Some(top), true) = (top, shown && vw > 0.0 && vh > 0.0 && w > 0.0 && h > 0.0) {
            let shown_h = vh * (w / vw).min(h / vh);
            let overlap = (h + shown_h) / 2.0 - top;
            100.0 - if overlap > 0.0 { (overlap + 16.0) / shown_h * 100.0 } else { 0.0 }
        } else {
            100.0
        };
        p.set_number("sub-pos", position.clamp(50.0, 100.0));
    });
    let (sleep, sleep_left) = crate::inhibit::install_button(player);
    if let Some(row) = controls.full.parent() {
        sleep_left.insert_before(&row, Some(&controls.full));
        sleep.insert_before(&row, Some(&controls.full));
    }
    let wake = controls::install_autohide(
        &overlay,
        &top,
        &controls.root,
        vec![
            controls.chapters.clone(),
            controls.shape.clone(),
            controls.speed.clone(),
            controls.audio.clone(),
            controls.subs.clone(),
            sleep.clone(),
        ],
        Rc::new(move || {
            weak.upgrade().is_some_and(|p| {
                let p = p.borrow();
                p.loaded && !p.paused
            })
        }),
        place_subs,
    );
    let p = player.clone();
    overlay.connect_unmap(move |_| p.borrow().set_number("sub-pos", 100.0));
    let click = gtk::GestureClick::new();
    let p = player.clone();
    let toggled = Rc::new(Cell::new(false));
    let t = toggled.clone();
    click.connect_pressed(move |g, n, _, _| {
        if n == 2 {
            if t.replace(false) {
                p.borrow().toggle();
            }
            window::toggle_fullscreen();
            g.set_state(gtk::EventSequenceState::Claimed);
        }
    });
    let p = player.clone();
    click.connect_released(move |_, n, _, _| {
        let first = n == 1 && p.borrow().loaded;
        toggled.set(first);
        if first {
            p.borrow().toggle();
        }
    });
    picture.add_controller(click);

    // Touchpad: sideways seeks, up/down sets the volume. A mouse wheel
    // changes the volume, or skips when tilted.
    let swipe: Rc<RefCell<Swipe>> = Rc::default();
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    let (p, sw, w, f) = (player.clone(), swipe.clone(), wake.clone(), flash.clone());
    scroll.connect_scroll(move |c, dx, dy| {
        w();
        if c.unit() == gdk::ScrollUnit::Wheel {
            if dy != 0.0 {
                let v = (prefs::get().volume - dy * 0.05).clamp(0.0, 1.0);
                p.borrow().set_volume(v);
                f(&format!("Volume {:.0}%", v * 100.0));
            } else if dx != 0.0 && p.borrow().has_video() {
                let delta = prefs::get().seek_seconds as f64 * dx.signum();
                p.borrow().seek_by(delta);
                let sign = if delta >= 0.0 { "+" } else { "−" };
                f(&format!("{sign}{}", controls::time(delta.abs())));
            }
            return glib::Propagation::Stop;
        }
        on_swipe(&p, &sw, &f, dx, dy);
        glib::Propagation::Stop
    });
    let (p, sw) = (player.clone(), swipe.clone());
    scroll.connect_scroll_end(move |_| finish_swipe(&p, &sw));
    overlay.add_controller(scroll);

    let weak_player = Rc::downgrade(player);
    let weak_overlay = overlay.downgrade();
    let last_paused = Cell::new(true);
    let last_heading = RefCell::new((String::new(), String::new()));
    let last_chapters = RefCell::new(serde_json::Value::Null);
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let (Some(player), Some(overlay)) = (weak_player.upgrade(), weak_overlay.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        // Nothing to update while the player page isn't on screen.
        if !overlay.is_mapped() {
            return glib::ControlFlow::Continue;
        }
        let p = player.borrow();
        controls.prev.set_sensitive(crate::playlists::can_step(-1));
        controls.next.set_sensitive(crate::playlists::can_step(1));
        let options = prefs::get();
        controls.root.set_visible(!p.title.is_empty());
        top.set_visible(!p.title.is_empty());
        let heading = osd_labels(&p.title, p.media());
        let changed_title = *last_heading.borrow() != heading;
        if changed_title {
            title.set_text(&heading.0);
            subtitle.set_text(&heading.1);
            subtitle.set_visible(!heading.1.is_empty());
            *last_heading.borrow_mut() = heading;
        }
        let playing = p.loaded && !p.paused;
        crate::inhibit::set_playing(playing);
        crate::inhibit::refresh_button(&sleep, &sleep_left);
        controls.play.set_icon_name(if playing { "media-playback-pause-symbolic" } else { "media-playback-start-symbolic" });
        controls.play.set_tooltip_text(Some(if playing { "Pause (Space)" } else { "Play (Space)" }));
        controls.mute.set_icon_name(controls::volume_icon(options.volume, options.muted));
        controls.mute.set_tooltip_text(Some(if options.muted { "Unmute (M)" } else { "Mute (M)" }));
        if (controls.volume.value() - options.volume).abs() > 0.005 {
            controls.volume.set_value(options.volume);
        }
        controls.chapters.set_visible(p.chapters.as_array().is_some_and(|c| !c.is_empty()));
        let has_subs =
            !p.subtitle_options().is_empty() || p.tracks.as_array().is_some_and(|ts| ts.iter().any(|t| t["type"] == "sub"));
        if has_subs {
            controls.subs.remove_css_class("dim");
        } else {
            controls.subs.add_css_class("dim");
        }
        if *last_chapters.borrow() != p.chapters {
            seek.seek.clear_marks();
            if let Some(chapters) = p.chapters.as_array() {
                for c in chapters {
                    if let Some(t) = c["time"].as_f64().filter(|t| *t > 0.5) {
                        seek.seek.add_mark(t, gtk::PositionType::Bottom, None);
                    }
                }
            }
            *last_chapters.borrow_mut() = p.chapters.clone();
        }
        let duration = p.duration();
        if (seek.seek.adjustment().upper() - duration.max(1.0)).abs() > 0.5 {
            seek.seek.set_range(0.0, duration.max(1.0));
        }
        seek.seek.set_sensitive(p.loaded && duration > 0.0);
        if dragging.get() == 0 {
            let pos = {
                let s = swipe.borrow();
                if s.active && s.sideways == Some(true) { s.target } else { p.position }
            };
            seek.seek.set_value(pos);
            seek.pos.set_text(&controls::time(pos));
        }
        seek.dur.set_text(&if options.time_left && duration > 0.0 {
            format!("−{}", controls::time(duration - p.position))
        } else {
            controls::time(duration)
        });
        let speed = p.number("speed");
        controls.speed_label.set_text(&if (speed - 1.0).abs() > 0.001 && speed > 0.0 {
            format!("{speed}×")
        } else {
            String::new()
        });
        if let Some(w) = window::window() {
            controls.full.set_icon_name(if w.is_fullscreen() { "view-restore-symbolic" } else { "view-fullscreen-symbolic" });
        }
        // Drop the borrow before wake queries playback through the shared callback.
        let changed = last_paused.replace(p.paused) != p.paused || changed_title;
        drop(p);
        if changed {
            wake();
        }
        glib::ControlFlow::Continue
    });
    overlay
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyx_media_model::{ExternalIds, ItemId, Metadata, ProviderKind, ServerId, TvContext, WatchState};

    fn sample(kind: MediaKind, title: &str) -> MediaItem {
        MediaItem {
            id: ItemId { server: ServerId { provider: ProviderKind::Plex, id: "s".into() }, id: "1".into() },
            library_id: "1".into(),
            kind,
            title: title.into(),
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
            tv: TvContext::default(),
            metadata: Metadata::default(),
        }
    }

    #[test]
    fn osd_labels_show_season_and_episode_for_tv() {
        let mut ep = sample(MediaKind::Episode, "Ozymandias");
        ep.tv.series_title = Some("Breaking Bad".into());
        ep.season_number = Some(5);
        ep.episode_number = Some(14);
        assert_eq!(osd_labels("Ozymandias", Some(&ep)), ("Breaking Bad".into(), "S5 · E14 · Ozymandias".into()));

        ep.tv.series_title = None;
        assert_eq!(osd_labels("Ozymandias", Some(&ep)), ("Ozymandias".into(), "S5 · E14".into()));

        let mut movie = sample(MediaKind::Movie, "Dune");
        movie.year = Some(2021);
        assert_eq!(osd_labels("Dune", Some(&movie)), ("Dune".into(), "2021".into()));

        assert_eq!(osd_labels("clip.mp4", None), ("clip.mp4".into(), String::new()));
    }
}
