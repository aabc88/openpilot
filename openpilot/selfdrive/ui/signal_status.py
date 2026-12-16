"""Display the planner's actual signal suspension, not a separate UI road guess."""
import pyray as rl
from openpilot.selfdrive.ssikssik.signal_display import signal_display_status, display_requested

_PALETTE = ((160, 165, 170, 255), (255, 75, 75, 255), (60, 255, 120, 255), (255, 185, 40, 255))
_ACTION_DOT = {1: _PALETTE[1], 2: _PALETTE[3], 3: _PALETTE[2]}


def _plan_live(sm):
  try:
    return bool(sm.valid['longitudinalPlan'] and sm.alive['longitudinalPlan'])
  except (AttributeError, KeyError, TypeError):
    return False


def signal_display_visible(sm, *, _status=None):
  if not display_requested():
    return False
  if _plan_live(sm):
    return True
  return (_status if _status is not None else signal_display_status())[2]


def signal_assist_status(sm, *, _status=None):
  try:
    color = (_status if _status is not None else signal_display_status())[0]
    if not sm.valid['longitudinalPlan'] or not sm.alive['longitudinalPlan'] or signal_detection_paused(sm):
      return color, 0
    plan = sm['longitudinalPlan']
    action = int(getattr(plan, 'signalAssistAction', 0))
    return (color if color in (1, 2, 3) else 0, action if action in (1, 2, 3) else 0)
  except (AttributeError, KeyError, TypeError, ValueError):
    return 0, 0


def draw_signal_assist(sm, cx, cy, radius):
  """Outer ring = fresh evidence; centre dot = actual planner intervention.

  A grey ring/red dot explicitly shows a retained veto without fresh color.
  Mixed evidence is amber, never a green departure indication.
  """
  if not display_requested():
    return False
  status = signal_display_status()
  color, action = signal_assist_status(sm, _status=status)
  if not (color or action or _plan_live(sm) or status[2]):
    return False
  cx, cy = int(cx), int(cy)
  ring = _PALETTE[color]
  if status[1]:
    ring = tuple(int(v * .55) for v in ring[:3]) + (255,)
  ring_color = rl.Color(*ring)
  for offset in (-3, -2, -1):
    rl.draw_circle_lines(cx, cy, radius + offset, ring_color)
  if action:
    dot = _ACTION_DOT[action]
    rl.draw_circle(cx, cy, radius * .32, rl.Color(20, 25, 30, 255))
    rl.draw_circle(cx, cy, radius * .23, rl.Color(*dot))
  return True


def signal_detection_paused(sm):
  try:
    return bool(sm.valid['longitudinalPlan'] and sm.alive['longitudinalPlan']
                and getattr(sm['longitudinalPlan'], 'signalDetectionSuspended', False))
  except (AttributeError, KeyError, TypeError):
    return False


def draw_signal_pause(cx, cy, radius):
  cx, cy = int(cx), int(cy)
  rl.draw_circle(cx, cy, radius, rl.Color(75, 80, 85, 245))
  rl.draw_circle_lines(cx, cy, radius, rl.Color(215, 220, 225, 255))
  for side in (-1, 1):
    x = cx + side * radius * .27
    rl.draw_line_ex(rl.Vector2(x, cy - radius * .45), rl.Vector2(x, cy + radius * .45),
                    max(3., radius * .18), rl.Color(235, 235, 235, 255))
