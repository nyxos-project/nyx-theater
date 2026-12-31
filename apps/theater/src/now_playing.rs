//! Media Player's shared controls, wired to Theater's player session.
use crate::{playback::Playback, prefs, widgets, window};
use gtk::{gdk, glib, prelude::*};
use nyx_media_model::{ConversionQuality, MarkerKind, MediaItem, MediaKind};
use nyx_playback::controls::{self, OsdControls, SeekWidgets, choice, fill_menu};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

thread_local! {
    static SKIP_TRIGGER: RefCell<Option<Rc<dyn Fn() -> bool>>> = const { RefCell::new(None) };
    static STATS_TOGGLE: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// What the player page shows.
#[derive(Clone, PartialEq, Debug)]
pub enum Stage {
    /// The video, with its controls.
    Playing,
    /// A title the server is still preparing.
    Loading(String),
    /// Why it couldn't play.
    Failed(String),
}
type ShowStage = Rc<dyn Fn(&Stage)>;
type Flash = Rc<dyn Fn(&str)>;
thread_local! {
    static STAGE: RefCell<Stage> = const { RefCell::new(Stage::Playing) };
    static SHOW_STAGE: RefCell<Option<ShowStage>> = const { RefCell::new(None) };
    static FLASH: RefCell<Option<Flash>> = const { RefCell::new(None) };
    static LAYERS: RefCell<Option<(Vec<gtk::MenuButton>, glib::WeakRef<gtk::Box>)>> = const { RefCell::new(None) };
}
pub fn set_stage(stage: Stage) {
    if STAGE.with(|s| s.replace(stage.clone())) == stage {
        return;
    }
    let show = SHOW_STAGE.with(|s| s.borrow().clone());
    if let Some(show) = show {
        show(&stage);
    }
}
/// Whether the loading or error screen is over the video.
pub fn covered() -> bool {
    STAGE.with(|s| *s.borrow() != Stage::Playing)
}
/// Say briefly, over the video, what a key just did.
pub fn flash(text: &str) {
    let flash = FLASH.with(|f| f.borrow().clone());
    if let Some(flash) = flash {
        flash(text);
    }
}
/// Close the open menu, else the queue; false when neither is open.
pub fn close_layer() -> bool {
    LAYERS.with(|l| {
        let l = l.borrow();
        let Some((menus, drawer)) = l.as_ref() else { return false };
        if let Some(menu) = menus.iter().find(|m| m.is_active()) {
            menu.popdown();
            return true;
        }
        drawer.upgrade().filter(|d| d.is_visible()).is_some_and(|d| {
            d.set_visible(false);
            true
        })
    })
}
/// Whether the keyboard is in the queue at the side.
pub fn drawer_focused() -> bool {
    let focus = window::window().and_then(|w| gtk::prelude::GtkWindowExt::focus(&w));
    let drawer = LAYERS.with(|l| l.borrow().as_ref().and_then(|(_, d)| d.upgrade()));
    matches!((focus, drawer), (Some(f), Some(d)) if d.is_visible() && f.is_ancestor(&d))
}
pub fn seek_by(player: &Rc<RefCell<Playback>>, delta: f64) {
    let p = player.borrow();
    if !p.has_video() {
        return;
    }
    let target = (p.position + delta).clamp(0.0, p.duration().max(0.0));
    p.seek_by(delta);
    flash(&format!("{}{} · {}", if delta < 0.0 { "−" } else { "+" }, controls::time(delta.abs()), controls::time(target)));
}
/// Move to the next audio or subtitle track; subtitles go through Off.
pub fn cycle_track(player: &Rc<RefCell<Playback>>, kind: &str) {
    let streams = if kind == "audio" { player.borrow().conversion_audio().to_vec() } else { vec![] };
    if streams.len() > 1 {
        let next = next_track(streams.iter().position(|s| s.selected), streams.len(), false).unwrap_or(0);
        player.borrow_mut().choose_conversion_audio(streams[next].id);
        flash(&streams[next].title);
        return;
    }
    let (tracks, sidecars) = {
        let p = player.borrow();
        let tracks: Vec<_> = p
            .tracks
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"].as_str() == Some(kind))
            .map(|t| (t["id"].as_i64().unwrap_or_default(), track_label(t), t["selected"].as_bool() == Some(true)))
            .collect();
        (tracks, if kind == "sub" { p.sidecar_subtitles() } else { vec![] })
    };
    let count = tracks.len() + sidecars.len();
    if count == 0 || (kind == "audio" && count == 1) {
        flash(if kind == "sub" { "No subtitles" } else { "No other audio tracks" });
        return;
    }
    let Some(next) = next_track(tracks.iter().position(|t| t.2), count, kind == "sub") else {
        player.borrow_mut().choose_track("sid", "no");
        flash("Subtitles off");
        return;
    };
    if let Some((id, label, _)) = tracks.get(next) {
        player.borrow_mut().choose_track(if kind == "sub" { "sid" } else { "aid" }, &id.to_string());
        flash(label);
    } else if let Some((id, label)) = sidecars.get(next - tracks.len()) {
        Playback::choose_external_subtitle(player, *id);
        flash(label);
    }
}
/// The track after `current`; None turns the kind off (only subtitles can be).
fn next_track(current: Option<usize>, count: usize, can_be_off: bool) -> Option<usize> {
    match current {
        None => Some(0),
        Some(i) if i + 1 < count => Some(i + 1),
        Some(_) if can_be_off => None,
        Some(_) => Some(0),
    }
}
fn track_label(track: &serde_json::Value) -> String {
    track["title"]
        .as_str()
        .or(track["lang"].as_str())
        .map(String::from)
        .unwrap_or_else(|| format!("Track {}", track["id"].as_i64().unwrap_or_default()))
}

/// Skip the intro or credits if that's on offer; false when it isn't.
pub fn trigger_skip() -> bool {
    let skip = SKIP_TRIGGER.with(|cb| cb.borrow().clone());
    skip.is_some_and(|f| f())
}

pub fn toggle_stats() {
    STATS_TOGGLE.with(|cb| {
        if let Some(f) = cb.borrow().as_ref() {
            f();
        }
    });
}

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
    let heading_row = widgets::hbox(12);
    let leave = nyx_ui::widgets::icon_button("go-previous-symbolic", "Back to browsing (Esc)");
    leave.add_css_class("osd-button");
    leave.set_valign(gtk::Align::Center);
    leave.set_focus_on_click(false);
    leave.connect_clicked(|_| window::leave_player());
    heading_row.append(&leave);
    let names = widgets::vbox(2);
    names.set_hexpand(true);
    names.append(&title);
    names.append(&subtitle);
    heading_row.append(&names);
    top.append(&heading_row);
    overlay.add_overlay(&top);

    let flash_label = widgets::label("", "osd-flash");
    flash_label.add_css_class("mono");
    flash_label.set_halign(gtk::Align::Center);
    flash_label.set_valign(gtk::Align::Start);
    flash_label.set_can_target(false);
    flash_label.set_visible(false);
    overlay.add_overlay(&flash_label);
    let spinner = gtk::Spinner::new();
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    spinner.set_size_request(40, 40);
    spinner.set_can_target(false);
    spinner.set_visible(false);
    overlay.add_overlay(&spinner);

    let stats_hud = gtk::Label::new(None);
    stats_hud.add_css_class("theater-stats-hud");
    stats_hud.set_halign(gtk::Align::Start);
    stats_hud.set_valign(gtk::Align::Start);
    stats_hud.set_margin_top(68);
    stats_hud.set_margin_start(20);
    stats_hud.set_xalign(0.0);
    stats_hud.set_can_target(false);
    stats_hud.set_visible(false);
    overlay.add_overlay(&stats_hud);

    let skip_pill = widgets::hbox(4);
    skip_pill.add_css_class("theater-skip-pill");
    skip_pill.set_halign(gtk::Align::End);
    skip_pill.set_valign(gtk::Align::End);
    skip_pill.set_margin_end(24);
    skip_pill.set_margin_bottom(96);
    skip_pill.set_visible(false);
    let skip_btn = gtk::Button::with_label("Skip Intro");
    skip_btn.add_css_class("suggested-action");
    skip_btn.set_focus_on_click(false);
    let skip_cancel = nyx_ui::widgets::icon_button("window-close-symbolic", "Cancel auto-skip");
    skip_cancel.set_focus_on_click(false);
    skip_pill.append(&skip_btn);
    skip_pill.append(&skip_cancel);
    overlay.add_overlay(&skip_pill);

    let drawer = widgets::vbox(10);
    drawer.add_css_class("theater-drawer");
    drawer.set_halign(gtk::Align::End);
    drawer.set_valign(gtk::Align::Fill);
    drawer.set_visible(false);
    let drawer_head = widgets::hbox(8);
    let drawer_title = widgets::label("Up Next & Queue", "shelf-title");
    drawer_title.set_hexpand(true);
    let drawer_close = nyx_ui::widgets::icon_button("window-close-symbolic", "Close drawer");
    let dw = drawer.downgrade();
    drawer_close.connect_clicked(move |_| {
        if let Some(d) = dw.upgrade() {
            d.set_visible(false);
        }
    });
    drawer_head.append(&drawer_title);
    drawer_head.append(&drawer_close);
    drawer.append(&drawer_head);
    let drawer_list = widgets::vbox(4);
    let drawer_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(&drawer_list)
        .build();
    drawer.append(&drawer_scroll);
    overlay.add_overlay(&drawer);
    let flash_gen = Rc::new(Cell::new(0_u32));
    let flash: Rc<dyn Fn(&str)> = {
        let label = flash_label.clone();
        let generation = flash_gen.clone();
        let stage = overlay.downgrade();
        Rc::new(move |text: &str| {
            // The label itself is hidden between messages, so ask the page.
            if !stage.upgrade().is_some_and(|s| s.is_mapped()) {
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

    FLASH.with(|f| *f.borrow_mut() = Some(flash.clone()));

    let seek = SeekWidgets::new();
    let seek_scale = seek.seek.clone();
    let options = prefs::get();
    let controls = OsdControls::new(&seek.root, options.volume, 1.0, options.muted);
    controls.audio.set_tooltip_text(Some("Audio track (A)"));
    controls.shape.set_tooltip_text(Some("Picture: shape, fill and quality"));
    controls.subs.set_tooltip_text(Some("Subtitles (S)"));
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
        window::leave_player();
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
                p.borrow().set_speed(speed);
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
            let streams = if kind == "audio" { p.borrow().conversion_audio().to_vec() } else { vec![] };
            let tracks = if streams.is_empty() { tracks } else { vec![] };
            for stream in &streams {
                let (p, pop, id) = (p.clone(), pop.clone(), stream.id);
                content.append(&choice(&stream.title, &stream.language, stream.selected, move || {
                    p.borrow_mut().choose_conversion_audio(id);
                    pop.popdown();
                }));
            }
            let external = if kind == "sub" { p.borrow().subtitle_options() } else { vec![] };
            if tracks.is_empty() && external.is_empty() && streams.is_empty() {
                content.append(&widgets::label(if kind == "audio" { "No sound" } else { "No subtitles" }, "dim"));
            }
            for (id, title, language, selected) in external {
                let (p, pop) = (p.clone(), pop.clone());
                content.append(&choice(&title, &language, selected, move || {
                    Playback::choose_external_subtitle(&p, id);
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
            content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            if kind == "audio" {
                content.append(&widgets::label("AUDIO SYNC", "popover-heading"));
                let sync_row = widgets::hbox(6);
                for (lbl, delta) in [("−0.1s", -0.1), ("Reset", 0.0), ("+0.1s", 0.1)] {
                    let b = gtk::Button::with_label(lbl);
                    let p = p.clone();
                    b.connect_clicked(move |_| p.borrow().set_audio_delay(delta));
                    sync_row.append(&b);
                }
                content.append(&sync_row);
            } else {
                content.append(&widgets::label("APPEARANCE & SYNC", "popover-heading"));
                let size_row = widgets::hbox(6);
                for (lbl, delta) in [("A−", -0.15), ("A+", 0.15)] {
                    let b = gtk::Button::with_label(lbl);
                    let p = p.clone();
                    b.connect_clicked(move |_| p.borrow().set_sub_scale(delta));
                    size_row.append(&b);
                }
                for (lbl, delta) in [("↑", -4), ("↓", 4)] {
                    let b = gtk::Button::with_label(lbl);
                    let p = p.clone();
                    b.connect_clicked(move |_| p.borrow().set_sub_pos(delta));
                    size_row.append(&b);
                }
                content.append(&size_row);
                let delay_row = widgets::hbox(6);
                for (lbl, delta) in [("−0.1s", -0.1), ("Reset", 0.0), ("+0.1s", 0.1)] {
                    let b = gtk::Button::with_label(lbl);
                    let p = p.clone();
                    b.connect_clicked(move |_| p.borrow().set_sub_delay(delta));
                    delay_row.append(&b);
                }
                content.append(&delay_row);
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
        let pop_quality = pop.clone();
        content.append(&widgets::label("SHAPE", "popover-heading"));
        for (ratio, label) in [("-1", "As made"), ("16:9", "16:9"), ("4:3", "4:3"), ("2.35:1", "2.35:1"), ("1:1", "Square")] {
            let selected = p.borrow().shape == ratio;
            let (p, pop) = (p.clone(), pop.clone());
            content.append(&choice(label, "", selected, move || {
                p.borrow_mut().set_shape(ratio);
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
        // A file on this computer has no server to convert it.
        if p.borrow().media().is_some() {
            content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            content.append(&widgets::label("QUALITY", "popover-heading"));
            let current = p.borrow().quality();
            for quality in std::iter::once(None).chain(ConversionQuality::ALL.map(Some)) {
                let (label, detail) = match quality {
                    None => ("Original".to_owned(), "plays directly".to_owned()),
                    Some(q) => (format!("{}p", q.height), format!("{} Mbps", q.kbps / 1000)),
                };
                let (p, pop) = (p.clone(), pop_quality.clone());
                content.append(&choice(&label, &detail, current == quality, move || {
                    p.borrow_mut().set_quality(quality);
                    pop.popdown();
                }));
            }
        }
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
        // Lifted clear of the controls, but never lower than where you put them.
        p.set_number("sub-pos", position.min(prefs::get().sub_pos as f64).clamp(50.0, 100.0));
    });
    let (sleep, sleep_left) = crate::inhibit::install_button(player);
    let queue_btn = nyx_ui::widgets::icon_button("view-list-symbolic", "Queue & Episodes");
    queue_btn.add_css_class("osd-button");
    {
        let p = player.clone();
        let d = drawer.clone();
        let dl = drawer_list.clone();
        let dt = drawer_title.clone();
        queue_btn.connect_clicked(move |_| {
            let next = !d.is_visible();
            if next {
                while let Some(c) = dl.first_child() {
                    dl.remove(&c);
                }
                let (q_items, q_idx) = crate::playlists::queue_snapshot();
                if !q_items.is_empty() {
                    dt.set_text("Playing Queue");
                    for (idx, item) in q_items.iter().enumerate() {
                        let btn = gtk::Button::with_label(&format!(
                            "{}{}",
                            if q_idx == Some(idx) { "▶ " } else { "" },
                            item.title
                        ));
                        btn.set_halign(gtk::Align::Fill);
                        if q_idx == Some(idx) {
                            btn.add_css_class("suggested-action");
                        }
                        let dw = d.downgrade();
                        btn.connect_clicked(move |_| {
                            crate::playlists::jump_queue(idx);
                            if let Some(d) = dw.upgrade() {
                                d.set_visible(false);
                            }
                        });
                        dl.append(&btn);
                    }
                } else if let Some(media) = p.borrow().media().cloned()
                    && let Some(series_id) = media.series.clone()
                {
                    dt.set_text("Episodes");
                    let mut eps = crate::catalog::snapshot().episodes(&series_id);
                    eps.sort_by_key(|e| (e.season_number.unwrap_or(0) == 0, e.season_number, e.episode_number));
                    for ep in eps {
                        let current = ep.id == media.id;
                        let s = ep.season_number.unwrap_or(0);
                        let e = ep.episode_number.unwrap_or(0);
                        let btn = gtk::Button::with_label(&format!(
                            "{}S{s}E{e} · {}",
                            if current { "▶ " } else { "" },
                            ep.title
                        ));
                        btn.set_halign(gtk::Align::Fill);
                        if current {
                            btn.add_css_class("suggested-action");
                        }
                        let dw = d.downgrade();
                        btn.connect_clicked(move |_| {
                            crate::library::play_item(&ep, false);
                            if let Some(d) = dw.upgrade() {
                                d.set_visible(false);
                            }
                        });
                        dl.append(&btn);
                    }
                } else {
                    dt.set_text("Queue");
                    dl.append(&widgets::label("No active queue or show episodes.", "dim"));
                }
            }
            d.set_visible(next);
        });
    }
    if let Some(row) = controls.full.parent() {
        sleep_left.insert_before(&row, Some(&controls.full));
        sleep.insert_before(&row, Some(&controls.full));
        queue_btn.insert_before(&row, Some(&controls.full));
    }
    let menus = vec![
        controls.chapters.clone(),
        controls.shape.clone(),
        controls.speed.clone(),
        controls.audio.clone(),
        controls.subs.clone(),
        sleep.clone(),
    ];
    LAYERS.with(|l| *l.borrow_mut() = Some((menus.clone(), drawer.downgrade())));
    let wake = controls::install_autohide(
        &overlay,
        &top,
        &controls.root,
        menus,
        Rc::new(move || {
            weak.upgrade().is_some_and(|p| {
                let p = p.borrow();
                p.loaded && !p.paused
            })
        }),
        place_subs,
    );
    let p = player.clone();
    overlay.connect_unmap(move |_| p.borrow().set_number("sub-pos", prefs::get().sub_pos as f64));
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

    let dismissed_marker: Rc<RefCell<Option<(MarkerKind, u64)>>> = Rc::new(RefCell::new(None));
    let countdown_start: Rc<RefCell<Option<(MarkerKind, u64, Instant)>>> = Rc::new(RefCell::new(None));
    let active_skip: Rc<RefCell<Option<(MarkerKind, u64, u64)>>> = Rc::new(RefCell::new(None));
    let perform_skip: Rc<dyn Fn()> = {
        let player = player.clone();
        let active_skip = active_skip.clone();
        let dismissed_marker = dismissed_marker.clone();
        let countdown_start = countdown_start.clone();
        let skip_pill = skip_pill.downgrade();
        let flash = flash.clone();
        Rc::new(move || {
            let Some((kind, start_ms, end_ms)) = *active_skip.borrow() else { return };
            *dismissed_marker.borrow_mut() = Some((kind, start_ms));
            *countdown_start.borrow_mut() = None;
            if let Some(pill) = skip_pill.upgrade() {
                pill.set_visible(false);
            }
            if kind == MarkerKind::Credits && crate::inhibit::stops_after_this() {
                crate::inhibit::finish_after_this(&player);
            } else if kind == MarkerKind::Credits && crate::playlists::can_step(1) {
                crate::playlists::advance(1);
                flash("Next episode");
            } else {
                player.borrow().seek(end_ms as f64 / 1000.0);
                flash(if kind == MarkerKind::Intro { "Skipped intro" } else { "Skipped credits" });
            }
        })
    };
    {
        let do_skip = perform_skip.clone();
        skip_btn.connect_clicked(move |_| do_skip());
        let (do_skip_kb, pill) = (perform_skip.clone(), skip_pill.downgrade());
        SKIP_TRIGGER.with(|slot| {
            *slot.borrow_mut() = Some(Rc::new(move || {
                let offered = pill.upgrade().is_some_and(|p| p.is_visible());
                if offered {
                    do_skip_kb();
                }
                offered
            }));
        });
        let (active_skip, dismissed_marker, countdown_start, skip_pill_w) = (
            active_skip.clone(),
            dismissed_marker.clone(),
            countdown_start.clone(),
            skip_pill.downgrade(),
        );
        skip_cancel.connect_clicked(move |_| {
            if let Some((kind, start_ms, _)) = *active_skip.borrow() {
                *dismissed_marker.borrow_mut() = Some((kind, start_ms));
            }
            *countdown_start.borrow_mut() = None;
            if let Some(pill) = skip_pill_w.upgrade() {
                pill.set_visible(false);
            }
        });
    }
    {
        let hud_w = stats_hud.downgrade();
        let p = player.clone();
        STATS_TOGGLE.with(|slot| {
            *slot.borrow_mut() = Some(Rc::new(move || {
                if let Some(hud) = hud_w.upgrade() {
                    let show = !hud.is_visible();
                    if show {
                        hud.set_text(&p.borrow().stats_summary());
                    }
                    hud.set_visible(show);
                }
            }));
        });
    }

    let weak_player = Rc::downgrade(player);
    let weak_overlay = overlay.downgrade();
    let last_paused = Cell::new(true);
    let last_step = Cell::new((false, false));
    let last_buffering = Cell::new(false);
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
        let step = (crate::playlists::can_step(-1), crate::playlists::can_step(1));
        if last_step.replace(step) != step {
            controls.prev.set_sensitive(step.0);
            controls.next.set_sensitive(step.1);
        }
        let buffering = p.is_buffering() && !p.paused;
        if last_buffering.replace(buffering) != buffering {
            spinner.set_spinning(buffering);
            spinner.set_visible(buffering);
        }
        let options = prefs::get();
        controls.root.set_visible(!p.title.is_empty());
        top.set_visible(!p.title.is_empty());
        let heading = osd_labels(&p.title, p.media());
        // An ended episode keeps its heading while the next one is offered.
        let changed_title = *last_heading.borrow() != heading && (p.has_video() || p.title.is_empty());
        if changed_title {
            *dismissed_marker.borrow_mut() = None;
            *countdown_start.borrow_mut() = None;
            title.set_text(&heading.0);
            subtitle.set_text(&heading.1);
            subtitle.set_visible(!heading.1.is_empty());
            *last_heading.borrow_mut() = heading;
        }
        if stats_hud.is_visible() {
            stats_hud.set_text(&p.stats_summary());
        }
        let mut auto_skip_now = false;
        let pos_ms = (p.position * 1000.0).max(0.0) as u64;
        let active_marker = if p.loaded {
            p.markers()
                .into_iter()
                .find_map(|m| m.kind.filter(|_| pos_ms >= m.start_ms && pos_ms + 500 < m.end_ms).map(|k| (k, m.start_ms, m.end_ms)))
        } else {
            None
        };
        if let Some((kind, start_ms, end_ms)) = active_marker {
            let (mode, delay) = match kind {
                MarkerKind::Intro => (options.skip_intro_mode.as_str(), options.skip_intro_delay_secs),
                MarkerKind::Credits => (options.skip_credits_mode.as_str(), options.skip_credits_delay_secs),
            };
            if mode == "off" || *dismissed_marker.borrow() == Some((kind, start_ms)) {
                *active_skip.borrow_mut() = None;
                skip_pill.set_visible(false);
            } else {
                *active_skip.borrow_mut() = Some((kind, start_ms, end_ms));
                if mode == "auto" {
                    if delay == 0 {
                        auto_skip_now = true;
                    } else {
                        let started = {
                            let mut cs = countdown_start.borrow_mut();
                            match *cs {
                                Some((k, s, t)) if k == kind && s == start_ms => t,
                                _ => {
                                    let now = Instant::now();
                                    *cs = Some((kind, start_ms, now));
                                    now
                                }
                            }
                        };
                        let elapsed = started.elapsed().as_secs() as u32;
                        if elapsed >= delay {
                            auto_skip_now = true;
                        } else {
                            let left = delay - elapsed;
                            skip_btn.set_label(&format!(
                                "Skipping {} in {left}…",
                                if kind == MarkerKind::Intro { "intro" } else { "credits" }
                            ));
                            skip_cancel.set_visible(true);
                            skip_pill.set_visible(true);
                        }
                    }
                } else {
                    *countdown_start.borrow_mut() = None;
                    skip_btn.set_label(if kind == MarkerKind::Intro { "Skip Intro" } else { "Skip Credits" });
                    skip_cancel.set_visible(false);
                    skip_pill.set_visible(true);
                }
            }
        } else {
            *active_skip.borrow_mut() = None;
            *countdown_start.borrow_mut() = None;
            skip_pill.set_visible(false);
        }
        // Above the "Up next" card when both are offered.
        let lift = match window::up_next_height() {
            0 => 96,
            card => 96 + card + 12,
        };
        if skip_pill.margin_bottom() != lift {
            skip_pill.set_margin_bottom(lift);
        }
        let playing = p.loaded && !p.paused;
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
            let (icon, tip) = if w.is_fullscreen() {
                ("view-restore-symbolic", "Back to browsing (F)")
            } else {
                ("view-fullscreen-symbolic", "Full screen (F)")
            };
            if controls.full.icon_name().as_deref() != Some(icon) {
                controls.full.set_icon_name(icon);
                controls.full.set_tooltip_text(Some(tip));
            }
        }
        // Drop the borrow before wake or skip queries playback through the shared callback.
        let changed = last_paused.replace(p.paused) != p.paused || changed_title;
        drop(p);
        if auto_skip_now {
            perform_skip();
        }
        if changed {
            wake();
        }
        glib::ControlFlow::Continue
    });
    crate::seek_preview::install(&overlay, &seek_scale, player);
    install_cover(&overlay);
    overlay
}

/// The screen over the video while a title is prepared, or when it can't play.
fn install_cover(overlay: &gtk::Overlay) {
    let cover = gtk::Overlay::new();
    cover.add_css_class("theater-player-cover");
    cover.set_visible(false);
    let body = widgets::vbox(10);
    body.set_halign(gtk::Align::Center);
    body.set_valign(gtk::Align::Center);
    body.set_margin_start(40);
    body.set_margin_end(40);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(40, 40);
    spinner.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
    icon.set_pixel_size(36);
    let title = widgets::label("", "osd-title");
    let message = widgets::label("", "osd-subtitle");
    for label in [&title, &message] {
        label.set_xalign(0.5);
        label.set_justify(gtk::Justification::Center);
        label.set_wrap(true);
        label.set_max_width_chars(60);
    }
    let actions = widgets::hbox(8);
    actions.set_halign(gtk::Align::Center);
    actions.set_margin_top(8);
    let retry = gtk::Button::with_label("Try again");
    retry.add_css_class("suggested-action");
    retry.connect_clicked(|_| crate::library::retry());
    let back = gtk::Button::with_label("Back");
    back.connect_clicked(|_| window::leave_player());
    actions.append(&back);
    actions.append(&retry);
    body.append(&spinner);
    body.append(&icon);
    body.append(&title);
    body.append(&message);
    body.append(&actions);
    cover.set_child(Some(&body));
    let leave = nyx_ui::widgets::icon_button("go-previous-symbolic", "Back to browsing (Esc)");
    leave.add_css_class("osd-button");
    leave.set_halign(gtk::Align::Start);
    leave.set_valign(gtk::Align::Start);
    leave.set_margin_start(44);
    leave.set_margin_top(28);
    leave.connect_clicked(|_| window::leave_player());
    cover.add_overlay(&leave);
    overlay.add_overlay(&cover);
    let stage_w = overlay.downgrade();
    let show: ShowStage = Rc::new(move |stage| {
        let loading = matches!(stage, Stage::Loading(_));
        spinner.set_spinning(loading);
        spinner.set_visible(loading);
        icon.set_visible(!loading);
        actions.set_visible(!loading);
        let had_focus = gtk::prelude::WidgetExt::root(&cover)
            .and_then(|r| r.focus())
            .is_some_and(|f| f.is_ancestor(&cover));
        match stage {
            Stage::Playing => {}
            Stage::Loading(name) => {
                title.set_text(name);
                message.set_text("Opening…");
            }
            Stage::Failed(why) => {
                title.set_text("This video can't be played");
                message.set_text(why);
                retry.set_visible(crate::library::can_retry());
            }
        }
        cover.set_visible(*stage != Stage::Playing);
        match stage {
            Stage::Failed(_) if window::page() == "playing" => {
                if retry.is_visible() { retry.grab_focus() } else { back.grab_focus() };
            }
            _ if had_focus => {
                if let Some(stage) = stage_w.upgrade() {
                    stage.grab_focus();
                }
            }
            _ => {}
        }
    });
    STAGE.with(|s| *s.borrow_mut() = Stage::Playing);
    SHOW_STAGE.with(|s| *s.borrow_mut() = Some(show));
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
    fn subtitles_cycle_through_off_and_audio_wraps() {
        assert_eq!(next_track(None, 2, true), Some(0));
        assert_eq!(next_track(Some(0), 2, true), Some(1));
        assert_eq!(next_track(Some(1), 2, true), None);
        assert_eq!(next_track(Some(1), 2, false), Some(0));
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
