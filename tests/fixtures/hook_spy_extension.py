#!/usr/bin/env python3
"""Test fixture: appends every hook.handle event, as one JSON line, to the
file in argv[1] and answers `continue` (tests/rpc_e2e.rs)."""
import json
import sys

LOG = sys.argv[1]


def read_message():
    content_length = None
    while True:
        line = sys.stdin.buffer.readline()
        if line == b"":
            return None
        if line in (b"\r\n", b"\n"):
            break
        name, _, value = line.decode("ascii").partition(":")
        if name.lower() == "content-length":
            content_length = int(value.strip())
    return json.loads(sys.stdin.buffer.read(content_length))


def write_message(request, result):
    payload = {"jsonrpc": "2.0", "id": request.get("id"), "result": result}
    body = json.dumps(payload).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body)
    sys.stdout.buffer.flush()


def main():
    while True:
        request = read_message()
        if request is None:
            break
        method = request.get("method")
        if method == "initialize":
            write_message(request, {"protocol_version": 1, "capabilities": {}})
        elif method == "hook.handle":
            with open(LOG, "a", encoding="utf-8") as f:
                f.write(json.dumps(request.get("params") or {}) + "\n")
            write_message(request, {"action": "continue"})
        else:
            write_message(request, {})
            if method == "shutdown":
                break


if __name__ == "__main__":
    main()
