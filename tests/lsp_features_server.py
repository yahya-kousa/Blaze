#!/usr/bin/env python3
"""An LSP subprocess that exercises navigation, feedback, and formatting."""
import json
from pathlib import Path
import sys
from urllib.parse import unquote, urlparse


def send(message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def span(line, start, end):
    return {"start": {"line": line, "character": start},
            "end": {"line": line, "character": end}}


source = sys.stdin.buffer
while header := source.readline():
    length = int(header.split(b":", 1)[1])
    assert source.readline() == b"\r\n"
    request = json.loads(source.read(length))
    method = request["method"]
    params = request["params"]
    if method == "initialize":
        result = {"capabilities": {
            "textDocumentSync": 2, "definitionProvider": True,
            "hoverProvider": True, "documentFormattingProvider": True,
        }}
    elif method == "textDocument/didOpen":
        document = params["textDocument"]
        if document["uri"].endswith("/tools.rs"):
            send({"method": "textDocument/publishDiagnostics", "params": {
                "uri": document["uri"], "version": document["version"],
                "diagnostics": [{"range": span(0, 5, 9), "severity": 2, "message": "fixture warning"}],
            }})
        continue
    elif method == "textDocument/hover":
        assert params["position"] == {"line": 0, "character": 5}
        result = {"contents": {"kind": "plaintext", "value": "Hover documentation\nSecond line"}}
    elif method == "textDocument/definition":
        path = Path(unquote(urlparse(params["textDocument"]["uri"]).path))
        result = [{"targetUri": path.with_name("target file.rs").as_uri(),
                   "targetRange": span(1, 0, 9), "targetSelectionRange": span(1, 3, 9)}]
    elif method == "textDocument/formatting":
        # Deliberately return descending ranges to exercise batching and undo.
        result = [{"range": span(0, 13, 14), "newText": ""},
                  {"range": span(0, 2, 5), "newText": " "}]
    elif method == "textDocument/completion":
        result = []
    else:
        continue
    send({"id": request["id"], "result": result})
