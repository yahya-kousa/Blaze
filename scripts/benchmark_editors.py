#!/usr/bin/env python3
"""Measure local and simulated-WAN editor interaction through a Linux PTY."""
import argparse
import errno
import fcntl
import math
import os
from pathlib import Path
import platform
import pty
import pwd
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from ssh_loopback import Server

READY = b"BENCHMARK_READY"
TEXT = READY + b"\n" + b"a plain text line for testing\n" * 200
KEY = b"Z"
QUIET = .02
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")


class Terminal:
    def __init__(self, argv, env):
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))

        def acquire():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.started = time.perf_counter_ns()
        try:
            self.process = subprocess.Popen(
                argv, stdin=slave, stdout=slave, stderr=slave, env=env, preexec_fn=acquire
            )
        except BaseException:
            os.close(self.master)
            raise
        finally:
            os.close(slave)

    def read(self, timeout):
        if not select.select([self.master], [], [], timeout)[0]:
            return None
        try:
            return os.read(self.master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                return b""
            raise

    def wait(self, marker):
        output = bytearray()
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            part = self.read(max(0, deadline - time.monotonic()))
            arrived = time.perf_counter_ns()
            if not part:
                break
            output.extend(part)
            if marker in ANSI.sub(b"", output):
                return arrived, len(output)
        raise RuntimeError(f"missing {marker!r} from terminal: {output[-500:]!r}")

    def drain(self):
        count = 0
        while part := self.read(QUIET):
            count += len(part)
        return count

    def send(self, data):
        os.write(self.master, data)

    def close(self):
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait(timeout=5)
        os.close(self.master)


def percentile(samples, p):
    return sorted(samples)[max(0, math.ceil(p * len(samples)) - 1)]


def options(name, directory):
    if name == "nano":
        return ["--ignorercfiles"]
    if name == "micro":
        config = directory / "micro"
        config.mkdir(exist_ok=True)
        return ["-config-dir", str(config)]
    if name == "nvim":
        return ["-u", "NONE", "-i", "NONE", "-n"]
    return []


def isolated_paths(directory):
    return {
        "XDG_CONFIG_HOME": str(directory / "config-home"),
        "XDG_DATA_HOME": str(directory / "data-home"),
        "XDG_STATE_HOME": str(directory / "state-home"),
        "XDG_CACHE_HOME": str(directory / "cache-home"),
        "NVIM_LOG_FILE": str(directory / "nvim.log"),
    }


def remote_run(name, binary, blaze, path, directory):
    ssh = shutil.which("ssh")
    if ssh is None:
        raise RuntimeError("OpenSSH client is required for --ssh")
    user = pwd.getpwuid(os.getuid()).pw_name
    for key in ("host", "identity"):
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", directory / key], check=True)
    command = None
    if name != "blaze":
        paths = [f"{key}={value}" for key, value in isolated_paths(directory).items()]
        command = ["env", *paths, binary, *options(name, directory), str(path)]
    server = Server(directory, blaze, delay=.075, terminal_command=command)
    host = f"[127.0.0.1]:{server.port}"
    (directory / "known_hosts").write_text(f"{host} {(directory / 'host.pub').read_text()}")
    if name == "blaze":
        (directory / "config").write_text(
            f"Host 127.0.0.1\n  IdentityFile {directory / 'identity'}\n"
        )
        return server, [binary, f"ssh://{user}@127.0.0.1:{server.port}{path}"]
    return server, [
        ssh, "-tt", "-F", "/dev/null", "-p", str(server.port),
        "-i", str(directory / "identity"), "-o", "IdentitiesOnly=yes",
        "-o", "StrictHostKeyChecking=yes", "-o", f"UserKnownHostsFile={directory / 'known_hosts'}",
        f"{user}@127.0.0.1",
    ]


def sample(name, binary, blaze, path, directory, keys, remote=False):
    path.write_bytes(TEXT)
    env = dict(os.environ, TERM="xterm-256color", LC_ALL="C.UTF-8",
               BLAZE_SSH_DIR=str(directory), **isolated_paths(directory))
    if remote:
        env.pop("SSH_AUTH_SOCK", None)
        server, argv = remote_run(name, binary, blaze, path, directory)
    else:
        server, argv = None, [binary, *options(name, directory), str(path)]
    terminal = None
    try:
        terminal = Terminal(argv, env)
        ready, _ = terminal.wait(READY)
        terminal.drain()
        startup = (ready - terminal.started) / 1e6
        rss = None
        if not remote:
            status = Path(f"/proc/{terminal.process.pid}/status").read_text()
            rss = int(next(line for line in status.splitlines() if line.startswith("VmRSS:")).split()[1]) / 1024
        if name == "nvim":
            terminal.send(b"A")
        else:
            terminal.send(b"\x1b[F")
        terminal.drain()
        timings, sizes = [], []
        for i in range(keys):
            start = time.perf_counter_ns()
            terminal.send(KEY)
            arrived, count = terminal.wait(KEY)
            timings.append((arrived - start) / 1e3)
            sizes.append(count + terminal.drain())
            if i < keys - 1:
                terminal.send(b"\x7f")
                if remote and name != "blaze":
                    time.sleep(.2)
                terminal.drain()
        save = {"blaze": b"\x13", "nano": b"\x0f\r", "micro": b"\x13", "nvim": b"\x1b:w\r"}
        terminal.send(save[name])
        deadline = time.monotonic() + 8
        expected = TEXT.replace(READY, READY + KEY, 1)
        while path.read_bytes() != expected and time.monotonic() < deadline:
            terminal.drain()
        if path.read_bytes() != expected:
            raise RuntimeError(f"{name} did not persist the expected single-character edit")
        return startup, rss, timings, sizes
    finally:
        if terminal:
            terminal.close()
        if server:
            server.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--blaze", type=Path, default=Path("target/release/blaze"))
    parser.add_argument("--runs", type=int, default=8, help="fresh processes per editor")
    parser.add_argument("--keys", type=int, default=25, help="measured keys per process")
    parser.add_argument("--ssh", action="store_true", help="also benchmark editing over 150 ms simulated RTT")
    args = parser.parse_args()
    if min(args.runs, args.keys) < 1:
        parser.error("--runs and --keys must be positive")
    blaze = str(args.blaze.resolve(strict=True))
    editors = {"blaze": blaze, **{name: shutil.which(name) for name in ("nano", "micro", "nvim")}}
    print(f"{platform.system()} {platform.machine()}, 80x24 PTY, {args.runs} launches × {args.keys} keys")
    print("| Editor | First paint p50 (ms) | Key p50 (µs) | Key p99 (µs) | PTY bytes/key (mean) | RSS p50 (MiB) |")
    print("|---|---:|---:|---:|---:|---:|")
    for name, binary in editors.items():
        if binary is None:
            print(f"| {name} (unavailable) | — | — | — | — | — |")
            continue
        startup, memory, keys, sizes = [], [], [], []
        for _ in range(args.runs):
            with tempfile.TemporaryDirectory(prefix="blaze-bench-") as tmp:
                directory = Path(tmp)
                start, rss, times, counts = sample(name, binary, blaze, directory / "bench.txt", directory, args.keys)
            startup.append(start)
            memory.append(rss)
            keys.extend(times)
            sizes.extend(counts)
        print(f"| {name} | {percentile(startup,.5):.2f} | {percentile(keys,.5):.1f} | "
              f"{percentile(keys,.99):.1f} | {sum(sizes)/len(sizes):.1f} | {percentile(memory,.5):.1f} |")
    if args.ssh:
        print("\n| Editor over 150 ms RTT | Key p50 (ms) | Key p99 (ms) |")
        print("|---|---:|---:|")
        for name, binary in editors.items():
            if binary is None:
                print(f"| {name} (unavailable) | — | — |")
                continue
            with tempfile.TemporaryDirectory(prefix="blaze-bench-") as tmp:
                directory = Path(tmp)
                _, _, keys, _ = sample(name, binary, blaze, directory / "bench.txt", directory, args.keys, remote=True)
                if name == "blaze":
                    assert (directory / "saves").read_text().splitlines() == ["delta"]
                    frame = int((directory / "save_sizes").read_text().splitlines()[-1])
                    # Frame prefix, enum tags, path and buffer lengths, hash, force.
                    full = 61 + len(os.fsencode(directory / "bench.txt")) + len(TEXT) + 1
            print(f"| {name} | {percentile(keys,.5)/1000:.3f} | {percentile(keys,.99)/1000:.3f} |")
        print(f"\nBlaze sent a {frame:,}-byte delta request. The equivalent full snapshot request "
              f"would encode to {full:,} bytes ({100 * (1 - frame/full):.1f}% reduction).")


if __name__ == "__main__":
    main()
