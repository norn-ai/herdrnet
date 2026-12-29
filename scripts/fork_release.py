#!/usr/bin/env python3
"""Stage a native fork binary or assemble the release from both CI artifacts."""

import argparse
import hashlib
import json
import re
import shutil
import subprocess
from pathlib import Path

LINUX = "x86_64-unknown-linux-gnu"
MACOS = "aarch64-apple-darwin"
ASSETS = {LINUX: "herdr-linux-x86_64", MACOS: "herdr-macos-aarch64"}
GLIBC_LIMIT = (2, 34)


def glibc_version(symbols: str) -> str:
    versions = re.findall(r"\bGLIBC_([\w.]+)", symbols)
    if not versions or any(not re.fullmatch(r"\d+(?:\.\d+)+", v) for v in versions):
        raise ValueError("missing or unknown glibc version requirement")
    highest = max(tuple(map(int, v.split("."))) for v in versions)
    if highest > GLIBC_LIMIT:
        raise ValueError(f"glibc requirement {highest} exceeds {GLIBC_LIMIT}")
    return ".".join(map(str, highest))


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def checksum(path: Path) -> None:
    path.with_name(path.name + ".sha256").write_text(f"{digest(path)}  {path.name}\n")


def stage(root: Path, target: str, binary: Path) -> None:
    root.mkdir(parents=True, exist_ok=True)
    path = root / ASSETS[target]
    shutil.copyfile(binary, path)
    path.chmod(0o755)
    if target == LINUX:
        symbols = subprocess.check_output(["objdump", "-p", path], text=True)
        if "file format elf64-x86-64" not in symbols:
            raise ValueError("expected an x86-64 ELF executable")
        print("Highest required glibc version:", glibc_version(symbols))
    else:
        if subprocess.check_output(["lipo", "-archs", path], text=True).strip() != "arm64":
            raise ValueError("expected an arm64 Mach-O executable")
        subprocess.run(["codesign", "--force", "--sign", "-", path], check=True)
        subprocess.run(["codesign", "--verify", "--strict", path], check=True)
    subprocess.run([path.resolve(), "--version"], check=True)
    checksum(path)


def constant(path: str, name: str) -> int:
    matches = re.findall(rf"\bconst {name}: u32 = (\d+);", Path(path).read_text())
    if len(matches) != 1:
        raise ValueError(f"expected one definition of {name} in {path}")
    return int(matches[0])


def manifest(root: Path, commit: str) -> None:
    def revision(ref: str) -> str:
        return subprocess.check_output(["git", "rev-parse", ref], text=True).strip()

    if commit != revision("HEAD"):
        raise ValueError("checkout does not match the release commit")
    assets = {}
    for target, name in ASSETS.items():
        binary = root / name
        sha = digest(binary)
        if (root / (name + ".sha256")).read_text() != f"{sha}  {name}\n":
            raise ValueError(f"checksum mismatch for {name}")
        assets[target] = {"name": name, "sha256": sha, "size": binary.stat().st_size}
    assets[LINUX]["glibc_ceiling"] = ".".join(map(str, GLIBC_LIMIT))

    # The sender upgrades the base format for requests and hook reports.
    lifecycle = Path("src/server/headless/lifecycle.rs").read_text()
    extended, = re.findall(r"manifest\.version = (\d+);", lifecycle)
    info = {
        "schema": 1,
        "release": commit[:12],
        "commit": commit,
        "protocol": constant("src/protocol/wire.rs", "PROTOCOL_VERSION"),
        "endpoint_generation": constant("src/protocol/endpoint.rs", "ENDPOINT_PROTOCOL_GENERATION"),
        "handoff_versions": [constant("src/server/handoff.rs", "HANDOFF_VERSION"), int(extended)],
        "trees": {
            path: revision("HEAD:" + path)
            for path in ("src/integration", "src/detect/manifests", "distribution", "assets")
        },
        "assets": assets,
    }
    path = root / "release.json"
    path.write_text(json.dumps(info, indent=2) + "\n")
    checksum(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True, dest="command")
    build = commands.add_parser("stage")
    build.add_argument("target", choices=ASSETS)
    build.add_argument("binary", type=Path)
    build.add_argument("directory", type=Path)
    publish = commands.add_parser("manifest")
    publish.add_argument("commit")
    publish.add_argument("directory", type=Path)
    args = parser.parse_args()
    if args.command == "stage":
        stage(args.directory, args.target, args.binary)
    else:
        manifest(args.directory, args.commit)
