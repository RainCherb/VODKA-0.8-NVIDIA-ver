"""Stage only the original, verified shader payload for the community package."""
import argparse
import hashlib
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
from zipfile import ZipFile

RELEASE_SHA256 = "7470b853d01d175240aa90221274b3f174489d6c28a905cfe10da053b3536607"
PACK_SHA256 = "0fa6e8f72eff21e413135767c7817a0e5c7a4218c5299b8c17e45dd4eca0fbd5"
SHADER_TREE = "1f490dd148d450e44c67afd7406a0cc57228558f"
RETIRED_BLOB = "d4c94d34c3f5e67f16473f8b7e742d5a30879fdf"
ENTRY = re.compile(r"[0-9a-f]{16}\.(compute|pixel|vertex|mesh)\.(dxil|views|interface|cbvs|srvs|tsrvs|tuavs)")
BLACKWELL = "nvidia-od/191ecaed66eea3b1.compute.dxil"


def stage(repo, archive, output):
    tracked = ("shaders", "crates/larp-gpu/src/retired_shaders.rs")

    def git(*args):
        return subprocess.check_output(["git", "-C", str(repo), *args], text=True).strip()

    if [git("rev-parse", f"HEAD:{path}") for path in tracked] != [SHADER_TREE, RETIRED_BLOB]:
        raise ValueError("Current shader sources or retired list do not match upstream v0.7.5")
    if git("status", "--porcelain", "--untracked-files=all", "--", *tracked):
        raise ValueError("Clean shader sources required")
    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != RELEASE_SHA256:
            raise ValueError("Upstream ZIP checksum mismatch")
        stream.seek(0)
        with ZipFile(stream) as z:
            prefix = "shader-replace/"
            assets = [
                (info.filename[len(prefix):], info)
                for info in z.infolist() if info.filename.startswith(prefix)
            ]
            assets.sort(key=lambda entry: entry[0])
            if len(assets) != 182 or len({name for name, _ in assets}) != len(assets):
                raise ValueError("Unexpected shader entry count")
            files = {}
            pack = hashlib.sha256()
            for name, info in assets:
                kind = stat.S_IFMT(info.external_attr >> 16)
                if info.is_dir() or kind not in (0, stat.S_IFREG) or not (
                    ENTRY.fullmatch(name) or name == BLACKWELL
                ):
                    raise ValueError(f"Unexpected shader entry: {name}")
                data = z.read(info)
                pack.update(name.encode("ascii") + b"\0" + hashlib.sha256(data).digest())
                files[name] = data
            if pack.hexdigest() != PACK_SHA256:
                raise ValueError("Shader pack fingerprint mismatch")

    if output.exists() or output.is_symlink():
        raise ValueError(f"Refusing to overwrite {output}")
    output.parent.mkdir(parents=True, exist_ok=True)
    # Write into a new temporary directory before publishing the verified pack.
    with tempfile.TemporaryDirectory(prefix=".staged-shaders-", dir=output.parent) as tmp:
        staged = Path(tmp) / "shader-replace"
        staged.mkdir()
        (staged / "nvidia-od").mkdir()
        for name, data in files.items():
            (staged / name).write_bytes(data)
        shutil.move(staged, output)
    return len(files)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="Verified upstream v0.7.5 vodka-win64.zip")
    parser.add_argument("output", type=Path, help="New directory for the shader payload")
    args = parser.parse_args()
    count = stage(Path(__file__).resolve().parents[1], args.archive, args.output)
    print(f"Staged {count} verified shader files; upstream executables were not extracted.")
