from types import SimpleNamespace

import pytest
from aiohttp import web
from aiohttp.test_utils import TestClient, TestServer

from openpilot.selfdrive.carrot.server.tests.test_assistant_settings_http import load_routes


@pytest.fixture
def feature():
  return load_routes("stock_navi_probe")


@pytest.mark.asyncio
async def test_probe_requires_offroad_and_valid_segment_range(feature, monkeypatch):
  state = {"IsOffroad": False, "IsOnroad": True, "IsEngaged": False}
  app = web.Application()
  app["params"] = SimpleNamespace(get_bool=state.__getitem__)
  feature.register(app)
  monkeypatch.setattr(feature, "_resolve_logs", lambda *_: ([8], ["local-rlog"]))
  monkeypatch.setattr(feature, "read_rlog_events", lambda _: iter((1, 2)))
  monkeypatch.setattr(feature, "probe_stock_navi", lambda events: {"eventCount": len(tuple(events))})
  endpoint = "/api/stock-nav-probe"
  async with TestClient(TestServer(app)) as client:
    assert (await client.get(endpoint + "?route=trip&start=8&count=5")).status == 400
    assert (await client.get(endpoint + "?route=trip&start=8")).status == 409
    state.update(IsOffroad=True, IsOnroad=False)
    response = await client.get(endpoint + "?route=trip&start=8")
    assert response.status == 200
    assert response.headers["Cache-Control"] == "no-store"
    assert await response.json() == {"ok": True, "route": "trip", "segments": [8], "result": {"eventCount": 2}}


def test_probe_interrupts_when_the_car_goes_onroad(feature, monkeypatch):
  state = {"IsOffroad": True, "IsOnroad": False, "IsEngaged": False}
  params = SimpleNamespace(get_bool=state.__getitem__)

  def events(_):
    yield 1
    state.update(IsOffroad=False, IsOnroad=True)
    yield from range(600)

  monkeypatch.setattr(feature, "read_rlog_events", events)
  monkeypatch.setattr(feature, "_resolve_logs", lambda *_: ([8], ["local-rlog"]))
  monkeypatch.setattr(feature, "probe_stock_navi", tuple)
  with pytest.raises(feature.ProbeFailure) as exc:
    feature._run_probe("trip", 8, 1, params)
  assert exc.value.status == 409
  with feature._claim_scan():
    with pytest.raises(feature.ProbeFailure) as exc:
      with feature._claim_scan():
        pytest.fail("a second scan acquired the active scan lock")
  assert exc.value.status == 429
