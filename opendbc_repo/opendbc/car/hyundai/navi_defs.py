"""Message names and calibration shared by the Hyundai/Kia navigation receivers."""

VEHICLE_NAVI_MAX_EVENT_DISTANCE = 2500.0
VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES = (1, 2, 3)  # Freeway, IC, JC
CANFD_HDA_INFO_MSG = "CANFD_HDA_INFO_364"
CANFD_NAVI_POSITION_MSG = "CANFD_NAVI_POSITION_363"
CANFD_NAVI_PROFILE_MSG = "CANFD_NAVI_PROFILE_093"
CANFD_NAVI_SEGMENT_MSG = "CANFD_NAVI_SEGMENT_099"
CANFD_NAVI_STATUS_MSG = "CANFD_NAVI_STATUS_380"
CANFD_NAVI_PROSHORT_MSG = "CANFD_NAVI_PROSHORT_094"
CANFD_NAVI_RAMP_MSG = "CANFD_NAVI_RAMP_098"
CANFD_NAVI_STUB_MSG = "CANFD_NAVI_STUB_09A"
CANFD_NAVI_TBT_MSG = "CANFD_NAVI_TBT_2A3"
CANFD_NAVI_TBT_DBC = "hyundai_canfd_navi_tbt_24"
VEHICLE_NAVI_TBT_TIMEOUT_NS = 2_000_000_000  # 0x2A3 runs at ~5.1 Hz on EV4/ccNC Bus 0
# Stock-navi 0x2A3 distances are rounded to the nearest display step (100 m above 300 m, 10 m below), so right
# after the value steps down to X the true remaining distance is ~X + step/2. Measured on EV4 stock-navi routes
# (00000356/357/35d, 834 step-downs vs. the accurate final 10 m countdown): >=1 km +24 m, 300-999 m +42 m at
# <70 km/h / +34 m above, 10-299 m +4.5 m, <10 m ~0 m. CarPlay TMap (1 m steps, -3 m) needs no correction.
VEHICLE_NAVI_TBT_STOCK_KM_BIAS_M = 25.0
VEHICLE_NAVI_TBT_STOCK_100M_BIAS_M = 50.0
VEHICLE_NAVI_TBT_STOCK_100M_LAG_S = 0.6
VEHICLE_NAVI_TBT_STOCK_100M_MIN_BIAS_M = 30.0
VEHICLE_NAVI_TBT_STOCK_10M_BIAS_M = 4.5
# CarPlay TMap normally refreshes 0x2A3 every ~1 s (1 m steps below 1 km). It occasionally freezes on one value
# while the car keeps moving (000003a2: 416 m held for 787 m; 0000038a: 667 m held for 534 m, resuming at 135 m vs.
# 126 m dead-reckoned). Once the car has travelled this far past the anchor, keep dead-reckoning past raw - step.
VEHICLE_NAVI_TBT_CARPLAY_STALE_MIN_M = 60.0
VEHICLE_NAVI_TBT_CARPLAY_TRANSITION_DISTANCE_M = 100.0
# The new maneuver icon can arrive 15–76 ms before its distance in recorded CarPlay TMap frames.
VEHICLE_NAVI_TBT_CARPLAY_TRANSITION_CONFIRM_NS = 150_000_000
VEHICLE_NAVI_TBT_INACTIVE_TYPES = (0x00, 0x02, 0x03, 0x08, 0x09)
VEHICLE_NAVI_STOCK_ROUNDABOUT_TYPES = (0x60, 0x69)
VEHICLE_NAVI_ROUNDABOUT_LINK_CLASS = 6
VEHICLE_NAVI_ROUNDABOUT_ENTRY_MAX_M = 35.0
VEHICLE_NAVI_ROUNDABOUT_EXIT_MAX_M = 60.0
VEHICLE_NAVI_ROUNDABOUT_NEW_TURN_JUMP_M = 20.0
LEGACY_NAVI_PROSHORT_MSG = "NEW_MSG_4BA"
LEGACY_NAVI_PROSHORT_4B7_MSG = "NEW_MSG_4B7"  # Alternate 8-byte PROSHORT address (e.g., GV80), selected by receipt.
LEGACY_NAVI_RAMP_4B0_MSG = "NEW_MSG_4B0"      # Alternate 8-byte ramp PROSHORT address (path=9, e.g., GV80), selected by receipt.
LEGACY_NAVI_STUB_MSG = "NEW_MSG_4BF"
LEGACY_NAVI_PROFILE_4B8_MSG = "NEW_MSG_4B8"  # Alternate 8-byte PROLONG address, selected by receipt rather than vehicle model.
# 일부 현대·기아·제네시스 CAN FD 순정내비는 경로 상태(세그먼트)를 0x4B9가 아니라 0x4B5로 보낸다.
# BYTE_5의 bit 3이 안내 활성 표시다 (안내 중 1, 안내를 끄면 0, 안내 종료 시 프레임 자체가 끊기기도 함).
LEGACY_NAVI_SEGMENT_4B5_MSG = "NEW_MSG_4B5"
VEHICLE_NAVI_SEGMENT_4B5_ACTIVE_MASK = 0x08  # BYTE_5 bit 3
# 0x4B5는 안내 중에도 수 분씩 끊기는 일이 있어(2026-11-21 고속도로 주행 실측: 최장 415초
# 무송신) 스트림 중단 판정은 600초로 길게 잡는다. 안내 종료의 주 신호는 활성 bit 전이다.
VEHICLE_NAVI_SEGMENT_4B5_TIMEOUT_NS = 600_000_000_000
# 0x4B5/0x4B8/0x4DE 프로토콜 패밀리의 POSITION 메시지: 0x4B4와 같은 비트 배치로
# 구간단속 실시간 누적 평균속도(bits 21|9)를 보낸다(차종이 아니라 신호 수신 기준 적용).
LEGACY_NAVI_POSITION_4DE_MSG = "NEW_MSG_4DE"  # Alternate 8-byte POSITION address, selected by receipt rather than vehicle model.
VEHICLE_NAVI_POSITION_INVALID_OFFSET = 8191
VEHICLE_NAVI_POSITION_INVALID_AVG_SPEED = 511
VEHICLE_NAVI_MAX_CURVES = 128
VEHICLE_NAVI_CURVE_MAX_STORED_SPEED = 150.0  # R >= 800 m straight/ultra-gentle samples never trigger decel
VEHICLE_NAVI_CURVE_MAX_DISTANCE = 8190.0  # 13-bit offset; 8191 is the invalid sentinel
VEHICLE_NAVI_CURVE_RADIUS_SCALE = 3.8  # Empirical Hyundai/Kia CAN-FD scale: R ~= 3.8 * |v0 - 511| m (calibrated against EV4 IMU)
VEHICLE_NAVI_CURVE_DISTANCE_FACTOR = 2.0
VEHICLE_NAVI_CURVE_SHORT_SPOT_MAX_DISTANCE = 10.0
VEHICLE_NAVI_CURVE_SHORT_SPOT_MAX_SPEED = 60.0
VEHICLE_NAVI_CURVE_TARGET_LAT_ACCEL = 1.9
# Matches external-navi carrot_man.py V_CURVE_LOOKUP_BP / V_CRUVE_LOOKUP_VALS
VEHICLE_NAVI_CURVE_LOOKUP_BP = (
  0.0, 1.0 / 800.0, 1.0 / 670.0, 1.0 / 560.0, 1.0 / 440.0, 1.0 / 360.0,
  1.0 / 265.0, 1.0 / 190.0, 1.0 / 135.0, 1.0 / 85.0, 1.0 / 55.0, 1.0 / 30.0, 1.0 / 25.0,
)
VEHICLE_NAVI_CURVE_LOOKUP_VALS = (
  300.0, 150.0, 120.0, 110.0, 100.0, 90.0, 80.0, 70.0, 60.0, 50.0, 40.0, 15.0, 5.0,
)
VEHICLE_NAVI_CURVE_ALLOWED_LINK_CLASSES = VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES  # Freeway (1), IC (2), JC (3)
VEHICLE_NAVI_CURVE_SEGMENT_TIMEOUT_NS = 600_000_000_000  # 0x099/0x4B9 ADASIS SEGMENT is event-driven (~300s refresh); 0x364/0x4A3 2s gates liveness
VEHICLE_NAVI_RAMP_FRWINFO_VALUES = (1, 2, 3, 4)  # Fork warning within ~500 m
VEHICLE_NAVI_RAMP_HOLD_NS = 6_000_000_000  # Keep armed ramp preview across blinker-off -> ramp-entry handoff
VEHICLE_NAVI_RAMP_TBT_JUNCTION_TOLERANCE = 200.0  # Allow TBT rounding and taper/turn-point offsets
VEHICLE_NAVI_RAMP_TBT_HOLD_POSITION_TOLERANCE = 60.0
VEHICLE_NAVI_RAMP_TBT_MAX_DISTANCE = 500.0  # Arm ramp curves automatically when 0x2A3 TBT exit matches within 500 m
# Taking an exit makes the stock navi reset its horizon (0x099 CalculatedRoute=2) and resend the new path's 0x094
# curves from just ahead of the car (0000039c 11/30 21:52: the JC loop's 44 km/h target first appeared 20-40 m before
# it). The armed 0x098 ramp profile already described that loop 155-225 m ahead, so when the reset follows a confirmed
# exit, keep those ramp curves as the new path's curves instead of discarding them.
VEHICLE_NAVI_RAMP_PROMOTE_TBT_NEAR_M = 60.0  # TBT exit counted down to within this distance ...
VEHICLE_NAVI_RAMP_PROMOTE_WINDOW_M = 200.0  # ... no more than this far back when the horizon reset arrives
VEHICLE_NAVI_RAMP_ENTRY_NEAR_M = 25.0
# Some exits (0000039c 11/30 21:55 JC loop, 000003a2 CarPlay exits) carry no 0x094 lane zone or 0x09A stub, so the
# TBT exit could never be matched and the 0x098 ramp profile (which already held the loop, 60 km/h 155-225 m ahead)
# was never armed or carried over the exit's horizon reset; the new path then showed the loop only ~20 m before it.
# On the MPP horizon path 9 is the other branch at the next diverge: when the route's TBT says exit there, Frwinfo
# warns of that diverge and the ramp profile starts at the TBT point, that branch is the exit.
VEHICLE_NAVI_RAMP_TBT_ONLY_MAX_DISTANCE = 300.0
# Section-average enforcement needs the end camera. When the route's next maneuver leaves the road (turn, fork/exit,
# U-turn or arrival) at least this far before a known EV4 section end, the section cap is not applied at all; the
# start/end cameras keep their spot-speed control through the existing section-ignored path.
VEHICLE_NAVI_ROUTE_EXIT_TURN_INFOS = (1, 2, 3, 4, 7, 8)
VEHICLE_NAVI_SECTION_ROUTE_EXIT_MARGIN_M = 200.0
VEHICLE_NAVI_RAMP_TBT_ONLY_START_BEFORE_M = 100.0  # first ramp curve may start this far before the TBT point ...
VEHICLE_NAVI_RAMP_TBT_ONLY_START_AFTER_M = 250.0   # ... or this far after it
VEHICLE_NAVI_RAMP_TBT_ONLY_PASSED_EXIT_M = 300.0
VEHICLE_NAVI_RAMP_ENTRY_YAW_RAD_S = 0.018  # About 1 deg/s, toward the matched exit
VEHICLE_NAVI_RAMP_PROMOTED_TIMEOUT_NS = 12_000_000_000
VEHICLE_NAVI_HDA_TIMEOUT_NS = 2_000_000_000
VEHICLE_NAVI_STUB_EXIT_BRANCH_TYPE = 0x49
VEHICLE_NAVI_STUB_MERGE_BRANCH_TYPE = 0x01
VEHICLE_NAVI_JUNCTION_MAX_DISTANCE = 2500.0
VEHICLE_NAVI_MAX_JUNCTIONS = 16
EV4_SECTION_DISTANCE_SCALE = 20.0
EV4_SECTION_END_CAMERA_APPROACH_M = 1000.0
CANFD_NAVI_CAMERA_ACTIVE_BIT = 0x40
CANFD_NAVI_STATUS_TIMEOUT_NS = 1_000_000_000
