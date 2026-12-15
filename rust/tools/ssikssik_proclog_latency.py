#!/usr/bin/env python3
"""Linux host only. Compare procLog arrival gaps with shared and separate CPU load."""
import argparse
import json
import os
import signal
import statistics
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path


def read_event(stream):
  # Cap'n Proto segment table, padded to 64 bits. Pipes do not preserve writes.
  def take(size):
    data = stream.read(size)
    if len(data) != size:
      raise EOFError("short procLog event")
    return data

  count = int.from_bytes(take(4), "little") + 1
  if count > 256:
    raise ValueError("invalid segment count")
  words = sum(int.from_bytes(take(4), "little") for _ in range(count))
  if not 0 < words <= 2 ** 21:
    raise ValueError("invalid event size")
  take(4 * (1 - count % 2) + words * 8)


def stop(child):
  if child.poll() is None:
    child.kill()
  child.wait()


def measure(binary, cpu, load_cpu):
  with ExitStack() as stack:
    workers = []
    for _ in range(3):
      worker = subprocess.Popen(["taskset", "-c", str(load_cpu), "yes"], stdout=subprocess.DEVNULL)
      stack.callback(stop, worker)
      workers.append(worker)
    command = ["taskset", "-c", str(cpu), str(binary), "--stdout", "--frames", "300", "--interval-ms", "20"]
    child = stack.enter_context(subprocess.Popen(command, stdout=subprocess.PIPE))
    stack.callback(stop, child)
    times = []
    for _ in range(300):
      read_event(child.stdout)
      times.append(time.monotonic_ns())
    if child.wait(timeout=5) or any(worker.poll() is not None for worker in workers):
      raise RuntimeError("probe or load generator failed")
    return [(b - a) / 1e6 for a, b in zip(times, times[1:], strict=False)]


def timed_out(_signum, _frame):
  raise TimeoutError("procLog test exceeded 30 seconds")


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("probe", type=Path)
  parser.add_argument("--cpus", type=int, nargs=3, required=True, metavar=("READER", "PROBE", "LOAD"))
  args = parser.parse_args()
  if Path("/TICI").exists() or not hasattr(os, "sched_getaffinity"):
    parser.error("requires an offline Linux host")
  allowed = os.sched_getaffinity(0)
  if len(set(args.cpus)) != 3 or not set(args.cpus) <= allowed:
    parser.error("choose three distinct available CPUs")
  reader, cpu, other = args.cpus
  samples = {"shared": [], "separate": []}
  previous = signal.signal(signal.SIGALRM, timed_out)
  try:
    os.sched_setaffinity(0, {reader})
    for load_cpu in [cpu, other, other, cpu, cpu, other]:
      group = "shared" if load_cpu == cpu else "separate"
      signal.alarm(30)
      samples[group].extend(measure(args.probe.resolve(), cpu, load_cpu))
      signal.alarm(0)
  finally:
    signal.alarm(0)
    signal.signal(signal.SIGALRM, previous)
    os.sched_setaffinity(0, allowed)
  for name, gaps in samples.items():
    print(json.dumps({"placement": name, "gaps": len(gaps), "p50_ms": statistics.median(gaps),
                      "p95_ms": statistics.quantiles(gaps, n=100, method="inclusive")[94],
                      "peak_ms": max(gaps), "over_30ms": sum(g > 30 for g in gaps)}))


if __name__ == "__main__":
  main()
