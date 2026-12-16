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
# This is an opt-in download. Neither the DLL nor an installer executable
# belongs in the portable package. Re-pin after reviewing a runtime change.
LATEWARP_BASE = b"https://github.com/skuza-oss/vodka-runtimes/releases/download/latewarp-310.7"
LATEWARP_PIN = b"4cd075c1602458f731480db39c8c84965fb15c36e77c5ecc3304a6c199a893d2"


# Native packages have a closed set of copied text files. Check against the
# revision we intend to release, not just a manifest from that same ZIP.
PORTABLE_SOURCES = {
    **{path: path for path in (
        "LICENSE", "README.md", "CHANGELOG.md", "docs/release-rtx-ru.md", "scripts/get-runtimes.ps1",
        "tools/benchmark/Compare-Frames.html", "tools/benchmark/README-RU.txt", "tools/benchmark/compare.py",
        "linux/run.sh", "linux/setup.sh", "linux/common.sh", "linux/README.md",
    )},
    "START-RU.txt": "docs/START-RU.txt",
    "Verify-Portable.ps1": "scripts/Verify-Portable.ps1",
    "Check-Running.ps1": "scripts/Check-Running.ps1",
    "licenses/Archivo-OFL.txt": "launcher/src/fonts/OFL.txt",
    "licenses/D3D12MA-LICENSE.txt": "crates/larp-gpu/d3d12ma/LICENSE.txt",
    "licenses/D3D12MA-NOTICES.txt": "crates/larp-gpu/d3d12ma/NOTICES.txt",
    "licenses/VI-Ultrawide-CREDITS.txt": "crates/larp-ultrawide/CREDITS.txt",
    "licenses/Opus-COPYING.txt": "third-party/opus-1.5.2/COPYING",
    "licenses/libdeflate-COPYING.txt": "third-party/libdeflate-1.27/COPYING",
}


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
    require(os.getenv("GITHUB_SHA", head) == head, "Checkout does not match the workflow commit")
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
    if parts >= (0, 8, 5):
        start = (ROOT / "docs/START-RU.txt").read_text(encoding="utf-8")
        require(start.startswith(f"VODKA {tag} - NVIDIA ver."), "START-RU.txt version mismatch")
    return head[:12].encode(), parts


class WinImage:
    """Bounded PE32+ reads. Never load a candidate EXE or invoke its entry point."""

    def __init__(self, data, at):
        self.data = data
        optional = at + 24
        flags = self.uint(at + 22, 2)
        require(at >= 64 and flags & 0x2002 == 2, "Expected executable, not DLL")
        count = self.uint(at + 6, 2)
        size = self.uint(at + 20, 2)
        require(0 < count <= 96 and size >= 136 and self.uint(optional + 108) >= 3,
                "Invalid PE sections or data directories")
        self.base = self.uint(optional + 24, 8)
        self.directories = optional + 112
        self.sections = [struct.unpack_from("<IIII", data, optional + size + 40 * i + 8)
                         for i in range(count)]
        self.offset(self.uint(optional + 16), 1)  # AddressOfEntryPoint

    def uint(self, at, size=4):
        require(0 <= at and at + size <= len(self.data), "Truncated PE structure")
        return int.from_bytes(self.data[at:at+size], "little")

    def offset(self, rva, size):
        for _, va, raw_size, file_offset in self.sections:
            delta = rva - va
            if (rva > 0 and 0 <= delta and delta + size <= raw_size
                    and file_offset + delta + size <= len(self.data)):
                return file_offset + delta
        raise ValueError("PE address outside file-backed sections")

    def version(self, fixed):
        # IMAGE_DIRECTORY_ENTRY_RESOURCE -> RT_VERSION -> id -> language.
        # A stray string or another language with an old version is not a pass.
        root, length = struct.unpack_from("<II", self.data, self.directories + 16)
        start = self.offset(root, length)

        def at(pos, n):
            require(pos + n <= length, "Truncated PE resource directory")
            return start + pos

        def children(pos):
            table = at(pos, 16)
            count = self.uint(table + 12, 2) + self.uint(table + 14, 2)
            require(count <= 4096, "Unexpected PE resource count")
            return [struct.unpack_from("<II", self.data, at(pos + 16 + i * 8, 8))
                    for i in range(count)]

        def folder(offset):
            require(offset & 0x80000000, "Invalid PE version resource directory")
            return children(offset & 0x7fffffff)

        roots = [offset for kind, offset in children(0) if kind == 16]
        require(len(roots) == 1, "Missing or ambiguous RT_VERSION")
        ids = folder(roots[0])
        require(len(ids) == 1, "Missing or ambiguous version ID")
        langs = folder(ids[0][1])
        require(langs, "Missing version language")
        for _, leaf in langs:
            rva, size = struct.unpack_from("<II", self.data, at(leaf, 16))
            block = self.offset(rva, size)
            require(92 <= self.uint(block, 2) <= size and self.uint(block + 2, 2) == 52
                    and self.data.startswith(fixed, block + 6), "File/product version mismatch")

    def agility(self):
        # The D3D12 loader needs two real, non-forwarded data exports.
        rva, size = struct.unpack_from("<II", self.data, self.directories)
        table = self.offset(rva, 40)
        funcs, names, address, strings, indexes = struct.unpack_from("<5I", self.data, table + 20)
        require(2 <= names <= funcs <= 65536, "Missing Agility SDK exports")
        exports = {}
        for i in range(names):
            name = self.offset(self.uint(self.offset(strings + i * 4, 4)), 1)
            key = self.data[name:name+32].split(b"\0", 1)[0]
            if key not in (b"D3D12SDKPath", b"D3D12SDKVersion"):
                continue
            index = self.uint(self.offset(indexes + i * 2, 2), 2)
            require(index < funcs and key not in exports, "Invalid Agility export")
            ptr = self.uint(self.offset(address + index * 4, 4))
            require(not (rva <= ptr < rva + size), "Forwarded Agility export")
            exports[key] = self.offset(ptr, 8 if key == b"D3D12SDKPath" else 4)
        require(len(exports) == 2, "Missing Agility SDK exports")
        require(self.uint(exports[b"D3D12SDKVersion"]) == 620, "Wrong D3D12SDKVersion")
        path = self.uint(exports[b"D3D12SDKPath"], 8) - self.base
        expected = b".\\D3D12\\\0"
        require(self.data.startswith(expected, self.offset(path, len(expected))), "Wrong D3D12SDKPath")


def executable(data, subsystem, prefix, parts):
    require(data[:2] == b"MZ" and len(data) >= 512, "Not a PE file")
    at, = struct.unpack_from("<I", data, 60)
    require(data[at:at+6] == b"PE\0\0\x64\x86" and data[at+24:at+26] == b"\x0b\x02"
            and struct.unpack_from("<H", data, at+92)[0] == subsystem, "Invalid PE32+ target")
    role = b"runner" if subsystem == 3 else b"launcher"
    image = WinImage(data, at)
    major, minor, patch = parts
    ms, ls = major << 16 | minor, patch << 16
    fixed = "VS_VERSION_INFO\0\0".encode("utf-16le") + struct.pack("<6I", 0xfeef04bd, 0x10000, ms, ls, ms, ls)
    if parts >= (0, 8, 2):
        # Compiled-in cfg marker, not a signature or proof of compiler optimizations.
        require(b"VODKA-TARGET:x86_64-pc-windows-msvc;" in data, "Expected native MSVC build")
    if subsystem == 2 or parts >= (0, 8, 2):
        image.version(fixed)
    if subsystem == 3:
        if parts >= (0, 8, 2):
            require(b"VODKA-CPU:x86-64-v3;" in data, "Missing x86-64-v3 runtime marker")
        image.agility()
        require(".".join(map(str, parts)).encode() in data, "Runtime version missing")
    require(MARKER + b"VODKA-ROLE:" + role + b";" in data, "Wrong release channel")
    require(set(re.findall(rb"VODKA-ROLE:([a-z]+);", data)) == {role}, "Wrong executable role")
    ids = set(re.findall(rb"VODKA-BUILD-ID:([a-z0-9-]+);", data))
    require(len(ids) == 1, "Expected one build identity")
    stamp = ids.pop()
    require(re.fullmatch(prefix + rb"-[0-9]{14}", stamp), "Stale build or wrong commit")
    return stamp


def check_latewarp(launcher, script):
    # Sanity-check the actual ZIP rather than only the two source catalogs.
    # This is not a signature check; CI separately runs the Windows installer.
    markers = (LATEWARP_BASE, LATEWARP_PIN, b"nvngx_latewarp.dll")
    require(b"dlss-latewarp" in launcher and all(m in launcher for m in markers),
            "Missing or stale Frame Warp launcher catalog")
    require(b"DLSSLATEWARP" in script and all(m in script for m in markers),
            "Missing or stale Frame Warp script catalog")
    source = (ROOT / "scripts/get-runtimes.ps1").read_bytes()
    require(source.replace(b"\r\n", b"\n") == script.replace(b"\r\n", b"\n"),
            "Packaged runtime installer differs from checkout")


def check_native_payload(z, names):
    shaders = {n for n in names if n.startswith("shader-replace/")}
    expected = PORTABLE_SOURCES.keys() | {"vodka.exe", "vodka-launcher.exe", "vodka-portable.txt", SUMS}
    require(expected <= names, f"Missing portable files: {sorted(expected - names)}")
    require(names - shaders == expected, f"Unexpected bundled files: {sorted(names - shaders - expected)}")
    require(len(shaders) == 182 and sum(n.endswith(".dxil") for n in shaders) == 96,
            "Expected 96 DXIL files and 86 shader metadata files")
    for name, path in PORTABLE_SOURCES.items():
        source = (ROOT / path).read_bytes()
        data = z.read(name)
        # Git may use CRLF on the Windows builder but LF on a release reviewer.
        # Shell scripts are pinned to LF by .gitattributes and must run as-is.
        if not name.endswith(".sh"):
            source = source.replace(b"\r\n", b"\n")
            data = data.replace(b"\r\n", b"\n")
        require(data and data == source, f"Packaged {name} differs from checkout")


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
            require(item.orig_filename == name and not item.flag_bits & 1
                    and re.fullmatch(r"[a-zA-Z0-9._/-]+", name)
                    and all(part and not part.endswith(".") for part in name.split("/"))
                    and stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG)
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
        if parts >= (0, 8, 2):
            require(not names.intersection({"docs/BUILD-GNU.txt", "WebView2Loader.dll"}),
                    "Stale GNU bootstrap in native MSVC package")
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
        stamp = executable(core, 3, prefix, parts)
        require(executable(launcher, 2, prefix, parts) == stamp, "Launcher and core do not match")
        if parts >= (0, 8, 3):
            check_latewarp(launcher, z.read("scripts/get-runtimes.ps1"))
        if parts >= (0, 8, 5):
            check_native_payload(z, names)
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
