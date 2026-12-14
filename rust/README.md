# ssikssik-pilot Rust 개발 브랜치

[씩씩파일럿 main `db903b2817`](https://github.com/ssikssik/ssikssik-pilot/commit/db903b28177dcd9d335818fbb2afea05373d6ac0)에 Rust 실행 코드와 비교 도구를 추가했습니다. 콤마 4의 실행 관리는 기존 Python 매니저가 맡습니다. 브랜치를 받거나 빌드하는 것만으로 차량 동작이 바뀌지 않습니다.

| 범위 | 현재 동작 |
| --- | --- |
| 로그·통계 | `logmessaged`, `proclogd`, `statsd`를 함께 Rust로 선택할 수 있습니다. 시작 조건과 서비스 이름은 유지됩니다. |
| EV4 조향·가감속·차로변경·추월 | 기존 씩씩파일럿을 사용합니다. Rust 후보는 오프라인 비교용입니다. EV4 조향각 한도는 ±175°입니다. |
| vNAVI·ATC·경로 안내·화면·웹·블루투스 | 기존 경로를 유지합니다. OS 전환은 씩씩파일럿의 기존 실행기가 담당합니다. |
| 젯링크 | 기존 모델 목록과 전환 방식은 유지합니다. Rust 후보에서 N16 기본형, KR v5, KR v8 엔진 식별을 구분합니다. 전체 모델의 Rust 추론은 검증하지 않았습니다. |

## ARM64 Linux에서 빌드

Ubuntu 24.04 ARM64 기준으로 Python 3, Git, curl, zstd, GNU tar, GCC와 G++ 13, CMake, pkg-config, flock, LLVM과 libclang 18이 필요합니다. 저장소 루트에서 실행합니다.

```bash
rust/tools/ssikssik_build.sh services
sha256sum -c rust/bin/ssikssik-services.sha256
```

첫 빌드에서 고정한 두 SDK 파일을 받아 SHA-256을 대조합니다. 이미 받은 파일은 `device-inputs/sdk.tar.zst.000`과 `device-inputs/sdk.tar.zst.001`에 둘 수 있습니다. 기본 캐시는 `~/.cache/ssikssik-rust`입니다. `OPENPILOT_BUILD_STORE`로 위치를 바꿀 수 있습니다. Cargo는 SDK의 Rust 1.94와 잠금 파일을 사용해 오프라인으로 컴파일합니다.

- `services`는 진단 서비스 3개를 빌드합니다.
- `all`은 [전체 빌드 목록](ci/runtime/build-args.json)을 컴파일합니다. 실행 폴더에 복사하는 것은 같은 진단 서비스 3개뿐입니다.
- `test`는 진단 서비스, EV4, 젯링크와 주행 판단 관련 패키지 15개의 라이브러리 테스트를 실행합니다.
- `replay`는 EV4 차로변경 비교용 `desire_replay` 실행 파일 경로를 출력합니다.

빌드 도구는 OS·판다·CPU 설정을 변경하지 않습니다. 실행 파일과 SDK는 Git에 포함하지 않습니다. 원본의 `device_build.sh`는 이 브랜치의 빌드 경로에서 사용하지 않습니다.

## 선택 조건과 복귀

매니저 시작 시 `SSIKSSIK_RUST=1`을 명시한 경우에만 검사합니다. 콤마 4, ARM64 Linux, AGNOS 20.8 또는 씩씩파일럿 bt1·bt2와 빌드 메타데이터가 필요합니다. 매니저는 실행 파일 형식·실행 권한·체크섬과 cereal 메시지 및 서비스 정의를 검사합니다. 이 체크섬은 파일 변경 감지용입니다. 신뢰할 수 있는 소스에서 직접 빌드한 파일만 사용하세요.

검사에 실패하거나 변수를 해제하면 매니저가 시작될 때 세 서비스 모두 Python을 사용합니다. 실행 중 자동 교체는 하지 않습니다. 회귀 시험은 차량과 분리한 환경에서 진행하세요. 실기 부팅, 실제 젯슨 연결과 도로 주행은 검증하지 않았습니다.

## EV4 오프라인 비교

같은 [시험 설정](tools/ssikssik_ev4.json)으로 Python과 Rust의 차로변경 상태·방향, 모델에 요청하는 동작, 자동 방향지시등, 지시등 유지 방향을 비교합니다. 실제 주행 때의 모든 사용자 설정을 복원한 시험은 아닙니다. 차량 제어 출력과 운전자 반응을 재현하지 않습니다.

`db903b2817` 기준으로 EV4 로그 609개를 시간 순서가 이어진 44개 구간으로 묶었습니다. 끝부분이 잘린 로그 9개는 읽을 수 있는 부분만 포함했습니다. 초기 입력이 부족한 42프레임을 제외하고 **717,549프레임 중 16,460프레임(2.29%)**에서 한 항목 이상 달랐습니다. 44개 구간 중 24개에서 모든 비교 항목이 일치했습니다.

| 비교 항목 | 불일치 프레임 |
| --- | ---: |
| 차로변경 상태 | 11,207 |
| 차로변경 방향 | 12,440 |
| 모델에 요청하는 동작 | 10,831 |
| 자동 방향지시등 | 4,469 |
| 지시등 유지 방향 | 0 |

한 프레임에서 여러 항목이 달라질 수 있습니다. 불일치 중 7,036프레임은 분기 진입 준비 신호가 있었습니다. 이 신호와 불일치 사이의 인과관계는 확인하지 못했습니다. 차이가 난 프레임은 모두 기록상 조향 보조가 활성화된 구간에 있었습니다. 이 결과만으로 두 구현의 주행 안전성을 판단할 수 없어 Rust의 주행 판단을 실행 경로에 넣지 않았습니다.

연속 구간별로 Python 기준 파일과 같은 입력을 사용합니다. 기준 파일은 한 줄에 모델 시각(나노초), 상태, 방향, 요청, 지시등, 유지 방향, 조향 활성 여부를 정수로 기록합니다. 센서 시각 순으로 정렬된 압축 해제 Cap’n Proto 이벤트 파일을 사용하세요. 각 묶음의 시작에 `KIA_EV4` 차량 식별 메시지가 필요합니다. 모델 프레임마다 직전 `carState`, `carControl`, `radarState`, `carrotMan`, `carrotNavi`를 유지한 기술 데이터만 입력합니다. 기록된 자동 방향지시등이 운전자 입력으로 다시 잡히지 않도록 양쪽에서 같은 1초를 제외합니다. Python 기준 도구는 별도 프로세스에서 고정 설정을 사용합니다. 실제 차량 파라미터를 읽거나 변경하지 않습니다.

```bash
set -o pipefail
replay=$(rust/tools/ssikssik_build.sh replay)
python3 -m rust.tools.ssikssik_reference segment0.bin segment1.bin > python_trace.txt
"$replay" rust/tools/ssikssik_ev4.json segment0.bin segment1.bin | python3 rust/tools/ssikssik_compare.py python_trace.txt
python3 -m unittest openpilot.system.manager.test.test_rust_runtime rust.tools.test_ssikssik_compare
```

입력이 비거나 프레임 수와 시각이 일치하지 않으면 검사를 중단합니다. 결과에 차이가 있으면 해당 항목별 건수와 중복을 제외한 프레임 수를 출력하고 종료 코드 1을 반환합니다. 원본 주행 로그와 개인 데이터는 배포하지 않습니다.

## 개발 기여와 출처

- **bin9208, ajouatom 및 CarrotPilot 기여자**의 [carrot-rust-dev 소스](https://github.com/ajouatom/openpilot/tree/dc2179ef31dc07d33ea692b7002702c76799b4b5/rust)에서 Rust 워크스페이스, 도구 및 빌드 목록을 가져왔습니다. [원본 개발 기록](https://github.com/ajouatom/openpilot/blob/dc2179ef31dc07d33ea692b7002702c76799b4b5/rust/README.md)과 `port-status.json`은 원본 프로젝트 기준입니다.
- **ssikssik**의 [carrot-rust-ssikssik](https://github.com/ssikssik/openpilot/tree/4a2768c1267b79b8afe81d9edf4633388dfeae99/rust)에서 EV4와 주행 로그 비교 관련 코드를 통합했습니다. 이 브랜치에서는 메시지 번호, 설정, 콤마 4 실행 조건, N16 모델 식별과 진단 서비스 선택을 씩씩파일럿에 맞췄습니다.
- **comma.ai와 openpilot 기여자**의 [라이선스](../LICENSE) 및 개별 의존성의 라이선스가 적용됩니다. [전체 기여자 안내](../README.md)를 참고하세요.
