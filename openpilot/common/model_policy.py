"""Narrow ABI for the optional C4 model selector and float32 decoder.

Files, locks, park status and the Jetlink transport remain with their owners.
Only load the reviewed build. A missing package leaves the Python path intact.
"""
import ctypes as ct
from functools import cache, lru_cache
import hashlib
import os
from pathlib import Path

LIBRARY = Path(__file__).resolve().parents[2] / 'rust/bin/model-policy/libssikssik_policy.so'
SHA256 = 'e94fa5e5030e12d4e30dd74a2e9d65cc7c93c8ace218cc0b79c4684135cf1ad8'


@cache
def library():
  if os.getenv('SSIKSSIK_RUST') != 'estimators' or not LIBRARY.is_file() or LIBRARY.is_symlink():
    return None
  from openpilot.selfdrive.ssikssik.bluetooth.support import c4_variant
  if c4_variant() != '20.8-ssikssik-bt2':
    return None
  try:
    with LIBRARY.open('rb') as source:
      if hashlib.file_digest(source, 'sha256').hexdigest() != SHA256:
        return None
      # Load the inode we verified even if the package is being replaced.
      lib = ct.CDLL(f'/proc/self/fd/{source.fileno()}')
    lib.ssikssik_model_abi.restype = ct.c_uint32
    if lib.ssikssik_model_abi() != 1:
      return None
    lib.ssikssik_choice.argtypes = [ct.c_char_p] * 4
    lib.ssikssik_choice.restype = ct.c_ssize_t
    lib.ssikssik_drive.argtypes = [ct.c_int32, ct.c_bool, ct.c_bool]
    lib.ssikssik_drive.restype = ct.c_uint32
    lib.ssikssik_new_boot.argtypes = [ct.c_char_p, ct.c_char_p]
    lib.ssikssik_new_boot.restype = ct.c_bool
    lib.ssikssik_schedule.argtypes = [ct.c_bool] * 4
    lib.ssikssik_schedule.restype = ct.c_bool
    lib.ssikssik_decode.argtypes = [ct.c_void_p, ct.c_size_t, ct.c_size_t, ct.c_size_t, ct.c_bool]
    lib.ssikssik_decode.restype = ct.c_bool
    return lib
  except (AttributeError, OSError, ValueError):
    return None


def _encode(key):
  if not isinstance(key, str) or '\x00' in key or '\n' in key:
    return None
  return key.encode('utf-8', 'surrogatepass')


@lru_cache(maxsize=8)
def _catalog(keys):
  return b'\n'.join(_encode(k) or b'' for k in keys)


def pick(value, options, default=None, boot=None):
  key = value.get('selected')
  if (lib := library()) is not None:
    keys = tuple(options)
    index = lib.ssikssik_choice(_encode(key), _catalog(keys), _encode(value.get('boot')), _encode(boot))
    return keys[index] if 0 <= index < len(keys) else default
  valid = (boot is None or value.get('boot') == boot) and isinstance(key, str) and key in options
  return key if valid else default


def jetlink_sha(slot, known, additions, default=None):
  sha = slot.get('sha256') if isinstance(slot, dict) else None
  # Downloaded additions are indexed dynamically and only consulted on a miss.
  value = {'selected': sha}
  if not isinstance(sha, str):
    return default
  return pick(value, known) or pick(value, additions(), default)


def may_schedule(known, params, usb_key):
  usb = bool(known and params.get_bool(usb_key))
  offroad = bool(usb and params.get_bool('IsOffroad'))
  onroad = bool(usb and not offroad and params.get_bool('IsOnroad'))
  if (lib := library()) is not None:
    return lib.ssikssik_schedule(known, usb, offroad, onroad)
  return known and usb and (offroad or onroad)


def drive_step(previous, started, parked):
  if (lib := library()) is not None:
    return lib.ssikssik_drive(-1 if previous is None else int(previous is True), started, parked)
  if started and previous is True and not parked:
    return 0
  return 2 if started and previous is None and not parked else 1


def new_boot(origin, boot):
  if (lib := library()) is not None and isinstance(origin, str):
    return lib.ssikssik_new_boot(_encode(origin), _encode(boot))
  return bool(origin) and origin != boot and 'desktop' not in (origin, boot)
