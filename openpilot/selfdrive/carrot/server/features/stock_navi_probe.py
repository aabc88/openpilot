"""Read the owner's finished K8 rlogs for stock-navigation diagnostics."""
import asyncio
from contextlib import contextmanager
import os
from threading import Lock

import capnp
from aiohttp import web

from ..services.stock_navi_probe import probe_stock_navi


MAX_SEGMENTS = 4
MAX_SOURCE_BYTES = 80 * 1024 * 1024
_SCAN_LOCK = Lock()
_PARKED_MESSAGE = "차량을 안전하게 주차하고 시동을 끈 뒤 분석해 주세요."


class ProbeFailure(Exception):
  def __init__(self, status, message):
    super().__init__(message)
    self.status = status


def _require_offroad(params):
  if params is None:
    raise ProbeFailure(409, _PARKED_MESSAGE)
  try:
    offroad = params.get_bool("IsOffroad")
    onroad = params.get_bool("IsOnroad")
    engaged = params.get_bool("IsEngaged")
  except (OSError, RuntimeError, ValueError, KeyError) as exc:
    raise ProbeFailure(409, _PARKED_MESSAGE) from exc
  if not offroad or onroad or engaged:
    raise ProbeFailure(409, _PARKED_MESSAGE)


@contextmanager
def _claim_scan():
  if not _SCAN_LOCK.acquire(blocking=False):
    raise ProbeFailure(429, "다른 로그를 분석 중입니다. 잠시 뒤 다시 실행해 주세요.")
  try:
    yield
  finally:
    _SCAN_LOCK.release()


def _resolve_logs(route, start, count):
  from .dashcam.catalog import segment_is_complete, source_rlog
  from .dashcam.paths import segment_dir, segment_index
  from .dashcam.routes import find_dashcam_route, visible_dashcam_routes

  entry = find_dashcam_route(visible_dashcam_routes(), route)
  if entry is None:
    raise ProbeFailure(404, "선택한 주행 기록을 찾을 수 없습니다.")
  available = {segment_index(name): name for name in entry["segmentFolders"]}
  selected = list(range(start, start + count))
  paths = []
  for index in selected:
    segment = available.get(index)
    if segment is None or not segment_is_complete(segment):
      raise ProbeFailure(409, f"{index}번 구간의 원본 로그가 없거나 아직 기록 중입니다.")
    try:
      path, _ = source_rlog(segment_dir(segment))
      if os.path.islink(path) or os.path.getsize(path) > MAX_SOURCE_BYTES:
        raise ProbeFailure(422, f"{index}번 구간은 지원하지 않는 원본 로그입니다.")
    except (web.HTTPException, OSError) as exc:
      raise ProbeFailure(404, f"{index}번 구간의 원본 로그를 읽을 수 없습니다.") from exc
    paths.append(path)
  return selected, paths


def read_rlog_events(path):
  from .dashcam.report import _events

  return _events(path)


def _read_while_offroad(paths, params):
  for path in paths:
    _require_offroad(params)
    for index, event in enumerate(read_rlog_events(path)):
      if index % 512 == 0:
        _require_offroad(params)
      yield event
  _require_offroad(params)


def _run_probe(route, start, count, params):
  _require_offroad(params)
  with _claim_scan():
    selected, paths = _resolve_logs(route, start, count)
    try:
      result = probe_stock_navi(_read_while_offroad(paths, params))
    except (capnp.KjException, OSError, EOFError, ValueError) as exc:
      raise ProbeFailure(422, "원본 로그를 읽지 못했습니다. 다른 구간을 선택해 주세요.") from exc
  return {"ok": True, "route": route, "segments": selected, "result": result}


async def get_probe(request):
  route = request.query.get("route", "").strip()
  try:
    start = int(request.query.get("start", ""))
    count = int(request.query.get("count", "1"))
    if not route or len(route) > 64 or not 0 <= start <= 10000 or not 1 <= count <= MAX_SEGMENTS:
      raise ValueError
  except ValueError:
    return web.json_response({"ok": False, "error": "주행과 시작 구간을 선택해 주세요. 한 번에 1~4개 구간을 볼 수 있습니다."},
                             status=400)

  try:
    payload = await asyncio.to_thread(_run_probe, route, start, count, request.app.get("params"))
  except ProbeFailure as exc:
    return web.json_response({"ok": False, "error": str(exc)}, status=exc.status)
  return web.json_response(payload, headers={"Cache-Control": "no-store"})


def register(app):
  app.router.add_get("/api/stock-nav-probe", get_probe, allow_head=False)
