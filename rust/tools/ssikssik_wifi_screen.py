"""Offline JetLink approval screen check using the actual Rust-served web bundle.

Run with Python Playwright + Chromium on a disposable loopback-only Linux
host with private tmpfs /data and /dev/shm. All interactions with the Wi-Fi
card are intercepted in the browser. Does not enable an API or start jetlinkd.
"""
import argparse
import asyncio
import http.client
import tempfile
from contextlib import closing
from pathlib import Path

from playwright.async_api import async_playwright
from ssikssik_web_offline import check_host, copy_assets, require
from ssikssik_web_transition import HOST, environment, free_port, running, web_settings

ENDPOINT = "/api/jetlink/wifi"
PEER = "ab01" * 16
SENTINEL = "OFFLINE_PRIVATE_FIELD"


def view(state, peer=None, **values):
  return {"enabled": True, "editable": True, "state": state, "trusted": False, "peer": peer, **values}


def check_disabled(port):
  for method in ("GET", "POST"):
    with closing(http.client.HTTPConnection(HOST, port, timeout=4)) as client:
      client.request(method, ENDPOINT, None if method == "GET" else "{}",
                     {"Content-Type": "application/json", "Origin": f"http://{HOST}:{port}"})
      reply = client.getresponse()
      require(reply.status in (404, 405), f"unexpected live endpoint: {reply.status}")
      print("disabled", method, reply.status)


async def check(browser, port):
  url = f"http://{HOST}:{port}"
  page = await browser.new_page(locale="ko-KR")
  page.set_default_timeout(8000)
  errors, posts, gets = [], [], []
  current = view("off")
  reply = None
  hold = None
  page.on("pageerror", lambda error: errors.append(type(error).__name__))

  async def respond(route):
    nonlocal current, hold
    request = route.request
    if request.method == "POST":
      if request.headers.get("origin") != url or request.headers.get("content-type") != "application/json":
        errors.append("request headers")
      posts.append(request.post_data_json)
      current = reply
    else:
      gets.append(request.method)
    payload = current
    if hold and request.method == "GET":
      started, release, done = hold
      hold = None
      started.set()
      await asyncio.wait_for(release.wait(), 6)
      await route.fulfill(json=payload, headers={"Cache-Control": "no-store"})
      done.set()
      return
    if payload is None:
      await route.abort("connectionfailed")
      return
    status = payload if isinstance(payload, int) else 200
    data = {"error": SENTINEL} if status != 200 else {**payload, "network": SENTINEL}
    await route.fulfill(status=status, json=data, headers={"Cache-Control": "no-store"})

  await page.route(url + ENDPOINT, respond)
  await page.goto(url, wait_until="domcontentloaded")
  await page.locator("#btnSetting").click()
  await page.locator("#settingTabDevice").click()
  await page.locator('[data-device-group="Jetson"]').click()
  card = page.locator("jetlink-wifi")
  await card.scroll_into_view_if_needed()

  async def expect(state, actions=(), peer=False):
    await page.locator(f'jetlink-wifi[data-state="{state}"] [role="status"]').wait_for()
    text = await card.locator('[role="status"]').inner_text()
    require(text.strip() and "jetlink_wifi_" not in text, f"missing label for {state}")
    require(SENTINEL not in await page.locator("body").text_content(), "response data visible")
    require(SENTINEL not in await card.evaluate("el => JSON.stringify([el.signature, el.view])"), "private data retained")
    body = await card.inner_text()
    require((PEER[:12] in body) == peer and PEER not in body, f"unexpected fingerprint for {state}")
    buttons = await card.locator("button").evaluate_all("nodes => nodes.map(n => n.dataset.action)")
    require(buttons == list(actions), f"unexpected actions for {state}: {buttons}")
    print("PASS", state, text, buttons)

  async def click(action, peer, result, state):
    nonlocal reply
    reply = result
    count = len(posts)
    await card.locator(f'button[data-action="{action}"]').click()
    await expect(state)
    require(posts[count:] == [{"action": action, "peer": peer}], "wrong action or unexpected resubmission")

  await expect("off", ["find"])
  current = view("search")
  await expect("search", ["find", "stop"])
  current = view("confirm", PEER)
  await expect("confirm", ["trust", "stop"], True)
  trust = card.locator('[data-action="trust"]')
  await trust.focus()
  async with page.expect_response(url + ENDPOINT):
    pass
  await page.wait_for_function("document.activeElement?.dataset.action === 'trust' && !document.activeElement.disabled")
  require(not posts, "automatic sharing")
  await click("stop", PEER, view("cancelled"), "cancelled")

  # Presentation fixtures only. These names do not define a device protocol.
  for state in ("pending", "denied", "expired", "disconnected"):
    current = view(state, PEER, trusted=True)
    await expect(state)
  require(len(posts) == 1, "stale trust triggered a write")

  current = view("confirm", PEER, editable=False)
  await expect("confirm", peer=True)
  require("정차" in await card.inner_text(), "missing parked-only hint")
  current = view("confirm", PEER, enabled=False, editable=False)
  await expect("usb")
  current = view("confirm", "bad")
  await expect("unavailable")
  current = view("different", PEER, trusted=True)
  await expect("different", ["stop"], True)

  for code, state in ((403, "denied"), (409, "changed"), (410, "expired"), (None, "unavailable")):
    current = view("confirm", PEER)
    await expect("confirm", ["trust", "stop"], True)
    await click("trust", PEER, code, state)

  # While an old poll is pending, actions must be inert. Leaving the page
  # invalidates its reply even if the network delivers it after navigation.
  current = view("confirm", PEER)
  await expect("confirm", ["trust", "stop"], True)
  started, release, done = hold = (asyncio.Event(), asyncio.Event(), asyncio.Event())
  await asyncio.wait_for(started.wait(), 6)
  require(await card.locator("button:enabled").count() == 0, "approval active during a pending poll")
  await page.locator("#btnHome").click()
  await page.locator("#pageSsikssik").wait_for(state="visible")
  await page.locator("jetlink-wifi button").first.wait_for(state="detached")
  current = view("off")
  release.set()
  await asyncio.wait_for(done.wait(), 4)
  await page.locator("#btnSetting").click()
  await page.locator("#pageSetting").wait_for()
  if not await card.is_visible():
    await page.locator("#settingTabDevice").click()
    if not await card.is_visible():
      await page.locator('[data-device-group="Jetson"]').click()
  await card.scroll_into_view_if_needed()
  await expect("off", ["find"])
  await click("find", None, view("pending"), "pending")

  current = view("sent", PEER, trusted=True)
  await expect("sent", ["sync", "stop"], True)
  await click("sync", PEER, view("disconnected"), "disconnected")
  current = 404
  await expect("unavailable")
  count = len(gets)
  await page.wait_for_timeout(2800)
  require(len(gets) == count, "disabled service was polled")
  require(len(posts) == 7 and set(gets) == {"GET"} and not errors, "unexpected retries or browser errors")
  print(f"PASS {len(gets)} status calls, {len(posts)} explicit clicks, no automatic POSTs")


async def run(port):
  async with async_playwright() as pw:
    browser = await pw.chromium.launch(headless=True, args=["--disable-background-networking"])
    try:
      await check(browser, port)
    finally:
      await browser.close()


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("server", type=Path)
  args = parser.parse_args()
  check_host()
  mounts = {line.split()[1] for line in Path("/proc/mounts").read_text().splitlines() if line.split()[2] == "tmpfs"}
  require({"/data", "/dev/shm"} <= mounts, "fresh private tmpfs required")
  with tempfile.TemporaryDirectory(prefix="rust-probe-wifi-") as temp:
    root = Path(temp)
    copy_assets(root)
    (Path("/dev/shm") / f"msgq_{root.name}").mkdir()
    port = free_port()
    command = [args.server.resolve(strict=True), "--host", HOST, "--port", str(port)]
    with running(command, environment(root), port):
      web_settings(port, {"web_language": "ko"})
      check_disabled(port)
      asyncio.run(run(port))
      check_disabled(port)


if __name__ == "__main__":
  main()
