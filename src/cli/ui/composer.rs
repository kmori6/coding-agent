use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Paragraph, Widget};
use ratatui_textarea::{TextArea, WrapMode};

pub(super) struct Composer {
    editor: TextArea<'static>,
    area: Rect,
    measured_width: u16,
    erase: bool,
}

impl Default for Composer {
    fn default() -> Self {
        Self {
            editor: new_editor(),
            area: Rect::default(),
            measured_width: 0,
            erase: false,
        }
    }
}

impl Composer {
    pub(super) fn is_blank(&self) -> bool {
        self.editor
            .lines()
            .iter()
            .all(|line| line.trim().is_empty())
    }

    pub(super) fn input(&mut self, key: KeyEvent) {
        if self.editor.input(key) && self.editor.is_empty() {
            self.erase = true;
        }
    }

    pub(super) fn insert_str(&mut self, text: String) -> bool {
        self.editor.insert_str(text)
    }

    pub(super) fn submit(&mut self) -> Option<String> {
        let text = self.editor.lines().join("\n");
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        self.editor = new_editor();
        self.measured_width = 0;
        self.erase = true;
        Some(text.to_owned())
    }

    pub(super) fn take_cleared_area(&mut self) -> Rect {
        if std::mem::take(&mut self.erase) {
            self.area
        } else {
            Rect::default()
        }
    }

    pub(super) fn height(&mut self, viewport_width: u16, available_rows: u16) -> u16 {
        let width = text_width(viewport_width);
        let max_height = available_rows.clamp(1, 5);
        if width == 0 || self.editor.is_empty() {
            return 1;
        }
        if self.measured_width != width {
            // TextArea calculates its wrapped cursor positions at the last rendered width.
            let area = Rect::new(0, 0, width, 1);
            (&self.editor).render(area, &mut Buffer::empty(area));
            self.measured_width = width;
        }
        let last_row = self.editor.screen_to_data(usize::MAX, 0);
        (1..max_height)
            .find(|height| self.editor.screen_to_data(usize::from(*height - 1), 0) == last_row)
            .unwrap_or(max_height)
    }

    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        self.area = area;
        if area.is_empty() {
            return;
        }
        frame.render_widget(
            Paragraph::new("›").style(Style::default().fg(Color::Cyan)),
            Rect::new(area.x, area.y, 1, 1),
        );
        let width = text_width(area.width);
        if width == 0 {
            return;
        }
        let text_area = Rect::new(area.x + 2, area.y, width, area.height);
        frame.render_widget(&self.editor, text_area);
        self.measured_width = width;
        if focused {
            let cursor = self.editor.screen_cursor();
            let (top_row, _) = self.editor.scroll_offset();
            let x = cursor.col.min(usize::from(width)) as u16;
            let y = cursor.row.saturating_sub(usize::from(top_row)) as u16;
            frame.set_cursor_position((text_area.x + x, text_area.y + y.min(area.height - 1)));
        }
    }
}

fn text_width(width: u16) -> u16 {
    // Keep a column for the native cursor after a line that fills the editor.
    width.saturating_sub(3)
}

fn new_editor() -> TextArea<'static> {
    let mut editor = TextArea::default();
    editor.set_wrap_mode(WrapMode::WordOrGlyph);
    editor.set_cursor_style(Style::default());
    editor.set_cursor_line_style(Style::default());
    editor
}
