# 다른 차량에 순정 CAN 기능 추가하기

[profiles.py](profiles.py)의 `STOCK_CAN_PROFILES`에 차량의 `CarParams.carFingerprint`를 키로 등록하세요. 물체, 내비 곡률, HUD 차선은 각각 선택할 수 있습니다. 공통 차량 인터페이스가 등록된 수신기를 시작합니다.

예를 들어 같은 ccNC 물체 메시지를 물리 CAN 1번에서 받는 차량이라면, 아래처럼 물체 수신만 등록할 수 있습니다. 키는 실제 차량의 식별자로 바꾸세요.

```python
from dataclasses import replace

# profiles.py에서 STOCK_CAN_PROFILES를 선언한 다음 등록하는 예
STOCK_CAN_PROFILES["YOUR_CAR_FINGERPRINT"] = StockCanProfile(
  display_icons=replace(CCNC_DISPLAY_ICONS, bus=1, dedicated_rx=True),
)
```

| 기능 | 차량 로그와 DBC에서 확인할 값 |
| --- | --- |
| 물체 | 메시지 이름과 버스, 구역별 종류·앞뒤 거리·좌우 거리 신호. 거리 신호는 미터이며, 다른 종류 표기는 `kind_overrides`로 연결합니다. 결과는 `carState.stockDisplayIcons`에서 0.1m 단위로 읽습니다. |
| 순정 내비 곡률 | PROSHORT 레이아웃의 DBC 메시지, 수신 주소와 경로 번호, 구간 길이 단위, 반경 환산식과 검증 범위를 지정합니다. `carState.stockNaviCurves`에 수신 원본을 기록하고, 등록된 차량은 환산된 반경·전체 구간 유지·조건부 분기 램프 곡률을 연결하며 당근웹 `ej > 순정 내비 커브 감속`(`StockNaviCurve*`)에서 사용 여부·감속 시작 거리(m)·속도 비율·감속 강도·완료 여유·MPP·램프 연동·모든 도로 허용·비전 `vturn` 대체를 조절합니다. 희소 세그먼트(`0x4B9` 등)를 쓰는 차량은 `segment_address`·`position_address`·`stub_address`를 함께 지정할 수 있습니다. |
| HUD 차선 | 기존 현대·기아·제네시스 ccNC 표시 경로를 사용하는 차량에서 차선 메시지·버스·판정값·표시 코드를 지정합니다. 당근웹의 **CCNC 계기판 순정형 표시**로 사용하고, 앞유리에 그려지는 모양은 해당 차량에서 확인하세요. |
| 순정 카메라 차선 위치 | `lane_geometry`에 물리 버스, DBC 메시지와 카운터, 좌우 품질·위치 신호, 허용 품질값과 센서의 측정 한계를 지정합니다. 선택적으로 `heading_signals`·`curvature_signals`를 지정하면 10m 전방 차선 형상 대조(`leftShapeValid`/`rightShapeValid`)도 함께 제공합니다. `carState.stockLaneGeometry`는 차체 부근 차선의 횡방향 위치를 미터 단위로 제공하며, 왼쪽은 음수·오른쪽은 양수입니다. 수신 시각 `receivedMonoTime`이 0이면 데이터가 없거나 만료된 상태입니다. |

버스 번호는 차량에 연결된 Panda의 물리 채널입니다. 여러 Panda를 쓸 때의 오프셋은 공통 코드가 더합니다. 물체나 HUD 입력을 기존 차량 파서가 이미 읽으면 기본값을 사용하고, 별도로 읽어야 하면 `dedicated_rx=True`를 지정하세요. 별도 수신기는 차량의 CAN 정상 판정에 참여하지 않습니다.

최소거리 클램프는 [차량별 클램프 프로필](../../../../openpilot/selfdrive/controls/lib/lane_boundary_profiles.py)에 차선 거리, 도로 경계 거리, 강도를 등록합니다. 순정 CAN 기능과 별도로 사용할 수 있습니다.

차종에서 순정 차선의 좌우 부호와 품질값을 검증한 뒤 클램프 프로필에 `check_boundary_context=True`를 지정하면 순정 카메라와 모델의 차선 위치를 대조합니다. `heading_signals`·`curvature_signals`까지 검증된 차종은 차체 부근과 10m 전방 형상을 함께 비교해, 두 카메라가 같은 차선을 추적하다가 순정 차선은 안정적인데 모델 차선만 차체 부근 또는 10m 전방에서 안쪽으로 튀면 해당 방향의 차선 보정을 잠시 쉽니다. 감지된 도로 가장자리는 계속 사용합니다.
