use std::path::Path;

use gtk4::cairo;

use super::wire::{
    Command, Event, PtRect, SelectStyle, MAX_FOUND_RECTS, MAX_PAGE_PX, MAX_SELECTION_RECTS,
    MAX_SELECTION_TEXT,
};

pub fn run(path: &Path) -> i32 {
    let mut out = std::io::stdout().lock();
    let doc = match open(path) {
        Ok(doc) => doc,
        Err(msg) => {
            let _ = Event::Error(msg).write(&mut out);
            return 0;
        }
    };
    let pages: Vec<(f64, f64)> = (0..doc.n_pages())
        .map(|i| doc.page(i).map_or((0.0, 0.0), |p| p.size()))
        .collect();
    if (Event::Opened { pages }).write(&mut out).is_err() {
        return 0;
    }

    let mut input = std::io::stdin().lock();
    loop {
        match Command::read(&mut input) {
            Ok(Some(Command::Render { page, width_px })) => {
                if render(&doc, page, width_px).write(&mut out).is_err() {
                    return 0;
                }
            }
            Ok(Some(Command::Select {
                seq,
                page,
                rect,
                style,
            })) => {
                if select(&doc, seq, page, rect, style)
                    .write(&mut out)
                    .is_err()
                {
                    return 0;
                }
            }
            Ok(Some(Command::Find { seq, page, query })) => {
                if find(&doc, seq, page, &query).write(&mut out).is_err() {
                    return 0;
                }
            }
            Ok(Some(Command::HasText { seq, page })) => {
                let has_text = page_index(page)
                    .and_then(|i| doc.page(i))
                    .and_then(|p| p.text())
                    .is_some_and(|t| !t.trim().is_empty());
                if (Event::Found {
                    seq,
                    page,
                    has_text,
                    matches: Vec::new(),
                })
                .write(&mut out)
                .is_err()
                {
                    return 0;
                }
            }
            Ok(Some(Command::Stop) | None) => return 0,
            Err(_) => return 1,
        }
    }
}

fn open(path: &Path) -> Result<poppler::Document, String> {
    let uri = gtk4::glib::filename_to_uri(path, None).map_err(crate::strings::msg_pdf_failed)?;
    poppler::Document::from_file(&uri, None).map_err(crate::strings::msg_pdf_failed)
}

/// Poppler's page index for a wire page index; an index past `i32::MAX` names no page.
fn page_index(index: u32) -> Option<i32> {
    i32::try_from(index).ok()
}

/// The 1-based page number shown in messages, saturating at `i32::MAX`.
fn page_number(index: u32) -> i32 {
    i32::try_from(index).map_or(i32::MAX, |i| i.saturating_add(1))
}

fn render(doc: &poppler::Document, index: u32, width_px: u32) -> Event {
    let fail = |msg: String| Event::PageError { page: index, msg };
    let Some(page) = page_index(index).and_then(|i| doc.page(i)) else {
        return fail(crate::strings::msg_pdf_page_failed(
            page_number(index),
            "no such page",
        ));
    };
    let (w, h) = page.size();
    if w <= 0.0 || h <= 0.0 {
        return fail(crate::strings::msg_pdf_page_failed(
            page_number(index),
            "empty page",
        ));
    }
    let max = f64::from(MAX_PAGE_PX);
    let scale = (f64::from(width_px.max(1)) / w).min(max / w).min(max / h);
    // The scale caps both sides at MAX_PAGE_PX, so the pixel sizes fit `i32`.
    #[allow(clippy::cast_possible_truncation)]
    let (px_w, px_h) = (
        ((w * scale).round() as i32).max(1),
        ((h * scale).round() as i32).max(1),
    );

    match paint(&page, scale, px_w, px_h) {
        Ok((stride, bgra)) => Event::Page {
            page: index,
            w: px_w.unsigned_abs(),
            h: px_h.unsigned_abs(),
            stride: u32::try_from(stride).unwrap_or(u32::MAX),
            bgra,
        },
        Err(e) => fail(crate::strings::msg_pdf_page_failed(page_number(index), e)),
    }
}

/// Poppler returns integer rectangles, so this scale preserves sub-point precision.
const REGION_SCALE: f64 = 4.0;

fn select(
    doc: &poppler::Document,
    seq: u32,
    index: u32,
    rect: PtRect,
    style: SelectStyle,
) -> Event {
    let empty = Event::Selection {
        seq,
        page: index,
        text: String::new(),
        rects: Vec::new(),
    };
    let Some(page) = page_index(index).and_then(|i| doc.page(i)) else {
        return empty;
    };
    let mut area = poppler::Rectangle::new();
    area.set_x1(rect.0);
    area.set_y1(rect.1);
    area.set_x2(rect.2);
    area.set_y2(rect.3);
    let style = match style {
        SelectStyle::Glyph => poppler::SelectionStyle::Glyph,
        SelectStyle::Word => poppler::SelectionStyle::Word,
        SelectStyle::Line => poppler::SelectionStyle::Line,
    };
    let mut text = page
        .selected_text(style, &mut area)
        .map_or_default(|t| t.to_string());
    if text.len() > MAX_SELECTION_TEXT {
        let mut end = MAX_SELECTION_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    let rects = page
        .selected_region(REGION_SCALE, style, &mut area)
        .map_or_default(|region| {
            (0..region
                .num_rectangles()
                .min(i32::try_from(MAX_SELECTION_RECTS).unwrap_or(i32::MAX)))
                .map(|i| {
                    let r = region.rectangle(i);
                    let f = |v: i32| f64::from(v) / REGION_SCALE;
                    (
                        f(r.x()),
                        f(r.y()),
                        f(r.x() + r.width()),
                        f(r.y() + r.height()),
                    )
                })
                .collect()
        });
    Event::Selection {
        seq,
        page: index,
        text,
        rects,
    }
}

fn find(doc: &poppler::Document, seq: u32, index: u32, query: &str) -> Event {
    let none = Event::Found {
        seq,
        page: index,
        has_text: false,
        matches: Vec::new(),
    };
    let Some(page) = page_index(index).and_then(|i| doc.page(i)) else {
        return none;
    };
    let (_, h) = page.size();
    let text = page.text().map_or_default(|t| t.to_string());
    let has_text = !text.trim().is_empty();
    let rects: Vec<PtRect> = page
        .find_text_with_options(query, poppler::FindFlags::MULTILINE)
        .iter()
        .map(|r| flip((r.x1(), r.y1(), r.x2(), r.y2()), h))
        .collect();
    let matches = group_matches(rects, &line_spans(&text, query));
    Event::Found {
        seq,
        page: index,
        has_text,
        matches,
    }
}

fn flip((x1, y1, x2, y2): PtRect, page_h: f64) -> PtRect {
    (
        x1.min(x2),
        page_h - y1.max(y2),
        x1.max(x2),
        page_h - y1.min(y2),
    )
}

fn fold(s: &str) -> (String, Vec<usize>) {
    let (mut out, mut breaks) = (String::new(), Vec::new());
    let mut in_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
                breaks.push(0);
                in_space = true;
            }
            if c == '\n' {
                if let Some(b) = breaks.last_mut() {
                    *b += 1;
                }
            }
            continue;
        }
        in_space = false;
        for lc in c.to_lowercase() {
            out.push(lc);
            breaks.push(0);
        }
    }
    (out, breaks)
}

fn line_spans(text: &str, query: &str) -> Vec<usize> {
    let (hay, breaks) = fold(text);
    let (needle, _) = fold(query);
    if needle.trim().is_empty() {
        return Vec::new();
    }
    let starts: Vec<usize> = hay.char_indices().map(|(i, _)| i).collect();
    let char_at = |byte: usize| starts.partition_point(|&s| s < byte);
    hay.match_indices(needle.as_str())
        .map(|(at, m)| {
            let (a, b) = (char_at(at), char_at(at + m.len()));
            1 + breaks.get(a..b).map_or(0, |bs| bs.iter().sum::<usize>())
        })
        .collect()
}

/// Poppler-rs drops Poppler's continuation marker, so match grouping is reconstructed
/// from page text; hyphenated words can make the two searches disagree.
fn group_matches(rects: Vec<PtRect>, spans: &[usize]) -> Vec<Vec<PtRect>> {
    let agree = spans.iter().sum::<usize>() == rects.len();
    let mut matches: Vec<Vec<PtRect>> = Vec::new();
    let mut rest = rects.into_iter();
    let mut total = 0usize;
    let mut take = |n: usize, matches: &mut Vec<Vec<PtRect>>| -> bool {
        let m: Vec<PtRect> = rest.by_ref().take(n).collect();
        if m.is_empty() || total + m.len() > MAX_FOUND_RECTS {
            return false;
        }
        total += m.len();
        matches.push(m);
        true
    };
    if agree {
        for &n in spans {
            if !take(n, &mut matches) {
                break;
            }
        }
    } else {
        while take(1, &mut matches) {}
    }
    matches.sort_by(|a, b| {
        let (a, b) = (a[0], b[0]);
        a.1.total_cmp(&b.1).then(a.0.total_cmp(&b.0))
    });
    matches
}

fn paint(
    page: &poppler::Page,
    scale: f64,
    px_w: i32,
    px_h: i32,
) -> Result<(usize, Vec<u8>), String> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, px_w, px_h)
        .map_err(|e| format!("surface: {e}"))?;
    {
        let ctx = cairo::Context::new(&surface).map_err(|e| format!("cairo: {e}"))?;
        // White page background — PDFs assume paper, not a theme colour.
        ctx.set_source_rgb(1.0, 1.0, 1.0);
        ctx.paint().map_err(|e| format!("paint: {e}"))?;
        ctx.scale(scale, scale);
        page.render(&ctx);
    }
    surface.flush();
    let stride = usize::try_from(surface.stride()).unwrap_or(0);
    let rows = usize::try_from(surface.height()).unwrap_or(0);
    let data = surface.data().map_err(|e| format!("surface data: {e}"))?;
    Ok((stride, data[..stride * rows].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poppler_rectangles_flip_to_top_left() {
        assert_eq!(
            flip((72.0, 738.0, 109.0, 757.0), 842.0),
            (72.0, 85.0, 109.0, 104.0)
        );
        assert_eq!(
            flip((109.0, 757.0, 72.0, 738.0), 842.0),
            (72.0, 85.0, 109.0, 104.0),
            "corners swapped"
        );
    }

    #[test]
    fn spans_count_the_lines_a_match_crosses() {
        let text = "alpha one\ntwo ALPHA\nzeta beta\ngamma omega";
        assert_eq!(line_spans(text, "alpha"), vec![1, 1], "case-insensitive");
        assert_eq!(line_spans(text, "beta gamma"), vec![2]);
        assert_eq!(
            line_spans(text, "beta   gamma"),
            vec![2],
            "white space runs fold"
        );
        assert_eq!(line_spans(text, "one two alpha zeta"), vec![3]);
        assert_eq!(line_spans(text, "xyzzy"), [] as [usize; 0]);
        assert_eq!(line_spans(text, "   "), [] as [usize; 0]);
        assert_eq!(
            line_spans("Größe\ngrösse", "GRÖSSE"),
            vec![1],
            "only the second is spelt so"
        );
    }

    #[test]
    fn rectangles_group_into_matches_by_their_spans_and_sort_top_down() {
        let r = |y: f64| (0.0, y, 1.0, y + 1.0);
        let matches = group_matches(vec![r(50.0), r(10.0), r(11.0), r(5.0)], &[1, 2, 1]);
        assert_eq!(
            matches,
            vec![vec![r(5.0)], vec![r(10.0), r(11.0)], vec![r(50.0)]]
        );
        let matches = group_matches(vec![r(1.0), r(2.0)], &[1]);
        assert_eq!(matches.len(), 2);
    }

    #[test]
    fn find_stops_at_whole_matches_before_the_rectangle_cap() {
        let one = (0.0, 0.0, 1.0, 1.0);
        let matches = group_matches(
            vec![one; MAX_FOUND_RECTS + 10],
            &vec![1; MAX_FOUND_RECTS + 10],
        );
        assert_eq!(matches.len(), MAX_FOUND_RECTS);
        let n = MAX_FOUND_RECTS / 2 + 1;
        let matches = group_matches(vec![one; 2 * n], &vec![2; n]);
        assert!(
            matches.iter().all(|m| m.len() == 2),
            "no match is cut in half"
        );
        assert_eq!(matches.len(), MAX_FOUND_RECTS / 2);
    }
}
