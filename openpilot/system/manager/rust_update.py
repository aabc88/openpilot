"""Schedule one low-priority Rust build per checkout, only while parked."""
import os
from pathlib import Path
import signal
import subprocess
import sys


class RustUpdate:
  def __init__(self, repo: Path):
    self.repo = repo
    self.job: subprocess.Popen | None = None
    self.target: str | None = None
    self.done: str | None = None
    self.since = 0.
    self.retry = 0.

  def stop(self):
    if self.job is not None and self.job.poll() is None:
      try:
        os.killpg(self.job.pid, signal.SIGKILL)
      except ProcessLookupError:
        pass
      try:
        self.job.wait(timeout=2)
      except subprocess.TimeoutExpired:
        pass
    self.job = None

  def update(self, sm, head: str | None, now: float):
    if not os.getenv("SSIKSSIK_RUST") or (self.job is None and self.done == head == self.target and head is not None):
      return
    now_ns = int(now * 1_000_000_000)
    parked = (head and all(sm.valid[k] and 0 <= now_ns - sm.logMonoTime[k] < 2_000_000_000 for k in ("deviceState", "pandaStates"))
              and not sm["deviceState"].started and str(sm["deviceState"].thermalStatus) == "green"
              and len(sm["pandaStates"]) > 0 and all(not (p.ignitionLine or p.ignitionCan or p.controlsAllowed)
                                                    and str(p.pandaType) != "unknown" for p in sm["pandaStates"]))
    if self.job is not None and (result := self.job.poll()) is not None:
      self.job = None
      if result == 0:
        self.done = self.target
      else:
        self.retry = now + (30 if result == 75 else 1800)
    if not parked or head != self.target:
      self.stop()
      if head and self.target and head != self.target:
        self.retry = 0.
      self.target = head if parked else None
      self.since = now
      return
    if self.job is not None or head == self.done or now < max(self.retry, self.since + 10):
      return
    try:
      self.job = subprocess.Popen([sys.executable, "-B", "-m", "rust.tools.ssikssik_update", "prepare", head],
                                  cwd=self.repo, stdin=subprocess.DEVNULL, start_new_session=True)
      # A new prepare may discard the previous pending tree before it is
      # interrupted. Recheck that checkout if it is selected again.
      self.done = None
    except OSError as e:
      print(f"Rust update deferred: {e}", flush=True)
      self.retry = now + 60
