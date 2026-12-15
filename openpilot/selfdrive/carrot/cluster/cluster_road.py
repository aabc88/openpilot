"""Optional Rust model-line geometry. All input/output memory belongs to this thread."""
from __future__ import annotations

import ctypes as ct
import platform
import sys
from functools import lru_cache
from pathlib import Path
from threading import local

_MAX_POINTS = 256
_MAX_LAYERS = 8
_MAX_PAIRS = 512
PAIR_BYTES = 24  # left and right raylib Vector3
_STRIDE = _MAX_PAIRS * PAIR_BYTES


def _bind(path):
    library = ct.CDLL(str(path))
    build = library.cluster_road_v1
    build.argtypes = [
        ct.POINTER(ct.c_double), ct.c_size_t, ct.POINTER(ct.c_double), ct.c_size_t,
        ct.POINTER(ct.c_float), ct.c_size_t, *([ct.c_double] * 7), ct.c_uint32,
    ]
    build.restype = ct.c_int
    if hasattr(library, "cluster_path_v1"):
        library.cluster_path_v1.argtypes = [
            ct.POINTER(ct.c_double), ct.c_size_t, ct.POINTER(ct.c_float), ct.c_size_t,
            ct.c_double, ct.c_double, ct.c_double,
        ]
        library.cluster_path_v1.restype = ct.c_int
    return library


@lru_cache(maxsize=1)
def _binding():
    if sys.platform != "linux" or platform.machine() not in ("aarch64", "arm64"):
        return None
    try:
        return _bind(Path(__file__).with_name("native") / "libcluster_road_aarch64.so")
    except (OSError, AttributeError, TypeError, ValueError) as exc:
        print(f"[cluster] Rust road geometry unavailable ({exc}), using Python", file=sys.stderr)
        return None


class _Scratch(local):
    def __init__(self):
        self.points = (ct.c_double * (2 * _MAX_POINTS))()
        self.specs = (ct.c_double * (2 * _MAX_LAYERS))()
        self.output = (ct.c_float * (6 * _MAX_PAIRS * _MAX_LAYERS))()
        self.raw = memoryview(self.output).cast("B")


@lru_cache(maxsize=1)
def _scratch():
    return _Scratch()


def model_strips(model, specs, start, end, scale, ego, rear, dash, gap, extend):
    """Return immutable interleaved vertex bytes per layer, or None for reference geometry."""
    build = getattr(_binding(), "cluster_road_v1", None)
    if build is None or not 2 <= len(model) <= _MAX_POINTS or not 1 <= len(specs) <= _MAX_LAYERS:
        return None
    scratch = _scratch()
    points, styles = scratch.points, scratch.specs
    for i, point in enumerate(model):
        points[2 * i] = point.lateral_m
        points[2 * i + 1] = point.forward_m
    for i, (width_px, height) in enumerate(specs):
        styles[2 * i] = max(0.08, width_px * 0.022) * 0.5
        styles[2 * i + 1] = height
    pairs = build(points, len(model), styles, len(specs), scratch.output, _MAX_PAIRS,
                  start, end, scale, ego, rear, dash, gap, int(extend))
    if not 0 <= pairs <= _MAX_PAIRS:
        return None
    # Copy only the used prefix. Cached scenes must outlive the next scratch write.
    raw = scratch.raw
    return tuple(bytes(raw[i * _STRIDE:i * _STRIDE + pairs * PAIR_BYTES]) for i in range(len(specs)))


def tapered_path(center, width, taper):
    """Pack one flat path for direct 3D drawing. Keep the reference for varying height."""
    build = getattr(_binding(), "cluster_path_v1", None)
    if build is None or not 2 <= len(center) <= _MAX_POINTS:
        return None
    scratch = _scratch()
    points = scratch.points
    height = center[0].z
    for i, point in enumerate(center):
        if point.z != height:
            return None
        points[2 * i] = point.x
        points[2 * i + 1] = point.y
    count = build(points, len(center), scratch.output, _MAX_PAIRS, width, taper, height)
    if count != len(center):
        return None
    return bytes(scratch.raw[:count * PAIR_BYTES])
