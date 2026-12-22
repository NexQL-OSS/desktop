#!/usr/bin/env python3
"""Download and extract the benchmark contenders into bench/apps/ (idempotent).

Every artifact is pinned in apps.lock.json (URL, version, sha256, size) and
verified before use. Everything lands under bench/apps/<tool>/:

    download/<artifact>   the verified original download
    app/                  the extracted/installed tree

NexQL is a local build: it is hashed in place and not copied.
Python stdlib only; deb data.tar.zst extraction shells out to bsdtar/zstd/tar.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

BENCH_DIR = Path(__file__).resolve().parent
APPS_DIR = BENCH_DIR / "apps"
LOCK_PATH = BENCH_DIR / "apps.lock.json"

sys.path.insert(0, str(BENCH_DIR))
from lib.deb import deb_member, parse_ar  # noqa: E402


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def download(url: str, dest: Path) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    req = urllib.request.Request(url, headers={"User-Agent": "nexql-bench/1"})
    with urllib.request.urlopen(req, timeout=120) as resp, open(tmp, "wb") as out:
        while True:
            chunk = resp.read(1 << 20)
            if not chunk:
                break
            out.write(chunk)
    os.replace(tmp, dest)


def ensure_artifact(url: str, sha256: str, size_bytes: int | None, dest: Path) -> Path:
    if dest.exists():
        if sha256_file(dest) == sha256:
            return dest
        raise RuntimeError(f"{dest} exists but sha256 does not match lock; remove it to refetch")
    print(f"  downloading {url}")
    download(url, dest)
    actual = sha256_file(dest)
    if actual != sha256:
        dest.unlink(missing_ok=True)
        raise RuntimeError(f"sha256 mismatch for {url}: got {actual}, expected {sha256}")
    if size_bytes is not None and dest.stat().st_size != size_bytes:
        raise RuntimeError(
            f"size mismatch for {url}: got {dest.stat().st_size}, expected {size_bytes}"
        )
    return dest


def safe_extract_tar(tar_path: Path, dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    with tarfile.open(tar_path, "r:*") as tf:
        try:
            tf.extractall(dest, filter="data")
        except TypeError:  # Python < 3.12
            tf.extractall(dest)


def extract_tar_gz(artifact: Path, app_dir: Path) -> None:
    if app_dir.exists() and any(app_dir.iterdir()):
        return
    safe_extract_tar(artifact, app_dir)


def extract_appimage(appimage: Path, app_dir: Path) -> None:
    root = app_dir / "squashfs-root"
    if (root / "AppRun").exists():
        return
    app_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(appimage, 0o755)
    # --appimage-extract does not start the UI; it unpacks the squashfs.
    res = subprocess.run(
        [str(appimage), "--appimage-extract"],
        cwd=app_dir,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=600,
    )
    if res.returncode != 0 or not (root / "AppRun").exists():
        raise RuntimeError(f"AppImage extract failed: {res.stdout[-2000:]}")


def extract_deb_member(deb: Path, app_dir: Path) -> None:
    members = parse_ar(deb.read_bytes())
    name, body = deb_member(members, "data.tar")
    with tempfile.NamedTemporaryFile(suffix="-" + name, dir=deb.parent, delete=False) as tmp:
        tmp.write(body)
        tmp_path = Path(tmp.name)
    try:
        if name.endswith(".zst"):
            if shutil.which("bsdtar"):
                cmd = ["bsdtar", "-xf", str(tmp_path), "-C", str(app_dir)]
            elif shutil.which("zstd"):
                cmd = [
                    "sh",
                    "-c",
                    f'zstd -dc "$1" | tar -x -C "$2"',
                    "sh",
                    str(tmp_path),
                    str(app_dir),
                ]
            else:
                cmd = ["tar", "--zstd", "-xf", str(tmp_path), "-C", str(app_dir)]
            res = subprocess.run(
                cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=600
            )
            if res.returncode != 0:
                raise RuntimeError(f"extracting {deb.name} failed: {res.stdout[-2000:]}")
        else:
            safe_extract_tar(tmp_path, app_dir)
    finally:
        tmp_path.unlink(missing_ok=True)


def setup_pgadmin_python(tool_dir: Path, downloads: Path) -> None:
    """Install a standalone CPython 3.12 under bench/apps/pgadmin4/python.

    The pgAdmin debs ship a venv symlinked to Ubuntu's /usr/bin/python3.12.
    Installing a pinned standalone CPython inside the extracted tree only
    repoints the venv there; nothing under /usr or ~/.local is touched.
    """
    py_root = tool_dir / "python"
    venv = tool_dir / "app" / "usr" / "pgadmin4" / "venv"
    py3 = venv / "bin" / "python3"
    if not venv.is_dir():
        raise RuntimeError(f"pgadmin venv missing: {venv}")
    candidates = sorted(py_root.glob("cpython-*/bin/python3.12"))
    py = candidates[-1] if candidates else None
    if py is None:
        py_root.mkdir(parents=True, exist_ok=True)
        env = os.environ.copy()
        env["UV_PYTHON_INSTALL_DIR"] = str(py_root)
        env["UV_CACHE_DIR"] = str(downloads / "uv-cache")
        print("  installing standalone CPython 3.12 into bench/apps/pgadmin4/python")
        res = subprocess.run(
            ["uv", "python", "install", "3.12", "--no-bin"],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=600,
        )
        if res.returncode != 0:
            raise RuntimeError(f"uv python install failed: {res.stdout[-2000:]}")
        candidates = sorted(py_root.glob("cpython-*/bin/python3.12"))
        if not candidates:
            raise RuntimeError(f"uv installed no cpython-*/bin/python3.12 under {py_root}")
        py = candidates[-1]
    if py3.is_symlink() or py3.exists():
        py3.unlink()
    os.symlink(str(py.resolve()), py3)
    cfg = venv / "pyvenv.cfg"
    lines = cfg.read_text().splitlines() if cfg.exists() else []
    out: list[str] = []
    found_home = False
    found_exec = False
    for line in lines:
        if line.startswith("home ="):
            out.append(f"home = {py.parent.resolve()}")
            found_home = True
        elif line.startswith("executable ="):
            out.append(f"executable = {py.resolve()}")
            found_exec = True
        else:
            out.append(line)
    if not found_home:
        out.insert(0, f"home = {py.parent.resolve()}")
    if not found_exec:
        out.append(f"executable = {py.resolve()}")
    cfg.write_text("\n".join(out) + "\n")
    check = subprocess.run(
        [str(py3), "-c", "import sys, flask; print(sys.prefix)"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=60,
    )
    if check.returncode != 0:
        raise RuntimeError(f"pgadmin venv python check failed: {check.stdout[-2000:]}")
    print(f"  pgadmin venv python3 -> {py.resolve()}")


def fetch_tool(name: str, spec: dict) -> None:
    tool_dir = APPS_DIR / name
    downloads = tool_dir / "download"
    app_dir = tool_dir / "app"
    kind = spec["kind"]
    print(f"[{name}] {spec['version']} ({kind})")
    if kind == "local-binary":
        path = Path(spec["url"].removeprefix("file://"))
        if not path.is_absolute():
            path = BENCH_DIR.parent / path  # relative to the repo root
        if not path.exists():
            raise RuntimeError(f"missing local binary {path}")
        actual = sha256_file(path)
        if actual != spec["sha256"]:
            raise RuntimeError(
                f"local binary sha256 changed ({actual}); new build? update apps.lock.json"
            )
        print(f"  ok {path}")
        return

    filename = Path(spec["url"]).name
    artifact = ensure_artifact(
        spec["url"], spec["sha256"], spec.get("size_bytes"), downloads / filename
    )
    extra_paths = []
    extras = spec.get("extra_artifacts", {})
    if isinstance(extras, dict):
        extra_dests = [
            (downloads / "maven" / rel_path, extra)
            for rel_path, extra in extras.items()
        ]
    else:
        extra_dests = [(downloads / extra["name"], extra) for extra in extras]
    for dst, extra in extra_dests:
        dst.parent.mkdir(parents=True, exist_ok=True)
        extra_paths.append(
            ensure_artifact(
                extra["url"],
                extra["sha256"],
                extra.get("size_bytes"),
                dst,
            )
        )

    if kind == "tar.gz":
        extract_tar_gz(artifact, app_dir)
    elif kind == "appimage":
        extract_appimage(artifact, app_dir)
    elif kind == "debs":
        app_dir.mkdir(parents=True, exist_ok=True)
        for extra_path in extra_paths:
            extract_deb_member(extra_path, app_dir)
        extract_deb_member(artifact, app_dir)
        if name == "pgadmin4":
            setup_pgadmin_python(tool_dir, downloads)
    else:
        raise RuntimeError(f"unknown kind {kind!r} for {name}")
    print(f"  ok -> {app_dir}")


def fetch_all(selected: list[str] | None = None) -> list[tuple[str, str | None]]:
    lock = json.loads(LOCK_PATH.read_text())
    results: list[tuple[str, str | None]] = []
    for name, spec in lock.items():
        if selected and name not in selected:
            continue
        try:
            fetch_tool(name, spec)
            results.append((name, None))
        except Exception as exc:  # record, keep going with other tools
            print(f"  FAILED: {exc}")
            results.append((name, str(exc)))
    return results


def main(argv: list[str]) -> int:
    selected = argv[1:] or None
    results = fetch_all(selected)
    failed = [(name, err) for name, err in results if err]
    if failed:
        print("\nFailures:")
        for name, err in failed:
            print(f"  {name}: {err}")
        return 1
    print("\nAll requested artifacts verified and extracted.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
