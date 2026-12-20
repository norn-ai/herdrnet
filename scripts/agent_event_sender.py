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


HOOK_SECONDS = 0.25
DRAIN_SECONDS = 5.0


def request(address, params, timeout=HOOK_SECONDS):
    key = hashlib.sha256(json.dumps(params, sort_keys=True).encode()).hexdigest()
    packet = {"id": key, "method": "agent.ingest", "params": params}
    with socket.socket(socket.AF_UNIX) as client:
        # A partial response must not restart the socket budget.
        deadline = time.monotonic() + timeout

        def remaining():
            budget = deadline - time.monotonic()
            if budget <= 0:
                raise TimeoutError
            client.settimeout(budget)

        remaining()
        client.connect(address)
        remaining()
        client.sendall(json.dumps(packet).encode() + b"\n")
        line = bytearray()
        while b"\n" not in line:
            remaining()
            chunk = client.recv(8192 - len(line))
            if not chunk:
                return {}
            line.extend(chunk)
        response = json.loads(line.partition(b"\n")[0])
    if not isinstance(response, dict) or response.get("id") != key:
        raise ValueError("wrong receipt")
    return response


def validate(event):
    ids = {"session_id", "turn_id", "id", "log_id"}
    actions = {"request_open", "request_withdraw", "tool_start", "tool_success",
               "tool_failure", "completed", "cancelled"}
    if (not isinstance(event, dict) or not isinstance(event.get("action"), str)
            or event["action"] not in actions):
        raise ValueError("unsupported phase")
    fields = ids | {"action"}
    if event["action"].startswith("request_"):
        fields.add("request_id")
        if type(event.get("request_id")) is not int or not 0 < event["request_id"] < 2**64:
            raise ValueError("missing waiting connection")
    if set(event) != fields or any(not isinstance(event[k], str) or
                                   not re.fullmatch(r"[A-Za-z0-9._:-]{1,256}", event[k])
                                   for k in ids):
        raise ValueError("invalid integration metadata")


class InvalidPending(ValueError):
    """Keep damaged files in place. Only the sender lock holder reports them."""

    def __init__(self, paths):
        self.paths = paths
        super().__init__(f"{len(paths)} damaged or unsafe pending event(s), retained for review")


class Outbox:
    @staticmethod
    def check_root(root):
        info = root.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise ValueError("unsafe outbox")

    def __init__(self, root, address):
        self.root = Path(root)
        self.address = address
        self.root.mkdir(mode=0o700, exist_ok=True)
        self.check_root(self.root)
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

    @staticmethod
    def pending_bytes(path):
        meta = path.lstat()
        if (not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.geteuid()
                or meta.st_mode & 0o077):
            raise ValueError("unsafe pending event")
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() != path.stem:
            raise ValueError("damaged pending event")
        return data

    def put(self, event):
        validate(event)
        data = json.dumps(event, sort_keys=True).encode()
        name = hashlib.sha256(data).hexdigest()
        with self.publishing():
            with tempfile.NamedTemporaryFile(dir=self.root, prefix=".stage-", delete=False) as tmp:
                tmp.write(data)
                tmp.flush()
                os.fsync(tmp.fileno())
            pending = self.root / (name + ".json")
            try:
                os.link(tmp.name, pending)
            except FileExistsError:
                try:
                    if self.pending_bytes(pending) != data:
                        raise ValueError("conflicting pending event")
                except FileNotFoundError:
                    # The sender consumed the duplicate while we checked it.
                    # Other publishers are excluded until the directory sync.
                    os.link(tmp.name, pending)
            finally:
                os.unlink(tmp.name)
            self.sync(self.root)

    def deliver(self, *, resume=False):
        import fcntl

        with (self.root / ".lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return 0  # The current sender owns the queue.
            failures = 0
            deferred = set()
            while True:
                try:
                    complete = self.flush(timeout=DRAIN_SECONDS if resume else HOOK_SECONDS, deferred=deferred)
                except InvalidPending as error:
                    # Hooks that published during this pass relied on us to
                    # deliver their new files before releasing the sender lock.
                    with self.publishing():
                        if any(path not in error.paths for path in self.root.glob("*.json")):
                            continue
                        fcntl.flock(lock, fcntl.LOCK_UN)
                        raise
                if complete:
                    with self.publishing():
                        # Release while publication is excluded so a new
                        # enqueue cannot miss the last empty-queue check.
                        if not any(self.root.glob("*.json")):
                            fcntl.flock(lock, fcntl.LOCK_UN)
                            return 0
                    # A concurrently enqueued fact is new work, not a retry.
                    continue
                if deferred:
                    # A malformed receipt concerns only one operation. Finish
                    # concurrent publications before releasing the sender lock.
                    with self.publishing():
                        if any(path not in deferred for path in self.root.glob("*.json")):
                            continue
                        fcntl.flock(lock, fcntl.LOCK_UN)
                        return 75
                failures += 1
                if not resume or failures >= 3:
                    return 75
                time.sleep(2 ** (failures - 1))

    def flush(self, *, timeout=HOOK_SECONDS, deferred=None):
        # A newly linked file is eligible only after its publisher finishes
        # syncing. Release the short publication lock before any socket I/O.
        with self.publishing():
            pending = sorted(self.root.glob("*.json"), key=lambda p: p.lstat().st_mtime_ns)
        invalid = set()
        if deferred is None:
            deferred = set()
        for path in pending:
            if path in deferred:
                continue
            try:
                event = json.loads(self.pending_bytes(path))
                validate(event)
            except (OSError, ValueError, RecursionError):
                invalid.add(path)
                continue
            try:
                response = request(self.address, dict(event, version=1), timeout)
            except (ValueError, RecursionError):
                deferred.add(path)
                continue
            except OSError:
                deferred.clear()
                return False
            if not isinstance(response, dict) or ("error" in response and "result" in response):
                deferred.add(path)
                continue
            if "error" in response:
                error = response["error"]
                disposition = error.get("message") if isinstance(error, dict) else None
                if disposition in ("retry", "unavailable"):
                    deferred.clear()
                    return False
                if disposition not in ("rejected", "review", "register"):
                    deferred.add(path)
                    continue
                reason = error.get("code")
                if not isinstance(reason, str) or not re.fullmatch(r"[a-z_]{1,64}", reason):
                    deferred.add(path)
                    continue
                # Rename in place. Both the original event and the reason
                # survive interruption, without a separate metadata file.
                dest = self.root / f"{path.stem}.{disposition}.{reason}.quarantine"
                os.replace(path, dest)
                self.sync(self.root)
                print(f"agent.ingest: {disposition} ({reason}), retained for review", file=sys.stderr)
                continue
            result = response.get("result")
            receipt = result.get("stream") if isinstance(result, dict) else None
            actions = {event["action"]}
            if event["action"] == "request_open":
                actions.add("request_withdraw")
            if not (isinstance(receipt, dict) and receipt.get("status") == "saved" and receipt.get("log_id") == event["log_id"]
                    and isinstance(receipt.get("action"), str) and receipt["action"] in actions and type(receipt.get("seq")) is int
                    and 0 < receipt["seq"] < 2**64):
                deferred.add(path)
                continue
            path.unlink()
            self.sync(self.root)
        if deferred:
            deferred.update(invalid)
            return False
        if invalid:
            raise InvalidPending(invalid)
        return True


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket")
    parser.add_argument("--outbox", required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--resume", action="store_true")
    mode.add_argument("--status", action="store_true")
    args = parser.parse_args()
    if args.status:
        root = Path(args.outbox)
        Outbox.check_root(root)
        print(json.dumps({"pending": sum(1 for _ in root.glob("*.json")),
                          "quarantined": sum(1 for _ in root.glob("*.quarantine"))}))
        sys.exit(0)
    if not args.socket:
        parser.error("--socket is required for delivery")
    os.umask(0o077)
    try:
        outbox = Outbox(args.outbox, args.socket)
        if not args.resume:
            outbox.put(json.load(sys.stdin))
        sys.exit(outbox.deliver(resume=args.resume))
    except (ValueError, RecursionError):
        print("agent.ingest: invalid input or damaged outbox, review required", file=sys.stderr)
        sys.exit(65)
    except OSError:
        print("agent.ingest: storage failure, verify enqueue before retry", file=sys.stderr)
        sys.exit(75)
