use std::path::Path;
use std::rc::Rc;

use gtk4::prelude::*;

use super::{Preview, PreviewView, Renderer, ViewKind};

pub struct CsvRenderer;

const CSV_VIEWS: &[PreviewView] = &[
    PreviewView {
        kind: ViewKind::Table,
        glyph: "⊞",
    },
    PreviewView {
        kind: ViewKind::Text,
        glyph: "Aa",
    },
];

const MAX_ROWS: usize = crate::tuning::preview::CSV_MAX_ROWS;
const MAX_COLS: usize = crate::tuning::preview::CSV_MAX_COLS;
const MAX_CELL_CHARS: usize = crate::tuning::preview::CSV_MAX_CELL_CHARS;

struct Table {
    rows: Vec<Vec<String>>,
    truncated: bool,
}

impl Renderer for CsvRenderer {
    fn views(&self) -> &'static [PreviewView] {
        CSV_VIEWS
    }

    fn render(&self, path: &Path) -> Preview {
        let p = path.to_path_buf();
        Preview::Staged {
            load: Box::new(move |_cancel| {
                read_table(&p).map(|t| Box::new(t) as Box<dyn std::any::Any + Send>)
            }),
            build: Box::new(|payload| match payload.downcast::<Table>() {
                Ok(t) => table_widget(*t),
                Err(_) => super::error_widget(crate::strings::MSG_CSV_UNREADABLE),
            }),
        }
    }
}

fn sniff_delimiter(first_line: &str) -> u8 {
    b",;\t"
        .iter()
        .copied()
        .max_by_key(|&d| (first_line.bytes().filter(|&b| b == d).count(), d == b','))
        .unwrap_or(b',')
}

fn read_table(path: &Path) -> Result<Table, String> {
    use std::io::{BufRead, BufReader, Read};
    let unreadable = || crate::strings::MSG_CSV_UNREADABLE.to_string();
    let file = std::fs::File::open(path).map_err(|_| unreadable())?;
    let mut reader = BufReader::new(file);
    let mut first = String::new();
    reader.read_line(&mut first).map_err(|_| unreadable())?;
    let delimiter = if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
    {
        b'\t'
    } else {
        sniff_delimiter(&first)
    };
    let source = std::io::Cursor::new(first.into_bytes()).chain(reader);
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(source);
    let mut rows = Vec::new();
    let mut truncated = false;
    for record in csv.records() {
        let Ok(record) = record else { break };
        if rows.len() == MAX_ROWS {
            truncated = true;
            break;
        }
        rows.push(
            record
                .iter()
                .take(MAX_COLS)
                .map(|cell| cell.chars().take(MAX_CELL_CHARS).collect())
                .collect(),
        );
    }
    if rows.is_empty() {
        return Err(unreadable());
    }
    Ok(Table { rows, truncated })
}

fn table_widget(table: Table) -> gtk4::Widget {
    let Table {
        mut rows,
        truncated,
    } = table;
    let header = rows.remove(0);
    let cols = rows
        .iter()
        .map(Vec::len)
        .chain([header.len()])
        .max()
        .unwrap_or(0);
    let rows = Rc::new(rows);

    let indices = gtk4::StringList::new(&[]);
    for i in 0..rows.len() {
        indices.append(&i.to_string());
    }
    let view = gtk4::ColumnView::new(Some(gtk4::NoSelection::new(Some(indices))));
    view.set_show_column_separators(true);
    view.set_show_row_separators(true);
    view.set_reorderable(false);

    for col in 0..cols {
        let factory = gtk4::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let label = gtk4::Label::new(None);
            label.set_xalign(0.0);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            label.set_max_width_chars(40);
            item.set_child(Some(&label));
        });
        let rows = rows.clone();
        factory.connect_bind(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let idx = item
                .item()
                .and_downcast::<gtk4::StringObject>()
                .and_then(|s| s.string().parse::<usize>().ok());
            let text = idx
                .and_then(|i| rows.get(i))
                .and_then(|r| r.get(col))
                .map_or("", String::as_str);
            if let Some(label) = item.child().and_downcast::<gtk4::Label>() {
                label.set_text(text);
            }
        });
        let title = header.get(col).map_or("", String::as_str);
        let column = gtk4::ColumnViewColumn::new(Some(title), Some(factory));
        column.set_resizable(true);
        view.append_column(&column);
    }

    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_child(Some(&view));
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.set_focusable(false);

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    vbox.add_css_class("preview-table");
    vbox.set_vexpand(true);
    vbox.append(&scroll);
    if truncated {
        let note = gtk4::Label::new(Some(&crate::strings::msg_csv_truncated(MAX_ROWS - 1)));
        note.set_xalign(0.0);
        note.set_wrap(true);
        note.set_margin_start(8);
        note.set_margin_end(8);
        note.set_margin_bottom(4);
        note.add_css_class("preview-table-note");
        vbox.append(&note);
    }
    vbox.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delimiter_sniffing() {
        assert_eq!(sniff_delimiter("a,b,c"), b',');
        assert_eq!(sniff_delimiter("a;b;c"), b';');
        assert_eq!(sniff_delimiter("a\tb\tc"), b'\t');
        assert_eq!(sniff_delimiter("a;b,c"), b',');
        assert_eq!(sniff_delimiter("single"), b',');
    }
}
