use std::path::Path;

use gtk4::prelude::*;

use super::{Preview, PreviewView, Renderer, ViewKind};

pub struct ImageRenderer;

const IMAGE_VIEWS: &[PreviewView] = &[PreviewView {
    kind: ViewKind::Reader,
    glyph: "▦",
}];

pub(super) const MAX_PREVIEW_EDGE: u32 = crate::tuning::preview::MAX_IMAGE_EDGE_PX;

type Decoded = (u32, u32, u32, u32, Vec<u8>);

impl Renderer for ImageRenderer {
    fn views(&self) -> &'static [PreviewView] {
        IMAGE_VIEWS
    }

    fn render(&self, path: &Path) -> Preview {
        image_preview(path, None)
    }

    fn render_with_status(
        &self,
        path: &Path,
        _kind: ViewKind,
        status: super::PreviewStatus,
    ) -> Preview {
        image_preview(path, Some(status))
    }
}

fn image_preview(path: &Path, status: Option<super::PreviewStatus>) -> Preview {
    let p = path.to_path_buf();
    Preview::Staged {
        load: Box::new(move |_cancel| {
            decode(&p).map(|d| Box::new(d) as Box<dyn std::any::Any + Send>)
        }),
        build: Box::new(move |payload| match payload.downcast::<Decoded>() {
            Ok(d) => {
                let (original_w, original_h, w, h, rgba) = *d;
                let widget = picture(w, h, rgba);
                if let Some(status) = status {
                    watch_picture(
                        &widget,
                        f64::from(original_w),
                        f64::from(original_h),
                        status,
                    );
                }
                widget
            }
            Err(_) => super::error_widget(crate::strings::MSG_IMAGE_UNREADABLE),
        }),
    }
}

fn decode(path: &Path) -> Result<Decoded, String> {
    use crate::model::dir_model::{decode_vetted, VettedDecode};
    let img = match decode_vetted(path) {
        VettedDecode::Image(img) => img,
        VettedDecode::OverBudget => return Err(crate::strings::MSG_IMAGE_TOO_LARGE.to_string()),
        VettedDecode::Failed => return Err(crate::strings::MSG_IMAGE_UNREADABLE.to_string()),
    };
    let (original_w, original_h) = (img.width(), img.height());
    let img = if img.width().max(img.height()) > MAX_PREVIEW_EDGE {
        img.resize(
            MAX_PREVIEW_EDGE,
            MAX_PREVIEW_EDGE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok((
        original_w,
        original_h,
        rgba.width(),
        rgba.height(),
        rgba.into_raw(),
    ))
}

fn picture(w: u32, h: u32, rgba: Vec<u8>) -> gtk4::Widget {
    let texture = gtk4::gdk::MemoryTextureBuilder::new()
        .set_bytes(Some(&gtk4::glib::Bytes::from_owned(rgba)))
        .set_width(i32::try_from(w).unwrap_or(i32::MAX))
        .set_height(i32::try_from(h).unwrap_or(i32::MAX))
        .set_stride(w as usize * 4)
        .set_format(gtk4::gdk::MemoryFormat::R8g8b8a8)
        .build();
    let picture = gtk4::Picture::for_paintable(&texture);
    picture.set_can_shrink(true);
    picture.set_content_fit(gtk4::ContentFit::Contain);
    picture.upcast()
}

/// Avoid a perpetual frame-clock tick; disconnect hooks when the image leaves the map.
pub(super) fn watch_picture(widget: &gtk4::Widget, w: f64, h: f64, status: super::PreviewStatus) {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    status.set_text(&crate::strings::msg_preview_image(w, h, None));
    let hooks = Rc::new(RefCell::new(Vec::<(
        gtk4::Adjustment,
        gtk4::glib::SignalHandlerId,
    )>::new()));
    let pending = Rc::new(Cell::new(false));
    let queue: Rc<dyn Fn()> = {
        let weak = widget.downgrade();
        Rc::new(move || {
            if pending.replace(true) {
                return;
            }
            let pending = pending.clone();
            let weak = weak.clone();
            let status = status.clone();
            gtk4::glib::idle_add_local_once(move || {
                pending.set(false);
                let Some(widget) = weak.upgrade().filter(gtk4::prelude::WidgetExt::is_mapped)
                else {
                    return;
                };
                if !status.is_current() {
                    return;
                }
                let (width, height) = (widget.width(), widget.height());
                if width > 0 && height > 0 {
                    let scale = (f64::from(width) / w).min(f64::from(height) / h);
                    status.set_text(&crate::strings::msg_preview_image(w, h, Some(scale)));
                }
            });
        })
    };
    {
        let hooks = hooks.clone();
        widget.connect_unmap(move |_| {
            for (adj, id) in hooks.borrow_mut().drain(..) {
                adj.disconnect(id);
            }
        });
    }
    widget.connect_map(move |widget| {
        if !hooks.borrow().is_empty() {
            return;
        }
        if let Some(scroll) = widget
            .ancestor(gtk4::ScrolledWindow::static_type())
            .and_downcast::<gtk4::ScrolledWindow>()
        {
            for adj in [scroll.hadjustment(), scroll.vadjustment()] {
                let queue = queue.clone();
                let id = adj.connect_changed(move |_| queue());
                hooks.borrow_mut().push((adj, id));
            }
        }
        queue();
    });
}
