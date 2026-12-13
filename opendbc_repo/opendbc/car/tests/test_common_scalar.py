import itertools
import struct

import numpy as np
import pytest

from opendbc.car.common.scalar import clip_float, clip_scalar, interp_float
from opendbc.car.hyundai import carcontroller


def same(a, b):
  return type(a) is type(b) and struct.pack('d', a) == struct.pack('d', b)


def test_clip_scalar_matches_numpy_for_float_int_and_numpy_inputs():
  edges = [-np.inf, -3., -0., 0., 2., np.inf, np.nan, -3, 0, 2, np.float64(1.5), np.float32(0.1), np.int64(4)]
  rng = np.random.default_rng(7)
  values = itertools.chain(itertools.product(edges, repeat=3), rng.normal(size=(5000, 3)) * 10,
                           rng.integers(-500, 500, size=(5000, 3)).tolist())
  for value, lower, upper in values:
    assert same(clip_scalar(value, lower, upper), float(np.clip(value, lower, upper))), (value, lower, upper)


@pytest.mark.parametrize("args", [(0, -(2 ** 63), -0.0), (np.nan, -np.nan, 1.0), (-np.nan, 0.0, np.nan),
                                  (2 ** 60, 0, 2 ** 61), (True, 0.5, 2.0), (-0.0, 0, 0.0), (0, -0.0, 0.0)])
def test_clip_scalar_matches_numpy_at_int_and_nan_extremes(args):
  assert same(clip_scalar(*args), float(np.clip(*args)))


def test_clip_scalar_keeps_numpy_errors():
  with pytest.raises(OverflowError):
    np.clip(1, 2 ** 63, 3)
  with pytest.raises(OverflowError):
    clip_scalar(1, 2 ** 63, 3)


def test_clip_scalar_leaves_number_subclasses_to_numpy():
  class CoarseFloat(float):
    def __lt__(self, other):
      return round(float(self), 1) < other

    def __gt__(self, other):
      return round(float(self), 1) > other

  args = (CoarseFloat(-0.01), 0.0, 1.0)
  assert same(clip_scalar(*args), float(np.clip(*args)))


def test_clip_float_is_reexported_for_hyundai():
  from opendbc.car.hyundai.scalar import clip_float as hyundai_clip_float
  assert hyundai_clip_float is clip_float


@pytest.mark.parametrize("name", sorted(carcontroller._INTERP_TABLES))
def test_interp_float_matches_numpy_on_controller_tables(name):
  xp, fp = carcontroller._INTERP_TABLES[name]
  rng = np.random.default_rng(3)
  span = xp[-1] - xp[0]
  xs = list(rng.uniform(xp[0] - span, xp[-1] + span, 20000)) + list(xp) + [np.nan, np.inf, -np.inf, -0.0, 0, 2]
  for x in xs:
    assert same(interp_float(x, xp, fp), float(np.interp(x, xp.tolist(), fp.tolist()))), (name, x)


def test_interp_float_matches_numpy_with_plain_lists():
  # hyundaicanfd passes model position lists straight through
  rng = np.random.default_rng(5)
  for _ in range(2000):
    n = int(rng.integers(2, 12))
    xp = np.sort(rng.uniform(-5, 150, n)).tolist()
    fp = rng.uniform(-3, 3, n).tolist()
    x = float(rng.uniform(-20, 170))
    assert same(interp_float(x, xp, fp), float(np.interp(x, xp, fp)))


def test_controller_tables_keep_original_values():
  assert carcontroller._INTERP_TABLES["canfd_jerk_lower"][0].tolist() == carcontroller.CANFD_JERK_LOWER_ACCEL_BP
  assert carcontroller._INTERP_TABLES["canfd_jerk_lower"][1].tolist() == carcontroller.CANFD_JERK_LOWER_LIMIT_V
