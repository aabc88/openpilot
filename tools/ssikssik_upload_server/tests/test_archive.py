import asyncio
import hashlib
import os
from dataclasses import replace

import pytest
from aiohttp import FormData, web
from aiohttp.test_utils import TestClient, TestServer

from ..server import ARCHIVE_FILES, ARCHIVE_OWNER, UPLOAD_SERVICE_KEY, create_app
from .test_server import CLIENT_IP, DEVICE, config, session

SEGMENT = "00000442--01234abcde--5"
NAME = "rlog.zst"
URL = f"/api/v1/upload/{DEVICE}/{SEGMENT}/{NAME}"
DATA = b"private route data"
HASH = hashlib.sha256(DATA).hexdigest()


OWNER = hashlib.sha256(f"TEST {DEVICE}".encode()).hexdigest()


@pytest.fixture(autouse=True)
def registration(tmp_path):
  path = tmp_path / "uploads" / ARCHIVE_OWNER
  path.parent.mkdir()
  path.write_text(OWNER + "\n")
  return path


def target(tmp_path):
  return tmp_path / "uploads" / "archive" / f"TEST {DEVICE}" / SEGMENT / NAME


def headers(token, data=DATA, *, check=False):
  values = {"Authorization": f"Bearer {token}", "X-Forwarded-For": CLIENT_IP, "X-File-Size": str(len(data)),
            "X-Archive-SHA256": hashlib.sha256(data).hexdigest()}
  if check:
    values["X-Archive-Check"] = "1"
  return values


def test_archive_session_and_retry_after_reopening_server(tmp_path):
  async def run():
    cfg = config(tmp_path)
    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      response = await client.post("/api/v1/session", headers={"X-Forwarded-For": CLIENT_IP},
                                   json={"purpose": "dashcam", "deviceId": DEVICE, "carName": "TEST"})
      body = await response.json()
      assert body["archiveVersion"] == 1
      token = body["token"]
      assert (await client.put(URL, headers=headers(token, check=True))).status == 404
      assert not (cfg.storage_root / "archive").exists()
      for name in ARCHIVE_FILES:
        response = await client.put(URL.replace(NAME, name), data=DATA, headers=headers(token))
        assert response.status == 200, await response.text()
        assert await response.json() == {"ok": True, "size": len(DATA), "sha256": HASH, "segment": SEGMENT, "filename": name}
        assert target(tmp_path).with_name(name).read_bytes() == DATA
      assert not (cfg.storage_root / "routes").exists()
      result = await client.post("/api/v1/complete", headers=headers(token),
                                 json={"deviceId": DEVICE, "results": [{"segment": SEGMENT, "ok": True}], "share": True})
      assert (await result.json())["shares"] == {}

    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      token = await session(client)
      check = headers(token, check=True)
      assert (await client.put(URL, headers=check)).status == 200
      path = target(tmp_path)
      path.write_bytes(b"x" * len(DATA))
      response = await client.put(URL, headers=check)
      assert response.status == 409
      assert hashlib.sha256(path.read_bytes()).hexdigest() not in await response.text()
      response = await client.put(URL, headers=headers(token), data=DATA)
      assert response.status == 409
      assert path.read_bytes() == b"x" * len(DATA)

  asyncio.run(run())


def test_conflicting_uploads_only_one_winner(tmp_path):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      a, b = await session(client), await session(client)
      other = b"different data"
      results = await asyncio.gather(client.put(URL, data=DATA, headers=headers(a)), client.put(URL, data=other, headers=headers(b, other)))
      assert sorted(r.status for r in results) == [200, 409]
      winner = DATA if results[0].status == 200 else other
      path = target(tmp_path)
      assert path.read_bytes() == winner
      identity = path.stat().st_ino
      assert (await client.put(URL, data=winner, headers=headers(a, winner))).status == 200
      assert path.stat().st_ino == identity
      assert list(path.parent.iterdir()) == [path]

  asyncio.run(run())


def test_invalid_metadata_and_no_cross_session_lookup(tmp_path):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      token = await session(client)
      h = headers(token, check=True)
      assert (await client.put(URL, data=DATA, headers=headers(token))).status == 200
      for url, values, status in (
        (URL.replace(DEVICE, "another-device"), h, 403),
        (URL, {**h, "X-Forwarded-For": "203.0.113.42"}, 403),
        (URL, headers(await session(client, purpose="tmux"), check=True), 403),
        (URL, headers(await session(client, metadata={"carName": "OTHER"}), check=True), 403),
        (URL, {k: v for k, v in h.items() if k != "X-Archive-SHA256"}, 400),
        (URL, {k: v for k, v in h.items() if k != "X-File-Size"}, 411),
        (URL, {**h, "X-File-Size": "1"}, 409),
        (URL, {**h, "X-File-Size": "0"}, 400),
        (URL, {**h, "X-Archive-SHA256": HASH.upper()}, 400),
        (URL, {**h, "X-Archive-SHA256": "b" * 64}, 409),
        (URL, {**h, "X-Archive-Check": "0"}, 400),
        (URL, [*h.items(), ("X-Archive-SHA256", HASH)], 400),
        (URL.replace(NAME, "qcamera.mp4"), h, 400),
        (URL.replace(NAME, "rlog.lock"), h, 400),
        (URL.replace(SEGMENT, "2026-12-16--15-00-00--0"), h, 400),
        (URL.replace(SEGMENT, SEGMENT.upper()), h, 400),
        (URL.replace(SEGMENT, SEGMENT[:-1] + "01"), h, 400),
      ):
        response = await client.put(url, headers=values)
        assert response.status == status
        assert HASH not in await response.text()
      assert (await client.put(URL, data=b"no body allowed", headers=h)).status == 400
      assert target(tmp_path).read_bytes() == DATA
      assert not (tmp_path / "uploads/routes").exists()

  asyncio.run(run())


def test_failed_uploads_do_not_publish_or_leak_reservations(tmp_path):
  async def run():
    app = create_app(config(tmp_path, quota=len(DATA)), start_cleanup=False)
    async with TestClient(TestServer(app)) as client:
      token = await session(client)
      for bad, status in ((DATA[:-1], 400), (DATA + b"x", 413), (b"x" * len(DATA), 409)):
        assert (await client.put(URL, data=bad, headers=headers(token))).status == status
        assert not list(target(tmp_path).parent.iterdir())
      assert (await client.put(URL, data=DATA, headers=headers(token))).status == 200
      quota = await client.put(URL, data=DATA, headers=headers(token))
      assert quota.status == 413 and quota.headers["X-Archive-Quota"] == "daily"
      assert (await client.put(URL, headers=headers(token, check=True))).status == 200
      service = app[UPLOAD_SERVICE_KEY]
      assert not service._active_by_device and service._active_global == 0
      with service._connect() as db:
        assert list(db.execute("SELECT * FROM receipts")) == []
        assert [tuple(r) for r in db.execute("SELECT committed_bytes, reserved_bytes FROM daily_usage")] == [(len(DATA), 0)] * 2

  asyncio.run(run())


def test_limit_guards(tmp_path, monkeypatch):
  async def run():
    cfg = replace(config(tmp_path), max_file_bytes=len(DATA), concurrent_per_device=1)
    app = create_app(cfg, start_cleanup=False)
    async with TestClient(TestServer(app)) as client:
      token = await session(client)
      service = app[UPLOAD_SERVICE_KEY]
      await service._enter_upload(DEVICE)
      assert (await client.put(URL, headers=headers(token, check=True))).status == 429
      await service._leave_upload(DEVICE)
      too_big = await client.put(URL, headers=headers(token, DATA + b"x"), data=DATA + b"x")
      assert too_big.status == 413 and "X-Archive-Quota" not in too_big.headers
      monkeypatch.setattr(service, "_has_disk_space", lambda size: False)
      assert (await client.put(URL, headers=headers(token), data=DATA)).status == 507
      assert not target(tmp_path).exists()

  asyncio.run(run())


@pytest.mark.parametrize("level", [0, 1, 2, 3])
def test_never_follow_links(tmp_path, level):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      path = target(tmp_path)
      outside = tmp_path / "outside"
      if level == 0:
        outside.write_bytes(DATA)
        link = path
      else:
        outside.mkdir()
        link = path.parents[level - 1]
      link.parent.mkdir(parents=True, exist_ok=True)
      link.symlink_to(outside)
      token = await session(client)
      for check in (False, True):
        result = await client.put(URL, headers=headers(token, check=check), data=None if check else DATA)
        assert result.status == 409
        assert HASH not in await result.text()
      assert link.is_symlink()
      assert (not list(outside.iterdir())) if level else (outside.read_bytes() == DATA)

  asyncio.run(run())


def test_normal_route_and_archive_never_share_a_target(tmp_path):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      token = await session(client)
      assert (await client.put(URL, data=DATA, headers=headers(token))).status == 200
      ordinary = {k: v for k, v in headers(token).items() if k != "X-Archive-SHA256"}
      routes = tmp_path / "uploads/routes"
      routes.symlink_to(tmp_path / "uploads/archive")
      assert (await client.put(URL, data=b"x" * len(DATA), headers=ordinary)).status == 400
      routes.unlink()
      assert (await client.put(URL, data=b"x" * len(DATA), headers=ordinary)).status == 200
      assert target(tmp_path).read_bytes() == DATA
      assert (routes / f"TEST {DEVICE}" / SEGMENT / NAME).read_bytes() == b"x" * len(DATA)

  asyncio.run(run())


def test_reopen_and_read_file_before_acknowledging(tmp_path, monkeypatch):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      token = await session(client)
      original = os.link

      def corrupt(*args, **kwargs):
        original(*args, **kwargs)
        target(tmp_path).write_bytes(b"X" * len(DATA))

      monkeypatch.setattr(os, "link", corrupt)
      response = await client.put(URL, headers=headers(token), data=DATA)
      assert response.status == 409
      assert HASH not in await response.text()

  asyncio.run(run())


def test_existing_hard_link_does_not_prove_private_storage(tmp_path):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      token = await session(client)
      outside = tmp_path / "outside"
      outside.write_bytes(DATA)
      path = target(tmp_path)
      path.parent.mkdir(parents=True)
      os.link(outside, path)
      response = await client.put(URL, headers=headers(token, check=True))
      assert response.status == 409
      assert HASH not in await response.text()
      assert outside.read_bytes() == DATA

  asyncio.run(run())


def test_storage_sync_failure_never_confirms_an_upload(tmp_path, monkeypatch):
  async def run():
    app = create_app(config(tmp_path), start_cleanup=False)
    async with TestClient(TestServer(app)) as client:
      token = await session(client)
      def fail_sync(_fd):
        raise OSError("sync unavailable")
      with monkeypatch.context() as patch:
        patch.setattr(os, "fsync", fail_sync)
        response = await client.put(URL, headers=headers(token), data=DATA)
        assert response.status == 500
        assert HASH not in await response.text()
        assert not list(target(tmp_path).parent.iterdir())
      assert (await client.put(URL, headers=headers(token), data=DATA)).status == 200

  asyncio.run(run())


async def issue(client, **metadata):
  response = await client.post("/api/v1/session", headers={"X-Forwarded-For": CLIENT_IP},
                               json={"deviceId": DEVICE, "purpose": "dashcam", "carName": "TEST", **metadata})
  assert response.status == 200
  return await response.json()


def test_only_registered_folder_gets_archive_access(tmp_path, registration):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      for metadata in ({"deviceId": "another-device"}, {"carName": "OTHER"}, {"purpose": "tmux"}, {"purpose": "test"}):
        assert "archiveVersion" not in await issue(client, **metadata)
      for suffix in ("", "\n", "\r\n"):
        registration.write_text(OWNER + suffix)
        assert (await issue(client))["archiveVersion"] == 1
      token = await session(client)
      registration.unlink()
      for check in (False, True):
        result = await client.put(URL, data=None if check else DATA, headers=headers(token, check=check))
        assert result.status == 403 and HASH not in await result.text()
      assert not (registration.parent / "archive").exists()
      unregistered = await issue(client)
      assert set(unregistered) == {"ok", "token", "expiresAt", "expiresIn", "dailyQuotaBytes", "maxFileBytes"}
      h = headers(unregistered["token"])
      assert (await client.put(URL, data=DATA, headers=h)).status == 403
      del h["X-Archive-SHA256"]
      assert (await client.put(URL, data=DATA, headers=h)).status == 200
      assert (registration.parent / "routes" / f"TEST {DEVICE}" / SEGMENT / NAME).read_bytes() == DATA

  asyncio.run(run())


def test_only_exact_regular_registration_is_accepted(tmp_path, registration):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      token = await session(client)
      for invalid in ("", OWNER.upper(), OWNER + "\n\n", OWNER + " ", "f" * 64):
        registration.write_text(invalid)
        assert "archiveVersion" not in await issue(client)
        assert (await client.put(URL, data=DATA, headers=headers(token))).status == 403
      registration.unlink()
      outside = tmp_path / "outside"
      outside.write_text(OWNER)
      for kind in ("symlink", "hardlink", "directory"):
        if kind == "symlink":
          registration.symlink_to(outside)
        elif kind == "hardlink":
          os.link(outside, registration)
        else:
          registration.mkdir()
        assert "archiveVersion" not in await issue(client)
        assert (await client.put(URL, headers=headers(token, check=True))).status == 403
        if kind == "directory":
          registration.rmdir()
        else:
          registration.unlink()

  asyncio.run(run())


def test_registration_is_not_an_upload_destination(tmp_path, registration):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      registration.unlink()
      token = await session(client, purpose="tmux", metadata={"branch": ARCHIVE_OWNER})
      result = await client.post("/api/v1/tmux/upload", data=OWNER, headers=headers(token))
      assert result.status == 400
      assert not registration.exists()
      path = registration.parent / "routes" / f"TEST {DEVICE}" / SEGMENT / NAME
      path.parent.mkdir(parents=True)
      path.symlink_to(registration)
      ordinary = headers(await session(client), OWNER.encode())
      del ordinary["X-Archive-SHA256"]
      assert (await client.put(URL, data=OWNER.encode(), headers=ordinary)).status == 400
      assert not registration.exists()

  asyncio.run(run())


def test_ip_daily_quota_header_is_distinct_from_file_limit(tmp_path):
  async def run():
    cfg = replace(config(tmp_path), daily_ip_quota=len(DATA) - 1)
    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      token = await session(client)
      result = await client.put(URL, headers=headers(token), data=DATA)
      assert result.status == 413 and result.headers["X-Archive-Quota"] == "daily"
      assert not target(tmp_path).exists()

  asyncio.run(run())


@pytest.mark.parametrize("branch", ["archive", "Archive", "routes"])
def test_reserved_tmux_branch_uses_diagnostic_namespace(tmp_path, registration, branch):
  async def run():
    app = create_app(config(tmp_path), start_cleanup=False)
    async with TestClient(TestServer(app)) as client:
      token = await session(client, purpose="tmux", metadata={"branch": branch})
      form = FormData()
      form.add_field("files[0]", b"diagnostic", filename="tmux.log", content_type="text/plain")
      response = await client.post("/api/v1/tmux/upload", data=form, headers=headers(token))
      assert response.status == 200
      assert not (registration.parent / branch).exists()
      assert registration.read_text() == OWNER + "\n"
      published = list((registration.parent / "tmux/branches" / branch / f"TEST {DEVICE}").glob("*.txt"))
      assert len(published) == 1 and published[0].read_bytes() == b"diagnostic"
      for name in ("archive", ARCHIVE_OWNER):
        with pytest.raises(web.HTTPBadRequest):
          app[UPLOAD_SERVICE_KEY]._path(name, "other")

  asyncio.run(run())


def test_share_cannot_follow_a_moved_public_tree(tmp_path, registration):
  async def run():
    async with TestClient(TestServer(create_app(config(tmp_path), start_cleanup=False))) as client:
      token = await session(client)
      h = headers(token)
      del h["X-Archive-SHA256"]
      assert (await client.put(URL, headers=h, data=DATA)).status == 200
      receipt = await client.post("/api/v1/complete", headers=h, json={"share": True, "results": [{"segment": SEGMENT, "ok": True}]})
      link = "/s/" + (await receipt.json())["shares"][SEGMENT] + "/" + NAME
      assert await (await client.get(link)).read() == DATA
      # Renaming the parent preserves the file's own inode and timestamps.
      routes, private = registration.parent / "routes", registration.parent / "archive"
      routes.rename(private)
      routes.symlink_to(private)
      assert (await client.get(link)).status == 404
      assert (await client.head(link)).status == 404
      assert (await client.put(URL, headers=h, data=DATA)).status == 400
      assert target(tmp_path).read_bytes() == DATA

  asyncio.run(run())
