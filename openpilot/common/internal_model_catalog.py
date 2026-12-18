"""Internal policy preference, frozen before build and inference for one boot."""
from pathlib import Path
from openpilot.common import big_model_catalog as C, model_policy

DEFAULT = 'scarab'
MODELS = {'cd210': 'CD210', 'cheddar': 'Cheddar', 'scarab': 'Scarab (1.0)', 'dtr6': 'DTR6'}
# Scarab was saved as 'springbock' before it was told apart from the eGPU Springbok model.
LEGACY_IDS = {'springbock': 'scarab'}
ROOT = Path(__file__).resolve().parents[1] / 'selfdrive/modeld/models'


def _read(name):
  value = C.read_json(C.storage() / name)
  key = value.get('selected')
  if isinstance(key, str) and key in LEGACY_IDS:
    value = {**value, 'selected': LEGACY_IDS[key]}
  return value


def selected():
  return model_policy.pick(_read('internal-selection.json'), MODELS, DEFAULT)


def effective_id():
  return model_policy.pick(_read('internal-boot-selection.json'), MODELS, DEFAULT, C.boot_id())


@C.synchronized
def freeze_boot():
  path = C.storage() / 'internal-boot-selection.json'
  value = _read('internal-boot-selection.json')
  if model_policy.pick(value, MODELS, boot=C.boot_id()) is None:
    C.atomic_json(path, {'boot': C.boot_id(), 'selected': selected()})
  return effective_id()


@C.synchronized
def select(key):
  key = LEGACY_IDS.get(key, key) if isinstance(key, str) else key
  if model_policy.pick({'selected': key}, MODELS) is None:
    raise ValueError('unknown internal model')
  C.atomic_json(C.storage() / 'internal-selection.json', {'selected': key})


def onnx_path():
  return ROOT / {'cd210': 'driving_cd210.onnx', 'cheddar': 'driving_supercombo.onnx',
                 'scarab': 'driving_scarab.onnx', 'dtr6': 'driving_dtr6.onnx'}[effective_id()]


def pkl_path():
  return ROOT / {'cd210': 'driving_cd210_tinygrad.pkl', 'cheddar': 'driving_tinygrad.pkl',
                 'scarab': 'driving_scarab_tinygrad.pkl', 'dtr6': 'driving_dtr6_tinygrad.pkl'}[effective_id()]


def status():
  current, pending = effective_id(), selected()
  return {'models': [{'id': key, 'name': name} for key, name in MODELS.items()],
          'effective': current, 'selected': pending, 'reboot_required': current != pending}
