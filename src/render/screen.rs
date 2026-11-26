use super::style::{Cell, Style};
use std::io::{self, Write};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub struct Screen {
    width: usize,
    height: usize,
    front: Vec<Cell>,
    back: Vec<Cell>,
    front_text: String,
    back_text: String,
    output: Vec<u8>,
    redraw: bool,
}

impl Screen {
    pub fn new(width: u16, height: u16) -> Self {
        let mut screen = Self {
            width: 0,
            height: 0,
            front: Vec::new(),
            back: Vec::new(),
            front_text: String::new(),
            back_text: String::new(),
            output: Vec::new(),
            redraw: true,
        };
        screen.resize(width, height);
        screen
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.width = width.into();
        self.height = height.into();
        let len = self.width * self.height;
        self.front.resize(len, Cell::default());
        self.back.resize(len, Cell::default());
        self.clear();
        // A composed viewport reads at most four scalars per cell.
        self.front_text.clear();
        self.front_text.reserve(len * 16);
        self.back_text.reserve(len * 16);
        // Reserve for a cursor move, truecolor style and UTF-8 glyph per cell.
        self.output.clear();
        self.output.reserve(len * 96 + 128);
        self.redraw = true;
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    pub fn clear(&mut self) {
        self.back.fill(Cell::default());
        self.back_text.clear();
    }

    /// Place a printable glyph and return the number of columns consumed.
    pub fn put(&mut self, x: usize, y: usize, ch: char, style: Style) -> usize {
        self.place(x, y, ch, style, ch.width().unwrap_or(0))
    }
    pub fn glyph(&mut self, x: usize, y: usize, text: &str, style: Style) -> usize {
        let Some(ch) = text.chars().next() else {
            return 0;
        };
        let width = self.place(x, y, ch, style, text.width());
        if width > 0 && text.len() > ch.len_utf8() {
            let start = self.back_text.len();
            self.back_text.push_str(text);
            self.back[y * self.width + x].text = (start, self.back_text.len());
        }
        width
    }
    fn place(&mut self, x: usize, y: usize, ch: char, style: Style, width: usize) -> usize {
        if x >= self.width || y >= self.height {
            return 0;
        }

        if !(1..=2).contains(&width) || ch.is_control() || x + width > self.width {
            return 0;
        }
        let i = y * self.width + x;
        // Repair overlapping wide glyphs when painting another layer on top.
        if self.back[i].ch == '\0' {
            self.back[i - 1] = Cell::default();
        }
        let end = i + width;
        if x + width < self.width && self.back[end].ch == '\0' {
            self.back[end] = Cell::default();
        }
        self.back[i] = Cell {
            ch,
            style,
            text: (0, 0),
        };
        if width == 2 {
            self.back[i + 1] = Cell {
                ch: '\0',
                style,
                text: (0, 0),
            };
        }
        width
    }

    pub fn text(&mut self, mut x: usize, y: usize, text: &str, style: Style) {
        for ch in text.chars() {
            if x >= self.width || (ch.width() == Some(2) && x + 1 == self.width) {
                break;
            }
            x += self.put(x, y, ch, style);
        }
    }

    pub fn present(&mut self, writer: &mut impl Write, cursor: (usize, usize)) -> io::Result<()> {
        let out = &mut self.output;
        out.clear();
        out.extend_from_slice(b"\x1b[?2026h\x1b[?25l");
        let mut next = None;
        let mut style = None;
        for (i, cell) in self.back.iter().enumerate() {
            let old = self.front[i];
            if cell.ch == '\0' {
                continue;
            }
            if !self.redraw && cell.ch == old.ch && cell.style == old.style {
                let same_text = if cell.text.1 == 0 || old.text.1 == 0 {
                    cell.text.1 == old.text.1
                } else {
                    self.back_text[cell.text.0..cell.text.1]
                        == self.front_text[old.text.0..old.text.1]
                };
                if same_text {
                    continue;
                }
            }
            let glyph = &self.back_text[cell.text.0..cell.text.1];
            let (x, y) = (i % self.width, i / self.width);
            if next != Some((x, y)) {
                write!(out, "\x1b[{};{}H", y + 1, x + 1)?;
            }
            if style != Some(cell.style) {
                cell.style.emit(out)?;
                style = Some(cell.style);
            }
            let width = if glyph.is_empty() {
                out.extend_from_slice(cell.ch.encode_utf8(&mut [0; 4]).as_bytes());
                cell.ch.width().unwrap_or(1)
            } else {
                out.extend_from_slice(glyph.as_bytes());
                glyph.width()
            };
            next = Some((x + width, y));
        }
        let x = cursor.0.min(self.width.saturating_sub(1));
        let y = cursor.1.min(self.height.saturating_sub(1));
        write!(out, "\x1b[{};{}H\x1b[?25h\x1b[?2026l", y + 1, x + 1)?;
        self.redraw = true;
        writer.write_all(out)?;
        writer.flush()?;
        std::mem::swap(&mut self.front, &mut self.back);
        std::mem::swap(&mut self.front_text, &mut self.back_text);
        self.redraw = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::style::{Color, Modifiers};

    #[test]
    fn dense_colored_frames_reuse_reserved_storage() {
        let mut screen = Screen::new(80, 24);
        let capacity = screen.output.capacity();
        let glyph_capacity = screen.front_text.capacity();
        for phase in 0..3 {
            screen.clear();
            for y in 0..24 {
                for x in 0..80 {
                    let shade = (x + y + phase) as u8;
                    let style = Style {
                        fg: Color::Rgb(255, shade, 250),
                        bg: Color::Rgb(shade, 100, 255),
                        mods: Modifiers(Modifiers::UNDERLINE | Modifiers::BOLD),
                    };
                    screen.glyph(x, y, "e\u{301}", style);
                }
            }
            screen.present(&mut io::sink(), (0, 0)).unwrap();
            assert_eq!(screen.output.capacity(), capacity);
            assert_eq!(screen.front_text.capacity(), glyph_capacity);
        }
    }
}
