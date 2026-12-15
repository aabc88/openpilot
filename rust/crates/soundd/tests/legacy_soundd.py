"""One offline Python owner of the test chime, without sounddevice or device imports."""
import ast
from pathlib import Path
import runpy
import sys
from types import SimpleNamespace
import wave

import numpy as np


def main():
  ui = Path(__file__).resolve().parents[4] / "openpilot/selfdrive/ui"
  path = ui / "soundd.py"
  # Only load playback and WAV routines. Importing soundd would open real Params
  # at module scope, before we can supply the isolated settings.
  tree = ast.parse(path.read_text())
  names = {"Soundd", "linear_resample", "read_sound_file", "dm_warning_volume", "sound_asset_dir_for_language"}
  constants = {"MIN_VOLUME", "MAX_VOLUME", "SAMPLE_RATE"}
  sounds = next(node for node in tree.body if isinstance(node, ast.AnnAssign) and node.target.id == "sound_list")
  index = next(i for i, key in enumerate(sounds.value.keys) if key.attr == "prompt")
  sounds.value.keys = [sounds.value.keys[index]]
  sounds.value.values = [sounds.value.values[index]]
  tree.body = [node for node in tree.body if node is sounds or getattr(node, "name", None) in names
               or (isinstance(node, ast.Assign) and getattr(node.targets[0], "id", None) in constants)]
  cls = next(node for node in tree.body if isinstance(node, ast.ClassDef))
  cls.body = [method for method in cls.body if isinstance(method, ast.FunctionDef) and method.name in {"get_sound_data", "update_alert"}]
  scope = dict(np=np, wave=wave, AudibleAlert=SimpleNamespace(none=0, prompt=6))
  exec(compile(tree, str(path), "exec"), scope)
  filename, _, volume = scope["sound_list"][6]
  params, assets = map(Path, sys.argv[1:])
  language = scope["sound_asset_dir_for_language"]((params / "SoundLanguageSetting").read_bytes())
  packs = runpy.run_path(str(ui / "sound_packs.py"))
  selected = packs["resolve_sound_pack_override"](assets, language, filename,
                                                 int((params / "SoundTtsPack").read_text()),
                                                 int((params / "SoundChimePack").read_text()))
  assert selected
  sound = scope["Soundd"].__new__(scope["Soundd"])
  sound.loaded_sounds = {6: scope["read_sound_file"](selected, volume)}
  sound.current_alert, sound.current_alert_type, sound.current_sound_frame, sound.current_volume = 0, "", 0, scope["MIN_VOLUME"]
  assert not sound.get_sound_data(4096).any()
  sound.update_alert(6)
  block = sound.get_sound_data(4096)
  assert block.any()
  sound.update_alert(6)
  assert not sound.get_sound_data(4096).any()
  sys.stdout.buffer.write(block.tobytes())


if __name__ == "__main__":
  main()
