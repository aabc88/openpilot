import pytest

from rust.tools.ssikssik_ev4_recovery import samples


def segment(*, gap=False, active=True, damping=b"0"):
  pytest.importorskip("capnp")
  from openpilot.cereal import car, log

  cp = car.CarParams.new_message(carFingerprint="KIA_EV4", wheelbase=2.83, steerRatio=14.5)
  init = log.Event.new_message(logMonoTime=1, valid=True)
  params = init.init("initData").params.init("entries", 2)
  params[0].key, params[0].value = "CarParamsPersistent", cp.to_bytes()
  params[1].key, params[1].value = "EV4ShudderDamping", damping
  events = [init]
  for i in range(4):
    t = 100 + i * 100

    def message(name, offset, t=t):
      event = log.Event.new_message(logMonoTime=t + offset, valid=True)
      events.append(event)
      return event.init(name, 1)[0] if name == "sendcan" else event.init(name)

    model = message("modelV2", 1)
    model.frameId = i
    model.position.yStd = [0.05] * 11
    message("radarState", 2)
    message("carControl", 3).latActive = active
    out = message("carOutput", 4)
    out.carControlMonoTime, out.modelMonoTime, out.radarStateMonoTime = t + 3, t + 1, t + 2
    out.previousApplyMonoTime = t - 94 if i else 0
    out.actuatorsOutput.torqueOutputCan = 90 + i
    if i == 3:
      break
    message("carState", 5).canValid = True
    if i != 1 or not gap:
      frame = message("sendcan", 7)
      data = bytearray(24)
      data[3], data[6] = 32, 91 + i
      frame.src, frame.address, frame.dat = 0, 0xcb, bytes(data)
  return b"".join(e.to_bytes() for e in events)


def test_application_uses_next_receipt_and_prior_initial_value():
  profile, tail = samples(segment() + b"abc")
  assert tail == 3 and profile["initial"] == 90
  assert [(r["now"], r["frame"], r["cap"], r["wire"]) for r in profile["rows"]] == [
    (106, 0, 91, 91), (206, 1, 92, 92), (306, 2, 93, 93)]


@pytest.mark.parametrize("options", [{"gap": True}, {"active": False}, {"damping": b"1"}])
def test_reject_incomplete_interval_or_unsupported_settings(options):
  with pytest.raises(ValueError):
    samples(segment(**options))
