# #35 혼합 구성의 서비스 선택과 복귀

`59f236fe36`의 [등록 목록](../openpilot/system/manager/process_config.py)에서 혼합 구성의 `estimators` 후보 29개와 [독립 패키지 전용 명령 35개](c4-offline-20261215.md#35-전용-패키지에만-등록된-35개-항목)는 겹치지 않고 64개를 모두 포함한다. 담당은 [현재 분담표](TEAM.md)에 따라 모두 통합 담당자다. 독립 패키지는 필수 파일 누락 시 기동을 거부한다. 아래의 부분 복귀는 Python 매니저가 시작 시 실행 경로를 정하는 혼합 구성에만 해당한다.

## 2026년 12월 16일 ARM64 재검증

[검증 목록](../openpilot/system/manager/rust_runtime.py)에 등록한 `6e278fea1d`의 메시지 묶음 해시는 `82edae91…`이다. 이후 `car.capnp`의 Casper 필드 2개와 `log.capnp`의 `sendcanApplyMonoTime`이 추가됐다. 새 메시지 해시 `6185ef3fb9ef5bafa4c46b04280e15eaaa1ec86b176f76b58d73f8cf887881ff`에 맞춰 `59f236fe36`의 혼합용 실행 파일을 다시 빌드하고 GPS 디코더와 각 묶음의 검증값을 추가했다. 기존 검증값도 유지했다.

- Linux ARM64에서 업데이트용 경로 정규화 옵션으로 8개 빌드 구성을 실행했다. 서비스용 29개와 자식 실행기 2개 모두 [업데이트 검사](tools/ssikssik_update.py)의 `ldd -r` 의존성 검사와 기동 전 파일 검사를 통과했다.
- 기기 버전 판독만 `20.8-ssikssik-bt2`로 모의했다. 검증값을 반영한 뒤 실제 빌드 파일을 하나씩 분리하고 기동 경로를 다시 선택했다. 29개 경우 모두 아래 표대로 선택 범위가 줄었고 각 파일을 복원하자 **매번 29개 선택이 복구됐다**. 새 묶음이 설치되지 않았거나 이전 검증 목록과 현재 메시지가 다르면 29개 선택은 보장되지 않는다.
- 이어서 콤마 4 자체의 20.8-ssikssik-bt2 환경에서 기기 판독을 모의하지 않고 별도 시험 디렉터리의 동일 파일을 검사했다. 31개 의존성과 기동 전 검사, 29개 개별 파일 분리 및 복원 후 선택 회복이 모두 통과했다. 이 시험은 기존 운영 경로와 설정을 유지했다.

## 2026년 12월 16일 콤마 4 격리 동시 실행 검증

`de664cdd83` 기준 혼합 실행 파일 31개와 매니저 코드를 단독전원(5.07~5.10 V), 차량 하네스·젯슨 미연결, `IsOffroad=1`, `noOutput`, `green` 상태의 콤마 4(AGNOS 20.8)에서 읽기 전용 overlayfs와 별도 마운트·네트워크 네임스페이스, 격리된 `/dev/shm`·설정·로그 경로(`NOBOARD=1`, `USE_WEBCAM=1`, 가상 직렬 포트 `/dev/ttyHS0`)로 분리해 실행했다. 기존 운영 경로와 설정은 변경하지 않았다.

- **29개 동시 기동·상호 배타·대기 복귀**: 오프라인 회귀 시험([test_ssikssik_mixed_modes.py](tools/tests/test_ssikssik_mixed_modes.py))에서 확인한 5단계 전환(`idle` 8 → `vehicle` 27 → `stop` 8 → `noncar` 27 → `return` 8, 합집합 29개)을 기기에서 2회 수행했다.
  - 1차(오디오 입력 장치 없음): `idle` 8개 유지, `vehicle` 27개 기동 중 `micd`만 오디오 입력 장치 부재로 재시도 후 종료(exit 1)해 26개 60초 유지, `stop` 8개 복귀, `noncar` 27개 60초 동일 PID 유지, `return` 8개 복귀 후 `ssikssik_navi` 강제 종료 시 새 PID(동일 Rust 실행 경로)로 재기동·4초 유지와 정상 종료(`RESTART ok`, `DONE`)까지 통과했다.
  - 2차(합성 무음 ALSA 입력 추가): `idle` 8개, `vehicle` **27개 전체**(정착 8초 후 60초 동일 PID 유지, `micd` 포함, `bridge`·`webrtcd` 미기동), `stop` 8개, `noncar` **27개 전체**(정착 8초 후 60초 동일 PID 유지, `micd`·`ssikssik_webrtcd` 미기동), `return` 8개 복귀까지 모두 종료·중복 없이 통과했다. `ccnc_lane_type`·`obdd`·`xiaoge_data`는 기동 2초 시점에 exec 전환 중이었으나 5초·8초 정착 이후 60초 동안 실제 Rust 실행 경로와 동일 PID를 유지했다. `ssikssik_navi` 강제 종료 뒤 새 프로세스 시작 로그(`0.0.0.0:7714`)까지 기록된 직후 로그가 끊겨 `RESTART ok`와 `DONE`은 남지 않았다.
- **입력 처리와 단순 기동의 구분(2차 `rlog` 4개 세그먼트 분석)**: 전 구간 `logMonoTime` 역전은 0건이었다.
  - 실제 장치·합성 입력 처리 및 메시지 발행: `sensord`(실제 `/dev/i2c-1` IMU·온도: `accelerometer` 7,499/7,484건, `gyroscope` 7,499/7,484건, `temperatureSensor` 148/147건, 모두 `valid=true`), `webcamerad`(합성 영상: `roadCameraState` 643/654건, `frameId` 1..643 / 1..654), `micd`(`vehicle` 전용, 합성 무음 ALSA: `soundPressure` 743건 발행·`noncar` 0건; 단, 합성 무음 `file`+`null` 입력에서 `soundPressureWeightedDb=0.0`, `soundPressure`/`soundPressureWeighted=nan`), `xiaoge_data`(`roadCameraState` 수신 후 `customReservedRawData0` 58/59건 발행·포트 7711/8082 리슨, `OnnxBsdEnabled` 꺼짐으로 ONNX 미적재), `loggerd`(`rlog.zst`/`qlog.zst` 기록 및 60초 세그먼트 회전), `logmessaged`(`logMessage` 238/250건, `errorLogMessage` 12/12건 — 모두 예상 조건인 ublox 무응답 10, `OnnxBsdEnabled` 꺼짐 1, 카메라 패킷 없음 자동 회전 1), `proclogd`(`procLog` 37/37건), `timed`(`clocks` 74/74건), `ssikssik_navi`(`carrotNavi` 148/148건 · UDP 7714), `navd`(`navRouteNavd` 13/13건 `valid=true`, `navInstruction` 74건 `valid=false`), `obdd`(`obdData` 71/71건 `error:no dongle selected`), `calibrationd`(`liveCalibration` 148건 `valid=false`), `lagd`(`liveDelay` 15건 `valid=false`), `soundd`(48 kHz null 출력 스트림 유지), `ssikssik_webrtcd`/`webrtcd`(각 모드 `0.0.0.0:5001` 리슨).
  - 프로세스 기동·생존만 확인(외부 입력·네트워크·차량·하드웨어 미연결): `locationd`, `paramsd`, `ubloxd`, `pigeond`(가상 PTY 무응답·GPIO 읽기 전용), `ccnc_lane_type`, `bridge`, `ssikssik_bluetooth`, `cweb_push`(`no_ip`), `deleter`, `tombstoned`, `statsd`, `journald`, `feedbackd`.
- **남은 제한과 미검증 범위**: 2차 시험의 `RESTART ok`·`DONE` 단일 완주는 미확인이며, 후속 확인 시점에 콤마 4가 차량 하네스에 연결돼 단독전원 재실행과 기기 임시 시험 디렉터리 정리는 보류했다. 또한 이 실기 시험은 `de664cdd83` 기준 빌드여서, 아래 `a3bc5c4b35`·`77ea85f0b26e` 및 최신 오프라인 ARM64 재빌드 결과에 대한 콤마 4 단독전원 재시험과 운영 경로 일괄 전환 검증이 남아 있다.

## 2026년 12월 16일 오프라인 ARM64 재빌드·검증 (`a3bc5c4b35`)

`de664cdd83` 이후 메시지 스키마 해시(당시 `C4_APPLY_SCHEMA`, 현 `C4_PREV_APPLY_SCHEMA`, `6185ef3fb9ef5bafa4c46b04280e15eaaa1ec86b176f76b58d73f8cf887881ff`)는 변경되지 않았다. `a3bc5c4b35`까지 혼합 후보 중 변경된 크레이트(`sensord`·`statsd`·`ublox`·`timed`·`navd`·`ssikssik-services`)를 반영해 Linux ARM64 오프라인 환경에서 경로 정규화 옵션으로 8개 빌드 구성을 재실행했다(서비스 29개·자식 실행기 2개, 총 31개). [검증 목록](../openpilot/system/manager/rust_runtime.py)의 `C4_APPLY_SCHEMA` 핀 12개 중 미변경 8개(`ccnc`, `xiaoge`, `receiver`, `buttons`, `ipc`, `recording`, `webrtc`, `webcam`)는 `df9582afb3`과 비트 단위로 일치했고, 코드가 바뀐 4개(`ubloxd`, `support`, `guidance`, `obd`)를 갱신했다. `C4_TIMING_SCHEMA` 등 이전 검증값은 유지했다.

- Linux ARM64 오프라인 환경에서 31개 실행 파일 전체가 [업데이트 검사](tools/ssikssik_update.py)의 `ldd -r` 의존성 검사(미해결 심볼·누락 라이브러리·SDK 경로 누출 없음)와 기동 전 ELF·매니페스트 검사를 통과했다.
- 기기 버전 판독을 `20.8-ssikssik-bt2`로 모의한 상태에서 실제 빌드 파일 29개와 자식 실행기 2개를 하나씩 분리·복원했을 때 모든 경우가 아래 표대로 축소(`0`·`8`·`9`·`17`·`27`·`28`개)된 뒤 **매번 29개 선택이 복구됐다**. [회귀 시험](../openpilot/system/manager/test/test_rust_runtime.py)(20건·하위 52건), [독립 패키지 시험](tools/test_ssikssik_runtime.py)(34건), [업데이트 시험](tools/test_ssikssik_update.py)(47건), [모드 시험](tools/tests/test_ssikssik_mixed_modes.py)(1건) 총 102건과 [카탈로그 검사](tools/ssikssik_catalog.py)도 통과했다.
- **실기 미검증 구분**: 이 결과는 Linux ARM64 오프라인 환경에 한정된다. `a3bc5c4b35` 빌드의 콤마 4 실기 접속·설치, 단독전원 격리 동시 실행 재시험(2차 `RESTART ok`·`DONE` 완주 포함), 운영 경로 일괄 전환은 수행하지 않았으며 위의 `59f236fe36`·`de664cdd83` 기기 시험 결과와 합산하지 않는다.

## 2026년 12월 17일 오프라인 ARM64 스키마 갱신·재빌드 (`77ea85f0b26e`)

`7bc39f3e85`의 `opendbc_repo/opendbc/car/car.capnp` 갱신으로 메시지 스키마 해시가 `6185ef3fb9ef5bafa4c46b04280e15eaaa1ec86b176f76b58d73f8cf887881ff`에서 `44aff85e7601543ccb8275a11d37486396b4ce948909ac8953b6f146c4e25352`로 변경됐다. `77ea85f0b26e` 기준으로 Linux ARM64 오프라인 환경에서 경로 정규화 옵션으로 8개 빌드 구성을 전부 재실행해 31개 실행 파일(서비스 29개·자식 실행기 2개)을 다시 빌드하고, [검증 목록](../openpilot/system/manager/rust_runtime.py)의 `C4_APPLY_SCHEMA`를 새 스키마 해시와 12개 번들 검증값으로 갱신했다. 기존 `6185ef3fb9...`(`C4_PREV_APPLY_SCHEMA`)와 `82edae91d9...`(`C4_TIMING_SCHEMA`) 등 이전 검증값은 그대로 유지했다.

- Linux ARM64 오프라인 환경에서 31개 실행 파일 전체가 `ldd -r` 의존성 검사(미해결 심볼·누락 라이브러리·SDK 경로 누출 없음)와 기동 전 ELF·매니페스트 검사를 통과했다.
- `20.8-ssikssik-bt2` 모의 환경에서 29개 서비스와 자식 실행기 2개를 하나씩 분리·복원했을 때 모든 경우가 아래 표대로 축소(`0`·`8`·`9`·`17`·`27`·`28`개)된 뒤 **매번 29개 선택이 복구됐다**(핀 `12/12` 일치). [회귀 시험](../openpilot/system/manager/test/test_rust_runtime.py)(20건·하위 52건), [독립 패키지 시험](tools/test_ssikssik_runtime.py)(34건), [업데이트 시험](tools/test_ssikssik_update.py)(47건), [모드 시험](tools/tests/test_ssikssik_mixed_modes.py)(1건), [일회 기동 시험](tools/tests/test_ssikssik_trial_once.py)(2건 스킵 포함)과 [카탈로그 검사](tools/ssikssik_catalog.py)도 통과했다.
- **실기 미검증 구분**: 이 결과 역시 Linux ARM64 오프라인 환경에 한정된다. `77ea85f0b26e` 빌드의 콤마 4 실기 접속·설치, 단독전원 격리 동시 실행 재시험, 운영 경로 일괄 전환은 수행하지 않았으며 이전 실기 시험 결과와 합산하지 않는다.

## 2026년 12월 17일 전수 패리티 보완·혼합 31개 ARM64 재빌드

메시지 스키마 해시(`C4_APPLY_SCHEMA`, `44aff85e7601543ccb8275a11d37486396b4ce948909ac8953b6f146c4e25352`)는 유지한 채, 혼합 대상 크레이트의 오프라인 패리티 보완(`bluetooth` 홀드 취소·BlueZ 재등록, `xiaoge` HW4 Tesla DBC·조건부 송신, `webrtc` host-only ICE, `ssikssik-services` `obdd` `NO DATA`·짝수 16진수·`CLEAR` 검증, `tombstoned`·`crash-reporting` `COMMA_CONNECT_ENABLED` 게이트·`dsm` 단독 업로드, `process-supervision` 프로세스 그룹 `SIGTERM`, `runtime-core` `/proc/stat` 비숫자 행, `navd` 비UTF-8 처리, `ublox` 빈 슬라이스 가드, `ui-core` `:v` 접미사 정리)을 반영해 Linux ARM64 오프라인 환경에서 경로 정규화 옵션으로 8개 빌드 구성을 재실행했다(31개 실행 파일).

- [검증 목록](../openpilot/system/manager/rust_runtime.py)의 `C4_APPLY_SCHEMA` 핀 12개 중 미변경 2개(`ipc`, `recording`)는 `3c1fc8eb92`와 비트 단위로 일치했고, 코드가 바뀐 10개(`decoder`, `support`, `guidance`, `obd`, `ccnc`, `xiaoge`, `receiver`, `buttons`, `webrtc`, `webcam`)를 갱신했다(`C4_PREV_APPLY_SCHEMA`·`C4_TIMING_SCHEMA` 보존). 이어 `1ba670a05e`의 `web-upload` 기본 URL(`logs.ssikssik.synology.me`)·`archiveTag` 정렬은 `openpilot-tombstoned`(`support` 번들 1건)에만 영향을 주었으며, `support` 9개 실행 파일 재빌드·`ldd -r` 검증 후 `support` 핀(`3b970d54736f...`)을 갱신했다.
- 31개 실행 파일 전체 `ldd -r` 의존성 검사와 `20.8-ssikssik-bt2` 모의 29개(+자식 실행기 2개) 개별 분리·복원(`0`·`8`·`9`·`17`·`27`·`28` → 29) 및 회귀 시험 104건·카탈로그 검사를 통과했다. 콤마 4 단독전원 실기 재시험과 운영 경로 전환은 별도다.

## 2026년 12월 17일 후속 전 도메인 패리티 반영·혼합 31개 ARM64 핀 갱신 (`c0fef8f8c4f5`)

메시지 스키마 해시(`C4_APPLY_SCHEMA`, `44aff85e7601543ccb8275a11d37486396b4ce948909ac8953b6f146c4e25352`)는 유지한 채, `4684b5c6ca`(오프로드 업데이터 `libx264` 스테이징) 및 `2f4110eec2`~`c0fef8f8c4f5`(전 도메인 패리티: `locationd`·`ublox` 정수 나노초, `navd` 토큰 마스킹·압축 해제 상한, `carrot-navi`, `xiaoge` HTTP 400, `bridge` `EINTR`, `webrtc` 등)을 반영해 `ubuntu-24.04-arm` 오프라인 환경(`ssikssik-gcc.sha256`과 동일한 `gcc-13 13.3.0-6ubuntu2~24.04.2`·`libc6-dev 2.39-0ubuntu8.13`·`binutils 2.42-4ubuntu2.12`·고정 `libx264-164` `86f6821f...`, [Actions #49964236088](https://github.com/ssikssik/ssikssik-pilot/actions/runs/49964236088))에서 경로 정규화 옵션(`SSIKSSIK_UPDATE_OUT`)으로 8개 빌드 구성을 재실행했다(31개 실행 파일).

- [검증 목록](../openpilot/system/manager/rust_runtime.py)의 `C4_APPLY_SCHEMA` 핀 12개 중 미변경 `obd`·`ccnc`·`buttons` 3종은 기존(`1ba670a05e`)과 비트 단위로 일치했고, 나머지 9종(`decoder`, `support`, `guidance`, `xiaoge`, `receiver`, `ipc`, `recording`, `webrtc`, `webcam`)을 갱신했다(`C4_PREV_APPLY_SCHEMA`·`C4_TIMING_SCHEMA` 보존).
- 별도 3회 대조 시험([Actions #49966715591](https://github.com/ssikssik/ssikssik-pilot/actions/runs/49966715591))에서 `4684b5c6ca`의 `ssikssik_stage_x264`(`mktemp -d .x264.XXXXXXXX`) 유무 및 서로 다른 `CARGO_TARGET_DIR`에 관계없이 `openpilot-loggerd`(`recording`)·`openpilot-webcam`(`webcam`) 4회 독립 빌드(`#49964236088` + `#49966715591` run1/run2/run3)의 ELF 바이너리와 번들 핀이 비트 단위로 100% 동일함(`/ssikssik/target/`·`.x264.` 문자열 잔존 0건)을 확인했다.
- 31개 실행 파일 전체 `ldd -r` 의존성 검사, `20.8-ssikssik-bt2` 모의 29개(+자식 실행기 2개) 개별 분리·복원(`0`·`8`·`9`·`17`·`27`·`28` → 29), [카탈로그 검사](tools/ssikssik_catalog.py) 및 런타임·업데이터 Python 회귀 시험(`126 passed, 2 skipped, 52 subtests`)을 통과했다. 이는 Linux ARM64 오프라인 검증이며 최신 빌드 기준 콤마 4 단독전원 실기 재시험과 운영 경로 전환은 별도다.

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
