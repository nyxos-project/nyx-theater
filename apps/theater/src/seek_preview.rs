//! The bubble over the seek bar: the time and chapter under the pointer, with a small
//! picture when the server has made them.
use crate::{playback::Playback, widgets};
use gtk::{gdk, glib, prelude::*};
use nyx_media_model::PreviewSpot;
use nyx_playback::controls;
use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::{Rc, Weak},
};

const WIDTH: i32 = 240;
/// Decoded pictures kept, in bytes. Jellyfin's sheets run to about 23 MB each.
const KEEP_BYTES: usize = 64 * 1024 * 1024;

/// A downloaded picture or sheet, as pixels.
#[derive(Clone)]
struct Pixels {
    width: usize,
    height: usize,
    data: glib::Bytes,
}
#[derive(Default)]
struct State {
    /// The picture under the pointer now.
    want: Option<PreviewSpot>,
    busy: bool,
    /// By path, newest last; None for one the server doesn't have.
    kept: VecDeque<(String, Option<Pixels>)>,
}
impl State {
    fn find(&self, path: &str) -> Option<&Option<Pixels>> {
        self.kept.iter().find(|(kept, _)| kept == path).map(|(_, pixels)| pixels)
    }
    fn keep(&mut self, path: String, pixels: Option<Pixels>) {
        self.kept.push_back((path, pixels));
        let size = |kept: &VecDeque<(String, Option<Pixels>)>| -> usize {
            kept.iter().map(|(_, p)| p.as_ref().map_or(0, |p| p.data.len())).sum()
        };
        while self.kept.len() > 1 && (size(&self.kept) > KEEP_BYTES || self.kept.len() > 200) {
            self.kept.pop_front();
        }
    }
}

fn decode(bytes: Vec<u8>) -> Option<Pixels> {
    let texture = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()?;
    let (width, height) = (texture.width() as usize, texture.height() as usize);
    if width == 0 || height == 0 || width * height > 40_000_000 {
        return None;
    }
    let mut data = vec![0; width * height * 4];
    texture.download(&mut data, width * 4);
    Some(Pixels { width, height, data: glib::Bytes::from_owned(data) })
}
/// The part of a sheet that `crop` names, sharing its pixels; None when it's outside it.
fn cut(pixels: &Pixels, crop: Option<[u32; 4]>) -> Option<gdk::MemoryTexture> {
    let [x, y, w, h] = crop.map_or([0, 0, pixels.width, pixels.height], |c| c.map(|n| n as usize));
    if w == 0 || h == 0 || x + w > pixels.width || y + h > pixels.height {
        return None;
    }
    let stride = pixels.width * 4;
    let start = y * stride + x * 4;
    let end = start + (h - 1) * stride + w * 4;
    let data = glib::Bytes::from_bytes(&pixels.data, start..end);
    Some(gdk::MemoryTexture::new(w as i32, h as i32, gdk::MemoryFormat::B8g8r8a8Premultiplied, &data, stride))
}

struct Bubble {
    root: gtk::Box,
    picture: gtk::Picture,
    state: RefCell<State>,
    player: Weak<RefCell<Playback>>,
}
impl Bubble {
    /// Show the wanted picture, downloading it if needed. One download runs at a time, and
    /// the next is for wherever the pointer is by then.
    fn refresh(self: &Rc<Self>) {
        let Some(want) = self.state.borrow().want.clone() else {
            self.picture.set_visible(false);
            return;
        };
        if let Some(pixels) = self.state.borrow().find(&want.path) {
            let texture = pixels.as_ref().and_then(|p| cut(p, want.crop));
            if let Some(texture) = &texture {
                self.picture.set_size_request(WIDTH, WIDTH * texture.height() / texture.width().max(1));
            }
            self.picture.set_paintable(texture.as_ref());
            self.picture.set_visible(texture.is_some());
            return;
        }
        if self.state.borrow().busy {
            return;
        }
        let Some((client, _)) = self.player.upgrade().and_then(|p| p.borrow().previews()) else { return };
        self.state.borrow_mut().busy = true;
        let (this, path) = (Rc::downgrade(self), want.path.clone());
        nyx_core::cmd::background(
            move || client.preview(&want.path).ok().and_then(decode),
            move |pixels| {
                let Some(this) = this.upgrade() else { return };
                {
                    let mut state = this.state.borrow_mut();
                    state.busy = false;
                    state.keep(path, pixels);
                }
                this.refresh();
            },
        );
    }
}

pub fn install(overlay: &gtk::Overlay, scale: &gtk::Scale, player: &Rc<RefCell<Playback>>) {
    let root = widgets::vbox(4);
    root.add_css_class("theater-seek-preview");
    root.set_halign(gtk::Align::Start);
    root.set_valign(gtk::Align::End);
    root.set_can_target(false);
    root.set_visible(false);
    let picture = gtk::Picture::new();
    picture.set_visible(false);
    root.append(&picture);
    let time = widgets::label("", "mono");
    time.set_xalign(0.5);
    root.append(&time);
    let chapter = widgets::label("", "dim");
    chapter.set_xalign(0.5);
    chapter.set_ellipsize(gtk::pango::EllipsizeMode::End);
    chapter.set_max_width_chars(30);
    root.append(&chapter);
    overlay.add_overlay(&root);
    let bubble =
        Rc::new(Bubble { root, picture, state: RefCell::default(), player: Rc::downgrade(player) });

    let motion = gtk::EventControllerMotion::new();
    let (b, over) = (bubble.clone(), overlay.downgrade());
    motion.connect_motion(move |motion, x, _| {
        let (Some(player), Some(overlay)) = (b.player.upgrade(), over.upgrade()) else { return };
        let Some(scale) = motion.widget().and_downcast::<gtk::Scale>() else { return };
        let (position, previews, name) = {
            let p = player.borrow();
            if !p.loaded || p.duration() <= 0.0 {
                return;
            }
            let bar = scale.range_rect();
            let at = ((x - f64::from(bar.x())) / f64::from(bar.width().max(1))).clamp(0.0, 1.0) * p.duration();
            let chapters = p.chapters.as_array();
            let name = chapters.and_then(|c| c.iter().rfind(|c| c["time"].as_f64().unwrap_or_default() <= at));
            (at, p.previews(), name.and_then(|c| c["title"].as_str()).unwrap_or_default().to_owned())
        };
        time.set_text(&controls::time(position));
        chapter.set_text(&name);
        chapter.set_visible(!name.is_empty());
        b.state.borrow_mut().want = previews.map(|(_, p)| p.at((position * 1000.0) as u64));
        b.refresh();
        b.root.set_visible(true);
        let Some(point) = scale.compute_point(&overlay, &gtk::graphene::Point::new(x as f32, 0.0)) else { return };
        let width = b.root.measure(gtk::Orientation::Horizontal, -1).1 - b.root.margin_start();
        let left = (point.x() as i32 - width / 2).clamp(12, (overlay.width() - width - 12).max(12));
        b.root.set_margin_start(left);
        b.root.set_margin_bottom((overlay.height() - point.y() as i32 + 8).max(0));
    });
    let b = bubble.clone();
    motion.connect_leave(move |_| {
        b.root.set_visible(false);
        b.state.borrow_mut().want = None;
    });
    scale.add_controller(motion);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pixels(width: usize, height: usize) -> Pixels {
        Pixels { width, height, data: glib::Bytes::from_owned(vec![0; width * height * 4]) }
    }
    #[test]
    fn sheets_are_cut_inside_their_edges() {
        let sheet = pixels(20, 10);
        let tile = cut(&sheet, Some([10, 5, 10, 5])).unwrap();
        assert_eq!((tile.width(), tile.height()), (10, 5));
        assert!(cut(&sheet, Some([15, 5, 10, 5])).is_none());
        assert_eq!(cut(&sheet, None).unwrap().width(), 20);
    }
    #[test]
    fn old_pictures_make_room_for_new_ones() {
        let mut state = State::default();
        for n in 0..4 {
            state.keep(n.to_string(), Some(pixels(3000, 2000)));
        }
        assert!(state.find("0").is_none() && state.find("3").is_some());
        assert_eq!(state.kept.len(), 2);
    }
}
