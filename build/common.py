"""Shared helpers for the Porta packaging scripts."""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DIST = ROOT / "dist"
ARTIFACTS = ROOT / "artifacts"
ASSETS = ROOT / "assets"
APP_ID = "io.github.balthier82.Porta"


class PackagingError(RuntimeError):
    """Raised when a packaging step fails."""


@dataclass(frozen=True)
class Context:
    """Everything a platform builder needs to produce its package."""
    version: str
    publish_dir: Path
    dist: Path = DIST


def log(msg: str) -> None:
    print(f"\033[1;35m▸ {msg}\033[0m" if sys.stdout.isatty() else f"▸ {msg}", flush=True)


def run(cmd: list[str | Path], *, cwd: Path = ROOT, env: dict[str, str] | None = None, quiet: bool = False) -> None:
    """Runs a command, raising PackagingError on failure. Quiet mode shows output only on error."""
    args = [str(c) for c in cmd]
    result = subprocess.run(args, cwd=cwd, env={**os.environ, **(env or {})}, text=True,
                            capture_output=quiet)
    if result.returncode != 0:
        detail = f"\n{(result.stderr or result.stdout).strip()}" if quiet else ""
        raise PackagingError(f"command failed ({result.returncode}): {' '.join(args)}{detail}")


def require(tool: str, hint: str) -> str:
    path = shutil.which(tool)
    if path is None:
        raise PackagingError(f"'{tool}' not found ({hint})")
    return path


def container_tool() -> str:
    """Podman or Docker, whichever is installed."""
    tool = shutil.which("podman") or shutil.which("docker")
    if tool is None:
        raise PackagingError("Podman or Docker is needed to build the Linux package")
    return tool


def fresh_dir(path: Path) -> Path:
    shutil.rmtree(path, ignore_errors=True)
    path.mkdir(parents=True)
    return path


def render_template(src: Path, dest: Path, values: dict[str, str]) -> None:
    text = src.read_text(encoding="utf-8")
    for key, value in values.items():
        text = text.replace(f"@{key}@", value)
    dest.write_text(text, encoding="utf-8")


def cli_main(builder, description: str) -> None:
    """Standalone entry point: <script> <publish-dir> --version X.Y.Z"""
    import argparse
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("publish_dir", type=Path, help="folder with the Porta binary for this platform")
    parser.add_argument("--version", required=True, help="version to stamp on the package (x.y.z)")
    args = parser.parse_args()
    if not args.publish_dir.is_dir():
        sys.exit(f"error: publish folder not found: {args.publish_dir}")
    try:
        DIST.mkdir(exist_ok=True)
        builder(Context(args.version, args.publish_dir.resolve()))
    except PackagingError as exc:
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
