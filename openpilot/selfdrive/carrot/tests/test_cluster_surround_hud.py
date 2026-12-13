"""Display-only checks for screen 8. Use the normal route parser without opening a window."""
from dataclasses import replace
from pathlib import Path
import sys
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "cluster"))

import cluster_surround_hud as hud
from cluster_config import DARK_CLUSTER_THEME, LIGHT_CLUSTER_THEME
from cluster_live import standby_state
from cluster_models import DetectedVehicle, ModelPathPoint
import cluster_scene as scene
from cluster_stock_guidance import StockTurn, stock_turn
from cluster_renderer import ClusterUiRenderer
from cluster_route_replay import RouteLogParser, blend_frames, frame_to_state


def test_assistance_tracks_valid_controls_in_timestamp_order():
  parser = RouteLogParser(recompute_cutins=False)
  cs = SimpleNamespace(canValid=True)
  steering = SimpleNamespace(latActive=True, longActive=False)
  both = SimpleNamespace(latActive=True, longActive=True)
  parser._update_car_control(steering, 1.)
  parser._update_car_control(both, 1.1)
  assert parser._frame_from_car_state(cs, .99).assist_activity is None
  a = parser._frame_from_car_state(cs, 1.07)
  b = parser._frame_from_car_state(cs, 1.12)
  assert frame_to_state(a).assist_activity == (True, False)
  assert frame_to_state(b).assist_activity == (True, True)
  assert blend_frames(a, b, .95).assist_activity == (True, False)
  assert blend_frames(a, b, 1.).assist_activity == (True, True)
  assert parser._frame_from_car_state(cs, 1.12, car_state_valid=False).assist_activity is None
  assert parser._frame_from_car_state(cs, 1.12, display_time=1.5).assist_activity is None
  assert parser._frame_from_car_state(cs, 1.41).assist_activity is None
  parser._update_car_control(steering, 1.13, valid=False)
  assert parser._frame_from_car_state(cs, 1.14).assist_activity is None
  parser._update_car_control(both, 1.15)
  assert parser._frame_from_car_state(SimpleNamespace(canValid=False), 1.16).assist_activity is None


@pytest.fixture
def readouts(monkeypatch):
  monkeypatch.setattr(hud, "rl", MagicMock())

  def render(state, theme=DARK_CLUSTER_THEME, metric=True):
    renderer = ClusterUiRenderer(language="ko", screen_mode=8, is_metric=metric)
    labels = {}
    bars = []
    renderer._draw_text = lambda text, x, y, *_args, **_kwargs: labels.update({text: (x, y)})
    renderer._measure_text = lambda *_: (50., 30.)
    renderer._rounded_rect = lambda _x, _y, w, h, _r, fill: bars.append(fill) if (w, h) == (29, 12) else None
    renderer._draw_clean_slowdown_badge = MagicMock(return_value=260.)
    renderer._draw_clean_safety_chip = MagicMock()
    hud.draw_surround_hud(renderer, state, theme, (False, False))
    renderer._draw_clean_safety_chip.assert_called_once_with(state, theme, 260.)
    return labels, bars
  return render


@pytest.mark.parametrize("activity", (None, (True, False), (False, True), (True, True), (False, False)))
def test_cruise_setting_does_not_imply_activity(readouts, activity):
  state = replace(standby_state(), cruise_kph=95, cruise_display_state="engaged", lfa_active=True,
                  assist_activity=activity, ev_mode_active=True, ev_mode_valid=False, gear_text="6")
  labels, _ = readouts(state)
  assert "D6" in labels and "EV" not in labels and "95" in labels
  assert ("조향" in labels) == bool(activity and activity[0])
  assert ("가감속" in labels) == bool(activity and activity[1])


@pytest.mark.parametrize("metric", (True, False))
def test_day_and_night_show_the_same_primary_lead_and_gap(readouts, metric):
  state = replace(standby_state(), cruise_kph=90, cruise_display_state="engaged", cruise_gap=2,
                  ev_mode_active=True, ev_mode_valid=True, right_blindspot=True,
                  detected_vehicles=(DetectedVehicle("RF", 5., 3.), DetectedVehicle("L1", 32., 0., primary=True)))
  light, bars = readouts(state, LIGHT_CLUSTER_THEME, metric)
  dark, _ = readouts(state, DARK_CLUSTER_THEME, metric)
  assert light == dark
  assert {"앞차 거리", "차간 단계", "EV", "우측 사각지대"}.issubset(light)
  assert ({"32", "m"} if metric else {"105", "ft"}).issubset(light)
  assert len(bars) == 4 and bars[0] == bars[1] != bars[2] == bars[3]
  inactive = replace(state, cruise_display_state="off", blindspot_data_valid=False, detected_vehicles=state.detected_vehicles[:1])
  labels, bars = readouts(inactive, metric=metric)
  assert not {"차간 단계", "우측 사각지대", "m", "ft"}.intersection(labels)
  assert not bars


def test_stock_turn_source_and_freshness():
  cs = SimpleNamespace(canValid=True, vehicleNaviTurnSource=2, vehicleNaviTurnInfo=2,
                       vehicleNaviTurnDistance=22., vehicleNaviCurveRouteActive=True, vehicleNaviCurveRouteState=1)

  def parse(valid=True, age=.03, **changes):
    sample = SimpleNamespace(**(vars(cs) | changes))
    return stock_turn(sample, valid=valid, age=age, path_fresh=True)

  assert parse() == StockTurn(2, 22., path_fresh=True)
  for distance in (0., -1., float("inf"), float("nan"), None):
    assert parse(vehicleNaviTurnDistance=distance) is None
  assert parse(age=-.1) is None and parse(age=.31) is None and parse(valid=False) is None
  assert parse(canTimeout=True) is None and parse(canValid=False) is None
  assert parse(vehicleNaviCurveRouteActive=False) is None and parse(vehicleNaviCurveRouteState=2) is None
  assert parse(vehicleNaviTurnSource=0, vehicleNaviJunctionLane=4) is None
  assert parse(vehicleNaviTurnSource=3) is None and parse(vehicleNaviTurnInfo=4) is None
  assert parse(vehicleNaviTurnSource=3, vehicleNaviTurnInfo=4).info == 4
  assert parse(vehicleNaviTurnSource=1, vehicleNaviCurveRouteActive=False).info == 2
  parser = RouteLogParser(recompute_cutins=False)
  assert frame_to_state(parser._frame_from_car_state(cs, 1.)).stock_turn == StockTurn(2, 22.)
  assert parser._frame_from_car_state(cs, 1., display_time=1.4).stock_turn is None


def test_stock_card_without_a_matching_bend_still_shows_direction(readouts, monkeypatch):
  monkeypatch.setattr(hud, "_draw_stock_arrow", MagicMock())
  state = replace(standby_state(), stock_turn=StockTurn(2, 22.))
  labels, _ = readouts(state)
  assert {"22", "m", "우회전"}.issubset(labels)
  assert "우회전" not in readouts(replace(state, external_nav_active=True))[0]
  assert "우회전" not in readouts(replace(state, stock_turn=None))[0]


@pytest.mark.parametrize("sign,info", ((1, 2), (-1, 1)))
def test_ground_markings_only_follow_visible_matching_model_path(sign, info):
  turn = StockTurn(info, 22., path_fresh=True)
  points = tuple(ModelPathPoint(x, sign * .025 * x * x) for x in range(19))
  state = replace(standby_state(), stock_turn=turn, model_path=points, lanes=(), lane_change_phase="idle")
  path = scene.surround_path_strips(state, 3.6, (), LIGHT_CLUSTER_THEME)
  assert hud.stock_route_markings(state, path, False)
  assert not hud.stock_route_markings(state, (), False)
  for other in (None, replace(turn, info=3-info), replace(turn, distance_m=46.), replace(turn, path_fresh=False)):
    assert not hud.stock_route_markings(replace(state, stock_turn=other), path, True)
  for change in (dict(external_nav_active=True), dict(lane_change_phase="starting"),
                 dict(left_signal=sign > 0, right_signal=sign < 0), dict(model_path=()),
                 dict(model_path=tuple(ModelPathPoint(x, 0.) for x in range(19))),
                 dict(right_road_edge_points=points) if sign == 1 else dict(left_road_edge_points=points)):
    assert not hud.stock_route_markings(replace(state, **change), path, False)
