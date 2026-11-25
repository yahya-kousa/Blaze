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


def resize(slave, rows, columns):
    size = struct.pack("HHHH", rows, columns, 0, 0)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, size)


def read_until(master, marker):
    data = bytearray()
    deadline = time.monotonic() + 5
    while marker not in data:
        left = deadline - time.monotonic()
        assert left > 0 and select.select([master], [], [], left)[0], (marker, data[-120:])
        data.extend(os.read(master, 65536))
    return data


def check(mode):
    master, slave = pty.openpty()
    initial = termios.tcgetattr(slave)
    resize(slave, 24, 80)

    def acquire_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    args = [sys.argv[1]] if mode != "panic" else [
        sys.argv[2], "--ignored", "--exact", "panic_fixture", "--nocapture"
    ]
    child = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave,
                             preexec_fn=acquire_terminal)
    try:
        if mode != "panic":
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


for mode in ("quit", "signal", "panic"):
    check(mode)
