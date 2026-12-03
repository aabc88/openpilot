import pytest

from openpilot.selfdrive.carrot.stock_curve_forks import StockCurveForks


def stub(offset, marker, path=8, route=0):
  bits = offset | path << 13 | marker << 24 | route << 35
  return bits.to_bytes(8, 'little')


@pytest.mark.parametrize('alternative', [1, 73])
def test_fork_blocks_pre_split_parent_even_after_passing(alternative):
  forks = StockCurveForks()
  forks.update(0, 0, stub(100, 169))
  forks.update(500_000_000, 4, stub(97, alternative))
  assert forks.limit_end(500_000_000, 20, 160, 320) is None
  assert forks.limit_end(200_000_000_000, 20, 160, 320) is None
  assert forks.limit_end(200_000_000_000, 106, 160, 320) is None
  assert forks.limit_end(200_000_000_000, 107, 160, 320) == 320


def test_late_paired_split_truncates_only_the_overlapping_part():
  forks = StockCurveForks()
  forks.update(1_000_000_000, 0, stub(200, 169))
  assert forks.limit_end(1_100_000_000, 0, 100, 350) == 350
  forks.update(1_500_000_000, 3, stub(197, 73))
  assert forks.limit_end(1_500_000_000, 0, 100, 350) == 195
  assert forks.limit_end(1_500_000_000, 0, 100, 150) == 150
  assert forks.limit_end(1_500_000_000, 0, 205, 350) is None


def test_only_matching_path_time_and_anchor_form_a_split():
  forks = StockCurveForks()
  forks.update(0, 0, stub(100, 169))
  forks.update(10_000_000, 1, stub(99, 73))
  forks.update(500_000_000, 5, stub(190, 73))
  forks.update(600_000_000, 5, stub(95, 73, path=9))
  forks.update(2_000_000_000, 10, stub(90, 1))
  assert forks.limit_end(2_000_000_000, 0, 120, 230) == 230


def test_split_anchor_uses_odometer_at_receive_and_multiple_horizons():
  forks = StockCurveForks()
  for ns, distance, offset in [(0, 100, 500), (3_000_000_000, 150, 200), (6_000_000_000, 195, 410)]:
    forks.update(ns, distance, stub(offset, 169))
    forks.update(ns + 500_000_000, distance + 5, stub(offset - 4, 73))
  assert forks.limit_end(9_000_000_000, 300, 320, 640) == 345
  assert forks.limit_end(9_000_000_000, 450, 505, 640) == 595
