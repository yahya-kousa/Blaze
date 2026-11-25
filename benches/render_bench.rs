use blaze::render::{compose, screen::Screen, style::Style};
use criterion::{criterion_group, criterion_main, Criterion};
use std::{hint::black_box, io};
fn render(c: &mut Criterion) {
    for full in [false, true] {
        let mut screen = Screen::new(120, 40);
        let mut frame = 0;
        c.bench_function(
            if full {
                "full 120x40"
            } else {
                "incremental 120x40"
            },
            |b| {
                b.iter(|| {
                    frame += 1;
                    compose(&mut screen, false, frame % 1000);
                    let glyph = if frame % 2 == 0 { 'a' } else { 'b' };
                    if full {
                        for y in 0..39 {
                            for x in 0..120 {
                                screen.put(x, y, glyph, Style::default());
                            }
                        }
                    } else {
                        screen.put(12, 8, glyph, Style::default());
                    }
                    black_box(&mut screen)
                        .present(&mut io::sink(), (13, 8))
                        .unwrap();
                })
            },
        );
    }
}
criterion_group!(benches, render, long_line);
criterion_main!(benches);

fn long_line(c: &mut Criterion) {
    use blaze::{buffer::Buffer, editor::Editor};
    use crossterm::event::KeyCode;
    let text = "a".repeat(50 * 1024 * 1024);
    let mut editor = Editor::default();
    editor.buffer = Buffer::from_rope(ropey::Rope::from_str(&text));
    drop(text);
    let mut screen = Screen::new(120, 40);
    editor.movement(KeyCode::End, false, 40);
    let mut alternate = false;
    c.bench_function("50 MiB line edit and frame 120x40", |b| {
        b.iter(|| {
            alternate = !alternate;
            editor.edit(if alternate { "x" } else { "y" }, None, true);
            screen.clear();
            let cursor = editor.draw(&mut screen);
            blaze::render::status_line(
                &mut screen,
                format_args!("sample [+]"),
                format_args!("Col {}", cursor.0),
            );
            black_box(&mut screen)
                .present(&mut io::sink(), cursor)
                .unwrap();
            editor.buffer.history(false);
            editor.buffer.deltas.clear();
        })
    });
}
