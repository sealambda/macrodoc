#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Detached Colab session supervisor with lightweight artifact sync and reconnect immunity."""

from __future__ import annotations

import argparse
import base64
import contextlib
import json
import os
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    GPU_CU_PER_HOUR,
    atomic_write_bytes,
    atomic_write_json,
    sha256_file,
)

MAX_CONSECUTIVE_POLL_ERRORS = 20
POLL_INTERVAL_SEC = 20.0

LIGHTWEIGHT_CKPT_NAMES: tuple[str, ...] = (
    "docseg_ckpt.pt",
    "docseg_teacher.pt",
    "uvdoc_ckpt.pt",
    "uvdoc_teacher.pt",
)

LIGHTWEIGHT_OUT_NAMES: tuple[str, ...] = (
    "mobilenetv4_docseg_320.onnx",
    "mobilenetv4_docseg_320_fp16.onnx",
    "uvdoc_crease_65x45.onnx",
    "uvdoc_crease_65x45_fp16.onnx",
    "uvdoc_crease_65x45_int8.onnx",
    "validation_report.json",
    "cloud_run_manifest.json",
    "render_summary.json",
    "telemetry.jsonl",
)

HOLDOUT_NAMES: tuple[str, ...] = ("chunk_000000.tar", "chunk_000000.manifest.json")

_REMOTE_POLL_CODE = (
    "import base64, json, os, pathlib\n"
    "sdir = pathlib.Path(os.environ['MACRODOC_STATE'])\n"
    "cdir = pathlib.Path(os.environ['MACRODOC_CHUNKS'])\n"
    "offset = int(os.environ['MACRODOC_LOG_OFFSET'])\n"
    "rc_file = sdir / 'pipeline.rc'\n"
    "pid_file = sdir / 'pipeline.pid'\n"
    "hb_file = sdir / 'heartbeat.json'\n"
    "log_file = sdir / 'pipeline.log'\n"
    "exit_code = int(rc_file.read_text().strip()) if rc_file.is_file() else None\n"
    "pid_alive = False\n"
    "if pid_file.is_file():\n"
    "    try:\n"
    "        pid = int(pid_file.read_text().strip())\n"
    "        os.kill(pid, 0)\n"
    "        pid_alive = True\n"
    "    except Exception:\n"
    "        pid_alive = False\n"
    "hb = None\n"
    "if hb_file.is_file():\n"
    "    try: hb = json.loads(hb_file.read_text())\n"
    "    except Exception: hb = None\n"
    "chunks_present = len(list(cdir.glob('chunk_*.manifest.json'))) if cdir.is_dir() else 0\n"
    "delta_b64 = ''\n"
    "new_offset = offset\n"
    "if log_file.is_file():\n"
    "    size = log_file.stat().st_size\n"
    "    if size > offset:\n"
    "        with log_file.open('rb') as lf:\n"
    "            lf.seek(offset)\n"
    "            chunk = lf.read(262144)\n"
    "            new_offset = offset + len(chunk)\n"
    "            delta_b64 = base64.b64encode(chunk).decode('ascii')\n"
    "print('POLL:' + json.dumps({'exit_code': exit_code, 'pid_alive': pid_alive, 'heartbeat': hb, 'chunks_present': chunks_present, 'new_offset': new_offset, 'delta_b64': delta_b64}))\n"
)

_OPERATIONAL_ERRORS = (OSError, RuntimeError, ValueError, subprocess.SubprocessError)


@dataclass(frozen=True)
class ColabSupervisorConfig:
    colab_bin: Path
    colab_config: Path
    colab_home: Path
    colab_token_file: Path
    xdg_data_home: Path
    xdg_cache_home: Path
    script_dir: Path
    repo_root: Path
    session_name: str
    gpu_tier: str
    remote_root: str
    out_models_dir: Path
    resume_cache_dir: Path
    resume: bool
    session_backup: Path | None = None
    cu_rate: float | None = None
    public_api: bool = False


@dataclass
class _SuperviseLoopState:
    start_ts: float
    state_dir: str
    log_offset: int = 0
    last_ckpt_seq: int = -1
    last_pull_stage: str = ""
    last_pull_ts: float = 0.0
    consec_errs: int = 0
    warn_cnt: int = 0
    abort_sent: bool = False
    abort_sent_ts: float = 0.0


def _extract_marker_json(proc: subprocess.CompletedProcess[str], marker: str) -> dict[str, Any]:
    if proc.returncode != 0:
        raise RuntimeError(
            f"colab exec rc={proc.returncode}: {(proc.stderr or proc.stdout).strip()[-800:]}"
        )
    for line in reversed(proc.stdout.splitlines()):
        if line.startswith(marker):
            return json.loads(line[len(marker) :])
    raise RuntimeError(f"Missing marker {marker!r} in colab exec stdout: {proc.stdout[-800:]}")


class ColabSupervisor:
    def __init__(self, config: ColabSupervisorConfig) -> None:
        self.colab_bin = config.colab_bin
        self.colab_config = config.colab_config
        self.colab_home = config.colab_home
        self.colab_token_file = config.colab_token_file
        self.xdg_data_home = config.xdg_data_home
        self.xdg_cache_home = config.xdg_cache_home
        self.script_dir = config.script_dir
        self.repo_root = config.repo_root
        self.session_name = config.session_name
        self.gpu_tier = config.gpu_tier.upper()
        self.remote_root = config.remote_root.rstrip("/")
        self.out_models_dir = config.out_models_dir
        self.resume_cache_dir = config.resume_cache_dir
        self.resume = config.resume
        self.session_backup = config.session_backup
        self.cu_rate = (
            float(config.cu_rate)
            if (config.cu_rate is not None and config.cu_rate >= 0.0)
            else None
        )
        self.public_api = bool(config.public_api)
        self.logs_dir = config.repo_root / ".direnv" / "logs"
        self.abort_sentinel = self.logs_dir / "relay.abort"
        self.hb_json_path = self.logs_dir / "relay_heartbeat.json"
        self.hb_txt_path = self.logs_dir / "relay_heartbeat.txt"

    def _colab_env(self) -> dict[str, str]:
        env = os.environ.copy()
        prev_pp = env.get("PYTHONPATH", "")
        env["HOME"] = str(self.colab_home)
        env["XDG_CONFIG_HOME"] = str(self.colab_home / ".config")
        env["XDG_DATA_HOME"] = str(self.xdg_data_home)
        env["XDG_CACHE_HOME"] = str(self.xdg_cache_home)
        env["PYTHONPATH"] = f"{self.script_dir}:{prev_pp}" if prev_pp else str(self.script_dir)
        env["PYTHON_KEYRING_BACKEND"] = (
            "macrodoc_dev.colab_host.colab_file_keyring.ColabFileKeyring"
        )
        env["MACRODOC_COLAB_TOKEN_FILE"] = str(self.colab_token_file)
        if self.public_api:
            env["COLAB_CLI_PUBLIC_API"] = "1"
        return env

    def _base_cmd(self) -> list[str]:
        cmd = [str(self.colab_bin)]
        if self.public_api:
            cmd.append("--public-api")
        cmd.extend(["--auth", "oauth2", "--config", str(self.colab_config)])
        return cmd

    def run_colab_exec(
        self,
        code: str,
        *,
        timeout: int = 60,
        env_vars: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        cmd = [*self._base_cmd(), "exec", "-s", self.session_name, "--timeout", str(timeout)]
        for k, v in (env_vars or {}).items():
            cmd.extend(["--env", f"{k}={v}"])
        return subprocess.run(
            cmd,
            input=code,
            env=self._colab_env(),
            capture_output=True,
            text=True,
            timeout=max(timeout + 60, 120),
            check=False,
        )

    def _ensure_session_in_store(self) -> None:
        if self.session_backup is None or not self.session_backup.is_file():
            return
        try:
            backup = json.loads(self.session_backup.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return
        if not isinstance(backup, dict):
            return
        sessions: dict[str, Any] = {}
        if self.colab_config.is_file():
            try:
                loaded = json.loads(self.colab_config.read_text(encoding="utf-8"))
                if isinstance(loaded, dict):
                    sessions = loaded
            except (OSError, json.JSONDecodeError):
                sessions = {}
        if self.session_name not in sessions:
            sessions[self.session_name] = backup
            atomic_write_json(self.colab_config, sessions)
            with contextlib.suppress(OSError):
                os.chmod(self.colab_config, 0o600)

    def _exec_json_marker(
        self,
        code: str,
        marker: str,
        *,
        timeout: int = 60,
        env_vars: dict[str, str] | None = None,
        attempts: int = 3,
    ) -> dict[str, Any]:
        last_exc: Exception | None = None
        for idx in range(max(1, attempts)):
            self._ensure_session_in_store()
            try:
                proc = self.run_colab_exec(code, timeout=timeout, env_vars=env_vars)
                return _extract_marker_json(proc, marker)
            except (subprocess.TimeoutExpired, RuntimeError, json.JSONDecodeError) as exc:
                last_exc = exc
                if idx + 1 < attempts:
                    time.sleep(min(15.0, 3.0 * (2**idx)))
        if last_exc is not None:
            raise last_exc
        raise RuntimeError(f"colab exec failed without error details for marker {marker!r}")

    def batch_remote_stat(
        self, remote_paths: list[str], *, compute_sha: bool = True, timeout: int = 120
    ) -> dict[str, dict[str, Any]]:
        if not remote_paths:
            return {}
        code = (
            "import hashlib, json, os\n"
            "res = {}\n"
            "do_sha = os.environ.get('MACRODOC_COMPUTE_SHA', '1') == '1'\n"
            "for p in json.loads(os.environ['MACRODOC_PATHS']):\n"
            "    if not os.path.isfile(p):\n"
            "        res[p] = {'exists': False}\n"
            "    else:\n"
            "        info = {'exists': True, 'size': os.path.getsize(p)}\n"
            "        if do_sha:\n"
            "            h = hashlib.sha256()\n"
            "            with open(p, 'rb') as f:\n"
            "                while True:\n"
            "                    c = f.read(1024 * 1024)\n"
            "                    if not c: break\n"
            "                    h.update(c)\n"
            "            info['sha256'] = h.hexdigest()\n"
            "        res[p] = info\n"
            "print('BSTAT:' + json.dumps(res))\n"
        )
        return self._exec_json_marker(
            code,
            "BSTAT:",
            timeout=timeout,
            env_vars={
                "MACRODOC_PATHS": json.dumps(remote_paths),
                "MACRODOC_COMPUTE_SHA": "1" if compute_sha else "0",
            },
        )

    def _run_with_retries(self, cmd: list[str], *, label: str, attempts: int = 3) -> None:
        last_err = ""
        for idx in range(attempts):
            self._ensure_session_in_store()
            proc = subprocess.run(
                cmd,
                env=self._colab_env(),
                capture_output=True,
                text=True,
                timeout=360,
                check=False,
            )
            if proc.returncode == 0:
                return
            last_err = (proc.stderr or proc.stdout).strip()[-600:]
            if idx + 1 < attempts:
                time.sleep(2 ** (idx + 1))
        raise RuntimeError(f"{label} failed after {attempts} attempts: {last_err}")

    def remote_stat(self, remote_path: str) -> dict[str, Any]:
        code = (
            "import hashlib, json, os\n"
            "p = os.environ['MACRODOC_PATH']\n"
            "if not os.path.isfile(p):\n"
            "    print('STAT:' + json.dumps({'exists': False}))\n"
            "else:\n"
            "    h = hashlib.sha256()\n"
            "    with open(p, 'rb') as f:\n"
            "        while True:\n"
            "            c = f.read(1024 * 1024)\n"
            "            if not c: break\n"
            "            h.update(c)\n"
            "    print('STAT:' + json.dumps({'exists': True, 'size': os.path.getsize(p), 'sha256': h.hexdigest()}))\n"
        )
        return self._exec_json_marker(code, "STAT:", env_vars={"MACRODOC_PATH": remote_path})

    def upload_file_safe(
        self,
        local_path: Path,
        remote_path: str,
        *,
        stat_info: dict[str, Any] | None = None,
        mkdir_done: bool = False,
    ) -> None:
        local_path = Path(local_path)
        if not local_path.is_file():
            raise FileNotFoundError(f"Missing local file for upload: {local_path}")
        local_sha = sha256_file(local_path)

        info = stat_info if stat_info is not None else self.remote_stat(remote_path)
        if info.get("exists") and info.get("sha256") == local_sha:
            return

        if not mkdir_done:
            ensure_parent_code = (
                "import json, os\n"
                "os.makedirs(os.path.dirname(os.environ['MACRODOC_PATH']), exist_ok=True)\n"
                "print('MKDIR:' + json.dumps({'ok': True}))\n"
            )
            self._exec_json_marker(
                ensure_parent_code, "MKDIR:", timeout=60, env_vars={"MACRODOC_PATH": remote_path}
            )

        self._run_with_retries(
            [*self._base_cmd(), "upload", "-s", self.session_name, str(local_path), remote_path],
            label=f"upload {local_path.name}",
        )
        after = self.remote_stat(remote_path)
        if after.get("sha256") != local_sha:
            raise RuntimeError(
                f"Upload SHA-256 mismatch for {remote_path}: expected {local_sha}, got {after.get('sha256')}"
            )

    def download_file_safe(
        self,
        remote_path: str,
        local_path: Path,
        *,
        stat_info: dict[str, Any] | None = None,
    ) -> bool:
        local_path = Path(local_path)
        info = stat_info if stat_info is not None else self.remote_stat(remote_path)
        if not info.get("exists"):
            return False
        expected_sha = str(info["sha256"])

        if local_path.is_file() and sha256_file(local_path) == expected_sha:
            return True

        local_path.parent.mkdir(parents=True, exist_ok=True)
        tmp_local = local_path.with_name(f".{local_path.name}.tmp.{os.getpid()}")
        try:
            self._run_with_retries(
                [
                    *self._base_cmd(),
                    "download",
                    "-s",
                    self.session_name,
                    remote_path,
                    str(tmp_local),
                ],
                label=f"download {Path(remote_path).name}",
            )
            got_sha = sha256_file(tmp_local)
            if got_sha != expected_sha:
                fresh = self.remote_stat(remote_path)
                if not (fresh.get("exists") and got_sha == fresh.get("sha256")):
                    raise RuntimeError(
                        f"Download SHA-256 mismatch for {remote_path}: {got_sha} != {expected_sha}"
                    )
            os.replace(tmp_local, local_path)
            return True
        finally:
            tmp_local.unlink(missing_ok=True)

    def rehydrate_resume_cache(self) -> None:
        if not self.resume or not self.resume_cache_dir.is_dir():
            return
        print(
            f"[supervisor] Re-hydrating lightweight checkpoints/outputs from {self.resume_cache_dir} ...",
            flush=True,
        )
        for sub, remote_dir in (
            ("checkpoints", f"{self.remote_root}/checkpoints"),
            ("out", f"{self.remote_root}/out"),
        ):
            local_dir = self.resume_cache_dir / sub
            if not local_dir.is_dir():
                continue
            files = sorted(
                p for p in local_dir.iterdir() if p.is_file() and not p.name.startswith(".")
            )
            if not files:
                continue
            print(
                f"[supervisor] Re-hydrating {len(files)} lightweight file(s) from {sub}/ ...",
                flush=True,
            )
            remote_stats = self.batch_remote_stat(
                [f"{remote_dir}/{p.name}" for p in files], compute_sha=True, timeout=180
            )
            dir_created = False
            for p in files:
                rp = f"{remote_dir}/{p.name}"
                st = remote_stats.get(rp)
                if st and st.get("exists") and st.get("sha256") == sha256_file(p):
                    continue
                if not dir_created:
                    self._exec_json_marker(
                        "import json, os\n"
                        "os.makedirs(os.environ['MACRODOC_DIR'], exist_ok=True)\n"
                        "print('MKDIR:' + json.dumps({'ok': True}))\n",
                        "MKDIR:",
                        timeout=60,
                        env_vars={"MACRODOC_DIR": remote_dir},
                    )
                    dir_created = True
                self.upload_file_safe(p, rp, stat_info=st, mkdir_done=True)

    def _pull_named_group(
        self,
        names: tuple[str, ...],
        *,
        remote_dir: str,
        local_dir: Path,
        stats: dict[str, dict[str, Any]],
        label: str,
        mirror_dir: Path | None = None,
    ) -> bool:
        group_ok = True
        for name in names:
            rp = f"{remote_dir}/{name}"
            st = stats.get(rp)
            if not (st and st.get("exists")):
                continue
            dst = local_dir / name
            try:
                if self.download_file_safe(rp, dst, stat_info=st):
                    if mirror_dir is not None:
                        data = dst.read_bytes()
                        atomic_write_bytes(mirror_dir / name, data)
                        if name == "validation_report.json":
                            atomic_write_bytes(
                                self.out_models_dir / "cloud_validation_report.json", data
                            )
                else:
                    group_ok = False
            except _OPERATIONAL_ERRORS as exc:
                print(f"[supervisor] WARN: failed to pull {label} {name}: {exc}", flush=True)
                group_ok = False
        return group_ok

    def pull_checkpoints_and_outputs(
        self,
        *,
        pull_val_holdout: bool = True,
    ) -> bool:
        """Pull ONLY lightweight artifacts (.onnx models, checkpoints, val_holdout, reports, telemetry)."""
        probe_paths = (
            [f"{self.remote_root}/checkpoints/{n}" for n in LIGHTWEIGHT_CKPT_NAMES]
            + [f"{self.remote_root}/out/{n}" for n in LIGHTWEIGHT_OUT_NAMES]
            + (
                [f"{self.remote_root}/out/val_holdout/chunks/{n}" for n in HOLDOUT_NAMES]
                if pull_val_holdout
                else []
            )
        )
        stats = self.batch_remote_stat(probe_paths)
        ok_ckpt = self._pull_named_group(
            LIGHTWEIGHT_CKPT_NAMES,
            remote_dir=f"{self.remote_root}/checkpoints",
            local_dir=self.resume_cache_dir / "checkpoints",
            stats=stats,
            label="checkpoint",
        )
        ok_out = self._pull_named_group(
            LIGHTWEIGHT_OUT_NAMES,
            remote_dir=f"{self.remote_root}/out",
            local_dir=self.out_models_dir,
            stats=stats,
            label="output",
            mirror_dir=self.resume_cache_dir / "out",
        )
        ok_holdout = True
        if pull_val_holdout:
            ok_holdout = self._pull_named_group(
                HOLDOUT_NAMES,
                remote_dir=f"{self.remote_root}/out/val_holdout/chunks",
                local_dir=self.out_models_dir / "val_holdout" / "chunks",
                stats=stats,
                label="val_holdout",
            )
        return ok_ckpt and ok_out and ok_holdout

    def _write_local_heartbeat(
        self, poll_data: dict[str, Any], *, start_ts: float, warn_cnt: int
    ) -> None:
        hb = poll_data.get("heartbeat") or {}
        elapsed_s = round(time.monotonic() - start_ts, 1)
        cu_rate = (
            self.cu_rate if self.cu_rate is not None else GPU_CU_PER_HOUR.get(self.gpu_tier, 3.5)
        )
        est_cu = hb.get("est_cu_burn", round((elapsed_s / 3600.0) * cu_rate, 3))
        merged = {
            "ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "session": self.session_name,
            "gpu": self.gpu_tier,
            "elapsed_sec": elapsed_s,
            "pid_alive": poll_data.get("pid_alive"),
            "exit_code": poll_data.get("exit_code"),
            "chunks_present": poll_data.get("chunks_present", 0),
            "est_cu_burn": est_cu,
            "warnings": warn_cnt,
            **hb,
        }
        atomic_write_json(self.hb_json_path, merged)

        stage = merged.get("stage", "starting")
        sub = merged.get("substage", "")
        ep = merged.get("epoch")
        tot_ep = merged.get("total_epochs")
        loss = merged.get("loss")
        chunks_done = merged.get("chunks_done", poll_data.get("chunks_present", 0))
        chunks_total = merged.get("chunks_total", "?")
        sps = merged.get("scenes_per_sec", 0.0)
        eta_s = merged.get("eta_sec", 0.0)
        disk_gb = merged.get("disk_free_gb", "?")
        vram_mb = merged.get("gpu_vram_peak_mb", merged.get("vram_used_mb", "?"))
        gpu_util = merged.get("gpu_util_pct", "?")
        ckpt_seq = merged.get("ckpt_seq", 0)
        line1 = f"session={self.session_name} gpu={self.gpu_tier} stage={stage}{('/' + str(sub)) if sub else ''} elapsed={elapsed_s:.0f}s"
        line2 = (
            f"chunks={chunks_done}/{chunks_total} rate={sps} scenes/s eta={eta_s}s"
            if ep is None
            else f"epoch={ep}/{tot_ep} loss={loss} val={merged.get('val_probe')}"
        )
        line3 = f"disk_free={disk_gb}GiB gpu_util={gpu_util}% vram={vram_mb}MB est_cu={est_cu} ckpt_seq={ckpt_seq}"
        atomic_write_bytes(self.hb_txt_path, f"{line1}\n{line2}\n{line3}\n".encode())

    def harvest_session(
        self,
        *,
        pull_val_holdout: bool = True,
    ) -> int:
        """Non-destructively harvest lightweight artifacts (.onnx, checkpoints, val_holdout, reports, telemetry)."""
        print(
            f"[supervisor] Lightweight read-only harvest from session '{self.session_name}' "
            f"(holdout={pull_val_holdout})...",
            flush=True,
        )
        sync_ok = self.pull_checkpoints_and_outputs(pull_val_holdout=pull_val_holdout)
        if not sync_ok:
            print(
                f"[supervisor] WARN: Harvest incomplete (retry --harvest-session '{self.session_name}')",
                flush=True,
            )
            return 43
        print(
            f"[supervisor] Harvest complete -> models={self.out_models_dir} cache={self.resume_cache_dir}",
            flush=True,
        )
        return 0

    def _prepare_and_launch_remote(self, bundle_tar: Path, pipeline_args: list[str]) -> str:
        scripts_dir = f"{self.remote_root}/src"
        out_dir = f"{self.remote_root}/out"
        state_dir = f"{self.remote_root}/state"
        bundle_remote = f"{self.remote_root}/cleanroom_bundle.tar.gz"

        prep_code = (
            "import json, os\n"
            "for d in (os.environ['MACRODOC_SCRIPTS'], os.environ['MACRODOC_OUT'], os.environ['MACRODOC_STATE']):\n"
            "    os.makedirs(d, exist_ok=True)\n"
            "for f in ('pipeline.rc', 'pipeline.pid', 'abort.request'):\n"
            "    p = os.path.join(os.environ['MACRODOC_STATE'], f)\n"
            "    if os.path.exists(p): os.remove(p)\n"
            "print('PREP:' + json.dumps({'ok': True}))\n"
        )
        self._exec_json_marker(
            prep_code,
            "PREP:",
            timeout=90,
            env_vars={
                "MACRODOC_SCRIPTS": scripts_dir,
                "MACRODOC_OUT": out_dir,
                "MACRODOC_STATE": state_dir,
            },
            attempts=7,
        )
        print(f"[cloud] Uploading clean-room source bundle to '{bundle_remote}'...", flush=True)
        self.upload_file_safe(bundle_tar, bundle_remote)
        self.rehydrate_resume_cache()

        launch_code = (
            "import json, os, subprocess, sys, tarfile\n"
            "scripts_dir = os.environ['MACRODOC_SCRIPTS']\n"
            "state_dir = os.environ['MACRODOC_STATE']\n"
            "with tarfile.open(os.environ['MACRODOC_BUNDLE'], 'r:gz') as tf:\n"
            "    tf.extractall(scripts_dir, filter='data')\n"
            "cmd = [sys.executable, '-u', '-m', 'macrodoc_dev.cleanroom.colab.remote_colab_pipeline'] + json.loads(os.environ['MACRODOC_PIPELINE_ARGS'])\n"
            "log_path = os.path.join(state_dir, 'pipeline.log')\n"
            "rc_path = os.path.join(state_dir, 'pipeline.rc')\n"
            "pid_path = os.path.join(state_dir, 'pipeline.pid')\n"
            "runner = (\n"
            "    'import os, subprocess, sys\\n'\n"
            "    'cmd = ' + repr(cmd) + '\\n'\n"
            "    'rc_path = ' + repr(rc_path) + '\\n'\n"
            "    'env = os.environ.copy()\\n'\n"
            "    'env[\"PYTHONPATH\"] = ' + repr(scripts_dir) + '\\n'\n"
            "    'p = subprocess.Popen(cmd, env=env)\\n'\n"
            "    'rc = p.wait()\\n'\n"
            "    'tmp = rc_path + \".tmp\"\\n'\n"
            "    'with open(tmp, \"w\") as f: f.write(str(rc)); f.flush(); os.fsync(f.fileno())\\n'\n"
            "    'os.replace(tmp, rc_path)\\n'\n"
            ")\n"
            "log_f = open(log_path, 'wb')\n"
            "proc = subprocess.Popen([sys.executable, '-u', '-c', runner], stdin=subprocess.DEVNULL, stdout=log_f, stderr=subprocess.STDOUT, start_new_session=True, close_fds=True)\n"
            "with open(pid_path, 'w') as pf:\n"
            "    pf.write(str(proc.pid))\n"
            "print('LAUNCH:' + json.dumps({'pid': proc.pid}))\n"
        )
        launch_res = self._exec_json_marker(
            launch_code,
            "LAUNCH:",
            timeout=90,
            env_vars={
                "MACRODOC_SCRIPTS": scripts_dir,
                "MACRODOC_STATE": state_dir,
                "MACRODOC_BUNDLE": bundle_remote,
                "MACRODOC_PIPELINE_ARGS": json.dumps(pipeline_args),
            },
        )
        print(
            f"[supervisor] Detached remote pipeline launched (pid={launch_res['pid']})", flush=True
        )
        return state_dir

    def _poll_remote(self, state_dir: str, log_offset: int) -> dict[str, Any]:
        return self._exec_json_marker(
            _REMOTE_POLL_CODE,
            "POLL:",
            timeout=60,
            env_vars={
                "MACRODOC_STATE": state_dir,
                "MACRODOC_CHUNKS": f"{self.remote_root}/datasets/MacroDoc-Synth3D-CC0/chunks",
                "MACRODOC_LOG_OFFSET": str(log_offset),
            },
        )

    def _maybe_send_abort(self, st: _SuperviseLoopState) -> None:
        if not self.abort_sentinel.is_file() or st.abort_sent:
            return
        print(
            "[supervisor] Detected local .direnv/logs/relay.abort; signaling cooperative remote pause...",
            flush=True,
        )
        try:
            self.run_colab_exec(
                "import pathlib, os; p = pathlib.Path(os.environ['MACRODOC_STATE']) / 'abort.request'; p.write_text('abort')",
                timeout=45,
                env_vars={"MACRODOC_STATE": st.state_dir},
            )
            st.abort_sent = True
            st.abort_sent_ts = time.monotonic()
            self.abort_sentinel.unlink(missing_ok=True)
        except _OPERATIONAL_ERRORS as exc:
            print(f"[supervisor] WARN: failed to write remote abort.request: {exc}", flush=True)

    def _maybe_pull_incremental_ckpt(
        self, poll_data: dict[str, Any], st: _SuperviseLoopState
    ) -> None:
        hb = poll_data.get("heartbeat") or {}
        ckpt_seq = int(hb.get("ckpt_seq", -1)) if hb else -1
        cur_stage = str(hb.get("stage", ""))
        stage_changed = bool(st.last_pull_stage and cur_stage and cur_stage != st.last_pull_stage)
        if stage_changed:
            st.last_ckpt_seq = -1
        if cur_stage:
            st.last_pull_stage = cur_stage
        now_mono = time.monotonic()
        if (
            ckpt_seq > st.last_ckpt_seq
            and ckpt_seq > 0
            and cur_stage in ("docseg_train", "uvdoc_train")
            and (stage_changed or (now_mono - st.last_pull_ts) >= 600.0)
        ):
            st.last_ckpt_seq = ckpt_seq
            st.last_pull_ts = now_mono
            try:
                self.pull_checkpoints_and_outputs(pull_val_holdout=False)
            except _OPERATIONAL_ERRORS as exc:
                st.warn_cnt += 1
                print(f"[supervisor] WARN: incremental checkpoint pull failed: {exc}", flush=True)

    def _check_disappeared_pid(self, st: _SuperviseLoopState) -> tuple[bool, int]:
        time.sleep(2.0)
        try:
            final_check = self._poll_remote(st.state_dir, st.log_offset)
        except _OPERATIONAL_ERRORS as exc:
            print(
                f"[supervisor] ERROR: final poll failed after pid_alive=False ({exc}); "
                f"preserving VM '{self.session_name}' for --harvest-session recovery (exit 43).",
                flush=True,
            )
            return True, 43
        if final_check.get("delta_b64"):
            sys.stdout.write(
                base64.b64decode(final_check["delta_b64"]).decode("utf-8", errors="replace")
            )
            sys.stdout.flush()
        if final_check.get("exit_code") is not None:
            return True, int(final_check["exit_code"])
        if not final_check.get("pid_alive"):
            print(
                "[supervisor] FAIL: detached pipeline process disappeared without writing pipeline.rc",
                flush=True,
            )
            return True, 1
        return False, 0

    def _drain_and_sync_final(self, st: _SuperviseLoopState, *, final_rc: int, stage: str) -> int:
        try:
            tail = self._poll_remote(st.state_dir, st.log_offset)
            if tail.get("delta_b64"):
                sys.stdout.write(
                    base64.b64decode(tail["delta_b64"]).decode("utf-8", errors="replace")
                )
                sys.stdout.flush()
            self._write_local_heartbeat(tail, start_ts=st.start_ts, warn_cnt=st.warn_cnt)
        except _OPERATIONAL_ERRORS as exc:
            print(f"[supervisor] WARN: trailing log drain skipped: {exc}", flush=True)

        should_pull_holdout = bool(
            stage not in ("corpus", "patch-labels") and (stage != "render" or final_rc == 0)
        )
        print(
            f"[supervisor] Pre-teardown lightweight artifact sync (rc={final_rc}, holdout={should_pull_holdout})...",
            flush=True,
        )
        if final_rc in (0, 42):
            try:
                sync_ok = self.pull_checkpoints_and_outputs(pull_val_holdout=should_pull_holdout)
            except _OPERATIONAL_ERRORS as exc:
                print(
                    f"[supervisor] ERROR: pre-teardown artifact sync failed on rc={final_rc}: {exc}. "
                    f"Preserving VM '{self.session_name}' for --harvest-session recovery (exit 43).",
                    flush=True,
                )
                return 43
            if not sync_ok:
                print(
                    f"[supervisor] ERROR: pre-teardown artifact sync incomplete on rc={final_rc}. "
                    f"Preserving VM '{self.session_name}' for --harvest-session recovery (exit 43).",
                    flush=True,
                )
                return 43
        else:
            try:
                self.pull_checkpoints_and_outputs(pull_val_holdout=should_pull_holdout)
            except _OPERATIONAL_ERRORS as exc:
                print(
                    f"[supervisor] WARN: non-fatal pre-teardown sync failure on rc={final_rc}: {exc}",
                    flush=True,
                )
        return int(final_rc or 0)

    def launch_and_supervise(
        self, *, bundle_tar: Path, pipeline_args: list[str], stage: str
    ) -> int:
        state_dir = self._prepare_and_launch_remote(bundle_tar, pipeline_args)
        st = _SuperviseLoopState(start_ts=time.monotonic(), state_dir=state_dir)
        final_rc = 0

        while True:
            self._maybe_send_abort(st)
            try:
                poll_data = self._poll_remote(st.state_dir, st.log_offset)
                st.consec_errs = 0
            except _OPERATIONAL_ERRORS as exc:
                st.consec_errs += 1
                st.warn_cnt += 1
                backoff = min(30, 5 * (2 ** min(st.consec_errs - 1, 3)))
                print(
                    f"[supervisor] WARN: transient poll error ({st.consec_errs}/{MAX_CONSECUTIVE_POLL_ERRORS}); "
                    f"keeping VM '{self.session_name}' alive, retrying in {backoff}s ({exc})",
                    flush=True,
                )
                if st.consec_errs >= MAX_CONSECUTIVE_POLL_ERRORS:
                    print(
                        f"[supervisor] ERROR: exceeded {MAX_CONSECUTIVE_POLL_ERRORS} consecutive poll errors; "
                        f"preserving VM '{self.session_name}' for manual --harvest-session recovery (exit 43).",
                        flush=True,
                    )
                    return 43
                time.sleep(backoff)
                continue

            st.log_offset = int(poll_data["new_offset"])
            delta_b64 = str(poll_data.get("delta_b64") or "")
            if delta_b64:
                text = base64.b64decode(delta_b64).decode("utf-8", errors="replace")
                if "WARN:" in text or "Error" in text or "Traceback" in text:
                    st.warn_cnt += text.count("WARN:") + text.count("Traceback")
                sys.stdout.write(text)
                sys.stdout.flush()

            self._write_local_heartbeat(poll_data, start_ts=st.start_ts, warn_cnt=st.warn_cnt)
            self._maybe_pull_incremental_ckpt(poll_data, st)

            rc = poll_data.get("exit_code")
            if rc is not None:
                final_rc = int(rc)
                break
            if not bool(poll_data.get("pid_alive")):
                done, code = self._check_disappeared_pid(st)
                if done:
                    if code == 43:
                        return 43
                    final_rc = code
                    break
            if st.abort_sent and (time.monotonic() - st.abort_sent_ts) > 120.0:
                print(
                    "[supervisor] Abort grace window (120s) expired; breaking for pre-teardown pull.",
                    flush=True,
                )
                final_rc = 42
                break
            time.sleep(POLL_INTERVAL_SEC)

        return self._drain_and_sync_final(st, final_rc=final_rc, stage=stage)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Detached Colab supervisor CLI (lightweight artifact relay)"
    )
    parser.add_argument("--colab-bin", type=Path, required=True)
    parser.add_argument("--colab-config", type=Path, required=True)
    parser.add_argument("--colab-home", type=Path, required=True)
    parser.add_argument("--colab-token-file", type=Path, required=True)
    parser.add_argument("--xdg-data-home", type=Path, required=True)
    parser.add_argument("--xdg-cache-home", type=Path, required=True)
    parser.add_argument("--script-dir", type=Path, required=True)
    parser.add_argument("--repo-root", type=Path, required=True)
    parser.add_argument("--session-name", type=str, required=True)
    parser.add_argument("--gpu-tier", type=str, required=True)
    parser.add_argument("--remote-root", type=str, required=True)
    parser.add_argument("--bundle-tar", type=Path, default=None)
    parser.add_argument("--out-models-dir", type=Path, required=True)
    parser.add_argument("--resume-cache-dir", type=Path, required=True)
    parser.add_argument("--session-backup", type=Path, default=None)
    parser.add_argument("--stage", type=str, default="all")
    parser.add_argument("--cu-rate", type=float, default=None)
    parser.add_argument("--public-api", action="store_true", default=False)
    parser.add_argument("--resume", action="store_true", default=False)
    parser.add_argument("--harvest-only", action="store_true", default=False)
    parser.add_argument("pipeline_args", nargs=argparse.REMAINDER)
    args = parser.parse_args()

    p_args = list(args.pipeline_args)
    if p_args and p_args[0] == "--":
        p_args = p_args[1:]

    sup = ColabSupervisor(
        ColabSupervisorConfig(
            colab_bin=args.colab_bin,
            colab_config=args.colab_config,
            colab_home=args.colab_home,
            colab_token_file=args.colab_token_file,
            xdg_data_home=args.xdg_data_home,
            xdg_cache_home=args.xdg_cache_home,
            script_dir=args.script_dir,
            repo_root=args.repo_root,
            session_name=args.session_name,
            gpu_tier=args.gpu_tier,
            remote_root=args.remote_root,
            out_models_dir=args.out_models_dir,
            resume_cache_dir=args.resume_cache_dir,
            resume=args.resume,
            session_backup=args.session_backup,
            cu_rate=args.cu_rate,
            public_api=args.public_api,
        )
    )
    if args.harvest_only:
        return sup.harvest_session(pull_val_holdout=True)
    if args.bundle_tar is None:
        raise SystemExit("FAIL: --bundle-tar is required unless --harvest-only is set")
    return sup.launch_and_supervise(
        bundle_tar=args.bundle_tar, pipeline_args=p_args, stage=args.stage
    )


if __name__ == "__main__":
    raise SystemExit(main())
