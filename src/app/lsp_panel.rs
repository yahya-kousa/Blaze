use blaze::render::{
    screen::Screen,
    status_line,
    style::{Color, Style},
};
use unicode_width::UnicodeWidthChar;

pub(super) enum Content {
    Hover(String),
    Diagnostics(Vec<(usize, String)>),
}

pub(super) struct Panel {
    pub content: Content,
    selected: usize,
}

impl Panel {
    pub fn new(content: Content) -> Self {
        Self {
            content,
            selected: 0,
        }
    }

    pub fn move_selection(&mut self, down: bool, amount: usize) {
        if down {
            self.selected = self.selected.saturating_add(amount);
        } else {
            self.selected = self.selected.saturating_sub(amount);
        }
    }

    pub fn jump(&self) -> Option<usize> {
        match &self.content {
            Content::Diagnostics(items) => items.get(self.selected).map(|(position, _)| *position),
            Content::Hover(_) => None,
        }
    }

    pub fn draw(&mut self, screen: &mut Screen) -> (usize, usize) {
        let (w, h) = screen.size();
        let rows = h.saturating_sub(2);
        let (title, lines, select, help) = match &self.content {
            Content::Hover(text) => (
                "Hover",
                wrap(text, w.saturating_sub(2).max(2)),
                false,
                "↑↓ scroll  Esc close",
            ),
            Content::Diagnostics(items) => (
                "Diagnostics",
                items.iter().map(|(_, text)| text.as_str()).collect(),
                true,
                "↑↓ select  Enter jump  Esc close",
            ),
        };
        self.selected = self.selected.min(lines.len().saturating_sub(1));
        let first = if select {
            self.selected.saturating_sub(rows.saturating_sub(1))
        } else {
            self.selected
        };
        screen.text(
            0,
            0,
            title,
            Style {
                fg: Color::Indexed(75),
                ..Style::default()
            },
        );
        for (row, line) in lines.into_iter().skip(first).take(rows).enumerate() {
            let style = if select && row + first == self.selected {
                Style {
                    fg: Color::Indexed(255),
                    bg: Color::Indexed(24),
                    ..Style::default()
                }
            } else {
                Style::default()
            };
            if select && row + first == self.selected {
                for x in 0..w {
                    screen.put(x, row + 1, ' ', style);
                }
            }
            screen.text(1, row + 1, line, style);
        }
        status_line(screen, format_args!("{help}"), format_args!(""));
        (0, h.saturating_sub(1))
    }
}

fn wrap(text: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut start = 0;
        let mut columns = 0;
        for (index, ch) in line.char_indices() {
            let next = ch.width().unwrap_or(0);
            if columns + next > width {
                rows.push(&line[start..index]);
                start = index;
                columns = 0;
            }
            columns += next;
        }
        rows.push(&line[start..]);
    }
    rows
}
