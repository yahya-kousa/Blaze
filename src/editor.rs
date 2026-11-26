use crate::{
    buffer::{boundary, Buffer},
    render::{
        screen::Screen,
        style::{Color, Modifiers, Style},
    },
};
use crossterm::event::KeyCode;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub struct Editor {
    pub buffer: Buffer,
    pub read_only: bool,
    top: usize,
    left: usize,
    goal: Option<usize>,
    scratch: String,
    pub highlight: Option<crate::syntax::Highlight>,
}
impl Editor {
    pub fn top(&self) -> usize {
        self.top
    }
    pub fn location(&self) -> (usize, usize) {
        let r = &self.buffer.doc.rope;
        let line = r.char_to_line(self.buffer.cursor.pos);
        (line, self.buffer.cursor.pos - r.line_to_char(line))
    }
    fn end(&self, line: usize) -> usize {
        let r = &self.buffer.doc.rope;
        if line + 1 == r.len_lines() {
            r.len_chars()
        } else {
            boundary(r, r.line_to_char(line + 1), false)
        }
    }
    pub fn movement(&mut self, key: KeyCode, shift: bool, page: usize) {
        self.buffer.break_group();
        let (line, col) = self.location();
        let r = &self.buffer.doc.rope;
        let old = self.buffer.cursor.pos;
        let selection = self.buffer.cursor.selection();
        let pos = match key {
            KeyCode::Left if !shift && !selection.is_empty() => selection.start,
            KeyCode::Right if !shift && !selection.is_empty() => selection.end,
            KeyCode::Left | KeyCode::Right => boundary(r, old, key == KeyCode::Right),
            KeyCode::Home => r.line_to_char(line),
            KeyCode::End => self.end(line),
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                let step = if matches!(key, KeyCode::PageUp | KeyCode::PageDown) {
                    page.max(1)
                } else {
                    1
                };
                let next = if matches!(key, KeyCode::Up | KeyCode::PageUp) {
                    line.saturating_sub(step)
                } else {
                    (line + step).min(r.len_lines() - 1)
                };
                let goal = *self.goal.get_or_insert(col);
                let p = (r.line_to_char(next) + goal).min(self.end(next));
                if p == 0 {
                    0
                } else {
                    boundary(r, boundary(r, p, false), true)
                }
            }
            _ => return,
        };
        if !matches!(
            key,
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
        ) {
            self.goal = None;
        }
        let cursor = &mut self.buffer.cursor;
        cursor.anchor = if shift {
            Some(cursor.anchor.unwrap_or(old))
        } else {
            None
        };
        cursor.pos = pos;
    }
    pub fn edit(&mut self, text: &str, delete: Option<bool>, typing: bool) {
        if self.read_only {
            return;
        }
        self.goal = None;
        let mut range = self.buffer.cursor.selection();
        if range.is_empty() {
            if let Some(forward) = delete {
                let p = boundary(&self.buffer.doc.rope, range.start, forward);
                range = p.min(range.start)..p.max(range.end);
            }
        }
        self.buffer.replace(range, text, typing);
    }
    pub fn draw(&mut self, s: &mut Screen) -> (usize, usize) {
        let (w, h) = s.size();
        let rows = h.saturating_sub(1);
        let (line, col) = self.location();
        let r = &self.buffer.doc.rope;
        let gutter = (r.len_lines().ilog10() as usize + 2).min(w.saturating_sub(2));
        let width = w.saturating_sub(gutter).max(1);
        self.scratch.clear();
        self.scratch.reserve(width * 16);
        self.top = self
            .top
            .clamp(line.saturating_sub(rows.saturating_sub(1)), line);
        self.left = self
            .left
            .clamp(col.saturating_sub(width.saturating_sub(1)), col);
        // Measure only a viewport-sized suffix, even after End on a minified file.
        self.scratch.extend(
            self.buffer
                .line_slice_bounded(line, self.left, col - self.left)
                .chars(),
        );
        let mut distance: usize = self.scratch.graphemes(true).map(display_width).sum();
        for g in self.scratch.graphemes(true) {
            if distance < width {
                break;
            }
            self.left += g.chars().count();
            distance -= display_width(g);
        }
        let selection = self.buffer.cursor.selection();
        for y in 0..rows.min(r.len_lines() - self.top) {
            use std::fmt::Write;
            let number = self.top + y;
            self.scratch.clear();
            if gutter > 0 {
                let _ = write!(self.scratch, "{:>pad$} ", number + 1, pad = gutter - 1);
                s.text(
                    0,
                    y,
                    &self.scratch,
                    Style {
                        fg: Color::Indexed(244),
                        ..Default::default()
                    },
                );
            }
            let slice = self.buffer.line_slice_bounded(number, self.left, width * 4);
            self.scratch.clear();
            self.scratch.extend(slice.chars());
            let mut pos = r.line_to_char(number) + self.left;
            let mut x = gutter;
            let row_spans = self
                .highlight
                .as_ref()
                .filter(|h| h.version == self.buffer.doc.version && h.lines.contains(&number))
                .map(|h| h.spans[number - h.lines.start].as_slice())
                .unwrap_or_default();
            for g in self.scratch.graphemes(true) {
                if x >= w || g.contains(['\r', '\n']) {
                    break;
                }
                let mut style = if selection.contains(&pos) {
                    Style {
                        mods: Modifiers(Modifiers::REVERSED),
                        ..Default::default()
                    }
                } else {
                    Style::default()
                };
                let candidates = row_spans.partition_point(|(r, _)| r.start <= pos);
                if let Some((_, color)) = row_spans[..candidates]
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(&pos))
                {
                    style.fg = *color;
                }
                if g == "\t" {
                    for _ in 0..4 {
                        s.put(x, y, ' ', style);
                        x += 1;
                    }
                } else {
                    let n = s.glyph(x, y, g, style);
                    if n == 0 && g.width() > 0 {
                        break;
                    }
                    x += n;
                }
                pos += g.chars().count();
            }
        }
        (gutter + distance, line - self.top)
    }
}
fn display_width(g: &str) -> usize {
    if g == "\t" {
        4
    } else {
        g.width()
    }
}
