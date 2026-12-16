"""Persistent B1 link indicator on the C3 and C4 home and driving screens."""
import json
import os
from pathlib import Path
import time

ENROLLED = Path('/data/carrot/b1-monitor.json')
STATUS = Path('/dev/shm/carrot-b1-link.json')
LABELS = {
  'updating': ('S3 · 업데이트', (96, 218, 243)),
  'offline': ('S3 · 연결 대기', (170, 178, 188)),
  'auth': ('S3 · 인증 중', (255, 197, 89)),
  'missing': ('S3 · CAN 대기', (202, 147, 255)),
  'ready': ('S3 · CAN 연결', (96, 232, 162)),
  'waiting': ('S3 · CAN 연결', (96, 232, 162)),
  'sending': ('S3 · 송신', (96, 218, 243)),
  'driver_override': ('S3 · 레버 우선', (255, 197, 89)),
  'error': ('S3 · CAN 오류', (252, 128, 110)),
}

try:
  import pyray as rl
  _BG_COLOR = rl.Color(10, 18, 25, 220)
  _LABEL_COLORS = {k: rl.Color(*rgb, 255) for k, (_, rgb) in LABELS.items()}
except Exception:
  rl = None
  _BG_COLOR = None
  _LABEL_COLORS = {}

_FontWeight = None
_gui_app = None


def _ensure_ui():
  global rl, _FontWeight, _gui_app, _BG_COLOR, _LABEL_COLORS
  if rl is None:
    import pyray as _rl
    rl = _rl
    _BG_COLOR = rl.Color(10, 18, 25, 220)
    _LABEL_COLORS = {k: rl.Color(*rgb, 255) for k, (_, rgb) in LABELS.items()}
  if _gui_app is None:
    from openpilot.system.ui.lib.application import FontWeight, gui_app
    _FontWeight = FontWeight
    _gui_app = gui_app


def status(now, enrolled=ENROLLED, path=STATUS):
  if not enrolled.is_file():
    return None
  try:
    with path.open('rb') as stream:
      record = json.loads(stream.read(256))
    if 0 <= now - record['time'] < 2 and record['state'] in LABELS:
      return record['state']
  except (OSError, KeyError, ValueError, TypeError):
    pass
  return 'offline'


_UNENROLLED_BACKOFF = 3.0
_POLL_INTERVAL = 0.35
_next = 0.
_state = None
_status_sig = None
_status_record = None


def _read_status_cached(now, enrolled, path):
  global _status_sig, _status_record
  if not enrolled.is_file():
    _status_sig = _status_record = None
    return None
  try:
    st = os.stat(path)
    sig = (st.st_mtime_ns, st.st_size, st.st_ino)
    if sig == _status_sig and _status_record is not None:
      record = _status_record
    else:
      with path.open('rb') as stream:
        record = json.loads(stream.read(256))
      _status_sig = sig
      _status_record = record
    if 0 <= now - record['time'] < 2 and record['state'] in LABELS:
      return record['state']
  except (OSError, KeyError, ValueError, TypeError):
    _status_sig = _status_record = None
  return 'offline'


def current_status():
  global _next, _state
  now = time.monotonic()
  if now >= _next:
    _state = _read_status_cached(now, ENROLLED, STATUS)
    _next = now + (_UNENROLLED_BACKOFF if _state is None else _POLL_INTERVAL)
  return _state


def draw(rect, *, top=None, right_margin=None):
  state = current_status()
  if state is None:
    return
  if _gui_app is None:
    _ensure_ui()
  label, _ = LABELS[state]
  size = 24 if rect.width >= 1200 else 16
  width = size * 8
  x, y = rect.x + rect.width * .72 - width / 2, rect.y + size * .55
  if top is not None:
    y = rect.y + top
  if right_margin is not None:
    x = rect.x + rect.width - right_margin - width
  rl.draw_rectangle_rounded(rl.Rectangle(x, y, width, size * 1.55), .7, 8, _BG_COLOR)
  rl.draw_poly(rl.Vector2(x + size * .62, y + size * .77), 8, size * .19, 0.0, _LABEL_COLORS[state])
  rl.draw_text_ex(_gui_app.font(_FontWeight.DISPLAY), label, rl.Vector2(x + size * 1.05, y + size * .24), size, 0, rl.WHITE)
