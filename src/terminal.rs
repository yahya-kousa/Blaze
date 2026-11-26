use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::{
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
};
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let mut output = io::stdout().lock();
        let _ = output.write_all(b"\x1b[?2026l\x1b[<1u\x1b[0m\x1b[?2004l\x1b[?25h\x1b[?1049l");
        let _ = output.flush();
        let _ = disable_raw_mode();
    }
}
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        previous(info);
    }));
}
pub struct TerminalGuard(());
impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        let guard = Self(());
        let mut out = io::stdout().lock();
        // Supporting terminals distinguish Ctrl+Shift+E from Ctrl+E.
        out.write_all(b"\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[>1u")?;
        out.flush()?;
        Ok(guard)
    }
}
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore();
    }
}
