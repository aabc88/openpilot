"""Single-frame NumPy views for the C4 Rust decoder. No model math in this adapter."""
import math
import numpy as np

_NORMAL = {'pose': (6,), 'wide_from_device_euler': (3,), 'road_transform': (6,),
           'lane_lines': (4, 33, 2), 'road_edges': (2, 33, 2)}
_PROB = {'lane_lines_prob': (8,), 'meta': (55,), 'lead_prob': (3,), 'desire_pred': (4, 8), 'desire_state': (8,)}
_WIDTHS = {k: 2 * math.prod(v) for k, v in _NORMAL.items()} | {k: math.prod(v) for k, v in _PROB.items()}


class OutputLayout:
  """Freeze the input contract for one parser. Retained frames own independent arrays."""
  def __init__(self, library, lead, plan, curvature):
    self.decode = library.ssikssik_decode
    self.args = lead, plan, curvature
    self.widths = _WIDTHS | {'lead': lead, 'plan': plan}
    if curvature:
      self.widths['desired_curvature'] = 2
    self.raw_size = sum(self.widths.values())
    self.views, self.feedback = {}, {}
    self.size = self.raw_size
    start = 0
    for name, width in self.widths.items():
      if name in _PROB:
        self.views[name] = (start, _PROB[name])
        if name in ('desire_pred', 'desire_state'):
          self.feedback[name] = (start, 1, width, True)
      else:
        shape = (_NORMAL | {'lead': (3, 6, 4), 'plan': (33, 15), 'desired_curvature': (1,)})[name]
        n = math.prod(shape)
        mu = start
        if width != 2 * n:
          # A lead has two candidates and three selection times. DTR6 has five plans.
          candidates, heads = (2, 3) if name == 'lead' else (5, 1)
          block = n // heads
          hypothesis = shape[1:] if heads > 1 else shape
          self.views[name + '_weights'] = (self.size, (candidates, heads))
          self.views[name + '_hypotheses'] = (self.size + candidates * heads, (candidates, *hypothesis))
          self.views[name + '_stds_hypotheses'] = (self.size + candidates * (heads + block), (candidates, *hypothesis))
          self.feedback[name] = (start, candidates, heads, heads == 1)
          mu = self.size + width
          self.size = mu + 2 * n
        self.views[name] = (mu, shape)
        self.views[name + '_stds'] = (mu + n, shape)
      start += width

  def apply(self, outs):
    arrays = []
    for name, width in self.widths.items():
      x = outs.get(name)
      if not isinstance(x, np.ndarray) or x.dtype != np.float32 or x.shape != (1, width):
        return False
      if name in self.feedback and not x.flags.writeable:
        return False
      arrays.append(x[0])
    storage = np.zeros(self.size, np.float32)
    np.concatenate(arrays, out=storage[:self.raw_size])
    if not self.decode(storage.ctypes.data, self.size, *self.args):
      return False
    # Preserve Python's in-place changes for debug raw predictions and held frames.
    for name, (start, rows, scores, reorder) in self.feedback.items():
      dst = outs[name].reshape(rows, -1)
      src = storage[start:start + dst.size].reshape(dst.shape)
      dst[:, -scores:] = src[:, -scores:]
      if reorder and rows > 1:
        n = (dst.shape[1] - scores) // 2
        dst[:, :n] = src[:, :n]
    for name, (offset, shape) in self.views.items():
      outs[name] = np.ndarray((1, *shape), np.float32, storage, offset * 4)
    return True
