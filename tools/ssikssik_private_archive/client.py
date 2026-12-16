"""Use the fixed dashcam API, requiring a NAS disk receipt for every file."""
import re

import requests

from openpilot.selfdrive.ssikssik.web_upload import DEFAULT_WEB_UPLOAD_URL, api_url, create_web_upload_session_sync, upload_device_id


class ArchiveError(Exception):
  pass


class ArchiveQuota(ArchiveError):
  """Daily allowance exhausted. Other segments cannot succeed today."""


class ArchiveConflict(ArchiveError):
  """One segment cannot be stored. Unrelated segments may still succeed."""


class ArchiveClient:
  def __init__(self, http: requests.Session, metadata: dict):
    self.http = http
    self.device_id = upload_device_id(metadata)
    if self.device_id.lower() == "unregistereddevice" or not re.fullmatch(r"[a-zA-Z0-9_-]{8,64}", self.device_id):
      raise ArchiveError("unregistered device")

    def require_receipts(*args, **kwargs):
      response = http.post(*args, **kwargs)
      body = self._body(response)
      if type(body.get("archiveVersion")) is not int or body["archiveVersion"] != 1:
        raise ArchiveError("NAS verification unavailable")
      return response

    token = create_web_upload_session_sync(DEFAULT_WEB_UPLOAD_URL, metadata, require_receipts, "dashcam")
    self.headers = {"Authorization": f"Bearer {token}"}

  @staticmethod
  def _body(response):
    if response.status_code == 413 and response.headers.get("X-Archive-Quota") == "daily":
      raise ArchiveQuota("daily quota reached")
    if response.status_code in (409, 413):
      raise ArchiveConflict(f"HTTP {response.status_code}")
    if response.status_code != 200:
      raise ArchiveError(f"HTTP {response.status_code}")
    body = response.json()
    if not isinstance(body, dict) or body.get("ok") is not True:
      raise ArchiveError("invalid NAS response")
    return body

  def file(self, segment, name, size, digest, chunks=None) -> bool:
    url = api_url(DEFAULT_WEB_UPLOAD_URL, "upload", self.device_id, segment, name)
    headers = {**self.headers, "X-File-Size": str(size), "X-Archive-SHA256": digest}
    if chunks is None:
      headers["X-Archive-Check"] = "1"
    response = self.http.put(url, data=chunks, headers=headers, allow_redirects=False, timeout=(10, 90))
    if chunks is None and response.status_code == 404:
      return False
    receipt = self._body(response)
    if (receipt.get("filename") != name or receipt.get("segment") != segment or
        type(receipt.get("size")) is not int or receipt["size"] != size or receipt.get("sha256") != digest):
      raise ArchiveError("invalid disk receipt")
    return True

  def complete(self, segment, hashes):
    body = {"deviceId": self.device_id, "share": False, "archive": {"segment": segment, "sha256": hashes}}
    self._body(self.http.post(api_url(DEFAULT_WEB_UPLOAD_URL, "complete"), json=body, headers=self.headers, allow_redirects=False, timeout=30))
