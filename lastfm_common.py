"""What the Last.fm scripts share: the .env file, signing in, and scrobbling.

Keep it in the folder of the scripts that import it.
"""

from __future__ import annotations

import getpass
import hashlib
import os
import xml.etree.ElementTree as ET
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import NamedTuple
from urllib import parse, request

LASTFM_API_URL = "https://ws.audioscrobbler.com/2.0/"
# Last.fm takes no more plays than this in one request.
BATCH_SIZE = 50


@dataclass
class LastfmConfig:
    api_key: str
    api_secret: str
    username: str
    session_key: str


class Play(NamedTuple):
    """One play to scrobble. A duration of 0 is not known, and not sent."""

    artist: str
    title: str
    timestamp: int
    duration: int = 0


# ---------------------------------------------------------------------------
# .env
# ---------------------------------------------------------------------------

def load_local_env(env_path: str = ".env") -> None:
    """Put the values of a .env file into the environment, where not set already."""
    path = Path(env_path)
    if not path.exists():
        return
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        os.environ.setdefault(key.strip(), value.strip().strip('"').strip("'"))


def save_env_value(key: str, value: str, env_path: str = ".env") -> None:
    """Set one value in a .env file, and leave its other lines as they are."""
    path = Path(env_path)
    lines = path.read_text(encoding="utf-8").splitlines() if path.exists() else []
    updated = False
    next_lines: list[str] = []
    for line in lines:
        stripped = line.strip()
        if stripped.startswith((f"{key}=", f"{key} =")):
            next_lines.append(f'{key}="{value}"')
            updated = True
        else:
            next_lines.append(line)
    if not updated:
        next_lines.append(f'{key}="{value}"')
    path.write_text("\n".join(next_lines) + "\n", encoding="utf-8")
    os.environ[key] = value


def read_config() -> LastfmConfig:
    return LastfmConfig(
        api_key=os.environ.get("LASTFM_API_KEY", "").strip(),
        api_secret=os.environ.get("LASTFM_API_SECRET", "").strip(),
        username=os.environ.get("LASTFM_USERNAME", "").strip(),
        session_key=os.environ.get("LASTFM_SESSION_KEY", "").strip(),
    )


def require_credentials(config: LastfmConfig, include_session: bool) -> None:
    missing = []
    if not config.api_key:
        missing.append("LASTFM_API_KEY")
    if not config.api_secret:
        missing.append("LASTFM_API_SECRET")
    if include_session and not config.session_key:
        missing.append("LASTFM_SESSION_KEY")
    if missing:
        raise RuntimeError(
            "Missing " + ", ".join(missing)
            + ". Add them to .env, or run with --login after setting the API key and secret."
        )


# ---------------------------------------------------------------------------
# Requests
# ---------------------------------------------------------------------------

def build_lastfm_api_sig(params: dict[str, str], api_secret: str) -> str:
    """Last.fm's signature: every name and value by name, then the secret, as MD5."""
    signature_base = "".join(f"{key}{params[key]}" for key in sorted(params))
    return hashlib.md5((signature_base + api_secret).encode("utf-8")).hexdigest()


def post_lastfm(params: dict[str, str]) -> ET.Element:
    body = parse.urlencode(params).encode("utf-8")
    req = request.Request(
        LASTFM_API_URL,
        data=body,
        headers={"Content-Type": "application/x-www-form-urlencoded; charset=utf-8"},
        method="POST",
    )
    with request.urlopen(req, timeout=30) as response:
        payload = response.read()
    return ET.fromstring(payload)


def call_lastfm(params: dict[str, str], config: LastfmConfig) -> ET.Element:
    """Sign and send a request. Raises what Last.fm says is wrong with it."""
    signature = build_lastfm_api_sig(params, config.api_secret)
    root = post_lastfm({**params, "api_sig": signature})
    if root.attrib.get("status") != "ok":
        node = root.find("error")
        message = (node.text or "").strip() if node is not None else "unknown error"
        code = node.attrib.get("code", "?") if node is not None else "?"
        raise RuntimeError(f"Last.fm error {code}: {message}")
    return root


# ---------------------------------------------------------------------------
# Signing in
# ---------------------------------------------------------------------------

def fetch_lastfm_session(
    config: LastfmConfig, username: str, password: str
) -> tuple[str, str]:
    """The user's name as Last.fm spells it, and a session key."""
    params = {
        "method": "auth.getMobileSession",
        "username": username,
        "password": password,
        "api_key": config.api_key,
    }
    root = call_lastfm(params, config)
    name = (root.findtext("session/name") or "").strip()
    key = (root.findtext("session/key") or "").strip()
    if not name or not key:
        raise RuntimeError("Last.fm did not return a usable session key.")
    return name, key


def login(config: LastfmConfig) -> None:
    require_credentials(config, include_session=False)
    username = (
        input(f"Last.fm username [{config.username or 'not set'}]: ").strip()
        or config.username
    )
    if not username:
        raise RuntimeError("A Last.fm username is required.")
    password = getpass.getpass("Last.fm password: ").strip()
    if not password:
        raise RuntimeError("A Last.fm password is required.")
    authenticated_username, session_key = fetch_lastfm_session(config, username, password)
    save_env_value("LASTFM_USERNAME", authenticated_username)
    save_env_value("LASTFM_SESSION_KEY", session_key)
    print(f"Authenticated as {authenticated_username}. Session saved to .env")


# ---------------------------------------------------------------------------
# Scrobbling
# ---------------------------------------------------------------------------

def submit_batch(plays: Sequence[Play], config: LastfmConfig) -> tuple[int, int]:
    """Send up to BATCH_SIZE plays. Returns how many were accepted and ignored."""
    params = {
        "method": "track.scrobble",
        "api_key": config.api_key,
        "sk": config.session_key,
    }
    for index, play in enumerate(plays):
        params[f"artist[{index}]"] = play.artist
        params[f"track[{index}]"] = play.title
        params[f"timestamp[{index}]"] = str(play.timestamp)
        if play.duration > 0:
            params[f"duration[{index}]"] = str(play.duration)
    scrobbles = call_lastfm(params, config).find("scrobbles")
    if scrobbles is None:
        raise RuntimeError("Last.fm response did not include scrobble results.")
    return (
        int(scrobbles.attrib.get("accepted", "0")),
        int(scrobbles.attrib.get("ignored", "0")),
    )


def upload_plays(plays: Sequence[Play], config: LastfmConfig) -> None:
    require_credentials(config, include_session=True)
    batches = [plays[i : i + BATCH_SIZE] for i in range(0, len(plays), BATCH_SIZE)]
    accepted_total = ignored_total = 0
    for number, batch in enumerate(batches, start=1):
        accepted, ignored = submit_batch(batch, config)
        accepted_total += accepted
        ignored_total += ignored
        print(f"Batch {number}/{len(batches)}: accepted {accepted}, ignored {ignored}")
    print(f"Done. Accepted {accepted_total}, ignored {ignored_total}.")
