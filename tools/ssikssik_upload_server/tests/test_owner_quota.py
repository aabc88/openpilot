import asyncio
import hashlib
import sqlite3
from dataclasses import replace

from aiohttp import FormData
from aiohttp.test_utils import TestClient, TestServer

from ..server import ARCHIVE_OWNER, GIB, UPLOAD_SERVICE_KEY, create_app
from .test_archive import DATA, URL, headers
from .test_server import CLIENT_IP, DEVICE, config


TAG = "private-0123456789abcdef01234567"
OWNER = hashlib.sha256(f"{TAG} {DEVICE}".encode()).hexdigest()
OTHER = "another-device"


async def issue(client, **metadata):
  response = await client.post("/api/v1/session", headers={"X-Forwarded-For": CLIENT_IP},
                               json={"deviceId": DEVICE, "purpose": "dashcam", "carName": "TEST", "archiveTag": TAG, **metadata})
  assert response.status == 200
  body = await response.json()
  assert TAG not in await response.text() and OWNER not in await response.text()
  return body


def auth(session):
  return {"Authorization": "Bearer " + session["token"], "X-Forwarded-For": CLIENT_IP}


async def upload(client, session, data=DATA, *, device=DEVICE, ip=CLIENT_IP):
  return await client.put(URL.replace(DEVICE, device), data=data,
                          headers={**auth(session), "X-File-Size": str(len(data)), "X-Forwarded-For": ip})


def test_registered_owner_only_can_pass_one_gib_for_logs(tmp_path):
  async def run():
    cfg = replace(config(tmp_path), daily_device_quota=GIB, daily_ip_quota=8 * GIB)
    app = create_app(cfg, start_cleanup=False)
    service = app[UPLOAD_SERVICE_KEY]
    (cfg.storage_root / ARCHIVE_OWNER).write_text(OWNER + "\r\n")
    # Model a full day without writing a GiB of data to the test server.
    with service._connect() as db:
      db.execute("INSERT INTO daily_usage VALUES (?, 'device', ?, ?, 0)", (service._usage_day(), DEVICE, GIB))
    async with TestClient(TestServer(app)) as client:
      assert (await (await client.get("/api/v1/health")).json())["dailyQuotaBytes"] == GIB
      manual = await issue(client)
      assert manual["dailyQuotaBytes"] is None and "archiveVersion" not in manual
      assert (await upload(client, manual)).status == 200
      assert (await client.put(URL, data=DATA, headers=headers(manual["token"]))).status == 403
      assert (await client.post("/api/v1/complete", json={"deviceId": DEVICE}, headers=auth(manual))).status == 200

      automatic = await issue(client, carName=TAG)
      assert automatic["archiveVersion"] == 1 and automatic["dailyQuotaBytes"] is None
      assert (await client.put(URL, data=DATA, headers=headers(automatic["token"]))).status == 200
      assert (await client.post("/api/v1/complete", json={"deviceId": DEVICE, "share": False}, headers=auth(automatic))).status == 200

      diag = await issue(client, purpose="tmux")
      form = FormData()
      form.add_field("files[0]", DATA, filename="tmux.log")
      assert (await client.post("/api/v1/tmux/upload", data=form, headers=auth(diag))).status == 200
      with service._connect() as db:
        usage = {row[0]: (row[1], row[2]) for row in db.execute("SELECT scope, committed_bytes, reserved_bytes FROM daily_usage")}
        assert usage["device"] == (GIB + usage["ip"][0], 0)
        assert usage["ip"][0] > 3 * len(DATA) and usage["ip"][1] == 0

      # Identity in the path or source IP alone never grants an exception.
      assert (await upload(client, manual, device=OTHER)).status == 403
      assert (await upload(client, manual, ip="203.0.113.72")).status == 403
      assert (await upload(client, await issue(client, deviceId=OTHER), device=OTHER)).status == 200
      assert (await upload(client, await issue(client, archiveTag=""))).status == 413

  asyncio.run(run())


def test_reject_spoofed_or_ambiguous_owner_metadata(tmp_path):
  async def run():
    cfg = config(tmp_path, quota=1)
    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      registration = cfg.storage_root / ARCHIVE_OWNER
      registration.write_text(OWNER)
      for tag in (None, "", "private-" + "0" * 24, TAG.upper(), TAG + " ", TAG + "\n", [TAG], True):
        ordinary = await issue(client, archiveTag=tag, carName=TAG)
        assert ordinary["dailyQuotaBytes"] == 1
        assert (await upload(client, ordinary)).status == 413
      for device in (OTHER, DEVICE.upper()):
        assert (await issue(client, deviceId=device))["dailyQuotaBytes"] == 1
      for field in ("dongleId", "dongle_id", "device_id"):
        assert (await issue(client, **{field: OTHER}))["dailyQuotaBytes"] == 1
      for device, tag in (("UnregisteredDevice", TAG), (DEVICE, "private-wrong")):
        registration.write_text(hashlib.sha256(f"{tag} {device}".encode()).hexdigest())
        assert (await issue(client, deviceId=device, archiveTag=tag))["dailyQuotaBytes"] == 1

  asyncio.run(run())


def test_quota_rechecks_registration_after_restarts_and_revocation(tmp_path):
  async def run():
    cfg = replace(config(tmp_path, quota=1), daily_ip_quota=1024)
    registration = cfg.storage_root / ARCHIVE_OWNER
    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      unregistered = await issue(client)
      registration.write_text(OWNER)
      owner = await issue(client)
    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      assert (await upload(client, unregistered)).status == 413
      assert (await upload(client, owner)).status == 200
      # Quota approval is bound to the issued token, not transferable between sessions.
      with sqlite3.connect(cfg.db_path) as db:
        binding, = db.execute("SELECT quota_binding FROM sessions WHERE quota_binding IS NOT NULL").fetchone()
        assert binding != OWNER.encode() and len(binding) == 32
        db.execute("UPDATE sessions SET quota_binding=? WHERE quota_binding IS NULL", (binding,))
      assert (await upload(client, unregistered)).status == 413
      registration.write_text("a" * 64)
      assert (await upload(client, owner)).status == 413
      registration.unlink()
      assert (await client.post("/api/v1/complete", headers=auth(owner), json={})).status == 413
      outside = tmp_path / "other"
      outside.write_text(OWNER)
      registration.symlink_to(outside)
      assert (await upload(client, owner)).status == 413
      assert (await issue(client))["dailyQuotaBytes"] == 1

  asyncio.run(run())


def test_owner_retains_ip_file_and_free_space_guards(tmp_path, monkeypatch):
  async def run():
    cfg = replace(config(tmp_path, quota=1), daily_ip_quota=len(DATA), max_file_bytes=len(DATA))
    app = create_app(cfg, start_cleanup=False)
    (cfg.storage_root / ARCHIVE_OWNER).write_text(OWNER)
    async with TestClient(TestServer(app)) as client:
      owner = await issue(client)
      with monkeypatch.context() as patch:
        patch.setattr(app[UPLOAD_SERVICE_KEY], "_has_disk_space", lambda *_: False)
        assert (await upload(client, owner)).status == 507
      too_big = await upload(client, owner, DATA + b"x")
      assert too_big.status == 413 and "X-Archive-Quota" not in too_big.headers
      assert (await upload(client, owner)).status == 200
      refused = await upload(client, owner, b"x")
      assert refused.status == 413 and refused.headers["X-Archive-Quota"] == "daily"

  asyncio.run(run())


def test_preexisting_sessions_remain_capped_after_db_upgrade(tmp_path):
  async def run():
    cfg = replace(config(tmp_path, quota=1), daily_ip_quota=1024)
    cfg.db_path.parent.mkdir()
    with sqlite3.connect(cfg.db_path) as db:
      db.execute("""CREATE TABLE sessions (token_hash TEXT PRIMARY KEY, device_id TEXT NOT NULL,
                 source_ip TEXT NOT NULL, purpose TEXT NOT NULL, car_name TEXT NOT NULL,
                 git_branch TEXT NOT NULL, tmux_reason TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL)""")
      db.execute("INSERT INTO sessions VALUES (?, ?, ?, 'dashcam', ?, 'test', 'tmux', 0, 9000000000)",
                 (hashlib.sha256(b"pre-upgrade").hexdigest(), DEVICE, CLIENT_IP, TAG))
    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      (cfg.storage_root / ARCHIVE_OWNER).write_text(OWNER)
      previous = {"token": "pre-upgrade"}
      assert (await upload(client, previous, b"x")).status == 200
      assert (await upload(client, previous, b"x")).status == 413
      assert (await upload(client, await issue(client))).status == 200

  asyncio.run(run())


def test_clip_share_uses_its_own_quota_even_if_a_tag_is_sent(tmp_path):
  async def run():
    cfg = replace(config(tmp_path, quota=1), daily_ip_quota=1024)
    async with TestClient(TestServer(create_app(cfg, start_cleanup=False))) as client:
      (cfg.storage_root / ARCHIVE_OWNER).write_text(OWNER)
      base = "/clip/api/v1/clips"
      spec = {"device": DEVICE, "archiveTag": TAG, "video": "ts", "sources": [{"first": 0, "last": 39, "total": 40}]}
      clip = await (await client.post(base, json=spec, headers={"X-Forwarded-For": CLIENT_IP})).json()
      response = await client.put(f"{base}/{clip['id']}/source/0", headers=auth(clip), data=DATA)
      assert response.status == 413 and response.headers["X-Archive-Quota"] == "daily"

  asyncio.run(run())
