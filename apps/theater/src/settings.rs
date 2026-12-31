use crate::{
    prefs,
    widgets::{self, Page},
    window,
};
use gtk::{glib, prelude::*};
use nyx_ui::settings_card::{self, About, Spec, Standard};

thread_local! {
    static OPEN_PAGE: std::cell::RefCell<Option<(glib::WeakRef<gtk::ScrolledWindow>, glib::WeakRef<gtk::Box>)>> =
        const { std::cell::RefCell::new(None) };
}

pub fn refresh_if_open() {
    OPEN_PAGE.with(|cell| {
        let Some((root_w, body_w)) = cell.borrow().as_ref().cloned() else { return };
        let (Some(root), Some(body)) = (root_w.upgrade(), body_w.upgrade()) else {
            *cell.borrow_mut() = None;
            return;
        };
        if body.root().is_some() {
            while let Some(child) = body.first_child() {
                body.remove(&child);
            }
            build(&widgets::Page { root, body });
        }
    });
}

pub fn open() {
    let (Some(overlay), Some(window)) = (window::overlay(), window::window()) else { return };
    let page = widgets::page("settings");
    build(&page);
    OPEN_PAGE.with(|cell| {
        *cell.borrow_mut() = Some((page.root.downgrade(), page.body.downgrade()));
    });
    settings_card::open_page(
        &overlay,
        &window,
        Spec {
            groups: &[
                ("Servers", "theater-server-symbolic", "Plex, Jellyfin & Seerr"),
                ("Playback", "media-playback-start-symbolic", "Skip, audio & subtitles"),
                ("Library", "theater-layers-symbolic", "Collections, views & cache"),
                ("Metadata", "theater-info-symbolic", "TMDB, MDBList & ratings"),
            ],
            search_text: None,
            standard: Some(Standard {
                app: "theater",
                about: About {
                    name: "Theater",
                    icon: "io.github.design_nexus.nyx.Theater",
                    version: env!("CARGO_PKG_VERSION"),
                    description: "Your Plex, Jellyfin, and Seerr media in one place.",
                    licence: env!("CARGO_PKG_LICENSE"),
                    website: "https://github.com/design-nexus/nyx-theater",
                    issues: "https://github.com/design-nexus/nyx-theater/issues",
                    credits: &[("mpv", "playback")],
                },
                shortcuts: window::SHORTCUTS,
                reduce_motion: || prefs::get().reduce_motion,
                set_reduce_motion: |on| {
                    prefs::update(|p| p.reduce_motion = on);
                    window::update_motion();
                },
            }),
        },
        page.root.upcast_ref(),
        &page.body,
    );
}

/// An option row whose action is an icon button.
fn action_row(title: &str, desc: &str, icon: &str, tip: &str, act: impl Fn() + 'static) -> (gtk::Box, gtk::Button) {
    let b = nyx_ui::widgets::icon_button(icon, tip);
    b.connect_clicked(move |_| act());
    (widgets::row(title, desc, Some(b.upcast_ref())), b)
}

fn armed_button(icon: &str, tip: &'static str, act: impl Fn() + 'static) -> gtk::Button {
    let b = nyx_ui::widgets::icon_button(icon, tip);
    let armed = std::rc::Rc::new(std::cell::Cell::new(false));
    b.connect_clicked(move |b| {
        if armed.replace(!armed.get()) {
            b.remove_css_class("destructive-action");
            b.set_tooltip_text(Some(tip));
            act();
            return;
        }
        b.add_css_class("destructive-action");
        b.set_tooltip_text(Some("Click again to confirm"));
        let (weak, armed) = (b.downgrade(), armed.clone());
        glib::timeout_add_seconds_local_once(4, move || {
            if let Some(b) = weak.upgrade()
                && armed.replace(false)
            {
                b.remove_css_class("destructive-action");
                b.set_tooltip_text(Some(tip));
            }
        });
    });
    b
}

fn format_server_address(address: &str) -> String {
    let trimmed = address
        .trim()
        .strip_prefix("https://")
        .or_else(|| address.trim().strip_prefix("http://"))
        .unwrap_or(address.trim())
        .trim_end_matches('/');
    let (host, port) = match trimmed.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (trimmed, None),
    };
    let clean_host = if let Some((prefix, _)) = host.split_once(".plex.direct") {
        let parts: Vec<&str> = prefix.split('-').collect();
        if parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
            parts.join(".")
        } else {
            host.to_string()
        }
    } else {
        host.to_string()
    };
    match port {
        Some(p) => format!("{clean_host}:{p}"),
        None => clean_host,
    }
}

fn sub_header(title: &str) -> gtk::Box {
    let bx = widgets::hbox(0);
    bx.add_css_class("theater-settings-subhead");
    let lbl = gtk::Label::new(Some(&title.to_uppercase()));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    bx.append(&lbl);
    bx
}

struct ServerRowSpec<'a> {
    title: &'a str,
    name: Option<&'a str>,
    raw_address: Option<&'a str>,
    fallback_desc: &'a str,
    provider: nyx_media_model::ProviderKind,
    configured: bool,
    on_connect: fn(),
    on_refresh: fn(),
    on_disconnect: fn(),
}

fn server_row(spec: ServerRowSpec<'_>) -> gtk::Box {
    let ServerRowSpec {
        title,
        name,
        raw_address,
        fallback_desc,
        provider,
        configured,
        on_connect,
        on_refresh,
        on_disconnect,
    } = spec;
    let row = widgets::hbox(14);
    row.add_css_class("settings-option");

    let text = widgets::vbox(2);
    text.set_valign(gtk::Align::Center);
    text.set_hexpand(true);

    let title_line = widgets::hbox(8);
    let title_lbl = gtk::Label::new(Some(title));
    title_lbl.add_css_class("settings-option-title");
    title_lbl.set_xalign(0.0);
    title_line.append(&title_lbl);

    if configured {
        let state = crate::servers::connection_states().into_iter().find(|s| s.provider == provider);
        let (dot_cls, status_text) = match state.as_ref() {
            Some(s) if s.busy => ("busy", "Connecting…"),
            Some(s) if s.connected && !s.message.contains("couldn't") => ("ok", "Connected"),
            Some(s) if s.connected => ("busy", "Reconnecting"),
            _ => ("off", "Offline"),
        };
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("server-dot");
        dot.add_css_class(dot_cls);
        dot.set_valign(gtk::Align::Center);
        title_line.append(&dot);

        let st_lbl = gtk::Label::new(Some(status_text));
        st_lbl.add_css_class("theater-server-status");
        st_lbl.set_valign(gtk::Align::Center);
        title_line.append(&st_lbl);
    }
    text.append(&title_line);

    let sub_text = match (name, raw_address) {
        (Some(n), Some(addr)) if !n.is_empty() => format!("{n} · {}", format_server_address(addr)),
        (_, Some(addr)) => format_server_address(addr),
        _ => fallback_desc.to_string(),
    };
    let sub_lbl = gtk::Label::new(Some(&sub_text));
    sub_lbl.add_css_class("settings-option-description");
    sub_lbl.set_xalign(0.0);
    sub_lbl.set_single_line_mode(true);
    sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    if let Some(addr) = raw_address {
        sub_lbl.set_tooltip_text(Some(addr));
    }
    text.append(&sub_lbl);
    row.append(&text);

    let controls = widgets::hbox(4);
    controls.set_valign(gtk::Align::Center);
    if configured {
        let refresh_btn = nyx_ui::widgets::icon_button("view-refresh-symbolic", &format!("Refresh {title}"));
        refresh_btn.connect_clicked(move |_| on_refresh());
        controls.append(&refresh_btn);

        let cfg_btn = nyx_ui::widgets::icon_button("nyx-settings-symbolic", &format!("Configure {title}"));
        cfg_btn.connect_clicked(move |_| on_connect());
        controls.append(&cfg_btn);

        controls.append(&armed_button(
            "network-offline-symbolic",
            Box::leak(format!("Disconnect {title}").into_boxed_str()),
            on_disconnect,
        ));
    } else {
        let connect_btn = gtk::Button::with_label("Connect");
        connect_btn.connect_clicked(move |_| on_connect());
        controls.append(&connect_btn);
    }
    row.append(&controls);
    row
}

fn dir_size_bytes(path: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else { return 0 };
    let mut total = 0u64;
    for entry in entries.flatten() {
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                total = total.saturating_add(dir_size_bytes(&entry.path()));
            }
        }
    }
    total
}

/// Add a cache folder's size to its row once it's been measured, off the main thread.
fn show_size(row: &gtk::Box, folder: &'static str, description: &'static str) {
    let label = row.first_child().and_then(|text| text.last_child()).and_downcast::<gtk::Label>();
    let Some(label) = label.map(|l| l.downgrade()) else { return };
    nyx_core::cmd::background(
        move || dir_size_bytes(&nyx_core::paths::cache_dir().join(folder)),
        move |bytes| {
            if let Some(label) = label.upgrade() {
                label.set_text(&format!("{description} ({}).", format_bytes(bytes)));
            }
        },
    );
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn build(page: &Page) {
    let p = prefs::get();
    let servers = page.group("Servers");
    servers.add(&server_row(ServerRowSpec {
        title: "Plex",
        name: p.plex.as_ref().map(|s| s.name.as_str()),
        raw_address: p.plex.as_ref().map(|s| s.address.as_str()),
        fallback_desc: "Not connected",
        provider: nyx_media_model::ProviderKind::Plex,
        configured: p.plex.is_some(),
        on_connect: crate::plex::connect_dialog,
        on_refresh: crate::plex::refresh,
        on_disconnect: crate::plex::disconnect,
    }));

    servers.add(&server_row(ServerRowSpec {
        title: "Jellyfin",
        name: p.jellyfin.as_ref().map(|s| s.name.as_str()),
        raw_address: p.jellyfin.as_ref().map(|s| s.address.as_str()),
        fallback_desc: "Not connected",
        provider: nyx_media_model::ProviderKind::Jellyfin,
        configured: p.jellyfin.is_some(),
        on_connect: crate::jellyfin::connect_dialog,
        on_refresh: crate::jellyfin::refresh,
        on_disconnect: crate::jellyfin::disconnect,
    }));

    servers.add(&server_row(ServerRowSpec {
        title: "Seerr",
        name: p.seerr.as_ref().and_then(|s| s.display_name.as_deref()),
        raw_address: p.seerr.as_ref().map(|s| s.address.as_str()),
        fallback_desc: "Not connected · discover & request titles",
        provider: nyx_media_model::ProviderKind::Seerr,
        configured: p.seerr.is_some(),
        on_connect: crate::seerr::connect_dialog,
        on_refresh: crate::seerr::refresh,
        on_disconnect: crate::seerr::disconnect,
    }));

    if p.plex.is_some() && p.jellyfin.is_some() {
        let options = widgets::opts(&[("disabled", "Disabled"), ("manual", "Review changes")]);
        let (row, choice) = widgets::choice_row(
            "Watch-state reconciliation",
            "Keep states separate, or review conflicts before copying.",
            options,
            if p.reconciliation == nyx_media_model::Reconciliation::Manual { "manual" } else { "disabled" },
            |value| {
                prefs::update(|p| {
                    p.reconciliation = if value == "manual" {
                        nyx_media_model::Reconciliation::Manual
                    } else {
                        nyx_media_model::Reconciliation::Disabled
                    }
                })
            },
        );
        choice.connect_selected_notify(|_| {
            if prefs::get().reconciliation == nyx_media_model::Reconciliation::Disabled {
                crate::reconcile::cancel()
            }
        });
        servers.add(&row);
        let (row, button) = action_row(
            "Review watch state",
            "Inspect conflicting titles and choose which server's state to keep.",
            "view-dual-symbolic",
            "Review watch state",
            crate::reconcile::open,
        );
        button.set_sensitive(p.reconciliation == nyx_media_model::Reconciliation::Manual);
        choice.connect_selected_notify(move |_| {
            button.set_sensitive(prefs::get().reconciliation == nyx_media_model::Reconciliation::Manual)
        });
        servers.add(&row);
    }

    // ----- Playback -----
    let pb = page.group("Playback");
    pb.add(&sub_header("Player"));
    let seek = p.seek_seconds.to_string();
    let (row, _) = widgets::choice_row(
        "Seek jump",
        "Distance for back/forward buttons and arrow keys.",
        widgets::opts(&[("5", "5 seconds"), ("10", "10 seconds"), ("30", "30 seconds"), ("60", "60 seconds")]),
        &seek,
        |value| {
            if let Ok(seconds) = value.parse::<u32>() {
                prefs::update(|p| p.seek_seconds = seconds);
            }
        },
    );
    pb.add(&row);
    let (row, _) = widgets::switch_row(
        "Reverse touchpad seeking",
        "Flip horizontal two-finger seeking direction.",
        p.swipe_reverse,
        |on| prefs::update(|p| p.swipe_reverse = on),
    );
    pb.add(&row);
    let (row, _) = widgets::choice_row(
        "Hardware video decoding",
        "Use GPU acceleration when available.",
        widgets::opts(&[("auto-safe", "Auto (safe)"), ("auto", "Force"), ("no", "Off")]),
        &p.hwdec,
        |value| {
            prefs::update(|p| p.hwdec = value);
            if let Some(player) = window::player() {
                player.borrow().apply_playback_prefs();
            }
        },
    );
    pb.add(&row);
    pb.add(&sub_header("Audio & Subtitles"));
    let lang_opts = || {
        widgets::opts(&[
            ("", "Server default"),
            ("eng", "English"),
            ("jpn", "Japanese"),
            ("spa", "Spanish"),
            ("fra", "French"),
            ("deu", "German"),
            ("ita", "Italian"),
            ("por", "Portuguese"),
            ("kor", "Korean"),
        ])
    };
    let (row, _) = widgets::choice_row(
        "Preferred audio language",
        "Automatically pick matching audio tracks when starting playback.",
        lang_opts(),
        &p.preferred_audio_lang,
        |value| {
            prefs::update(|p| p.preferred_audio_lang = value);
            if let Some(player) = window::player() {
                player.borrow().apply_playback_prefs();
            }
        },
    );
    pb.add(&row);
    let (row, _) = widgets::switch_row(
        "Show subtitles automatically",
        "Enable default or preferred subtitles when starting a video.",
        p.auto_subtitles,
        |on| prefs::update(|p| p.auto_subtitles = on),
    );
    pb.add(&row);
    let (row, _) = widgets::choice_row(
        "Preferred subtitle language",
        "Preferred language when subtitles are enabled automatically.",
        lang_opts(),
        &p.preferred_sub_lang,
        |value| {
            prefs::update(|p| p.preferred_sub_lang = value);
            if let Some(player) = window::player() {
                player.borrow().apply_playback_prefs();
            }
        },
    );
    pb.add(&row);
    pb.add(&sub_header("Intro & Credits"));
    let (row, _) = widgets::switch_row(
        "Play next episode",
        "Continue to the next episode after a 10-second countdown.",
        p.autoplay_next,
        |on| prefs::update(|p| p.autoplay_next = on),
    );
    pb.add(&row);
    let (row, _) = widgets::choice_row(
        "Show Up next",
        "Preview card before an episode finishes.",
        widgets::opts(&[
            ("0", "Off"),
            ("10", "10 seconds before end"),
            ("20", "20 seconds before end"),
            ("30", "30 seconds before end"),
        ]),
        &p.up_next_seconds.to_string(),
        |id| prefs::update(|p| p.up_next_seconds = id.parse().unwrap_or(10)),
    );
    pb.add(&row);
    let (intro_delay_row, _) = widgets::choice_row(
        "Auto-skip intro delay",
        "Countdown before automatically skipping an intro.",
        widgets::opts(&[("0", "Instant"), ("3", "3 seconds"), ("5", "5 seconds"), ("10", "10 seconds")]),
        &p.skip_intro_delay_secs.to_string(),
        |value| {
            if let Ok(s) = value.parse::<u32>() {
                prefs::update(|p| p.skip_intro_delay_secs = s);
            }
        },
    );
    intro_delay_row.set_visible(p.skip_intro_mode == "auto");
    let intro_delay_w = intro_delay_row.downgrade();
    let (row, _) = widgets::choice_row(
        "Skip intro",
        "Show a skip button or skip intros automatically.",
        widgets::opts(&[("off", "Off"), ("button", "Show button"), ("auto", "Auto-skip")]),
        &p.skip_intro_mode,
        move |value| {
            if let Some(r) = intro_delay_w.upgrade() {
                r.set_visible(value == "auto");
            }
            prefs::update(|p| p.skip_intro_mode = value);
        },
    );
    pb.add(&row);
    pb.add(&intro_delay_row);
    let (credits_delay_row, _) = widgets::choice_row(
        "Auto-skip credits delay",
        "Countdown before automatically skipping ending credits.",
        widgets::opts(&[("0", "Instant"), ("3", "3 seconds"), ("5", "5 seconds"), ("10", "10 seconds")]),
        &p.skip_credits_delay_secs.to_string(),
        |value| {
            if let Ok(s) = value.parse::<u32>() {
                prefs::update(|p| p.skip_credits_delay_secs = s);
            }
        },
    );
    credits_delay_row.set_visible(p.skip_credits_mode == "auto");
    let credits_delay_w = credits_delay_row.downgrade();
    let (row, _) = widgets::choice_row(
        "Skip credits",
        "Show a skip button or skip ending credits automatically.",
        widgets::opts(&[("off", "Off"), ("button", "Show button"), ("auto", "Auto-skip")]),
        &p.skip_credits_mode,
        move |value| {
            if let Some(r) = credits_delay_w.upgrade() {
                r.set_visible(value == "auto");
            }
            prefs::update(|p| p.skip_credits_mode = value);
        },
    );
    pb.add(&row);
    pb.add(&credits_delay_row);

    // ----- Library -----
    let lib = page.group("Library");
    lib.add(&sub_header("Display"));
    let (row, _) = widgets::choice_row(
        "Starting view",
        "Open on Home or restore your last library page.",
        widgets::opts(&[("home", "Home"), ("last", "Last view")]),
        if p.restore_view { "last" } else { "home" },
        |value| prefs::update(|p| p.restore_view = value == "last"),
    );
    lib.add(&row);
    let (row, _) = widgets::choice_row(
        "Poster size",
        "Resize movie and show cards throughout Theater.",
        widgets::opts(&[("small", "Small"), ("medium", "Medium"), ("large", "Large")]),
        &p.poster_size,
        |size| {
            prefs::update(|p| p.poster_size = size);
            crate::presentation::resize();
        },
    );
    lib.add(&row);
    if p.seerr.is_none() {
        let (row, _) = widgets::switch_row(
            "Show Seerr banner on Discover",
            "Display the quick-connect Seerr prompt on the Discover page.",
            !p.seerr_prompt_dismissed,
            |on| {
                prefs::update(|p| p.seerr_prompt_dismissed = !on);
                crate::library::refresh();
            },
        );
        lib.add(&row);
    }
    lib.add(&sub_header("Smart Collections"));
    for (title, desc, active, setter) in [
        (
            "Smart collections: Franchises",
            "Auto-group multi-part movie sagas across servers.",
            p.auto_collections_franchises,
            (|v| prefs::update(|p| p.auto_collections_franchises = v)) as fn(bool),
        ),
        (
            "Smart collections: Directors & Studios",
            "Auto-group directors and studios with 4 or more titles.",
            p.auto_collections_directors,
            |v| prefs::update(|p| p.auto_collections_directors = v),
        ),
        (
            "Smart collections: 4K & HDR",
            "Auto-group 4K, Dolby Vision and HDR titles.",
            p.auto_collections_quality,
            |v| prefs::update(|p| p.auto_collections_quality = v),
        ),
        (
            "Smart collections: Decades",
            "Auto-group movies by decade (1980s–2020s).",
            p.auto_collections_decades,
            |v| prefs::update(|p| p.auto_collections_decades = v),
        ),
        (
            "Smart collections: Holidays",
            "Individual collections for Christmas, Halloween, Thanksgiving, Valentine's Day and more.",
            p.auto_collections_seasonal,
            |v| prefs::update(|p| p.auto_collections_seasonal = v),
        ),
    ] {
        let (row, _) = widgets::switch_row(title, desc, active, move |on| {
            setter(on);
            crate::library::refresh();
        });
        lib.add(&row);
    }
    lib.add(&sub_header("Storage & Cache"));
    let (row, clear_art) = action_row(
        "Artwork cache",
        "Cached posters and backdrops on disk.",
        "user-trash-symbolic",
        "Clear artwork cache",
        move || {
            let dir = nyx_core::paths::cache_dir().join("artwork");
            let _ = std::fs::remove_dir_all(&dir);
            window::status("Artwork cache cleared");
            refresh_if_open();
        },
    );
    let _ = clear_art;
    show_size(&row, "artwork", "Cached posters and backdrops on disk");
    lib.add(&row);
    let (row, _) = action_row(
        "View cache",
        "Cached prepared library snapshots.",
        "user-trash-symbolic",
        "Clear view cache",
        move || {
            let dir = nyx_core::paths::cache_dir().join("views");
            let _ = std::fs::remove_dir_all(&dir);
            window::status("View cache cleared");
            refresh_if_open();
        },
    );
    show_size(&row, "views", "Cached prepared library snapshots");
    lib.add(&row);

    metadata_settings(page);
}

fn metadata_settings(page: &Page) {
    let p = prefs::get();
    let group = page.group("Metadata");
    for (provider, title, description, enabled) in [
        ("tmdb", "TMDB", "People, filmography, credits, trailers and franchises.", p.tmdb_enabled),
        ("mdblist", "MDBList", "IMDb, Rotten Tomatoes and Metacritic ratings.", p.mdblist_enabled),
    ] {
        let controls = widgets::hbox(8);
        controls.set_valign(gtk::Align::Center);
        let token_btn = gtk::Button::with_label(if enabled { "Token…" } else { "Add token…" });
        token_btn.connect_clicked(move |_| metadata_credentials(provider));
        controls.append(&token_btn);
        let sw = gtk::Switch::new();
        sw.set_active(enabled);
        sw.set_valign(gtk::Align::Center);
        sw.connect_active_notify(move |s| {
            let on = s.is_active();
            prefs::update(|p| if provider == "tmdb" { p.tmdb_enabled = on } else { p.mdblist_enabled = on });
            crate::metadata::configure(prefs::metadata_config());
            crate::library::refresh();
        });
        controls.append(&sw);
        group.add(&widgets::row(title, description, Some(controls.upcast_ref())));
    }
    let options = widgets::opts(&[
        ("en-US", "English (US)"),
        ("en-GB", "English (UK)"),
        ("de-DE", "German"),
        ("es-ES", "Spanish"),
        ("fr-FR", "French"),
        ("it-IT", "Italian"),
        ("ja-JP", "Japanese"),
        ("pt-BR", "Portuguese (Brazil)"),
    ]);
    let (row, _) = widgets::choice_row(
        "Metadata language",
        "Language for biographies and optional metadata.",
        options,
        &p.metadata_language,
        |value| {
            prefs::update(|p| p.metadata_language = value);
            crate::metadata::configure(prefs::metadata_config());
        },
    );
    group.add(&row);
    let (row, _) = widgets::choice_row(
        "Certification region",
        "Use the certification supplied for this country.",
        widgets::opts(&[
            ("US", "United States"),
            ("GB", "United Kingdom"),
            ("CA", "Canada"),
            ("AU", "Australia"),
            ("DE", "Germany"),
            ("FR", "France"),
            ("ES", "Spain"),
            ("IT", "Italy"),
            ("JP", "Japan"),
            ("BR", "Brazil"),
        ]),
        &p.metadata_region,
        |value| {
            prefs::update(|p| p.metadata_region = value);
            crate::metadata::configure(prefs::metadata_config());
        },
    );
    group.add(&row);
    let credits = widgets::hbox(12);
    credits.set_margin_start(16);
    credits.set_margin_end(16);
    credits.set_margin_top(10);
    credits.set_margin_bottom(10);
    if let Ok(texture) = gtk::gdk::Texture::from_bytes(&glib::Bytes::from_static(include_bytes!("../data/tmdb.svg"))) {
        let logo = gtk::Picture::for_paintable(&texture);
        logo.set_size_request(84, 22);
        logo.set_content_fit(gtk::ContentFit::Contain);
        logo.set_valign(gtk::Align::Center);
        credits.append(&logo);
    }
    let label = widgets::label("Uses the TMDB API (not endorsed by TMDB).", "dim");
    label.set_hexpand(true);
    label.set_wrap(true);
    credits.append(&label);
    let tmdb_link = gtk::LinkButton::with_label("https://www.themoviedb.org/settings/api", "TMDB");
    let mdb_link = gtk::LinkButton::with_label("https://mdblist.com/preferences/", "MDBList");
    credits.append(&tmdb_link);
    credits.append(&mdb_link);
    group.add(&credits);
}
fn metadata_credentials(provider: &'static str) {
    let title = if provider == "tmdb" { "TMDB" } else { "MDBList" };
    let (dialog, body) = widgets::dialog(&format!("{title} metadata"), 480);
    crate::dialog_dismissal::add(&dialog, &body, "Cancel");
    let label = widgets::label(
        if provider == "tmdb" {
            "Enter your API Read Access Token (Bearer token) from TMDB settings."
        } else {
            "Enter your API key from MDBList preferences."
        },
        "dim",
    );
    label.set_wrap(true);
    body.append(&label);
    let entry =
        gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text("Stored securely in your desktop keyring").build();
    body.append(&entry);
    let message = widgets::label("", "dim");
    message.set_wrap(true);
    body.append(&message);
    let actions = widgets::hbox(8);
    let remove = gtk::Button::with_label("Remove token");
    let weak = dialog.downgrade();
    remove.connect_clicked(move |_| {
        let weak = weak.clone();
        nyx_core::cmd::background(
            move || crate::credentials::delete_for(provider, "metadata"),
            move |result| match result {
                Ok(()) => {
                    prefs::update(|p| if provider == "tmdb" { p.tmdb_enabled = false } else { p.mdblist_enabled = false });
                    crate::metadata::configure(prefs::metadata_config());
                    if let Some(d) = weak.upgrade() {
                        d.close();
                    }
                }
                Err(e) => window::status(&e.to_string()),
            },
        );
    });
    actions.append(&remove);
    let save = gtk::Button::with_label("Save token");
    save.add_css_class("suggested-action");
    let weak = dialog.downgrade();
    save.connect_clicked(move |button| {
        let secret = match nyx_media_model::Secret::new(entry.text().trim().into()) {
            Ok(s) => s,
            Err(e) => {
                message.set_text(&e.to_string());
                return;
            }
        };
        entry.set_text("");
        button.set_sensitive(false);
        let weak = weak.clone();
        let button = button.downgrade();
        let message = message.downgrade();
        nyx_core::cmd::background(
            move || crate::credentials::save_for(provider, "metadata", &secret),
            move |result| match result {
                Ok(()) => {
                    prefs::update(|p| if provider == "tmdb" { p.tmdb_enabled = true } else { p.mdblist_enabled = true });
                    crate::metadata::configure(prefs::metadata_config());
                    crate::library::refresh();
                    window::status("Metadata token saved · refreshing in the background");
                    if let Some(d) = weak.upgrade() {
                        d.close();
                    }
                }
                Err(e) => {
                    if let Some(b) = button.upgrade() {
                        b.set_sensitive(true);
                    }
                    if let Some(m) = message.upgrade() {
                        m.set_text(&e.to_string());
                    }
                }
            },
        );
    });
    actions.append(&save);
    body.append(&actions);
    dialog.present();
}
