#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Hermetic file-backed keyring backend for google-colab-cli OAuth2 tokens.

Activated via `PYTHON_KEYRING_BACKEND=colab_file_keyring.ColabFileKeyring` with
`PYTHONPATH` pointing at `python/src/`. Stores credentials strictly inside
`MACRODOC_COLAB_TOKEN_FILE` (`$REPO_ROOT/.direnv/cache/colab-home/tokens/oauth_token.json`)
with `0700` directory and `0600` file permissions so macOS Security.framework keychains
under `$HOME/Library/Keychains/` are never queried or modified.
"""

from __future__ import annotations

import os
from pathlib import Path

from keyring.backend import KeyringBackend
from keyring.errors import PasswordDeleteError


class ColabFileKeyring(KeyringBackend):
    """Owner-only file-backed keyring storing colab_cli OAuth2 JSON under `.direnv/`."""

    priority = 10

    def _token_path(self) -> Path:
        raw = os.environ.get("MACRODOC_COLAB_TOKEN_FILE", "").strip()
        if not raw:
            raise RuntimeError(
                "MACRODOC_COLAB_TOKEN_FILE must be set under .direnv/cache/colab-home/tokens/oauth_token.json"
            )
        return Path(raw)

    def _matches(self, service: str, username: str) -> bool:
        return service == "google-colab-cli" and username == "oauth_token"

    def get_password(self, service: str, username: str) -> str | None:
        if not self._matches(service, username):
            return None
        path = self._token_path()
        if not path.is_file():
            return None
        return path.read_text(encoding="utf-8")

    def set_password(self, service: str, username: str, password: str) -> None:
        if not self._matches(service, username):
            raise ValueError(f"Unsupported keyring entry: {service!r} / {username!r}")
        path = self._token_path()
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(path.parent, 0o700)

        tmp_path = path.with_name(f".{path.name}.tmp.{os.getpid()}")
        flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC
        fd = os.open(tmp_path, flags, 0o600)
        try:
            os.fchmod(fd, 0o600)
            payload = password.encode("utf-8")
            view = memoryview(payload)
            written = 0
            while written < len(payload):
                n = os.write(fd, view[written:])
                if n <= 0:
                    raise OSError("short write while persisting colab OAuth2 token")
                written += n
            os.fsync(fd)
        finally:
            os.close(fd)

        os.replace(tmp_path, path)
        os.chmod(path, 0o600)

    def delete_password(self, service: str, username: str) -> None:
        if not self._matches(service, username):
            raise PasswordDeleteError("Token not found")
        path = self._token_path()
        if not path.is_file():
            raise PasswordDeleteError("Token not found")
        path.unlink()
