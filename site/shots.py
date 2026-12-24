#!/usr/bin/env python3
"""Render the screenshots of the website and the README from Porta's demo data (Linux, needs Xvfb and Pillow).

    cargo build -p porta && site/shots.py target/debug/porta
"""
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from PIL import Image

SITE = Path(__file__).resolve().parent
LANGS = {"en": "en-US", "de": "de-DE", "es": "es-ES", "fr": "fr-FR", "it": "it-IT"}
EDITOR = (600, 100, 1880, 1452)  # the dialog alone


def render(binary: str, lang: str, code: str, out: Path) -> None:
    with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR", "/var/tmp")) as tmp:
        env = {k: v for k, v in os.environ.items() if k != "WAYLAND_DISPLAY" and not k.startswith(("XDG_", "LC_"))}
        env |= {"HOME": tmp, "XDG_RUNTIME_DIR": tmp, "LANG": f"{code.replace('-', '_')}.UTF-8", "LANGUAGE": "", "SLINT_SCALE_FACTOR": "2",
                "PORTA_DEMO": "idle", "PORTA_SHOTS": tmp, "PORTA_SHOTS_LANGS": code}
        subprocess.run(["xvfb-run", "-a", "-s", "-screen 0 2800x1900x24", binary], env=env, check=True, timeout=120, stderr=subprocess.DEVNULL)
        for pam in sorted(Path(tmp).glob("*.pam")):
            data = pam.read_bytes()
            head, pixels = data.split(b"ENDHDR\n", 1)
            size = tuple(int(line.split()[1]) for line in head.splitlines()[1:3])
            image = Image.frombytes("RGBA", size, pixels).convert("RGB")
            view, theme = pam.stem.split("-")[0], pam.stem.split("-")[-1]
            if view == "browse" and theme == "light" and lang == "en":
                image.save(SITE.parent / "assets/screenshots/main.png", optimize=True)
            if view == "editor":
                image = image.crop(EDITOR)
            image.save(out / f"{view}-{lang}-{theme}.webp", quality=88, method=6)


if __name__ == "__main__":
    out = SITE / "img" / "shots"
    out.mkdir(parents=True, exist_ok=True)
    (SITE.parent / "assets/screenshots").mkdir(exist_ok=True)
    with ThreadPoolExecutor() as pool:
        list(pool.map(lambda item: render(os.path.abspath(sys.argv[1]), *item, out), LANGS.items()))
