import unittest

from rust.tools import ssikssik_release_prune as prune


class FakeReleaseClient:
  def __init__(self, releases: list[prune.ReleaseRecord], full_assets: dict[int, list[prune.ReleaseAsset]], json_by_url: dict[str, dict | None]):
    self.releases = releases
    self.full_assets = full_assets
    self.json_by_url = json_by_url
    self.events: list[tuple] = []

  def list_releases(self) -> list[prune.ReleaseRecord]:
    return list(self.releases)

  def list_release_assets(self, release_id: int) -> list[prune.ReleaseAsset]:
    return list(self.full_assets.get(release_id, []))

  def fetch_json_asset(self, url: str) -> dict | None:
    return self.json_by_url.get(url)

  def delete_release_and_tag(self, tag: str) -> None:
    self.events.append(("delete_release", tag))

  def delete_asset(self, asset_id: int, tag: str, name: str) -> None:
    self.events.append(("delete_asset", tag, asset_id, name))

  def upload_json_asset(self, tag: str, filename: str, payload: dict) -> None:
    self.events.append(("upload_json", tag, filename, payload))


def _commit_tag(ch: str) -> str:
  return f"runtime-{ch * 40}"


class ReleasePruneTests(unittest.TestCase):
  def test_collect_bins_pools_reads_paginated_full_assets(self):
    pool_rel = prune.ReleaseRecord(
      release_id=100,
      tag="runtime-bins-v1",
      created_at="2026-12-18T00:00:00Z",
      published_at="2026-12-18T00:00:00Z",
      assets=(prune.ReleaseAsset(1, "bin-a-1111111111111111.gz", "https://example/a"),),  # truncated preview
    )
    other_rel = prune.ReleaseRecord(
      release_id=101,
      tag="runtime-local-models-v1",
      created_at="2026-12-18T00:00:00Z",
      published_at="2026-12-18T00:00:00Z",
      assets=(),
    )
    meta_url = "https://example/bins-meta.json"
    full = {
      100: [
        prune.ReleaseAsset(1, "bin-a-1111111111111111.gz", "https://example/a"),
        prune.ReleaseAsset(2, "bin-b-2222222222222222.gz", "https://example/b"),
        prune.ReleaseAsset(3, "bins-meta.json", meta_url),
      ]
    }
    meta_payload = {"schema": 1, "pool_tag": "runtime-bins-v1", "assets": {"bin-a-1111111111111111.gz": {}}}
    client = FakeReleaseClient([pool_rel, other_rel], full, {meta_url: meta_payload})
    pools = prune.collect_bins_pools(client)
    self.assertEqual(list(pools.keys()), ["runtime-bins-v1"])
    self.assertEqual(
      pools["runtime-bins-v1"]["live_assets"],
      ["bin-a-1111111111111111.gz", "bin-b-2222222222222222.gz"],
    )
    self.assertEqual(pools["runtime-bins-v1"]["meta"], meta_payload)

  def test_prune_keeps_recent_commits_preserves_referenced_and_compacts_pool_atomically(self):
    c_new = _commit_tag("3")
    c_mid = _commit_tag("2")
    c_old = _commit_tag("1")
    comp_live = "runtime-companions-aaaaaaaaaaaaaaaa"
    comp_dead = "runtime-companions-bbbbbbbbbbbbbbbb"
    meta_live = "runtime-metadata-1111111111111111"
    meta_dead = "runtime-metadata-2222222222222222"

    releases = [
      prune.ReleaseRecord(3, c_new, "2026-12-18T03:00:00Z", "2026-12-18T03:00:00Z",
                          (prune.ReleaseAsset(30, "runtime-release.json", "https://ex/c3"),)),
      prune.ReleaseRecord(2, c_mid, "2026-12-18T02:00:00Z", "2026-12-18T02:00:00Z",
                          (prune.ReleaseAsset(20, "runtime-release.json", "https://ex/c2"),)),
      prune.ReleaseRecord(1, c_old, "2026-12-18T01:00:00Z", "2026-12-18T01:00:00Z",
                          (prune.ReleaseAsset(10, "runtime-release.json", "https://ex/c1"),)),
      prune.ReleaseRecord(40, comp_live, "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
      prune.ReleaseRecord(41, comp_dead, "2026-12-17T00:00:00Z", "2026-12-17T00:00:00Z", ()),
      prune.ReleaseRecord(50, meta_live, "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
      prune.ReleaseRecord(51, meta_dead, "2026-12-17T00:00:00Z", "2026-12-17T00:00:00Z", ()),
      prune.ReleaseRecord(60, "runtime-bins-v1", "2026-12-17T00:00:00Z", "2026-12-17T00:00:00Z", ()),
      prune.ReleaseRecord(61, "runtime-bins-v2", "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
      # Unmanaged releases must NEVER be touched
      prune.ReleaseRecord(70, "runtime-local-models-v1", "2026-12-01T00:00:00Z", "2026-12-01T00:00:00Z", ()),
      prune.ReleaseRecord(71, "rust-mixed-c4-20a1fdd445", "2026-12-01T00:00:00Z", "2026-12-01T00:00:00Z", ()),
      prune.ReleaseRecord(72, "agnos-20.8-ssikssik-bt2", "2026-12-01T00:00:00Z", "2026-12-01T00:00:00Z", ()),
    ]
    full_assets = {
      60: [prune.ReleaseAsset(600, "bin-legacy-0000000000000000.gz", "https://ex/legacy")],
      61: [
        prune.ReleaseAsset(610, "bin-ui-live111111111111.gz", "https://ex/ui-live"),
        prune.ReleaseAsset(611, "bin-ui-dead222222222222.gz", "https://ex/ui-dead"),
        prune.ReleaseAsset(612, "bins-meta.json", "https://ex/v2-meta"),
      ],
    }
    json_by_url = {
      "https://ex/c3": {
        "schema": 3,
        "bundles": {"companions": {"release_tag": comp_live}, "metadata": {"release_tag": meta_live}},
        "delta_files": {
          "rust/bin/openpilot-ui": {"release_tag": "runtime-bins-v2", "asset": "bin-ui-live111111111111.gz"},
        },
      },
      "https://ex/c2": {
        "schema": 2,
        "bundles": {"companions": {"release_tag": comp_live}, "metadata": {"release_tag": c_mid}},
        "delta_files": {"rust/bin/openpilot-ui": {"asset": "bin-openpilot-ui.gz"}},
      },
      "https://ex/v2-meta": {
        "schema": 1,
        "pool_tag": "runtime-bins-v2",
        "assets": {
          "bin-ui-live111111111111.gz": {"name": "openpilot-ui"},
          "bin-ui-dead222222222222.gz": {"name": "openpilot-ui"},
        },
      },
    }
    client = FakeReleaseClient(releases, full_assets, json_by_url)
    summary = prune.prune_releases(
      client,
      keep_commits=2,
      keep_tags={c_new},
      active_bins_pool="runtime-bins-v2",
    )

    self.assertEqual(summary["kept_commits"], [c_new, c_mid])
    self.assertEqual(summary["deleted_commits"], [c_old])
    self.assertEqual(summary["deleted_companions"], [comp_dead])
    self.assertEqual(summary["deleted_metadata"], [meta_dead])
    self.assertEqual(summary["deleted_bins_pools"], ["runtime-bins-v1"])
    self.assertEqual(summary["deleted_pool_assets"], {"runtime-bins-v2": ["bin-ui-dead222222222222.gz"]})
    self.assertFalse(summary["shared_prune_skipped"])

    # Verify pruned bins-meta.json was uploaded BEFORE deleting dead asset from runtime-bins-v2!
    upload_idx = next(i for i, e in enumerate(client.events) if e[0] == "upload_json")
    delete_asset_idx = next(i for i, e in enumerate(client.events) if e[0] == "delete_asset")
    self.assertLess(upload_idx, delete_asset_idx)
    self.assertEqual(
      list(client.events[upload_idx][3]["assets"].keys()),
      ["bin-ui-live111111111111.gz"],
    )
    # Unmanaged releases never appear in any deletion event.
    deleted_tags = {e[1] for e in client.events if e[0] == "delete_release"}
    self.assertNotIn("runtime-local-models-v1", deleted_tags)
    self.assertNotIn("rust-mixed-c4-20a1fdd445", deleted_tags)
    self.assertNotIn("agnos-20.8-ssikssik-bt2", deleted_tags)

  def test_prune_aborts_shared_cleanup_when_any_kept_descriptor_unreadable(self):
    c_new = _commit_tag("2")
    c_old = _commit_tag("1")
    releases = [
      prune.ReleaseRecord(2, c_new, "2026-12-18T02:00:00Z", "2026-12-18T02:00:00Z",
                          (prune.ReleaseAsset(20, "runtime-release.json", "https://ex/missing"),)),
      prune.ReleaseRecord(1, c_old, "2026-12-18T01:00:00Z", "2026-12-18T01:00:00Z", ()),
      prune.ReleaseRecord(40, "runtime-companions-aaaaaaaaaaaaaaaa", "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
      prune.ReleaseRecord(60, "runtime-bins-v1", "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
    ]
    client = FakeReleaseClient(releases, {}, {"https://ex/missing": None})
    summary = prune.prune_releases(client, keep_commits=1, keep_tags={c_new})
    self.assertEqual(summary["deleted_commits"], [c_old])
    self.assertTrue(summary["shared_prune_skipped"])
    self.assertEqual(summary["deleted_companions"], [])
    self.assertEqual(summary["deleted_bins_pools"], [])

  def test_prune_fails_closed_when_pinned_commit_missing_from_api_listing(self):
    c_new = _commit_tag("3")
    c_old = _commit_tag("1")
    releases = [
      # GitHub eventual consistency: c_new was just published and is not yet in list_releases().
      prune.ReleaseRecord(1, c_old, "2026-12-18T01:00:00Z", "2026-12-18T01:00:00Z",
                          (prune.ReleaseAsset(10, "runtime-release.json", "https://ex/c1"),)),
      prune.ReleaseRecord(60, "runtime-bins-v1", "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
    ]
    full_assets = {
      60: [
        prune.ReleaseAsset(601, "bin-openpilot-launch-3333333333333333.gz", "https://ex/new-launch"),
        prune.ReleaseAsset(602, "bin-openpilot-launch-1111111111111111.gz", "https://ex/old-launch"),
      ],
    }
    json_by_url = {
      "https://ex/c1": {
        "schema": 3,
        "bundles": {},
        "delta_files": {
          "rust/bin/openpilot-launch": {
            "release_tag": "runtime-bins-v1",
            "asset": "bin-openpilot-launch-1111111111111111.gz",
          },
        },
      },
    }
    client = FakeReleaseClient(releases, full_assets, json_by_url)
    summary = prune.prune_releases(
      client,
      keep_commits=2,
      keep_tags={c_new},
      active_bins_pool="runtime-bins-v1",
    )
    self.assertTrue(summary["shared_prune_skipped"])
    self.assertEqual(summary["deleted_pool_assets"], {})
    self.assertEqual(summary["deleted_commits"], [])
    self.assertEqual(client.events, [])

  def test_prune_preserves_new_assets_via_local_keep_descriptor_despite_api_lag(self):
    c_new_sha = "3" * 40
    c_new = f"runtime-{c_new_sha}"
    c_mid = _commit_tag("2")
    c_old = _commit_tag("1")
    comp_live = "runtime-companions-aaaaaaaaaaaaaaaa"
    meta_new = "runtime-metadata-3333333333333333"
    releases = [
      # c_new is NOT yet returned by list_releases() due to GitHub eventual consistency.
      prune.ReleaseRecord(2, c_mid, "2026-12-18T02:00:00Z", "2026-12-18T02:00:00Z",
                          (prune.ReleaseAsset(20, "runtime-release.json", "https://ex/c2"),)),
      prune.ReleaseRecord(1, c_old, "2026-12-18T01:00:00Z", "2026-12-18T01:00:00Z",
                          (prune.ReleaseAsset(10, "runtime-release.json", "https://ex/c1"),)),
      prune.ReleaseRecord(40, comp_live, "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
      prune.ReleaseRecord(50, meta_new, "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
      prune.ReleaseRecord(60, "runtime-bins-v1", "2026-12-18T00:00:00Z", "2026-12-18T00:00:00Z", ()),
    ]
    full_assets = {
      60: [
        prune.ReleaseAsset(601, "bin-openpilot-launch-3333333333333333.gz", "https://ex/new-launch"),
        prune.ReleaseAsset(602, "bin-openpilot-launch-2222222222222222.gz", "https://ex/mid-launch"),
        prune.ReleaseAsset(603, "bin-openpilot-launch-1111111111111111.gz", "https://ex/old-launch"),
        prune.ReleaseAsset(604, "bins-meta.json", "https://ex/v1-meta"),
      ],
    }
    json_by_url = {
      "https://ex/c2": {
        "schema": 3,
        "bundles": {"companions": {"release_tag": comp_live}},
        "delta_files": {
          "rust/bin/openpilot-launch": {
            "release_tag": "runtime-bins-v1",
            "asset": "bin-openpilot-launch-2222222222222222.gz",
          },
        },
      },
      "https://ex/v1-meta": {
        "schema": 1,
        "pool_tag": "runtime-bins-v1",
        "assets": {
          "bin-openpilot-launch-3333333333333333.gz": {},
          "bin-openpilot-launch-2222222222222222.gz": {},
          "bin-openpilot-launch-1111111111111111.gz": {},
        },
      },
    }
    local_desc = {
      "schema": 3,
      "source_commit": c_new_sha,
      "bundles": {
        "companions": {"release_tag": comp_live},
        "metadata": {"release_tag": meta_new},
      },
      "delta_files": {
        "rust/bin/openpilot-launch": {
          "release_tag": "runtime-bins-v1",
          "asset": "bin-openpilot-launch-3333333333333333.gz",
        },
      },
    }
    client = FakeReleaseClient(releases, full_assets, json_by_url)
    summary = prune.prune_releases(
      client,
      keep_commits=2,
      keep_tags={c_new},
      keep_descriptors=[local_desc],
      active_bins_pool="runtime-bins-v1",
    )
    self.assertFalse(summary["shared_prune_skipped"])
    self.assertEqual(summary["kept_commits"], [c_new, c_mid])
    self.assertEqual(summary["deleted_commits"], [c_old])
    self.assertEqual(summary["deleted_companions"], [])
    self.assertEqual(summary["deleted_metadata"], [])
    self.assertEqual(
      summary["deleted_pool_assets"],
      {"runtime-bins-v1": ["bin-openpilot-launch-1111111111111111.gz"]},
    )


if __name__ == "__main__":
  unittest.main()
