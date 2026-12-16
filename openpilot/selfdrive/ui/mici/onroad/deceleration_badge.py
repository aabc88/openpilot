"""Display speed-target progress, never physical braking or actual speed compliance."""
import time
import pyray as rl

from openpilot.selfdrive.ssikssik.ssikssik_man_input import SSIKSSIK_MAN_TIMEOUT, get_ssikssik_man
from openpilot.selfdrive.ssikssik.deceleration_display import DecelerationState, deceleration_state
from openpilot.system.ui.lib.text_measure import measure_text_cached

_DEFAULT_GET_SSIKSSIK_MAN = get_ssikssik_man
_decel_cache = (None, None, None)  # (sm, key, result)


def _font_id(font):
  tex = getattr(font, "texture", None)
  if tex is None:
    return id(font)
  return (getattr(tex, "id", id(font)), getattr(font, "baseSize", 0), getattr(font, "glyphCount", 0), getattr(font, "glyphPadding", 0))


def selected_deceleration(sm, started_frame: int) -> DecelerationState | None:
  global _decel_cache
  valid = sm.valid
  alive = sm.alive
  recv_frame = sm.recv_frame
  cm_frame = recv_frame['carrotMan']
  lp_frame = recv_frame['longitudinalPlan']
  cs_frame = recv_frame['carState']
  ss_frame = recv_frame['selfdriveState']
  cc_frame = recv_frame['carControl']

  if not (
    valid['carState'] and alive['carState'] and cs_frame > 0 and cs_frame >= started_frame and
    valid['selfdriveState'] and alive['selfdriveState'] and ss_frame > 0 and ss_frame >= started_frame and
    valid['carrotMan'] and alive['carrotMan'] and cm_frame > 0 and cm_frame >= started_frame and
    valid['carControl'] and alive['carControl'] and cc_frame > 0 and cc_frame >= started_frame and
    valid['longitudinalPlan'] and alive['longitudinalPlan'] and lp_frame > 0 and lp_frame >= started_frame
  ):
    return None

  if get_ssikssik_man is _DEFAULT_GET_SSIKSSIK_MAN:
    if not sm.seen['carrotMan']:
      return None
    age = time.monotonic() - sm.recv_time['carrotMan']
    if not 0.0 <= age <= SSIKSSIK_MAN_TIMEOUT:
      return None
    # Real SubMaster stores immutable Cap'n Proto readers replaced only when recv_frame advances.
    if hasattr(sm, 'update_msgs'):
      key = (cm_frame, lp_frame, cs_frame, ss_frame, cc_frame, started_frame)
      cached_sm, cached_key, cached_result = _decel_cache
      if sm is cached_sm and key == cached_key:
        return cached_result
      ssikssik_man = sm['carrotMan']
      result = (deceleration_state(sm['carState'], sm['selfdriveState'], sm['carControl'], sm['longitudinalPlan'], ssikssik_man)
                if 0 < ssikssik_man.desiredSpeed <= 250 else None)
      _decel_cache = (sm, key, result)
      return result
    ssikssik_man = sm['carrotMan']
    if not 0 < ssikssik_man.desiredSpeed <= 250:
      return None
    return deceleration_state(sm['carState'], sm['selfdriveState'], sm['carControl'], sm['longitudinalPlan'], ssikssik_man)

  return deceleration_state(sm['carState'], sm['selfdriveState'], sm['carControl'], sm['longitudinalPlan'], get_ssikssik_man(sm))


class DecelerationBadge:
  WIDTH = 76
  HEIGHT = 26
  PERIOD = 1.0
  GREEN = (32, 216, 106, 255)
  ORANGE = (255, 149, 0, 255)
  WHITE = (255, 255, 255, 255)

  def __init__(self):
    self._green_color = rl.Color(*self.GREEN)
    self._orange_color = rl.Color(*self.ORANGE)
    self._white_color = rl.Color(*self.WHITE)
    self._text_color = rl.Color(8, 24, 14, 255)
    self._text_cache: dict[tuple, tuple[float, object]] = {}
    self._box_key = None
    self._box_rect = None
    self._pos_key = None
    self._text_pos = None
    self.reset()

  def reset(self):
    self._active_state = None
    self._active_since = 0.0

  def draw(self, rect: rl.Rectangle, font, state: DecelerationState | None, now: float):
    if state is None:
      self.reset()
      return
    label, phase, source = state
    active_state = (source, phase)
    if active_state != self._active_state or now < self._active_since:
      self._active_state = active_state
      self._active_since = now
    # Live curve geometry can alternate at entry/exit. Confirm green briefly;
    # invalid/overridden/disengaged inputs still clear it immediately.
    if phase == 'complete' and source in ('route', 'vturn') and now - self._active_since < 0.3:
      phase = 'decelerating'
    bg_color = self._green_color if phase == 'complete' else self._white_color
    if phase == 'decelerating' and (now - self._active_since) % self.PERIOD < 0.6:
      bg_color = self._orange_color
    box_key = (rect.x, rect.y, rect.height)
    if box_key != self._box_key:
      self._box_key = box_key
      self._box_rect = rl.Rectangle(rect.x + 136, rect.y + rect.height - 78, self.WIDTH, self.HEIGHT)
    box = self._box_rect
    rl.draw_rectangle_rounded(box, 0.3, 6, bg_color)

    font_key = _font_id(font)
    text_key = (label, font_key)
    cached = self._text_cache.get(text_key)
    if cached is None:
      size = 18
      measured = measure_text_cached(font, label, size)
      scale = min(1, (self.WIDTH - 16) / max(1, measured.x))
      if scale < 1:
        size *= scale
        measured = measure_text_cached(font, label, size)
      cached = (size, measured)
      if len(self._text_cache) >= 32:
        self._text_cache.clear()
      self._text_cache[text_key] = cached
    size, measured = cached

    pos_key = (box_key, text_key)
    if pos_key != self._pos_key:
      self._pos_key = pos_key
      self._text_pos = rl.Vector2(box.x + (box.width - measured.x) / 2, box.y + (box.height - measured.y) / 2)
    rl.draw_text_ex(font, label, self._text_pos, size, 0, self._text_color)
