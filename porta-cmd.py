#!/usr/bin/env python3
"""Porta release tool.

Tags the current version (from Cargo.toml) on GitHub and publishes a
GitHub Release with downloads for source, Windows, macOS and Linux (Flatpak).

Usage:
  ./porta-cmd.py build [all|dmg|installer|flatpak ...] [--bump [PART] | --version X.Y.Z]
  ./porta-cmd.py release [--build] [--draft] [--prerelease] [--notes FILE] [--dry-run] [--yes]
  ./porta-cmd.py notary [--all] [--log ID] [--profile NAME]
  ./porta-cmd.py version

Requirements: git, GitHub CLI (`gh auth login`), the packages in dist/ produced by
build/package.py (or pass --build to run it first).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
MANIFEST = ROOT / "Cargo.toml"
DIST = ROOT / "dist"


def color(text: str, code: str) -> str:
    return f"\033[{code}m{text}\033[0m" if sys.stdout.isatty() else text


def info(msg: str) -> None:
    print(color("▸ ", "1;35") + msg)


def fail(msg: str) -> None:
    print(color("✖ " + msg, "1;31"), file=sys.stderr)
    sys.exit(1)


def run(*cmd: str, capture: bool = True, check: bool = True) -> str:
    result = subprocess.run(cmd, cwd=ROOT, text=True, capture_output=capture)
    if check and result.returncode != 0:
        fail(f"{' '.join(cmd)} failed:\n{(result.stderr or result.stdout or '').strip()}")
    return (result.stdout or "").strip()


def current_version() -> str:
    match = re.search(r'^version = "(\d+\.\d+\.\d+)"$', MANIFEST.read_text(encoding="utf-8"), re.MULTILINE)
    if not match:
        fail(f"No x.y.z version found in {MANIFEST}")
    return match.group(1)


def expected_assets(version: str) -> dict[str, Path]:
    """Label → package file produced by build/package.py for this version."""
    return {
        "macOS (Apple Silicon)": DIST / f"Porta-{version}-macos-arm64.dmg",
        "macOS (Intel)": DIST / f"Porta-{version}-macos-x64.dmg",
        "Windows (x64 installer)": DIST / f"Porta-{version}-windows-x64-setup.exe",
        "Linux (Flatpak)": DIST / f"Porta-{version}-linux-x86_64.flatpak",
    }


def check_prerequisites(tag: str, dry_run: bool) -> None:
    for tool in ("git", "gh"):
        if shutil.which(tool) is None:
            fail(f"'{tool}' is not installed")
    if subprocess.run(["gh", "auth", "status"], cwd=ROOT, capture_output=True).returncode != 0:
        fail("GitHub CLI is not authenticated: run 'gh auth login'")
    if run("git", "status", "--porcelain"):
        if not dry_run:
            fail("The working tree has uncommitted changes: commit or stash them first")
        info(color("warning: uncommitted changes (ignored in dry-run)", "33"))
    branch = run("git", "rev-parse", "--abbrev-ref", "HEAD")
    run("git", "fetch", "--quiet", "origin", "--tags")
    if run("git", "rev-list", "--count", f"origin/{branch}..HEAD", check=False) not in ("", "0"):
        fail(f"Local '{branch}' has commits not pushed to origin: push them first")
    if run("git", "tag", "--list", tag):
        fail(f"Tag {tag} already exists: bump the version with build/package.py --bump first")
    if subprocess.run(["gh", "release", "view", tag], cwd=ROOT, capture_output=True).returncode == 0:
        fail(f"A GitHub release named {tag} already exists")


def mac_note(assets: dict[str, Path]) -> str:
    """macOS install hint, depending on whether every DMG carries a stapled notarization ticket."""
    dmgs = [p for p in assets.values() if p.suffix == ".dmg" and p.exists()]
    notarized = bool(dmgs) and all(
        subprocess.run(["xcrun", "stapler", "validate", str(p)], capture_output=True).returncode == 0 for p in dmgs)
    if notarized:
        return "**macOS:** signed with a Developer ID and notarized by Apple: open the DMG and drag Porta into Applications."
    return ("**macOS:** this build is not notarized. On first launch open *System Settings → Privacy & Security* "
            "and click **Open Anyway**, or run `xattr -dr com.apple.quarantine /Applications/Porta.app`.")


def release_notes(version: str, tag: str, assets: dict[str, Path]) -> str:
    previous = run("git", "describe", "--tags", "--abbrev=0", "HEAD", check=False)
    log_range = f"{previous}..HEAD" if previous else "HEAD"
    commits = run("git", "log", log_range, "--no-merges", "--format=- %s")
    downloads = "\n".join(f"| {label} | `{path.name}` |" for label, path in assets.items())
    return f"""## Porta {version}

### Downloads

| Platform | File |
|----------|------|
{downloads}
| Source code | `Porta-{version}-source.tar.gz`, `Porta-{version}-source.zip` |

**Linux:** `flatpak install --user Porta-{version}-linux-x86_64.flatpak`

{mac_note(assets)}

### Changes{f' since {previous}' if previous else ''}

{commits or '- Initial release'}
"""


def source_archives(version: str, tag: str, workdir: Path) -> list[Path]:
    """Archives of the tagged tree (git archive excludes untracked build outputs)."""
    prefix = f"Porta-{version}/"
    out = []
    for fmt in ("tar.gz", "zip"):
        path = workdir / f"Porta-{version}-source.{fmt}"
        run("git", "archive", f"--format={fmt}", f"--prefix={prefix}", "-o", str(path), "HEAD")
        out.append(path)
    return out


def cmd_release(args: argparse.Namespace) -> None:
    version = current_version()
    tag = f"v{version}"
    info(f"Releasing Porta {version} ({tag})")
    check_prerequisites(tag, args.dry_run)

    assets = expected_assets(version)
    missing = [p for p in assets.values() if not p.exists()]
    if missing and args.build:
        info("Building packages (build/package.py)…")
        if args.dry_run:
            info("[dry-run] would run build/package.py")
        else:
            subprocess.run([str(ROOT / "build" / "package.py")], cwd=ROOT, check=True)
            missing = [p for p in assets.values() if not p.exists()]
    if missing and not args.dry_run:
        fail("Missing packages (run build/package.py, or pass --build):\n  " + "\n  ".join(map(str, missing)))

    notes = Path(args.notes).read_text(encoding="utf-8") if args.notes else release_notes(version, tag, assets)
    commit = run("git", "rev-parse", "--short", "HEAD")

    print()
    print(f"  Tag:      {tag} → {commit}")
    print(f"  Release:  {'draft ' if args.draft else ''}{'pre-release' if args.prerelease else 'release'}")
    for label, path in assets.items():
        size = f"{path.stat().st_size / 1_048_576:.1f} MB" if path.exists() else "missing"
        print(f"  {label:<24} {path.name} ({size})")
    print(f"  {'Source code':<24} Porta-{version}-source.tar.gz / .zip")
    print()

    if args.dry_run:
        info("[dry-run] release notes:\n")
        print(notes)
        info("[dry-run] nothing was tagged or published")
        return

    if not args.yes:
        answer = input(f"Create tag {tag}, push it and publish the release? [y/N] ").strip().lower()
        if answer not in ("y", "yes", "s", "si", "sì"):
            fail("Aborted")

    info(f"Creating annotated tag {tag}")
    run("git", "tag", "-a", tag, "-m", f"Porta {version}")
    try:
        run("git", "push", "origin", tag)
    except SystemExit:
        run("git", "tag", "-d", tag, check=False)
        raise

    with tempfile.TemporaryDirectory() as tmp:
        files = [str(p) for p in assets.values()] + [str(p) for p in source_archives(version, tag, Path(tmp))]
        # Porta's auto-updater verifies every download against this file.
        sums = Path(tmp) / "SHA256SUMS"
        sums.write_text("".join(f"{sha256(Path(f))}  {Path(f).name}\n" for f in files), encoding="utf-8")
        files.append(str(sums))
        notes_file = Path(tmp) / "notes.md"
        notes_file.write_text(notes, encoding="utf-8")
        cmd = ["gh", "release", "create", tag, *files, "--title", f"Porta {version}",
               "--notes-file", str(notes_file), "--verify-tag"]
        if args.draft:
            cmd.append("--draft")
        if args.prerelease:
            cmd.append("--prerelease")
        info("Uploading release assets (this can take a while)…")
        url = run(*cmd)
    info(f"Published: {url}")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _age(iso: str) -> str:
    from datetime import datetime, timezone
    try:
        started = datetime.fromisoformat(iso.replace("Z", "+00:00"))
    except ValueError:
        return ""
    minutes = int((datetime.now(timezone.utc) - started).total_seconds() // 60)
    return f"{minutes // 60}h {minutes % 60:02d}m ago" if minutes >= 60 else f"{minutes}m ago"


# Package format → build/package.py target (the platform names work too).
BUILD_TARGETS = {"dmg": "mac", "installer": "windows", "flatpak": "linux", "mac": "mac", "windows": "windows", "linux": "linux"}


def cmd_build(args: argparse.Namespace) -> None:
    """Builds some or all packages into dist/ through build/package.py."""
    formats = args.formats or ["all"]
    cmd = [str(ROOT / "build" / "package.py")]
    if "all" not in formats:
        for target in dict.fromkeys(BUILD_TARGETS[f] for f in formats):
            cmd += ["--only", target]
    if args.bump:
        cmd += ["--bump", args.bump]
    elif args.explicit:
        cmd += ["--version", args.explicit]
    info("build/package.py " + " ".join(cmd[1:]))
    sys.stdout.flush()  # keep this line above the build output
    sys.exit(subprocess.run(cmd, cwd=ROOT).returncode)


def cmd_notary(args: argparse.Namespace) -> None:
    """Shows Apple notarization status for the submissions and the DMGs of the current version."""
    if shutil.which("xcrun") is None:
        fail("xcrun not found: notarization status is only available on macOS")
    profile = args.profile

    if args.log:
        result = subprocess.run(["xcrun", "notarytool", "log", args.log, "--keychain-profile", profile],
                                cwd=ROOT, text=True, capture_output=True)
        print(result.stdout or result.stderr)
        return

    result = subprocess.run(["xcrun", "notarytool", "history", "--keychain-profile", profile, "--output-format", "json"],
                            cwd=ROOT, text=True, capture_output=True)
    try:
        history = json.loads(result.stdout).get("history", [])
    except json.JSONDecodeError:
        fail(f"cannot read notarization history (profile '{profile}'): {(result.stderr or result.stdout).strip()}")

    version = current_version()
    if not args.all:
        history = [h for h in history if f"-{version}-" in h.get("name", "")]
    colors = {"Accepted": "32", "In Progress": "33", "Invalid": "31", "Rejected": "31"}

    info(f"Apple notarization submissions{'' if args.all else f' for {version}'} (profile '{profile}')")
    if not history:
        print("  none")
    for h in history:
        status = h.get("status", "?")
        print(f"  {color(f'{status:<12}', colors.get(status, '0'))} {h.get('name', '?'):<40} "
              f"{_age(h.get('createdDate', '')):<10} {h.get('id', '')}")

    print()
    info(f"DMGs in dist/ for {version}")
    for label, path in expected_assets(version).items():
        if path.suffix != ".dmg":
            continue
        if not path.exists():
            state = color("missing", "31")
        elif subprocess.run(["xcrun", "stapler", "validate", str(path)], capture_output=True).returncode == 0:
            state = color("notarized and stapled", "32")
        elif (ROOT / "artifacts" / "notary" / f"{path.name}.json").exists():
            state = color("submitted, waiting for Apple", "33")
        else:
            state = color("not notarized", "31")
        print(f"  {label:<24} {path.name:<36} {state}")

    pending = sorted((ROOT / "artifacts" / "notary").glob("*.json"))
    if pending:
        names = " ".join(f"dist/{json.loads(p.read_text())['dmg']}" for p in pending)
        print(f"\nWhen Apple accepts, staple with: build/macos/make_dmg.py --notarize {names}")


def main() -> None:
    parser = argparse.ArgumentParser(prog="porta-cmd.py", description="Porta release tool")
    sub = parser.add_subparsers(dest="command", required=True)

    build = sub.add_parser("build", help="build packages into dist/ (all of them, or the given formats)",
                           description="Build the given package formats for the current version; with no format, build all.")
    build.add_argument("formats", nargs="*", choices=["all", *BUILD_TARGETS], metavar="FORMAT",
                       help="all (default), dmg, installer or flatpak (or mac, windows, linux)")
    bump = build.add_mutually_exclusive_group()
    bump.add_argument("--bump", nargs="?", const="patch", choices=("major", "minor", "patch"),
                      help="increment the version first (default part: patch)")
    bump.add_argument("--version", dest="explicit", metavar="X.Y.Z", help="set an explicit version first")
    build.set_defaults(func=cmd_build)

    rel = sub.add_parser("release", help="tag the current version and publish a GitHub release")
    rel.add_argument("--build", action="store_true", help="run build/package.py if packages are missing")
    rel.add_argument("--draft", action="store_true", help="create the release as a draft")
    rel.add_argument("--prerelease", action="store_true", help="mark the release as a pre-release")
    rel.add_argument("--notes", metavar="FILE", help="use this Markdown file as release notes")
    rel.add_argument("--dry-run", action="store_true", help="show what would happen without tagging or publishing")
    rel.add_argument("-y", "--yes", action="store_true", help="do not ask for confirmation")
    rel.set_defaults(func=cmd_release)

    notary = sub.add_parser("notary", help="show Apple notarization status of the macOS DMGs")
    notary.add_argument("--all", action="store_true", help="show submissions of every version, not just the current one")
    notary.add_argument("--log", metavar="ID", help="print Apple's detailed report for a submission")
    notary.add_argument("--profile", default="porta-notary", help="notarytool keychain profile (default: porta-notary)")
    notary.set_defaults(func=cmd_notary)

    ver = sub.add_parser("version", help="print the current version")
    ver.set_defaults(func=lambda _: print(current_version()))

    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
