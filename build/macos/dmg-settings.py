# dmgbuild settings for the Porta installer window. Values come from make_dmg.py via -D.
import os

app = defines["app"]
license_file = defines["license_file"]
format = "ULFO"
filesystem = "HFS+"
files = [app, license_file]
symlinks = {"Applications": "/Applications"}
icon = defines["volume_icon"]
badge_icon = None
background = defines["background"]
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
# Larger than the artwork's content: since macOS 26, Finder's tab bar takes ~70 pt of the window and
# its frame a few points of width, and a tighter window shows scroll bars. The background fills it all.
window_rect = ((200, 120), (680, 490))
default_view = "icon-view"
arrange_by = None
icon_size = 112
text_size = 13
icon_locations = {
    os.path.basename(app): (170, 225),
    "Applications": (510, 225),
    os.path.basename(license_file): (570, 70),
}
