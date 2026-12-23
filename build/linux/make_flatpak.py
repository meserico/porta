#!/usr/bin/env python3
"""Builds a single-file .flatpak bundle from a published linux-x64 folder.

Usage: make_flatpak.py <publish-dir> --version X.Y.Z
It uses the local flatpak-builder on Linux when there is one, otherwise Podman or Docker
(override the image with FLATPAK_IMAGE).
"""
from __future__ import annotations

import datetime
import os
import platform
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from common import APP_ID, ARTIFACTS, ASSETS, Context, PackagingError, cli_main, container_tool, fresh_dir, render_template, run  # noqa: E402

HERE = Path(__file__).resolve().parent
FLATHUB = "https://dl.flathub.org/repo/flathub.flatpakrepo"
DEFAULT_IMAGE = "ghcr.io/flathub-infra/flatpak-github-actions:freedesktop-24.08"


def stage(ctx: Context, work: Path) -> None:
    stage_dir = work / "stage"
    shutil.copytree(ctx.publish_dir, stage_dir / "porta-bin", symlinks=True)
    shutil.copy2(HERE / f"{APP_ID}.desktop", stage_dir)
    render_template(HERE / f"{APP_ID}.metainfo.xml", stage_dir / f"{APP_ID}.metainfo.xml",
                    {"VERSION": ctx.version, "DATE": datetime.date.today().isoformat()})
    icons = stage_dir / "icons"
    icons.mkdir()
    for icon in [*(ASSETS / "icon").glob("porta-*.png"), ASSETS / "icon" / "porta.svg"]:
        shutil.copy2(icon, icons)
    shutil.copy2(HERE / f"{APP_ID}.yml", work)


def build(ctx: Context) -> Path:
    work = fresh_dir(ARTIFACTS / "flatpak")
    stage(ctx, work)
    bundle = f"Porta-{ctx.version}-linux-x86_64.flatpak"
    script = "\n".join([
        "set -e",
        f"flatpak remote-add --user --if-not-exists flathub {FLATHUB}",
        f"flatpak-builder --user --install-deps-from=flathub --disable-rofiles-fuse --force-clean --repo=repo build-dir {APP_ID}.yml",
        f"flatpak build-bundle repo '{bundle}' {APP_ID} --runtime-repo={FLATHUB}",
    ])

    if platform.system() == "Linux" and shutil.which("flatpak-builder"):
        run(["bash", "-c", script], cwd=work)
    else:
        image = os.environ.get("FLATPAK_IMAGE", DEFAULT_IMAGE)
        run([container_tool(), "run", "--rm", "--privileged", "--platform", "linux/amd64",
             "-v", f"{work}:/work", "-w", "/work", image, "bash", "-c", script])

    built = work / bundle
    if not built.exists():
        raise PackagingError(f"flatpak bundle was not produced: {built}")
    out = ctx.dist / bundle
    shutil.copy2(built, out)
    print(f"  → {out}")
    return out


if __name__ == "__main__":
    cli_main(build, "Build the Porta Flatpak bundle.")
