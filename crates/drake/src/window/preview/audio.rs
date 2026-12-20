use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use gst::prelude::*;
use gstreamer as gst;
use gtk4::glib;
use gtk4::prelude::*;

use super::{Preview, Renderer};

pub struct AudioRenderer;

impl Renderer for AudioRenderer {
    fn render(&self, path: &Path) -> Preview {
        match build(path, None) {
            Ok(widget) => Preview::Sync(widget),
            Err(msg) => Preview::Sync(super::error_widget(&msg)),
        }
    }

    fn render_with_status(
        &self,
        path: &Path,
        _kind: super::ViewKind,
        status: super::PreviewStatus,
    ) -> Preview {
        match build(path, Some(status)) {
            Ok(widget) => Preview::Sync(widget),
            Err(msg) => Preview::Sync(super::error_widget(&msg)),
        }
    }

    fn interactive(&self) -> bool {
        true
    }
}

struct Core {
    playbin: gst::Element,
    duration: Cell<Option<gst::ClockTime>>,
    dur_set: Cell<bool>,
    playing: Rc<Cell<bool>>,
    seeking: Cell<bool>,
    drag_resume: Cell<bool>,
    _bus_guard: gst::bus::BusWatchGuard,
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

fn build(path: &Path, strip: Option<super::PreviewStatus>) -> Result<gtk4::Widget, String> {
    gst::init().map_err(crate::strings::msg_audio_init_failed)?;

    let uri = glib::filename_to_uri(path, None).map_err(crate::strings::msg_audio_bad_path)?;

    // Legacy playbin uses decodebin; playbin3 crashes on ID3-tagged MP3s.
    let playbin = gst::ElementFactory::make("playbin")
        .build()
        .map_err(crate::strings::msg_audio_no_playbin)?;
    playbin.set_property("uri", uri.as_str());

    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());

    let (play_btn, scale, time_label, controls) = super::build_transport();

    let (vbox, status_label): (gtk4::Box, gtk4::Label) = {
        if let Ok(fakesink) = gst::ElementFactory::make("fakesink").build() {
            playbin.set_property("video-sink", &fakesink);
        }

        let icon = gtk4::Image::from_icon_name("audio-x-generic-symbolic");
        icon.set_pixel_size(96);
        icon.add_css_class("preview-audio-icon");

        let name_label = gtk4::Label::new(Some(&name));
        name_label.set_wrap(true);
        name_label.set_justify(gtk4::Justification::Center);
        // A one-character width lets wrapping follow the panel width.
        name_label.set_max_width_chars(1);
        name_label.add_css_class("preview-audio-name");

        let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        vbox.add_css_class("preview-audio");
        vbox.set_valign(gtk4::Align::Center);
        vbox.set_margin_top(16);
        vbox.set_margin_bottom(16);
        vbox.set_margin_start(16);
        vbox.set_margin_end(16);
        let status_label = gtk4::Label::new(None);
        status_label.set_wrap(true);
        status_label.set_justify(gtk4::Justification::Center);
        status_label.set_max_width_chars(1);
        status_label.set_visible(false);
        crate::window::copy_on_click(&status_label, |l| {
            l.has_css_class("preview-error")
                .then(|| l.text().to_string())
        });

        vbox.append(&icon);
        vbox.append(&name_label);
        vbox.append(&status_label);
        if strip.is_none() {
            vbox.append(&controls);
        }
        (vbox, status_label)
    };

    let advance = super::advance_hook();
    let playing = Rc::new(Cell::new(false));
    let bus = playbin.bus().ok_or_else(crate::strings::msg_audio_no_bus)?;
    let guard = {
        let status_weak = status_label.downgrade();
        let play_weak = play_btn.downgrade();
        let scale_weak = scale.downgrade();
        let pb_weak = playbin.downgrade();
        let playing = playing.clone();
        let missing: std::cell::RefCell<Option<String>> = std::cell::RefCell::new(None);
        bus.add_watch_local(move |_, msg| {
            use gst::MessageView;
            match msg.view() {
                MessageView::Element(_) => {
                    if let Some(desc) = super::missing_plugin(msg) {
                        *missing.borrow_mut() = Some(desc);
                    }
                }
                MessageView::Error(err) => {
                    playing.set(false);
                    let text = match missing.borrow().as_deref() {
                        Some(desc) => crate::strings::msg_media_missing_plugin(desc),
                        None => crate::strings::msg_audio_cannot_play(err.error()),
                    };
                    if let Some(lbl) = status_weak.upgrade() {
                        lbl.set_text(&text);
                        lbl.add_css_class("preview-error");
                        lbl.set_visible(true);
                    }
                    if let Some(btn) = play_weak.upgrade() {
                        super::set_play_icon(&btn, false);
                        btn.set_sensitive(false);
                    }
                    if let Some(scale) = scale_weak.upgrade() {
                        scale.set_sensitive(false);
                    }
                }
                MessageView::Eos(_) => {
                    playing.set(false);
                    if let Some(pb) = pb_weak.upgrade() {
                        let _ = pb.seek_simple(
                            gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                            gst::ClockTime::ZERO,
                        );
                        let _ = pb.set_state(gst::State::Paused);
                    }
                    if let Some(btn) = play_weak.upgrade() {
                        super::set_play_icon(&btn, false);
                    }
                    super::media_ended(advance.as_ref());
                }
                _ => {}
            }
            glib::ControlFlow::Continue
        })
        .map_err(crate::strings::msg_audio_bus_watch)?
    };

    let core = Rc::new(Core {
        playbin: playbin.clone(),
        duration: Cell::new(None),
        dur_set: Cell::new(false),
        playing,
        seeking: Cell::new(false),
        drag_resume: Cell::new(false),
        _bus_guard: guard,
    });

    let _ = playbin.set_state(gst::State::Paused);
    let autoplay = super::take_autoplay(path);

    let toggle_play: Rc<dyn Fn()> = {
        let core = core.clone();
        let play_weak = play_btn.downgrade();
        Rc::new(move || {
            let now_playing = !core.playing.get();
            let _ = core.playbin.set_state(if now_playing {
                gst::State::Playing
            } else {
                gst::State::Paused
            });
            core.playing.set(now_playing);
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
    if autoplay {
        toggle_play();
    }
    super::set_media_toggle(toggle_play);

    {
        let core = core.clone();
        let time_weak = time_label.downgrade();
        scale.connect_change_value(move |_scale, _scroll, value| {
            let pos = gst::ClockTime::from_mseconds(super::slider_secs_to_ms(value));
            let _ = core
                .playbin
                .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, pos);
            core.seeking.set(true);
            if let Some(time_label) = time_weak.upgrade() {
                time_label.set_text(&format!(
                    "{} / {}",
                    fmt_time(Some(pos)),
                    fmt_time(core.duration.get())
                ));
            }
            glib::Propagation::Proceed
        });
    }

    {
        let core = core.clone();
        let legacy = gtk4::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
        legacy.connect_event(move |_, event| {
            match event.event_type() {
                gtk4::gdk::EventType::ButtonPress => {
                    core.drag_resume.set(core.playing.get());
                    if core.playing.get() {
                        let _ = core.playbin.set_state(gst::State::Paused);
                    }
                }
                gtk4::gdk::EventType::ButtonRelease if core.drag_resume.get() => {
                    let _ = core.playbin.set_state(gst::State::Playing);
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
            let _ = core.playbin.set_state(gst::State::Null);
            core.playing.set(false);
            super::clear_media_toggle_if(&my_toggle);
        });
        let on_unrealize = stop.clone();
        controls.connect_unrealize(move |_| on_unrealize());
        if let Some(strip) = &strip {
            strip.on_end(move || stop());
        }
    }

    {
        let core_weak = Rc::downgrade(&core);
        let scale_weak = scale.downgrade();
        let time_weak = time_label.downgrade();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            let (Some(core), Some(scale), Some(time_label)) = (
                core_weak.upgrade(),
                scale_weak.upgrade(),
                time_weak.upgrade(),
            ) else {
                return glib::ControlFlow::Break;
            };

            if !core.dur_set.get() {
                if let Some(dur) = core.playbin.query_duration::<gst::ClockTime>() {
                    core.duration.set(Some(dur));
                    core.dur_set.set(true);
                    scale.set_range(0.0, super::ms_to_slider_secs(dur.mseconds()));
                }
            }

            if core.seeking.get() {
                core.seeking.set(false);
            } else {
                let pos = core.playbin.query_position::<gst::ClockTime>();
                if let Some(pos) = pos {
                    scale.set_value(super::ms_to_slider_secs(pos.mseconds()));
                }
                time_label.set_text(&format!(
                    "{} / {}",
                    fmt_time(pos),
                    fmt_time(core.duration.get())
                ));
            }
            glib::ControlFlow::Continue
        });
    }

    if let Some(strip) = strip {
        strip.set_widget(&controls);
    }
    Ok(vbox.upcast())
}

fn fmt_time(t: Option<gst::ClockTime>) -> String {
    super::fmt_mmss(t.map_or(0, gstreamer::ClockTime::seconds))
}
