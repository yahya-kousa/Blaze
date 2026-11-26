"""Drive the actual binary through a controlling PTY and compare shell settings."""
import fcntl
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import termios
import time
import tempfile
import unicodedata
from pathlib import Path


def resize(slave, rows, columns):
    size = struct.pack("HHHH", rows, columns, 0, 0)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, size)


def read_until(master, marker, complete_frame=False):
    data = bytearray()
    deadline = time.monotonic() + 5
    while marker not in data or (complete_frame and b"\x1b[?2026l" not in data[data.find(marker):]):
        left = deadline - time.monotonic()
        assert left > 0 and select.select([master], [], [], left)[0], (marker, data[-120:])
        data.extend(os.read(master, 65536))
    return data


class TerminalGrid:
    """Reassemble screen text when ANSI diffs split an assertion's marker."""
    ansi = re.compile(r"\x1b\[([?0-9;]*)([A-Za-z])|([^\x1b]+)")
    frame_end = b"\x1b[?2026l"

    def __init__(self, master):
        self.master = master
        self.pending = bytearray()
        self.grid = [[" "] * 80 for _ in range(24)]

    def wait(self, marker):
        deadline = time.monotonic() + 5
        while True:
            while self.frame_end not in self.pending:
                left = deadline - time.monotonic()
                assert left > 0 and select.select([self.master], [], [], left)[0], (
                    marker, "".join(self.grid[-1])
                )
                self.pending.extend(os.read(self.master, 65536))
            end = self.pending.index(self.frame_end) + len(self.frame_end)
            frame = self.pending[:end].decode(errors="replace")
            del self.pending[:end]
            x = y = 0
            for params, op, text in self.ansi.findall(frame):
                if op == "H":
                    row, col = map(int, params.split(";"))
                    x, y = col - 1, row - 1
                elif text:
                    for ch in text:
                        if 0 <= x < 80 and 0 <= y < 24:
                            self.grid[y][x] = ch
                        x += 2 if unicodedata.east_asian_width(ch) in "WF" else 1
            if any(marker in "".join(row) for row in self.grid):
                return


def wait_for_file(path):
    deadline = time.monotonic() + 5
    while not path.exists():
        assert time.monotonic() < deadline, path
        time.sleep(.01)


def check(mode, path=None, env=None):
    master, slave = pty.openpty()
    initial = termios.tcgetattr(slave)
    resize(slave, 24, 80)

    def acquire_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    args = [sys.argv[1]] if mode != "panic" else [
        sys.argv[2], "--ignored", "--exact", "panic_fixture", "--nocapture"
    ]
    if path is not None:
        args.append(str(path))
    child = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave,
                             preexec_fn=acquire_terminal, env=env)
    try:
        if mode == "workspace":
            read_until(master, b"three", complete_frame=True)
            os.write(master, b"\x1b[1;5C\x1b[1;5CX\x1b[1;5DY\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text() == "one two YXthree"
            os.write(master, b"\x1b[F\x1b[127;5u\x13")  # Ctrl+Backspace via CSI u
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text() == "one two "
            os.write(master, b"\x1a\x08\x13")  # Undo and repeat with legacy Ctrl+Backspace
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text() == "one two "
            os.write(master, b"\x01CLEARED\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text() == "CLEARED"
            project = path.parent / "project"
            os.write(master, b"\x14PROJ")
            read_until(master, b"project/", complete_frame=True)
            os.write(master, b"\t")
            read_until(master, b"nested/", complete_frame=True)
            os.write(master, b"\r")
            read_until(master, b"Esc editor", complete_frame=True)
            os.write(master, b"\r")
            read_until(master, b"entry.txt", complete_frame=True)
            os.write(master, b"\r")
            read_until(master, b"XYZJKLMN", complete_frame=True)
            os.write(master, b"\x1b[101;6u")  # Ctrl+Shift+E with keyboard enhancement
            read_until(master, b"XYZJKLMN", complete_frame=True)
            os.write(master, b"\x1bOQ")  # F2 reopens the sidebar
            read_until(master, b"entry.txt", complete_frame=True)
            os.write(master, b"\x05")
            read_until(master, b"BLAZE", complete_frame=True)
            os.write(master, b"\x05")
            read_until(master, b"Esc editor", complete_frame=True)
            os.write(master, b"\x05Z\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert (project / "nested" / "entry.txt").read_text() == "ZXYZJKLMN"
            os.write(master, b"\x11")
        elif mode == "tabs":
            second = path.with_name("Second.txt")
            third = path.with_name("Third.txt")
            read_until(master, b"ALPHA_BUFFER", complete_frame=True)
            os.write(master, b"x\x14seCO")
            read_until(master, b"Second.txt", complete_frame=True)
            os.write(master, b"\t\r")
            read_until(master, b"BRAVO_BUFFER", complete_frame=True)
            os.write(master, b"y\x1b[49;5u")  # Ctrl+1 via the enhanced keyboard protocol
            read_until(master, b"xALPHA", complete_frame=True)
            os.write(master, b"\x1b2")  # Alt+2 via the legacy Escape prefix
            read_until(master, b"yBRAVO", complete_frame=True)
            os.write(master, b"\x1b[49;3u")  # Alt+1 via the enhanced keyboard protocol
            read_until(master, b"xALPHA", complete_frame=True)
            os.write(master, b"Z\x1a\x17")  # Undo in this tab, then Ctrl+W
            read_until(master, b"Close tab with unsaved changes?", complete_frame=True)
            os.write(master, b"c\x1b[50;5u\x17")
            read_until(master, b"Close tab with unsaved changes?", complete_frame=True)
            os.write(master, b"s")
            read_until(master, b"xALPHA", complete_frame=True)
            assert path.read_text() == "ALPHA_BUFFER"
            assert second.read_text() == "yBRAVO_BUFFER"
            os.write(master, b"\x14thi")
            read_until(master, b"Third.txt", complete_frame=True)
            os.write(master, b"\t\r")
            read_until(master, b"CHARLIE_BUFFER", complete_frame=True)
            os.write(master, b"t\x11")
            read_until(master, b"Unsaved changes:", complete_frame=True)
            os.write(master, b"s")
        elif mode == "project_picker":
            read_until(master, b"ROOT_BUFFER", complete_frame=True)
            os.write(master, b"\x10scrpaint")
            read_until(master, b"src/ScreenPainter.txt", complete_frame=True)
            os.write(master, b"\r")
            read_until(master, b"PAINTER_BUFFER", complete_frame=True)
            os.write(master, b"\x1b[102;6uTOKEN\r")  # Ctrl+Shift+F, query, Enter
            read_until(master, b"src/feature.txt:2:4", complete_frame=True)
            os.write(master, b"\r")
            read_until(master, b"DESTINATION", complete_frame=True)
            os.write(master, b"!\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert (path.parent / "src" / "feature.txt").read_text() == "DESTINATION\nπ  !TOKEN trailer\n"
            os.write(master, b"\x11")
        elif mode == "clipboard":
            read_until(master, b"three", complete_frame=True)
            os.write(master, b"\x1b[1;6C\x1b[1;6C\x03\x1b[F|\x16\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text() == "one two three|one two "
            os.write(master, b"\x1b[H\x1b[1;5C\x1b[1;5C\x1b[1;6D\x03\x1b[F\x03\x16\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text() == "one two three|one two two "
            os.write(master, b"\x11")
        elif mode == "system_clipboard":
            read_until(master, b"three", complete_frame=True)
            os.write(master, b"\x1b[1;6C\x03\x1b[F\x16\x13")
            read_until(master, b"Saved", complete_frame=True)
            clipboard = path.parent / "clipboard"
            assert clipboard.read_text() == "one "
            assert path.read_text() == "one two threeone "
            clipboard.write_text("external\n")
            os.write(master, b"\x01\x16\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text() == "external\n"
            os.write(master, b"\x11")
        elif mode == "lsp_missing":
            screen = TerminalGrid(master)
            screen.wait("offline")
            os.write(master, b"\x1b[24~")
            screen.wait("rust-analyzer not found on PATH")
            os.write(master, b"\x11")
        elif mode == "lsp_features":
            screen = TerminalGrid(master)
            screen.wait("1 diagnostic")
            os.write(master, b"\x1b[19~")  # F8
            screen.wait("fixture warning")
            os.write(master, b"\r\x1bOP")  # Jump to the diagnostic, then F1
            screen.wait("Hover documentation")
            os.write(master, b"\x1b")
            screen.wait("BLAZE")
            os.write(master, b"\x1b[21~")  # F10
            screen.wait("Formatted")
            os.write(master, b"\x1a\x13")  # Formatting is one undo step
            screen.wait("Saved")
            assert path.read_text() == "fn   main() { }\n"
            os.write(master, b"\x19")
            screen.wait("fn main() {}")
            os.write(master, b"\x13")
            screen.wait("Saved")
            assert path.read_text() == "fn main() {}\n"
            os.write(master, b"\x1b[24~")  # F12
            screen.wait("DEFINITION_BUFFER")
            os.write(master, b"!\x13")
            screen.wait("Saved")
            assert path.with_name("target file.rs").read_text() == "DEFINITION_BUFFER\n🔥 !symbol\n"
            os.write(master, b"\x11")
        elif mode == "lsp_fault":
            read_until(master, b"rust-analyzer", complete_frame=True)
            os.write(master, b"\x072\r\x1b[Fm")
            wait_for_file(path.parent / "pending")
            os.write(master, b"o")
            read_until(master, b"\x1b[?2026l")
            (path.parent / "release").touch()
            result = read_until(master, b"moreCurrent", complete_frame=True)
            assert b"staleCandidate" not in result
            os.write(master, b"\t")
            os.kill(int((path.parent / "pid").read_text()), signal.SIGKILL)
            os.write(master, b" al")
            result = read_until(master, b"\x1b[0;38;5;255;48;5;24m", complete_frame=True)
            assert b"alphabet" in result
            os.write(master, b"\t\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text().endswith("moreCurrent alphabet")
            os.write(master, b"\x11")
        elif mode == "large":
            read_until(master, b"first", complete_frame=True)
            start = time.perf_counter_ns()
            os.write(master, b"\x075000000\r")
            read_until(master, b"TARGET-LINE-FIVE-MILLION", complete_frame=True)
            jump = (time.perf_counter_ns() - start) / 1000
            status = Path(f"/proc/{child.pid}/status")
            peak = next((line for line in status.read_text().splitlines() if line.startswith("VmHWM:")), "") if status.exists() else ""
            print(f"{path.stat().st_size / 2**20:.0f} MiB, jump to line 5,000,000: {jump:.1f} µs, {peak.strip()}")
            os.write(master, b"\x11")
        elif mode in ("completion", "clangd"):
            read_until(master, b"alp" if mode == "completion" else b"Record", complete_frame=True)
            os.write(master, b"\x072\r\x1b[F" + (b"p" if mode == "completion" else b"\x00"))
            suggestion = b"alphabet" if mode == "completion" else b"member"
            received = read_until(master, b"\x1b[0;38;5;255;48;5;24m", complete_frame=True)
            assert suggestion in received
            if mode == "completion":
                os.write(master, b"h")
                received = read_until(master, b"\x1b[0;38;5;255;48;5;24m", complete_frame=True)
                assert suggestion in received
            os.write(master, b"\t\x13")
            read_until(master, b"Saved", complete_frame=True)
            assert path.read_text().endswith(suggestion.decode())
            os.write(master, b"\x11")
        elif mode == "latency":
            read_until(master, b"aaaaaaaa", complete_frame=True)
            os.write(master, b"\x1b[F")  # End
            column = str(path.stat().st_size + 1).encode()
            read_until(master, column[1:-1], complete_frame=True)
            samples = []
            for i in range(300):
                start = time.perf_counter_ns()
                os.write(master, b"x" if i % 2 else b"y")
                read_until(master, b"\x1b[?2026l")
                samples.append((time.perf_counter_ns() - start) / 1000)
            samples.sort()
            print(f"{path.stat().st_size / 2**20:.0f} MiB line, key to completed PTY frame: p50 {samples[149]:.1f} µs, p99 {samples[296]:.1f} µs")
            os.write(master, b"\x11d")
        elif mode == "edit":
            read_until(master, b"first")
            os.write(master, b"\x072\r")  # Go to line 2
            os.write(master, b"X\x1a\x19\x13")  # Insert, undo, redo, save
            read_until(master, b"Saved")
            assert path.read_bytes() == b"first line\nXsecond line"
            os.write(master, b"\x06X")  # Incremental find
            read_until(master, b"\x1b[0;7mX")
            os.write(master, b"\x1b")
            read_until(master, b"\x1b[?2026l")
            os.write(master, b"new")
            path.write_bytes(b"external")
            os.write(master, b"\x13")
            read_until(master, b"[O]verwrite")
            assert path.read_bytes() == b"external"
            os.write(master, b"o")
            read_until(master, b"Saved")
            assert path.read_bytes() == b"first line\nnewsecond line"
            os.write(master, b"\x11")
        elif mode == "binary":
            read_until(master, b"READ-ONLY")
            os.write(master, b"abc\x13\x11")
        elif mode != "panic":
            assert b"BLAZE" in read_until(master, b"\x1b[?2026l")
            assert not termios.tcgetattr(slave)[3] & termios.ICANON
            for rows, columns in [(2, 3), (31, 97), (12, 42)]:
                resize(slave, rows, columns)
                read_until(master, b"\x1b[?2026l")
            if mode == "quit":
                os.write(master, b"\x11")
            else:
                child.send_signal(signal.SIGTERM)
        data = read_until(master, b"\x1b[?1049l")
        assert b"\x1b[?2004l\x1b[?25h" in data
        assert (child.wait(timeout=5) != 0) == (mode == "panic")
        if mode == "tabs":
            assert path.read_text() == "xALPHA_BUFFER"
            assert third.read_text() == "tCHARLIE_BUFFER"
        assert termios.tcgetattr(slave) == initial
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
        os.close(master)
        os.close(slave)


if sys.argv[-1] == "--stress":
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "large.txt"
        row = (b"a" * 63) + b"\n"
        with path.open("wb") as f:
            f.write(b"first row\n")
            for _ in range(499):
                f.write(row * 10000)
            f.write(row * 9998 + b"TARGET-LINE-FIVE-MILLION\n")
        check("large", path)
        path = Path(directory) / "minified.json"
        with path.open("wb") as f:
            f.write(b'{"data":"')
            for _ in range(100):
                f.write(b"a" * 1024 * 1024)
            f.write(b'"}')
        check("latency", path)
    sys.exit(0)

if sys.argv[-1] == "--latency":
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "line.txt"
        with path.open("wb") as f:
            for _ in range(50):
                f.write(b"a" * 1024 * 1024)
        check("latency", path)
    sys.exit(0)

for mode in ("quit", "signal", "panic"):
    check(mode)


with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / "edit.txt"
    path.write_bytes(b"first line\nsecond line")
    check("edit", path)
    path.write_bytes(b"raw\xff")
    check("binary", path)
    assert path.read_bytes() == b"raw\xff"


with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / "complete.txt"
    path.write_text("alphabet\nal")
    check("completion", path)
    if shutil.which("clangd"):
        path = Path(directory) / "complete.c"
        path.write_text("struct Record { int member; };\nvoid test(void) { struct Record r; r.")
        check("clangd", path)


with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / "fault.rs"
    path.write_text("fn alphabet() {}\n")
    server = Path(directory) / "rust-analyzer"
    fixture = Path(__file__).with_name("lsp_fault_server.py").resolve()
    server.write_text(f"#!{sys.executable}\n" + fixture.read_text().split("\n", 1)[1])
    server.chmod(0o700)
    env = dict(os.environ, PATH=directory + os.pathsep + os.environ["PATH"],
               BLAZE_LSP_TEST_DIR=directory)
    check("lsp_fault", path, env)


with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / "tools.rs"
    path.write_text("fn   main() { }\n")
    path.with_name("target file.rs").write_text("DEFINITION_BUFFER\n🔥 symbol\n")
    check("lsp_missing", path, dict(os.environ, PATH=directory))
    server = Path(directory) / "rust-analyzer"
    fixture = Path(__file__).with_name("lsp_features_server.py")
    server.write_text(f"#!{sys.executable}\n" + fixture.read_text().split("\n", 1)[1])
    server.chmod(0o700)
    env = dict(os.environ, PATH=directory + os.pathsep + os.environ["PATH"])
    check("lsp_features", path, env)


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    path = root / "movement.txt"
    path.write_text("one two three")
    nested = root / "project" / "nested"
    nested.mkdir(parents=True)
    (nested / "entry.txt").write_text("XYZJKLMN")
    check("workspace", path)


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    path = root / "First.txt"
    path.write_text("ALPHA_BUFFER")
    (root / "Second.txt").write_text("BRAVO_BUFFER")
    (root / "Third.txt").write_text("CHARLIE_BUFFER")
    check("tabs", path)


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    path = root / "workspace.txt"
    path.write_text("ROOT_BUFFER")
    (root / "src").mkdir()
    (root / "src" / "ScreenPainter.txt").write_text("PAINTER_BUFFER")
    (root / "src" / "feature.txt").write_text("DESTINATION\nπ  TOKEN trailer\n")
    check("project_picker", path)


with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / "clipboard.txt"
    path.write_text("one two three")
    env = dict(os.environ, PATH=directory)
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)
    check("clipboard", path, env)

    path.write_text("one two three")
    env.update(WAYLAND_DISPLAY="blaze-test", BLAZE_TEST_CLIPBOARD=str(path.parent / "clipboard"))
    commands = ("pbcopy", "pbpaste") if sys.platform == "darwin" else ("wl-copy", "wl-paste")
    for name, redirect in zip(commands, ('>"$BLAZE_TEST_CLIPBOARD"', '<"$BLAZE_TEST_CLIPBOARD"')):
        helper = path.parent / name
        helper.write_text(f"#!/bin/sh\n/bin/cat {redirect}\n")
        helper.chmod(0o700)
    check("system_clipboard", path, env)
