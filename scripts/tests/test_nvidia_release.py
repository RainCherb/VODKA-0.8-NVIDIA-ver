"""Offline release contract. Fixture EXEs are data only; never execute them."""
import contextlib
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location("gate", Path(__file__).parents[1] / "check-nvidia-release.py")
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)
PREFIX = b"0123456789ab"
VERSION = (0, 8, 6)
STAMP = PREFIX + b"-20261215052000"
RUNTIME = b" ".join((gate.LATEWARP_BASE, gate.LATEWARP_PIN, b"nvngx_latewarp.dll"))
INSTALLER = b"DLSSLATEWARP " + RUNTIME + b"\n"


def image(launcher=False, stamp=STAMP, parts=VERSION):
    """Just enough PE32+ structure to test resource and Agility directory reads."""
    data = bytearray(4096)
    data[:2] = b"MZ"
    put = lambda offset, fmt, *values: struct.pack_into("<" + fmt, data, offset, *values)
    pe, opt, raw, base = 0x80, 0x98, 0x200, 0x140000000
    put(60, "I", pe)
    put(pe, "4sHH12xHH", b"PE\0\0", 0x8664, 1, 240, 2)
    put(opt, "H", 0x20b)
    put(opt + 16, "I", 0x1000)
    put(opt + 24, "Q", base)
    put(opt + 68, "H", 2 if launcher else 3)
    put(opt + 108, "I", 16)
    put(opt + 240 + 8, "IIII", 0xe00, 0x1000, 0xe00, raw)
    # A single RT_VERSION -> id 1 -> en-US entry.
    put(opt + 128, "II", 0x1000, 0x200)
    for pos, kind, child in [(0, 16, 0x80000018), (24, 1, 0x80000030), (48, 1033, 72)]:
        put(raw + pos + 14, "HII", 1, kind, child)
    put(raw + 72, "IIII", 0x1080, 92, 0, 0)
    ms, ls = parts[0] << 16 | parts[1], parts[2] << 16
    put(raw + 128, "HHH34s6I", 92, 52, 0, "VS_VERSION_INFO\0\0".encode("utf-16le"),
        0xfeef04bd, 0x10000, ms, ls, ms, ls)
    if not launcher:
        put(opt + 112, "II", 0x1200, 0x100)
        put(raw + 0x200 + 20, "5I", 2, 2, 0x1230, 0x1238, 0x1240)
        put(raw + 0x230, "4I2H", 0x1300, 0x1308, 0x1250, 0x1270, 0, 1)
        put(raw + 0x250, "32s32s", b"D3D12SDKPath", b"D3D12SDKVersion")
        put(raw + 0x300, "QI", base + 0x1320, 620)
        put(raw + 0x320, "12s", b".\\D3D12\\")
    role = b"launcher" if launcher else b"runner"
    put(0x700, "250s", gate.MARKER + b"VODKA-ROLE:" + role + b";VODKA-BUILD-ID:" + stamp
        + b";VODKA-TARGET:x86_64-pc-windows-msvc;" + ".".join(map(str, VERSION)).encode()
        + (b"" if launcher else b"VODKA-CPU:x86-64-v3;"))
    if launcher:
        put(0x900, "256s", b"dlss-latewarp " + RUNTIME)
    return bytes(data)


def sha(data):
    return hashlib.sha256(data).hexdigest()


class PortableGate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        pcsetup = self.root / "launcher/src-tauri/src/pcsetup.rs"
        pcsetup.parent.mkdir(parents=True)
        self.files = dict.fromkeys(gate.PORTABLE_SOURCES, b"fixture\n")
        self.files["START-RU.txt"] = b"VODKA v0.8.6 - NVIDIA ver.  |  Windows x64\n"
        self.files["CHANGELOG.md"] = b"## 0.8.6\n"
        self.files["scripts/get-runtimes.ps1"] = INSTALLER
        for name, path in gate.PORTABLE_SOURCES.items():
            dest = self.root / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(self.files[name])
        self.files["scripts/get-runtimes.ps1"] = INSTALLER.replace(b"\n", b"\r\n")
        self.files["vodka.exe"] = image()
        self.files["vodka-launcher.exe"] = image(True)
        self.files["vodka-portable.txt"] = b""
        self.shader = "shader-replace/0000000000000000.compute.dxil"
        for index in range(182):
            ext = "dxil" if index < 96 else "views"
            self.files[f"shader-replace/{index:016x}.compute.{ext}"] = b"fixture shader"
        self.pin_shaders()

    def pin_shaders(self):
        pin = hashlib.sha256()
        for name in sorted(n for n in self.files if n.startswith("shader-replace/")):
            pin.update(name.removeprefix("shader-replace/").encode() + b"\0" + hashlib.sha256(self.files[name]).digest())
        pcsetup = self.root / "launcher/src-tauri/src/pcsetup.rs"
        pcsetup.write_text(f'const SHADER_PACK_SHA256: &str = "{pin.hexdigest()}";\n', encoding="utf-8")

    def pack(self, *, inner=None, dist=None):
        archive = (dist or self.root) / gate.ARCHIVE
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
            for name, data in self.files.items():
                z.writestr(name, data)
            if inner is None:
                managed = sorted(self.files.keys() - gate.BOOTSTRAP)
                inner = "".join(f"{sha(self.files[n])}  {n}\n" for n in managed)
            z.writestr(gate.SUMS, inner)
        (archive.parent / gate.SUMS).write_bytes(f"{sha(archive.read_bytes())}  {gate.ARCHIVE}\n".encode())

    def check(self):
        with patch.object(gate, "ROOT", self.root), contextlib.redirect_stdout(io.StringIO()):
            gate.check(self.root, PREFIX, VERSION)

    def test_native_pair(self):
        self.pack()
        self.check()

    def test_release_entry_point_checks_commit_tag_and_start_guide(self):
        # A tiny isolated Git checkout exercises the same command line used in
        # CI. The synthetic PE files below are deliberately never launched.
        script = self.root / "scripts/check-nvidia-release.py"
        shutil.copyfile(gate.__file__, script)
        for base, name in (("apps/larp", "larp"), ("launcher/src-tauri", "larp-launcher")):
            (self.root / base).mkdir(parents=True, exist_ok=True)
            meta = f'name = "{name}"\nversion = "0.8.6"\n'
            (self.root / base / "Cargo.toml").write_text("[package]\n" + meta)
            lock = self.root if name == "larp" else self.root / base
            (lock / "Cargo.lock").write_text("[[package]]\n" + meta)
        for path in ("launcher/package.json", "launcher/src-tauri/tauri.conf.json"):
            (self.root / path).write_text('{"version":"0.8.6"}')
        (self.root / ".gitignore").write_text("/dist/\n")

        def git(*args):
            return subprocess.check_output(["git", "-C", str(self.root), *args], text=True).strip()

        git("init", "--quiet")
        git("config", "core.autocrlf", "false")
        git("add", ".")
        git("-c", "user.name=Release QA", "-c", "user.email=qa@example.invalid",
            "commit", "--quiet", "--no-gpg-sign", "-m", "Release fixture")
        head = git("rev-parse", "HEAD")
        git("-c", "tag.gpgSign=false", "tag", "v0.8.6")
        stamp = head[:12].encode() + STAMP[12:]
        self.files["vodka.exe"] = image(stamp=stamp)
        self.files["vodka-launcher.exe"] = image(True, stamp)
        dist = self.root / "dist"
        dist.mkdir()
        self.pack(dist=dist)

        def run(sha, tag="v0.8.6"):
            return subprocess.run([sys.executable, "-B", str(script), "--repo", gate.REPO, "--tag", tag],
                                  cwd=self.root, env={**os.environ, "GITHUB_SHA": sha},
                                  capture_output=True, text=True)

        result = run(head)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("207 files", result.stdout)
        self.assertIn("workflow commit", run("0" * 40).stderr)
        self.assertNotEqual(run(head, "v0.8.7").returncode, 0)
        (self.root / "docs/START-RU.txt").write_text("VODKA v0.8.5 - NVIDIA ver.")
        git("-c", "user.name=Release QA", "-c", "user.email=qa@example.invalid",
            "commit", "-am", "Stale start guide", "--quiet", "--no-gpg-sign")
        head = git("rev-parse", "HEAD")
        self.assertIn("Tag is not at HEAD", run(head).stderr)
        git("tag", "-d", "v0.8.6")
        self.assertIn("START-RU.txt version mismatch", run(head).stderr)

    def test_no_missing_or_retired_managed_files_with_fresh_checksums(self):
        for name in ("licenses/Archivo-OFL.txt", "licenses/Opus-COPYING.txt", "linux/common.sh"):
            with self.subTest(name=name), patch.dict(self.files):
                del self.files[name]
                self.pack()
                with self.assertRaisesRegex(ValueError, "Missing portable files"):
                    self.check()
        self.files["licenses/GCC-runtime.txt"] = b"obsolete"
        self.pack()
        with self.assertRaisesRegex(ValueError, "Unexpected bundled files"):
            self.check()

    def test_managed_text_matches_source_not_just_the_adjacent_manifest(self):
        for name in ("Check-Running.ps1", "Verify-Portable.ps1", "tools/benchmark/compare.py",
                     "licenses/VI-Ultrawide-CREDITS.txt", "docs/release-rtx-ru.md", "linux/run.sh"):
            with self.subTest(name=name), patch.dict(self.files, {name: b"old version"}):
                self.pack()
                with self.assertRaisesRegex(ValueError, "differs from checkout"):
                    self.check()
        self.files["README.md"] = b"fixture\r\n"
        self.pack()
        self.check()
        self.files["linux/run.sh"] = b"fixture\r\n"
        self.pack()
        with self.assertRaisesRegex(ValueError, "differs from checkout"):
            self.check()

    def test_shader_counts_remain_required_even_if_the_fingerprint_is_changed(self):
        del self.files[self.shader]
        for extra in ({}, {"shader-replace/ffffffffffffffff.pixel.views": b"metadata"}):
            with self.subTest(extra=extra), patch.dict(self.files, extra):
                self.pin_shaders()
                self.pack()
                with self.assertRaisesRegex(ValueError, "96 DXIL"):
                    self.check()

    def test_both_frame_warp_installers_must_carry_the_reviewed_runtime(self):
        for name, kind in [("vodka-launcher.exe", "launcher"), ("scripts/get-runtimes.ps1", "script")]:
            for marker in (gate.LATEWARP_BASE, gate.LATEWARP_PIN, b"nvngx_latewarp.dll"):
                bad = self.files[name].replace(marker, b"0" * len(marker))
                with self.subTest(file=name, marker=marker), patch.dict(self.files, {name: bad}):
                    self.pack()
                    with self.assertRaisesRegex(ValueError, "Frame Warp " + kind + " catalog"):
                        self.check()

    def test_changed_runtime_script_rejected_despite_matching_catalog_and_checksums(self):
        self.files["scripts/get-runtimes.ps1"] += b"unreviewed changes"
        self.pack()
        with self.assertRaisesRegex(ValueError, "differs from checkout"):
            self.check()

    def test_outer_digest(self):
        self.pack()
        (self.root / gate.SUMS).write_text("0" * 64 + "  vodka-win64.zip\n")
        with self.assertRaisesRegex(ValueError, "outer"):
            self.check()

    def test_inner_digest_covers_only_managed_files(self):
        self.pack(inner=sha(b"") + "  vodka-portable.txt\n")
        with self.assertRaisesRegex(ValueError, "Inner manifest"):
            self.check()

    def test_wrong_versions_even_if_ascii_version_is_present(self):
        for launcher in (False, True):
            name = "vodka-launcher.exe" if launcher else "vodka.exe"
            with self.subTest(name=name), patch.dict(self.files, {name: image(launcher, parts=(0, 8, 1))}):
                self.pack()
                with self.assertRaisesRegex(ValueError, "version mismatch"):
                    self.check()

    def test_wrong_build_identity_or_channel(self):
        launcher = image(True)
        for data, error in [
            (image(True, PREFIX + b"-20261215052001"), "do not match"),
            (image(True, b"ffffffffffff-20261215052000"), "Stale build"),
            (launcher.replace(b"RainCherb", b"SomeOther"), "Wrong release channel"),
            (launcher.replace(b"ROLE:launcher;", b"ROLE:runnerxx;"), "Wrong release channel"),
            (launcher.replace(b"msvc;", b"gnu_;"), "MSVC"),
            (launcher + b"VODKA-BUILD-ID:0123456789ab-20261215052001;", "one build identity"),
        ]:
            with self.subTest(error=error), patch.dict(self.files, {"vodka-launcher.exe": data}):
                self.pack()
                with self.assertRaisesRegex(ValueError, error):
                    self.check()

    def test_cpu_target(self):
        self.files["vodka.exe"] = image().replace(b"VODKA-CPU:x86-64-v3;", b"")
        self.pack()
        with self.assertRaisesRegex(ValueError, "x86-64-v3"):
            self.check()

    def test_invalid_pe_or_agility_sdk(self):
        for pos, fmt, value, error in [
            (0x80 + 22, "H", 0x2002, "not DLL"),
            (0x98 + 16, "I", 0, "outside file-backed"),
            (0x98 + 128, "I", 0x1fff, "outside file-backed"),
            (0x200 + 16, "I", 1, "RT_VERSION"),
            (0x200 + 128 + 40 + 20, "I", 65536, "version mismatch"),
            (0x200 + 0x200 + 24, "I", 1, "Agility SDK exports"),
            (0x200 + 0x230, "I", 0x1201, "Forwarded"),
            (0x200 + 0x308, "I", 619, "D3D12SDKVersion"),
            (0x200 + 0x320, "B", 0, "D3D12SDKPath"),
        ]:
            data = bytearray(image())
            struct.pack_into("<" + fmt, data, pos, value)
            with self.subTest(pos=pos), patch.dict(self.files, {"vodka.exe": bytes(data)}):
                self.pack()
                with self.assertRaisesRegex(ValueError, error):
                    self.check()

    def test_changed_shader_rejected_despite_regenerated_checksums(self):
        self.files[self.shader] = b"different data"
        self.pack()
        with self.assertRaisesRegex(ValueError, "Shader pack mismatch"):
            self.check()

    def test_no_bootstrap_or_user_data_in_update(self):
        for name, error in [
            ("docs/BUILD-GNU.txt", "Stale GNU bootstrap"),
            ("WebView2Loader.dll", "Stale GNU bootstrap"),
            ("dlss/nvngx_latewarp.dll", "Unexpected bundled"),
            ("nvngx_latewarp.dll", "Unexpected bundled"),
            ("launcher-config.json", "Unexpected bundled"),
            ("data/save", "Unexpected bundled"),
            ("VODKA.EXE", "Duplicated ZIP names"),
            ("../cache/index.bin", "Unexpected ZIP entry"),
        ]:
            with self.subTest(name=name), patch.dict(self.files, {name: b"test"}):
                self.pack()
                with self.assertRaisesRegex(ValueError, error):
                    self.check()


if __name__ == "__main__":
    unittest.main()
