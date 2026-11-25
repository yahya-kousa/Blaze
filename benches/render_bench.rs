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
criterion_group!(benches, render);
criterion_main!(benches);
