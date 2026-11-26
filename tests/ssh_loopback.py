"""Run with python3 tests/ssh_loopback.py target/debug/blaze (Unix + OpenSSH).

Uses only temporary keys, a private agent and an unprivileged loopback listener.
"""
from collections import deque
import contextlib
import fcntl
import os
from pathlib import Path
import pty
import pwd
import re
import unicodedata
import select
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time


def eventually(predicate, timeout=12):
    deadline = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() > deadline:
            raise AssertionError("timed out waiting for fixture state")
        time.sleep(.02)


def daemon_fixture(binary, directory):
    if (directory / "upload-mode").exists():
        os.execv("/bin/sh", ["sh", "-c", os.environ["SSH_ORIGINAL_COMMAND"]])
    assert "blaze --daemon" in os.environ["SSH_ORIGINAL_COMMAND"]
    sys.stdout.buffer.write(b"I")
    sys.stdout.buffer.flush()
    env = dict(os.environ)
    lsp_bin = directory / "lsp-bin"
    if lsp_bin.is_dir():
        env["PATH"] = str(lsp_bin) + os.pathsep + env["PATH"]
    with subprocess.Popen([binary, "--daemon"], stdin=subprocess.PIPE, env=env) as daemon:
        source = sys.stdin.buffer
        while header := source.read(4):
            data = source.read(int.from_bytes(header, "little"))
            if data[:4] == struct.pack("<I", 2):
                path_size, = struct.unpack_from("<Q", data, 4)
                tag, = struct.unpack_from("<I", data, 12 + path_size + 32 + 1)
                with (directory / "saves").open("a") as log:
                    print("delta" if tag == 0 else "full", file=log)
                with (directory / "save_sizes").open("a") as log:
                    print(len(header) + len(data), file=log)
            daemon.stdin.write(header + data)
            daemon.stdin.flush()
        daemon.stdin.close()


def delayed_copy(source, target, delay):
    """Forward TCP data in order, holding each read for the requested delay."""
    pending = deque()
    eof = False
    try:
        while pending or not eof:
            now = time.monotonic()
            while pending and pending[0][0] <= now:
                target.sendall(pending.popleft()[1])
            if eof:
                if pending:
                    time.sleep(max(0, pending[0][0] - time.monotonic()))
                continue
            wait = max(0, pending[0][0] - time.monotonic()) if pending else 1
            if select.select([source], [], [], wait)[0]:
                data = source.recv(65536)
                if data:
                    pending.append((time.monotonic() + delay, data))
                else:
                    eof = True
        target.shutdown(socket.SHUT_WR)
    except (OSError, ValueError):
        pass


class Server:
    """One inetd-mode sshd per accepted socket, allowing an actual TCP drop."""
    def __init__(self, directory, binary, delay=0, terminal_command=None):
        self.listener = socket.socket()
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen()
        self.port = self.listener.getsockname()[1]
        self.active = True
        self.stopped = threading.Event()
        self.connections = []
        self.relays = []
        self.delay = delay
        self.children = []
        self.directory = directory
        force = shlex.join([sys.executable, str(Path(__file__).resolve()), "--fixture",
                            str(binary), str(directory)])
        if terminal_command is not None:
            force = shlex.join(terminal_command)
        permit_tty = "yes" if terminal_command is not None else "no"
        config = directory / "sshd_config"
        config.write_text(f"""HostKey {directory}/host
AuthorizedKeysFile {directory}/identity.pub
AllowUsers {pwd.getpwuid(os.getuid()).pw_name}
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
DisableForwarding yes
PermitTTY {permit_tty}
ForceCommand {force}
""")
        self.cmd = [shutil.which("sshd"), "-i", "-e", "-f", str(config)]
        self.thread = threading.Thread(target=self.serve)
        self.thread.start()

    def serve(self):
        self.listener.settimeout(.1)
        while not self.stopped.is_set():
            try:
                conn, _ = self.listener.accept()
            except TimeoutError:
                continue
            if not self.active:
                conn.close()
                continue
            endpoint = conn
            if self.delay:
                with socket.socket() as gateway:
                    gateway.bind(("127.0.0.1", 0))
                    gateway.listen()
                    relay = socket.create_connection(gateway.getsockname())
                    endpoint, _ = gateway.accept()
                self.connections.append(relay)
                for source, target in [(conn, relay), (relay, conn)]:
                    thread = threading.Thread(target=delayed_copy, args=(source, target, self.delay))
                    self.relays.append(thread)
                    thread.start()
            with (self.directory / "sshd.log").open("ab") as log:
                proc = subprocess.Popen(self.cmd, stdin=endpoint, stdout=endpoint, stderr=log)
            if endpoint is not conn:
                endpoint.close()
            self.children.append(proc)
            self.connections.append(conn)

    def drop(self):
        self.active = False
        for conn in self.connections:
            with contextlib.suppress(OSError):
                conn.shutdown(socket.SHUT_RDWR)
            conn.close()
        self.connections.clear()
        for relay in self.relays:
            relay.join(timeout=5)
        self.relays.clear()

    def close(self):
        self.stopped.set()
        self.thread.join()
        self.drop()
        self.listener.close()
        for child in self.children:
            child.terminate()
            child.wait(timeout=5)


@contextlib.contextmanager
def editor(binary, uri, env):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 180, 0, 0))

    def acquire():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    process = subprocess.Popen([binary, uri], stdin=slave, stdout=slave, stderr=slave,
                               env=env, preexec_fn=acquire)

    grid = [[" "] * 180 for _ in range(24)]
    pending = bytearray()
    frame_end = b"\x1b[?2026l"
    ansi = re.compile(r"\x1b\[([?0-9;]*)([A-Za-z])|([^\x1b]+)")

    def wait(marker, popup=False, prefix=False):
        deadline = time.monotonic() + 90
        while True:
            if frame_end not in pending:
                left = deadline - time.monotonic()
                assert left > 0 and select.select([master], [], [], left)[0], (marker, "".join(grid[-1]))
                pending.extend(os.read(master, 65536))
                if marker == b"HOST KEY CHANGED" and marker in pending:
                    return
                continue
            end = pending.index(frame_end) + len(frame_end)
            frame = pending[:end].decode(errors="replace")
            del pending[:end]
            x = y = 0
            for params, op, text in ansi.findall(frame):
                if op == "H":
                    row, col = map(int, params.split(";"))
                    x, y = col - 1, row - 1
                elif text:
                    for ch in text:
                        if 0 <= x < 180 and 0 <= y < 24:
                            grid[y][x] = ch
                        x += 2 if unicodedata.east_asian_width(ch) in "WF" else 1
            if popup and "\x1b[0;38;5;255;48;5;24m" not in frame:
                continue
            text = marker.decode()
            if any("".join(row).startswith(text) if prefix else text in "".join(row) for row in grid):
                return

    try:
        yield process, wait, lambda data: os.write(master, data)
    finally:
        if process.poll() is None:
            process.kill()
        process.wait(timeout=5)
        os.close(slave)
        os.close(master)


def check(directory, binary, latency=False):
    for name in ("host", "identity", "alternate"):
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", directory / name], check=True)
    agent_path = directory / "sock"
    agent = subprocess.Popen(["ssh-agent", "-D", "-a", agent_path], stdout=subprocess.DEVNULL)
    server = Server(directory, binary, delay=.075 if latency else 0)
    env = dict(os.environ, BLAZE_SSH_DIR=str(directory), SSH_AUTH_SOCK=str(agent_path))
    remote = directory / "remote.txt"
    copy = directory / "recovery.txt"
    remote.write_text("original")
    uri = f"ssh://testhost{remote}"
    cfg = directory / "config"
    cfg.write_text(f"Host testhost\n  HostName 127.0.0.1\n  Port {server.port}\n  User {pwd.getpwuid(os.getuid()).pw_name}\n")
    try:
        eventually(agent_path.exists)
        subprocess.run(["ssh-add", directory / "identity"], env=env, check=True, capture_output=True)
        if latency:
            with editor(binary, uri, env) as (p, wait, send):
                wait(b"SHA256:"); send(b"y"); wait(b"original")
                samples = []
                for _ in range(100):
                    start = time.perf_counter_ns()
                    send(b"X")
                    wait(b"1 Xoriginal", prefix=True)
                    samples.append((time.perf_counter_ns() - start) / 1000)
                    send(b"\x7f")
                    wait(b"1 original", prefix=True)
                send(b"X")
                wait(b"1 Xoriginal", prefix=True)
                started = time.perf_counter_ns()
                send(b"\x13"); wait(b"Saved")
                save_ms = (time.perf_counter_ns() - started) / 1_000_000
                samples.sort()
                print(f"150 ms simulated RTT, key to PTY: p50 {samples[49]:.1f} µs, p99 {samples[98]:.1f} µs, save {save_ms:.1f} ms")
                assert remote.read_text() == "Xoriginal"
                send(b"\x11"); assert p.wait(timeout=5) == 0
            return
        with editor(binary, uri, env) as (p, wait, send):
            wait(b"SHA256:"); send(b"n"); assert p.wait(timeout=5) != 0
        assert not (directory / "known_hosts").exists()
        with editor(binary, uri, env) as (p, wait, send):
            wait(b"SHA256:"); send(b"y"); wait(b"original")
            send(b"X\x13")
            eventually(lambda: remote.read_text() == "Xoriginal")
            remote.write_text("external")
            send(b"Y\x13"); wait(b"[O]verwrite")
            assert remote.read_text() == "external"
            send(b"o"); eventually(lambda: remote.read_text() == "XYoriginal")
            server.drop(); wait(b"reconnecting")
            send(b"Z\x12"); wait(b"Local copy path")
            send(os.fsencode(copy) + b"\r")
            eventually(lambda: copy.exists() and copy.read_text() == "XYZoriginal")
            server.active = True
            wait(b"127.0.0.1")
            send(b"\x13"); eventually(lambda: remote.read_text() == "XYZoriginal")
            assert (directory / "saves").read_text().splitlines() == ["delta", "delta", "full", "full"]
            send(b"\x11"); assert p.wait(timeout=5) == 0
        # No agent. Resolve the configured IdentityFile and reuse the trusted key.
        env.pop("SSH_AUTH_SOCK")
        with cfg.open("a") as f:
            print(f"  IdentityFile {directory}/identity", file=f)
        with editor(binary, uri, env) as (p, wait, send):
            wait(b"XYZoriginal"); send(b"\x11"); assert p.wait(timeout=5) == 0
        # Connect from an existing local buffer, then return to a local path.
        local = directory / "local.txt"
        local.write_text("LOCALWORK")
        with editor(binary, str(local), env) as (p, wait, send):
            wait(b"LOCALWORK")
            send(b"X\x0b" + os.fsencode(f"testhost{remote}") + b"\r")
            wait(b"Switch with unsaved changes")
            send(b"s")
            wait(b"XYZoriginal")
            assert local.read_text() == "XLOCALWORK"
            send(b"\x14" + os.fsencode(f"file://{local.parent}/loc"))
            wait(b"local.txt")
            send(b"\t\r")
            wait(b"XLOCALWORK")
            send(b"\x11"); assert p.wait(timeout=5) == 0
        # Start in a directory, open a file, and navigate back to the browser.
        browse = directory / "browse"
        browse.mkdir()
        (browse / "child").mkdir()
        (browse / "child" / "item.txt").write_text("inside")
        (browse / "child" / "other file.txt").write_text("REMOTE PATH WITH SPACES")
        (browse / "child" / "unopened.txt").write_text("existing")
        with editor(binary, f"ssh://testhost{browse}", env) as (p, wait, send):
            wait(b"child/")
            send(b"\x14CHI\t")
            wait(b"other file.txt")
            send(b"\x1b[B\t\r")
            wait(b"REMOTE PATH WITH SPACES")
            send(b"\x14child/IT\t\r")
            wait(b"inside"); send(b"Z\x13")
            eventually(lambda: (browse / "child" / "item.txt").read_text() == "Zinside")
            wait(b"Saved")
            send(b"\x1b[49;5u")
            wait(b"REMOTE PATH WITH SPACES")
            server.drop(); wait(b"reconnecting")
            send(b"U")
            server.active = True
            wait(b"127.0.0.1")
            send(b"\x13")
            eventually(lambda: (browse / "child" / "other file.txt").read_text() == "UREMOTE PATH WITH SPACES")
            assert (browse / "child" / "item.txt").read_text() == "Zinside"
            wait(b"Saved")
            send(b"\x1b[50;5u")
            wait(b"Zinside")
            send(b"\x0f"); wait(b"n new")
            send(b"nitem.txt\r"); wait(b"File already open")
            send(b"nunopened.txt\r"); wait(b"File already exists")
            send(b"nnew.txt\r"); wait(b"BLAZE] new.txt")
            created = browse / "child" / "new.txt"
            assert not created.exists()
            send(b"new contents\x13")
            eventually(lambda: created.exists() and created.read_text() == "new contents")
            send(b"\x0f"); wait(b"n new")
            send(b"\x11"); assert p.wait(timeout=5) == 0
        with editor(binary, f"ssh://testhost{browse}", env) as (p, wait, send):
            wait(b"child/")
            send(b"\x10othf")
            wait(b"child/other file.txt")
            send(b"\r")
            wait(b"UREMOTE PATH WITH SPACES")
            send(b"\x1bOSZinside\r")  # F4, query, Enter
            wait(b"child/item.txt:1:1")
            send(b"\r")
            wait(b"BLAZE] item.txt")
            send(b"!\x13")
            eventually(lambda: (browse / "child" / "item.txt").read_text() == "!Zinside")
            send(b"\x11"); assert p.wait(timeout=5) == 0
        if shutil.which("clangd"):
            source = browse / "complete.c"
            source.write_text("struct Record { int member; };\nvoid test(void) { struct Record r; r.")
            with editor(binary, f"ssh://testhost{source}", env) as (p, wait, send):
                wait(b"LSP: clangd")
                send(b"\x072\r\x1b[Fm")
                wait(b"member", popup=True)
                send(b"\t\x13")
                eventually(lambda: source.read_text().endswith("r.member"))
                send(b"\x11"); assert p.wait(timeout=5) == 0
        lsp_bin = directory / "lsp-bin"
        lsp_bin.mkdir()
        mock = lsp_bin / "rust-analyzer"
        fixture = Path(__file__).with_name("lsp_features_server.py")
        mock.write_text(f"#!{sys.executable}\n" + fixture.read_text().split("\n", 1)[1])
        mock.chmod(0o700)
        source = browse / "tools.rs"
        source.write_text("fn   main() { }\n")
        target = browse / "target file.rs"
        target.write_text("DEFINITION_BUFFER\n🔥 symbol\n")
        with editor(binary, f"ssh://testhost{source}", env) as (p, wait, send):
            wait(b"1 diagnostic")
            send(b"\x1b[19~"); wait(b"fixture warning")
            send(b"\r\x1bOP"); wait(b"Hover documentation")
            send(b"\x1b"); wait(b"BLAZE] tools.rs")
            send(b"\x1b[21~"); wait(b"Formatted")
            send(b"\x13")
            eventually(lambda: source.read_text() == "fn main() {}\n")
            wait(b"Saved")
            send(b"\x1b[24~"); wait(b"DEFINITION_BUFFER")
            send(b"!\x13")
            eventually(lambda: target.read_text() == "DEFINITION_BUFFER\n🔥 !symbol\n")
            send(b"\x11"); assert p.wait(timeout=5) == 0
        # Exercise automatic upload with an isolated command search path.
        (directory / "upload-mode").touch()
        with editor(binary, uri, env) as (p, wait, send):
            wait(b"XYZoriginal"); send(b"\x11"); assert p.wait(timeout=5) == 0
        (directory / "upload-mode").unlink()
        trust = directory / "known_hosts"
        trust.write_text(f"[127.0.0.1]:{server.port} " + (directory / "alternate.pub").read_text())
        before = trust.read_bytes()
        with editor(binary, uri, env) as (p, wait, send):
            wait(b"HOST KEY CHANGED"); assert p.wait(timeout=5) != 0
        assert trust.read_bytes() == before
    except BaseException:
        print((directory / "sshd.log").read_text()[-2000:], file=sys.stderr)
        raise
    finally:
        server.close()
        agent.terminate()
        agent.wait(timeout=5)


if __name__ == "__main__":
    if sys.argv[1] == "--fixture":
        daemon_fixture(sys.argv[2], Path(sys.argv[3]))
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp), Path(sys.argv[1]).resolve(), latency="--latency" in sys.argv)
        print("SSH loopback checks passed")
