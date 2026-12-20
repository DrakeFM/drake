use gtk4::prelude::*;

#[derive(Clone)]
pub struct CommandLine {
    row: gtk4::Box,
    prompt: gtk4::Label,
    text: gtk4::Text,
}

impl CommandLine {
    pub fn new() -> Self {
        let prompt = gtk4::Label::new(None);
        prompt.add_css_class("command-line-prompt");
        let text = gtk4::Text::new();
        text.set_hexpand(true);
        text.add_css_class("command-line-text");
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        row.add_css_class("command-line");
        row.append(&prompt);
        row.append(&text);
        row.set_visible(false);
        Self { row, prompt, text }
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.row
    }

    pub fn text_widget(&self) -> &gtk4::Text {
        &self.text
    }

    pub fn open(&self, prompt: &str) {
        self.prompt.set_text(prompt);
        self.clear();
        self.row.set_visible(true);
        self.text.grab_focus();
    }

    pub fn clear(&self) {
        self.text.set_text("");
        self.set_no_match(false);
    }

    pub fn close(&self) {
        self.row.set_visible(false);
    }

    pub fn is_open(&self) -> bool {
        self.row.is_visible()
    }

    pub fn text(&self) -> String {
        self.text.text().to_string()
    }

    pub fn set_no_match(&self, none: bool) {
        if none {
            self.text.add_css_class("no-match");
        } else {
            self.text.remove_css_class("no-match");
        }
    }
}
