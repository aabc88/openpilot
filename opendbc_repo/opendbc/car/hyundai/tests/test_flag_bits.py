from opendbc.car.hyundai.values import HYUNDAI_EXT_FLAG_BITS, HYUNDAI_FLAG_BITS, HyundaiExtFlags, HyundaiFlags


def test_plain_bits_match_every_flag_member():
  for enum_cls, bits in ((HyundaiFlags, HYUNDAI_FLAG_BITS), (HyundaiExtFlags, HYUNDAI_EXT_FLAG_BITS)):
    assert set(vars(bits)) == set(enum_cls.__members__)
    for name, member in enum_cls.__members__.items():
      value = getattr(bits, name)
      assert type(value) is int
      assert value == member.value


def test_plain_and_enum_checks_agree():
  flags = int(HyundaiFlags.CANFD | HyundaiFlags.CAMERA_SCC | HyundaiFlags.ANGLE_CONTROL)
  for name, member in HyundaiFlags.__members__.items():
    assert bool(flags & getattr(HYUNDAI_FLAG_BITS, name)) == bool(flags & member), name
