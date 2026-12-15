import pytest

from opendbc.car import structs
from opendbc.car.stock_can.cluster_display import StockClusterDisplay
from opendbc.car.stock_can.profiles import StockCanProfile, get_stock_can_profile


STAMP = 1_000_000_000
NIGHT = bytes.fromhex("ed50480305000400")
DAY = bytes.fromhex("bd00401a06000404")


@pytest.mark.parametrize("offset", [0, 4])
def test_ambient_display_filters_bus_size_and_age(offset):
  profile = get_stock_can_profile("KIA_K8_HEV_PE")
  display = StockClusterDisplay(profile, "hyundai_canfd_generated", offset)
  state = structs.CarState.new_message()

  def receive(data, bus, stamp=STAMP):
    display.publish(state, [(stamp, [(0x41C, data, bus)])], stamp)
    return state.stockAmbientLevel, state.stockAmbientDark

  assert receive(NIGHT, offset + 2) == (0, False)
  assert receive(NIGHT * 2, offset) == (0, False)
  assert receive(NIGHT, offset) == (259, True)
  assert receive(DAY, offset, STAMP + 100_000_000) == (538, False)
  assert receive(bytes([255] * 8), offset, STAMP + 200_000_000) == (0, False)
  assert receive(NIGHT, offset, STAMP + 300_000_000) == (259, True)
  display.publish(state, [], STAMP + 800_000_001)
  assert (state.stockAmbientLevel, state.stockAmbientDark) == (0, False)


def test_ambient_display_is_opt_in():
  assert get_stock_can_profile("KIA_K8_HEV_1ST_GEN") is None
  display = StockClusterDisplay(StockCanProfile(rear_lamp_bus=0), "hyundai_canfd_generated", 0)
  assert (0, 0x41C) not in display.inputs
