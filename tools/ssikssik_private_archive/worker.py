"""Owner-only offroad worker. The owner marker is never a shared setting."""
import argparse
import fcntl
import hashlib
import os
import re
import secrets
import stat
import sys
import time

import requests

from .client import ArchiveClient, ArchiveConflict, ArchiveError, ArchiveQuota
from .device import Device, _directory


class OwnerDevice(Device):
  @property
  def config(self):
    return self.data / "ssikssik-private-archive"

  def enrolled(self):
    with _directory(self.config) as directory:
      fd = os.open("owner.sha256", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
      try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
          raise ValueError("invalid owner file")
        marker = os.read(fd, 66).removesuffix(b"\n")
      finally:
        os.close(fd)
    identity = self.identity()
    if marker != identity.encode():
      raise ValueError("wrong owner")
    return identity

  def session(self, owner):
    if self.enrolled() != owner:
      raise ValueError("owner changed")
    return super().session(owner)

  def metadata(self):
    # Keep the same daily allowance as manual uploads. Separate the archive
    # namespace per hardware unit without sending its serial or local marker.
    params = self.data / "params/d"
    device_id = (params / "DongleId").read_text().strip()
    if device_id.lower() == "unregistereddevice" or not re.fullmatch(r"[A-Za-z0-9_-]{8,64}", device_id):
      raise ValueError("missing device registration")
    tag = hashlib.sha256(b"ssikssik-archive-v1:" + self.identity().encode()).hexdigest()[:24]
    return {"dongleId": device_id, "carName": "private-" + tag}


def registration_code(device):
  meta = device.metadata()
  return hashlib.sha256(f"{meta['carName']} {meta['dongleId']}".encode()).hexdigest()


def enable(device, http):
  owner = device.identity()
  initial = Device.session(device, owner)
  ArchiveClient(http, device.metadata())  # No marker if the NAS is still running the old server.
  if initial != Device.session(device, owner):
    raise ValueError("state changed during enrollment")
  device.config.mkdir(mode=0o700, exist_ok=True)
  with _directory(device.config) as folder:
    fcntl.flock(folder, fcntl.LOCK_EX)
    try:
      device.enrolled()
      return
    except FileNotFoundError:
      pass
    # Publish only a complete marker. A partial file would leave the ordinary
    # deleter enabled while the owner thinks retention has been activated.
    pending = "." + secrets.token_hex(16)
    fd = os.open(pending, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600, dir_fd=folder)
    try:
      with os.fdopen(fd, "wb") as output:
        output.write(owner.encode() + b"\n")
        output.flush()
        os.fsync(output.fileno())
      if initial != Device.session(device, owner):
        raise ValueError("state changed during enrollment")
      os.rename(pending, "owner.sha256", src_dir_fd=folder, dst_dir_fd=folder)
      os.fsync(folder)
    finally:
      try:
        os.unlink(pending, dir_fd=folder)
      except FileNotFoundError:
        pass
    device.enrolled()


def archive_segment(device, owner, session, segment, client):
  args = (owner, session, segment)
  snapshot = device.snapshot(*args)
  hashes = device.hashes(*args, snapshot)
  # After a disconnect, reuse only files that the NAS can still read back.
  for name, digest in hashes.items():
    size = snapshot[name][0]
    device._guard(owner, session)
    if not client.file(segment, name, size, digest):
      device._guard(owner, session)
      client.file(segment, name, size, digest, device.chunks(*args, snapshot, name))
  device._guard(owner, session)
  client.complete(segment, hashes)
  # A completion record cannot authorize deletion. Check every final NAS
  # path again, then rehash every source on the same offroad session.
  for name, digest in hashes.items():
    device._guard(owner, session)
    if not client.file(segment, name, snapshot[name][0], digest):
      raise ArchiveError("archive disappeared")
  device.remove(*args, snapshot, hashes)


def drain(device, http):
  owner = device.enrolled()
  session = device.session(owner)
  segments = device.listing(owner, session)
  if not segments:
    return 0
  client = ArchiveClient(http, device.metadata())
  done = 0
  conflicts = 0
  for segment in segments:
    device._guard(owner, session)
    try:
      archive_segment(device, owner, session, segment, client)
    except ArchiveConflict:
      # A conflicting immutable file must not starve later segments.
      conflicts += 1
      continue
    done += 1
  if conflicts and not done:
    raise ArchiveConflict("no remaining segment could be stored")
  return done


def main():
  parser = argparse.ArgumentParser()
  action = parser.add_mutually_exclusive_group()
  action.add_argument("--registration-code", action="store_true", help="NAS에 등록할 코드만 표시합니다.")
  action.add_argument("--enable", action="store_true", help="이 콤마만 자동 보관에 등록합니다.")
  action.add_argument("--once", action="store_true", help="종료된 구간을 한 차례 확인합니다.")
  args = parser.parse_args()
  device = OwnerDevice()
  if args.registration_code:
    print(registration_code(device))
    return
  with requests.Session() as http:
    http.trust_env = False
    if args.enable:
      enable(device, http)
      print("기기 등록과 NAS 검증 기능 확인을 마쳤습니다.")
      return
    device.enrolled()
    with (device.config / "worker.lock").open("a") as lock:
      fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
      backoff = 30
      while True:
        try:
          count = drain(device, http)
          if count:
            print(f"NAS 검증 후 주행 {count}개 구간 정리 완료", flush=True)
          backoff = 30
        except (ArchiveError, OSError, ValueError, RuntimeError) as exc:
          if args.once:
            raise
          # Never log device IDs, session tokens, URLs or server response text.
          if isinstance(exc, ArchiveQuota):
            backoff = 86400 - time.time_ns() // 1_000_000_000 % 86400 + 30
            print("하루 전송 한도를 소진해 다음 UTC 날짜에 재시도합니다.", flush=True)
          elif isinstance(exc, ValueError):
            backoff = 30
          else:
            print(f"보관 재시도 대기 중 ({type(exc).__name__})", flush=True)
            backoff = min(backoff * 2, 900)
        if args.once:
          return
        time.sleep(backoff)


if __name__ == "__main__":
  try:
    main()
  except (ArchiveError, OSError, ValueError, RuntimeError) as error:
    print(f"자동 보관을 시작할 수 없습니다 ({type(error).__name__}). 기기 등록, 정차 상태, NAS 버전을 확인하세요.", file=sys.stderr)
    sys.exit(1)
