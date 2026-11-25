use blaze::render::{compose, screen::Screen, style::Style};
use std::io::{self, Write};

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    writes: usize,
    flushes: usize,
}
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        self.writes += 1;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}
fn frame(screen: &mut Screen) -> String {
    let mut output = Output::default();
    screen.present(&mut output, (0, 0)).unwrap();
    assert_eq!((output.writes, output.flushes), (1, 1));
    String::from_utf8(output.bytes).unwrap()
}
#[test]
fn diffs_skip_unchanged_cells_and_repair_wide_characters() {
    let mut screen = Screen::new(6, 1);
    let plain = Style::default();
    screen.text(0, 0, "a火bc", plain);
    assert!(frame(&mut screen).contains("a火bc "));
    screen.clear();
    screen.text(0, 0, "a火bc", plain);
    assert_eq!(
        frame(&mut screen),
        "\x1b[?2026h\x1b[?25l\x1b[1;1H\x1b[?25h\x1b[?2026l"
    );
    screen.clear();
    screen.text(0, 0, "a火bc", plain);
    screen.put(2, 0, 'x', plain);
    assert!(frame(&mut screen).contains("\x1b[1;2H\x1b[0m x"));
    screen.resize(1, 1);
    assert_eq!(screen.put(0, 0, '🔥', plain), 0);
    assert!(frame(&mut screen).contains("\x1b[0m "));
}
#[test]
fn resize_stress_including_empty_and_narrow_viewports() {
    let mut screen = Screen::new(0, 0);
    for i in 0..1000 {
        screen.resize((i % 47) as u16, (i % 31) as u16);
        compose(&mut screen, true, i);
        let out = frame(&mut screen);
        assert!(out.ends_with("\x1b[?2026l"));
    }
}
