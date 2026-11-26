#!/usr/bin/env python3
"""Controlled LSP subprocess for the terminal fault test."""
import json
import os
from pathlib import Path
import sys
import time

directory = Path(os.environ["BLAZE_LSP_TEST_DIR"])
(directory / "pid").write_text(str(os.getpid()))
source = sys.stdin.buffer
sink = sys.stdout.buffer
completions = 0
while header := source.readline():
    length = int(header.split(b":", 1)[1])
    assert source.readline() == b"\r\n"
    request = json.loads(source.read(length))
    method = request["method"]
    if method == "initialize":
        result = {"capabilities": {"textDocumentSync": 2, "completionProvider": {}}}
    elif method == "textDocument/completion":
        completions += 1
        if completions == 1:
            (directory / "pending").touch()
            deadline = time.monotonic() + 8
            while not (directory / "release").exists():
                if time.monotonic() > deadline:
                    sys.exit(1)
                time.sleep(.01)
        result = [{"label": "staleCandidate" if completions == 1 else "moreCurrent"}]
    else:
        continue
    message = json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}).encode()
    sink.write(b"Content-Length: %d\r\n\r\n" % len(message) + message)
    sink.flush()
