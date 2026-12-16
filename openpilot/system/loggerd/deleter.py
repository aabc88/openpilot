#!/usr/bin/env python3
import errno
import os
import shutil
import threading
import time
from openpilot.system.hardware.hw import Paths
from openpilot.common.swaglog import cloudlog
from openpilot.system.loggerd.config import get_available_bytes, get_available_percent
from openpilot.system.loggerd.uploader import listdir_by_creation
from openpilot.system.loggerd.xattr_cache import _getxattr, cached_attribute_count
from openpilot.system.memory_trace import FullGCTrace

MIN_BYTES = 5 * 1024 * 1024 * 1024
MIN_PERCENT = 30
EMERGENCY_PERCENT = 8  # Leave margin above selfdrived's 7% no-entry threshold.
RECENT_SEGMENTS = 60
RETRY_PROTECTED = 5

DELETE_LAST = ['boot', 'crash']

PRESERVE_ATTR_NAME = 'user.preserve'
PRESERVE_ATTR_VALUE = b'1'
PRESERVE_COUNT = 5


def has_preserve_xattr(d: str) -> bool:
  # loggerd can add a bookmark after an earlier scan saw no attribute.
  try:
    return _getxattr(os.path.join(Paths.log_root(), d), PRESERVE_ATTR_NAME) == PRESERVE_ATTR_VALUE
  except OSError as e:
    if e.errno in (errno.ENOENT, errno.ENODATA, getattr(errno, "ENOATTR", errno.ENODATA)):
      return False
    raise


def get_preserved_segments(dirs_by_creation: list[str]) -> set[str]:
  # skip deleting most recent N preserved segments (and their prior segment)
  preserved = set()
  for n, d in enumerate(filter(has_preserve_xattr, reversed(dirs_by_creation))):
    if n == PRESERVE_COUNT:
      break
    date_str, _, seg_str = d.rpartition("--")

    # ignore non-segment directories
    if not date_str:
      continue
    try:
      seg_num = int(seg_str)
    except ValueError:
      continue

    # preserve segment and two prior
    for _seg_num in range(max(0, seg_num - 2), seg_num + 1):
      preserved.add(f"{date_str}--{_seg_num}")

  return preserved


def has_lock(path: str) -> bool:
  return any(name.endswith(".lock") for name in os.listdir(path))


def recent_start(dirs_by_creation: list[str]) -> int:
  # Protect the entire suffix, even if a lock disappears during this cycle.
  complete = 0
  for i in reversed(range(len(dirs_by_creation))):
    name = dirs_by_creation[i]
    route, _, number = name.rpartition("--")
    if not route or not number.isascii() or not number.isdecimal():
      continue
    try:
      if not has_lock(os.path.join(Paths.log_root(), name)):
        complete += 1
        if complete == RECENT_SEGMENTS:
          return i
    except OSError:
      continue
  return 0


def deletion_candidates(dirs: list[str], emergency: bool) -> list[str]:
  limit = len(dirs) if emergency else recent_start(dirs)
  if not limit:
    return []
  preserved = get_preserved_segments(dirs)
  if emergency:
    return sorted(dirs, key=lambda d: (d in DELETE_LAST, d in preserved))
  return [d for d in dirs[:limit] if d not in DELETE_LAST and d not in preserved]


def deleter_thread(exit_event: threading.Event, trace: FullGCTrace | None = None):
  while not exit_event.is_set():
    out_of_bytes = get_available_bytes(default=MIN_BYTES + 1) < MIN_BYTES
    percent = get_available_percent(default=MIN_PERCENT + 1)
    out_of_percent = percent < MIN_PERCENT
    emergency = out_of_bytes or percent < EMERGENCY_PERCENT

    now = time.monotonic()
    if trace is not None and trace.due(now):
      trace.report(now, xattr_entries=cached_attribute_count(), under_threshold=out_of_percent or out_of_bytes)
    if out_of_percent or out_of_bytes:
      dirs = listdir_by_creation(Paths.log_root())

      # remove the earliest directory we can
      wait = .1
      for delete_dir in deletion_candidates(dirs, emergency):
        delete_path = os.path.join(Paths.log_root(), delete_dir)

        try:
          if has_lock(delete_path):
            continue

          cloudlog.info(f"deleting {delete_path}")
          shutil.rmtree(delete_path)
          break
        except FileNotFoundError:
          continue
        except OSError:
          cloudlog.exception(f"issue deleting {delete_path}")
      else:
        if not emergency:
          wait = RETRY_PROTECTED
      exit_event.wait(wait)
    else:
      exit_event.wait(30)


def main():
  with FullGCTrace('deleter') as trace:
    deleter_thread(threading.Event(), trace)


if __name__ == "__main__":
  main()
