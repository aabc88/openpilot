"""Additional C4 services that can be exercised on an isolated Linux host."""
from typing import NamedTuple


class Bundle(NamedTuple):
  services: dict[str, str]
  pin: str
  libraries: tuple[str, ...] = ()


FFMPEG = ("libavcodec.so.60", "libavformat.so.60", "libavutil.so.58", "libswscale.so.7",
          "libswresample.so.4", "libvpx.so.9", "libx264.so.164")
CAPTURE = ("libopencv_videoio.so.413", "libopencv_imgcodecs.so.413", "libopencv_imgproc.so.413", "libopencv_core.so.413")
OFFLINE = {
  "receiver": Bundle({"ssikssik_navi": "openpilot-ssikssik-navi"}, "f4b59620d80ca257b928596cac17ce9e6683230956e71832d0053f97ce80cfd1"),
  "buttons": Bundle({"ssikssik_bluetooth": "openpilot-bluetoothd"}, "274f170bc86613a13b0d46eb7ae869728165b4208d284660a3d3ef7dcee3b599"),
  "ipc": Bundle({"bridge": "bridge"}, "ea23fc2aeeac9021e5d9849ee2690b8936c1489ba18f2d0c14ab20aaae5f588e"),
  "recording": Bundle({"loggerd": "openpilot-loggerd"}, "4ba3afd77f5687b459bcafc527bea9a44908c6f57ddb698e71dc8c9514c12a0c", FFMPEG),
  "webrtc": Bundle({"webrtcd": "openpilot-webrtcd", "ssikssik_webrtcd": "openpilot-ssikssik-webrtcd"},
                   "c9c36a388a9818484d265b50de822e069f820fa1bbf763229608aaf27c85a857", FFMPEG),
  "webcam": Bundle({"webcamerad": "openpilot-webcam"}, "0bf45951b1a44eaf9a376ed6dccefb3254a2c9f03a6b0447b58f243e09812a2e", FFMPEG + CAPTURE),
}
