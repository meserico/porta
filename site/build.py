#!/usr/bin/env python3
"""Build the website: one page per language, English at the root and the others in <lang>/.

    site/build.py [output folder, site/_site by default]
"""
import html
import json
import re
import shutil
import sys
from pathlib import Path

SITE = Path(__file__).resolve().parent
REPO = SITE.parent
URL = "https://meserico.github.io/porta/"
LANGS = ["en", "de", "es", "fr", "it"]
DOORS = {
    "servers": [("FTP", "FTP", "#4f8cff"), ("FTPS", "FTPS", "#2e6be6"), ("SSH", "SFTP", "#16b39a"), ("DAV", "WebDAV", "#f59e0b"), ("SMB", "SMB", "#8b5cf6")],
    "storage": [("S3", "Amazon S3", "#ff9900"), ("GCS", "Google Cloud", "#4285f4"), ("AZ", "Azure Blob", "#0078d4")],
    "drives": [("GD", "Google Drive", "#0f9d58"), ("OD", "OneDrive", "#0364b8"), ("DB", "Dropbox", "#0061ff"), ("NC", "Nextcloud", "#0082c9"), ("OC", "ownCloud", "#4a6a9c")],
}
SHOTS = {"browse": (2480, 1560), "transfers": (2480, 1560), "editor": (1280, 1352)}


def path(lang: str) -> str:
    return "" if lang == "en" else f"{lang}/"


def doors(text: dict) -> str:
    out, n = "", 0
    for group, items in DOORS.items():
        out += f'<div class="group" style="--n:{len(items)}"><h2>{text["doors_" + group]}</h2><ul>'
        for badge, name, color in items:
            out += f'<li style="--c:{color};--i:{n}"><span class="door" aria-hidden="true"><span class="room"><b>{badge}</b></span><span class="leaf"></span></span>{name}</li>'
            n += 1
        out += "</ul></div>"
    return out


def shot(view: str, lang: str, root: str, alt: str) -> str:
    w, h = SHOTS[view]
    images = "".join(
        f'<img class="{theme}" src="{root}img/shots/{view}-{lang}-{theme}.webp" alt="{alt}" width="{w}" height="{h}" loading="lazy" decoding="async">'
        for theme in ("light", "dark"))
    return f'<figure class="shot {view}">{images}</figure>'


def languages() -> str:
    metas = [json.loads(f.read_text("utf-8"))["_meta"] for f in (REPO / "crates/porta-core/languages").glob("*.json")]
    metas.sort(key=lambda m: m["englishName"])
    return " ".join(f'<span lang="{m["code"]}"{" dir=rtl" if m["rtl"] else ""}>{html.escape(m["nativeName"])}</span>' for m in metas)


def build(out: Path) -> None:
    texts = {lang: json.loads((SITE / f"i18n/{lang}.json").read_text("utf-8")) for lang in LANGS}
    for lang, text in texts.items():
        if text.keys() != texts["en"].keys():
            raise SystemExit(f"i18n/{lang}.json: different keys {sorted(text.keys() ^ texts['en'].keys())}")
    if out.exists():
        shutil.rmtree(out)
    for folder in ("css", "fonts", "img"):
        shutil.copytree(SITE / folder, out / folder)
    (out / "js").mkdir()
    shutil.copy(SITE / "js/site.js", out / "js")
    shutil.copy(REPO / "assets/screenshots/main.png", out / "img/og.png")
    template = (SITE / "template.html").read_text("utf-8")
    head = (SITE / "js/head.js").read_text("utf-8").strip()
    alternate = "\n".join(f'<link rel="alternate" hreflang="{code}" href="{URL}{path(lang)}">' for code, lang in [*zip(LANGS, LANGS), ("x-default", "en")])
    for lang, text in texts.items():
        root = "../" if path(lang) else ""
        values = {key: html.escape(value) for key, value in text.items()} | {
            "lang": lang, "root": root, "base": URL, "url": URL + path(lang), "hreflang": alternate,
            "head_js": head.replace("{{lang}}", lang), "doors": doors(text), "languages": languages(),
            "lang_links": "".join(f'<li><a href="{root or "./"}{path(l)}" hreflang="{l}" lang="{l}"{" aria-current=page" if l == lang else ""}>{texts[l]["lang_name"]}</a></li>' for l in LANGS),
            **{f"shot_{view}": shot(view, lang, root, html.escape(text[f"alt_{view}"])) for view in SHOTS},
        }
        page = re.sub(r"\{\{(\w+)\}\}", lambda m: values[m[1]], template)
        target = out / path(lang)
        target.mkdir(exist_ok=True)
        (target / "index.html").write_text(page, "utf-8")
    print(f"{len(LANGS)} pages in {out}")


if __name__ == "__main__":
    build(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else SITE / "_site")
