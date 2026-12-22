# SPDX-License-Identifier: MPL-2.0
"""Offline unit tests for the Git LFS object store of `macrodoc_dev.services.git_http_lfs`."""

from __future__ import annotations

import hashlib
import socket
import threading
from collections.abc import Iterator
from pathlib import Path

import pytest

from macrodoc_dev.services.git_http_lfs import (
    GitHttpLfsHandler,
    GitLfsHTTPServer,
    lfs_object_path,
)

OID = "a" * 64
BODY = b"hello lfs"
BODY_OID = hashlib.sha256(BODY).hexdigest()


@pytest.fixture
def server(tmp_path: Path) -> Iterator[GitLfsHTTPServer]:
    with GitLfsHTTPServer(
        ("127.0.0.1", 0),
        GitHttpLfsHandler,
        bind_host="127.0.0.1",
        bind_port=0,
        repos_dir=str(tmp_path / "repos"),
        lfs_dir=str(tmp_path / "lfs"),
        git_bin="git",
    ) as httpd:
        thread = threading.Thread(target=httpd.serve_forever)
        thread.start()
        yield httpd
        httpd.shutdown()
        thread.join()


def test_valid_oid_maps_into_the_store(tmp_path: Path) -> None:
    assert lfs_object_path(str(tmp_path), OID) == str(tmp_path.resolve() / OID)


@pytest.mark.parametrize(
    "oid",
    ["", "a" * 63, "a" * 65, "A" * 64, OID + "\n", "/etc/passwd", "../" * 21 + "a", "/" + "a" * 63],
)
def test_malformed_oid_is_rejected(tmp_path: Path, oid: str) -> None:
    assert lfs_object_path(str(tmp_path), oid) is None


def test_symlink_out_of_the_store_is_rejected(tmp_path: Path) -> None:
    store = tmp_path / "lfs"
    store.mkdir()
    outside = tmp_path / "lfs-secret"
    outside.write_text("secret", encoding="utf-8")
    (store / OID).symlink_to(outside)
    assert lfs_object_path(str(store), OID) is None


@pytest.mark.parametrize(
    ("oid", "declared_length", "status", "stored"),
    [
        (BODY_OID, len(BODY), 200, [BODY_OID]),
        (OID, len(BODY), 422, []),
        (BODY_OID, len(BODY) + 1, 422, []),
    ],
    ids=["valid", "wrong-hash", "truncated"],
)
def test_upload_stores_only_a_verified_object(
    server: GitLfsHTTPServer, oid: str, declared_length: int, status: int, stored: list[str]
) -> None:
    with socket.create_connection(("127.0.0.1", server.server_port), timeout=10) as conn:
        head = f"PUT /lfs-objects/{oid} HTTP/1.1\r\nContent-Length: {declared_length}\r\n\r\n"
        conn.sendall(head.encode() + BODY)
        conn.shutdown(socket.SHUT_WR)
        with conn.makefile("rb") as response:
            assert int(response.readline().split()[1]) == status
    assert [path.name for path in Path(server.lfs_dir).iterdir()] == stored
