pub mod screen;
pub mod style;
use screen::Screen;
use std::fmt::{self, Write};
use style::{Color, Modifiers, Style};
use unicode_width::UnicodeWidthStr;

struct Row<'a> {
    screen: &'a mut Screen,
    x: usize,
    y: usize,
    style: Style,
}
impl Write for Row<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.screen.text(self.x, self.y, s, self.style);
        self.x += s.width();
        Ok(())
    }
}

pub fn compose(screen: &mut Screen, welcome: bool, frame_us: u128) {
    let (w, h) = screen.size();
    screen.clear();
    let accent = Style {
        fg: Color::Indexed(209),
        mods: Modifiers(Modifiers::BOLD),
        ..Style::default()
    };
    let lines = [
        r"   (   ",
        r"  ) )  ",
        r" ( ( ) ",
        r"  \_/  ",
        concat!("BLAZE  ", env!("CARGO_PKG_VERSION")),
        "Ctrl+Q  Quit",
    ];
    if welcome && h > lines.len() {
        let top = (h - 1 - lines.len()) / 2;
        for (i, line) in lines.iter().enumerate() {
            screen.text(
                w.saturating_sub(line.width()) / 2,
                top + i,
                line,
                if i < 5 { accent } else { Style::default() },
            );
        }
    }
    status_line(
        screen,
        format_args!(" [🔥 BLAZE]  Untitled"),
        format_args!("Ln 1, Col 1 | UTF-8 | {frame_us}µs"),
    );
}
pub fn status_line(screen: &mut Screen, left: fmt::Arguments<'_>, right: fmt::Arguments<'_>) {
    let (w, h) = screen.size();
    let status = Style {
        fg: Color::Indexed(230),
        bg: Color::Indexed(235),
        ..Style::default()
    };
    if h > 0 {
        for x in 0..w {
            screen.put(x, h - 1, ' ', status);
        }
        let mut row = Row {
            screen,
            x: 0,
            y: h - 1,
            style: status,
        };
        let _ = row.write_fmt(left);
        if w >= 60 && row.x < w - 32 {
            row.x = w - 32;
            let _ = row.write_fmt(right);
        }
    }
}
