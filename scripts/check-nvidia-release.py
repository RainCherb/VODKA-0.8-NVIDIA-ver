#!/usr/bin/env python3
"""Read-only, offline release gate. Python 3.11+. No account or API token required."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import subprocess
import sys
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
REPO = "RainCherb/VODKA-0.8-NVIDIA-ver"
ARCHIVE = "vodka-win64.zip"
SUMS = "SHA256SUMS.txt"
# Protocol marker, NOT a repository URL; shared by every pair since v0.8.0.
MARKER = b"VODKA-CHANNEL:RainCherb/vodka-rtx;"
BOOTSTRAP = {"vodka-portable.txt", "WebView2Loader.dll"}
LIMIT = 256 << 20


def require(value, message):
    if not value:
        raise ValueError(message)


def git(*args):
    return subprocess.check_output(["git", "-C", str(ROOT), *args], text=True).strip()


def repository(name, tag):
    require(name == REPO and os.getenv("GITHUB_REPOSITORY", REPO) == REPO, "Wrong repository")
    require(os.getenv("GITHUB_REPOSITORY_ID", "1497128153") == "1497128153"
            and os.getenv("GITHUB_REPOSITORY_OWNER_ID", "175259375") == "175259375",
            "Wrong GitHub repository or owner ID")
    if "origin" in git("remote").splitlines():
        bases = {f"https://github.com/{REPO}", f"git@github.com:{REPO}", f"ssh://git@github.com/{REPO}"}
        for mode in [[], ["--push"]]:
            urls = git("remote", "get-url", *mode, "--all", "origin").splitlines()
            require(len(urls) == 1 and urls[0].removesuffix(".git") in bases, "Wrong origin")
    require(re.fullmatch(r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", tag),
            "Use a canonical stable tag, e.g. v0.8.0")
    version = tag[1:]
    parts = tuple(map(int, version.split(".")))
    require(parts >= (0, 8, 0) and max(parts) <= 65535, "Unsupported tag")
    head = git("rev-parse", "HEAD")
    if git("tag", "--list", tag):
        require(git("rev-parse", f"refs/tags/{tag}^{{commit}}") == head, "Tag is not at HEAD")
    require(not git("status", "--porcelain", "--untracked-files=normal"), "Build from a clean checkout")
    for path, name in (("apps/larp/Cargo.toml", "larp"), ("launcher/src-tauri/Cargo.toml", "larp-launcher"),
                       ("Cargo.lock", "larp"), ("launcher/src-tauri/Cargo.lock", "larp-launcher")):
        pkg = tomllib.loads((ROOT / path).read_text(encoding="utf-8"))["package"]
        table = pkg if isinstance(pkg, list) else [pkg]
        require([entry["version"] for entry in table if entry["name"] == name] == [version], path)
    for path in ["launcher/package.json", "launcher/src-tauri/tauri.conf.json"]:
        require(json.loads((ROOT / path).read_bytes())["version"] == version, path)
    heading = re.search(r"^## (\d\S*)", (ROOT / "CHANGELOG.md").read_text(encoding="utf-8"), re.M)
    require(heading and heading[1] == version, "CHANGELOG.md version mismatch")
    return head[:12].encode(), parts


def executable(data, subsystem, prefix):
    require(data[:2] == b"MZ" and len(data) >= 512, "Not a PE file")
    at, = struct.unpack_from("<I", data, 60)
    require(data[at:at+6] == b"PE\0\0\x64\x86" and data[at+24:at+26] == b"\x0b\x02"
            and struct.unpack_from("<H", data, at+92)[0] == subsystem, "Invalid PE32+ target")
    role = b"runner" if subsystem == 3 else b"launcher"
    require(MARKER + b"VODKA-ROLE:" + role + b";" in data, "Wrong release channel")
    require(set(re.findall(rb"VODKA-ROLE:([a-z]+);", data)) == {role}, "Wrong executable role")
    ids = set(re.findall(rb"VODKA-BUILD-ID:([a-z0-9-]+);", data))
    require(len(ids) == 1, "Expected one build identity")
    stamp = ids.pop()
    require(re.fullmatch(prefix + rb"-[0-9]{14}", stamp), "Stale build or wrong commit")
    return stamp


def check(dist, prefix, parts):
    path = dist / ARCHIVE
    sums = dist / SUMS
    require(all(p.is_file() and not p.is_symlink() for p in (path, sums)), "Missing asset or link")
    require(0 < path.stat().st_size <= LIMIT and sums.stat().st_size <= 1024, "Invalid asset size")
    digest = hashlib.file_digest
    with path.open("rb") as stream:
        outer = digest(stream, "sha256").hexdigest()
    require(sums.read_bytes().replace(b"\r\n", b"\n") == f"{outer}  {ARCHIVE}\n".encode(),
            "Invalid outer SHA256SUMS.txt")
    with zipfile.ZipFile(path) as z:
        info = z.infolist()
        names = {item.filename for item in info}
        require(0 < len(info) <= 4096 and len({n.casefold() for n in names}) == len(info), "Duplicated ZIP names")
        require(sum(m.file_size for m in info) <= LIMIT, "ZIP expands beyond the update limit")
        for item in info:
            name = item.filename
            require(re.fullmatch(r"[a-zA-Z0-9._/-]+", name)
                    and all(part and not part.endswith(".") for part in name.split("/"))
                    and not stat.S_ISLNK(item.external_attr >> 16)
                    and item.file_size <= 128 << 20 and item.compress_type in (0, 8), "Unexpected ZIP entry")
        required = {"vodka.exe", "vodka-launcher.exe", "LICENSE",
                    "README.md", "CHANGELOG.md", SUMS, "vodka-portable.txt", "Verify-Portable.ps1",
                    "Check-Running.ps1", "START-RU.txt", "docs/release-rtx-ru.md",
                    "tools/benchmark/Compare-Frames.html", "tools/benchmark/README-RU.txt",
                    "tools/benchmark/compare.py", "scripts/get-runtimes.ps1"}
        allowed = required | BOOTSTRAP | {"docs/BUILD-GNU.txt", "linux/run.sh", "linux/setup.sh",
                    "linux/common.sh", "linux/README.md"}
        allowed |= {"licenses/" + s + ".txt" for s in ("Archivo-OFL", "D3D12MA-LICENSE",
                    "D3D12MA-NOTICES", "DEPENDENCIES", "GCC-runtime", "MinGW-w64", "Opus-COPYING",
                    "VI-Ultrawide-CREDITS", "WebView2-LICENSE", "libdeflate-COPYING")}
        require(required <= names and not z.read("vodka-portable.txt"), "Incomplete portable ZIP")
        require(all(n in allowed or n.startswith("shader-replace/") for n in names), "Unexpected bundled file")
        hashes = {n: hashlib.sha256(z.read(n)).hexdigest() for n in names - {SUMS}}
        if "WebView2Loader.dll" in names:
            require(hashes["WebView2Loader.dll"] == "86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5",
                    "Unexpected WebView2 loader")
        inner = "".join(f"{hashes[n]}  {n}\n" for n in sorted(hashes.keys() - BOOTSTRAP))
        require(z.read(SUMS).replace(b"\r\n", b"\n") == inner.encode(), "Inner manifest mismatch")
        pack = hashlib.sha256()
        for name in sorted(n for n in hashes if n.startswith("shader-replace/")):
            pack.update(name.removeprefix("shader-replace/").encode() + b"\0" + bytes.fromhex(hashes[name]))
        pin = re.findall(r'(?m)^const SHADER_PACK_SHA256:\s*&str\s*=\s*"([0-9a-f]{64})";',
                         (ROOT / "launcher/src-tauri/src/pcsetup.rs").read_text(encoding="utf-8"))
        require(pin == [pack.hexdigest()], "Shader pack mismatch")
        core, launcher = z.read("vodka.exe"), z.read("vodka-launcher.exe")
        stamp = executable(core, 3, prefix)
        require(executable(launcher, 2, prefix) == stamp, "Launcher and core do not match")
        major, minor, patch = parts
        ms, ls = major << 16 | minor, patch << 16
        fixed = "VS_VERSION_INFO\0\0".encode("utf-16le") + struct.pack("<6I", 0xfeef04bd, 0x10000, ms, ls, ms, ls)
        require(fixed in launcher, "Launcher version does not match the tag")
        require(".".join(map(str, parts)).encode() in core, "Runtime version missing")
        print(f"PASS {REPO} {stamp.decode()}, {len(info)} files, SHA-256 {outer}")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--repo", required=True)
    cli.add_argument("--tag", required=True)
    cli.add_argument("--dist", type=Path, default=Path("dist"))
    args = cli.parse_args()
    try:
        check(args.dist, *repository(args.repo, args.tag))
    except (ValueError, KeyError, OSError, struct.error, zipfile.BadZipFile, subprocess.CalledProcessError) as error:
        sys.exit(f"Release check failed: {error}")
