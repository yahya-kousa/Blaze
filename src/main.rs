mod app;
mod browser;
mod clipboard;
mod update;
use blaze::{
    render::screen::Screen,
    terminal::{self, TerminalGuard},
};
use crossterm::{
    event::{self, Event, KeyEventKind},
    terminal::size,
};
use std::{
    ffi::OsStr,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut first = args.next();
    let positional = first.as_deref() == Some(OsStr::new("--"));
    if positional {
        first = args.next();
    }
    if args.next().is_some() {
        return Err(io::Error::other(
            "Usage: blaze [--] [path | ssh://user@host/path]",
        ));
    }
    if !positional {
        match first.as_deref() {
            Some(arg) if arg == "update" => return update::run(),
            Some(arg) if arg == "--daemon" => {
                return blaze::daemon::serve(io::stdin().lock(), io::BufWriter::new(io::stdout()));
            }
            Some(arg) if arg == "--version" || arg == "-V" => {
                println!("blaze {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some(arg) if arg == "--help" || arg == "-h" => {
                println!(
                    "Blaze {}\n\nUsage: blaze [--] [path | ssh://user@host/path]\n\n  -h, --help     Show this help\n  -V, --version  Show the installed version\n  update         Install the latest Linux release (use -- update to open a file named update)\n  --daemon       Start the remote RPC daemon",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            _ => {}
        }
    }
    let path = first.map(std::path::PathBuf::from);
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
    let mut app = app::App::new(path)?;
    let _terminal = TerminalGuard::enter()?;
    // Install the resize event source before taking the initial size snapshot.
    event::poll(Duration::ZERO)?;
    let (w, h) = size()?;
    let mut screen = Screen::new(w, h);

    let mut dirty = true;
    let mut frame_us = 0;
    while !quit.load(Ordering::Relaxed) && !app.quit {
        dirty |= app.poll()?;
        if dirty {
            let start = Instant::now();
            let cursor = app.draw(&mut screen, frame_us);
            screen.present(&mut io::stdout().lock(), cursor)?;
            frame_us = start.elapsed().as_micros();
            dirty = false;
        }
        // Keep copy and paste in order with the keys that follow them.
        if app.clipboard_pending() {
            std::thread::sleep(Duration::from_millis(4));
            continue;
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
                app.key(key, screen.size().1.saturating_sub(1));
                dirty = true;
            }
            Event::Paste(text) => {
                app.paste(&text);
                dirty = true;
            }
            _ => {}
        }
    }
    Ok(())
}
