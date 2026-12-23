"""Renders porta.svg to PNG/ICO/ICNS. Requires: pip install resvg-py pillow"""
import io, os, subprocess, sys, shutil
import resvg_py
from PIL import Image
here = os.path.dirname(os.path.abspath(__file__))
svg = open(os.path.join(here, "porta.svg")).read()
def png(size):
    return Image.open(io.BytesIO(bytes(resvg_py.svg_to_bytes(svg_string=svg, width=size, height=size)))).convert("RGBA")
for s in (16, 24, 32, 48, 64, 128, 256, 512, 1024):
    png(s).save(os.path.join(here, f"porta-{s}.png"))
png(256).save(os.path.join(here, "porta.ico"), sizes=[(16,16),(24,24),(32,32),(48,48),(64,64),(128,128),(256,256)])
if sys.platform == "darwin":
    iconset = os.path.join(here, "porta.iconset"); os.makedirs(iconset, exist_ok=True)
    for s in (16, 32, 128, 256, 512):
        png(s).save(os.path.join(iconset, f"icon_{s}x{s}.png")); png(s*2).save(os.path.join(iconset, f"icon_{s}x{s}@2x.png"))
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(here, "porta.icns")], check=True)
    shutil.rmtree(iconset)
