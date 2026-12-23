#!/usr/bin/env python3
"""Porta versions, packages and releases. Without arguments it shows a menu.

  porta-cmd.py version                     print the current version (Cargo.toml)
  porta-cmd.py bump patch|minor|major      change the version (or --set X.Y.Z)
  porta-cmd.py check                       clippy and tests
  porta-cmd.py package                     build the package of this system into dist/
  porta-cmd.py release [patch|minor|major] commit the version, tag it and push: GitHub Actions
                                           then builds every package and publishes the release
  porta-cmd.py ci [--start]                follow the latest run, or build without publishing

Packages: AppImage on Linux (x86_64 or aarch64, as the machine), DMG on macOS (Apple Silicon and
Intel), installer on Windows (x64). The scripts in build/ list what each one needs.

Releases need git, the GitHub CLI (`gh auth login`) and these secrets, in the repository or in its
organization (organization secrets only reach public repositories on GitHub's free plan):
  APPLE_CERTIFICATE_P12, APPLE_CERTIFICATE_PASSWORD   Developer ID Application certificate, base64
  APPLE_ID, APPLE_PORTA_PASSWORD                      account and app-specific password to notarize
  UPDATE_SIGNING_KEY, UPDATE_SIGNING_KEY_PASSWORD     minisign key of crates/porta-core/update.pub
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent / "build"))
from common import DIST, REPOSITORY, ROOT, PackagingError, log, run  # noqa: E402

MANIFEST = ROOT / "Cargo.toml"
UPDATE_KEY = ROOT / "crates" / "porta-core" / "update.pub"
VERSION_LINE = re.compile(r'^version = "(\d+\.\d+\.\d+)"$', re.MULTILINE)
PARTS = ("patch", "minor", "major")
WORKFLOW = "release.yml"
SECRETS = ("APPLE_CERTIFICATE_P12", "APPLE_CERTIFICATE_PASSWORD", "APPLE_ID", "APPLE_PORTA_PASSWORD",
           "UPDATE_SIGNING_KEY", "UPDATE_SIGNING_KEY_PASSWORD")


def output(*cmd: str) -> str:
    result = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    if result.returncode != 0:
        raise PackagingError(f"{' '.join(cmd)} failed:\n{(result.stderr or result.stdout).strip()}")
    return result.stdout.strip()


def confirm(question: str) -> bool:
    return input(f"{question} [y/N] ").strip().lower() in ("y", "yes", "s", "si", "sì")


# ── Version ──

def current_version() -> str:
    match = VERSION_LINE.search(MANIFEST.read_text(encoding="utf-8"))
    if not match:
        raise PackagingError(f"no x.y.z version in {MANIFEST}")
    return match.group(1)


def next_version(part: str) -> str:
    major, minor, patch = map(int, current_version().split("."))
    return {"major": f"{major + 1}.0.0", "minor": f"{major}.{minor + 1}.0", "patch": f"{major}.{minor}.{patch + 1}"}[part]


def write_version(version: str) -> None:
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise PackagingError(f"invalid version: {version} (expected x.y.z)")
    text = MANIFEST.read_text(encoding="utf-8")
    MANIFEST.write_text(VERSION_LINE.sub(f'version = "{version}"', text, count=1), encoding="utf-8", newline="\n")
    run(["cargo", "update", "--workspace", "--offline"], quiet=True)  # Cargo.lock names it too


def bump(version: str) -> None:
    write_version(version)
    log(f"Version {version}")


# ── Packages ──

def check() -> None:
    run(["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"])
    run(["cargo", "test", "--workspace", "--locked"])


def builder(relative: str):
    path = ROOT / "build" / relative
    spec = importlib.util.spec_from_file_location(path.stem, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def package(arch: str | None = None, notarize: bool = True) -> None:
    version = current_version()
    DIST.mkdir(exist_ok=True)
    system = platform.system()
    if system == "Darwin":
        dmg = builder("macos/make_dmg.py")
        files = [f for a in ([arch] if arch else dmg.TARGETS) for f in dmg.build(version, a, notarize)]
    elif arch:
        raise PackagingError("--arch is for macOS: elsewhere the package is for this machine")
    elif system == "Windows":
        files = builder("windows/make_installer.py").build(version)
    else:
        files = builder("linux/make_appimage.py").build(version)
    for file in files:
        print(f"  → {file.relative_to(ROOT)}  ({file.stat().st_size / 1_048_576:.1f} MB)")


# ── Releases ──

def check_release(tag: str) -> None:
    """Stops before anything is changed when the release could not succeed."""
    for tool in ("git", "gh"):
        if shutil.which(tool) is None:
            raise PackagingError(f"'{tool}' is not installed")
    if output("git", "status", "--porcelain"):
        raise PackagingError("there are uncommitted changes: commit them first")
    if output("git", "branch", "--show-current") != "main":
        raise PackagingError("releases are made from main")
    output("git", "fetch", "--quiet", "origin", "--tags")
    if output("git", "rev-list", "--count", "HEAD..origin/main") != "0":
        raise PackagingError("origin/main has commits that are missing here: pull them first")
    if output("git", "tag", "--list", tag):
        raise PackagingError(f"tag {tag} already exists: choose a new version")

    own = {s["name"] for s in json.loads(output("gh", "secret", "list", "--repo", REPOSITORY, "--json", "name"))}
    shared = set(output("gh", "api", f"repos/{REPOSITORY}/actions/organization-secrets", "--jq", ".secrets[].name").split())
    public = output("gh", "repo", "view", REPOSITORY, "--json", "visibility", "--jq", ".visibility") == "PUBLIC"
    if missing := [s for s in SECRETS if s not in own | shared]:
        raise PackagingError(f"missing GitHub secrets: {', '.join(missing)}")
    if not public and not own.issuperset(SECRETS):
        raise PackagingError(f"{REPOSITORY} is private: the organization's secrets would reach the workflow empty")


def release(version: str, yes: bool = False) -> None:
    tag = f"v{version}"
    check_release(tag)
    log(f"Porta {version}, from {output('git', 'log', '-1', '--format=%h %s')}")
    if not yes and not confirm(f"Tag {tag} and push it with main? GitHub Actions then publishes the release"):
        raise PackagingError("cancelled")
    if version != current_version():
        bump(version)
        output("git", "commit", "--quiet", "-m", f"Version {version}", "--", "Cargo.toml", "Cargo.lock")
    output("git", "tag", "-a", tag, "-m", f"Porta {version}")
    output("git", "push", "--atomic", "origin", "main", tag)
    log(f"{tag} pushed: follow the build with 'porta-cmd.py ci'")


def ci(start: bool = False) -> None:
    if start:
        run(["gh", "workflow", "run", WORKFLOW, "--repo", REPOSITORY, "--ref", "main"])
        return
    latest = output("gh", "run", "list", "--repo", REPOSITORY, "--workflow", WORKFLOW, "--limit", "1", "--json", "databaseId", "--jq", ".[0].databaseId")
    if not latest:
        raise PackagingError("the release workflow has not run yet")
    run(["gh", "run", "watch", latest, "--repo", REPOSITORY, "--exit-status"])


# ── Steps of the release workflow ──

def ci_check() -> None:
    """Stops a tag build whose tag is not the version in Cargo.toml."""
    if os.environ.get("GITHUB_REF_TYPE") == "tag" and os.environ.get("GITHUB_REF_NAME") != f"v{current_version()}":
        raise PackagingError(f"tag {os.environ.get('GITHUB_REF_NAME')} is not the version in Cargo.toml (v{current_version()})")
    log(f"Porta {current_version()}")


def sign_sums(sums: Path) -> None:
    """Signs SHA256SUMS: Porta installs an update only when this signature is valid."""
    key, password = os.environ.get("UPDATE_SIGNING_KEY", ""), os.environ.get("UPDATE_SIGNING_KEY_PASSWORD", "")
    if not key.strip():
        raise PackagingError("UPDATE_SIGNING_KEY is empty")
    sums = sums.resolve()
    signature = sums.with_name(sums.name + ".minisig")
    with tempfile.TemporaryDirectory() as private:
        file = Path(private) / "update.key"
        file.touch(mode=0o600)
        file.write_text(key.strip() + "\n", encoding="ascii")
        result = subprocess.run(["minisign", "-S", "-s", str(file), "-m", str(sums), "-x", str(signature), "-t", f"Porta {current_version()}"],
                                input=password + "\n", text=True, capture_output=True)
    if result.returncode != 0:
        raise PackagingError(f"minisign failed: {result.stderr.strip()}")
    # The key must be the one that released copies of Porta trust.
    run(["minisign", "-V", "-p", UPDATE_KEY, "-m", sums, "-x", signature])


# ── Command line ──

def menu() -> None:
    version = current_version()
    actions = [("Checks (clippy, tests)", check), ("Package for this system", package),
               *((f"Release {next_version(p)} ({p})", lambda p=p: release(next_version(p))) for p in PARTS),
               (f"Release {version} (current version)", lambda: release(version)), ("Follow the release build", ci)]
    print(f"Porta {version}")
    for n, (label, _) in enumerate(actions, 1):
        print(f"  {n}) {label}")
    answer = input("Choice (Enter to quit): ").strip()
    if answer.isdigit() and 1 <= int(answer) <= len(actions):
        actions[int(answer) - 1][1]()


def main() -> None:
    parser = argparse.ArgumentParser(prog="porta-cmd.py", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", metavar="COMMAND")
    commands.add_parser("version")
    for name in ("bump", "release"):
        cmd = commands.add_parser(name)
        which = cmd.add_mutually_exclusive_group(required=name == "bump")
        which.add_argument("part", nargs="?", choices=PARTS)
        which.add_argument("--set", dest="explicit", metavar="X.Y.Z")
        if name == "release":
            cmd.add_argument("-y", "--yes", action="store_true", help="do not ask for confirmation")
    commands.add_parser("check")
    cmd = commands.add_parser("package")
    cmd.add_argument("--arch", choices=("arm64", "x64"), help="only this architecture (macOS)")
    cmd.add_argument("--no-notarize", action="store_true", help="skip Apple's notarization (macOS)")
    commands.add_parser("ci").add_argument("--start", action="store_true", help="build the packages without publishing")
    commands.add_parser("ci-check")
    commands.add_parser("sign-sums").add_argument("file", type=Path)
    args = parser.parse_args()

    version = args.explicit or (next_version(args.part) if args.part else current_version()) if args.command in ("bump", "release") else ""
    {
        None: menu,
        "version": lambda: print(current_version()),
        "bump": lambda: bump(version),
        "check": check,
        "package": lambda: package(args.arch, not args.no_notarize),
        "release": lambda: release(version, args.yes),
        "ci": lambda: ci(args.start),
        "ci-check": ci_check,
        "sign-sums": lambda: sign_sums(args.file),
    }[args.command]()


if __name__ == "__main__":
    try:
        main()
    except PackagingError as e:
        sys.exit(f"error: {e}")
    except (KeyboardInterrupt, EOFError):
        sys.exit("\nInterrupted")
