"""Regenerates every Limedrop icon.

Usage (from the repo root):  python branding/build_icons.py      (needs Pillow)

The logo is drawn here with Pillow using the same geometry as branding/logo.svg
(a 1024x1024 design grid), supersampled 4x for smooth edges, then scaled down.
No browser is needed. Writes:
  - src-tauri/icons/  (desktop app window/taskbar/installer icons, .png + .ico)
  - extension/icons/  (browser extension toolbar icons)
  - ui/logo.png       (small copy for the desktop UI)

Keep this file and logo.svg in sync when changing the design.
"""

from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
TAURI_ICONS = ROOT / "src-tauri" / "icons"
EXT_ICONS = ROOT / "extension" / "icons"
UI_DIR = ROOT / "ui"

SS = 4  # supersampling factor
GRID = 1024
CANVAS = GRID * SS

BG_TOP = (0x1C, 0x1C, 0x1C)
BG_BOTTOM = (0x07, 0x07, 0x07)
LIME_TOP = (0xD4, 0xFF, 0x8A)
LIME_BOTTOM = (0x9F, 0xE0, 0x3A)
LIME_FLAT = (0xB8, 0xF3, 0x5B)


def s(v: float) -> int:
    return round(v * SS)


def vertical_gradient(top, bottom, y0: float, y1: float) -> Image.Image:
    """Full-canvas RGB image whose colour runs from `top` at y0 to `bottom` at y1."""
    column = Image.new("RGB", (1, CANVAS))
    px = column.load()
    for y in range(CANVAS):
        t = min(1.0, max(0.0, (y / SS - y0) / (y1 - y0)))
        px[0, y] = tuple(round(a + (b - a) * t) for a, b in zip(top, bottom))
    return column.resize((CANVAS, CANVAS))


def stroke(mask: ImageDraw.ImageDraw, points, width: float, value: int = 255) -> None:
    """Polyline with round caps and round joins (like stroke-linecap/linejoin=round)."""
    pts = [(s(x), s(y)) for x, y in points]
    w = s(width)
    mask.line(pts, fill=value, width=w)
    r = w / 2
    for x, y in pts:
        mask.ellipse((x - r, y - r, x + r, y + r), fill=value)


def rounded_mask(inset: float, radius: float) -> Image.Image:
    m = Image.new("L", (CANVAS, CANVAS), 0)
    ImageDraw.Draw(m).rounded_rectangle(
        (s(inset), s(inset), CANVAS - s(inset) - 1, CANVAS - s(inset) - 1), radius=s(radius), fill=255
    )
    return m


def draw_full() -> Image.Image:
    """Detailed mark (48 px and up): side streams merging into the arrow."""
    img = Image.new("RGBA", (CANVAS, CANVAS), (0, 0, 0, 0))

    tile = rounded_mask(32, 232)
    img.paste(vertical_gradient(BG_TOP, BG_BOTTOM, 32, 992), (0, 0), tile)

    # Subtle light rim along the tile edge.
    rim = ImageChops.subtract(tile, rounded_mask(36, 228))
    rim_color = Image.new("RGBA", (CANVAS, CANVAS), (255, 255, 255, 0))
    rim_color.putalpha(rim.point(lambda v: v * 30 // 255))
    img.alpha_composite(rim_color)

    main = Image.new("L", (CANVAS, CANVAS), 0)
    d = ImageDraw.Draw(main)
    stroke(d, [(512, 200), (512, 640)], 96)
    stroke(d, [(322, 470), (512, 660), (702, 470)], 96)
    stroke(d, [(300, 812), (724, 812)], 88)

    side = Image.new("L", (CANVAS, CANVAS), 0)
    d = ImageDraw.Draw(side)
    stroke(d, [(340, 230), (340, 360)], 72, 128)  # 50% opacity
    stroke(d, [(684, 230), (684, 360)], 72, 128)

    mark_alpha = ImageChops.lighter(main, side)
    lime = vertical_gradient(LIME_TOP, LIME_BOTTOM, 200, 860).convert("RGBA")
    lime.putalpha(mark_alpha)
    img.alpha_composite(lime)
    return img


def draw_small() -> Image.Image:
    """Bold, simplified mark for 16-32 px where thin details turn to mush."""
    img = Image.new("RGBA", (CANVAS, CANVAS), (0, 0, 0, 0))
    img.paste(vertical_gradient(BG_TOP, BG_BOTTOM, 0, 1024), (0, 0), rounded_mask(0, 220))

    mark = Image.new("L", (CANVAS, CANVAS), 0)
    d = ImageDraw.Draw(mark)
    stroke(d, [(512, 170), (512, 600)], 150)
    stroke(d, [(280, 400), (512, 632), (744, 400)], 150)
    stroke(d, [(260, 840), (764, 840)], 150)

    lime = Image.new("RGBA", (CANVAS, CANVAS), LIME_FLAT + (0,))
    lime.putalpha(mark)
    img.alpha_composite(lime)
    return img


def main() -> None:
    big = draw_full()
    small = draw_small()

    def pick(size: int) -> Image.Image:
        return (small if size < 48 else big).resize((size, size), Image.LANCZOS)

    TAURI_ICONS.mkdir(parents=True, exist_ok=True)
    pick(32).save(TAURI_ICONS / "32x32.png")
    pick(128).save(TAURI_ICONS / "128x128.png")
    pick(256).save(TAURI_ICONS / "128x128@2x.png")
    pick(512).save(TAURI_ICONS / "icon.png")

    ico_sizes = [16, 24, 32, 48, 64, 128, 256]
    frames = [pick(n) for n in ico_sizes]
    frames[-1].save(
        TAURI_ICONS / "icon.ico",
        format="ICO",
        sizes=[(n, n) for n in ico_sizes],
        append_images=frames[:-1],
    )

    EXT_ICONS.mkdir(parents=True, exist_ok=True)
    for n in (16, 32, 48, 128):
        pick(n).save(EXT_ICONS / f"icon{n}.png")

    pick(128).save(UI_DIR / "logo.png")
    print("Icons written to", TAURI_ICONS, "and", EXT_ICONS)


if __name__ == "__main__":
    main()
