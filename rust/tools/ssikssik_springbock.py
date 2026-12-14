"""Build-only C4 exporter. Run in an isolated process on the parked bench.

Intercept the pinned compiler at its last typed QCOM program list, before
HCQ packs machine addresses into the host submitter. No live GPU handles,
embedded Python or model pickles go into the Rust runtime bundle.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
from unittest.mock import patch


def capture(compile_fn, count):
  from tinygrad.codegen import compile as compiler
  from tinygrad.uop.ops import Ops

  original = compiler.hcq_compile
  graphs = []

  def record(linear, profile):
    if len(linear.src) == count and any(x.op is Ops.PARAM for x in linear.toposort()):
      graphs.append(linear)
    return original(linear, profile)

  with patch.object(compiler, 'hcq_compile', record):
    artifact = compile_fn()
  if len(graphs) != 1:
    raise ValueError('unexpected number of Springbock kernel groups')
  return graphs[0], artifact['run'].captured, artifact


def build(destination):
  from openpilot.common.internal_model_catalog import effective_id, onnx_path, pkl_path
  from openpilot.selfdrive.modeld.cheddar_runtime import SPRINGBOCK, activate
  if effective_id() != 'springbock' or hashlib.sha256(onnx_path().read_bytes()).hexdigest() != SPRINGBOCK.model_sha256:
    raise ValueError('expected the pinned Springbock ONNX')
  os.environ.update(DEV='QCOM', IMAGE='1', FLOAT16='1', NOLOCALS='1', JIT_BATCH_SIZE='0', OPENPILOT_HACKS='1')
  activate(pkl_path().parent / '.cheddar-runtime', SPRINGBOCK)
  from examples.openpilot.compile_warp import NV12Frame
  from openpilot.selfdrive.modeld.precompiled_artifact import compile_warp
  from openpilot.system.camerad.cameras.nv12_info import get_nv12_info

  def policy():
    with tempfile.TemporaryDirectory() as temp:
      args = ['compile_onnx', str(onnx_path()), str(Path(temp) / 'model.pkl'), '--out-of-band', '--benchmark-runs', '0']
      with patch.object(sys, 'argv', args):
        return runpy.run_module('examples.openpilot.compile_onnx', run_name='__main__')['artifact']

  stride, yh, uvh, _ = get_nv12_info(1344, 760)
  camera = NV12Frame(1344, 760, stride, yh, uvh, stride * (yh + uvh))
  model_graph, model, specs = capture(policy, 253)
  warp_graph, warp, _ = capture(lambda: compile_warp(camera, (512, 256), layout='yuv420', frames=2, benchmark_runs=1), 7)
  if warp.expected_names != ['M_inv', 'input_frame'] or warp.ret.uop.base != warp._externs[4] or model.expected_names != sorted(specs['input_specs']):
    raise ValueError('changed Springbock input order or warp output')
  destination.mkdir(mode=0o700)
  export(destination, warp_graph, warp, model_graph, model, specs)


def export(dest, warp_graph, warp, model_graph, model, specs):
  from tinygrad.dtype import AddrSpace
  from tinygrad.helpers import is_image_shape
  from tinygrad.renderer import TinyELF
  from tinygrad.uop.ops import Ops

  g = dict(version=2, backend='qcom-cl', arch='a630', allocations=[], views=[], inputs=[], outputs=[], kernels=[], calls=[], entrypoints=[])
  weights = bytearray()

  def alloc(size, raw=None):
    g['allocations'].append(dict(bytes=size, weight_offset=len(weights) if raw is not None else None))
    if raw is not None:
      if len(raw) != size:
        raise ValueError('unexpected constant size')
      weights.extend(raw)
    return len(g['allocations']) - 1

  def view(index, offset, size):
    if offset < 0 or size <= 0 or offset + size > g['allocations'][index]['bytes']:
      raise ValueError('invalid Springbock buffer range')
    item = dict(allocation=index, offset=offset, bytes=size)
    if item not in g['views']:
      g['views'].append(item)
    return g['views'].index(item)

  names = {}
  for key, size in [('transforms', 72), ('frames', 3244032), ('packed_npy_inputs', 48), ('state_img_q', 1966080),
                    ('state_desire_q', 4224), ('state_feat_q', 262144), ('model', 10320), ('warped', 393216)]:
    names[key] = view(alloc(size), 0, size)
    if key not in ('model', 'warped'):
      g['inputs'].append(dict(name=key, view=names[key]))
    if key in ('model', 'warped') or key.startswith('state_'):
      g['outputs'].append(dict(name=key, view=names[key]))
  packed = g['views'][names['packed_npy_inputs']]['allocation']
  names.update(new_img=names['warped'], outputs=names['model'], desire=view(packed, 0, 32),
               traffic_convention=view(packed, 32, 8), action_t=view(packed, 40, 8))
  swap = {}
  for key in ('state_desire_q', 'state_feat_q', 'state_img_q'):
    size = g['views'][names[key]]['bytes']
    other = names['next_' + key] = view(alloc(size), 0, size)
    swap[names[key]], swap[other] = other, names[key]

  def add(linear, jit, params):
    heap = {}

    def lookup(arg):
      base, offset = arg, 0
      while base.op in (Ops.SHRINK, Ops.BITCAST, Ops.RESHAPE):
        if base.op is Ops.SHRINK:
          if len(base.shape) != 1:
            raise ValueError('unsupported non-contiguous view')
          offset += base.marg[0][0] * base.dtype.itemsize
        base = base.src[0]
      size = arg.max_numel() * arg.dtype.itemsize
      capacity = base.max_numel() * base.dtype.itemsize
      if base.op is Ops.PARAM:
        item = g['views'][params[base.arg.slot]]
        if item['bytes'] != capacity:
          raise ValueError('invalid kernel input width')
        return view(item['allocation'], item['offset'] + offset, size)
      if base not in heap:
        if base.op is Ops.EXTERN:
          tensor = jit._externs[base.arg.slot - len(params)]
          if jit is warp and tensor == warp.ret.uop.base:
            heap[base] = g['views'][names['warped']]['allocation']
          else:
            heap[base] = alloc(capacity, tensor.buffer.ensure_allocated().as_memoryview())
        elif base.op is Ops.ALLOC:
          heap[base] = alloc(capacity)
        else:
          raise ValueError('unsupported kernel storage')
      return view(heap[base], offset, size)

    for call in linear.src:
      program = call.body
      if program.op is not Ops.PROGRAM:
        raise ValueError('unexpected non-kernel operation')
      elf = TinyELF.from_program(program)
      args, views = [], []
      for param, (_, space, dtype, shape) in zip(program.kernel_params, elf.signature, strict=True):
        if space is not AddrSpace.GLOBAL:
          raise ValueError('unexpected scalar parameter')
        views.append(lookup(call.src[1 + param.arg.slot]))
        desc = dict(kind='buffer')
        if is_image_shape(shape):
          desc = dict(kind='image', width=shape[1], height=shape[0], pitch=shape[1] * 4 * dtype.itemsize, element_bytes=dtype.itemsize)
        args.append([desc])
      kernel = dict(name=elf.name, binary_sha256=hashlib.sha256(elf.lib).hexdigest(), binary_bytes=len(elf.lib), arguments=args)
      if kernel not in g['kernels']:
        (dest / f"kernel-{len(g['kernels'])}.bin").write_bytes(elf.lib)
        g['kernels'].append(kernel)
      grid, local = program.arg.launch_dims(call)
      g['calls'].append({'op': 'kernel', 'kernel': g['kernels'].index(kernel), 'views': views, 'scalars': [], 'global': grid, 'local': local})

  add(warp_graph, warp, [names['transforms'], names['frames']])
  add(model_graph, model, [names[k] for k in [*model.expected_names, *specs['output_specs']]])
  # Duplicate only the binding table. No second copy of kernels or weights.
  for index in swap:
    if sum(v['allocation'] == g['views'][index]['allocation'] for v in g['views']) != 1:
      raise ValueError('recurrent state has an unhandled alias')
  first = g['calls']
  g['calls'] = first + [dict(call, views=[swap.get(v, v) for v in call['views']]) for call in first]
  g['entrypoints'] = [dict(name='even', start=0, end=len(first)), dict(name='odd', start=len(first), end=2 * len(first))]
  g['weights_sha256'] = hashlib.sha256(weights).hexdigest()
  (dest / 'weights.bin').write_bytes(weights)
  manifest = json.dumps(g).encode()
  (dest / 'graph.json').write_bytes(manifest)
  print('graph SHA-256', hashlib.sha256(manifest).hexdigest())


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('destination', type=Path)
  build(parser.parse_args().destination)
