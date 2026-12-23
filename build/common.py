"""Shared helpers for the packaging scripts."""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "assets"
ARTIFACTS = ROOT / "artifacts"
DIST = ROOT / "dist"
APP_ID = "com.meserico.porta"
REPOSITORY = "meserico/porta"
ON_CI = os.environ.get("GITHUB_ACTIONS") == "true"

# Windows consoles and redirected output may default to a code page without these characters.
for stream in (sys.stdout, sys.stderr):
    stream.reconfigure(encoding="utf-8")


class PackagingError(RuntimeError):
    """A packaging step failed; the message is shown to the user."""


def log(msg: str) -> None:
    print(f"\033[1;35m▸ {msg}\033[0m" if sys.stdout.isatty() else f"▸ {msg}", flush=True)


def run(cmd: list[str | Path], *, cwd: Path = ROOT, env: dict[str, str] | None = None, quiet: bool = False) -> None:
    """Runs a command, raising PackagingError on failure. Quiet mode shows output only on error."""
    args = [str(c) for c in cmd]
    result = subprocess.run(args, cwd=cwd, env={**os.environ, **(env or {})}, text=True, encoding="utf-8",
                            errors="replace", capture_output=quiet)
    if result.returncode != 0:
        detail = f"\n{(result.stderr or result.stdout).strip()}" if quiet else ""
        raise PackagingError(f"command failed ({result.returncode}): {' '.join(args)}{detail}")


def require(tool: str, hint: str) -> str:
    path = shutil.which(tool)
    if path is None:
        raise PackagingError(f"'{tool}' not found ({hint})")
    return path


def fresh_dir(path: Path) -> Path:
    shutil.rmtree(path, ignore_errors=True)
    path.mkdir(parents=True)
    return path


def render_template(src: Path, dest: Path, values: dict[str, str]) -> None:
    text = src.read_text(encoding="utf-8")
    for key, value in values.items():
        text = text.replace(f"@{key}@", value)
    dest.write_text(text, encoding="utf-8", newline="\n")


def cargo_build(target: str | None = None, env: dict[str, str] | None = None) -> Path:
    """Builds the release program, for this machine or for a Rust target, and returns its path."""
    cmd = ["cargo", "build", "--release", "--locked", "--package", "porta"]
    if target:
        run(["rustup", "target", "add", target], quiet=True)
        cmd += ["--target", target]
    log(f"Building Porta{f' for {target}' if target else ''}")
    run(cmd, env=env)
    out = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / (target or "") / "release"
    return out / ("porta.exe" if os.name == "nt" else "porta")
