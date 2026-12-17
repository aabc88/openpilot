"""Generate the C4 and C3 bitmap fonts in a build directory, outside the checkout."""
import argparse
import importlib.util
from pathlib import Path

FONTS = Path(__file__).resolve().parents[2] / "openpilot/selfdrive/assets/fonts"
LEGACY_NAMES = ("Inter-Medium", "Inter-Regular", "Inter-Bold", "Inter-SemiBold", "unifont", "KaiGenGothicKR-Bold")
WANTED_NAMES = ("WantedSans-SemiBold", "WantedSans-KR-SemiBold")
NAMES = LEGACY_NAMES + WANTED_NAMES


def generate(destination):
  from fontTools.ttLib import TTFont
  import pyray as rl
  from PIL import Image, ImageDraw, ImageFont

  spec = importlib.util.spec_from_file_location("font_process", FONTS / "process.py")
  generator = importlib.util.module_from_spec(spec)
  spec.loader.exec_module(generator)
  destination.mkdir(parents=True, exist_ok=True)
  base, international = generator._char_sets()
  extended = set(international) | set(range(0x3400, 0x4DC0)) | set(range(0x4E00, 0xA000))
  sources = {name: FONTS / (name + (".otf" if name == "unifont" else ".ttf")) for name in LEGACY_NAMES}
  maps = {}
  for name, path in sources.items():
    with TTFont(path) as font:
      maps[name] = set(font.getBestCmap())
  emoji = ImageFont.truetype(str(FONTS / "NotoColorEmoji.ttf"), 109)
  for name in LEGACY_NAMES:
    points = sorted(cp for cp in (extended if name in ("unifont", "KaiGenGothicKR-Bold") else base)
                    if cp >= 32 and cp != 0xfe0f)
    size, padding = {"unifont": (16, 1), "KaiGenGothicKR-Bold": (32, 1)}.get(name, (200, 6))
    # Merge by Unicode value before packing. The stock fonts omit several UI
    # symbols and Thai letters, and raylib drops missing glyphs during loading.
    owned = []
    bitmaps = []
    available = {}
    try:
      for family in dict.fromkeys((name, "unifont", "KaiGenGothicKR-Bold")):
        requested = [cp for cp in points if cp not in available and cp in maps[family]]
        if not requested:
          continue
        data = sources[family].read_bytes()
        count = rl.ffi.new("int *", len(requested))
        glyphs = rl.rl.LoadFontData(rl.ffi.new("unsigned char[]", data), len(data), size,
                                   rl.ffi.new("int[]", requested), len(requested), rl.FontType.FONT_DEFAULT, count)
        if not glyphs or not count[0]:
          raise ValueError(f"no glyphs loaded for {family}")
        owned.append((glyphs, count[0]))
        for i in range(count[0]):
          available[glyphs[i].value] = glyphs[i]
      # Render the two bitmap-only weather/warning symbols as tintable masks.
      for cp in sorted((set(points) - available.keys()) & set(map(ord, "🔥🌧"))):
        icon = Image.new("RGBA", emoji.getmask(chr(cp), mode="RGBA").size)
        ImageDraw.Draw(icon).text((0, 0), chr(cp), font=emoji, embedded_color=True)
        mask = icon.getchannel("A").resize((size, size), Image.Resampling.LANCZOS)
        if not mask.getbbox():
          raise ValueError(f"empty symbol {cp}")
        bitmaps.append(rl.ffi.new("unsigned char[]", mask.tobytes()))
        available[cp] = rl.ffi.new("GlyphInfo *", [cp, 0, 0, size, [bitmaps[-1], size, size, 1, 1]])[0]
      missing = set(points) - available.keys()
      if missing:
        raise ValueError(f"missing glyphs in {name}: {sorted(missing)}")
      glyphs = rl.ffi.new("GlyphInfo[]", [available[cp] for cp in sorted(available)])
      rects = rl.ffi.new("Rectangle **")
      image = rl.rl.GenImageFontAtlas(glyphs, rects, len(available), size, padding, 0)
      try:
        if not image.data or not rects[0] or max(image.width, image.height) > 8192:
          raise ValueError("empty or oversized font atlas")
        entries, height, baseline = generator._glyph_metrics(glyphs, rects[0], len(available))
        print(name, len(entries), image.width, image.height, "unsupported", len(missing))
        if any(e["x"] + e["width"] > image.width or e["y"] + e["height"] > image.height
               or (0xAC00 <= e["id"] < 0xD7A4 and not e["width"] * e["height"]) for e in entries):
          raise ValueError(f"incomplete atlas for {name}")
        if not rl.export_image(image, str(destination / f"{name}.png")):
          raise ValueError(f"failed to export {name}")
        generator._write_bmfont(destination / f"{name}.fnt", size, name, f"{name}.png", height, baseline,
                                (image.width, image.height), entries)
      finally:
        rl.unload_image(image)
        rl.rl.MemFree(rects[0])
    finally:
      for glyphs, count in owned:
        rl.unload_font_data(glyphs, count)

  wanted_spec = importlib.util.spec_from_file_location("font_process_wanted", FONTS / "process_wanted.py")
  wanted = importlib.util.module_from_spec(wanted_spec)
  wanted_spec.loader.exec_module(wanted)
  wanted.generate(destination)


if __name__ == "__main__":
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("destination", type=Path)
  generate(parser.parse_args().destination)
