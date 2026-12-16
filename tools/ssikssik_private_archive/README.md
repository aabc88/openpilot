# 내 콤마의 주행 로그 자동 보관

한 번 등록하면 콤마가 기존 로그 전송 기능으로 NAS에 직접 보냅니다. Mac이나 별도 서버가 필요하지 않습니다.
같은 브랜치를 쓰는 미등록 기기는 자동 전송을 시작하지 않으며 기존 기기 저장과 공간 정리 방식을 유지합니다.

## 처음 한 번 설정하기

1. NAS의 기존 `ssikssik-upload` 프로젝트에서 진행 중인 전송이 끝날 때까지 기다립니다.
   DSM Container Manager에서 **기존 프로젝트의 YAML 구성**을 [수신기 파일](../ssikssik_upload_server/compose.filestation.yml)로
   갱신해 다시 배포합니다. 기존 프로젝트 경로, 비공개 `./logs` 폴더, 볼륨과 역방향 프록시는 그대로 두세요.
   프로젝트를 삭제하거나 볼륨을 정리하지 마세요. [배포 안내](../../docs/ssikssik_web_upload.md#dsm-deployment-with-direct-file-station-storage)
2. 콤마에는 이 변경이 포함된 버전과 새 로그 정리 프로그램이 실행되고 있어야 합니다. 주행을 종료하고
   콤마의 전원과 인터넷이 연결된 상태에서 다음 명령으로 등록 코드를 확인합니다. 이 명령은 파일을 보내거나 설정을 바꾸지 않습니다.

   ```sh
   cd /data/openpilot
   export PYTHONPATH=/data/openpilot/pydeps:/data/openpilot
   /usr/local/venv/bin/python -B -m tools.ssikssik_private_archive.worker --registration-code
   ```

3. NAS의 `docker/ssikssik-upload/logs/ssikssik-archive-owner.sha256` 파일에 표시된 소문자 64자리 코드 한 줄만 저장합니다.
   추가 확장자나 공백을 넣지 마세요. 기존 코드가 있으면 등록 대상을 먼저 확인하세요.
   등록 파일과 기기 정보는 개인용입니다. 공개 저장소나 공유 링크에 올리지 마세요.
4. 부팅 후 90초 이상, 주행 종료 후 60초 이상 지난 상태에서 같은 콤마 셸에서 아래 명령을 실행합니다.
   NAS가 등록 코드와 검증 기능을 확인해야 등록됩니다. 등록 완료 후 다음 콤마 재시작부터 자동으로 동작합니다.

   ```sh
   /usr/local/venv/bin/python -B -m tools.ssikssik_private_archive.worker --enable
   ```

## 전송과 삭제 확인

- 주행 종료 상태가 60초 이상 유지되면 약 30초 간격으로 완료된 구간을 찾습니다. 전송 가능한 인터넷 연결을 사용하므로
  모바일 데이터 비용이 발생할 수 있습니다. 재시동 시 전송과 삭제를 중단하고 다음 주행 종료 후 남은 파일을 확인합니다.
- `rlog.zst`와 `qlog.zst`가 모두 있고 기록이 끝난 구간에서 `qcamera.ts`와 저장된 `fcamera.hevc`, `ecamera.hevc`,
  `dcamera.hevc`도 함께 보냅니다. 녹화 중인 파일, 형식이 다른 구간, 잠금 파일이나 모르는 파일이 있는 구간은 남깁니다.
  부팅·오류 진단 폴더는 기존 정리 정책을 따릅니다.
- NAS의 `docker/ssikssik-upload/logs/archive/` 아래 기기별 폴더에 원본을 보관합니다. 공개 링크는 만들지 않습니다.
  모든 파일을 NAS에서 다시 읽어 크기와 SHA-256을 비교하고 콤마 원본을 다시 검사한 후 일치한 구간만 기기에서 지웁니다.
  기존 파일과 내용이 다르면 덮어쓰지 않습니다. 콤마에서 `/tmp/ssikssik-private-archive.log`로 처리 결과를 확인할 수 있습니다.
- 기본 한도는 수동 전송과 합쳐 기기당 하루 1 GiB, 파일당 512 MiB입니다. 하루 한도가 차면 한국 시간 다음 오전 9시 이후
  다시 시도합니다. 전원이나 인터넷이 끊기면 다시 연결된 주행 종료 상태에서 이어서 처리합니다.
- **미검증 주행 원본은 공간이 부족해도 자동 정리하지 않습니다.** 여유 공간이 7% 미만이면 주행 보조 진입이 제한될 수 있습니다.
  백업이 오래 밀리면 NAS 연결, 한도와 양쪽의 남은 용량을 확인하세요.
- 전송을 중단하려면 먼저 NAS 등록 파일의 이름을 바꿉니다. 콤마에서 원본 보호까지 해제하려면 미전송 자료를 별도로
  확인한 뒤 `/data/ssikssik-private-archive/owner.sha256`의 이름을 바꾸세요. 이때부터 기본 공간 정리 정책이 다시 적용됩니다.
