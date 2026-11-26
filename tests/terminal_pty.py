"""Drive the actual binary through a controlling PTY and compare shell settings."""
import fcntl
import os
import pty
import select
import shutil
import signal
import struct
import subprocess
import sys
import termios
import time
import tempfile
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
        if mode == "lsp_fault":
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
