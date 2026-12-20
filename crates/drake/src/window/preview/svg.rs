use std::path::Path;
use std::sync::{Arc, OnceLock};

use gtk4::prelude::*;
use resvg::{tiny_skia, usvg};

use super::image::MAX_PREVIEW_EDGE;
use super::{Preview, PreviewView, Renderer, ViewKind};

pub struct SvgRenderer;

const SVG_VIEWS: &[PreviewView] = &[PreviewView {
    kind: ViewKind::Reader,
    glyph: "▦",
}];

type Rendered = (f64, f64, u32, u32, Vec<u8>);

impl Renderer for SvgRenderer {
    fn views(&self) -> &'static [PreviewView] {
        SVG_VIEWS
    }

    fn render(&self, path: &Path) -> Preview {
        svg_preview(path, None)
    }

    fn render_with_status(
        &self,
        path: &Path,
        _kind: ViewKind,
        status: super::PreviewStatus,
    ) -> Preview {
        svg_preview(path, Some(status))
    }
}

fn svg_preview(path: &Path, status: Option<super::PreviewStatus>) -> Preview {
    let p = path.to_path_buf();
    Preview::Staged {
        load: Box::new(move |_cancel| {
            rasterise(&p).map(|r| Box::new(r) as Box<dyn std::any::Any + Send>)
        }),
        build: Box::new(move |payload| match payload.downcast::<Rendered>() {
            Ok(r) => {
                let (original_w, original_h, w, h, rgba) = *r;
                let widget = picture(w, h, rgba);
                if let Some(status) = status {
                    super::image::watch_picture(&widget, original_w, original_h, status);
                }
                widget
            }
            Err(_) => super::error_widget(crate::strings::MSG_SVG_UNREADABLE),
        }),
    }
}

/// System font scans take tens of milliseconds.
fn fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

fn rasterise(path: &Path) -> Result<Rendered, String> {
    let data = std::fs::read(path).map_err(|_| crate::strings::MSG_SVG_UNREADABLE.to_string())?;
    let mut opt = usvg::Options {
        fontdb: fonts(),
        ..Default::default()
    };
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let tree = usvg::Tree::from_data(&data, &opt)
        .map_err(|_| crate::strings::MSG_SVG_UNREADABLE.to_string())?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    if !(w > 0.0 && h > 0.0) {
        return Err(crate::strings::MSG_SVG_UNREADABLE.to_string());
    }
    // The edge limit is a small constant, and both sides are positive and scale to at
    // most that limit, so the pixel sizes fit `u32`.
    #[allow(clippy::cast_precision_loss)]
    let scale = MAX_PREVIEW_EDGE as f32 / w.max(h);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (pw, ph) = (
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    );
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph)
        .ok_or_else(|| crate::strings::MSG_SVG_UNREADABLE.to_string())?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok((f64::from(w), f64::from(h), pw, ph, pixmap.take()))
}

fn picture(w: u32, h: u32, rgba: Vec<u8>) -> gtk4::Widget {
    let texture = gtk4::gdk::MemoryTextureBuilder::new()
        .set_bytes(Some(&gtk4::glib::Bytes::from_owned(rgba)))
        .set_width(i32::try_from(w).unwrap_or(i32::MAX))
        .set_height(i32::try_from(h).unwrap_or(i32::MAX))
        .set_stride(w as usize * 4)
        // Pixmap pixels are premultiplied RGBA.
        .set_format(gtk4::gdk::MemoryFormat::R8g8b8a8Premultiplied)
        .build();
    let picture = gtk4::Picture::for_paintable(&texture);
    picture.set_can_shrink(true);
    picture.set_content_fit(gtk4::ContentFit::Contain);
    picture.upcast()
}
