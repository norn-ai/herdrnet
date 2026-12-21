"""Queue one Linux integration event from stdin and attempt delivery (250 ms per RPC).
Hook exit 0 guarantees durable enqueue only. Exit 75 can precede enqueue.
Verify the event and resubmit missing input with the same identifiers.
Use --resume on startup and schedule another drain after exit 75 or a nonempty
--status. Exit 73 means another sender holds the lock.
Exit 65 means invalid input. Exit 74 requires outbox review.
Eight invalid receipts quarantine the original event. Check --status for quarantines."""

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
RECEIPT_LIMIT = 8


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
                raise ConnectionError("incomplete reply")
            line.extend(chunk)
        try:
            response = json.loads(line.partition(b"\n")[0])
        except (ValueError, RecursionError) as error:
            raise ConnectionError("undecodable reply") from error
    # Protocol errors can precede request dispatch and carry an empty id.
    error = response.get("error") if isinstance(response, dict) else None
    if isinstance(error, dict):
        # Older journals used invalid_request for both dispatch errors and
        # rejected facts. Only the typed disposition with our ID is per-fact.
        code = error.get("code")
        if code == "server_unavailable" or (
            code == "invalid_request"
            and (response.get("id") != key or error.get("message") != "rejected")
        ):
            raise ConnectionError("ingest unavailable")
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
        match = re.fullmatch(r"([0-9a-f]{64})(?:[.]bad([1-9][0-9]*))?", path.stem)
        if (not match or int(match[2] or 0) >= RECEIPT_LIMIT
                or hashlib.sha256(data).hexdigest() != match[1]):
            raise ValueError("damaged pending event")
        return data

    def put(self, event):
        validate(event)
        data = json.dumps(event, sort_keys=True).encode()
        name = hashlib.sha256(data).hexdigest()
        with self.publishing():
            archived = self.root / f"{name}.review.invalid_receipt.quarantine"
            if os.path.lexists(archived):
                raise InvalidPending({archived})
            with tempfile.NamedTemporaryFile(dir=self.root, prefix=".stage-", delete=False) as tmp:
                tmp.write(data)
                tmp.flush()
                os.fsync(tmp.fileno())
            pending = self.root / (name + ".json")
            try:
                # A duplicate hook must not reset a pending receipt budget.
                for count in range(1, RECEIPT_LIMIT):
                    retry = self.root / f"{name}.bad{count}.json"
                    try:
                        same = self.pending_bytes(retry) == data
                    except FileNotFoundError:
                        continue
                    if not same:
                        raise ValueError("conflicting pending event")
                    self.sync(self.root)
                    return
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
                return 73 if resume else 0  # Only the hook has already enqueued its input.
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
                # Ownership retries consume the same three-attempt resume
                # budget as storage retries. Hooks never sleep.
                if resume and failures < 2 and any(isinstance(item, tuple) for item in deferred):
                    deferred.clear()
                if deferred:
                    # A deferred receipt concerns one operation or log. Finish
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

    def defer_receipt(self, path, deferred, invalid):
        # The counter and bytes move atomically together. Keep the original
        # digest so a new hook for this event cannot replenish the budget.
        digest, _, suffix = path.stem.partition(".bad")
        count = int(suffix or 0) + 1
        with self.publishing():
            if count >= RECEIPT_LIMIT:
                dest = self.root / f"{digest}.review.invalid_receipt.quarantine"
                invalid.add(path)
                print("agent.ingest: invalid receipt limit, retained for review", file=sys.stderr)
            else:
                dest = self.root / f"{digest}.bad{count}.json"
                deferred.add(dest)
            os.replace(path, dest)
            self.sync(self.root)

    def flush(self, *, timeout=HOOK_SECONDS, deferred=None):
        # A newly linked file is eligible only after its publisher finishes
        # syncing. Release the short publication lock before any socket I/O.
        with self.publishing():
            pending = sorted(self.root.glob("*.json"), key=lambda p: (".bad" in p.stem, p.lstat().st_mtime_ns))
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
            # Keep a deferred log ordered across concurrent publications in
            # this delivery pass. Other streams can still make progress.
            ownership = ("ownership", event["log_id"])
            if ownership in deferred:
                deferred.add(path)
                continue
            try:
                response = request(self.address, dict(event, version=1), timeout)
            except (ValueError, RecursionError):
                self.defer_receipt(path, deferred, invalid)
                continue
            except OSError:
                deferred.clear()
                return False
            if not isinstance(response, dict) or ("error" in response and "result" in response):
                self.defer_receipt(path, deferred, invalid)
                continue
            if "error" in response:
                error = response["error"]
                disposition = error.get("message") if isinstance(error, dict) else None
                code = error.get("code") if isinstance(error, dict) else None
                if ((disposition == "retry" and code == "ownership_unverified")
                        or (disposition in ("retry", "unavailable") and isinstance(code, str) and code.startswith("journal_"))):
                    deferred.update((ownership, path))
                    continue
                if disposition in ("retry", "unavailable"):
                    deferred.clear()
                    return False
                if disposition not in ("rejected", "review", "register"):
                    self.defer_receipt(path, deferred, invalid)
                    continue
                reason = error.get("code")
                if not isinstance(reason, str) or not re.fullmatch(r"[a-z_]{1,64}", reason):
                    self.defer_receipt(path, deferred, invalid)
                    continue
                # Rename in place. Both the original event and the reason
                # survive interruption, without a separate metadata file.
                digest = path.stem.partition(".")[0]
                dest = self.root / f"{digest}.{disposition}.{reason}.quarantine"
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
                self.defer_receipt(path, deferred, invalid)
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
    mode.add_argument("--resume", action="store_true", help="drain pending events with 5 seconds per RPC, up to three transient failures")
    mode.add_argument("--status", action="store_true", help="count pending and quarantined files without sending")
    args = parser.parse_args()
    if args.status:
        root = Path(args.outbox)
        try:
            Outbox.check_root(root)
        except (OSError, ValueError):
            print("agent.ingest: missing or unsafe outbox", file=sys.stderr)
            sys.exit(74)
        print(json.dumps({"pending": sum(1 for _ in root.glob("*.json")),
                          "quarantined": sum(1 for _ in root.glob("*.quarantine"))}))
        sys.exit(0)
    if not args.socket:
        parser.error("--socket is required for delivery")
    os.umask(0o077)
    if not args.resume:
        try:
            event = json.load(sys.stdin)
            validate(event)
        except (ValueError, RecursionError):
            print("agent.ingest: invalid input", file=sys.stderr)
            sys.exit(65)
    try:
        outbox = Outbox(args.outbox, args.socket)
        if not args.resume:
            outbox.put(event)
        sys.exit(outbox.deliver(resume=args.resume))
    except (ValueError, RecursionError):
        print("agent.ingest: outbox review required, check pending and quarantined files", file=sys.stderr)
        sys.exit(74)
    except OSError:
        print("agent.ingest: storage failure, verify enqueue before retry", file=sys.stderr)
        sys.exit(75)
