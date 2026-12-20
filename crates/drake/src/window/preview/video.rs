use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;

use super::session::client::Session;
use super::session::wire::{Command, Event};
use super::{Preview, Renderer};

const SCRUB_DEBOUNCE: Duration = crate::tuning::preview::SCRUB_DEBOUNCE;

/// Ignore stale positions until the child reports within 400 ms of the seek target.
const SEEK_SETTLED_MS: u64 = 400;

pub struct VideoRenderer;

impl Renderer for VideoRenderer {
    fn render(&self, path: &Path) -> Preview {
        Preview::Sync(build(path, None))
    }

    fn render_with_status(
        &self,
        path: &Path,
        _kind: super::ViewKind,
        status: super::PreviewStatus,
    ) -> Preview {
        Preview::Sync(build(path, Some(status)))
    }

    fn interactive(&self) -> bool {
        true
    }
}

struct Core {
    session: RefCell<Option<Session>>,
    /// Intended state stays authoritative while scrubbing temporarily pauses the child.
    playing: Cell<bool>,
    duration_ms: Cell<u64>,
    scrubbing: Cell<bool>,
    pending_seek: Cell<Option<u64>>,
    seek_armed: Cell<bool>,
    /// Preserve the pre-drag play state while silent scrubbing; keep the icon stable.
    drag_resume: Cell<bool>,
    /// Ignore stale pre-seek positions until the child catches up to the requested target.
    awaiting_seek: Cell<Option<u64>>,
    advance: Option<std::rc::Rc<dyn Fn()>>,
}

fn build(path: &Path, strip: Option<super::PreviewStatus>) -> gtk4::Widget {
    let (play_btn, scale, time_label, controls) = super::build_transport();

    // Bound the picture by available height so theater mode keeps the transport visible.
    // Contain preserves aspect ratio and centers the frame above the transport.
    let picture = gtk4::Picture::new();
    picture.set_vexpand(true);
    picture.set_hexpand(true);
    picture.set_content_fit(gtk4::ContentFit::Contain);

    let status = gtk4::Label::new(None);
    status.set_wrap(true);
    status.set_justify(gtk4::Justification::Center);
    status.add_css_class("preview-audio-name");
    status.set_visible(false);
    crate::window::copy_on_click(&status, |l| {
        l.has_css_class("preview-error")
            .then(|| l.text().to_string())
    });

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    vbox.add_css_class("preview-audio");
    vbox.set_vexpand(true);
    vbox.set_hexpand(true);
    vbox.set_margin_top(8);
    vbox.set_margin_bottom(8);
    vbox.set_margin_start(8);
    vbox.set_margin_end(8);
    vbox.append(&picture);
    vbox.append(&status);
    if strip.is_none() {
        vbox.append(&controls);
    }

    let core = Rc::new(Core {
        session: RefCell::new(None),
        playing: Cell::new(false),
        duration_ms: Cell::new(0),
        scrubbing: Cell::new(false),
        pending_seek: Cell::new(None),
        seek_armed: Cell::new(false),
        drag_resume: Cell::new(false),
        awaiting_seek: Cell::new(None),
        advance: super::advance_hook(),
    });

    let session = {
        let pic_weak = picture.downgrade();
        let scale_weak = scale.downgrade();
        let time_weak = time_label.downgrade();
        let status_weak = status.downgrade();
        let play_weak = play_btn.downgrade();
        let core_weak = Rc::downgrade(&core);
        Session::spawn(path, move |ev| {
            handle_event(
                ev,
                &pic_weak,
                &scale_weak,
                &time_weak,
                &status_weak,
                &play_weak,
                &core_weak,
            );
        })
    };
    *core.session.borrow_mut() = Some(session);

    let toggle_play: Rc<dyn Fn()> = {
        let core = core.clone();
        let play_weak = play_btn.downgrade();
        Rc::new(move || {
            let now_playing = !core.playing.get();
            core.playing.set(now_playing);
            if let Some(s) = core.session.borrow().as_ref() {
                s.send(if now_playing {
                    Command::Play
                } else {
                    Command::Pause
                });
            }
            if let Some(btn) = play_weak.upgrade() {
                super::set_play_icon(&btn, now_playing);
            }
        })
    };
    {
        let toggle = toggle_play.clone();
        play_btn.connect_clicked(move |_| toggle());
    }
    let my_toggle = toggle_play.clone();
    if super::take_autoplay(path) {
        toggle_play();
    }
    super::set_media_toggle(toggle_play);

    {
        let core = core.clone();
        let time_weak = time_label.downgrade();
        scale.connect_change_value(move |_scale, _scroll, value| {
            let ms = super::slider_secs_to_ms(value);
            core.pending_seek.set(Some(ms));
            if let Some(time_label) = time_weak.upgrade() {
                time_label.set_text(&format!(
                    "{} / {}",
                    fmt_ms(ms),
                    fmt_ms(core.duration_ms.get())
                ));
            }
            arm_debounce(&core);
            glib::Propagation::Proceed
        });
    }

    // Observe button events in capture phase without competing with the scale drag gesture.
    {
        let core = core.clone();
        let legacy = gtk4::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
        legacy.connect_event(move |_, event| {
            match event.event_type() {
                gtk4::gdk::EventType::ButtonPress => {
                    // The press/release gesture, not the debounce timer, owns the scrub lock.
                    core.scrubbing.set(true);
                    core.drag_resume.set(core.playing.get());
                    if core.playing.get() {
                        if let Some(s) = core.session.borrow().as_ref() {
                            s.send(Command::Pause);
                        }
                    }
                }
                gtk4::gdk::EventType::ButtonRelease => {
                    // Seek before resuming so playback starts at the dropped position.
                    if let Some(s) = core.session.borrow().as_ref() {
                        if let Some(ms) = core.pending_seek.take() {
                            core.awaiting_seek.set(Some(ms)); // ignore stale positions until the seek lands
                            s.send(Command::Seek(ms));
                        }
                        if core.drag_resume.get() {
                            s.send(Command::Play);
                        }
                    }
                    core.scrubbing.set(false);
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        scale.add_controller(legacy);
    }

    {
        let core = core.clone();
        let stop: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(s) = core.session.borrow().as_ref() {
                s.send(Command::Stop);
            }
            *core.session.borrow_mut() = None;
            core.playing.set(false);
            super::clear_media_toggle_if(&my_toggle);
        });
        let on_unrealize = stop.clone();
        controls.connect_unrealize(move |_| on_unrealize());
        if let Some(strip) = &strip {
            strip.on_end(move || stop());
        }
    }

    if let Some(strip) = strip {
        strip.set_widget(&controls);
    }
    vbox.upcast()
}

fn arm_debounce(core: &Rc<Core>) {
    if core.seek_armed.get() {
        return;
    }
    core.seek_armed.set(true);
    let core = core.clone();
    glib::timeout_add_local_once(SCRUB_DEBOUNCE, move || {
        core.seek_armed.set(false);
        // Keep scrub ownership with press/release; clearing it here lets stale positions move the scale.
        if let Some(ms) = core.pending_seek.take() {
            if let Some(s) = core.session.borrow().as_ref() {
                s.send(Command::Seek(ms));
            }
        }
    });
}

fn handle_event(
    ev: Event,
    pic: &glib::WeakRef<gtk4::Picture>,
    scale: &glib::WeakRef<gtk4::Scale>,
    time: &glib::WeakRef<gtk4::Label>,
    status: &glib::WeakRef<gtk4::Label>,
    play: &glib::WeakRef<gtk4::Button>,
    core: &std::rc::Weak<Core>,
) {
    let Some(core) = core.upgrade() else { return };
    match ev {
        Event::Meta { duration_ms } => {
            core.duration_ms.set(duration_ms);
            if let Some(scale) = scale.upgrade() {
                scale.set_range(0.0, super::ms_to_slider_secs(duration_ms));
            }
        }
        Event::Frame {
            w, h, stride, rgba, ..
        } => {
            if let Some(pic) = pic.upgrade() {
                if let Some(tex) = frame_texture(w, h, stride, rgba) {
                    pic.set_paintable(Some(&tex));
                }
            }
        }
        Event::Position { ms } => {
            // Seek can leave old Position events in flight; ignore them until the target is reached.
            if let Some(target) = core.awaiting_seek.get() {
                let near = ms.abs_diff(target) <= SEEK_SETTLED_MS;
                if near {
                    core.awaiting_seek.set(None);
                } else {
                    return;
                }
            }
            if !core.scrubbing.get() {
                if let Some(scale) = scale.upgrade() {
                    scale.set_value(super::ms_to_slider_secs(ms));
                }
                if let Some(time) = time.upgrade() {
                    time.set_text(&format!(
                        "{} / {}",
                        fmt_ms(ms),
                        fmt_ms(core.duration_ms.get())
                    ));
                }
            }
        }
        Event::Eos => {
            core.playing.set(false);
            core.awaiting_seek.set(Some(0));
            if let Some(s) = core.session.borrow().as_ref() {
                s.send(Command::Seek(0));
                s.send(Command::Pause);
            }
            if let Some(btn) = play.upgrade() {
                super::set_play_icon(&btn, false);
            }
            super::media_ended(core.advance.as_ref());
        }
        Event::Error(msg) => {
            if let Some(status) = status.upgrade() {
                status.set_text(&msg);
                status.add_css_class("preview-error");
                status.set_visible(true);
            }
            if let Some(btn) = play.upgrade() {
                btn.set_icon_name("media-playback-start-symbolic");
                btn.set_sensitive(false);
            }
            if let Some(scale) = scale.upgrade() {
                scale.set_sensitive(false);
            }
            core.playing.set(false);
            *core.session.borrow_mut() = None;
        }
    }
}

fn frame_texture(w: u32, h: u32, stride: u32, rgba: Vec<u8>) -> Option<gtk4::gdk::Texture> {
    let needed = (stride as usize).checked_mul(h as usize)?;
    if rgba.len() < needed || w == 0 || h == 0 {
        return None;
    }
    let bytes = glib::Bytes::from_owned(rgba);
    Some(
        gtk4::gdk::MemoryTextureBuilder::new()
            .set_bytes(Some(&bytes))
            .set_width(i32::try_from(w).unwrap_or(i32::MAX))
            .set_height(i32::try_from(h).unwrap_or(i32::MAX))
            .set_stride(stride as usize)
            .set_format(gtk4::gdk::MemoryFormat::R8g8b8a8)
            .build(),
    )
}

fn fmt_ms(ms: u64) -> String {
    super::fmt_mmss(ms / 1000)
}
