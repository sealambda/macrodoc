#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Ephemeral localhost Git Smart HTTP + Git LFS Batch v1 test server for Macrodoc."""

import argparse
import hashlib
import json
import os
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import SplitResult, urlsplit


class GitLfsHTTPServer(ThreadingHTTPServer):
    def __init__(
        self,
        server_address: tuple[str, int],
        handler_cls: type[BaseHTTPRequestHandler],
        *,
        bind_host: str,
        bind_port: int,
        repos_dir: str,
        lfs_dir: str,
        git_bin: str,
    ) -> None:
        super().__init__(server_address, handler_cls)
        self.bind_host = bind_host
        self.bind_port = bind_port
        self.repos_dir = repos_dir
        self.lfs_dir = lfs_dir
        self.git_bin = git_bin


def parse_cgi_response(raw: bytes) -> tuple[int, dict[str, str], bytes]:
    sep = b"\r\n\r\n"
    idx = raw.find(sep)
    if idx < 0:
        sep = b"\n\n"
        idx = raw.find(sep)
    if idx < 0:
        return 500, {}, raw
    header_bytes = raw[:idx]
    body = raw[idx + len(sep) :]
    status = 200
    headers = {}
    for line in header_bytes.decode("latin1").splitlines():
        if ":" not in line:
            continue
        k, v = line.split(":", 1)
        k_lower = k.strip().lower()
        v = v.strip()
        if k_lower == "status":
            status = int(v.split()[0])
        else:
            headers[k.strip()] = v
    return status, headers, body


class GitHttpLfsHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    @property
    def _lfs_server(self) -> GitLfsHTTPServer:
        if not isinstance(self.server, GitLfsHTTPServer):
            raise TypeError(f"expected GitLfsHTTPServer, got {type(self.server).__name__}")
        return self.server

    def log_message(self, format: str, *args: object) -> None:
        return

    def _send_json(
        self,
        status: int,
        payload: dict[str, object],
        content_type: str = "application/vnd.git-lfs+json",
    ) -> None:
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _handle_lfs_batch(self) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length > 0 else b"{}"
        try:
            req = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._send_json(400, {"message": f"invalid json: {exc}"})
            return

        operation = req.get("operation", "download")
        srv = self._lfs_server
        host_hdr = self.headers.get("Host") or f"{srv.bind_host}:{srv.bind_port}"
        lfs_dir = srv.lfs_dir
        os.makedirs(lfs_dir, exist_ok=True)
        resp_objects = []

        for obj in req.get("objects", []):
            oid = str(obj.get("oid", ""))
            size = int(obj.get("size", 0))
            if len(oid) != 64 or any(c not in "0123456789abcdef" for c in oid):
                resp_objects.append(
                    {
                        "oid": oid,
                        "size": size,
                        "error": {"code": 422, "message": "invalid sha256 oid"},
                    }
                )
                continue
            obj_path = os.path.join(lfs_dir, oid)
            exists = os.path.isfile(obj_path) and os.path.getsize(obj_path) == size
            href = f"http://{host_hdr}/lfs-objects/{oid}"
            if operation == "upload":
                if exists:
                    resp_objects.append({"oid": oid, "size": size})
                else:
                    resp_objects.append(
                        {
                            "oid": oid,
                            "size": size,
                            "authenticated": True,
                            "actions": {"upload": {"href": href, "header": {}}},
                        }
                    )
            elif operation == "download":
                if os.path.isfile(obj_path):
                    resp_objects.append(
                        {
                            "oid": oid,
                            "size": os.path.getsize(obj_path),
                            "authenticated": True,
                            "actions": {"download": {"href": href, "header": {}}},
                        }
                    )
                else:
                    resp_objects.append(
                        {
                            "oid": oid,
                            "size": size,
                            "error": {"code": 404, "message": "Object does not exist"},
                        }
                    )
            else:
                resp_objects.append(
                    {
                        "oid": oid,
                        "size": size,
                        "error": {"code": 422, "message": f"unsupported operation {operation}"},
                    }
                )

        self._send_json(200, {"transfer": "basic", "objects": resp_objects})

    def _handle_lfs_put(self, oid: str) -> None:
        if len(oid) != 64 or any(c not in "0123456789abcdef" for c in oid):
            self.send_response(400)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        lfs_dir = self._lfs_server.lfs_dir
        os.makedirs(lfs_dir, exist_ok=True)
        length = int(self.headers.get("Content-Length", "0"))
        tmp_path = os.path.join(lfs_dir, f".tmp-{oid}-{os.getpid()}-{threading.get_ident()}")
        hasher = hashlib.sha256()
        remaining = length
        try:
            with open(tmp_path, "wb") as f:
                while remaining > 0:
                    chunk = self.rfile.read(min(65536, remaining))
                    if not chunk:
                        break
                    hasher.update(chunk)
                    f.write(chunk)
                    remaining -= len(chunk)
            if remaining != 0 or hasher.hexdigest() != oid:
                if os.path.exists(tmp_path):
                    os.unlink(tmp_path)
                self.send_response(422)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            os.replace(tmp_path, os.path.join(lfs_dir, oid))
            self.send_response(200)
            self.send_header("Content-Length", "0")
            self.end_headers()
        except Exception:
            if os.path.exists(tmp_path):
                os.unlink(tmp_path)
            raise

    def _handle_lfs_get(self, oid: str) -> None:
        if len(oid) != 64 or any(c not in "0123456789abcdef" for c in oid):
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        obj_path = os.path.join(self._lfs_server.lfs_dir, oid)
        if not os.path.isfile(obj_path):
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        size = os.path.getsize(obj_path)
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(size))
        self.end_headers()
        with open(obj_path, "rb") as f:
            while True:
                chunk = f.read(65536)
                if not chunk:
                    break
                self.wfile.write(chunk)

    def _handle_git_cgi(self, parsed: SplitResult) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        req_body = self.rfile.read(length) if length > 0 else b""
        srv = self._lfs_server
        env = os.environ.copy()
        env.update(
            {
                "GIT_PROJECT_ROOT": srv.repos_dir,
                "GIT_HTTP_EXPORT_ALL": "1",
                "PATH_INFO": parsed.path,
                "QUERY_STRING": parsed.query,
                "REQUEST_METHOD": self.command,
                "CONTENT_TYPE": self.headers.get("Content-Type", ""),
                "CONTENT_LENGTH": str(len(req_body)),
                "REMOTE_USER": "macrodoc",
                "REMOTE_ADDR": "127.0.0.1",
            }
        )
        if "Git-Protocol" in self.headers:
            env["HTTP_GIT_PROTOCOL"] = self.headers["Git-Protocol"]
        if "Content-Encoding" in self.headers:
            env["HTTP_CONTENT_ENCODING"] = self.headers["Content-Encoding"]

        proc = subprocess.run(
            [srv.git_bin, "http-backend"],
            input=req_body,
            capture_output=True,
            env=env,
            check=False,
        )
        if proc.returncode != 0 and not proc.stdout:
            err = proc.stderr or b"git http-backend failed"
            self.send_response(500)
            self.send_header("Content-Length", str(len(err)))
            self.end_headers()
            self.wfile.write(err)
            return

        status, hdrs, body = parse_cgi_response(proc.stdout)
        self.send_response(status)
        for k, v in hdrs.items():
            if k.lower() != "content-length":
                self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        parsed = urlsplit(self.path)
        if parsed.path == "/healthz":
            self._send_json(200, {"status": "ok"}, "application/json")
            return
        if parsed.path.startswith("/lfs-objects/"):
            oid = parsed.path[len("/lfs-objects/") :]
            self._handle_lfs_get(oid)
            return
        self._handle_git_cgi(parsed)

    def do_POST(self) -> None:
        parsed = urlsplit(self.path)
        if parsed.path.endswith("/info/lfs/objects/batch"):
            self._handle_lfs_batch()
            return
        self._handle_git_cgi(parsed)

    def do_PUT(self) -> None:
        parsed = urlsplit(self.path)
        if parsed.path.startswith("/lfs-objects/"):
            oid = parsed.path[len("/lfs-objects/") :]
            self._handle_lfs_put(oid)
            return
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=22223)
    parser.add_argument("--repos-dir", required=True)
    parser.add_argument("--lfs-dir", required=True)
    parser.add_argument("--git-bin", required=True)
    args = parser.parse_args()

    httpd = GitLfsHTTPServer(
        (args.host, args.port),
        GitHttpLfsHandler,
        bind_host=args.host,
        bind_port=args.port,
        repos_dir=args.repos_dir,
        lfs_dir=args.lfs_dir,
        git_bin=args.git_bin,
    )
    httpd.serve_forever()


if __name__ == "__main__":
    main()
