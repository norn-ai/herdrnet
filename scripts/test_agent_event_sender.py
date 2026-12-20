import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from scripts import agent_event_sender as sender


class Sender(unittest.TestCase):
    def test_lost_response_legacy_ok_and_replay(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "pending"
            event = dict(log_id="stream", turn_id="a", id="call", session_id="s", action="tool_start")
            queue = sender.Outbox(root, "/synthetic")
            with self.assertRaises(ValueError):
                queue.put(dict(event, text="internal"))
            self.assertFalse(list(root.glob("*.json")))
            queue.put(event)
            queue.put(event)
            path, = root.glob("*.json")
            self.assertEqual(os.stat(path).st_mode & 0o777, 0o600)
            with patch.object(sender, "request", side_effect=TimeoutError):
                self.assertFalse(queue.flush())
            queue = sender.Outbox(root, "/synthetic")
            for response in [{"type":"ok"}, {"stream":{"status":"saved","log_id":"wrong","seq":1}},
                             {"stream":{"status":"saved","log_id":"stream","seq":0}}]:
                with patch.object(sender, "request", return_value={"result":response}):
                    self.assertFalse(queue.flush())
                    self.assertTrue(path.exists())
            with patch.object(sender, "request", return_value={"result":{"stream":{"status":"saved","log_id":"stream","action":"tool_start","seq":1}}}) as rpc:
                self.assertTrue(queue.flush())
                self.assertEqual(rpc.call_args.args[1], dict(event, version=1))
            self.assertFalse(path.exists())

    def test_only_a_matching_positive_commit_receipt_releases_the_event(self):
        event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="tool_start")
        with tempfile.TemporaryDirectory() as d:
            queue = sender.Outbox(d, "/synthetic")
            queue.put(event)
            receipt = dict(status="saved", log_id="a", action="tool_start", seq=1)
            for k, v in [("status", "ok"), ("log_id", "other"), ("action", "completed"),
                         ("seq", True), ("seq", 0)]:
                response = {"result": {"stream": dict(receipt, **{k: v})}}
                with patch.object(sender, "request", return_value=response):
                    self.assertFalse(queue.flush())
                    self.assertEqual(len(list(Path(d).glob("*.json"))), 1)
            with patch.object(sender, "request", return_value={"error": {"message": "rejected"}}):
                with self.assertRaises(ValueError):
                    queue.flush()
                self.assertEqual(len(list(Path(d).glob("*.json"))), 1)

    def test_private_spool_and_metadata_are_checked_on_reopen(self):
        event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="tool_start")
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "pending"
            queue = sender.Outbox(root, "/synthetic")
            for change in [dict(action="reply"), dict(action="request_open"),
                           dict(action="request_open", request_id=0),
                           dict(id="a b"), dict(id=""), dict(session_id=None), dict(body="private")]:
                with self.assertRaises(ValueError):
                    queue.put(dict(event, **change))
            queue.put(event)
            path, = root.glob("*.json")
            root.chmod(0o755)
            with self.assertRaises(ValueError):
                sender.Outbox(root, "/synthetic")
            root.chmod(0o700)
            regular=root.parent / "file"
            regular.touch(mode=0o600)
            with patch.object(Path, "mkdir"):
                with self.assertRaises(ValueError):
                    sender.Outbox(regular, "/synthetic")
            alias = root.parent / "alias"
            alias.symlink_to(root)
            with self.assertRaises(ValueError):
                sender.Outbox(alias, "/synthetic")
            with patch.object(sender.os, "geteuid", return_value=-1):
                with self.assertRaises(ValueError):
                    sender.Outbox(root, "/synthetic")
                with self.assertRaises(ValueError):
                    queue.flush()
            path.chmod(0o644)
            with self.assertRaises(ValueError):
                queue.flush()
            path.chmod(0o600)
            original = root / "original"
            path.rename(original)
            path.symlink_to(original)
            with self.assertRaises(ValueError):
                queue.flush()
            path.unlink()
            path.mkdir(mode=0o700)
            with self.assertRaises(ValueError):
                queue.flush()
            path.rmdir()
            path.write_bytes(b"{}")
            path.chmod(0o600)
            with self.assertRaisesRegex(ValueError, "damaged"):
                queue.flush()
            path.write_text(json.dumps(dict(event, body="private")))
            path.rename(root / (sender.hashlib.sha256(path.read_bytes()).hexdigest() + ".json"))
            with self.assertRaises(ValueError):
                queue.flush()

    def test_receipt_cannot_cross_calls_and_spool_is_synced_first(self):
        import io
        event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="tool_start")
        with tempfile.TemporaryDirectory() as d:
            with patch.object(sender.os, "fsync", wraps=os.fsync) as sync:
                queue = sender.Outbox(Path(d) / "pending", "/synthetic")
                queue.put(event)
                self.assertGreaterEqual(sync.call_count, 3)
            with patch.object(sender.socket, "socket") as connection:
                client = connection.return_value.__enter__.return_value
                client.makefile.return_value = io.BytesIO(b'{"id":"journal"}\n')
                with self.assertRaises(ValueError):
                    queue.flush()
                self.assertTrue(list(queue.root.glob("*.json")))

    def test_permanent_errors_are_isolated_with_reason_and_do_not_block_followers(self):
        for code, action in [("source_conflict", "review"), ("unknown_log", "register"),
                             ("invalid_source", "rejected")]:
            with tempfile.TemporaryDirectory() as d:
                box = sender.Outbox(d, "/synthetic")
                def event(n):
                    return dict(log_id="log", turn_id="turn", id=str(n), session_id="s", action="tool_start")
                for n in range(3):
                    box.put(event(n))
                for path in Path(d).glob("*.json"):
                    n = int(json.loads(path.read_text())["id"])
                    os.utime(path, (n+1, n+1))
                seen = []
                def send(_, params):
                    seen.append(params["id"])
                    if params["id"] == "0":
                        return {"error": {"message": action, "code": code}}
                    return {"result": {"stream": dict(status="saved", log_id="log", seq=1, action="tool_start")}}
                with patch.object(sender, "request", side_effect=send):
                    self.assertTrue(box.flush())
                    box.put(event(3))
                    self.assertTrue(box.flush())
                self.assertEqual(seen, ["0", "1", "2", "3"])
                archives = list(Path(d).glob(f"*.{action}.{code}.quarantine"))
                self.assertEqual(len(archives), 1)
                rejected = archives[0]
                self.assertEqual(json.loads(rejected.read_text()), event(0))
                self.assertFalse(list(Path(d).glob("*.json")))

    def test_single_sender_stops_with_pending_work_and_reclaims_abandoned_stage(self):
        import fcntl
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            stale = root / ".stage-deadbeef"
            stale.write_text("private")
            survivor = root / "unrelated"
            survivor.touch()
            box = sender.Outbox(root, "/synthetic")
            self.assertFalse(stale.exists())
            self.assertTrue(survivor.exists())
            event = dict(log_id="log", turn_id="turn", id="a", session_id="s", action="completed")
            box.put(event)
            with patch.object(sender, "request", side_effect=TimeoutError) as send, patch.object(sender.time,"sleep"):
                with (root / ".lock").open("a") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX)
                    self.assertEqual(box.deliver(), 0)
                    send.assert_not_called()
                self.assertEqual(box.deliver(), 75)
                self.assertEqual(send.call_count, 3)
            with patch.object(sender,"request",return_value={"error":{"message":"unavailable","code":"journal_invalid"}}) as rpc:
                self.assertFalse(box.flush())
                rpc.assert_called_once()
            original, = root.glob("*.json")
            self.assertEqual(json.loads(original.read_text()), event)
            self.assertFalse(list(root.glob("*.quarantine")))

    def test_failed_quarantine_never_discards_the_pending_fact(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="log", turn_id="turn", id="a", session_id="s", action="completed")
            box.put(event)
            with patch.object(sender,"request",return_value={"error":{"message":"review","code":"source_conflict"}}), patch.object(os,"replace",side_effect=OSError):
                with self.assertRaises(OSError):
                    box.flush()
            path, = Path(d).glob("*.json")
            self.assertEqual(json.loads(path.read_text()), event)

    def test_publishing_barrier_serializes_cleanup_snapshot_and_last_enqueue(self):
        import fcntl
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            old = root / "tmporiginal"
            old.touch()
            def locked():
                with (root / ".publish").open("a") as probe:
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
            unlink = Path.unlink
            def clean(path):
                locked()
                unlink(path)
            with patch.object(Path, "unlink", clean):
                box = sender.Outbox(d, "/synthetic")
            self.assertFalse(old.exists())
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            link = os.link
            def publish(*args):
                locked()
                link(*args)
            with patch.object(os, "link", publish):
                box.put(event)
            glob = Path.glob
            def snapshot(*args):
                locked()
                return glob(*args)
            flush = box.flush
            def enqueue():
                result = flush()
                if not sent:
                    box.put(dict(event, id="next"))
                    sent.append(True)
                return result
            sent = []
            receipt = dict(status="saved", log_id="a", action="completed", seq=1)
            with patch.object(sender, "request", return_value={"result":{"stream":receipt}}) as rpc, patch.object(Path, "glob", snapshot), patch.object(box,"flush",enqueue):
                self.assertEqual(box.deliver(), 0)
                self.assertEqual(rpc.call_count, 2)
            self.assertFalse(list(root.glob("*.json")))

    def test_quarantine_sync_and_invalid_reason(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            box.put(dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed"))
            for bad in ("untrusted text", 1, "../private"):
                with patch.object(sender, "request", return_value={"error":{"message":"review","code":bad}}):
                    with self.assertRaises(ValueError):
                        box.flush()
            with patch.object(sender, "request", return_value={"error":{"message":"review","code":"source_conflict"}}), patch.object(box, "sync", wraps=box.sync) as sync:
                self.assertTrue(box.flush())
                sync.assert_called_with(box.root)
