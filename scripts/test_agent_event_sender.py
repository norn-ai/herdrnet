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
