"""Opt-in Linux integration sender. Run with --resume on integration startup."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import stat
import sys
import tempfile
import time


def request(address, params):
    key = hashlib.sha256(json.dumps(params, sort_keys=True).encode()).hexdigest()
    packet = {"id": key, "method": "agent.ingest", "params": params}
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(3)
        client.connect(address)
        client.sendall(json.dumps(packet).encode() + b"\n")
        with client.makefile("rb") as stream:
            response = json.loads(stream.readline(8192))
    if response.get("id") != key:
        raise ValueError("wrong receipt")
    return response


def validate(event):
    ids = {"session_id", "turn_id", "id", "log_id"}
    actions = {"request_open", "request_withdraw", "tool_start", "tool_success",
               "tool_failure", "completed", "cancelled"}
    if event.get("action") not in actions:
        raise ValueError("unsupported phase")
    fields = ids | {"action"}
    if event["action"].startswith("request_"):
        fields.add("request_id")
        if type(event.get("request_id")) is not int or event["request_id"] <= 0:
            raise ValueError("missing waiting connection")
    if set(event) != fields or any(not isinstance(event[k], str) or
                                   not re.fullmatch(r"[A-Za-z0-9._:-]{1,256}", event[k])
                                   for k in ids):
        raise ValueError("invalid integration metadata")


class Outbox:
    def __init__(self, root, address):
        self.root = Path(root)
        self.address = address
        self.root.mkdir(mode=0o700, exist_ok=True)
        info = self.root.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise ValueError("unsafe outbox")
        self.sync(self.root.parent)

    @staticmethod
    def sync(directory):
        fd = os.open(directory, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def put(self, event):
        validate(event)
        data = json.dumps(event, sort_keys=True).encode()
        name = hashlib.sha256(data).hexdigest()
        with tempfile.NamedTemporaryFile(dir=self.root, delete=False) as tmp:
            tmp.write(data)
            tmp.flush()
            os.fsync(tmp.fileno())
        try:
            os.link(tmp.name, self.root / (name + ".json"))
        except FileExistsError:
            pass
        finally:
            os.unlink(tmp.name)
        self.sync(self.root)

    def flush(self):
        import fcntl

        with (self.root / ".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            for path in sorted(self.root.glob("*.json"), key=lambda p: p.stat().st_mtime_ns):
                meta = path.lstat()
                if not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.geteuid() or meta.st_mode & 0o077:
                    raise ValueError("unsafe pending event")
                data = path.read_bytes()
                if hashlib.sha256(data).hexdigest() != path.stem:
                    raise ValueError("damaged pending event")
                event = json.loads(data)
                validate(event)
                try:
                    response = request(self.address, dict(event, version=1))
                except (OSError, json.JSONDecodeError):
                    return False
                if response.get("error", {}).get("message") == "rejected":
                    raise ValueError("rejected, event retained for review")
                receipt = response.get("result", {}).get("stream", {})
                actions = {event["action"]}
                if event["action"] == "request_open":
                    actions.add("request_withdraw")
                if not (receipt.get("status") == "saved" and receipt.get("log_id") == event["log_id"]
                        and receipt.get("action") in actions and type(receipt.get("seq")) is int
                        and receipt["seq"] > 0):
                    return False
                path.unlink()
                self.sync(self.root)
        return True


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", required=True)
    parser.add_argument("--outbox", required=True)
    parser.add_argument("--resume", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    outbox = Outbox(args.outbox, args.socket)
    if not args.resume:
        outbox.put(json.load(sys.stdin))
    delay = 1
    while not outbox.flush():
        time.sleep(delay)
        delay = min(30, delay * 2)
