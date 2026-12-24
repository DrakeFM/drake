//! The media preview's transport strip in light and dark presets: at 0:00
//! the seek knob stays clear of the play button, and the seek track stands
//! out from the theme's surfaces. Run it with
//! `cargo xtask test-wayland media_strip`. Evidence (records and
//! screenshots) is kept at the printed path.

mod bindings_support;

use std::fs;
use std::path::Path;

use bindings_support::{pause, session, tap, Bindings};
use harness::{json, require, truthy, Result};
use serde_json::Value;

/// Writes a silent 8 s mono 8 kHz 16-bit WAV file.
fn write_wav(path: &Path) -> Result<()> {
    let samples: u32 = 8 * 8000;
    let data = samples * 2;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&8000u32.to_le_bytes());
    out.extend_from_slice(&16000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.resize(out.len() + data as usize, 0);
    fs::write(path, out)?;
    Ok(())
}

/// `#rrggbb` as linear-light relative luminance (WCAG).
fn luminance(rgb: [f64; 3]) -> f64 {
    let lin = |c: f64| {
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

fn hex(value: &Value) -> Option<[f64; 3]> {
    let text = value.as_str()?.strip_prefix('#')?;
    let channel = |i: usize| {
        u8::from_str_radix(text.get(i..i + 2)?, 16)
            .ok()
            .map(|v| f64::from(v) / 255.0)
    };
    Some([channel(0)?, channel(2)?, channel(4)?])
}

fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn rect(value: &Value) -> Option<[f64; 4]> {
    let at = |i: usize| value[i].as_f64();
    Some([at(0)?, at(1)?, at(2)?, at(3)?])
}

/// The least contrast the seek track keeps against either surface.
const TRACK_CONTRAST: f64 = 1.4;

fn check_preset(b: &mut Bindings, preset: &str) -> Result<()> {
    let t = b.settle_value(&format!("{preset}: the transport is drawn"), |b| {
        let t = b.key("transport")?;
        Ok((rect(&t["play"]).is_some() && rect(&t["slider"]).is_some()).then_some(t))
    })?;
    b.run
        .record("transport", json!({"preset": preset, "transport": t}))?;
    let (play, slider) = (
        rect(&t["play"]).unwrap_or_default(),
        rect(&t["slider"]).unwrap_or_default(),
    );
    require(
        slider[0] >= play[0] + play[2],
        format!("{preset}: at 0:00 the knob {slider:?} covers the play button {play:?}"),
    )?;
    require(
        t["trough_bg"].is_array(),
        format!("{preset}: the seek track paints no colour of its own"),
    )?;
    let colour = |i: usize| t["trough_bg"][i].as_f64().unwrap_or(0.0);
    let alpha = colour(3);
    let surfaces = [hex(&t["bg"]), hex(&t["bg_raised"])];
    for surface in surfaces.into_iter().flatten() {
        // The track as composited over the surface.
        let track = [0, 1, 2].map(|i| colour(i) * alpha + surface[i] * (1.0 - alpha));
        let ratio = contrast(track, surface);
        require(
            ratio >= TRACK_CONTRAST,
            format!("{preset}: the seek track {track:?} on {surface:?} has contrast {ratio:.2}"),
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn the_transport_strip_reads_in_every_preset() {
    session("media_strip", "shallow", |b| {
        let folder = b.run.root.join("media");
        fs::create_dir_all(&folder)?;
        write_wav(&folder.join("tone.wav"))?;
        b.run.set_window_size(1200, 560)?;
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        b.settle("cursor on tone.wav", |b| {
            Ok(bindings_support::cursor_name(&b.state()?).as_deref() == Some("tone.wav"))
        })?;
        if !truthy(&b.key("preview_visible")?) {
            tap("F3")?;
            b.settle("preview open", |b| Ok(truthy(&b.key("preview_visible")?)))?;
        }
        let themes = b.run.root.join("config/drake/themes");
        fs::create_dir_all(&themes)?;
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../drake/themes");
        let mut presets = Vec::new();
        for entry in fs::read_dir(&source)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "toml") {
                fs::copy(&path, themes.join(path.file_name().unwrap_or_default()))?;
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    presets.push(stem.to_owned());
                }
            }
        }
        presets.sort();
        require(presets.len() >= 2, "the presets are copied")?;
        for preset in &presets {
            b.write_config(&format!("[theme]\npreset = \"{preset}\"\n"))?;
            pause(1.5); // the config reload restyles the window
            check_preset(b, preset)?;
            if preset == "nord" || preset == "gruvbox-light" {
                b.run
                    .screenshot_sized(&format!("media-strip-{preset}"), 1200, 560)?;
            }
        }
        b.write_config("")
    });
}
