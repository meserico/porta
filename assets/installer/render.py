"""Pre-renders installer artwork. Requires: pip install resvg-py pillow"""
import base64, io, os
import resvg_py
from PIL import Image
here = os.path.dirname(os.path.abspath(__file__))
def render(svg, w, h):
    return Image.open(io.BytesIO(bytes(resvg_py.svg_to_bytes(svg_string=svg, width=w, height=h)))).convert("RGBA")
bg = open(os.path.join(here, "dmg-background.svg")).read()
render(bg, 680, 490).save(os.path.join(here, "dmg-background.png"))
render(bg, 1360, 980).save(os.path.join(here, "dmg-background@2x.png"))
icon = base64.b64encode(open(os.path.join(here, "../icon/porta-256.png"), "rb").read()).decode()
side = open(os.path.join(here, "nsis-sidebar.svg")).read().replace("ICON", "data:image/png;base64," + icon)
render(side, 164, 314).convert("RGB").save(os.path.join(here, "nsis-sidebar.bmp"))
header = Image.new("RGB", (150, 57), (255, 255, 255))
header.paste(Image.open(os.path.join(here, "../icon/porta-48.png")), (96, 4), Image.open(os.path.join(here, "../icon/porta-48.png")))
header.save(os.path.join(here, "nsis-header.bmp"))
