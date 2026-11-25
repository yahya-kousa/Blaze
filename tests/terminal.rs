#![cfg(unix)]
use std::process::Command;

#[test]
#[ignore = "child process for the terminal recovery test"]
fn panic_fixture() {
    blaze::terminal::install_panic_hook();
    let _guard = blaze::terminal::TerminalGuard::enter().unwrap();
    panic!("deliberate terminal recovery test");
}

#[test]
fn terminal_recovers_on_quit_signal_and_panic() {
    let status = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/terminal_pty.py"
        ))
        .arg(env!("CARGO_BIN_EXE_blaze"))
        .arg(std::env::current_exe().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
}
