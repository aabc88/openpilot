"""Wayon DM artwork for NewUi; freshness guards affect presentation only."""
import math
import time

from openpilot.selfdrive.ui.dm_preview import PREVIEW_MAX_AGE, sample_fresh
from openpilot.selfdrive.ui.mici.onroad.driver_state import AlertSize, DriverStateRenderer
from openpilot.selfdrive.ui.ui_state import ui_state


class WayonDriverPreview(DriverStateRenderer):
  def __init__(self):
    super().__init__()
    self.set_enabled(False)
    self._closed = False
    self._started_frame = ui_state.started_frame
    self._model_frame = None
    self._model_progress = 0.0
    self._last_draw = 0.0
    self._is_reset = True

  def _reset_pose(self):
    self._is_active = self._phone_detected = self._looking_center = False
    self._phone_icon_filter.x = self._looking_center_filter.x = 0.0
    for f in (self._pitch_filter, self._yaw_filter, self._rotation_filter):
      f.x, f.initialized = 0.0, False

  def reset(self):
    self._reset_pose()
    self._fade_filter.x = 0.0
    self._color_fade_filter.x = 1.0
    self._model_frame = None
    self._model_progress = self._last_draw = 0.0
    self.set_should_draw(False)
    self._is_reset = True

  def close(self):
    self._closed = True
    self.reset()

  def draw_onroad(self, parent, alert_visible: bool) -> bool:
    sm = ui_state.sm
    if self._started_frame != ui_state.started_frame:
      if not self._is_reset or self._should_draw or self._fade_filter.x != 0.0:
        self.reset()
      self._started_frame = ui_state.started_frame
    visible = (not self._closed and ui_state.started and
               (sm['selfdriveState'].enabled or ui_state.always_on_dm) and not alert_visible and
               sm['selfdriveState'].alertSize == AlertSize.none and not sm['driverMonitoringState'].dm2Disabled)
    if not visible:
      if not self._is_reset or self._should_draw or self._fade_filter.x != 0.0:
        self.reset()
      return False
    now = time.monotonic()
    if now - self._last_draw >= PREVIEW_MAX_AGE:
      self._reset_pose()
    self._last_draw = now
    self._is_reset = False
    self.set_should_draw(True)
    px, py = parent.x + 16, parent.y + 10
    if self._rect.x != px or self._rect.y != py:
      self.set_position(px, py)
    self.render()
    return True

  def _update_state(self):
    now, sm = time.monotonic(), ui_state.sm
    valid = sm.valid
    alive = sm.alive
    recv_frame = sm.recv_frame
    log_mono = sm.logMonoTime
    started_frame = ui_state.started_frame
    fresh = (
      valid['driverMonitoringState'] and alive['driverMonitoringState'] and
      recv_frame['driverMonitoringState'] > started_frame and
      sample_fresh(now, log_mono['driverMonitoringState'] / 1e9) and
      valid['driverStateV2'] and alive['driverStateV2'] and
      recv_frame['driverStateV2'] > started_frame and
      sample_fresh(now, log_mono['driverStateV2'] / 1e9)
    )
    model = sm['driverStateV2']
    if fresh and model.frameId != self._model_frame:
      self._model_frame, self._model_progress = model.frameId, now
    fresh = fresh and now - self._model_progress < PREVIEW_MAX_AGE
    dm = sm['driverMonitoringState']
    vision = dm.visionPolicyState
    pose = vision.pose
    if (not fresh or dm.cameraUnavailable or not vision.faceDetected or
        not (math.isfinite(pose.pitch) and math.isfinite(pose.yaw))):
      # No stale green cone, phone or retained pose after data/face loss.
      self._reset_pose()
      self._fade_filter.update(0.35)
      return
    super()._update_state()
    self._awareness_unfull |= bool(vision.isDistracted or dm.lockout or dm.alwaysOnLockout)
