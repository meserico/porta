#!/usr/bin/env python3
"""Builds the Porta Windows installer with makensis from a published win-x64 folder.

Usage: make_installer.py <publish-dir> --version X.Y.Z
Requires makensis (brew install makensis / apt install nsis).
"""
from __future__ import annotations

import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from common import ASSETS, ROOT, Context, cli_main, require, run  # noqa: E402

HERE = Path(__file__).resolve().parent


def build(ctx: Context) -> Path:
    makensis = require("makensis", "brew install makensis / apt install nsis")
    out = ctx.dist / f"Porta-{ctx.version}-windows-x64-setup.exe"
    # makensis aborts with std::bad_alloc when no locale is set.
    env = {"LC_ALL": os.environ.get("LC_ALL") or "en_US.UTF-8", "LANG": os.environ.get("LANG") or "en_US.UTF-8"}
    run([makensis, "-V2", "-INPUTCHARSET", "UTF8",
         f"-DVERSION={ctx.version}", f"-DSRCDIR={ctx.publish_dir}", f"-DOUTFILE={out}", f"-DASSETS={ASSETS}", f"-DROOTDIR={ROOT}",
         HERE / "porta.nsi"], env=env)
    print(f"  → {out}")
    return out


if __name__ == "__main__":
    cli_main(build, "Build the Porta Windows installer.")
