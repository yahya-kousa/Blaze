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
    pub soft_wrap: bool,
    wrap_width: usize,
    top_row: usize,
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
    pub fn toggle_wrap(&mut self) {
        self.soft_wrap = !self.soft_wrap;
        self.top_row = 0;
        self.left = 0;
        self.goal = None;
    }

    fn layout(&self, line: usize) -> Layout {
        let r = &self.buffer.doc.rope;
        let text = r.slice(r.line_to_char(line)..self.end(line)).to_string();
        Layout::new(&text, self.wrap_width)
    }

    fn wrapped_move(&mut self, up: bool, steps: usize) -> usize {
        let (mut line, col) = self.location();
        let mut layout = self.layout(line);
        let (mut row, x) = layout.locate(col);
        let goal = *self.goal.get_or_insert(x);
        let r = &self.buffer.doc.rope;
        for _ in 0..steps {
            if up && row > 0 {
                row -= 1;
            } else if up && line > 0 {
                line -= 1;
                layout = self.layout(line);
                row = layout.count() - 1;
            } else if !up && row + 1 < layout.count() {
                row += 1;
            } else if !up && line + 1 < r.len_lines() {
                line += 1;
                layout = self.layout(line);
                row = 0;
            } else {
                break;
            }
        }
        if layout.stride > 0 {
            return r.line_to_char(line)
                + (layout.start(row) + goal.min(layout.stride - 1)).min(layout.len);
        }
        let stops = &layout.rows[row];
        let index = stops.partition_point(|&(_, x)| x <= goal);
        r.line_to_char(line) + stops[index - 1].0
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
                if self.soft_wrap && self.wrap_width > 0 {
                    self.wrapped_move(matches!(key, KeyCode::Up | KeyCode::PageUp), step)
                } else {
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
    pub fn word_movement(&mut self, forward: bool, extend: bool) {
        self.buffer.break_group();
        self.goal = None;
        let pos = self.word_boundary(forward);
        let cursor = &mut self.buffer.cursor;
        cursor.anchor = extend.then(|| cursor.anchor.unwrap_or(cursor.pos));
        cursor.pos = pos;
    }
    fn word_boundary(&self, forward: bool) -> usize {
        let rope = &self.buffer.doc.rope;
        let mut pos = self.buffer.cursor.pos;
        let mut chars = rope.chars_at(pos);
        if !forward {
            chars.reverse();
        }
        let mut chars = chars.peekable();
        let word = |ch: &char| {
            ch.is_alphanumeric()
                || *ch == '_'
                || unicode_width::UnicodeWidthChar::width(*ch) == Some(0)
        };
        let advance = |pos: &mut usize| if forward { *pos += 1 } else { *pos -= 1 };
        if !forward {
            while chars.peek().is_some_and(|ch| !word(ch)) {
                chars.next();
                advance(&mut pos);
            }
        }
        while chars.peek().is_some_and(word) {
            chars.next();
            advance(&mut pos);
        }
        if forward {
            while chars.peek().is_some_and(|ch| !word(ch)) {
                chars.next();
                advance(&mut pos);
            }
        }
        // Round toward the beginning of a grapheme if a word boundary falls inside one.
        if pos > 0 && pos < rope.len_chars() {
            let before = boundary(rope, pos, false);
            if boundary(rope, before, true) != pos {
                pos = if forward {
                    boundary(rope, pos, true)
                } else {
                    before
                };
            }
        }
        pos
    }
    pub fn delete_word_backward(&mut self) {
        if self.read_only {
            return;
        }
        self.goal = None;
        let mut range = self.buffer.cursor.selection();
        if range.is_empty() {
            range.start = self.word_boundary(false);
        }
        self.buffer.replace(range, "", false);
    }
    pub fn select_all(&mut self) {
        self.buffer.break_group();
        self.goal = None;
        self.buffer.cursor = crate::buffer::Cursor {
            pos: self.buffer.doc.rope.len_chars(),
            anchor: Some(0),
        };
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
        self.draw_from(s, 0)
    }
    pub fn draw_from(&mut self, s: &mut Screen, left_edge: usize) -> (usize, usize) {
        self.draw_at(s, left_edge, 0)
    }
    pub fn draw_at(&mut self, s: &mut Screen, left_edge: usize, top_edge: usize) -> (usize, usize) {
        let (right_edge, h) = s.size();
        let w = right_edge.saturating_sub(left_edge);
        let rows = h.saturating_sub(1 + top_edge);
        let (line, col) = self.location();
        let r = &self.buffer.doc.rope;
        let gutter = (r.len_lines().ilog10() as usize + 2).min(w.saturating_sub(2));
        let width = w.saturating_sub(gutter).max(1);
        self.scratch.clear();
        self.scratch.reserve(width * 16);
        let old_top = self.top;
        self.top = self
            .top
            .clamp(line.saturating_sub(rows.saturating_sub(1)), line);
        let (distance, cursor_y) = if self.soft_wrap {
            if self.wrap_width != width {
                self.wrap_width = width;
                self.goal = None;
                self.top_row = 0;
            }
            // Walk back only as far as the previous viewport or one screen.
            let (row, x) = self.layout(line).locate(col);
            let limit = rows.saturating_sub(1);
            let mut y = row;
            let mut first = line;
            while first > self.top && y < limit {
                first -= 1;
                y += self.layout(first).count();
            }
            let previous = if first == old_top {
                self.top_row.min(y)
            } else {
                0
            };
            self.top = first;
            self.top_row = previous.max(y.saturating_sub(limit));
            (x, y - self.top_row)
        } else {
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
            (distance, line - self.top)
        };
        let selection = self.buffer.cursor.selection();
        let mut y = top_edge;
        for number in self.top..r.len_lines() {
            if y >= top_edge + rows {
                break;
            }
            let layout = self.soft_wrap.then(|| self.layout(number));
            let first = if number == self.top { self.top_row } else { 0 };
            for row in first..layout.as_ref().map_or(1, Layout::count) {
                if y >= top_edge + rows {
                    break;
                }
                let (offset, count) = if let Some(l) = &layout {
                    let start = l.start(row);
                    let end = l.start(row + 1);
                    (start, end - start)
                } else {
                    (self.left, width * 4)
                };
                use std::fmt::Write;

                self.scratch.clear();
                if gutter > 0 && row == 0 {
                    let _ = write!(self.scratch, "{:>pad$} ", number + 1, pad = gutter - 1);
                    s.text(
                        left_edge,
                        y,
                        &self.scratch,
                        Style {
                            fg: Color::Indexed(244),
                            ..Default::default()
                        },
                    );
                }
                let slice = self.buffer.line_slice_bounded(number, offset, count);
                self.scratch.clear();
                self.scratch.extend(slice.chars());
                let mut pos = r.line_to_char(number) + offset;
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
                            s.put(left_edge + x, y, ' ', style);
                            x += 1;
                        }
                    } else {
                        let n = s.glyph(left_edge + x, y, g, style);
                        if n == 0 && g.width() > 0 {
                            break;
                        }
                        x += n;
                    }
                    pos += g.chars().count();
                }
                y += 1;
            }
        }
        (left_edge + gutter + distance, top_edge + cursor_y)
    }
}
fn display_width(g: &str) -> usize {
    if g == "\t" {
        4
    } else {
        g.width()
    }
}

// Each visual row contains cursor stops (character offset, terminal column).
struct Layout {
    stride: usize,
    rows: Vec<Vec<(usize, usize)>>,
    len: usize,
}

impl Layout {
    fn new(text: &str, width: usize) -> Self {
        // Plain ASCII needs no per-character mapping, even on minified lines.
        if text.is_ascii() && !text.contains('\t') {
            return Self {
                stride: width,
                len: text.len(),
                rows: Vec::new(),
            };
        }
        let mut rows = vec![Vec::new()];
        let (mut pos, mut x) = (0, 0);
        for g in text.graphemes(true) {
            let cells = display_width(g).min(width);
            if x > 0 && x + cells > width {
                rows.push(Vec::new());
                x = 0;
            }
            rows.last_mut().unwrap().push((pos, x));
            x += cells;
            pos += g.chars().count();
        }
        if x == width {
            rows.push(Vec::new());
            x = 0;
        }
        rows.last_mut().unwrap().push((pos, x));
        Self {
            rows,
            len: pos,
            stride: 0,
        }
    }

    fn count(&self) -> usize {
        if self.stride == 0 {
            self.rows.len()
        } else {
            self.len / self.stride + 1
        }
    }

    fn start(&self, row: usize) -> usize {
        if self.stride == 0 {
            self.rows.get(row).map_or(self.len, |r| r[0].0)
        } else {
            (row * self.stride).min(self.len)
        }
    }

    fn locate(&self, col: usize) -> (usize, usize) {
        if self.stride > 0 {
            return (col / self.stride, col % self.stride);
        }
        let row = self.rows.partition_point(|r| r[0].0 <= col) - 1;
        let stops = &self.rows[row];
        let i = stops.partition_point(|&(pos, _)| pos <= col);
        (row, stops[i - 1].1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_scroll_resize_and_select() {
        let mut e = Editor::default();
        let text = "abcdefghijklmnopq";
        e.edit(text, None, false);
        e.toggle_wrap();
        let mut screen = Screen::new(8, 5);
        // Two sidebar columns, two gutter columns, one tab row, three text rows.
        assert_eq!(e.draw_at(&mut screen, 2, 1), (5, 3));
        e.movement(KeyCode::PageUp, true, 3);
        assert_eq!(e.buffer.cursor.selection(), 5..17);
        assert_eq!(e.draw_at(&mut screen, 2, 1), (5, 1));
        screen.resize(12, 5);
        assert_eq!(e.draw_at(&mut screen, 2, 1), (9, 1));
        e.toggle_wrap();
        assert_eq!(e.draw(&mut screen), (7, 0));
        assert_eq!(e.buffer.doc.rope, text);
    }

    #[test]
    fn wrap_respects_graphemes_tabs_and_crlf() {
        let mut e = Editor::default();
        e.edit("abc界e\u{301}\t\r\nx", None, false);
        e.toggle_wrap();
        let mut screen = Screen::new(6, 8);
        assert_eq!(e.draw(&mut screen), (3, 4));
        e.movement(KeyCode::Up, false, 1);
        assert_eq!(e.location(), (0, 7));
        e.movement(KeyCode::Up, false, 1);
        assert_eq!(e.location(), (0, 6));
        e.movement(KeyCode::Up, false, 1);
        assert_eq!(e.location(), (0, 3));
        e.movement(KeyCode::Down, false, 1);
        assert_eq!(e.location(), (0, 6));
    }
}
