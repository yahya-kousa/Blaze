"""Drive the actual binary through a controlling PTY and compare shell settings."""
import fcntl
import os
import pty
import select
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


def check(mode, path=None):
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
                             preexec_fn=acquire_terminal)
    try:
        if mode == "latency":
            read_until(master, b"aaaaaaaa", complete_frame=True)
            os.write(master, b"\x1b[F")  # End
            read_until(master, b"5242880", complete_frame=True)
            samples = []
            for i in range(300):
                start = time.perf_counter_ns()
                os.write(master, b"x" if i % 2 else b"y")
                read_until(master, b"\x1b[?2026l")
                samples.append((time.perf_counter_ns() - start) / 1000)
            samples.sort()
            print(f"50 MiB line, key to completed PTY frame: p50 {samples[149]:.1f} µs, p99 {samples[296]:.1f} µs")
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
