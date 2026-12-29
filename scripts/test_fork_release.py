import hashlib
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

from scripts import fork_release as release


class ForkReleaseTests(unittest.TestCase):
    def test_linux_dependencies_must_be_identifiable_and_within_budget(self):
        symbols = "(GLIBC_2.9) a\n(GLIBC_2.34) b"
        self.assertEqual(release.glibc_version(symbols), "2.34")
        for invalid in ("", symbols + "\n(GLIBC_2.35) c", "(GLIBC_PRIVATE) x"):
            with self.subTest(invalid), self.assertRaises(ValueError):
                release.glibc_version(invalid)

    def test_manifest_binds_both_verified_assets_to_the_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
            for name in ("herdr-linux-x86_64", "herdr-macos-aarch64"):
                path = root / name
                path.write_bytes(name.encode())
                release.checksum(path)
            with self.assertRaises(ValueError):
                release.manifest(root, "0" * 40)
            release.manifest(root, sha)
            file = root / "release.json"
            info = json.loads(file.read_bytes())
            self.assertEqual(info["commit"], sha)
            self.assertEqual(info["release"], sha[:12])
            self.assertEqual(info["protocol"], 22)
            self.assertEqual(info["endpoint_generation"], 1)
            self.assertEqual(info["handoff_versions"], [1, 2])
            self.assertEqual(info["assets"][release.LINUX]["glibc_ceiling"], "2.34")
            self.assertEqual(set(info["assets"]), {"x86_64-unknown-linux-gnu", "aarch64-apple-darwin"})
            self.assertEqual(
                info["assets"]["aarch64-apple-darwin"]["sha256"],
                hashlib.sha256(b"herdr-macos-aarch64").hexdigest(),
            )
            self.assertEqual(
                (root / "release.json.sha256").read_text(),
                f"{hashlib.sha256(file.read_bytes()).hexdigest()}  release.json\n",
            )
            path.write_bytes(b"corrupted")
            with self.assertRaises(ValueError):
                release.manifest(root, sha)
            path.unlink()
            with self.assertRaises(FileNotFoundError):
                release.manifest(root, sha)
