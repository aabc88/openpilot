# JetLink Wi-Fi 승인 연동

[공동작업 #40](https://github.com/ssikssik/ssikssik-pilot/issues/40)의 2단계 기기 측 계약이다. `jetlinkd-rs`가 신뢰 지문과 일회성 전송을 관리한다. 3단계에서 `carrot-server`의 `rust/crates/ssikssik-server/src/jetlink_wifi.rs`가 HTTP 경로를 연결했다.

## 웹에서 호출하기

`carrot-server`는 이미 `openpilot-jetlink`를 사용한다. 아래 함수는 동기식이므로 HTTP 처리 스레드를 막지 않도록 별도 작업에서 호출한다. 웹에서 USB에 직접 접근하거나 Params를 쓰지 않는다.

```rust
use openpilot_jetlink::wifi::{self, Action, Request};

let view = wifi::request(Request { action: Action::View, peer: None });
```

`carrot-server`는 HTTP 요청이 도착한 시점에 `openpilot_jetlink::now_ns()`를 기록해 `wifi::request_issued(request, issued_ns)`로 넘긴다. 작업 스레드 대기와 Params 잠금 대기도 500ms 유효 시간에 포함된다.

- `GET /api/jetlink/wifi`는 `Action::View`로 상태만 읽는다. 응답은 성공한 `View`를 그대로 JSON으로 보낸다. 모든 응답에 `Cache-Control: no-store`를 적용한다.
- `POST`는 Python의 `api_jetlink_wifi`처럼 같은 출처와 `Sec-Fetch-Site`, JSON 형식, 1,024바이트 이하의 명시된 본문 길이, USB와 주차 조건을 확인한다. 본문에는 `action`과 `peer`가 모두 필요하다. 아래 네 동작만 허용한다. `view`는 POST에 허용하지 않는다.
- 지문은 소문자 16진수 64자 전체를 전달한다. 화면에 축약 표시한 값은 사용하지 않는다. 조회·버튼 클릭·오류 응답에서 네트워크 이름, 비밀번호, 내부 통신 데이터나 오류 원문을 반환하지 않는다.

| 동작 | Rust 값 | 요청의 peer | 결과 |
| --- | --- | --- | --- |
| find | `Action::Find` | `null` | 미등록 기기의 공개 지문만 조회한다. `search` 후 `confirm`이 되면 60초 동안 확인할 수 있다. |
| trust | `Action::Trust` | 현재 `confirm` 지문 | 신뢰만 저장한다. 전송은 시작하지 않는다. |
| sync | `Action::Sync` | 등록한 지문 | 새 확인값과 지문을 대조한 뒤 현재 연결된 WPA2 또는 WPA3 개인용 Wi-Fi 한 건만 암호화해 보낸다. |
| stop | `Action::Stop` | 직전 조회의 지문 또는 `null` | 대기 중인 승인과 전송을 취소하고 등록한 신뢰를 해제한다. 이미 기기로 넘어간 요청을 회수하거나 젯슨의 저장 설정을 지우지는 않는다. |

`View`에는 `enabled`, `editable`, `state`, `trusted`, `peer`만 있다. `search`는 처리 중이며, `sent`는 젯슨이 대기열 접수를 확인했다는 뜻이다. 실제 접속 성공 여부는 알 수 없다. `different`이면 신뢰 해제만 가능하다. `missing`, `unsupported`, `upgrade`, `failed`, `busy`에서는 원인을 확인한 뒤 사용자가 다시 요청해야 한다. `disconnected`에서는 표시하던 지문을 버린다. 화면은 GET만 주기적으로 갱신하며 POST를 자동으로 재시도하지 않는다.

| Rust 오류 | HTTP 응답 |
| --- | --- |
| `Fault::Invalid` | 400 |
| `Fault::Denied` | 403 |
| `Fault::Conflict` | 409 |
| `Fault::Expired` | 410 |
| `Fault::Unavailable` | 503 |

예외로 GET·HEAD에서 `Fault::Unavailable`이 나왔고 Params의 `SsikssikJetlinkUSB`가 `1`이 아니거나 없으면, Python `wifi_view`와 같은 `{"enabled":false,"editable":false,"state":"off","trusted":false,"peer":null}`을 200으로 반환한다. `jetlinkd-rs`는 USB 사용 설정이 켜져 있을 때만 실행되므로, 이렇게 해야 화면이 USB 설정 안내를 표시할 수 있다. USB 값을 읽지 못하거나 메모리 백엔드이면 503을 유지한다. POST의 오류는 바꾸지 않는다.

## 기기 측 동작과 검증

USB 사용 설정과 시동 OFF 상태가 명확하거나 주차 상태가 유효해야 한다. 주차 상태에서도 USB 사용 설정은 필수다. 기기 측 동작은 Jetson USB v3 연결이 준비되고 모델 추론 세션이 비어 있을 때만 진행한다. 다른 전송 방식과 구형 게시 기능은 사용하지 않는다.

같은 사용자로 실행한 로컬 서비스만 소켓에 접근한다. 연결이 바뀌거나 500ms 넘게 지연된 명령은 거절한다. 전송 요청은 12초 안에만 유효하다. 취소·추론 재개·USB 연결 해제·주차 조건 해제 시 미전송 요청을 무효화한다. 전송 직전에 지문과 허용 조건을 다시 확인한다.

`SsikssikJetlinkWifi`에는 공개 지문을 `rust_peer` 필드에만 저장한다. Python의 자동 재동기화 요청과 구분하며, 기존 Python 지문은 Rust에서 다시 확인해야 한다. 확인 대기와 전송 허가는 메모리에만 둔다. 재접속·재시작·기능 광고로는 전송을 시작하지 않는다.

ARM64 오프라인 빌드 환경에서 `openpilot-jetlink`의 라이브러리·실행 파일 시험과 `openpilot-ssikssik-server`의 라이브러리 시험을 실행한다. 3단계에서는 `rust/tools/ssikssik_wifi_screen.py`의 기존 404·405 전제를 모의 기기 계약에 맞게 바꾸고, 자동 POST가 없고 잘못된 지문이 거절되는지 확인한다. 모의 접수와 실제 기기 연결 결과는 따로 기록한다.
