"""Collect shared binary pool state and prune expired ssikssik-rust GitHub Releases."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from typing import Protocol

COMMIT_RELEASE_RE = re.compile(r"^runtime-[0-9a-f]{40}$")
COMPANIONS_RELEASE_RE = re.compile(r"^runtime-companions-[0-9a-f]{16}$")
METADATA_RELEASE_RE = re.compile(r"^runtime-metadata-[0-9a-f]{16}$")
BINS_POOL_RE = re.compile(r"^runtime-bins-v([1-9][0-9]*)$")
BIN_ASSET_RE = re.compile(r"^bin-[A-Za-z0-9._-]+\.gz$")


@dataclass(frozen=True)
class ReleaseAsset:
  asset_id: int
  name: str
  download_url: str


@dataclass(frozen=True)
class ReleaseRecord:
  release_id: int
  tag: str
  created_at: str
  published_at: str
  assets: tuple[ReleaseAsset, ...]


class ReleaseClient(Protocol):
  def list_releases(self) -> list[ReleaseRecord]: ...
  def list_release_assets(self, release_id: int) -> list[ReleaseAsset]: ...
  def fetch_json_asset(self, url: str) -> dict | None: ...
  def delete_release_and_tag(self, tag: str) -> None: ...
  def delete_asset(self, asset_id: int, tag: str, name: str) -> None: ...
  def upload_json_asset(self, tag: str, filename: str, payload: dict) -> None: ...


class GhReleaseClient:
  """GitHub Releases client backed by `gh` CLI and `curl` with transient retry."""

  def __init__(self, repo: str, retries: int = 4) -> None:
    self.repo = repo
    self.retries = retries

  def _run_retry(self, cmd: list[str], *, capture_stdout: bool = True) -> subprocess.CompletedProcess[str]:
    delay = 3.0
    last_err: subprocess.CalledProcessError | None = None
    for attempt in range(1, self.retries + 1):
      try:
        return subprocess.run(
          cmd,
          check=True,
          text=True,
          stdout=subprocess.PIPE if capture_stdout else None,
          stderr=subprocess.PIPE,
        )
      except subprocess.CalledProcessError as exc:
        last_err = exc
        if attempt == self.retries:
          raise
        print(
          f"Transient command error (attempt {attempt}/{self.retries}): {' '.join(cmd[:4])}: {exc.stderr.strip()}",
          file=sys.stderr,
        )
        time.sleep(delay)
        delay *= 2
    assert last_err is not None
    raise last_err

  def _api_paginated(self, endpoint: str) -> list[dict]:
    res = self._run_retry(["gh", "api", "--paginate", "--slurp", endpoint])
    pages = json.loads(res.stdout or "[]")
    items: list[dict] = []
    for page in pages:
      if isinstance(page, list):
        items.extend(page)
      elif isinstance(page, dict):
        items.append(page)
    return items

  def list_releases(self) -> list[ReleaseRecord]:
    raw_releases = self._api_paginated(f"repos/{self.repo}/releases?per_page=100")
    records: list[ReleaseRecord] = []
    for rel in raw_releases:
      tag = rel.get("tag_name") or ""
      if not tag:
        continue
      assets = tuple(
        ReleaseAsset(
          asset_id=int(a["id"]),
          name=str(a["name"]),
          download_url=str(a.get("browser_download_url") or ""),
        )
        for a in (rel.get("assets") or [])
        if a.get("id") is not None and a.get("name")
      )
      records.append(ReleaseRecord(
        release_id=int(rel["id"]),
        tag=tag,
        created_at=str(rel.get("created_at") or ""),
        published_at=str(rel.get("published_at") or ""),
        assets=assets,
      ))
    return records

  def list_release_assets(self, release_id: int) -> list[ReleaseAsset]:
    raw_assets = self._api_paginated(f"repos/{self.repo}/releases/{release_id}/assets?per_page=100")
    return [
      ReleaseAsset(
        asset_id=int(a["id"]),
        name=str(a["name"]),
        download_url=str(a.get("browser_download_url") or ""),
      )
      for a in raw_assets
      if a.get("id") is not None and a.get("name")
    ]

  def fetch_json_asset(self, url: str) -> dict | None:
    if not url.startswith("https://"):
      return None
    delay = 2.0
    for attempt in range(1, self.retries + 1):
      res = subprocess.run(
        [
          "curl", "--proto", "=https", "--proto-redir", "=https",
          "-fLsS", "--connect-timeout", "15", "--max-time", "60", url,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
      )
      if res.returncode == 0 and res.stdout:
        try:
          data = json.loads(res.stdout.decode("utf-8"))
          return data if isinstance(data, dict) else None
        except (UnicodeDecodeError, json.JSONDecodeError):
          return None
      if attempt < self.retries:
        time.sleep(delay)
        delay *= 2
    return None

  def delete_release_and_tag(self, tag: str) -> None:
    self._run_retry(
      ["gh", "release", "delete", tag, "--yes", "--cleanup-tag", "--repo", self.repo],
      capture_stdout=False,
    )

  def delete_asset(self, asset_id: int, tag: str, name: str) -> None:
    self._run_retry(
      ["gh", "api", "--method", "DELETE", f"repos/{self.repo}/releases/assets/{asset_id}"],
      capture_stdout=False,
    )

  def upload_json_asset(self, tag: str, filename: str, payload: dict) -> None:
    with tempfile.TemporaryDirectory(prefix="ssikssik-pool-meta-") as tmp:
      path = Path(tmp) / filename
      path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
      self._run_retry(
        ["gh", "release", "upload", tag, str(path), "--clobber", "--repo", self.repo],
        capture_stdout=False,
      )


def collect_bins_pools(client: ReleaseClient) -> dict[str, dict]:
  """Inspect all existing runtime-bins-v* releases, returning live asset lists and bins-meta.json."""
  pools: dict[str, dict] = {}
  for rel in client.list_releases():
    if not BINS_POOL_RE.match(rel.tag):
      continue
    assets = client.list_release_assets(rel.release_id)
    live_names = sorted(a.name for a in assets if BIN_ASSET_RE.match(a.name))
    meta_asset = next((a for a in assets if a.name == "bins-meta.json"), None)
    meta = client.fetch_json_asset(meta_asset.download_url) if meta_asset is not None else None
    pools[rel.tag] = {
      "live_assets": live_names,
      "meta": meta,
    }
  return dict(sorted(pools.items()))


def _extract_references(descriptor: dict, commit_tag: str) -> tuple[set[str], set[str], dict[str, set[str]]]:
  """Extract live companions tags, metadata tags, and per-pool delta asset names from a descriptor."""
  comp_tags: set[str] = set()
  meta_tags: set[str] = set()
  pool_assets: dict[str, set[str]] = {}

  bundles = descriptor.get("bundles")
  if isinstance(bundles, dict):
    comp = bundles.get("companions")
    if isinstance(comp, dict) and isinstance(comp.get("release_tag"), str):
      comp_tags.add(comp["release_tag"])
    meta = bundles.get("metadata")
    if isinstance(meta, dict) and isinstance(meta.get("release_tag"), str):
      meta_tags.add(meta["release_tag"])

  delta_files = descriptor.get("delta_files")
  if isinstance(delta_files, dict):
    for info in delta_files.values():
      if not isinstance(info, dict):
        continue
      asset = info.get("asset")
      if not isinstance(asset, str) or not asset:
        continue
      tag = info.get("release_tag") if isinstance(info.get("release_tag"), str) else commit_tag
      if BINS_POOL_RE.match(tag):
        pool_assets.setdefault(tag, set()).add(asset)
  return comp_tags, meta_tags, pool_assets


def prune_releases(
  client: ReleaseClient,
  *,
  keep_commits: int = 8,
  keep_tags: set[str] | None = None,
  keep_descriptors: list[dict] | None = None,
  active_bins_pool: str | None = None,
  dry_run: bool = False,
) -> dict:
  """Prune old per-commit runtime-* releases and unreferenced shared pools/assets.

  Safety invariants:
  - Always keeps at least `keep_commits` newest `runtime-<40hex>` releases plus all `keep_tags`.
  - Never touches non-managed releases (e.g., `runtime-local-models-*`, `rust-mixed-*`, `agnos-*`).
  - Merges any locally supplied `keep_descriptors` (e.g. the just-published `runtime-release.json`)
    so GitHub API listing lag can never cause newly uploaded pool assets to appear unreferenced.
  - Fails closed (`shared_prune_skipped=True`) if ANY pinned `runtime-<40hex>` tag is neither
    returned by `list_releases()` nor covered by a valid local `keep_descriptor`, or if ANY kept
    release descriptor cannot be read.
  - When compacting a `runtime-bins-v*` pool, uploads the pruned `bins-meta.json` BEFORE deleting
    unreferenced `bin-*.gz` assets so metadata never points to deleted files.
  """
  if keep_commits < 1:
    raise ValueError("keep_commits must be >= 1")
  pinned = set(keep_tags or ())
  releases = client.list_releases()

  local_companions: set[str] = set()
  local_metadata: set[str] = set()
  local_pool_assets: dict[str, set[str]] = {}
  local_covered_commits: set[str] = set()
  for descriptor in (keep_descriptors or ()):
    if not isinstance(descriptor, dict) or descriptor.get("schema") not in (1, 2, 3):
      raise ValueError("keep_descriptors entries must be valid runtime-release.json dicts")
    commit = descriptor.get("source_commit")
    if isinstance(commit, str) and re.fullmatch(r"[0-9a-f]{40}", commit):
      commit_tag = f"runtime-{commit}"
      local_covered_commits.add(commit_tag)
    else:
      commit_tag = ""
    c_tags, m_tags, p_assets = _extract_references(descriptor, commit_tag)
    local_companions |= c_tags
    local_metadata |= m_tags
    for pool_tag, names in p_assets.items():
      local_pool_assets.setdefault(pool_tag, set()).update(names)

  commit_releases = [r for r in releases if COMMIT_RELEASE_RE.match(r.tag)]
  commit_releases.sort(
    key=lambda r: (r.published_at or r.created_at, r.release_id),
    reverse=True,
  )

  kept_commits: list[ReleaseRecord] = []
  expired_commits: list[ReleaseRecord] = []
  for rel in commit_releases:
    if rel.tag in pinned:
      kept_commits.append(rel)
  listed_kept_tags = {r.tag for r in kept_commits}
  # Reserve keep_commits slots for pinned commit releases not yet visible in GitHub's listing.
  unlisted_pinned_commits = sorted(
    tag for tag in pinned if COMMIT_RELEASE_RE.match(tag) and tag not in listed_kept_tags
  )
  effective_kept_count = len(kept_commits) + len(unlisted_pinned_commits)
  for rel in commit_releases:
    if rel.tag in pinned:
      continue
    if effective_kept_count < keep_commits:
      kept_commits.append(rel)
      effective_kept_count += 1
    else:
      expired_commits.append(rel)

  summary = {
    "kept_commits": sorted(unlisted_pinned_commits) + [r.tag for r in kept_commits],
    "deleted_commits": [],
    "deleted_companions": [],
    "deleted_metadata": [],
    "deleted_bins_pools": [],
    "deleted_pool_assets": {},
    "shared_prune_skipped": False,
  }

  # 1. Delete expired per-commit runtime-<40hex> releases first.
  for rel in expired_commits:
    if not dry_run:
      client.delete_release_and_tag(rel.tag)
    summary["deleted_commits"].append(rel.tag)

  # Fail closed on shared pruning if any pinned commit release is missing from both
  # GitHub's listing (eventual consistency) and local keep_descriptors.
  uncovered_pinned = [
    tag for tag in unlisted_pinned_commits if tag not in local_covered_commits
  ]
  if uncovered_pinned:
    summary["shared_prune_skipped"] = True
    return summary

  # 2. Gather exact live references from EVERY kept commit release + local keep_descriptors.
  live_companions: set[str] = set(local_companions)
  live_metadata: set[str] = set(local_metadata)
  live_pool_assets: dict[str, set[str]] = {
    pool_tag: set(names) for pool_tag, names in local_pool_assets.items()
  }

  for rel in kept_commits:
    desc_asset = next((a for a in rel.assets if a.name == "runtime-release.json"), None)
    if desc_asset is None:
      # Fallback: inspect full asset list in case release had >100 assets (legacy schema-2).
      full_assets = client.list_release_assets(rel.release_id)
      desc_asset = next((a for a in full_assets if a.name == "runtime-release.json"), None)
    if desc_asset is None:
      summary["shared_prune_skipped"] = True
      return summary
    descriptor = client.fetch_json_asset(desc_asset.download_url)
    if not isinstance(descriptor, dict) or descriptor.get("schema") not in (1, 2, 3):
      summary["shared_prune_skipped"] = True
      return summary
    c_tags, m_tags, p_assets = _extract_references(descriptor, rel.tag)
    live_companions |= c_tags
    live_metadata |= m_tags
    for pool_tag, names in p_assets.items():
      live_pool_assets.setdefault(pool_tag, set()).update(names)

  # 3. Delete unreferenced runtime-companions-<16hex> and runtime-metadata-<16hex> releases.
  for rel in releases:
    if COMPANIONS_RELEASE_RE.match(rel.tag) and rel.tag not in live_companions and rel.tag not in pinned:
      if not dry_run:
        client.delete_release_and_tag(rel.tag)
      summary["deleted_companions"].append(rel.tag)
    elif METADATA_RELEASE_RE.match(rel.tag) and rel.tag not in live_metadata and rel.tag not in pinned:
      if not dry_run:
        client.delete_release_and_tag(rel.tag)
      summary["deleted_metadata"].append(rel.tag)

  # 4. Compact runtime-bins-v* pools: remove unreferenced bin-*.gz assets or delete empty legacy pools.
  for rel in releases:
    if not BINS_POOL_RE.match(rel.tag) or rel.tag in pinned:
      continue
    referenced = live_pool_assets.get(rel.tag, set())
    if not referenced and rel.tag != active_bins_pool:
      if not dry_run:
        client.delete_release_and_tag(rel.tag)
      summary["deleted_bins_pools"].append(rel.tag)
      continue

    full_assets = client.list_release_assets(rel.release_id)
    dead_assets = [
      a for a in full_assets
      if BIN_ASSET_RE.match(a.name) and a.name not in referenced
    ]
    if not dead_assets:
      continue

    # Upload pruned bins-meta.json BEFORE deleting any dead assets so metadata stays crash-safe.
    meta_asset = next((a for a in full_assets if a.name == "bins-meta.json"), None)
    meta = client.fetch_json_asset(meta_asset.download_url) if meta_asset is not None else None
    if isinstance(meta, dict) and isinstance(meta.get("assets"), dict):
      pruned_assets = {
        name: info
        for name, info in sorted(meta["assets"].items())
        if name in referenced
      }
      updated_meta = {
        "schema": 1,
        "pool_tag": rel.tag,
        "assets": pruned_assets,
      }
      if not dry_run:
        client.upload_json_asset(rel.tag, "bins-meta.json", updated_meta)

    deleted_names: list[str] = []
    for asset in dead_assets:
      if not dry_run:
        client.delete_asset(asset.asset_id, rel.tag, asset.name)
      deleted_names.append(asset.name)
    summary["deleted_pool_assets"][rel.tag] = sorted(deleted_names)

  return summary


def main() -> None:
  parser = argparse.ArgumentParser(description=__doc__)
  sub = parser.add_subparsers(dest="command", required=True)

  collect_p = sub.add_parser("collect-pools", help="Collect existing runtime-bins-v* pool metadata & live assets")
  collect_p.add_argument("--repo", required=True, help="GitHub owner/repo")
  collect_p.add_argument("--output", type=Path, required=True, help="Path to write JSON pools map")

  prune_p = sub.add_parser("prune", help="Prune expired per-commit releases and unreferenced shared assets")
  prune_p.add_argument("--repo", required=True, help="GitHub owner/repo")
  prune_p.add_argument("--keep-commits", type=int, default=8, help="Number of newest runtime-<sha> releases to keep")
  prune_p.add_argument("--keep-tag", action="append", default=[], help="Extra release tag(s) to unconditionally keep")
  prune_p.add_argument(
    "--keep-descriptor",
    action="append",
    type=Path,
    default=[],
    help="Local runtime-release.json descriptor(s) whose references must always be treated as live",
  )
  prune_p.add_argument("--active-bins-pool", default=None, help="Currently active runtime-bins-vN tag")
  prune_p.add_argument("--dry-run", action="store_true", help="Report planned deletions without mutating GitHub")

  args = parser.parse_args()
  client = GhReleaseClient(args.repo)
  if args.command == "collect-pools":
    pools = collect_bins_pools(client)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(pools, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(json.dumps({
      "pools": {tag: len(data["live_assets"]) for tag, data in pools.items()},
    }, sort_keys=True))
  elif args.command == "prune":
    local_descriptors = [
      json.loads(path.read_text(encoding="utf-8"))
      for path in args.keep_descriptor
    ]
    summary = prune_releases(
      client,
      keep_commits=args.keep_commits,
      keep_tags=set(args.keep_tag),
      keep_descriptors=local_descriptors,
      active_bins_pool=args.active_bins_pool or None,
      dry_run=args.dry_run,
    )
    print(json.dumps(summary, indent=2, sort_keys=True))


if __name__ == "__main__":
  main()
