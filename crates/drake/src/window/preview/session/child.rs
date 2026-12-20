use std::io::Write;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use gst::prelude::*;
use gst_video::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use super::wire::{Command, Event};

const TICK: Duration = Duration::from_millis(200);

pub fn run(path: &Path) -> i32 {
    if let Err(msg) = run_inner(path) {
        emit(&Event::Error(msg));
        return 0;
    }
    0
}

fn run_inner(path: &Path) -> Result<(), String> {
    gst::init().map_err(crate::strings::msg_audio_init_failed)?;

    let uri = gst::glib::filename_to_uri(path, None).map_err(crate::strings::msg_audio_bad_path)?;

    // decodebin3 aborts on ID3-tagged MP3s; use playbin's legacy decodebin.
    let playbin = gst::ElementFactory::make("playbin")
        .build()
        .map_err(crate::strings::msg_audio_no_playbin)?;
    playbin.set_property("uri", uri.as_str());

    let appsink = gst_app::AppSink::builder()
        .caps(
            &gst::Caps::builder("video/x-raw")
                .field("format", "RGBA")
                .build(),
        )
        .max_buffers(1)
        .drop(true)
        .build();

    // Convert native decoder output before the RGBA-only appsink, or playbin cannot link it.
    let sink_bin = gst::Bin::new();
    let convert = gst::ElementFactory::make("videoconvert")
        .build()
        .map_err(crate::strings::msg_audio_no_playbin)?;
    sink_bin
        .add_many([&convert, appsink.upcast_ref::<gst::Element>()])
        .map_err(|_| crate::strings::MSG_VIDEO_NO_SINK.to_string())?;
    convert
        .link(&appsink)
        .map_err(|_| crate::strings::MSG_VIDEO_NO_SINK.to_string())?;
    let sink_pad = convert
        .static_pad("sink")
        .ok_or_else(|| crate::strings::MSG_VIDEO_NO_SINK.to_string())?;
    let ghost = gst::GhostPad::with_target(&sink_pad)
        .map_err(|_| crate::strings::MSG_VIDEO_NO_SINK.to_string())?;
    sink_bin
        .add_pad(&ghost)
        .map_err(|_| crate::strings::MSG_VIDEO_NO_SINK.to_string())?;
    playbin.set_property("video-sink", &sink_bin);

    let (tx, rx) = mpsc::channel::<Event>();

    {
        let tx_sample = tx.clone();
        let tx_preroll = tx.clone();
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| forward(sink.pull_sample(), &tx_sample))
                .new_preroll(move |sink| forward(sink.pull_preroll(), &tx_preroll))
                .build(),
        );
    }

    let bus = playbin.bus().ok_or_else(crate::strings::msg_audio_no_bus)?;
    {
        let tx = tx.clone();
        let pb_weak = playbin.downgrade();
        std::thread::spawn(move || {
            let mut meta_sent = false;
            let mut missing: Option<String> = None;
            for msg in bus.iter_timed(gst::ClockTime::NONE) {
                use gst::MessageView;
                match msg.view() {
                    MessageView::Element(_) => {
                        if let Some(desc) = crate::window::preview::missing_plugin(&msg) {
                            missing = Some(desc);
                        }
                    }
                    MessageView::Error(err) => {
                        let text = match &missing {
                            Some(desc) => crate::strings::msg_media_missing_plugin(desc),
                            None => err.error().to_string(),
                        };
                        let _ = tx.send(Event::Error(text));
                    }
                    MessageView::Eos(_) => {
                        let _ = tx.send(Event::Eos);
                    }
                    MessageView::AsyncDone(_) | MessageView::StateChanged(_) if !meta_sent => {
                        if let Some(pb) = pb_weak.upgrade() {
                            if let Some(d) = pb.query_duration::<gst::ClockTime>() {
                                let _ = tx.send(Event::Meta {
                                    duration_ms: d.mseconds(),
                                });
                                meta_sent = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    {
        let tx = tx.clone();
        let pb_weak = playbin.downgrade();
        std::thread::spawn(move || loop {
            std::thread::sleep(TICK);
            let Some(pb) = pb_weak.upgrade() else { return };
            if let Some(pos) = pb.query_position::<gst::ClockTime>() {
                if tx.send(Event::Position { ms: pos.mseconds() }).is_err() {
                    return;
                }
            }
        });
    }

    {
        let pb_weak = playbin.downgrade();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            loop {
                match Command::read(&mut stdin) {
                    Ok(Some(Command::Stop) | None) | Err(_) => {
                        if let Some(pb) = pb_weak.upgrade() {
                            let _ = pb.set_state(gst::State::Null);
                        }
                        std::process::exit(0);
                    }
                    Ok(Some(cmd)) => {
                        let Some(pb) = pb_weak.upgrade() else { return };
                        apply(&pb, cmd);
                    }
                }
            }
        });
    }

    playbin
        .set_state(gst::State::Paused)
        .map_err(|_| crate::strings::MSG_VIDEO_NO_SINK.to_string())?;

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    while let Ok(ev) = rx.recv() {
        let done = matches!(ev, Event::Eos);
        if ev.write(&mut out).is_err() {
            break;
        }
        if done {}
    }

    let _ = playbin.set_state(gst::State::Null);
    Ok(())
}

fn apply(pb: &gst::Element, cmd: Command) {
    match cmd {
        Command::Play => {
            let _ = pb.set_state(gst::State::Playing);
        }
        Command::Pause => {
            let _ = pb.set_state(gst::State::Paused);
        }
        Command::Seek(ms) => {
            // Accurate seeks land at the scrubber position instead of snapping to a distant keyframe.
            let _ = pb.seek_simple(
                gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                gst::ClockTime::from_mseconds(ms),
            );
        }
        Command::Stop => {
            let _ = pb.set_state(gst::State::Null);
        }
    }
}

fn forward(
    pulled: Result<gst::Sample, gst::glib::BoolError>,
    tx: &mpsc::Sender<Event>,
) -> Result<gst::FlowSuccess, gst::FlowError> {
    let sample = pulled.map_err(|_| gst::FlowError::Eos)?;
    match sample_to_frame(&sample) {
        Some(ev) => {
            let _ = tx.send(ev);
            Ok(gst::FlowSuccess::Ok)
        }
        None => Ok(gst::FlowSuccess::Ok),
    }
}

fn sample_to_frame(sample: &gst::Sample) -> Option<Event> {
    let caps = sample.caps()?;
    let info = gst_video::VideoInfo::from_caps(caps).ok()?;
    let buffer = sample.buffer_owned()?;

    // VideoFrame mapping preserves plane stride and alignment.
    let frame = gst_video::VideoFrame::from_buffer_readable(buffer, &info).ok()?;
    let w = frame.width();
    let h = frame.height();
    let stride = u32::try_from(frame.plane_stride()[0]).unwrap_or(0);
    let pts_ms = frame
        .buffer()
        .pts()
        .map_or(0, gstreamer::ClockTime::mseconds);
    let rgba = frame.plane_data(0).ok()?.to_vec();

    Some(Event::Frame {
        w,
        h,
        stride,
        pts_ms,
        rgba,
    })
}

fn emit(ev: &Event) {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = ev.write(&mut out);
    let _ = out.flush();
}
