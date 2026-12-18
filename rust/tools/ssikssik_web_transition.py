"""Exercise Python → Rust → Python on one loopback port with synthetic state.

Run on an isolated Linux test host as for ssikssik_web_offline.py. Requires
aiohttp for the original web-settings handler. Never starts a manager or the
full Python hardware service registry.
"""
import argparse
import http.client
import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import closing, contextmanager
from pathlib import Path

from ssikssik_web_offline import ROOT, check_host, copy_assets, require

HOST = "127.0.0.1"


def python_server(port):
  from aiohttp import web
  # Register only the original route. The package initializer otherwise
  # eagerly imports the radio, vehicle and other hardware adapters.
  path = ROOT / "openpilot/selfdrive/ssikssik/server/features/web_settings.py"
  spec = importlib.util.spec_from_file_location("openpilot.selfdrive.ssikssik.server.features.web_settings", path)
  feature = importlib.util.module_from_spec(spec)
  spec.loader.exec_module(feature)
  app = web.Application()
  feature.register(app)
  web.run_app(app, host=HOST, port=port, print=None)


def environment(root):
  return {"HOME": str(root), "PATH": "/usr/bin:/bin", "PYTHONPATH": str(ROOT), "PYTHONDONTWRITEBYTECODE": "1",
          "OPENPILOT_ROOT": str(root), "BASEDIR": str(root), "SIMULATION": "1", "OPENPILOT_PREFIX": root.name,
          "PARAMS_ROOT": str(root / "params"), "CARROT_DATA_DIR": str(root / "carrot"),
          "JETLINK_MODEL_CACHE": str(root / "cache"), "CARROT_BIG_MODEL_DIR": str(root / "models")}


def web_settings(port, data=None):
  with closing(http.client.HTTPConnection(HOST, port, timeout=4)) as conn:
    conn.request("GET" if data is None else "POST", "/api/web_settings",
                 None if data is None else json.dumps(data), {"Content-Type": "application/json"})
    reply = conn.getresponse()
    result = json.loads(reply.read())
    require(reply.status == 200 and result["ok"], "web settings request failed")
    return result["settings"]


def free_port():
  with socket.socket() as sock:
    sock.bind((HOST, 0))
    return sock.getsockname()[1]


@contextmanager
def running(argv, env, port):
  with tempfile.TemporaryFile() as log:
    proc = subprocess.Popen(argv, cwd=env["HOME"], env=env, stdout=log, stderr=log)
    try:
      for _ in range(100):
        if proc.poll() is not None:
          log.seek(0)
          raise RuntimeError(f"failed startup: {log.read()[-700:]!r}")
        try:
          web_settings(port)
          break
        except ConnectionRefusedError:
          time.sleep(.05)
      else:
        raise TimeoutError("startup")
      yield proc
    finally:
      if proc.poll() is None:
        proc.terminate()
        try:
          proc.wait(timeout=6)
        except subprocess.TimeoutExpired:
          proc.kill()
          proc.wait()
          raise
    with socket.socket() as sock:
      require(sock.connect_ex((HOST, port)) != 0, "port retained by old service")


def check_state(port, expected, phase):
  actual = web_settings(port)
  changed = sorted(key for key in set(actual) | set(expected)
                   if key not in actual or key not in expected or actual[key] != expected[key]
                   or type(actual[key]) is not type(expected[key]))
  require(not changed, f"{phase}: changed fields {changed}")


def transition(root, binary):
  copy_assets(root)
  port = free_port()
  env = environment(root)
  native = [binary, "--host", HOST, "--port", str(port)]
  original = [sys.executable, Path(__file__).resolve(), "--python-server", str(port)]
  state = root / "carrot/state/web_settings.json"

  def duplicate():
    before = state.read_bytes()
    unused = root / "failed-start-params"
    attempt = subprocess.run(native, env={**env, "PARAMS_ROOT": str(unused)}, cwd=root,
                             capture_output=True, timeout=6)
    require(attempt.returncode != 0 and b"Address already in use" in attempt.stderr, "expected port conflict")
    require(not unused.exists(), "failed bind initialized a Params namespace")
    require(before == state.read_bytes(), "failed startup modified settings")

  with running(original, env, port):
    old = web_settings(port, {"web_language": "ko", "mini_hud_enabled": True,
                              "web_sound_enabled": True, "web_sound_volume": 0.42})
    require(old["web_language"] == "ko" and old["mini_hud_enabled"], "Python did not save test state")
    duplicate()
    check_state(port, old, "Python service no longer owns the port")
  with running(native, env, port) as rust:
    check_state(port, old, "Rust startup lost Python settings")
    updated = web_settings(port, {"web_language": "en", "mini_hud_enabled": False})
    require(updated["web_language"] == "en" and not updated["mini_hud_enabled"], "Rust did not save state")
    require(updated["web_sound_enabled"] and updated["web_sound_volume"] == "0.42", "sound not preserved")
    duplicate()
    # Leave a request in flight. It must neither persist nor be replayed by
    # the replacement service when the previous process dies.
    with socket.create_connection((HOST, port), timeout=3) as sock:
      sock.sendall(b'POST /api/web_settings HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n'
                   b'Content-Length: 80\r\n\r\n{"web_language":"zh"}')
      rust.kill()
      require(rust.wait(timeout=5) == -9, "unexpected crash status")
      try:
        require(sock.recv(1) == b"", "incomplete request returned data")
      except ConnectionResetError:
        pass
  with running(native, env, port):
    check_state(port, updated, "stale input after Rust restart")
  with running(original, env, port):
    check_state(port, updated, "Python fallback lost Rust settings")
  print(f"PASS: {len(updated)} settings, two port conflicts, crash, restart and fallback")


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("binary", type=Path, nargs="?")
  parser.add_argument("--python-server", type=int, help=argparse.SUPPRESS)
  args = parser.parse_args()
  check_host()
  if args.python_server:
    python_server(args.python_server)
  elif args.binary:
    with tempfile.TemporaryDirectory() as temp:
      transition(Path(temp), args.binary.resolve(strict=True))
  else:
    parser.error("path to openpilot-ssikssik-server is required")


if __name__ == "__main__":
  main()
