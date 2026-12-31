//! Theater's playback policy; rendering and client FFI live in nyx-playback.
use gtk::{glib, prelude::*};
use crate::prefs::{SeriesPrefs, TrackPick};
use nyx_media_model::{
    AudioPick, AudioStream, ConversionQuality, MediaItem, PlaybackMode, PlaybackProgress, PlaybackRequest, PlaybackSource, PlaybackState, Previews,
};
use nyx_playback::{
    mpv::{Data, EndReason, Event, FORMAT_DOUBLE, FORMAT_FLAG, FORMAT_INT64, FORMAT_NODE, Mpv},
    video,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

type Failure = Rc<dyn Fn(&str)>;
type ReportingHold = RefCell<Option<gtk::gio::ApplicationHoldGuard>>;
thread_local! { static REPORTING_HOLDS: RefCell<Vec<std::rc::Weak<ReportingHold>>> = const { RefCell::new(Vec::new()) }; }
fn release_after<T: 'static>(holds: Vec<Rc<RefCell<Option<T>>>>, delay: std::time::Duration) {
    if !holds.is_empty() {
        glib::timeout_add_local_once(delay, move || {
            for hold in holds {
                hold.borrow_mut().take();
            }
        });
    }
}
pub fn finish_reporting_on_close() {
    let holds = REPORTING_HOLDS.with(|holds| holds.borrow_mut().drain(..).filter_map(|hold| hold.upgrade()).collect());
    release_after(holds, std::time::Duration::from_secs(2));
}

#[derive(Default)]
pub struct Playback {
    mpv: Option<Mpv>,
    owner: std::rc::Weak<RefCell<Self>>,
    window: glib::WeakRef<gtk::ApplicationWindow>,
    failure: Option<Failure>,
    duration: f64,
    pub position: f64,
    pub title: String,
    pub loaded: bool,
    loaded_once: bool,
    up_next_offered: bool,
    pub paused: bool,
    pub buffering: bool,
    pub speed: f64,
    /// The picture's shape, as mpv's `video-aspect-override`; "-1" is as made.
    pub shape: String,
    dwidth: i32,
    dheight: i32,
    pub tracks: serde_json::Value,
    pub chapters: serde_json::Value,
    remote: Option<Remote>,
    /// Whether what's open came from a server rather than a file.
    served: bool,
    resume_at: Option<f64>,
    initial_paused: bool,
    stream_offset: f64,
    part_end: Option<f64>,
    burned_subtitle: Option<i64>,
    base_mode: Option<PlaybackMode>,
    preferred_audio_id: Option<String>,
    generation: u64,
    pending_starts: u32,
    pending: Option<StreamPlan>,
    pending_seek: std::cell::Cell<Option<f64>>,
    requested_server: Option<nyx_media_model::ServerId>,
    subtitles: Vec<nyx_media_model::ExternalSubtitle>,
    subtitle_tracks: std::collections::HashMap<i64, i64>,
    subtitle_choice: Option<i64>,
    subtitle_load: u64,
    subtitle_mailbox: Rc<RefCell<Option<(i64, u64)>>>,
    subtitle_wake: Option<async_channel::Sender<()>>,
    stream_mailbox: Rc<RefCell<Option<(f64, bool, PlaybackMode)>>>,
    stream_wake: Option<async_channel::Sender<()>>,
    /// Where the stream last ended early and was reopened; a second early end there is a
    /// failure, not another retry.
    early_end_at: Option<f64>,
    /// Soundtracks the server can convert with, and the one asked for.
    audio_streams: Vec<AudioStream>,
    audio_choice: Option<AudioPick>,
    previews: Option<Previews>,
    /// This show's choices, until its tracks are known.
    remembered: Option<SeriesPrefs>,
}
impl Playback {
    pub fn attach(window: &gtk::ApplicationWindow, failure: Failure) -> Rc<RefCell<Self>> {
        let (stream_wake, receive) = async_channel::bounded(1);
        let (subtitle_wake, subtitle_receive) = async_channel::bounded(1);
        let mut state = Self::default();
        state.speed = 1.0;
        state.dwidth = 1280;
        state.dheight = 720;
        state.stream_wake = Some(stream_wake);
        state.subtitle_wake = Some(subtitle_wake);
        let stream_mailbox = state.stream_mailbox.clone();
        let subtitle_mailbox = state.subtitle_mailbox.clone();
        let player = Rc::new(RefCell::new(state));
        let weak_subtitles = Rc::downgrade(&player);
        glib::spawn_future_local(async move {
            while subtitle_receive.recv().await.is_ok() {
                let Some(player) = weak_subtitles.upgrade() else { break };
                let Some((id, generation)) = subtitle_mailbox.borrow_mut().take() else { continue };
                let current = {
                    let p = player.borrow();
                    p.generation == generation && p.subtitle_choice.is_none_or(|choice| choice == id)
                };
                if current {
                    Self::select_external_subtitle(&player, id);
                }
            }
        });
        let weak_requests = Rc::downgrade(&player);
        glib::spawn_future_local(async move {
            while receive.recv().await.is_ok() {
                let Some(player) = weak_requests.upgrade() else { break };
                let Some((position, paused, mode)) = stream_mailbox.borrow_mut().take() else { continue };
                Self::request_stream(&player, position, paused, mode);
            }
        });
        // A paused video sends no events, but its server ends a session it hasn't heard from.
        let weak_reports = Rc::downgrade(&player);
        glib::timeout_add_seconds_local(5, move || {
            let Some(player) = weak_reports.upgrade() else { return glib::ControlFlow::Break };
            if let Ok(mut p) = player.try_borrow_mut()
                && p.loaded
                && p.paused
            {
                p.report(false);
            }
            glib::ControlFlow::Continue
        });
        {
            let mut p = player.borrow_mut();
            p.owner = Rc::downgrade(&player);
            p.window = window.downgrade();
            p.failure = Some(failure);
        }
        player
    }
    fn queue_stream_request(&self, position: f64, paused: bool, mode: PlaybackMode) {
        *self.stream_mailbox.borrow_mut() = Some((position, paused, mode));
        if let Some(wake) = &self.stream_wake {
            let _ = wake.try_send(());
        }
    }
    fn queue_subtitle_request(&self, id: i64, generation: u64) {
        *self.subtitle_mailbox.borrow_mut() = Some((id, generation));
        if let Some(wake) = &self.subtitle_wake {
            let _ = wake.try_send(());
        }
    }
    fn initialize(&mut self) -> Result<(), String> {
        if self.mpv.is_some() {
            return Ok(());
        }
        let window = self.window.upgrade().ok_or("The playback window was closed")?;
        let player = self.owner.upgrade().ok_or("Playback was closed")?;
        let failure = self.failure.clone().ok_or("Playback is unavailable")?;
        let settings = crate::prefs::get();
        let hwdec = if settings.hwdec.is_empty() { "auto-safe" } else { settings.hwdec.as_str() };
        let result = Mpv::new(&[
            ("vo", "libmpv"),
            ("hwdec", hwdec),
            ("idle", "yes"),
            ("keep-open", "yes"),
            ("config", "no"),
            ("terminal", "no"),
            ("input-default-bindings", "no"),
        ]);
        let (mpv, rx) = match result {
            Ok(value) => value,
            Err(error) => {
                return Err(format!("Playback unavailable: {error}"));
            }
        };
        let weak_size = Rc::downgrade(&player);
        if let Err(error) = video::init(&window, &mpv, move || {
            weak_size
                .upgrade()
                .and_then(|p| {
                    let p = p.try_borrow().ok()?;
                    Some((p.dwidth.max(1), p.dheight.max(1)))
                })
                .unwrap_or((1280, 720))
        }) {
            return Err(format!("Video rendering unavailable: {error}"));
        }
        mpv.observe("time-pos", FORMAT_DOUBLE);
        mpv.observe("duration", FORMAT_DOUBLE);
        mpv.observe("pause", FORMAT_FLAG);
        mpv.observe("eof-reached", FORMAT_FLAG);
        mpv.observe("track-list", FORMAT_NODE);
        mpv.observe("chapter-list", FORMAT_NODE);
        mpv.observe("dwidth", FORMAT_INT64);
        mpv.observe("dheight", FORMAT_INT64);
        mpv.observe("speed", FORMAT_DOUBLE);
        mpv.observe("paused-for-cache", FORMAT_FLAG);
        let settings = crate::prefs::get();
        let _ = mpv.set_f64("volume", crate::prefs::sanitized_volume(settings.volume) * 100.0);
        let _ = mpv.set_flag("mute", settings.muted);
        if !settings.preferred_audio_lang.is_empty() {
            let _ = mpv.set_str("alang", &settings.preferred_audio_lang);
        }
        if !settings.preferred_sub_lang.is_empty() {
            let _ = mpv.set_str("slang", &settings.preferred_sub_lang);
        }
        let _ = mpv.set_f64("sub-scale", settings.sub_scale.clamp(0.5, 2.5));
        let _ = mpv.set_i64("sub-pos", settings.sub_pos.clamp(50, 100));
        self.mpv = Some(mpv);
        let weak = Rc::downgrade(&player);
        let failure = failure.clone();
        glib::spawn_future_local(async move {
            while rx.recv().await.is_ok() {
                let Some(player) = weak.upgrade() else { break };
                let mut opened = false;
                let mut retry = None;
                let mut failed = false;
                let mut completed = false;
                let mut finished_item = None;
                let mut p = player.borrow_mut();
                while let Some(event) = p.mpv.as_ref().and_then(Mpv::next_event) {
                    match event {
                        Event::StartFile => {
                            p.pending_starts = p.pending_starts.saturating_sub(1);
                        }
                        Event::Property { name, data: Data::Double(value) } if name == "time-pos" => {
                            if p.pending.is_none() && p.pending_starts == 0 {
                                p.position = value + p.stream_offset;
                                p.pending_seek.set(None);
                                if p.early_end_at.is_some_and(|e| p.position - e > 10.0) {
                                    p.early_end_at = None;
                                }
                            }
                        }
                        Event::Property { name, data: Data::Double(value) } if name == "duration" => {
                            if p.pending_starts == 0
                                && ((p.part_end.is_none() && p.stream_offset == 0.0 && !p.is_transcoding()) || p.duration <= 1.0)
                            {
                                p.duration = value + p.stream_offset;
                            }
                        }
                        Event::Property { name, data: Data::Int(value) } if name == "dwidth" && value > 0 => {
                            p.dwidth = value as i32;
                        }
                        Event::Property { name, data: Data::Int(value) } if name == "dheight" && value > 0 => {
                            p.dheight = value as i32;
                        }
                        Event::Property { name, data: Data::Double(value) } if name == "speed" && value > 0.0 => {
                            p.speed = value;
                        }
                        Event::Property { name, data: Data::Flag(value) } if name == "paused-for-cache" => {
                            p.buffering = value;
                        }
                        Event::FileLoaded if p.pending.is_none() && p.pending_starts == 0 => {
                            p.loaded = true;
                            p.loaded_once = true;
                            opened = true;
                            p.buffering = false;
                            if let Some(position) = p.resume_at.take() {
                                p.seek(position);
                                p.position = position;
                            }
                            // A conversion carries one soundtrack, whatever the file's numbering.
                            if let Some(aid) = p.preferred_audio_id.clone().filter(|_| !p.is_transcoding()) {
                                p.set_string("aid", &aid);
                            }
                            match p.preferred_subtitle() {
                                Some(id) if id >= 0 && p.burned_subtitle != Some(id) => {
                                    p.queue_subtitle_request(id, p.generation);
                                }
                                Some(-1) => p.set_string("sid", "no"),
                                Some(id) if id <= -2 => {
                                    let idx = (-id - 2 + 1).to_string();
                                    p.set_string("sid", &idx);
                                }
                                None if !crate::prefs::get().auto_subtitles => p.set_string("sid", "no"),
                                _ => {}
                            }
                            p.apply_remembered();
                            if p.initial_paused {
                                p.set_string("pause", "yes");
                                p.paused = true;
                                p.initial_paused = false;
                            }
                            p.report(true);
                            crate::inhibit::set_playing(p.loaded && !p.paused);
                        }
                        Event::Property { name, data: Data::Flag(true) } if name == "eof-reached" && p.pending_starts == 0 => {
                            p.handle_eof(&mut retry, &mut failed, &mut completed, &mut finished_item);
                        }
                        Event::Property { name, data: Data::Flag(value) } if name == "pause" && p.pending_starts == 0 => {
                            p.paused = value;
                            if p.loaded {
                                p.report(true);
                            }
                            crate::inhibit::set_playing(p.loaded && !p.paused);
                        }
                        Event::Property { name, data: Data::Node(value) } if name == "track-list" => {
                            p.tracks = value;
                            p.apply_remembered();
                        }
                        Event::Property { name, data: Data::Node(value) } if name == "chapter-list" => p.chapters = value,
                        Event::EndFile { reason: EndReason::Eof, error: None } if p.loaded && p.pending_starts == 0 => {
                            p.handle_eof(&mut retry, &mut failed, &mut completed, &mut finished_item);
                        }
                        Event::EndFile { error: Some(_), .. } if p.pending_starts == 0 => {
                            if p.remote.as_ref().is_some_and(|r| r.mode == PlaybackMode::Direct && r.allow_transcode) {
                                retry = Some((p.resume_at.unwrap_or(p.position), p.paused, PlaybackMode::Transcode));
                                p.loaded = false;
                            } else if p.pending.is_none() {
                                p.finish_remote(false);
                                p.loaded = false;
                                failed = true;
                            }
                            crate::inhibit::set_playing(false);
                        }
                        _ => {}
                    }
                }
                if p.loaded {
                    p.report(false);
                }
                let (autoplay_next, up_next_seconds) = {
                    let prefs = crate::prefs::get();
                    (prefs.autoplay_next, crate::prefs::sanitized_up_next_seconds(prefs.up_next_seconds))
                };
                if p.duration - p.position > up_next_seconds as f64 {
                    p.up_next_offered = false;
                }
                let preview = if p.loaded
                    && !p.paused
                    && !p.up_next_offered
                    && autoplay_next
                    && up_next_seconds > 0
                    && p.duration > 60.0
                    && !crate::inhibit::stops_after_this()
                    && p.duration - p.position <= up_next_seconds as f64
                    && !crate::playlists::has_queue()
                {
                    p.up_next_offered = true;
                    p.remote.as_ref().map(|r| r.media.clone())
                } else {
                    None
                };
                let failed_position = (p.position.max(0.0) * 1000.0) as u64;
                let local = p.media().is_none() && !p.served;
                drop(p);
                if opened {
                    crate::now_playing::set_stage(crate::now_playing::Stage::Playing);
                    crate::library::playback_opened();
                }
                if let Some(item) = preview
                    && let Some(next) = crate::library::next_episode(&item)
                {
                    crate::window::preview_up_next(next);
                }
                if completed && crate::inhibit::stops_after_this() {
                    crate::inhibit::finish_after_this(&player);
                } else if completed {
                    let more = if crate::playlists::has_queue() {
                        let more = crate::playlists::can_step(1);
                        if more {
                            crate::playlists::advance(1);
                        }
                        more
                    } else {
                        finished_item.is_some_and(|item| crate::library::up_next(&item))
                    };
                    if !more {
                        crate::window::playback_finished();
                    }
                }
                if failed && !crate::library::try_next_source(failed_position) {
                    failure(if local {
                        "The file is missing, damaged or in a format Theater can't read."
                    } else {
                        "Playback failed. Check the server connection and selected playback mode."
                    });
                }
                if let Some((position, paused, mode)) = retry {
                    Self::request_stream(&player, position, paused, mode);
                }
            }
        });
        Ok(())
    }
    fn handle_eof(
        &mut self,
        retry: &mut Option<(f64, bool, PlaybackMode)>,
        failed: &mut bool,
        completed: &mut bool,
        finished_item: &mut Option<MediaItem>,
    ) {
        if !self.loaded {
            return;
        }
        let tolerance = (self.duration * 0.01).max(5.0);
        if self.part_end.is_some_and(|end| end + 0.001 < self.duration) {
            *retry = Some((
                self.part_end.unwrap(),
                self.paused,
                self.remote.as_ref().map(|r| r.mode).unwrap_or(PlaybackMode::Direct),
            ));
            self.loaded = false;
        } else if self.remote.is_none() || self.duration <= 0.0 || self.position >= self.duration - tolerance {
            *finished_item = self.remote.as_ref().map(|r| r.media.clone());
            self.early_end_at = None;
            self.finish_remote(false);
            self.loaded = false;
            *completed = true;
            crate::inhibit::set_playing(false);
        } else {
            let at = self.position;
            if ended_there_before(self.early_end_at, at) {
                self.early_end_at = None;
                self.finish_remote(false);
                *failed = true;
            } else {
                self.early_end_at = Some(at);
                *retry = Some((at, self.paused, self.remote.as_ref().map(|r| r.mode).unwrap_or(PlaybackMode::Direct)));
            }
            self.loaded = false;
            crate::inhibit::set_playing(false);
        }
    }
    pub fn begin_request(&mut self, server: nyx_media_model::ServerId) -> u64 {
        self.requested_server = Some(server);
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.generation
    }
    /// Give up on a title that's still being prepared; what's already playing stays.
    pub fn cancel_request(&mut self) -> bool {
        let waiting = self.requested_server.take().is_some();
        if waiting {
            self.generation = self.generation.wrapping_add(1);
        }
        waiting
    }
    pub fn accepts_request(&self, generation: u64) -> bool {
        self.generation == generation
    }
    pub fn open(&mut self, uri: &str) -> Result<(), String> {
        self.open_with_options(uri, false, true)
    }
    fn open_with_options(&mut self, uri: &str, paused: bool, reset_user_choices: bool) -> Result<(), String> {
        self.initialize()?;
        self.finish_remote(false);
        crate::window::reset_up_next();
        self.up_next_offered = false;
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.pending_seek.set(None);
        self.resume_at = None;
        self.initial_paused = paused;
        self.served = false;
        self.stream_offset = 0.0;
        self.part_end = None;
        self.burned_subtitle = None;
        self.buffering = false;
        self.requested_server = None;
        self.subtitles.clear();
        self.subtitle_tracks.clear();
        self.audio_streams.clear();
        self.previews = None;
        if reset_user_choices {
            self.audio_choice = None;
            self.remembered = None;
            self.subtitle_choice = None;
            self.preferred_audio_id = None;
            self.base_mode = None;
        }
        self.subtitle_load = self.subtitle_load.wrapping_add(1);
        let mpv = self.mpv.as_ref().ok_or("Playback is unavailable")?;
        if reset_user_choices {
            self.shape = "-1".into();
            // A new title gets its own early-end retry; a retry of this one doesn't.
            self.early_end_at = None;
        }
        let _ = mpv.set_str("video-aspect-override", &self.shape);
        if reset_user_choices {
            let _ = mpv.set_f64("speed", 1.0);
            self.speed = 1.0;
        }
        mpv.set_flag("pause", paused)?;
        mpv.command(&["loadfile", uri, "replace"])?;
        self.pending_starts += 1;
        self.title =
            gtk::gio::File::for_uri(uri).basename().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "Video".into());
        self.duration = 0.0;
        self.position = 0.0;
        self.loaded = false;
        self.loaded_once = false;
        self.paused = paused;
        self.tracks = serde_json::Value::Null;
        self.chapters = serde_json::Value::Null;
        crate::inhibit::set_playing(false);
        Ok(())
    }
    pub fn open_remote(
        &mut self,
        source: PlaybackSource,
        item: MediaItem,
        client: crate::servers::Client,
        resume_ms: u64,
        version_id: String,
        allow_transcode: bool,
    ) -> Result<(), String> {
        self.open_remote_with_options(source, item, client, (resume_ms > 0).then(|| (resume_ms as f64 / 1000.0 - 3.0).max(0.0)), version_id, allow_transcode, false, true)
    }
    #[allow(clippy::too_many_arguments)]
    fn open_remote_with_options(
        &mut self,
        source: PlaybackSource,
        mut item: MediaItem,
        client: crate::servers::Client,
        seek_to: Option<f64>,
        version_id: String,
        allow_transcode: bool,
        paused: bool,
        reset_user_choices: bool,
    ) -> Result<(), String> {
        let opened = (|| {
            if !source.headers.is_empty() {
                return Err("Unsupported playback authentication");
            }
            let timeline = nyx_playback::timeline::concatenate(
                std::iter::once(source.url.as_str()).chain(source.additional_urls.iter().map(String::as_str)),
            )
            .ok_or("The server returned an empty playback source")?;
            self.open_with_options(&timeline, paused, reset_user_choices).map_err(|_| "Playback could not start")
        })();
        if let Err(error) = opened {
            client.discard_session(source.session_id, source.mode);
            return Err(error.into());
        }
        self.served = true;
        // The library's copy of a title carries no intro or credits times.
        if !source.markers.is_empty() {
            item.metadata.markers = source.markers;
        }
        self.title = item.title.clone();
        self.duration = source.duration_ms.or(item.duration_ms).unwrap_or_default() as f64 / 1000.0;
        self.part_end = source.part_end_ms.map(|end| end as f64 / 1000.0);
        self.burned_subtitle = source.burned_subtitle;
        self.stream_offset = source.stream_offset_ms as f64 / 1000.0;
        self.position = self.stream_offset;
        self.resume_at = (source.mode == PlaybackMode::Direct).then_some(seek_to).flatten().map(|s| s.max(self.stream_offset));
        if self.base_mode.is_none() {
            self.base_mode = Some(source.mode);
        }
        self.subtitles = source.subtitles;
        self.audio_streams = source.audio;
        self.previews = source.previews;
        if reset_user_choices && let Some(series) = crate::prefs::for_series(&item) {
            if let Some(speed) = series.speed {
                self.speed = speed.clamp(0.25, 4.0);
                self.set_number("speed", self.speed);
            }
            self.audio_choice = audio_language(&series);
            self.remembered = Some(series);
        }
        self.remote = Some(Remote::new(client, item, source.session_id, version_id, source.mode, allow_transcode));
        Ok(())
    }
    fn is_transcoding(&self) -> bool {
        self.pending.is_some() || self.remote.as_ref().is_some_and(|r| r.mode == PlaybackMode::Transcode)
    }
    fn request_stream(player: &Rc<RefCell<Self>>, position: f64, paused: bool, mode: PlaybackMode) {
        let prepared = {
            let mut p = player.borrow_mut();
            let plan = p
                .remote
                .as_ref()
                .map(|r| StreamPlan {
                    client: r.client.clone(),
                    item: r.media.clone(),
                    version: r.version.clone(),
                    subtitle_choice: p.preferred_subtitle(),
                    mode,
                    burn_subtitle: p
                        .preferred_subtitle()
                        .and_then(|id| p.subtitles.iter().find(|track| track.id == id && track.burn_in).map(|_| id))
                        .or(Some(-1)),
                    audio: p.audio_choice.clone(),
                })
                .or_else(|| p.pending.clone());
            let Some(plan) = plan else { return };
            let position = position.max(0.0).min(if p.duration > 0.5 { p.duration - 0.5 } else { p.duration.max(0.0) });
            p.finish_remote(true);
            if let Some(m) = &p.mpv {
                let _ = m.command(&["stop"]);
            }
            p.generation = p.generation.wrapping_add(1);
            p.pending = Some(plan.clone());
            p.loaded = false;
            p.position = position;
            p.resume_at = None;
            (plan, p.generation, position)
        };
        let (plan, generation, position) = prepared;
        crate::window::status(&format!("Preparing {} playback…", plan.client.label()));
        // Settings belong to this thread; a worker would read the defaults.
        let quality = conversion_quality();
        let worker = plan.clone();
        let label = plan.client.label();
        let weak = Rc::downgrade(player);
        nyx_core::cmd::background(
            move || {
                worker.client.resolve(PlaybackRequest {
                    burn_subtitle: worker.burn_subtitle,
                    quality,
                    audio: worker.audio,
                    item: worker.item.id,
                    version_id: worker.version,
                    position_ms: (position * 1000.0) as u64,
                    mode: worker.mode,
                })
            },
            move |result| {
                let Some(player) = weak.upgrade() else {
                    if let Ok(source) = result {
                        plan.client.discard_session(source.session_id, source.mode);
                    }
                    return;
                };
                let mut p = player.borrow_mut();
                if p.generation != generation {
                    if let Ok(source) = result {
                        plan.client.discard_session(source.session_id, source.mode);
                    }
                    return;
                }
                p.pending = None;
                let result = result.map_err(|error| error.to_string()).and_then(|source| {
                    p.open_remote_with_options(
                        source,
                        plan.item,
                        plan.client,
                        (position > 0.0).then_some(position),
                        plan.version,
                        plan.mode == PlaybackMode::Direct,
                        paused,
                        false,
                    )?;
                    p.subtitle_choice = plan.subtitle_choice;
                    Ok(())
                });
                drop(p);
                match result {
                    Ok(()) => crate::window::status(&format!(
                        "{label} · {}",
                        if plan.mode == PlaybackMode::Transcode { "Transcoding" } else { "Direct Play" }
                    )),
                    Err(error) => {
                        if !crate::library::try_next_source((position.max(0.0) * 1000.0) as u64) {
                            crate::window::playback_failed(&error)
                        }
                    }
                }
            },
        );
    }
    fn report(&mut self, force: bool) {
        if let Some(remote) = &mut self.remote
            && (force || remote.reported.elapsed().as_secs() >= 10)
        {
            remote.send(if self.paused { PlaybackState::Paused } else { PlaybackState::Playing }, self.position, self.duration);
        }
    }
    fn finish_remote(&mut self, intra_seek: bool) {
        if let Some(mut remote) = self.remote.take() {
            if !self.loaded_once && remote.mode == PlaybackMode::Direct {
                remote.client.discard_session(remote.session, remote.mode);
                return;
            }
            if intra_seek {
                remote.client.discard_session(remote.session, remote.mode);
                return;
            }
            remote.send(PlaybackState::Stopped, self.resume_at.unwrap_or(self.position), self.duration);
        }
    }
    /// The track picked in the player, else the server's default when automatic
    /// subtitles are on.
    fn preferred_subtitle(&self) -> Option<i64> {
        self.subtitle_choice.or_else(|| {
            crate::prefs::get()
                .auto_subtitles
                .then(|| self.subtitles.iter().find(|track| track.selected).map(|track| track.id))
                .flatten()
        })
    }
    pub fn is_buffering(&self) -> bool {
        self.buffering || (self.has_video() && !self.loaded)
    }
    pub fn subtitle_options(&self) -> Vec<(i64, String, String, bool)> {
        self.subtitles
            .iter()
            .filter(|track| !self.subtitle_tracks.contains_key(&track.id))
            .map(|track| (track.id, track.title.clone(), track.language.clone(), self.burned_subtitle == Some(track.id)))
            .collect()
    }
    /// Subtitle files not loaded yet that don't need the video converted.
    pub fn sidecar_subtitles(&self) -> Vec<(i64, String)> {
        self.subtitles
            .iter()
            .filter(|track| !track.burn_in && !self.subtitle_tracks.contains_key(&track.id))
            .map(|track| (track.id, if track.title.is_empty() { track.language.clone() } else { track.title.clone() }))
            .collect()
    }
    pub fn set_shape(&mut self, ratio: &str) {
        self.shape = ratio.into();
        self.set_string("video-aspect-override", ratio);
    }
    /// The next speed up or down; the one now in use.
    pub fn step_speed(&mut self, faster: bool) -> f64 {
        let speed = next_speed(self.speed, faster);
        self.speed = speed;
        self.set_speed(speed);
        speed
    }
    /// Seek to the next chapter, or this one's start, or the one before; its name.
    pub fn step_chapter(&self, forward: bool) -> Option<String> {
        let list = self.chapters.as_array().filter(|c| !c.is_empty())?;
        let starts: Vec<f64> = list.iter().map(|c| c["time"].as_f64().unwrap_or_default()).collect();
        let index = next_chapter(&starts, self.position, forward)?;
        self.seek(starts[index]);
        Some(list[index]["title"].as_str().map(String::from).unwrap_or_else(|| format!("Chapter {}", index + 1)))
    }
    /// Follow what was chosen for this show's last episode, once the tracks are known.
    fn apply_remembered(&mut self) {
        if !self.loaded || self.remembered.is_none() || self.tracks.as_array().is_none_or(|t| t.is_empty()) {
            return;
        }
        let Some(series) = self.remembered.take() else { return };
        let tracks = |kind: &str| -> Vec<(String, TrackPick)> {
            let all = self.tracks.as_array().into_iter().flatten();
            all.filter(|t| t["type"].as_str() == Some(kind)).map(|t| (t["id"].to_string(), track_pick(t))).collect()
        };
        let (audio, subs) = (tracks("audio"), tracks("sub"));
        if let Some(pick) = &series.audio
            && !self.is_transcoding()
            && let Some(at) = best_track(pick, audio.iter().map(|(_, t)| t))
        {
            self.pick_track("aid", &audio[at].0);
        }
        if series.subtitles_off {
            self.pick_track("sid", "no");
        } else if let Some(pick) = &series.subtitle {
            if let Some(at) = best_track(pick, subs.iter().map(|(_, t)| t)) {
                self.pick_track("sid", &subs[at].0);
            } else {
                let files: Vec<_> =
                    self.subtitles.iter().map(|t| TrackPick { language: t.language.clone(), title: t.title.clone() }).collect();
                if let Some(at) = best_track(pick, files.iter()) {
                    let id = self.subtitles[at].id;
                    self.subtitle_choice = Some(id);
                    self.queue_subtitle_request(id, self.generation);
                }
            }
        }
    }
    fn remember(&self, change: impl FnOnce(&mut SeriesPrefs)) {
        if let Some(media) = self.media() {
            crate::prefs::remember_for_series(media, change);
        }
    }
    /// Soundtracks to offer while the server converts, when it can switch between them.
    pub fn conversion_audio(&self) -> &[AudioStream] {
        if self.is_transcoding() { &self.audio_streams } else { &[] }
    }
    /// Convert again with another soundtrack, from here.
    pub fn choose_conversion_audio(&mut self, id: i64) {
        let Some(stream) = self.audio_streams.iter().find(|s| s.id == id).cloned() else { return };
        self.audio_choice = Some(AudioPick::Stream(id));
        self.remember(|s| s.audio = Some(TrackPick { language: stream.language, title: stream.title }));
        self.queue_stream_request(self.position, self.paused, PlaybackMode::Transcode);
    }
    /// The quality in use when the server converts; None when it plays the file itself.
    pub fn quality(&self) -> Option<ConversionQuality> {
        self.is_transcoding().then(conversion_quality)
    }
    /// Convert at `quality`, or play the file itself, from here.
    pub fn set_quality(&mut self, quality: Option<ConversionQuality>) {
        if self.media().is_none() || self.quality() == quality {
            return;
        }
        if let Some(quality) = quality {
            crate::prefs::update(|p| p.conversion_quality = quality.key());
        } else if self.burned_subtitle.is_some() {
            // Only a conversion can draw these.
            self.subtitle_choice = Some(-1);
        }
        let mode = if quality.is_some() { PlaybackMode::Transcode } else { PlaybackMode::Direct };
        self.base_mode = Some(mode);
        self.queue_stream_request(self.position, self.paused, mode);
    }
    pub fn previews(&self) -> Option<(crate::servers::Client, Previews)> {
        Some((self.remote.as_ref()?.client.clone(), self.previews.clone()?))
    }
    /// Pick a track, and keep it for the rest of the show.
    pub fn choose_track(&mut self, property: &str, id: &str) {
        let pick = self.tracks.as_array().into_iter().flatten().find(|t| {
            t["type"].as_str() == Some(if property == "aid" { "audio" } else { "sub" }) && is_track(t, id)
        });
        let pick = pick.map(track_pick);
        self.remember(|s| match property {
            "aid" => s.audio = pick,
            _ => (s.subtitle, s.subtitles_off) = (pick, id == "no"),
        });
        self.pick_track(property, id);
    }
    fn pick_track(&mut self, property: &str, id: &str) {
        if property == "aid" {
            self.preferred_audio_id = Some(id.to_owned());
            // The server counts streams as FFmpeg does, so a conversion can keep this one.
            let index = self.tracks.as_array().into_iter().flatten().find(|t| t["type"] == "audio" && is_track(t, id));
            let index = index.and_then(|t| t["ff-index"].as_i64());
            self.audio_choice = self.audio_streams.iter().find(|s| Some(s.id) == index).map(|s| AudioPick::Stream(s.id));
        }
        if property == "sid" {
            self.subtitle_load = self.subtitle_load.wrapping_add(1);
            self.subtitle_choice = Some(if id == "no" {
                -1
            } else {
                self.subtitle_tracks
                    .iter()
                    .find_map(|(external, loaded)| (Some(*loaded) == id.parse::<i64>().ok()).then_some(*external))
                    .unwrap_or_else(|| {
                        id.parse::<i64>().ok().map(|n| -1 - n).unwrap_or(-2)
                    })
            });
        }
        self.set_string(property, id);
        if property == "sid" && self.burned_subtitle.is_some() {
            let mode = self.base_mode.unwrap_or(PlaybackMode::Direct);
            self.queue_stream_request(self.position, self.paused, mode);
        }
    }
    pub fn subtitles_burned(&self) -> bool {
        self.burned_subtitle.is_some()
    }
    /// Pick a subtitle file, and keep it for the rest of the show.
    pub fn choose_external_subtitle(player: &Rc<RefCell<Self>>, id: i64) {
        {
            let p = player.borrow();
            let pick = p.subtitles.iter().find(|t| t.id == id);
            let pick = pick.map(|t| TrackPick { language: t.language.clone(), title: t.title.clone() });
            p.remember(|s| (s.subtitle, s.subtitles_off) = (pick, false));
        }
        Self::select_external_subtitle(player, id);
    }
    fn select_external_subtitle(player: &Rc<RefCell<Self>>, id: i64) {
        let prepared = {
            let mut p = player.borrow_mut();
            let Some(track) = p.subtitles.iter().find(|track| track.id == id).cloned() else { return };
            let Some(remote) = &p.remote else { return };
            let client = remote.client.clone();
            p.subtitle_choice = Some(id);
            p.subtitle_load = p.subtitle_load.wrapping_add(1);
            if track.burn_in || p.burned_subtitle.is_some() {
                if p.burned_subtitle == Some(id) {
                    return;
                }
                let mode = if track.burn_in { PlaybackMode::Transcode } else { p.base_mode.unwrap_or(PlaybackMode::Direct) };
                p.queue_stream_request(p.position, p.paused, mode);
                return;
            }
            if let Some(loaded) = p.subtitle_tracks.get(&id) {
                p.set_string("sid", &loaded.to_string());
                return;
            }
            (track, client, p.generation, p.subtitle_load)
        };
        let (track, client, generation, load) = prepared;
        let url = track.url.clone();
        let weak = Rc::downgrade(player);
        crate::window::status("Loading subtitles…");
        nyx_core::cmd::background(
            move || client.subtitle(&url),
            move |result| {
                let Some(player) = weak.upgrade() else { return };
                let mut p = player.borrow_mut();
                if p.generation != generation || p.subtitle_load != load || p.subtitle_choice != Some(id) {
                    return;
                }
                let result = result.map_err(|error| error.to_string()).and_then(|text| {
                    let mpv = p.mpv.as_ref().ok_or("Playback is unavailable")?;
                    let memory = format!("memory://{text}");
                    mpv.command(&["sub-add", &memory, "select", &track.title, &track.language])
                        .map_err(|_| "Subtitles could not be loaded")?;
                    if let Some(loaded) = mpv.get_i64("sid") {
                        p.subtitle_tracks.insert(id, loaded);
                    }
                    Ok(())
                });
                drop(p);
                match result {
                    Ok(()) => crate::window::status("Subtitles loaded"),
                    Err(error) => crate::window::status(&error),
                }
            },
        );
    }
    pub fn toggle(&self) {
        if let Some(mpv) = &self.mpv {
            let _ = mpv.command(&["cycle", "pause"]);
        }
    }
    pub fn seek_by(&self, delta: f64) {
        if self.is_transcoding() {
            let base = self.pending_seek.get().unwrap_or(self.position);
            let target = (base + delta).clamp(0.0, if self.duration > 0.5 { self.duration - 0.5 } else { self.duration.max(0.0) });
            self.pending_seek.set(Some(target));
            self.seek(target);
            return;
        }
        if let Some(end) = self.part_end {
            let base = self.pending_seek.get().unwrap_or(self.position);
            let target = (base + delta).clamp(0.0, if self.duration > 0.5 { self.duration - 0.5 } else { self.duration.max(0.0) });
            if target < self.stream_offset || target >= end {
                self.pending_seek.set(Some(target));
                self.seek(target);
                return;
            }
        }
        if let Some(mpv) = &self.mpv {
            let _ = mpv.command(&["seek", &delta.to_string(), "relative"]);
        }
    }
    pub fn seek(&self, position: f64) {
        if self.is_transcoding() || self.part_end.is_some_and(|end| position < self.stream_offset || position >= end) {
            let mode = self
                .remote
                .as_ref()
                .map(|r| r.mode)
                .or_else(|| self.pending.as_ref().map(|p| p.mode))
                .unwrap_or(PlaybackMode::Direct);
            self.queue_stream_request(position, self.paused, mode);
            return;
        }
        if let Some(mpv) = &self.mpv {
            let _ = mpv.command(&["seek", &(position - self.stream_offset).max(0.0).to_string(), "absolute+exact"]);
        }
    }
    pub fn number(&self, name: &str) -> f64 {
        self.mpv.as_ref().and_then(|m| m.get_f64(name)).unwrap_or_default()
    }
    pub fn set_number(&self, name: &str, value: f64) {
        if let Some(m) = &self.mpv {
            let _ = m.set_f64(name, value);
        }
    }
    pub fn set_string(&self, name: &str, value: &str) {
        if let Some(m) = &self.mpv {
            let _ = m.set_str(name, value);
        }
    }
    pub fn seek_fast(&self, position: f64) {
        // The shared seek bar commits an exact seek after the drag settles.
        if self.is_transcoding() || self.part_end.is_some_and(|end| position < self.stream_offset || position >= end) {
            return;
        }
        if let Some(m) = &self.mpv {
            let _ = m.command(&["seek", &(position - self.stream_offset).max(0.0).to_string(), "absolute+keyframes"]);
        }
    }
    pub fn set_volume(&self, value: f64) {
        let value = value.clamp(0.0, 1.0);
        crate::prefs::update(|p| {
            p.volume = value;
            if value > 0.0 {
                p.muted = false;
            }
        });
        self.set_number("volume", value * 100.0);
        self.set_string("mute", if crate::prefs::get().muted { "yes" } else { "no" });
    }
    pub fn toggle_mute(&self) {
        crate::prefs::update(|p| p.muted = !p.muted);
        self.set_string("mute", if crate::prefs::get().muted { "yes" } else { "no" });
    }
    pub fn set_speed(&self, value: f64) {
        let value = value.clamp(0.25, 4.0);
        self.remember(|s| s.speed = Some(value));
        self.set_number("speed", value);
    }
    pub fn apply_playback_prefs(&self) {
        let s = crate::prefs::get();
        let hwdec = if s.hwdec.is_empty() { "auto-safe" } else { s.hwdec.as_str() };
        self.set_string("hwdec", hwdec);
        self.set_string("alang", &s.preferred_audio_lang);
        self.set_string("slang", &s.preferred_sub_lang);
        self.set_number("sub-scale", s.sub_scale.clamp(0.5, 2.5));
        self.set_number("sub-pos", s.sub_pos.clamp(50, 100) as f64);
    }
    pub fn set_audio_delay(&self, delta: f64) {
        let next = if delta == 0.0 { 0.0 } else { (self.number("audio-delay") + delta).clamp(-10.0, 10.0) };
        self.set_number("audio-delay", next);
    }
    pub fn set_sub_delay(&self, delta: f64) {
        let next = if delta == 0.0 { 0.0 } else { (self.number("sub-delay") + delta).clamp(-10.0, 10.0) };
        self.set_number("sub-delay", next);
    }
    pub fn set_sub_scale(&self, delta: f64) {
        let next = (crate::prefs::get().sub_scale + delta).clamp(0.5, 2.5);
        crate::prefs::update(|p| p.sub_scale = next);
        self.set_number("sub-scale", next);
    }
    pub fn set_sub_pos(&self, delta: i64) {
        let next = (crate::prefs::get().sub_pos + delta).clamp(50, 100);
        crate::prefs::update(|p| p.sub_pos = next);
        self.set_number("sub-pos", next as f64);
    }
    pub fn stats_summary(&self) -> String {
        let res = if self.dwidth > 0 && self.dheight > 0 {
            format!("{}×{}", self.dwidth, self.dheight)
        } else {
            "—".into()
        };
        let vcodec = self.mpv.as_ref().and_then(|m| m.get_str("video-codec")).unwrap_or_else(|| "—".into());
        let acodec = self.mpv.as_ref().and_then(|m| m.get_str("audio-codec-name")).unwrap_or_else(|| "—".into());
        let fps = self.number("estimated-vf-fps");
        let bitrate = self.number("video-bitrate") / 1_000_000.0;
        let mode = if self.is_transcoding() { "Transcode" } else { "Direct Play" };
        let speed = self.number("speed");
        format!(
            "Mode: {mode}\nVideo: {res} · {vcodec}{}\nAudio: {acodec} (delay {:+.1}s)\nSubtitles: delay {:+.1}s · scale {:.1}×\nSpeed: {speed:.2}×{}",
            if fps > 1.0 { format!(" · {fps:.2} fps") } else { String::new() },
            self.number("audio-delay"),
            self.number("sub-delay"),
            self.number("sub-scale"),
            if bitrate > 0.1 { format!("\nBitrate: {bitrate:.1} Mbps") } else { String::new() },
        )
    }
    pub fn markers(&self) -> Vec<nyx_media_model::Marker> {
        if let Some(m) = self.media()
            && !m.metadata.markers.is_empty()
        {
            return m.metadata.markers.clone();
        }
        let mut out = Vec::new();
        let Some(chapters) = self.chapters.as_array() else { return out };
        let dur_ms = (self.duration() * 1000.0).max(0.0) as u64;
        for (i, ch) in chapters.iter().enumerate() {
            let title = ch["title"].as_str().unwrap_or_default().to_lowercase();
            let kind = if title.contains("intro") || title.contains("opening") || title == "op" || title.contains("recap") {
                Some(nyx_media_model::MarkerKind::Intro)
            } else if title.contains("credit") || title.contains("ending") || title == "ed" || title.contains("outro") {
                Some(nyx_media_model::MarkerKind::Credits)
            } else {
                None
            };
            if let Some(kind) = kind {
                let start_ms = (ch["time"].as_f64().unwrap_or_default().max(0.0) * 1000.0) as u64;
                let end_ms = chapters
                    .get(i + 1)
                    .and_then(|next| next["time"].as_f64())
                    .map(|t| (t.max(0.0) * 1000.0) as u64)
                    .unwrap_or(dur_ms);
                if end_ms > start_ms {
                    out.push(nyx_media_model::Marker { kind: Some(kind), start_ms, end_ms });
                }
            }
        }
        out
    }
    pub fn uses_server(&self, server: &nyx_media_model::ServerId) -> bool {
        self.remote.as_ref().is_some_and(|remote| remote.media.id.server == *server)
            || self.pending.as_ref().is_some_and(|plan| plan.item.id.server == *server)
            || self.requested_server.as_ref() == Some(server)
    }
    pub fn cancel_server(&mut self, server: &nyx_media_model::ServerId) {
        if self.remote.as_ref().is_some_and(|remote| remote.media.id.server == *server) {
            self.close();
            return;
        }
        if self.requested_server.as_ref() == Some(server)
            || self.pending.as_ref().is_some_and(|plan| plan.item.id.server == *server)
        {
            self.generation = self.generation.wrapping_add(1);
            self.pending = None;
            self.requested_server = None;
        }
    }
    /// The server title playing or about to; None for a local file.
    pub fn media(&self) -> Option<&MediaItem> {
        self.remote.as_ref().map(|r| &r.media).or_else(|| self.pending.as_ref().map(|p| &p.item))
    }
    pub fn has_video(&self) -> bool {
        !self.title.is_empty() && (self.loaded || self.remote.is_some() || self.pending.is_some())
    }
    /// Playing, or about to once it has loaded: what keeps the computer awake.
    pub fn is_active(&self) -> bool {
        self.has_video() && !self.paused
    }
    pub fn close(&mut self) {
        crate::inhibit::forget_after_this();
        self.audio_streams.clear();
        self.audio_choice = None;
        self.previews = None;
        self.remembered = None;
        crate::playlists::clear_queue();
        crate::window::reset_up_next();
        self.finish_remote(false);
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.pending_seek.set(None);
        self.resume_at = None;
        self.initial_paused = false;
        self.stream_offset = 0.0;
        self.part_end = None;
        self.burned_subtitle = None;
        self.base_mode = None;
        self.early_end_at = None;
        self.up_next_offered = false;
        self.paused = false;
        self.buffering = false;
        self.preferred_audio_id = None;
        self.requested_server = None;
        self.subtitles.clear();
        self.subtitle_tracks.clear();
        self.subtitle_choice = None;
        self.subtitle_load = self.subtitle_load.wrapping_add(1);
        if let Some(m) = &self.mpv {
            let _ = m.command(&["stop"]);
        }
        video::clear();
        self.title.clear();
        self.loaded = false;
        self.loaded_once = false;
        self.position = 0.0;
        self.duration = 0.0;
        self.tracks = serde_json::Value::Null;
        self.chapters = serde_json::Value::Null;
        crate::inhibit::set_playing(false);
    }
    pub fn duration(&self) -> f64 {
        self.duration
    }
    pub fn shutdown(&mut self) {
        if let Some(remote) = &self.remote {
            remote.closing.store(true, Ordering::Relaxed);
        }
        self.finish_remote(false);
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        crate::inhibit::set_playing(false);
        video::shutdown();
        if let Some(mpv) = self.mpv.take() {
            mpv.destroy_later();
        }
    }
}
impl Drop for Playback {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Whether a stream already reopened after ending early has ended at the same place.
fn ended_there_before(before: Option<f64>, at: f64) -> bool {
    before.is_some_and(|e| (e - at).abs() < 5.0)
}
const SPEEDS: [f64; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0];
fn next_speed(now: f64, faster: bool) -> f64 {
    let now = if now > 0.0 { now } else { 1.0 };
    if faster {
        SPEEDS.into_iter().find(|s| *s > now + 0.001).unwrap_or(3.0)
    } else {
        SPEEDS.into_iter().rev().find(|s| *s < now - 0.001).unwrap_or(0.25)
    }
}
/// The chapter to jump to from `at`; None past the last one.
fn next_chapter(starts: &[f64], at: f64, forward: bool) -> Option<usize> {
    let current = starts.iter().rposition(|s| *s <= at + 0.5);
    let target = match (forward, current) {
        (true, Some(i)) => i + 1,
        (_, None) => 0,
        (false, Some(i)) if at - starts[i] > 3.0 => i,
        (false, Some(i)) => i.saturating_sub(1),
    };
    (target < starts.len()).then_some(target)
}

#[derive(Clone)]
struct StreamPlan {
    client: crate::servers::Client,
    item: MediaItem,
    version: String,
    subtitle_choice: Option<i64>,
    mode: PlaybackMode,
    burn_subtitle: Option<i64>,
    audio: Option<AudioPick>,
}
pub fn conversion_quality() -> ConversionQuality {
    ConversionQuality::from_key(&crate::prefs::get().conversion_quality)
}
/// The language to convert a show's sound in, from an earlier choice.
pub fn audio_language(series: &SeriesPrefs) -> Option<AudioPick> {
    series.audio.as_ref().filter(|a| !a.language.is_empty()).map(|a| AudioPick::Language(a.language.clone()))
}
/// Whether `id`, as mpv's `aid` and `sid` take it, names this track.
fn is_track(track: &serde_json::Value, id: &str) -> bool {
    id.parse::<i64>().is_ok_and(|id| track["id"].as_i64() == Some(id))
}
fn track_pick(track: &serde_json::Value) -> TrackPick {
    let text = |key: &str| track[key].as_str().unwrap_or_default().to_owned();
    TrackPick { language: text("lang"), title: text("title") }
}
/// The track most like an earlier choice: the same one, else the first in its language.
fn best_track<'a>(pick: &TrackPick, tracks: impl Iterator<Item = &'a TrackPick>) -> Option<usize> {
    let tracks: Vec<_> = tracks.collect();
    tracks.iter().position(|t| *t == pick).or_else(|| {
        tracks.iter().position(|t| {
            if pick.language.is_empty() { !pick.title.is_empty() && t.title == pick.title } else { t.language == pick.language }
        })
    })
}

struct Remote {
    client: crate::servers::Client,
    media: MediaItem,
    version: String,
    mode: PlaybackMode,
    allow_transcode: bool,
    session: String,
    closing: Arc<AtomicBool>,
    tx: std::sync::mpsc::Sender<(PlaybackProgress, MediaItem, i64)>,
    reported: Instant,
}
impl Remote {
    fn new(
        client: crate::servers::Client,
        item: MediaItem,
        session: String,
        version: String,
        mode: PlaybackMode,
        allow_transcode: bool,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<(PlaybackProgress, MediaItem, i64)>();
        let (errors, notices) = async_channel::unbounded::<Result<(MediaItem, i64), String>>();
        let reporting_client = client.clone();
        let cleanup_session = session.clone();
        let closing = Arc::new(AtomicBool::new(false));
        let worker_closing = closing.clone();
        std::thread::spawn(move || {
            let mut warned = false;
            let cache = crate::servers::database().ok();
            for (progress, item, revision) in rx {
                if cache.as_ref().is_none_or(|cache| cache.record_playback(&item, revision).is_err()) && !warned {
                    warned = true;
                    let _ = errors.try_send(Err("Playback progress could not be saved to the local cache.".into()));
                }
                let stopped = matches!(progress.state, PlaybackState::Stopped);
                let id = progress.item.clone();
                match reporting_client.timeline(progress) {
                    Ok(()) if stopped && !worker_closing.load(Ordering::Relaxed) => {
                        // The provider owns completion thresholds and watched status.
                        if let Ok(mut confirmed) = reporting_client.detail(&id) {
                            if confirmed.library_id.is_empty() {
                                confirmed.library_id = item.library_id.clone()
                            }
                            let item = confirmed;
                            if let Some(cache) = &cache {
                                let _ = cache.record_playback(&item, revision);
                            }
                            let _ = errors.try_send(Ok((item, revision)));
                        }
                    }
                    Err(_) if !warned => {
                        warned = true;
                        let _ = errors.try_send(Err(format!(
                            "{} progress could not be saved. Check the server connection.",
                            reporting_client.label()
                        )));
                    }
                    _ => {}
                }
            }
            if mode == PlaybackMode::Transcode && reporting_client.stop_transcode(&cleanup_session).is_err() {
                let _ = errors.try_send(Err("Could not stop the conversion session. Check the server connection.".into()));
            }
        });
        let app = gtk::gio::Application::default();
        let hold = Rc::new(RefCell::new(app.as_ref().map(|app| app.hold())));
        REPORTING_HOLDS.with(|holds| {
            let mut holds = holds.borrow_mut();
            holds.retain(|hold| hold.strong_count() > 0);
            holds.push(Rc::downgrade(&hold));
        });
        glib::spawn_future_local(async move {
            while let Ok(message) = notices.recv().await {
                if crate::window::is_closing() {
                    continue;
                }
                match message {
                    Ok((item, revision)) => crate::servers::playback_watch(item, revision),
                    Err(message) => crate::window::status(&message),
                }
            }
            // Keep the main loop alive until the final stop report has completed.
            hold.borrow_mut().take();
        });
        Self { client, media: item, version, mode, allow_transcode, session, closing, tx, reported: Instant::now() }
    }
    fn send(&mut self, state: PlaybackState, position: f64, duration: f64) {
        let revision = crate::servers::revision();
        self.media.watch.position_ms = (position.max(0.0) * 1000.0) as u64;
        self.media.watch.updated_at = Some(revision / 1_000_000_000);
        crate::servers::playback_watch(self.media.clone(), revision);
        let _ = self.tx.send((
            PlaybackProgress {
                item: self.media.id.clone(),
                version_id: self.version.clone(),
                session_id: self.session.clone(),
                mode: self.mode,
                state,
                position_ms: (position.max(0.0) * 1000.0) as u64,
                duration_ms: (duration > 0.0).then_some((duration * 1000.0) as u64),
            },
            self.media.clone(),
            revision,
        ));
        self.reported = Instant::now();
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    #[test]
    fn an_earlier_track_choice_finds_its_match() {
        let track = |language: &str, title: &str| TrackPick { language: language.into(), title: title.into() };
        let tracks = [track("eng", "Stereo"), track("jpn", "Stereo"), track("jpn", "Commentary"), track("", "Extra")];
        let best = |pick: TrackPick| best_track(&pick, tracks.iter());
        assert_eq!(best(track("jpn", "Commentary")), Some(2));
        assert_eq!(best(track("jpn", "Surround")), Some(1));
        assert_eq!(best(track("", "Extra")), Some(3));
        assert_eq!(best(track("fre", "Stereo")), None);
        assert_eq!(best(track("", "")), None);
    }
    #[test]
    fn a_stream_that_keeps_ending_early_is_reopened_once() {
        assert!(!ended_there_before(None, 100.0));
        assert!(ended_there_before(Some(98.0), 100.0));
        assert!(!ended_there_before(Some(98.0), 900.0));
    }
    #[test]
    fn speeds_and_chapters_step_and_stop_at_the_ends() {
        assert_eq!(next_speed(1.0, true), 1.25);
        assert_eq!(next_speed(1.0, false), 0.75);
        assert_eq!(next_speed(3.0, true), 3.0);
        assert_eq!(next_speed(0.0, true), 1.25);
        let starts = [0.0, 60.0, 120.0];
        assert_eq!(next_chapter(&starts, 61.0, true), Some(2));
        assert_eq!(next_chapter(&starts, 61.0, false), Some(0));
        assert_eq!(next_chapter(&starts, 70.0, false), Some(1));
        assert_eq!(next_chapter(&starts, 130.0, true), None);
        assert_eq!(next_chapter(&[], 5.0, true), None);
    }
    #[test]
    fn final_reporting_hold_expires_without_a_server_reply() {
        let context = glib::MainContext::default();
        let _owner = context.acquire().unwrap();
        let hold = Rc::new(RefCell::new(Some(())));
        release_after(vec![hold.clone()], std::time::Duration::from_millis(10));
        let started = Instant::now();
        while hold.borrow().is_some() && started.elapsed().as_secs() < 1 {
            context.iteration(true);
        }
        assert!(hold.borrow().is_none());
    }
}
