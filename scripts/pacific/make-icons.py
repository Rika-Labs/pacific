#!/usr/bin/env python3
"""Draw Pacific's icons: the white Kite mark on printed-paper blue. Needs pillow, numpy, cairosvg.

The mark is "D / Kite" from Paper (Rika Labs / Identity and Akter, Round 3, Still in flight).
"""
import io
import subprocess
from pathlib import Path

import cairosvg
import numpy as np
from PIL import Image, ImageCms, ImageFilter

ROOT = Path(__file__).resolve().parents[2]
MARK = "M4 54C25 48 37 25 44 3L49 48L10 95ZM53 48L94 6C92 25 77 47 53 48ZM53 54C78 54 94 71 96 96C75 90 58 77 53 54Z"
BLUE = (34, 95, 138)
NIGHT = (17, 52, 79)
CORNER = 185.4 / 824
SRGB = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()


def render(svg, size):
    png = cairosvg.svg2png(svg.encode(), output_width=size, output_height=size)
    return Image.open(io.BytesIO(png)).convert("RGBA")


def paper(colour, size=1024, seed=7):
    rng = np.random.default_rng(seed)

    def grain(blur, amount):
        noise = Image.fromarray((rng.random((size, size)) * 255).astype("uint8")).filter(ImageFilter.GaussianBlur(blur))
        a = np.asarray(noise).astype(float)
        return (a - a.mean()) / a.std() * amount

    tone = grain(0.7, 3.2) + grain(3, 1.8) + grain(40, 2.2)
    a = np.array(colour, float) + tone[..., None] * np.array([1, 1.05, 1.1])
    specks = Image.fromarray(((rng.random((size, size)) > 0.99985) * 255).astype("uint8")).filter(ImageFilter.GaussianBlur(1.3))
    s = (np.asarray(specks).astype(float) / 255 * 3.2).clip(0, 0.45)
    a += s[..., None] * (np.array([225, 225, 215]) - a)
    return Image.fromarray(a.clip(0, 255).astype("uint8")).convert("RGBA")


def mark_svg(fill, size=1024, part=0.6):
    at, scale = size * (1 - part) / 2, size * part / 100
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">'
        f'<path fill="{fill}" transform="translate({at:g} {at:g}) scale({scale:g})" d="{MARK}"/></svg>\n'
    )


def logo_svg(fill):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><path fill="{fill}" d="{MARK}"/></svg>\n'


def square(colour):
    icon = paper(colour)
    icon.alpha_composite(render(mark_svg("#fff"), 1024))
    return icon


def tile(icon, size, inner):
    mask = render(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><rect width="1" height="1" rx="{CORNER}"/></svg>', inner)
    face = icon.resize((inner, inner), Image.LANCZOS)
    face.putalpha(mask.getchannel("A"))
    out = Image.new("RGBA", (size, size))
    out.alpha_composite(face, ((size - inner) // 2,) * 2)
    return out


def shadowed(icon):
    face = tile(icon, 1024, 824)
    shade = Image.new("RGBA", (1024, 1024))
    dark = Image.new("RGBA", (1024, 1024), (0, 0, 0, 255))
    dark.putalpha(face.getchannel("A").point(lambda v: int(v * 0.35)))
    shade.alpha_composite(dark, (0, 12))
    shade = shade.filter(ImageFilter.GaussianBlur(14))
    shade.alpha_composite(face)
    return shade


def main():
    day, night = square(BLUE), square(NIGHT)
    mac = ROOT / "dist/macos"
    shadowed(day).save(mac / "icon-1024.png")
    paper(BLUE).convert("RGB").save(mac / "Pacific.icon/Assets/paper.png", icc_profile=SRGB)
    (mac / "Pacific.icon/Assets/mark.svg").write_text(mark_svg("#ffffff"))

    ios = ROOT / "apps/ios/Pacific/Assets.xcassets"
    day.convert("RGB").save(ios / "AppIcon.appiconset/AppIcon1024.png")
    night.convert("RGB").save(ios / "AppIcon.appiconset/AppIcon1024-dark.png")
    tinted = Image.new("RGBA", (1024, 1024), (0, 0, 0, 255))
    tinted.alpha_composite(render(mark_svg("#fff"), 1024))
    tinted.convert("RGB").save(ios / "AppIcon.appiconset/AppIcon1024-tinted.png")
    (ios / "pacific-logo.imageset/pacific-logo.svg").write_text(logo_svg("#000000"))

    ui = ROOT / "apps/zgx/ui/assets"
    (ui / "icons/ui/pacific-logo.svg").write_text(logo_svg("currentColor"))
    (ui / "icons/pacific-mark.svg").write_text(mark_svg("#141418"))
    (ROOT / "assets/icons/pacific-logo.svg").write_text(logo_svg("currentColor"))
    tile(day, 64, 60).save(ui / "favicons/pacific.png")
    day.resize((64, 64), Image.LANCZOS).save(ui / "favicons/ios.png")
    tile(day, 1024, 896).save(ROOT / "dist/pacific.png")
    subprocess.run(["python3", str(ROOT / "apps/zgx/tools/icon_svgs.py")], check=True)


if __name__ == "__main__":
    main()
