"""Builds Porta-<version>-linux-<arch>.AppImage for the architecture of this machine.

Needs patchelf, desktop-file-utils, appstream and zsync. The image runs on systems whose glibc is
at least as recent as the one here, so releases are built on the oldest supported Ubuntu.
"""
from __future__ import annotations

import datetime
import hashlib
import platform
import re
import shutil
import subprocess
import urllib.request
from pathlib import Path

from common import APP_ID, ARTIFACTS, ASSETS, DIST, REPOSITORY, ROOT, PackagingError, cargo_build, fresh_dir, log, render_template, require, run

HERE = Path(__file__).resolve().parent
# To move to a newer appimagetool, take the digests from
# `gh api repos/AppImage/appimagetool/releases/tags/<version>`.
TOOL_URL = "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-{arch}.AppImage"
TOOL_SHA256 = {
    "x86_64": "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0",
    "aarch64": "f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158",
}
# Opened with dlopen when Porta runs, so the linker does not know about them.
RUNTIME_LIBRARIES = ("libxkbcommon.so.0", "libxkbcommon-x11.so.0", "libXcursor.so.1", "libXi.so.6", "libXrandr.so.2",
                     "libXrender.so.1", "libwayland-cursor.so.0", "libwayland-egl.so.1")
# Left to the system, after github.com/AppImageCommunity/pkg2appimage/blob/master/excludelist: the C
# and C++ libraries, the graphics drivers and what must match the display server and the fonts.
SYSTEM_LIBRARIES = re.compile(
    r"^(ld-linux.*|lib(c|m|dl|rt|pthread|resolv|util|stdc\+\+|gcc_s|GL|EGL|GLX|GLdispatch|OpenGL|drm|gbm|X11|X11-xcb|xcb"
    r"|wayland-client|fontconfig|freetype|harfbuzz|expat|uuid|z))\.so")
APP_RUN = """#!/bin/sh
here="$(dirname "$(readlink -f "$0")")"
exec "$here/usr/bin/porta" "$@"
"""


def install(source: Path, target: Path, mode: int = 0o644) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)
    target.chmod(mode)


def find_library(name: str) -> Path:
    listing = subprocess.run([shutil.which("ldconfig") or "/sbin/ldconfig", "-p"], capture_output=True, text=True, check=True).stdout
    wanted = {"x86_64": "x86-64", "aarch64": "AArch64"}[platform.machine()]
    for line in listing.splitlines():
        fields = line.split()
        if fields and fields[0] == name and wanted in line:
            return Path(fields[-1]).resolve()
    raise PackagingError(f"{name} is not installed on this machine")


def bundle_libraries(program: Path, folder: Path) -> None:
    """Copies the libraries Porta needs and most systems may lack. Each one finds the others through
    its rpath: without LD_LIBRARY_PATH, programs that Porta opens keep using those of the system."""
    def needed(file: Path) -> list[str]:
        return subprocess.run(["patchelf", "--print-needed", str(file)], capture_output=True, text=True, check=True).stdout.split()

    queue = [*RUNTIME_LIBRARIES, *needed(program)]
    while queue:
        name = queue.pop()
        target = folder / name
        if SYSTEM_LIBRARIES.match(name) or target.exists():
            continue
        install(find_library(name), target)
        run(["patchelf", "--set-rpath", "$ORIGIN", target])
        queue += needed(target)
    run(["patchelf", "--set-rpath", "$ORIGIN/../lib", program])


def fetch_tool(arch: str) -> Path:
    tool = ARTIFACTS / f"appimagetool-{arch}"
    if not tool.exists() or hashlib.sha256(tool.read_bytes()).hexdigest() != TOOL_SHA256[arch]:
        log("Downloading appimagetool")
        with urllib.request.urlopen(TOOL_URL.format(arch=arch)) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != TOOL_SHA256[arch]:
            raise PackagingError("appimagetool: unexpected checksum")
        tool.write_bytes(data)
    tool.chmod(0o755)
    return tool


def build(version: str) -> list[Path]:
    arch = platform.machine()
    if arch not in TOOL_SHA256:
        raise PackagingError(f"no AppImage for {arch}")
    for tool, package in {"patchelf": "patchelf", "desktop-file-validate": "desktop-file-utils",
                          "appstreamcli": "appstream", "zsyncmake": "zsync"}.items():
        require(tool, f"install {package}")

    program = cargo_build()
    app = fresh_dir(ARTIFACTS / "Porta.AppDir")
    share = app / "usr" / "share"
    install(program, app / "usr" / "bin" / "porta", 0o755)
    bundle_libraries(app / "usr" / "bin" / "porta", app / "usr" / "lib")

    desktop = HERE / f"{APP_ID}.desktop"
    install(desktop, share / "applications" / desktop.name)
    install(desktop, app / desktop.name)
    # appimagetool looks for the metainfo only under its older name.
    metainfo = share / "metainfo" / f"{APP_ID}.appdata.xml"
    metainfo.parent.mkdir(parents=True)
    render_template(HERE / f"{APP_ID}.metainfo.xml", metainfo, {"VERSION": version, "DATE": datetime.date.today().isoformat()})
    install(ROOT / "LICENSE", share / "doc" / "porta" / "LICENSE")
    for size in (16, 24, 32, 48, 64, 128, 256, 512):
        install(ASSETS / "icon" / f"porta-{size}.png", share / "icons" / "hicolor" / f"{size}x{size}" / "apps" / f"{APP_ID}.png")
    install(ASSETS / "icon" / "porta.svg", share / "icons" / "hicolor" / "scalable" / "apps" / f"{APP_ID}.svg")
    install(ASSETS / "icon" / "porta-256.png", app / f"{APP_ID}.png")
    install(ASSETS / "icon" / "porta-256.png", app / ".DirIcon")
    (app / "AppRun").write_text(APP_RUN, encoding="utf-8")
    (app / "AppRun").chmod(0o755)
    run(["desktop-file-validate", desktop])
    run(["appstreamcli", "validate", "--no-net", metainfo])

    # Update information for AppImage tools; appimagetool also writes the .zsync file they read.
    owner, name = REPOSITORY.split("/")
    update = f"gh-releases-zsync|{owner}|{name}|latest|Porta-*-linux-{arch}.AppImage.zsync"
    image = DIST / f"Porta-{version}-linux-{arch}.AppImage"
    # --no-appstream: checked above; its own check fails when a link in the metainfo cannot be reached.
    run([fetch_tool(arch), "--no-appstream", "-u", update, app, image], cwd=DIST, env={"ARCH": arch, "APPIMAGE_EXTRACT_AND_RUN": "1"})
    zsync = image.with_name(image.name + ".zsync")
    if not zsync.is_file():
        raise PackagingError(f"{zsync.name} was not written")
    return [image, zsync]
