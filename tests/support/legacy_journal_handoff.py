#!/usr/bin/env python3
"""Hold one synthetic PTY across a generation-1 manifest round trip on Linux."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time


def line(sock):
    data = bytearray()
    while not data.endswith(b"\n"):
        byte = sock.recv(1)
        if not byte:
            raise EOFError()
        data.extend(byte)
    return bytes(data)


def expect(sock, message):
    if line(sock) != message + b"\n":
        raise RuntimeError("unexpected handoff response")


base = Path(__file__).parent
_, _, _, path, token = sys.argv
with socket.socket(socket.AF_UNIX) as source:
    source.settimeout(10)
    source.connect(path)
    source.sendall(token.encode() + b"\n")
    manifest = json.loads(line(source))
    # Generation 1 never stored these fields. Preserve the actual pane and
    # snapshot, including the child PID, session and live master descriptor.
    for field in ("journal_id", "journal_error", "journal_release_notice"):
        manifest.pop(field, None)
    for pane in manifest["panes"]:
        pane.pop("conversation_epoch")
    source.sendall(b"validated\n")
    data, fds, flags, _ = socket.recv_fds(source, 1, 1)
    if data != b"F" or len(fds) != len(manifest["panes"]) or flags & socket.MSG_CTRUNC:
        raise RuntimeError("expected one pane")
    source.sendall(b"restored\nready\n")
    expect(source, b"committed")
    if source.recv(1) not in (b"R", b"P"):
        raise RuntimeError("missing release")
    source.sendall(b"owned\n")

# The driver writes a reply while no generation-2 reader is running.
deadline = time.monotonic() + 12
while not (base / "resume").exists():
    if time.monotonic() >= deadline:
        raise TimeoutError()
    time.sleep(.01)
with socket.socket(socket.AF_UNIX) as listener:
    listener.settimeout(10)
    addr = str(base / "legacy.sock")
    os.umask(0o077)
    listener.bind(addr)
    listener.listen(1)
    subprocess.Popen([str((base / "successor").resolve()), "server", "--handoff-import", addr, token])
    peer, _ = listener.accept()
    with peer:
        peer.settimeout(10)
        expect(peer, token.encode())
        peer.sendall(json.dumps(manifest).encode() + b"\n")
        expect(peer, b"validated")
        socket.send_fds(peer, [b"F"], fds)
        expect(peer, b"restored")
        expect(peer, b"ready")
        peer.sendall(b"committed\n")
        expect(peer, b"owned")
