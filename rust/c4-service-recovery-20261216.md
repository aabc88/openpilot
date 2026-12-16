# #35 혼합 구성의 서비스 선택과 복귀

`59f236fe36`의 [등록 목록](../openpilot/system/manager/process_config.py)에서 혼합 구성의 `estimators` 후보 29개와 [독립 패키지 전용 명령 35개](c4-offline-20261215.md#35-전용-패키지에만-등록된-35개-항목)는 겹치지 않고 64개를 모두 포함한다. 담당은 [현재 분담표](TEAM.md)에 따라 모두 통합 담당자다. 독립 패키지는 필수 파일 누락 시 기동을 거부한다. 아래의 부분 복귀는 Python 매니저가 시작 시 실행 경로를 정하는 혼합 구성에만 해당한다.

## 2026년 12월 16일 ARM64 재검증

[검증 목록](../openpilot/system/manager/rust_runtime.py)에 등록한 `6e278fea1d`의 메시지 묶음 해시는 `82edae91…`이다. 이후 `car.capnp`의 Casper 필드 2개와 `log.capnp`의 `sendcanApplyMonoTime`이 추가됐다. 새 메시지 해시 `6185ef3fb9ef5bafa4c46b04280e15eaaa1ec86b176f76b58d73f8cf887881ff`에 맞춰 `59f236fe36`의 혼합용 실행 파일을 다시 빌드하고 GPS 디코더와 각 묶음의 검증값을 추가했다. 기존 검증값도 유지했다.

- Linux ARM64에서 업데이트용 경로 정규화 옵션으로 8개 빌드 구성을 실행했다. 서비스용 29개와 자식 실행기 2개 모두 [업데이트 검사](tools/ssikssik_update.py)의 `ldd -r` 의존성 검사와 기동 전 파일 검사를 통과했다.
- 기기 버전 판독만 `20.8-ssikssik-bt2`로 모의했다. 검증값을 반영한 뒤 실제 빌드 파일을 하나씩 분리하고 기동 경로를 다시 선택했다. 29개 경우 모두 아래 표대로 선택 범위가 줄었고 각 파일을 복원하자 **매번 29개 선택이 복구됐다**. 새 묶음이 설치되지 않았거나 이전 검증 목록과 현재 메시지가 다르면 29개 선택은 보장되지 않는다.
- 이어서 콤마 4 자체의 20.8-ssikssik-bt2 환경에서 기기 판독을 모의하지 않고 별도 시험 디렉터리의 동일 파일을 검사했다. 31개 의존성과 기동 전 검사, 29개 개별 파일 분리 및 복원 후 선택 회복이 모두 통과했다. 이 시험은 기존 운영 경로와 설정을 유지했다. 혼합 서비스 29개 동시 기동과 실행 중 장애 복구는 추가 검증이 필요하다.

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
- [회귀 시험](../openpilot/system/manager/test/test_rust_runtime.py)의 `test_peripherals_require_guidance_and_fail_independently`는 임시 파일과 모의 승인값으로 29개 실행 권한을 하나씩 제거한 다음 복원해 각각의 선택 목록을 확인했다. `test_current_schema_requires_current_release`에서 현재 메시지의 검증값과 디코더 선택 조건을 확인하고, `test_unverified_schema_stops_at_estimators`에서 미승인 형식이면 디코더 검사 전에 기본 8개로 제한되는지 따로 확인한다.
