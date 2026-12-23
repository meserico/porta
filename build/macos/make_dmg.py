"""Builds Porta.app and wraps it in a styled drag-to-install DMG, signed and notarized.

Runs on macOS (codesign, tiffutil). dmgbuild is installed automatically into a local venv.

Signing uses the "Developer ID Application" certificate in the keychain. With several,
PORTA_TEAM_ID picks one, or you are asked on the terminal and the choice is remembered in
artifacts/signing-identity. Without one the app is signed ad hoc and not notarized.
Notarization uses APPLE_ID and APPLE_PASSWORD (an app-specific password from account.apple.com),
as the release workflow does, or a notarytool profile stored once in the keychain:
  xcrun notarytool store-credentials porta-notary --apple-id you@example.com --team-id <TEAM_ID>
"""
from __future__ import annotations

import functools
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

from common import APP_ID, ARTIFACTS, ASSETS, DIST, ON_CI, ROOT, PackagingError, cargo_build, fresh_dir, log, render_template, run

HERE = Path(__file__).resolve().parent
VENV = ARTIFACTS / ".venv-dmg"
DMGBUILD = "dmgbuild==1.6.7"
TARGETS = {"arm64": "aarch64-apple-darwin", "x64": "x86_64-apple-darwin"}
MINIMUM_MACOS = "12.0"  # as in Info.plist
SIGNING_CHOICE = ARTIFACTS / "signing-identity"  # identity picked on this Mac (artifacts/ is not versioned)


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
    ids = developer_ids()
    if team := os.environ.get("PORTA_TEAM_ID"):
        ids = [i for i in ids if i.endswith(f"({team})")]
        if not ids:
            raise PackagingError(f"no Developer ID Application certificate for team {team} in the keychain")
    if not ids and ON_CI:
        raise PackagingError("no Developer ID Application certificate in the keychain")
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


def notary_credentials(identity: str) -> list[str] | None:
    """Arguments that authenticate notarytool, or None when no credentials are set up."""
    apple_id, password = os.environ.get("APPLE_ID"), os.environ.get("APPLE_PASSWORD")
    if apple_id and password:
        return ["--apple-id", apple_id, "--password", password, "--team-id", identity[-11:-1]]
    if ON_CI:
        raise PackagingError("APPLE_ID or APPLE_PASSWORD is empty")
    profile = ["--keychain-profile", os.environ.get("NOTARY_PROFILE", "porta-notary")]
    if subprocess.run(["xcrun", "notarytool", "history", *profile], capture_output=True).returncode == 0:
        return profile
    print("  ! no notarization credentials: the DMG will not be notarized", file=sys.stderr)
    return None


def notarize(dmg: Path, credentials: list[str]) -> None:
    def notarytool(*args: str) -> subprocess.CompletedProcess:
        return subprocess.run(["xcrun", "notarytool", *args, *credentials], capture_output=True, text=True)

    log(f"Notarizing {dmg.name}")
    result = notarytool("submit", str(dmg), "--wait", "--timeout", "45m", "--output-format", "json")
    try:
        answer = json.loads(result.stdout)
    except json.JSONDecodeError:
        raise PackagingError(f"notarytool failed: {(result.stderr or result.stdout).strip()}") from None
    if answer.get("status") != "Accepted":
        details = notarytool("log", answer["id"]).stdout if "id" in answer else ""
        raise PackagingError(f"{dmg.name}: notarization {answer.get('status', 'failed')}: {answer.get('message', '')}\n{details}".strip())
    run(["xcrun", "stapler", "staple", dmg], quiet=True)
    run(["xcrun", "stapler", "validate", dmg], quiet=True)


def ensure_dmgbuild() -> Path:
    exe = VENV / "bin" / "dmgbuild"
    if not exe.exists():
        log("Installing dmgbuild into a local virtual environment")
        run([sys.executable, "-m", "venv", VENV], quiet=True)
        run([VENV / "bin" / "pip", "install", "--quiet", "--disable-pip-version-check", DMGBUILD], quiet=True)
    return exe


def build(version: str, arch: str, notarized: bool = True) -> list[Path]:
    if platform.system() != "Darwin":
        raise PackagingError("the DMG is built on macOS, or by the release workflow")
    identity = signing_identity()
    credentials = notary_credentials(identity) if notarized and identity != "-" else None
    program = cargo_build(TARGETS[arch], {"MACOSX_DEPLOYMENT_TARGET": MINIMUM_MACOS})
    work = fresh_dir(ARTIFACTS / f"dmg-{arch}")
    app = work / "Porta.app"
    dmg = DIST / f"Porta-{version}-macos-{arch}.dmg"

    contents = app / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources").mkdir()
    shutil.copy2(program, contents / "MacOS" / "Porta")
    shutil.copy2(ASSETS / "icon" / "porta.icns", contents / "Resources" / "Porta.icns")
    render_template(HERE / "Info.plist", contents / "Info.plist", {"VERSION": version, "APP_ID": APP_ID})

    # Hardened-runtime signature (a signature is required on Apple Silicon).
    log(f"Signing Porta.app ({'ad hoc' if identity == '-' else identity})")
    timestamp = "--timestamp=none" if identity == "-" else "--timestamp"
    run(["codesign", "--force", "-s", identity, timestamp, "--options", "runtime", app], quiet=True)
    run(["codesign", "--verify", "--deep", "--strict", app], quiet=True)

    # Retina-aware background (TIFF with 1x + 2x representations)
    background = work / "background.tiff"
    run(["tiffutil", "-cathidpicheck", ASSETS / "installer" / "dmg-background.png",
         ASSETS / "installer" / "dmg-background@2x.png", "-out", background], quiet=True)

    # The GPL text sits in the window too, so it can be opened before installing.
    license_file = work / "License.txt"
    shutil.copyfile(ROOT / "LICENSE", license_file)

    # dmgbuild writes the Finder layout (.DS_Store) directly, so no Finder automation is needed.
    tool = ensure_dmgbuild()
    for attempt in range(3):
        dmg.unlink(missing_ok=True)
        try:
            run([tool, "-s", HERE / "dmg-settings.py", "-D", f"app={app}", "-D", f"background={background}",
                 "-D", f"license_file={license_file}", "-D", f"volume_icon={ASSETS / 'icon' / 'porta.icns'}",
                 f"Porta {version}", dmg], quiet=True)
            break
        except PackagingError as e:  # hdiutil fails now and then on busy machines
            if attempt == 2:
                raise
            log(f"dmgbuild failed, trying again: {e}")
            time.sleep(10)

    if identity != "-":
        run(["codesign", "--force", "--timestamp", "-s", identity, dmg], quiet=True)
    if credentials:
        notarize(dmg, credentials)
    return [dmg]
