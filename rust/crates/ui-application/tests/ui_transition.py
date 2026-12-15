"""Exercise UI replacement on an isolated Linux builder with Xvfb and no system bus.

Run in a temporary IPC/mount and loopback-only network namespace:
  dbus-run-session -- xvfb-run -a python3 rust/crates/ui-application/tests/ui_transition.py /path/to/openpilot-ui

STARTUP_UI_RAYLIB_ROOT must be the same locked comma-deps-raylib install used
for the desktop build. The Python side runs ui.py's main loop with mock inputs
and a small raylib window, not the Python product UI or its hardware adapters.
"""
import ctypes
import os
import runpy
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[4]
KEYS = ("IsMetric", "LanguageSetting", "ShowDateTime")


def require(condition, message):
  if not condition:
    raise RuntimeError(message)


def desktop_library(directory):
  # Wrap the pinned desktop archive in the same loader ABI as the native UI.
  archive = Path(os.environ["STARTUP_UI_RAYLIB_ROOT"]) / "lib/libraylib_desktop.a"
  library = directory / "desktop.so"
  source = directory / "display.c"
  source.write_text("""
#include <X11/Xlib.h>
const char *openpilot_startup_ui_raylib_contract(void) {
  return "comma-deps-raylib-6.0.0.1.post103";
}
static int window_closed(Display *d, XErrorEvent *err) { return 0; }
int visible_windows(void) {
  static Display *d;
  if (!d) {
    d = XOpenDisplay(NULL);
    if (!d) return -1;
    XSetErrorHandler(window_closed);
  }
  Window root, parent, *children = NULL;
  unsigned count;
  if (!XQueryTree(d, DefaultRootWindow(d), &root, &parent, &children, &count)) return -1;
  int visible = 0;
  for (unsigned i = 0; i < count; ++i) {
    XWindowAttributes a;
    if (XGetWindowAttributes(d, children[i], &a) && a.map_state == IsViewable &&
        a.width >= 100 && a.height >= 60) ++visible;
  }
  if (children) XFree(children);
  return visible;
}
""")
  subprocess.run(["cc", "-shared", "-fPIC", "-o", library, source, "-Wl,--whole-archive", archive,
                  "-Wl,--no-whole-archive", "-lm", "-ldl", "-lpthread", "-lX11", "-lGL"], check=True)
  return library


def preferences():
  directory = Path(os.environ["PARAMS_ROOT"]) / os.environ["OPENPILOT_PREFIX"]
  return {key: (directory / key).read_bytes() for key in KEYS}


def python_ui():
  native = ctypes.CDLL(os.environ["STARTUP_UI_RAYLIB_LIBRARY"])
  calls = []

  class Gui:
    def big_ui(self):
      return False

    def init_window(self, title):
      native.InitWindow(536, 240, title.encode())
      require(native.IsWindowReady(), "fixture window unavailable")

    def render(self):
      for _ in range(2):
        native.BeginDrawing()
        yield True
        native.EndDrawing()

  def stub(name, **fields):
    sys.modules["openpilot." + name] = SimpleNamespace(**fields)

  stub("system.hardware", HARDWARE=None, TICI=False)
  stub("common.realtime", set_core_affinity=lambda _: None)
  stub("common.display_scheduling", DisplayScheduler=lambda *_a, **_k: SimpleNamespace(update=lambda *_x, **_y: None))
  stub("selfdrive.ui.ssikssik_ui_sched", ensure_ui_sched_other=lambda: None)
  stub("system.ui.lib.application", gui_app=Gui())
  stub("selfdrive.ui.layouts.main", MainLayout=lambda: None)
  stub("selfdrive.ui.mici.layouts.main", MiciMainLayout=lambda: None)
  stub("selfdrive.ui.ui_state", ui_state=SimpleNamespace(started=False, update=lambda: calls.append("update")))
  stub("selfdrive.ui.impact_dashcam", ImpactDashcamPrompt=lambda: SimpleNamespace(render=lambda: calls.append("prompt")))
  try:
    runpy.run_path(str(ROOT / "openpilot/selfdrive/ui/ui.py"), run_name="__main__")
    require(calls == ["update", "prompt"] * 2, "duplicate or missing Python callbacks")
    require(preferences()["IsMetric"] == b"1", "saved units missing on fallback")
    input()
  finally:
    native.CloseWindow()


def exercise(binary, library):
  native = ctypes.CDLL(str(library))
  saved = preferences()
  require(native.visible_windows() == 0, "expected a fresh Xvfb display")
  for stage in ("python", "bad-scale", "crash", "restart", "fallback"):
    legacy = stage in ("python", "fallback")
    command = [sys.executable, __file__, "--fixture"] if legacy else [binary, "--source-root", ROOT]
    env = dict(os.environ, SCALE="0" if stage == "bad-scale" else "0.7", PROFILE_RENDER="0" if stage == "crash" else "8")
    with tempfile.TemporaryFile() as log:
      child = subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=log, stderr=log)
      try:
        deadline = time.monotonic() + 20
        peak = 0
        while child.poll() is None:
          require(time.monotonic() < deadline, f"{stage} timed out")
          count = native.visible_windows()
          require(count in (0, 1), f"{stage} has {count} windows")
          peak = max(peak, count)
          if legacy and count:
            child.communicate(b"\n", timeout=8)
          if stage == "crash" and count:
            time.sleep(1)
            require(child.poll() is None and native.visible_windows() == 1, "premature Rust exit")
            child.kill()
            child.wait(timeout=5)
          time.sleep(0.02)
      finally:
        if child.poll() is None:
          child.kill()
          child.wait()
        child.stdin.close()
      log.seek(0)
      output = log.read()
      expected = {"bad-scale": 1, "crash": -signal.SIGKILL}.get(stage, 0)
      require(child.returncode == expected, f"{stage} exit {child.returncode}, expected {expected}")
      require(peak == int(stage != "bad-scale") and native.visible_windows() == 0, f"{stage} window lifetime")
      require(preferences() == saved, f"{stage} changed saved preferences")
      if stage == "bad-scale":
        require(b"SCALE" in output, "unexpected startup failure")
      if stage == "restart":
        require(output.count(b"Rendered 8 frames") == 1, "render loop did not complete exactly once")
      print(f"{stage} exit={expected} peak={peak} remaining=0 preferences=unchanged")


def main():
  require(os.geteuid() != 0 and {name for _, name in socket.if_nameindex()} == {"lo"}, "isolated non-root test host required")
  require(not any(Path(p).exists() for p in ("/TICI", "/AGNOS", "/data/openpilot")), "desktop test hosts only")
  require(len(sys.argv) == 2 and os.environ.get("DBUS_SESSION_BUS_ADDRESS"), "use dbus-run-session with a private Xvfb display")
  if sys.argv[1] == "--fixture":
    python_ui()
    return
  with tempfile.TemporaryDirectory() as folder, tempfile.TemporaryDirectory(prefix="msgq_rust-probe-ui-", dir="/dev/shm") as queue:
    root = Path(folder)
    library = desktop_library(root)
    prefix = Path(queue).name.removeprefix("msgq_")
    os.environ.update(HOME=folder, PARAMS_ROOT=str(root / "params"), OPENPILOT_PREFIX=prefix, BIG="0",
                      STARTUP_UI_RAYLIB_LIBRARY=str(library), LIBGL_ALWAYS_SOFTWARE="1", API_HOST="http://127.0.0.1:1",
                      DBUS_SYSTEM_BUS_ADDRESS=os.environ["DBUS_SESSION_BUS_ADDRESS"])
    settings = root / "params" / prefix
    settings.mkdir(parents=True)
    for key, data in zip(KEYS, (b"1", b"main_ko", b"2"), strict=True):
      (settings / key).write_bytes(data)
    exercise(Path(sys.argv[1]).resolve(strict=True), library)


if __name__ == "__main__":
  main()
