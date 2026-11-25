use blaze::{
    render::{compose, screen::Screen},
    terminal::{self, TerminalGuard},
};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal::size,
};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

fn main() -> io::Result<()> {
    let quit = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for sig in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
    ] {
        signal_hook::flag::register(sig, Arc::clone(&quit))?;
    }
    terminal::install_panic_hook();
    let _terminal = TerminalGuard::enter()?;
    // Install the resize event source before taking the initial size snapshot.
    event::poll(Duration::ZERO)?;
    let (w, h) = size()?;
    let mut screen = Screen::new(w, h);
    let mut welcome = true;
    let mut dirty = true;
    let mut frame_us = 0;
    while !quit.load(Ordering::Relaxed) {
        if dirty {
            let start = Instant::now();
            compose(&mut screen, welcome, frame_us);
            screen.present(&mut io::stdout().lock(), (0, 0))?;
            frame_us = start.elapsed().as_micros();
            dirty = false;
        }
        if !event::poll(Duration::from_millis(4))? {
            continue;
        }
        match event::read()? {
            Event::Resize(w, h) => {
                screen.resize(w, h);
                dirty = true;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Char('q') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    break;
                }
                welcome = false;
                dirty = true;
            }
            Event::Paste(_) => {
                welcome = false;
                dirty = true;
            }
            _ => {}
        }
    }
    Ok(())
}
