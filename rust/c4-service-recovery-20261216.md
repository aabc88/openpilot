# #35 혼합 구성의 서비스 선택과 복귀

`cf6ff0e02c`의 [등록 목록](../openpilot/system/manager/process_config.py)에서 혼합 구성의 `estimators` 후보 29개와 [독립 패키지 전용 명령 35개](c4-offline-20261215.md#35-전용-패키지에만-등록된-35개-항목)는 겹치지 않고 64개를 모두 포함한다. 담당은 [현재 분담표](TEAM.md)에 따라 모두 통합 담당자다. 독립 패키지는 필수 파일 누락 시 기동을 거부한다. 아래의 부분 복귀는 Python 매니저가 시작 시 실행 경로를 정하는 혼합 구성에만 해당한다.

## 현재 제약

[검증 목록](../openpilot/system/manager/rust_runtime.py)에 등록한 `6e278fea1d`의 메시지 묶음 해시는 `82edae91…`이다. 이후 `car.capnp`의 Casper 필드 2개와 `log.capnp`의 `sendcanApplyMonoTime`이 추가됐다. 현재 해시 `6185ef3fb9ef5bafa4c46b04280e15eaaa1ec86b176f76b58d73f8cf887881ff`는 승인 목록에 없다. 따라서 **현재 소스로 만든 estimators는 기본 검증에 통과해도 최대 8개**다. 기존 실행 파일의 검증 목록과 현재 메시지가 다르면 기본 묶음도 선택하지 않는다. 새 ARM64 빌드의 디코더와 각 묶음을 검증하고 해시를 갱신해야 한다.

## 기동 조건과 장애 범위

Linux aarch64, 지원하는 C4 20.8 계열에서 기본 묶음부터 차례로 확인한다. 디코더부터는 bt2와 승인된 메시지가 필요하다. 주행은 매니저의 `started` 상태를 뜻한다. [매니저의 제외 목록](../openpilot/system/manager/manager.py)과 `BLOCK`이 추가로 적용된다. 기존 경로는 `loggerd`와 `bridge`가 네이티브이고 나머지는 Python이다.

| 묶음 | 서비스별 실행 조건 | 파일 하나가 실행 불가일 때 남는 Rust 후보 |
| --- | --- | --- |
| estimators | 상시 `logmessaged`, `statsd` / 주행 `proclogd`, `sensord`, `locationd`, `calibrationd`, `paramsd`, `lagd` | 0개 |
| 디코더 | 주행 중 외장 GPS 선택 시 `ubloxd` | 8개 |
| support | 상시 `timed`, `deleter`, `cweb_push`, `tombstoned` / 주행 `journald`, `feedbackd` / 차량 주행 `micd` / 외장 GPS 주행 `pigeond` | 9개 |
| guidance | 주행 `navd` / 주행 또는 운전자 보기 `soundd` | 17개 |
| obd, ccnc, xiaoge | 주행 중 각각 BLE 동글 설정 `obdd`, HDA1 CCNC와 지원 인식률 `ccnc_lane_type`, 공유 설정과 기동 준비 완료 `xiaoge_data` | 해당 서비스만 제외해 28개 |
| receiver, buttons | 상시 `ssikssik_navi`, `ssikssik_bluetooth` | 해당 서비스만 제외해 28개 |
| ipc, recording | 비차량 주행 `bridge` / 차량 주행 또는 기록을 허용한 비차량 주행 `loggerd` | 해당 서비스만 제외해 28개 |
| webrtc | 비차량 주행 `webrtcd` / 차량 주행과 영상 공유 설정 `ssikssik_webrtcd` | 두 서비스 모두 제외해 27개 |
| webcam | 웹캠 모드에서 주행 또는 운전자 보기 `webcamerad` | 해당 서비스만 제외해 28개 |

## 예외와 검증 범위

- 별도 `sensors` 프로필은 `qcomgpsd`까지 포함하는 11개짜리 단일 묶음이다. 이 경우 외장 GPS 미선택 시 주행 중 켜지는 `qcomgpsd`도 혼합 구성에서 Rust로 선택할 수 있다.
- `sensord`와 `pigeond`는 각 묶음의 자식 실행기가 필요하다. CCNC·Xiaoge는 모델과 OpenCV가 필요하다. [영상 의존성](../openpilot/system/manager/rust_offline.py)은 recording·webrtc·webcam별로 검증한다.
- C3x Lite 설정에서는 매니저가 `micd`, `soundd`, `loggerd`를 제외한다. 기본 화면 `ui`와 제어 서비스는 혼합 구성의 대체 대상에 포함되지 않는다.
- [회귀 시험](../openpilot/system/manager/test/test_rust_runtime.py)의 `test_peripherals_require_guidance_and_fail_independently`는 임시 파일과 모의 승인값으로 29개 실행 권한을 하나씩 제거한 다음 복원해 각각의 선택 목록을 확인했다. 실제 실행이나 장애 직후 자동 복귀, 실물 중복 기동 여부는 시험하지 않았다. 기존 시험은 현재 형식이 이미 승인됐다고 가정해 실패했다. `test_ublox_verified_release_schemas`에서 출시판의 검증값을 확인하고, `test_current_unverified_schema_stops_at_estimators`에서 현재 형식이 디코더 검사 전에 거부되는지 따로 검증한다. 다음 형식 변경 또는 정식 승인 때 이 기대값을 재검토한다.
