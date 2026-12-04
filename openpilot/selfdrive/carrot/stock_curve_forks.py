"""Limit an advertised K8 curve to the road before the next known split."""

from collections import deque
from math import isfinite

from openpilot.selfdrive.carrot.server.services.stock_navi_probe import (
  COPY_WINDOW_NS, PAIR_DISTANCE_M, PAIR_MAX_NS, STUB, _Frame, _find_primary, _valid_frame,
)
from openpilot.selfdrive.carrot.stock_navi_shadow import MAX_CANDIDATE_DISTANCE_M, PASSED_TOLERANCE_M


class StockCurveForks:
  def __init__(self):
    self._primaries = deque()
    self._last = None
    self._forks = []

  def update(self, ns, distance, data):
    """Consume a bus-0 0x4BF with the odometer value at its reception."""
    if ns < 0 or len(data) != 8 or not isfinite(distance):
      return
    frame = _Frame(ns, STUB, int.from_bytes(data, 'little'))
    if not _valid_frame(frame) or frame.offset > MAX_CANDIDATE_DISTANCE_M:
      return
    if self._last is not None and ns < self._last.ns:
      return
    previous, self._last = self._last, frame
    if previous is not None and frame.bits == previous.bits and ns - previous.ns <= COPY_WINDOW_NS:
      return

    anchor = distance + frame.offset
    while self._primaries and ns - self._primaries[0][0] > PAIR_MAX_NS:
      self._primaries.popleft()
    if frame.marker == 169:
      self._primaries.append((ns, anchor, anchor))
      return

    # The primary and its separately broadcast alternative belong to the same
    # split only when their reception timing and distance anchors both agree.
    pair = _find_primary(self._primaries, ns, anchor)
    if pair is None:
      return
    lo, hi = sorted((anchor, pair[1]))
    first_seen = ns
    retained = []
    for old_lo, old_hi, seen in self._forks:
      if old_hi < distance - MAX_CANDIDATE_DISTANCE_M:
        continue
      if old_lo <= hi + PAIR_DISTANCE_M and lo <= old_hi + PAIR_DISTANCE_M:
        lo, hi, first_seen = min(lo, old_lo), max(hi, old_hi), min(first_seen, seen)
      else:
        retained.append((old_lo, old_hi, seen))
    retained.append((lo, hi, first_seen))
    self._forks = retained

  def limit_end(self, now_ns, parent_distance, start, end):
    """Return the usable end, or None if that parent cannot establish the curve.

    parent_distance is the odometer at reception of the confirming path-8 row.
    Driving past a split cannot revive a row that was received before it.
    """
    for lo, hi, seen in self._forks:
      if seen <= now_ns and parent_distance <= hi + PASSED_TOLERANCE_M:
        end = min(end, lo - PASSED_TOLERANCE_M)
    return end if start < end else None

  def crossed(self, previous, distance, entered):
    """Detect an unresolved split as the car passes its far edge."""
    return any(previous <= hi + PASSED_TOLERANCE_M < distance
               and (entered is None or not lo - PAIR_DISTANCE_M <= entered <= hi + PAIR_DISTANCE_M)
               for lo, hi, _ in self._forks)

  def nearest_within(self, distance, tolerance):
    candidates = ((lo + hi) / 2 for lo, hi, _ in self._forks)
    anchor = min(candidates, key=lambda m: abs(distance - m), default=None)
    return anchor if anchor is not None and abs(distance - anchor) <= tolerance else None
