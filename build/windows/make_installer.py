"""Builds the Windows x64 installer with NSIS (makensis). Runs on Windows with Visual Studio's C++ tools."""
from __future__ import annotations

import os
import shutil
from pathlib import Path

from common import ARTIFACTS, ASSETS, DIST, ROOT, PackagingError, cargo_build, fresh_dir, run

HERE = Path(__file__).resolve().parent
# Runtime of Visual C++: installed next to Porta, since Windows does not include it.
RUNTIME = ("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll")


def program_files() -> list[Path]:
    return [Path(os.environ[v]) for v in ("ProgramFiles", "ProgramFiles(x86)") if v in os.environ]


def find_makensis() -> str:
    found = shutil.which("makensis") or next((str(p) for d in program_files() if (p := d / "NSIS" / "makensis.exe").exists()), None)
    if found is None:
        raise PackagingError("makensis not found: install NSIS (choco install nsis)")
    return found


def find_runtime() -> Path:
    folders = [f for d in program_files() for f in d.glob("Microsoft Visual Studio/*/*/VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT")
               if all((f / name).exists() for name in RUNTIME)]
    if not folders:
        raise PackagingError("the Visual C++ runtime was not found: install the C++ tools of Visual Studio")
    return max(folders, key=lambda f: [int(n) for n in f.parts[-3].split(".") if n.isdigit()])


def installer(version: str, files: Path) -> Path:
    out = DIST / f"Porta-{version}-windows-x64-setup.exe"
    # makensis aborts with std::bad_alloc when no locale is set.
    env = {} if os.name == "nt" else {"LC_ALL": os.environ.get("LC_ALL") or "C.UTF-8"}
    run([find_makensis(), "-V2", "-INPUTCHARSET", "UTF8", f"-DVERSION={version}", f"-DSRCDIR={files}", f"-DOUTFILE={out}",
         f"-DASSETS={ASSETS}", f"-DROOTDIR={ROOT}", HERE / "porta.nsi"], env=env)
    return out


def build(version: str) -> list[Path]:
    if os.name != "nt":
        raise PackagingError("the Windows installer is built on Windows, or by the release workflow")
    program = cargo_build("x86_64-pc-windows-msvc")
    files = fresh_dir(ARTIFACTS / "windows")
    shutil.copy2(program, files / "Porta.exe")
    runtime = find_runtime()
    for name in RUNTIME:
        shutil.copy2(runtime / name, files / name)
    return [installer(version, files)]
