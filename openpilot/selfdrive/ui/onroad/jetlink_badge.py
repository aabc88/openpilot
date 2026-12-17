import pyray as rl

BADGE_SCALE = 1.0

JETLINK_COLORS = {
  'joining': rl.Color(255, 255, 0, 230),
  'ready': rl.Color(255, 255, 255, 210),
  'running': rl.Color(0, 255, 0, 230),
  'retrying': rl.Color(255, 165, 0, 230),
  'unavailable': rl.Color(255, 0, 0, 230),
}


def draw_jetlink_badge(wordmark: rl.Texture, color: rl.Color, right: float, bottom: float, opacity: float = 1.) -> rl.Rectangle:
  # 4x Wanted Sans Bold on 246 x 87 canvases for jetSON, vNAVI and NAVI.
  wordmark_scale = 0.25 * BADGE_SCALE
  scale = 0.85 * BADGE_SCALE
  pad_x, pad_y = 10 * scale, 5 * scale
  width = wordmark.width * wordmark_scale + 2 * pad_x
  height = wordmark.height * wordmark_scale + 2 * pad_y
  bounds = rl.Rectangle(right - width, bottom - height, width, height)
  if opacity < 1.:
    color = rl.Color(color.r, color.g, color.b, round(color.a * opacity))
  rl.draw_rectangle_rounded(bounds, 0.35, 8, rl.Color(0, 0, 0, round(150 * opacity)))
  rl.draw_rectangle_rounded_lines_ex(bounds, 0.35, 8, 2 * scale, color)
  rl.draw_texture_ex(wordmark, rl.Vector2(bounds.x + pad_x, bounds.y + pad_y), 0, wordmark_scale, color)
  return bounds
