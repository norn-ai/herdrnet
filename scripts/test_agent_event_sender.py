import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from scripts import agent_event_sender as sender


class Sender(unittest.TestCase):
    def test_pending_ownership_only_blocks_the_same_log(self):
        for code, disposition in [("ownership_unverified","retry"), ("journal_gap","unavailable"), ("journal_invalid","unavailable"), ("journal_busy","retry")]:
            with self.subTest(code=code):
                self.check_stream_isolation(code, disposition)

    def check_stream_isolation(self, code, disposition):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(Path(d) / "pending", "/synthetic")
            for n, log in enumerate(["waiting", "waiting", "ready"]):
                box.put(dict(log_id=log, turn_id="t", id=str(n), session_id="s", action="completed"))
                path = next(p for p in box.root.glob("*.json") if json.loads(p.read_bytes())["id"] == str(n))
                os.utime(path, (n + 1, n + 1))
            attempts = []
            def send(_, event, timeout):
                attempts.append(event["id"])
                if len(attempts) == 1:
                    return {"error": {"code": code, "message": disposition}}
                return {"result": {"stream": dict(status="saved", seq=len(attempts), log_id=event["log_id"], action="completed")}}
            with patch.object(sender, "request", side_effect=send):
                self.assertFalse(box.flush())
                self.assertEqual(attempts, ["0", "2"])
                self.assertEqual(len(list(box.root.glob("*.json"))), 2)
                self.assertTrue(box.flush())
                self.assertEqual(attempts, ["0", "2", "0", "1"])
                self.assertFalse(list(box.root.glob("*.quarantine")))

    def test_resume_rechecks_temporary_ownership(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(Path(d) / "pending", "/synthetic")
            box.put(dict(log_id="a", turn_id="t", id="id", session_id="s", action="completed"))
            pending = {"error": dict(code="ownership_unverified", message="retry")}
            saved = {"result": {"stream": dict(status="saved", seq=1, log_id="a", action="completed")}}
            with patch.object(sender, "request", side_effect=[pending, saved]), patch.object(sender.time, "sleep") as delay:
                self.assertEqual(box.deliver(resume=True), 0)
                delay.assert_called_once_with(1)
            self.assertFalse(list(box.root.glob("*.json")))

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
                    self.assertEqual([json.loads(p.read_text()) for p in root.glob("*.json")], [event])
            with patch.object(sender, "request", return_value={"result":{"stream":{"status":"saved","log_id":"stream","action":"tool_start","seq":1}}}) as rpc:
                self.assertTrue(queue.flush())
                self.assertEqual(rpc.call_args.args[1], dict(event, version=1))
            self.assertFalse(list(root.glob("*.json")))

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
                self.assertFalse(queue.flush())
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
            # Valid metadata with a different digest must fail on the digest alone.
            path.write_text(json.dumps(dict(event, id="other")))
            path.chmod(0o600)
            with patch.object(sender, "request") as send, self.assertRaisesRegex(ValueError, "damaged"):
                queue.flush()
            send.assert_not_called()
            path.write_text(json.dumps(dict(event, body="private")))
            path.rename(root / (sender.hashlib.sha256(path.read_bytes()).hexdigest() + ".json"))
            with self.assertRaises(ValueError):
                queue.flush()

    def test_receipt_cannot_cross_calls_and_spool_is_synced_first(self):
        event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="tool_start")
        with tempfile.TemporaryDirectory() as d:
            with patch.object(sender.os, "fsync", wraps=os.fsync) as sync:
                queue = sender.Outbox(Path(d) / "pending", "/synthetic")
                queue.put(event)
                self.assertGreaterEqual(sync.call_count, 3)
            with patch.object(sender.socket, "socket") as connection:
                client = connection.return_value.__enter__.return_value
                client.recv.return_value = b'{"id":"journal","result":{"stream":{"status":"saved","action":"tool_start","log_id":"a","seq":1}}}\n'
                self.assertFalse(queue.flush())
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
                def send(_, params, timeout):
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
                self.assertEqual(box.deliver(resume=True), 75)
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
            def enqueue(**kwargs):
                result = flush(**kwargs)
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
                    self.assertFalse(box.flush())
            with patch.object(sender, "request", return_value={"error":{"message":"review","code":"source_conflict"}}), patch.object(box, "sync", wraps=box.sync) as sync:
                self.assertTrue(box.flush())
                sync.assert_called_with(box.root)

    def test_silent_socket_leaves_hook_pending_without_sleep(self):
        import socket
        import time
        with tempfile.TemporaryDirectory() as d, socket.socket(socket.AF_UNIX) as server:
            address = str(Path(d) / "server")
            server.bind(address)
            server.listen()
            box = sender.Outbox(d, address)
            box.put(dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed"))
            start = time.monotonic()
            with patch.object(sender.time, "sleep") as sleep:
                self.assertEqual(box.deliver(), 75)
                sleep.assert_not_called()
            self.assertLess(time.monotonic() - start, 1.5)
            self.assertEqual(len(list(Path(d).glob("*.json"))), 1)

    def test_quarantine_status_does_not_consume_files(self):
        import subprocess
        import sys
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            box.put(event)
            with patch.object(sender, "request", return_value={"error":{"message":"review","code":"source_conflict"}}):
                self.assertTrue(box.flush())
            box.put(dict(event, id="next"))
            box.put(dict(event, id="last"))
            (Path(d) / ".stage-deadbeef").write_bytes(b"untouched")
            before = {p.name:p.read_bytes() for p in Path(d).iterdir()}
            result = subprocess.check_output([sys.executable, sender.__file__, "--outbox", d, "--status"])
            self.assertEqual(json.loads(result), {"pending":2, "quarantined":1})
            self.assertEqual(before, {p.name:p.read_bytes() for p in Path(d).iterdir()})

    def test_slow_partial_receipt_cannot_extend_deadline_or_consume_fact(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            box.put(event)
            key = sender.hashlib.sha256(json.dumps(dict(event, version=1), sort_keys=True).encode()).hexdigest()
            response = json.dumps({"id":key, "result":{"stream":dict(status="saved", log_id="a", action="completed", seq=1)}}).encode()
            with patch.object(sender.socket, "socket") as connection:
                sock = connection.return_value.__enter__.return_value
                sock.recv.side_effect = [response, b"\n"]
                with patch.object(sender.time, "monotonic", side_effect=[0,0,0.0625,0.125,0.25]):
                    self.assertFalse(box.flush())
                self.assertEqual([call.args[0] for call in sock.settimeout.call_args_list], [0.25,0.1875,0.125])
                self.assertEqual(sock.recv.call_count, 1)
                sock.recv.side_effect = [response, b""]
                self.assertFalse(box.flush())
                self.assertEqual(len(list(box.root.glob("*.json"))),1)
                sock.recv.side_effect = [response[:10],response[10:]+b"\n"]
                self.assertTrue(box.flush())
                self.assertFalse(list(box.root.glob("*.json")))

    def test_hook_entry_defers_retry_to_resume(self):
        import io
        import runpy
        import sys
        with tempfile.TemporaryDirectory() as d:
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            args = [sender.__file__, "--outbox", d, "--socket", str(Path(d) / "absent")]
            for flags, delays in [([], []), (["--resume"], [1, 2])]:
                with patch.object(sys, "argv", args + flags), patch.object(sys, "stdin", io.StringIO(json.dumps(event))), \
                        patch.object(sender.time, "sleep") as sleep, patch.object(os, "umask"), self.assertRaises(SystemExit) as result:
                    runpy.run_path(sender.__file__, run_name="__main__")
                self.assertEqual(result.exception.code, 75)
                self.assertEqual([call.args[0] for call in sleep.call_args_list], delays)
                pending, = Path(d).glob("*.json")
                self.assertEqual(json.loads(pending.read_text()), event)

    def test_successful_snapshots_do_not_exhaust_retry_budget(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="0", session_id="s", action="completed")
            box.put(event)
            seen = []

            def send(_, params, timeout):
                seen.append(params["id"])
                if len(seen) < 6:
                    box.put(dict(event, id=str(len(seen))))
                receipt = dict(status="saved", log_id="a", action="completed", seq=len(seen))
                return {"result": {"stream": receipt}}

            with patch.object(sender, "request", side_effect=send):
                self.assertEqual(box.deliver(), 0)
            self.assertEqual(seen, list("012345"))
            self.assertFalse(list(box.root.glob("*.json")))

    def test_corrupt_local_file_never_blocks_followers_or_concurrent_arrivals(self):
        for damage in ("digest", "json", "metadata", "permissions", "oversized_id"):
            with self.subTest(damage=damage), tempfile.TemporaryDirectory() as d:
                box = sender.Outbox(d, "/synthetic")
                event = dict(log_id="log", turn_id="t", id="first", session_id="s", action="completed")
                data = {
                    "digest": json.dumps(dict(event, id="wrong-digest")).encode(),
                    "json": b"{",
                    "metadata": b'{"action":[]}',
                    "permissions": json.dumps(dict(event, id="unsafe")).encode(),
                    "oversized_id": json.dumps(dict(event, action="request_open", request_id=2**64)).encode(),
                }[damage]
                digest = sender.hashlib.sha256(data).hexdigest()
                bad = box.root / (("0"*64 if damage=="digest" else digest)+".json")
                bad.write_bytes(data)
                bad.chmod(0o644 if damage == "permissions" else 0o600)
                os.utime(bad, (1, 1))
                box.put(event)
                seen = []

                def send(_, params, timeout):
                    seen.append(params["id"])
                    if len(seen) == 1:
                        box.put(dict(event, id="next"))
                    receipt = dict(status="saved", log_id="log", action="completed", seq=len(seen))
                    return {"result": {"stream": receipt}}

                with patch.object(sender, "request", side_effect=send), self.assertRaises(ValueError):
                    box.deliver()
                self.assertEqual(seen, ["first", "next"])
                self.assertEqual(list(box.root.glob("*.json")), [bad])
                self.assertEqual(bad.read_bytes(), data)

    def test_existing_damaged_file_cannot_count_as_durable_publication(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            box.put(event)
            box.put(event)
            original, = box.root.glob("*.json")
            original.write_bytes(b"damaged")
            with self.assertRaises(ValueError):
                box.put(event)
            self.assertEqual(original.read_bytes(), b"damaged")

    def test_disappearing_duplicate_is_published_again(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            box.put(event)
            original, = box.root.glob("*.json")
            link = os.link

            def race(source, dest):
                try:
                    link(source, dest)
                except FileExistsError:
                    original.unlink()
                    raise

            with patch.object(os, "link", race):
                box.put(event)
            self.assertTrue(original.is_file())
            self.assertEqual(json.loads(original.read_bytes()), event)

    def test_resume_allows_slow_complete_receipt(self):
        with tempfile.TemporaryDirectory() as d, patch.object(sender.socket,"socket") as connection:
            box = sender.Outbox(d,"/synthetic")
            event = dict(log_id="a",turn_id="b",id="c",session_id="s",action="completed")
            box.put(event)
            key = sender.hashlib.sha256(json.dumps(dict(event, version=1),sort_keys=True).encode()).hexdigest()
            sock = connection.return_value.__enter__.return_value
            sock.recv.return_value = json.dumps({"id":key,"result":{"stream":dict(status="saved",log_id="a",action="completed",seq=1)}}).encode()+b"\n"
            self.assertEqual(box.deliver(resume=True),0)
            self.assertTrue(4.5 < sock.settimeout.call_args.args[0] <= 5)

    def test_bad_wire_receipt_is_retained_without_blocking_the_next_fact(self):
        for bad in [ValueError("wrong receipt"), [], {"error":[]}, {"result":None},
                    {"error":{"message":"review","code":"bad text"}},
                    {"result":{"stream":{"status":"saved","seq":0}}}]:
            with tempfile.TemporaryDirectory() as d:
                box = sender.Outbox(d,"/synthetic")
                for n in ("old","new"):
                    box.put(dict(log_id="a",turn_id="b",id=n,session_id="s",action="completed"))
                for file in box.root.glob("*.json"):
                    t = 1 if json.loads(file.read_text())["id"] == "old" else 2
                    os.utime(file, (t,t))
                good = {"result":{"stream":dict(status="saved",log_id="a",action="completed",seq=1)}}
                with patch.object(sender,"request",side_effect=[bad,good]):
                    self.assertEqual(box.deliver(),75)
                remaining, = Path(d).glob("*.json")
                self.assertEqual(json.loads(remaining.read_text())["id"],"old")

    def test_damaged_hook_reports_review_without_traceback(self):
        import subprocess,sys
        with tempfile.TemporaryDirectory() as d:
            (Path(d)/"broken.json").write_text("{")
            result = subprocess.run([sys.executable,sender.__file__,"--socket","/absent","--resume","--outbox",d],capture_output=True)
            self.assertEqual(result.returncode,74)
            self.assertNotIn(b"Traceback",result.stderr)
            self.assertTrue((Path(d)/"broken.json").exists())

    def test_wrong_receipt_does_not_strand_a_concurrent_hook(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="old", session_id="s", action="completed")
            box.put(event)
            seen = []
            def send(_, params, timeout):
                seen.append(params["id"])
                if params["id"] == "old":
                    box.put(dict(event, id="new"))
                    self.assertEqual(box.deliver(), 0)
                    raise ValueError("wrong receipt")
                return {"result":{"stream":dict(status="saved",log_id="a",action="completed",seq=1)}}
            with patch.object(sender, "request", side_effect=send):
                self.assertEqual(box.deliver(), 75)
            self.assertEqual(seen, ["old","new"])
            remaining, = box.root.glob("*.json")
            self.assertEqual(json.loads(remaining.read_text()), event)

    def test_ambiguous_and_out_of_range_receipts_cannot_consume_pending(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            box.put(dict(log_id="a",turn_id="b",id="c",session_id="s",action="completed"))
            valid = dict(status="saved",log_id="a",action="completed",seq=1)
            for reply in [{"result":{"stream":valid},"error":{"message":"review","code":"conflict"}},
                          {"result":{"stream":dict(valid,seq=2**64)}},
                          {"result":{"stream":dict(valid,action=[])}}]:
                with patch.object(sender, "request", return_value=reply):
                    self.assertEqual(box.deliver(), 75)
                    self.assertEqual(len(list(box.root.glob("*.json"))),1)

    def test_malformed_receipt_budget_survives_reopen_and_duplicate_publish(self):
        with tempfile.TemporaryDirectory() as d:
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            original = json.dumps(event, sort_keys=True).encode()
            with patch.object(sender, "request", side_effect=ValueError("bad receipt")) as send:
                for attempt in range(8):
                    box = sender.Outbox(d, "/synthetic")
                    box.put(event)
                    if attempt < 7:
                        self.assertEqual(box.deliver(),75)
                    else:
                        with self.assertRaises(sender.InvalidPending):
                            box.deliver()
                    self.assertEqual(send.call_count, attempt + 1)
                self.assertEqual(box.deliver(resume=True), 0)
                self.assertEqual(send.call_count, 8)
            self.assertFalse(list(box.root.glob("*.json")))
            archived, = box.root.glob("*.review.invalid_receipt.quarantine")
            self.assertEqual(archived.read_bytes(), original)

    def test_resume_distinguishes_busy_and_damage_from_bad_stdin(self):
        import fcntl, subprocess, sys
        with tempfile.TemporaryDirectory() as d:
            args = [sys.executable, sender.__file__, "--outbox", d, "--socket", "/absent"]
            self.assertEqual(subprocess.run(args, input=b"{", capture_output=True).returncode, 65)
            with (Path(d)/".lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                self.assertEqual(subprocess.run(args + ["--resume"], capture_output=True).returncode, 73)
            self.assertEqual(subprocess.run(args + ["--resume"], capture_output=True).returncode, 0)

    def test_rejected_ingest_does_not_block_thirteen_later_events(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            for i in range(14):
                box.put(dict(log_id="a", turn_id="b", id=str(i), session_id="s", action="completed"))
            for path in box.root.glob("*.json"):
                if json.loads(path.read_text())["id"] == "0":
                    os.utime(path, (1, 1))
            delivered = []
            with patch.object(sender.socket, "socket") as connection:
                client = connection.return_value.__enter__.return_value

                def reply(_):
                    packet = json.loads(client.sendall.call_args.args[0])
                    event = packet["params"]
                    if event["id"] == "0":
                        response = {"error": {"code": "invalid_request", "message": "rejected"}}
                    else:
                        delivered.append(event["id"])
                        receipt = dict(status="saved", log_id="a", action="completed", seq=len(delivered))
                        response = {"result": {"stream": receipt}}
                    return json.dumps(dict(response, id=packet["id"])).encode() + b"\n"

                client.recv.side_effect = reply
                self.assertEqual(box.deliver(), 0)
            self.assertCountEqual(delivered, map(str, range(1, 14)))
            archived, = box.root.glob("*.rejected.invalid_request.quarantine")
            self.assertEqual(json.loads(archived.read_text())["id"], "0")

    def test_only_correlated_ingest_rejection_can_quarantine(self):
        for matching, message in [(True, "unknown method"), (False, "rejected")]:
            with tempfile.TemporaryDirectory() as d:
                box = sender.Outbox(d, "/synthetic")
                event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
                box.put(event)
                path, = box.root.glob("*.json")
                key = sender.hashlib.sha256(json.dumps(dict(event, version=1), sort_keys=True).encode()).hexdigest()
                response = dict(id=key if matching else "", error=dict(code="invalid_request", message=message))
                with patch.object(sender.socket, "socket") as connection:
                    client = connection.return_value.__enter__.return_value
                    client.recv.return_value = json.dumps(response).encode() + b"\n"
                    for _ in range(sender.RECEIPT_LIMIT):
                        self.assertEqual(box.deliver(), 75)
                self.assertEqual(list(box.root.glob("*.json")), [path])
                self.assertFalse(list(box.root.glob("*.quarantine")))

    def test_incomplete_or_unavailable_reply_never_spends_receipt_budget(self):
        for chunks in [
            [b""],
            [b'{"id":', b""],
            [b'not-json\n'],
            [b'{"id":"","error":{"code":"invalid_request","message":"unknown method"}}\n'],
            [b'{"id":"","error":{"code":"server_unavailable","message":"shutdown"}}\n'],
        ]:
            with self.subTest(chunks=chunks), tempfile.TemporaryDirectory() as d:
                box = sender.Outbox(d, "/synthetic")
                box.put(dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed"))
                path, = box.root.glob("*.json")
                with patch.object(sender.socket, "socket") as connection:
                    client = connection.return_value.__enter__.return_value
                    client.recv.side_effect = chunks * sender.RECEIPT_LIMIT
                    for _ in range(sender.RECEIPT_LIMIT):
                        self.assertEqual(box.deliver(), 75)
                self.assertEqual(list(box.root.glob("*.json")), [path])
                self.assertFalse(list(box.root.glob("*.quarantine")))

    def test_deferred_then_unavailable_bounds_request_count(self):
        for message in ["retry", "unavailable"]:
            with self.subTest(message=message), tempfile.TemporaryDirectory() as d:
                box = sender.Outbox(d, "/synthetic")
                for name in ["one", "two"]:
                    box.put(dict(log_id="a", turn_id="b", id=name, session_id="s", action="completed"))
                failure = {"error": {"message": message, "code": "writer_busy"}}
                # Exhausting this list fails immediately on an unbudgeted fifth RPC.
                replies = [ValueError(), failure, failure, failure]
                with patch.object(sender, "request", side_effect=replies) as rpc, \
                        patch.object(sender.time, "sleep") as sleep:
                    self.assertEqual(box.deliver(resume=True), 75)
                    self.assertEqual(rpc.call_count, 4)
                    self.assertEqual([c.args[0] for c in sleep.call_args_list], [1, 2])

    def test_deferred_receipt_and_transport_failure_consume_resume_budget(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            for name in ["bad","offline"]:
                box.put(dict(log_id="a", turn_id="b", id=name, session_id="s", action="completed"))
            for p in box.root.glob("*.json"):
                if json.loads(p.read_text())["id"] == "bad":
                    os.utime(p,(1,1))
            flush = box.flush
            def checked_pass(**kwargs):
                result = flush(**kwargs)
                self.assertFalse(kwargs["deferred"], "transport failure must consume the retry budget")
                return result
            with patch.object(sender,"request",side_effect=[ValueError(), OSError(), OSError(), OSError()]) as rpc, \
                    patch.object(sender.time,"sleep") as sleep, patch.object(box,"flush",checked_pass):
                self.assertEqual(box.deliver(resume=True),75)
                self.assertEqual(rpc.call_count,4)
                self.assertEqual([c.args[0] for c in sleep.call_args_list],[1,2])
                self.assertEqual(len(list(box.root.glob("*.json"))),2)

    def test_deferred_and_damaged_pending_do_not_spin(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            box.put(dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed"))
            (box.root/"damaged.json").write_bytes(b"{")
            with patch.object(sender,"request",side_effect=ValueError()) as rpc:
                deferred=set()
                self.assertFalse(box.flush(deferred=deferred))
                self.assertEqual(deferred,set(box.root.glob("*.json")))
                rpc.assert_called_once()

    def test_retry_yields_first_slot_and_quarantine_stops_republication(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="old", session_id="s", action="completed")
            box.put(event)
            with patch.object(sender, "request", return_value={}):
                self.assertEqual(box.deliver(), 75)
            box.put(dict(event, id="new"))
            good = {"result":{"stream":dict(status="saved", log_id="a", action="completed", seq=2)}}
            with patch.object(sender, "request", side_effect=[good, {}]) as requests:
                self.assertEqual(box.deliver(), 75)
                self.assertEqual([call.args[1]["id"] for call in requests.call_args_list], ["new", "old"])
            with patch.object(sender, "request", return_value={}):
                for _ in range(5):
                    self.assertEqual(box.deliver(), 75)
                with self.assertRaises(sender.InvalidPending):
                    box.deliver()
                with self.assertRaises(sender.InvalidPending):
                    box.put(event)
            self.assertFalse(list(Path(d).glob("*.json")))
            self.assertEqual(len(list(Path(d).glob("*.quarantine"))), 1)

    def test_receipt_counter_rename_is_durable_and_preserves_bytes_on_failure(self):
        with tempfile.TemporaryDirectory() as d:
            box = sender.Outbox(d, "/synthetic")
            event = dict(log_id="a", turn_id="b", id="c", session_id="s", action="completed")
            box.put(event)
            path, = box.root.glob("*.json")
            original = path.read_bytes()
            with patch.object(sender, "request", return_value={}):
                with patch.object(os, "replace", side_effect=OSError), self.assertRaises(OSError):
                    box.deliver()
                self.assertEqual(path.read_bytes(), original)
                with patch.object(box, "sync", wraps=box.sync) as sync:
                    self.assertEqual(box.deliver(),75)
                    sync.assert_called_once_with(box.root)
            renamed, = box.root.glob("*.bad1.json")
            self.assertEqual(renamed.read_bytes(),original)
