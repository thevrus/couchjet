"""Draws the Android TV launcher banner (320x180, res/drawable-xhdpi/banner.png).

Usage: python3 tools/banner/gen.py
The COUCHJET wordmark in Tanker (the site's logo font) on the app icon's curtain backdrop.
"""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[2]
BACKDROP = ROOT / "apps/apple/AppIcon.icon/Assets/Background.png"
FONT = ROOT / "site/src/assets/fonts/Tanker-Regular.woff"
OUT = ROOT / "apps/android/app/src/main/res/drawable-xhdpi/banner.png"
W, H, K = 320, 180, 4  # drawn at 4x, then scaled down
TEXT = "COUCHJET"
TRACKING = 0.02  # em, the site's --tracking-logo

size = 58 * K
font = ImageFont.truetype(str(FONT), size)

bg = Image.open(BACKDROP).convert("RGB")
side = bg.size[0]
bg = bg.crop((0, (side - side * 9 // 16) // 2, side, (side + side * 9 // 16) // 2)).resize((W * K, H * K), Image.LANCZOS)
d = ImageDraw.Draw(bg)

# Letters are placed one by one so the tracking matches the site's wordmark.
track = TRACKING * size
advances = [font.getlength(c) for c in TEXT]
width = sum(advances) + track * (len(TEXT) - 1)
_, top, _, bottom = d.textbbox((0, 0), TEXT, font=font)
x = (W * K - width) / 2
y = (H * K - (top + bottom)) / 2
for c, advance in zip(TEXT, advances):
    d.text((x, y), c, font=font, fill="white")
    x += advance + track

bg.resize((W, H), Image.LANCZOS).save(OUT, optimize=True)
print(OUT)
