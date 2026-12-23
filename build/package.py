#!/usr/bin/env python3
"""Porta release packaging: macOS .dmg, Linux .flatpak, Windows NSIS installer.

Usage: build/package.py [options]
  --bump [{major,minor,patch}] increment the version first (default part: patch)
  --version X.Y.Z              set an explicit version first
  --only {mac,linux,windows}   build only the given target (repeatable)

By default the current version in Cargo.toml is built unchanged. With --bump or --version
the file is updated first and restored if any packaging step fails.

Requirements: Rust (rustup); macOS for the dmg; makensis for Windows, plus cargo-xwin when not
building on Windows; Podman or Docker for the Linux build, which must run on older systems too.
"""
from __future__ import annotations

import argparse
import importlib.util
import platform
import re
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import ARTIFACTS, DIST, ROOT, Context, PackagingError, container_tool, fresh_dir, log, run  # noqa: E402

MANIFEST = ROOT / "Cargo.toml"
# Debian 12: its glibc is older than the one of the Flatpak runtime and of current distributions.
LINUX_IMAGE = "docker.io/library/rust:1-bookworm"
SEMVER = re.compile(r"^\d+\.\d+\.\d+$")
VERSION_LINE = re.compile(r'^version = "([^"]*)"$', re.MULTILINE)
TARGETS = ("mac", "linux", "windows")


def fail(msg: str) -> None:
    print(f"error: {msg}", file=sys.stderr)
    sys.exit(1)


def load(relative: str):
    """Imports a platform builder module from its file (build/<platform>/<name>.py)."""
    path = Path(__file__).resolve().parent / relative
    spec = importlib.util.spec_from_file_location(path.stem, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def read_version() -> str:
    match = VERSION_LINE.search(MANIFEST.read_text(encoding="utf-8"))
    if not match or not SEMVER.match(match.group(1)):
        fail(f"cannot parse the version in {MANIFEST} (expected x.y.z)")
    return match.group(1)


def write_version(version: str) -> None:
    text = MANIFEST.read_text(encoding="utf-8")
    MANIFEST.write_text(VERSION_LINE.sub(f'version = "{version}"', text, count=1), encoding="utf-8")


def next_version(current: str, bump: str | None, explicit: str | None) -> str:
    if explicit:
        if not SEMVER.match(explicit):
            fail(f"invalid version '{explicit}' (expected x.y.z)")
        return explicit
    major, minor, patch = map(int, current.split("."))
    return {
        "major": f"{major + 1}.0.0",
        "minor": f"{major}.{minor + 1}.0",
        "patch": f"{major}.{minor}.{patch + 1}",
        None: current,
    }[bump]


def publish(name: str, target: str) -> Path:
    """Builds the release binary for a Rust target and puts it, as Porta[.exe], in an empty folder."""
    log(f"Building {target}")
    out = fresh_dir(ARTIFACTS / name)
    target_dir = ARTIFACTS / "target"
    build = ["build", "--release", "--package", "porta", "--target", target]
    if target.endswith("linux-gnu"):
        cache = ARTIFACTS / "cargo-home"
        cache.mkdir(parents=True, exist_ok=True)
        script = ("apt-get update -qq && apt-get install -qqy --no-install-recommends clang cmake libfontconfig-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev >/dev/null"
                  " && cargo " + " ".join(build))
        run([container_tool(), "run", "--rm", "--security-opt", "label=disable", "-v", f"{ROOT}:/src:ro", "-v", f"{target_dir_ready(target_dir / 'linux')}:/target",
             "-v", f"{cache}:/cargo", "-e", "CARGO_HOME=/cargo", "-e", "CARGO_TARGET_DIR=/target", "-w", "/src", LINUX_IMAGE, "bash", "-ec", script])
        built = target_dir / "linux"
    else:
        run(["rustup", "target", "add", target], quiet=True)
        cross = "windows" in target and platform.system() != "Windows"
        if cross and shutil.which("cargo-xwin") is None:
            raise PackagingError("cargo-xwin is needed to build for Windows here: cargo install cargo-xwin")
        run(["cargo", *(["xwin"] if cross else []), *build], env={"CARGO_TARGET_DIR": str(target_dir)})
        built = target_dir
    suffix = ".exe" if "windows" in target else ""
    shutil.copy2(built / target / "release" / f"porta{suffix}", out / f"Porta{suffix}")
    return out


def target_dir_ready(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    return path


def build_mac(version: str) -> None:
    if platform.system() != "Darwin":
        print("Skipping dmg: requires macOS.", file=sys.stderr)
        return
    make_dmg = load("macos/make_dmg.py")
    targets = {"arm64": "aarch64-apple-darwin", "x64": "x86_64-apple-darwin"}
    dmgs = [make_dmg.build(Context(version, publish(f"macos-{arch}", target)), arch) for arch, target in targets.items()]
    # Both architectures are notarized together: Apple's answers are awaited in parallel.
    signed = [d for d in dmgs if make_dmg.is_developer_signed(d)]
    make_dmg.notarize_all(signed)


def build_windows(version: str) -> None:
    load("windows/make_installer.py").build(Context(version, publish("windows-x64", "x86_64-pc-windows-msvc")))


def build_linux(version: str) -> None:
    load("linux/make_flatpak.py").build(Context(version, publish("linux-x64", "x86_64-unknown-linux-gnu")))


BUILDERS = {"mac": build_mac, "windows": build_windows, "linux": build_linux}


def main() -> None:
    parser = argparse.ArgumentParser(prog="package.py", description="Build Porta release packages.")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--bump", nargs="?", const="patch", choices=("major", "minor", "patch"),
                       help="increment the version before building (default part: patch)")
    group.add_argument("--version", dest="explicit", metavar="X.Y.Z", help="set an explicit version")
    parser.add_argument("--only", action="append", choices=TARGETS, metavar="{mac,linux,windows}",
                        help="build only the given target (repeatable)")
    args = parser.parse_args()

    if shutil.which("cargo") is None:
        fail("Rust (cargo) is not installed: see https://rustup.rs")

    current = read_version()
    version = next_version(current, args.bump, args.explicit)
    targets = [t for t in TARGETS if t in (args.only or TARGETS)]

    original = MANIFEST.read_text(encoding="utf-8")
    if version != current:
        log(f"Version {current} → {version}")
        write_version(version)
        run(["cargo", "update", "--workspace", "--offline"], quiet=True)
    else:
        log(f"Version {version}")

    DIST.mkdir(exist_ok=True)
    try:
        for target in targets:
            BUILDERS[target](version)
    except (PackagingError, KeyboardInterrupt) as exc:
        if version != current:
            # Roll the version back so a failed build does not leave a half-released version.
            MANIFEST.write_text(original, encoding="utf-8")
            run(["cargo", "update", "--workspace", "--offline"], quiet=True)
            print(f"Packaging failed: version restored to {current}", file=sys.stderr)
        fail(str(exc) or "interrupted")

    log(f"Done. Packages in {DIST}:")
    for path in sorted(DIST.glob(f"Porta-{version}-*")):
        print(f"  {path.name}  ({path.stat().st_size / 1_048_576:.1f} MB)")


if __name__ == "__main__":
    main()
