"""Keep the standalone identification database aligned with the supported platforms."""
import json
from pathlib import Path

from opendbc.car.hyundai.fingerprints import FW_VERSIONS
from opendbc.car.hyundai.values import CAR, CANFD_CAR, CANFD_FUZZY_WHITELIST, EV_CAR
from opendbc.car.structs import CarParams


def test_hyundai_firmware_catalog():
  data = Path(__file__).resolve().parents[1] / "crates/card/data"
  firmware = json.loads((data / "firmware.json").read_bytes())
  vehicles = json.loads((data / "vehicle.json").read_bytes())
  supported = {v["candidate"] for v in vehicles["platforms"] if v["brand"] == "hyundai"}
  # The PE does not have a Rust vehicle profile. Never identify it as a pre-facelift GV80.
  assert set(CAR) - supported == {CAR.GENESIS_GV80_PE}
  models = [m for m in firmware["models"] if m["brand"] == "hyundai"]
  assert {m["name"] for m in models} == supported & FW_VERSIONS.keys()
  assert len(models) == len(supported & FW_VERSIONS.keys())
  blocked = CANFD_CAR - EV_CAR - CANFD_FUZZY_WHITELIST
  for model in models:
    name = model["name"]
    assert model["fuzzy_allowed"] == (name not in blocked)
    actual = {(getattr(CarParams.Ecu, item["ecu"]), item["address"], item["subaddress"]): list(map(bytes, item["versions"]))
              for item in model["firmware"]}
    assert len(actual) == len(model["firmware"])
    assert actual == FW_VERSIONS[name], name
