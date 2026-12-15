#!/usr/bin/env python3
"""Bump all six VODKA NVIDIA edition Windows release version fields.

No publishing, Git mutation or network access. Run from a checkout with Python 3.11+.
"""
import argparse
import json
from pathlib import Path
import re
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
FIELDS = (
    ("apps/larp/Cargo.toml", "manifest", "larp"),
    ("Cargo.lock", "lock", "larp"),
    ("launcher/src-tauri/Cargo.toml", "manifest", "larp-launcher"),
    ("launcher/src-tauri/Cargo.lock", "lock", "larp-launcher"),
    ("launcher/package.json", "json", ""),
    ("launcher/src-tauri/tauri.conf.json", "json", ""),
)


def stable(value):
    if not re.fullmatch(r"(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}", value):
        raise ValueError(f"ASCII stable version X.Y.Z required: {value!r}")
    parts = tuple(map(int, value.split(".")))
    if any(n > 65535 for n in parts):
        raise ValueError("Version parts must fit the Windows file-version resource (0–65535).")
    return parts


def locate(text, kind, name):
    """Return one precise value span, while checking the parsed identity."""
    if kind == "json":
        version = json.loads(text)["version"]
        matches = list(re.finditer(r'(?m)^  "version":\s*"([^"\r\n]+)"', text))
    else:
        doc = tomllib.loads(text)
        if kind == "manifest":
            package = doc["package"]
            if package["name"] != name:
                raise ValueError(f"Expected crate {name}")
            version = package["version"]
            matches = []
            for section in re.finditer(r"(?m)^\[package\]\r?$\n(?P<body>(?:(?!^\[).|\n)*)", text):
                inner = re.compile(r'(?m)^version\s*=\s*"([^"\r\n]+)"')
                matches.extend(inner.finditer(text, section.start("body"), section.end("body")))
        else:
            versions = [item["version"] for item in doc["package"] if item["name"] == name]
            if len(versions) != 1:
                raise ValueError(f"Expected one lock record for {name}")
            version = versions[0]
            pattern = rf'(?m)^\[\[package\]\]\r?\nname = "{re.escape(name)}"\r?\nversion = "([^"\r\n]+)"'
            matches = list(re.finditer(pattern, text))
    if len(matches) != 1 or matches[0].group(1) != version:
        raise ValueError(f"Could not isolate the version for {name or 'JSON package'}")
    return version, *matches[0].span(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version", nargs="?", help="New stable version, e.g. 0.8.1; omit for current version")
    args = parser.parse_args()
    planned = []
    versions = set()
    for rel, kind, name in FIELDS:
        path = ROOT / rel
        text = path.read_bytes().decode("utf-8")
        current, start, end = locate(text, kind, name)
        stable(current)
        versions.add(current)
        planned.append((path, kind, name, text, start, end))
    if len(versions) != 1:
        raise ValueError("Runtime, launcher and lockfile versions disagree. No files written.")
    old = versions.pop()
    if args.version is None:
        print(f"v{old}")
        return
    new_parts, old_parts = stable(args.version), stable(old)
    if new_parts[:2] != old_parts[:2]:
        raise ValueError("This helper bumps patch versions only. A new series also needs new Windows and UI branding.")
    if new_parts <= old_parts:
        raise ValueError(f"Choose a stable version higher than {old}. No files written.")
    changes = []
    for path, kind, name, text, start, end in planned:
        new = text[:start] + args.version + text[end:]
        if locate(new, kind, name)[0] != args.version:
            raise ValueError(f"Version verification failed for {path.name}. No files written.")
        changes.append((path, text, new))
    written = []
    try:
        for path, old_text, new_text in changes:
            if path.read_bytes() != old_text.encode("utf-8"):
                raise ValueError(f"{path.name} was edited concurrently; retry after verifying your changes.")
            tmp = path.with_suffix(path.suffix + ".nvidia-bump.tmp")
            with tmp.open("xb") as file:
                file.write(new_text.encode("utf-8"))
            try:
                tmp.chmod(path.stat().st_mode & 0o777)
                tmp.replace(path)
            finally:
                tmp.unlink(missing_ok=True)
            written.append((path, old_text))
    except (OSError, ValueError):
        for path, old_text in written:
            if path.read_bytes() == next(new.encode("utf-8") for p, _, new in changes if p == path):
                path.write_bytes(old_text.encode("utf-8"))
        raise
    print(f"v{old} -> v{args.version}: six version fields updated. Review, commit, test and build before publishing.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError) as error:
        print(f"Version not changed: {error}", file=sys.stderr)
        sys.exit(1)
