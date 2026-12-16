# 만도님 Rust 공동작업 안내 (이관 보관)

> **분담 변경 안내 (2026-12-16)**: 기존 만도님 담당 영역(웹·UI·HUD·씩씩비전, 블랙박스·영상 공유, 블루투스 리모컨·음성·알림음·OBD 진단, 로그·업로드·네트워크) 전체가 통합 담당자(`ssikssik`, 작업 브랜치 `ssikssik-rust`)로 이관되었습니다. 아래 내용은 이관 전 후보 기록 참고용으로 보관합니다. 현재 기준은 [공통 분담표](TEAM.md)와 [공동작업 현황 #10](https://github.com/ssikssik/ssikssik-pilot/issues/10)을 확인하세요.

작업 브랜치는 [ssikssik-rust-sub](https://github.com/ssikssik/ssikssik-pilot/tree/ssikssik-rust-sub)입니다. 통합 대상은 `ssikssik-rust`입니다. 최초 기준은 `6e278fea1d`입니다.

## 처음 시작할 때

먼저 [공통 분담표](TEAM.md)와 [공동작업 현황 #10](https://github.com/ssikssik/ssikssik-pilot/issues/10)을 확인합니다. 아래 순서는 작업 후보입니다. 실제 착수 여부는 개별 이슈에서 확인하고, 다른 세션이 진행 중인 항목은 건너뜁니다.

저장소 읽기 권한이 있는 계정에서 새 폴더로 받습니다. 이미 작업 폴더가 있으면 해당 브랜치와 변경 사항부터 확인하세요.

```sh
git clone --branch ssikssik-rust-sub https://github.com/ssikssik/ssikssik-pilot.git ssikssik-rust-sub
cd ssikssik-rust-sub
git status -sb
python3 rust/tools/ssikssik_web_audit.py
```

이 폴더를 Codex에서 열고 아래 문장을 보내세요.

> AGENTS.md, rust/TEAM.md, rust/MANDO.md를 읽고 양쪽 원격 브랜치와 GitHub 이슈를 확인해 줘. 만도 담당 대기 항목 하나를 골라 이슈에 착수를 기록하고 Python과 Rust의 동작을 비교해 줘. 차이를 재현하면 수정하고 관련 테스트와 git diff --check를 실행해 줘. 통과한 파일만 커밋해서 origin의 ssikssik-rust-sub에 푸시하고 작업 이슈에 검증 결과와 커밋을 기록해 줘. 차량이나 젯슨에는 접속하지 마.

## 첫 PR · 모델 팝업에 마지막으로 확인한 서버 버전 표시

[작업 이슈 #9](https://github.com/ssikssik/ssikssik-pilot/issues/9)에서 착수와 완료를 기록합니다.

- [ ] `GET /api/egpu/model`의 `library.orin_server`가 현재 어떻게 생성되는지 실제 응답으로 확인합니다. 이미 일치하면 중복 구현 없이 회귀 테스트만 보완합니다.
- [ ] Python 기준은 `openpilot/selfdrive/ssikssik/server/features/egpu_model.py`의 `jetson_library`와 `openpilot/jetlink_update.py`의 `server_status`입니다. 같은 서버의 `tests/test_egpu_model.py`에서 `test_model_popup_returns_last_usb_version_without_a_live_probe`를 참고합니다.
- [ ] Rust는 `rust/crates/carrot-server/src/egpu_model.rs`와 `egpu_library.rs`부터 확인합니다. 공용 응답은 `rust/crates/ssikssik/src/lib.rs`의 웹 응답 부분만 다룹니다.
- [ ] 임시 데이터로 USB 켬과 끔, 저장한 버전 없음, 목표 버전과 일치 및 불일치 조건을 대조합니다. 켜져 있고 목표 버전과 같으면 버전과 `installed` 상태를 반환하고 꺼져 있으면 필드를 생략합니다. 버전 조회 때문에 USB 탐색이나 업데이트를 시작하지 않습니다.
- [ ] 웹 `openpilot/selfdrive/ssikssik/web/src/features/tools/egpu_model.js`의 표시 결과를 확인하고 PR에 테스트 결과와 남은 차이를 적습니다.

## 다음 작업 순서

- [ ] 모델 재검증 요청 `POST /api/egpu/model/retry-verification`의 입력 검사, 허용 조건, 오류 응답을 비교합니다.
- [ ] 블랙박스 공유·업로드 5개와 씩씩비전 진단 업로드 1개를 모의 저장소와 모의 전송으로 검증합니다. 실제 파일을 외부로 보내지 않습니다.
- [ ] JetLink Wi-Fi GET·POST 2개는 기존 기기 승인 절차와 연동 가능 여부부터 확인합니다. 자동 공유 금지 정책을 유지하고 통합 담당과 협의 후 구현합니다.
- [ ] 경로 조각만 발견된 11개와 변수 경로 28개를 서비스별로 나눠 메서드, 접근 제한, 응답을 비교합니다.
- [ ] 콤마 HUD 정차 유지 타이머, 씩씩비전 표시, 리모컨 입력, 음성·알림음, OBD 진단, 로그·업로드·네트워크 순으로 한 기능씩 비교합니다.

최초 정적 검사에서 경로 문자열 84개, 조각 11개, 대응 후보 없음 9개, 변수 경로 28개, 모델 필드 확인 필요 1개가 나왔습니다. 문자열 검사는 작업 후보를 찾는 용도입니다. 실제 동작은 요청과 응답으로 판정하세요.

## 검증과 통합

웹 서버 변경은 Rust 도구가 설치된 환경에서 아래 명령으로 확인합니다. 버전은 `rust/rust-toolchain.toml`을 따릅니다. 다른 모듈은 해당 패키지 테스트를 실행합니다.

```sh
(cd rust && cargo test --locked -p openpilot-carrot-server --lib)
python3 rust/tools/ssikssik_web_audit.py
git diff --check
git diff --cached --check
```

각 PR에 완료한 항목만 체크하고 관련 파일만 지정해 스테이징합니다. 환경 문제로 실행하지 못한 검증은 따로 기록합니다. 원격 쓰기 권한이 필요하면 저장소 관리자에게 GitHub 사용자명을 알려 주세요. [통합 PR 만들기](https://github.com/ssikssik/ssikssik-pilot/compare/ssikssik-rust...ssikssik-rust-sub?expand=1)에서 대상 브랜치를 확인합니다. 통합과 배포는 저장소 담당자가 진행합니다.
