use std::io::{self, Write};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    #[default]
    Reset,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    fn write(self, out: &mut Vec<u8>, selector: u8) -> io::Result<()> {
        match self {
            Self::Reset => Ok(()),
            Self::Indexed(n) => write!(out, ";{selector};5;{n}"),
            Self::Rgb(r, g, b) => write!(out, ";{selector};2;{r};{g};{b}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers(pub u8);
impl Modifiers {
    pub const BOLD: u8 = 1;
    pub const ITALIC: u8 = 2;
    pub const UNDERLINE: u8 = 4;
    pub const DIM: u8 = 8;
    pub const REVERSED: u8 = 16;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub mods: Modifiers,
}

impl Style {
    pub(super) fn emit(self, out: &mut Vec<u8>) -> io::Result<()> {
        out.extend_from_slice(b"\x1b[0");
        for (flag, code) in [
            (Modifiers::BOLD, b'1'),
            (Modifiers::ITALIC, b'3'),
            (Modifiers::UNDERLINE, b'4'),
            (Modifiers::DIM, b'2'),
            (Modifiers::REVERSED, b'7'),
        ] {
            if self.mods.0 & flag != 0 {
                out.extend_from_slice(&[b';', code]);
            }
        }
        self.fg.write(out, 38)?;
        self.bg.write(out, 48)?;
        out.push(b'm');
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub(super) text: (usize, usize),
    pub ch: char,
    pub style: Style,
}
impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            text: (0, 0),
            style: Style::default(),
        }
    }
}
