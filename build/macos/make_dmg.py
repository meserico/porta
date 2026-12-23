#!/usr/bin/env python3
"""Builds Porta.app from a folder with its binary and wraps it in a styled drag-to-install DMG.

Usage: make_dmg.py <publish-dir> --version X.Y.Z [--arch arm64|x64]
Requires macOS (codesign, tiffutil). dmgbuild is installed automatically into a local venv.

Signing: when the keychain holds a "Developer ID Application" certificate, every binary is signed
with it (with several, PORTA_TEAM_ID picks one, or you are asked on the terminal and the choice is
remembered in artifacts/signing-identity) and the DMG is notarized with the notarytool profile NOTARY_PROFILE (default: porta-notary) and stapled.
All DMGs are submitted together and Apple's answers are awaited in parallel. Each submission
is recorded in artifacts/notary/, so an interrupted run can be resumed without re-uploading:
  make_dmg.py --notarize dist/Porta-X.Y.Z-macos-*.dmg
Add --resubmit (before --notarize) to upload again even if a submission exists (e.g. one stuck "In Progress").
Without that certificate the app is signed ad hoc and not notarized.
Store the notary credentials once, with an app-specific password from account.apple.com:
  xcrun notarytool store-credentials porta-notary --apple-id you@example.com --team-id <TEAM_ID>
  PORTA_ADHOC=1       force an ad-hoc signature
  PORTA_NOTARIZE=0    sign with the Developer ID but skip notarization
"""
from __future__ import annotations

import functools
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from common import APP_ID, ARTIFACTS, ASSETS, ROOT, Context, PackagingError, fresh_dir, log, render_template, run  # noqa: E402

HERE = Path(__file__).resolve().parent
VENV = ARTIFACTS / ".venv-dmg"
SIGNING_CHOICE = ARTIFACTS / "signing-identity"  # identity picked on this Mac (artifacts/ is not versioned)
MACHO_MAGIC = {b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe", b"\xca\xfe\xba\xbe", b"\xfe\xed\xfa\xcf"}


def developer_ids() -> list[str]:
    out = subprocess.run(["security", "find-identity", "-v", "-p", "codesigning"], capture_output=True, text=True).stdout
    return list(dict.fromkeys(re.findall(r'"(Developer ID Application: [^"]+ \([A-Z0-9]{10}\))"', out)))


@functools.cache
def signing_identity() -> str:
    """
    The Developer ID Application identity to sign with, or "-" (ad hoc). PORTA_TEAM_ID picks one by team;
    otherwise a single identity is used as is, and with several the user chooses one on the terminal.
    The choice is remembered in artifacts/, so another developer's certificate is never picked silently.
    """
    if os.environ.get("PORTA_ADHOC") == "1":
        return "-"
    ids = developer_ids()
    if team := os.environ.get("PORTA_TEAM_ID"):
        ids = [i for i in ids if i.endswith(f"({team})")]
        if not ids:
            raise PackagingError(f"no Developer ID Application certificate for team {team} in the keychain")
    if not ids:
        print("  ! no Developer ID Application certificate in the keychain: signing ad hoc", file=sys.stderr)
        return "-"
    if len(ids) == 1:
        return ids[0]

    saved = SIGNING_CHOICE.read_text(encoding="utf-8").strip() if SIGNING_CHOICE.exists() else ""
    if saved in ids:
        log(f"Signing with {saved} (delete {SIGNING_CHOICE.relative_to(ROOT)} to choose again)")
        return saved
    if not sys.stdin.isatty():
        raise PackagingError("several Developer ID certificates in the keychain: set PORTA_TEAM_ID to pick one")

    print("Several Developer ID Application certificates are in the keychain:")
    for n, identity in enumerate(ids, 1):
        print(f"  {n}) {identity}")
    while True:
        try:
            answer = input(f"Which one signs Porta? [1-{len(ids)}] ").strip()
        except EOFError:
            raise PackagingError("no signing certificate chosen") from None
        if answer.isdigit() and 1 <= int(answer) <= len(ids):
            break
    choice = ids[int(answer) - 1]
    SIGNING_CHOICE.parent.mkdir(parents=True, exist_ok=True)
    SIGNING_CHOICE.write_text(choice + "\n", encoding="utf-8")
    log(f"Remembered in {SIGNING_CHOICE.relative_to(ROOT)}")
    return choice


def notary_profile() -> str | None:
    if os.environ.get("PORTA_NOTARIZE") == "0":
        return None
    profile = os.environ.get("NOTARY_PROFILE", "porta-notary")
    check = subprocess.run(["xcrun", "notarytool", "history", "--keychain-profile", profile], capture_output=True, text=True)
    if check.returncode != 0:
        print(f"  ! notarytool profile '{profile}' not available: the DMG will not be notarized", file=sys.stderr)
        return None
    return profile


def is_macho(path: Path) -> bool:
    try:
        with path.open("rb") as f:
            return f.read(4) in MACHO_MAGIC
    except OSError:
        return False


def sign_app(app: Path, identity: str) -> None:
    """Signs every file in Contents/MacOS, then the bundle (inside-out, as notarization requires).

    codesign treats everything in Contents/MacOS as code, so any file next to the main binary
    needs its own signature; Mach-O binaries also get the hardened runtime.
    """
    base = ["codesign", "--force", "-s", identity]
    base += ["--timestamp=none"] if identity == "-" else ["--timestamp"]
    files = sorted(p for p in (app / "Contents" / "MacOS").rglob("*")
                   if p.is_file() and not p.is_symlink() and p.name != "Porta")
    machos = [p for p in files if is_macho(p)]
    others = [p for p in files if not is_macho(p)]
    for binary in machos:
        run([*base, "--options", "runtime", binary], quiet=True)
    for i in range(0, len(others), 200):  # batches keep the command line short
        run([*base, *others[i:i + 200]], quiet=True)
    run([*base, "--options", "runtime", app], quiet=True)
    run(["codesign", "--verify", "--deep", "--strict", app], quiet=True)


NOTARY_DIR = ARTIFACTS / "notary"


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _record(dmg: Path) -> Path:
    return NOTARY_DIR / f"{dmg.name}.json"


def _notarytool(*args: str) -> dict:
    result = subprocess.run(["xcrun", "notarytool", *args, "--output-format", "json"], capture_output=True, text=True)
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError:
        raise PackagingError(f"notarytool {args[0]} failed: {(result.stderr or result.stdout).strip()}")


def submit(dmg: Path, profile: str, resubmit: bool = False) -> str:
    """Uploads a DMG (unless this exact file was already submitted) and returns the submission id."""
    sha = _sha256(dmg)
    record = _record(dmg)
    if record.exists() and not resubmit:
        saved = json.loads(record.read_text())
        if saved.get("sha256") == sha:
            log(f"{dmg.name}: already submitted ({saved['id']}), resuming")
            return saved["id"]
    log(f"Submitting {dmg.name} to Apple")
    info = _notarytool("submit", str(dmg), "--keychain-profile", profile)
    if "id" not in info:
        raise PackagingError(f"{dmg.name}: submission failed: {info.get('message', info)}")
    NOTARY_DIR.mkdir(parents=True, exist_ok=True)
    record.write_text(json.dumps({"id": info["id"], "sha256": sha, "dmg": dmg.name}, indent=2))
    return info["id"]


def wait_and_staple(dmg: Path, submission_id: str, profile: str) -> None:
    info = _notarytool("wait", submission_id, "--keychain-profile", profile)
    status = info.get("status")
    if status != "Accepted":
        detail = subprocess.run(["xcrun", "notarytool", "log", submission_id, "--keychain-profile", profile],
                                capture_output=True, text=True).stdout
        raise PackagingError(f"{dmg.name}: notarization {status or 'failed'}: {info.get('message', '')}\n{detail}".strip())
    run(["xcrun", "stapler", "staple", dmg], quiet=True)
    run(["xcrun", "stapler", "validate", dmg], quiet=True)
    _record(dmg).unlink(missing_ok=True)
    log(f"{dmg.name}: notarized and stapled")


def notarize_all(dmgs: list[Path], resubmit: bool = False) -> None:
    """Submits every DMG, then waits for all of Apple's answers in parallel and staples each ticket."""
    profile = notary_profile()
    if profile is None or not dmgs:
        return
    submissions = [(dmg, submit(dmg, profile, resubmit)) for dmg in dmgs]
    log(f"Waiting for Apple to notarize {len(submissions)} DMG(s) in parallel")
    with ThreadPoolExecutor(max_workers=len(submissions)) as pool:
        futures = [pool.submit(wait_and_staple, dmg, sid, profile) for dmg, sid in submissions]
        errors = [f.exception() for f in futures if f.exception()]
    if errors:
        raise PackagingError("\n".join(map(str, errors)))


def is_developer_signed(dmg: Path) -> bool:
    out = subprocess.run(["codesign", "-dvv", str(dmg)], capture_output=True, text=True).stderr
    return "Authority=Developer ID Application" in out


def ensure_dmgbuild() -> Path:
    exe = VENV / "bin" / "dmgbuild"
    if not exe.exists():
        log("Installing dmgbuild into a local virtual environment")
        run([sys.executable, "-m", "venv", VENV], quiet=True)
        run([VENV / "bin" / "pip", "install", "--quiet", "--disable-pip-version-check", "dmgbuild"], quiet=True)
    return exe


def build(ctx: Context, arch: str = "arm64") -> Path:
    if platform.system() != "Darwin":
        raise PackagingError("the DMG can only be built on macOS")
    work = fresh_dir(ARTIFACTS / f"dmg-{arch}")
    app = work / "Porta.app"
    dmg = ctx.dist / f"Porta-{ctx.version}-macos-{arch}.dmg"

    # Bundle layout
    shutil.copytree(ctx.publish_dir, app / "Contents" / "MacOS", symlinks=True)
    (app / "Contents" / "Resources").mkdir(parents=True)
    shutil.copy2(ASSETS / "icon" / "porta.icns", app / "Contents" / "Resources" / "Porta.icns")
    render_template(HERE / "Info.plist", app / "Contents" / "Info.plist", {"VERSION": ctx.version, "APP_ID": APP_ID})
    os.chmod(app / "Contents" / "MacOS" / "Porta", 0o755)

    # Hardened-runtime signature (a signature is required on Apple Silicon).
    identity = signing_identity()
    log(f"Signing Porta.app ({'ad hoc' if identity == '-' else identity})")
    sign_app(app, identity)

    # Retina-aware background (TIFF with 1x + 2x representations)
    background = work / "background.tiff"
    run(["tiffutil", "-cathidpicheck", ASSETS / "installer" / "dmg-background.png",
         ASSETS / "installer" / "dmg-background@2x.png", "-out", background], quiet=True)

    # The GPL text sits in the window too, so it can be opened before installing.
    license_file = work / "License.txt"
    shutil.copyfile(ROOT / "LICENSE", license_file)

    # dmgbuild writes the Finder layout (.DS_Store) directly, so no Finder automation is needed.
    dmg.unlink(missing_ok=True)
    run([ensure_dmgbuild(), "-s", HERE / "dmg-settings.py",
         "-D", f"app={app}", "-D", f"background={background}", "-D", f"license_file={license_file}", "-D", f"volume_icon={ASSETS / 'icon' / 'porta.icns'}",
         f"Porta {ctx.version}", dmg], quiet=True)

    if identity != "-":
        # Notarization happens afterwards in notarize_all(), for every architecture at once.
        run(["codesign", "--force", "--timestamp", "-s", identity, dmg], quiet=True)
    print(f"  → {dmg}")
    return dmg


if __name__ == "__main__":
    import argparse
    from common import DIST
    parser = argparse.ArgumentParser(description="Build (and notarize) the Porta macOS DMG.")
    parser.add_argument("publish_dir", type=Path, nargs="?")
    parser.add_argument("--version")
    parser.add_argument("--arch", choices=("arm64", "x64"), default="arm64")
    parser.add_argument("--notarize", nargs="+", type=Path, metavar="DMG",
                        help="only notarize and staple existing DMGs (resumes earlier submissions)")
    parser.add_argument("--resubmit", action="store_true",
                        help="with --notarize: upload again, ignoring earlier submissions of the same file")
    args = parser.parse_args()
    try:
        if args.notarize:
            notarize_all([p.resolve() for p in args.notarize], args.resubmit)
            sys.exit(0)
        if not args.publish_dir or not args.version:
            parser.error("publish_dir and --version are required to build a DMG")
        if not args.publish_dir.is_dir():
            sys.exit(f"error: publish folder not found: {args.publish_dir}")
        DIST.mkdir(exist_ok=True)
        dmg = build(Context(args.version, args.publish_dir.resolve()), args.arch)
        if is_developer_signed(dmg):
            notarize_all([dmg])
    except PackagingError as exc:
        sys.exit(f"error: {exc}")
