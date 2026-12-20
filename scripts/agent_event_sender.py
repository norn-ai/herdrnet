"""Opt-in Linux integration sender. Run with --resume on integration startup."""

import argparse
from contextlib import contextmanager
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
        # A publisher holds the same lock from temporary creation through
        # linking and directory sync. Only abandoned stages can remain here.
        with self.publishing():
            for path in self.root.iterdir():
                if re.fullmatch(r"(?:\.stage-|tmp)[a-z0-9_]{8}", path.name):
                    path.unlink()

    @contextmanager
    def publishing(self):
        import fcntl
        with (self.root / ".publish").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            yield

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
        with self.publishing():
            with tempfile.NamedTemporaryFile(dir=self.root, prefix=".stage-", delete=False) as tmp:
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

    def deliver(self):
        import fcntl

        with (self.root / ".lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return 0  # The current sender owns the queue.
            for attempt in range(3):
                if self.flush():
                    with self.publishing():
                        # Release while publication is excluded so a new
                        # enqueue cannot miss the last empty-queue check.
                        if not any(self.root.glob("*.json")):
                            fcntl.flock(lock, fcntl.LOCK_UN)
                            return 0
                elif attempt < 2:
                    time.sleep(2 ** attempt)
            return 75  # Pending files remain for the next trigger or --resume.

    def flush(self):
        # A newly linked file is eligible only after its publisher finishes
        # syncing. Release the short publication lock before any socket I/O.
        with self.publishing():
            pending = sorted(self.root.glob("*.json"), key=lambda p: p.lstat().st_mtime_ns)
        for path in pending:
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
            if "error" in response:
                error = response["error"]
                disposition = error.get("message")
                if disposition not in ("rejected", "review", "register"):
                    return False
                reason = error.get("code")
                if not isinstance(reason, str) or not re.fullmatch(r"[a-z_]{1,64}", reason):
                    raise ValueError("invalid rejection reason")
                # Rename in place. Both the original event and the reason
                # survive interruption, without a separate metadata file.
                dest = self.root / f"{path.stem}.{disposition}.{reason}.quarantine"
                os.replace(path, dest)
                self.sync(self.root)
                print(f"agent.ingest: {disposition} ({reason}), retained for review", file=sys.stderr)
                continue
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
    sys.exit(outbox.deliver())
