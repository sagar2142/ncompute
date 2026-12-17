"""Draw the installer's side picture from the app's icon (needs Pillow).

    python apps/desktop/src-tauri/nsis/images.py

Without it, and without the icons named in tauri.bundle.json, the installer and the uninstaller
show the pictures of NSIS, the program that builds them.
"""

from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

here = Path(__file__).parent
logo = Image.open(here.parent / "icons" / "icon.png").convert("RGBA")


# Left side of the first and last page. The top of the other pages shows the icon itself.
side = Image.new("RGB", (164, 314), "#12261e")
mark = logo.resize((72, 72), Image.LANCZOS)
side.paste(mark, (46, 96), mark)
font = ImageFont.truetype("C:/Windows/Fonts/seguisb.ttf", 19)
ImageDraw.Draw(side).text((82, 190), "Ncompute", font=font, fill="#ffffff", anchor="mm")
side.save(here / "sidebar.bmp")
