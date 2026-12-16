# SPDX-License-Identifier: MPL-2.0
"""Offline storage, chunk-tar, sidecar override, telemetry, flock, and Colab supervisor parity checks."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any
from unittest.mock import patch

import numpy as np

import macrodoc_dev.colab_host.colab_supervisor as _cs
from macrodoc_dev.cleanroom.blender.blender_origami_cloth_render import (
    build_deterministic_scene_pools,
    recompute_scene_labels,
    synthesize_deformed_grid,
)
from macrodoc_dev.cleanroom.blender.patch_shard_labels import build_sidecar_labels
from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    ChunkBlockSampler,
    ChunkTarSpec,
    ChunkTarWriter,
    LabelOverrideStore,
    ShardDatasetIndex,
    ShardMetadata,
    ShardReader,
    TelemetryEvent,
    TelemetryLogger,
    cleanup_stale_tmps,
    derive_seed,
    encode_npz_bytes,
    repo_root,
    verify_chunk_complete,
)
from macrodoc_dev.cleanroom.core.origami_geometry import make_scene_rng
from macrodoc_dev.cleanroom.train.ml_ort_utils import evaluate_model_gates
from macrodoc_dev.cleanroom.train.ml_train_utils import PackedTensorFile, PackedTensorSpec
from macrodoc_dev.colab_host.colab_supervisor import ColabSupervisor, ColabSupervisorConfig
from macrodoc_dev.verify.eval_real_holdout import run_self_test as eval_holdout_self_test
from macrodoc_dev.verify.parity_geometry_checks import (
    require,
    verify_separable_2d_edt,
    verify_targa_raw_and_portrait_u8,
)


def build_synthetic_260_chunk_dataset(big_dir: Path, sample_raw_bytes: bytes) -> None:
    chunks_dir = big_dir / "chunks"
    writer = ChunkTarWriter(
        chunks_dir,
        0,
        ChunkTarSpec(
            start=0,
            count=1,
            seed=20261213,
            physics_level="fast",
            samples=4,
            compact_shards=True,
        ),
    )
    writer.add_shard(
        sample_raw_bytes,
        ShardMetadata(
            scene_idx=0,
            split="train",
            is_white_negative=False,
            det_j_min=0.95,
            doc_idx=0,
            deform_mode="origami_fold",
            hdri_id="h0",
            surface_id="s0",
        ),
    )
    manifest = writer.commit()
    base_rec = manifest["shards"][0]
    expanded_shards = [
        {
            **base_rec,
            "scene_idx": sidx,
            "split": "train" if sidx < 260 else "val",
            "is_white_negative": (sidx % 2) == 0,
        }
        for sidx in range(262)
    ]
    manifest["count"] = len(expanded_shards)
    manifest["rendered_count"] = len(expanded_shards)
    manifest["shards"] = expanded_shards
    (chunks_dir / "chunk_000000.manifest.json").write_text(json.dumps(manifest), encoding="utf-8")


def _verify_chunk_tar_layout_parity() -> None:
    with tempfile.TemporaryDirectory(prefix="macrodoc_chunk_test_") as td:
        troot = Path(td)
        layout_a = troot / "a_w1_c8"
        layout_b = troot / "b_w2_c4"
        stale = layout_a / "chunks" / "chunk_00000.tar.tmp.99999"
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_bytes(b"partial")
        removed = cleanup_stale_tmps(layout_a)
        require(removed == 1, f"expected 1 removed tmp, got {removed}")
        require(not stale.exists(), "stale tmp file still exists")

        samples: dict[int, dict[str, np.ndarray]] = {}
        w_a = ChunkTarWriter(
            layout_a / "chunks",
            0,
            ChunkTarSpec(
                start=0,
                count=8,
                seed=20261213,
                physics_level="fast",
                samples=4,
                compact_shards=True,
            ),
        )
        for idx in range(8):
            r = np.random.default_rng(derive_seed(20261213, idx, "chunk_test"))
            arr = {
                "rgb_736x512_u8": r.integers(0, 256, (16, 16, 3), dtype=np.uint8),
                "split": np.array(0 if idx < 6 else 1, dtype=np.int32),
            }
            samples[idx] = arr
            w_a.add_shard(
                encode_npz_bytes(arr, compresslevel=1),
                ShardMetadata(
                    scene_idx=idx,
                    split="train" if idx < 6 else "val",
                    is_white_negative=False,
                    det_j_min=0.95,
                    doc_idx=idx,
                    deform_mode="origami_fold",
                    hdri_id="h0",
                    surface_id="s0",
                ),
            )
        w_a.commit()

        for cid, st in ((0, 0), (1, 4)):
            w_b = ChunkTarWriter(
                layout_b / "chunks",
                cid,
                ChunkTarSpec(
                    start=st,
                    count=4,
                    seed=20261213,
                    physics_level="fast",
                    samples=4,
                    compact_shards=True,
                ),
            )
            for idx in range(st, st + 4):
                arr = samples[idx]
                w_b.add_shard(
                    encode_npz_bytes(arr, compresslevel=1),
                    ShardMetadata(
                        scene_idx=idx,
                        split="train" if idx < 6 else "val",
                        is_white_negative=False,
                        det_j_min=0.95,
                        doc_idx=idx,
                        deform_mode="origami_fold",
                        hdri_id="h0",
                        surface_id="s0",
                    ),
                )
            w_b.commit()

        t_skip0 = time.perf_counter()
        ok_a, _ = verify_chunk_complete(
            layout_a / "chunks",
            0,
            expected_start=0,
            expected_count=8,
            expected_seed=20261213,
            verify_sha256=False,
        )
        skip_sec = time.perf_counter() - t_skip0
        require(ok_a, f"Chunk skip check failed: ok={ok_a} sec={skip_sec}")
        require(skip_sec < 0.1, f"Chunk skip check too slow: sec={skip_sec}")

        tr_a, val_a = ShardDatasetIndex.discover_shards(layout_a, allow_tiny_overlap=True)
        tr_b, val_b = ShardDatasetIndex.discover_shards(layout_b, allow_tiny_overlap=True)
        require(len(tr_a) == len(tr_b) == 6, "train shard count mismatch across chunk layouts")
        require(len(val_a) == len(val_b) == 2, "val shard count mismatch across chunk layouts")
        ra = ShardReader()
        rb = ShardReader()
        try:
            for ref_a, ref_b in zip(tr_a + val_a, tr_b + val_b, strict=True):
                npz_a = ra.load_dict(ref_a)
                npz_b = rb.load_dict(ref_b)
                require(
                    np.array_equal(npz_a["rgb_736x512_u8"], npz_b["rgb_736x512_u8"]),
                    "chunk layout payload mismatch",
                )
        finally:
            ra.close()
            rb.close()

        tar_path = layout_a / "chunks" / "chunk_000000.tar"
        raw = tar_path.read_bytes()
        tar_path.write_bytes(raw[:-100])
        ok_bad, _ = verify_chunk_complete(layout_a / "chunks", 0, verify_sha256=True)
        require(not ok_bad, "Expected truncated tar chunk to fail SHA-256 verification")


def verify_determinism_and_atomic_chunk_resume() -> None:
    s0 = derive_seed(20261213, 7, "scene")
    s1 = derive_seed(20261213, 7, "scene")
    s2 = derive_seed(20261213, 8, "scene")
    s3 = derive_seed(20261213, 7, "typst_doc")
    require(s0 == s1, "derive_seed not deterministic")
    require(s0 not in {s2, s3}, "derive_seed collision across index/purpose")

    res_a = synthesize_deformed_grid(
        "origami_fold",
        make_scene_rng(derive_seed(20261213, 5, "scene")),
        physics_level="full",
    )
    res_b = synthesize_deformed_grid(
        "origami_fold",
        make_scene_rng(derive_seed(20261213, 5, "scene")),
        physics_level="full",
    )
    require(res_a["mode"] == res_b["mode"], "deform mode nondeterministic")
    require(np.array_equal(res_a["w_3d"], res_b["w_3d"]), "w_3d nondeterministic")
    require(np.array_equal(res_a["c_crease"], res_b["c_crease"]), "c_crease nondeterministic")
    require(np.array_equal(res_a["g0_uv"], res_b["g0_uv"]), "g0_uv nondeterministic")

    max_edt_err = verify_separable_2d_edt()
    _verify_chunk_tar_layout_parity()
    print(
        f"[parity] Determinism, 2D EDT (err={max_edt_err:.2e}), atomic .tmp cleanup, chunk os.pread & O(1) skip VERIFIED"
    )


def verify_gate_semantics_and_fp16_contract() -> None:
    smoke_ok, smoke_errs = evaluate_model_gates(
        "docseg",
        {
            "accuracy_ok": False,
            "size_ok": True,
            "finite_outputs": True,
            "contract_ok": True,
            "latency_ok": False,
        },
        smoke=True,
        cloud_gates=False,
        enforce_latency_gate=False,
    )
    require(smoke_ok, f"Smoke should tolerate untrained accuracy & cloud CPU latency: {smoke_errs}")
    require(not smoke_errs, f"Smoke reported unexpected errors: {smoke_errs}")

    smoke_bad_size, _ = evaluate_model_gates(
        "docseg",
        {
            "accuracy_ok": True,
            "size_ok": False,
            "finite_outputs": True,
            "contract_ok": True,
            "latency_ok": True,
            "size_bytes": 9_999_999,
        },
        smoke=True,
        cloud_gates=False,
        enforce_latency_gate=False,
    )
    require(not smoke_bad_size, "Smoke must still reject model byte-size budget violations")

    cloud_fail, errs = evaluate_model_gates(
        "uvdoc",
        {
            "accuracy_ok": False,
            "mesh_ok": True,
            "size_ok": True,
            "finite_outputs": True,
            "contract_ok": True,
            "latency_ok": True,
        },
        smoke=False,
        cloud_gates=True,
        enforce_latency_gate=False,
    )
    require(not cloud_fail, "cloud_gates should fail when accuracy_ok is False")
    require(any("convergence accuracy" in e for e in errs), f"missing accuracy error: {errs}")

    cloud_pass, errs = evaluate_model_gates(
        "uvdoc",
        {
            "accuracy_ok": True,
            "mesh_ok": True,
            "size_ok": True,
            "finite_outputs": True,
            "contract_ok": True,
            "latency_ok": True,
        },
        smoke=False,
        cloud_gates=True,
        enforce_latency_gate=True,
    )
    require(cloud_pass, f"cloud_gates should pass when all checks ok: {errs}")
    require(not errs, f"unexpected gate errors: {errs}")
    print("[parity] Smoke vs --cloud-gates gate semantics VERIFIED")


def _verify_label_override_and_packed_cache(troot: Path, rng: np.random.Generator) -> None:
    ov_dir = troot / "scene_ov"
    chunks_dir = ov_dir / "chunks"
    w_ov = ChunkTarWriter(
        chunks_dir,
        0,
        ChunkTarSpec(
            start=0,
            count=4,
            seed=20261213,
            physics_level="fast",
            samples=4,
            compact_shards=True,
            docs_count=32,
        ),
    )
    for sidx in range(4):
        dummy_arr = {
            "rgb_736x512_u8": np.full((3, 8, 8), sidx, dtype=np.uint8),
            "w_3d": np.zeros((3, 65, 45), dtype=np.float32),
            "g0_uv": np.zeros((2, 65, 45), dtype=np.float32),
            "c_crease": np.zeros((2, 65, 45), dtype=np.float32),
            "quad_corners_320": np.zeros((4, 2), dtype=np.float32),
            "det_j_min": np.array(0.0, dtype=np.float32),
        }
        w_ov.add_shard(
            encode_npz_bytes(dummy_arr, compresslevel=0),
            ShardMetadata(
                scene_idx=sidx,
                split="train" if sidx < 3 else "val",
                is_white_negative=False,
                det_j_min=0.95,
                doc_idx=sidx,
                deform_mode="origami_fold",
                hdri_id="h0",
                surface_id="s0",
            ),
        )
    w_ov.commit()
    build_sidecar_labels(
        ov_dir,
        scene_indices=[0, 1, 2, 3],
        seed=20261213,
        physics_level="fast",
        docs_count=32,
        workers=1,
    )
    ov_store = LabelOverrideStore.discover(ov_dir)
    if ov_store is None:
        raise AssertionError("LabelOverrideStore.discover returned None")
    pools = build_deterministic_scene_pools(32)
    tr_refs, va_refs = ShardDatasetIndex.discover_shards(ov_dir, allow_tiny_overlap=True)
    sampler = ChunkBlockSampler(tr_refs, block_chunks=2, seed=20261213)
    sampler.set_epoch(1)
    require(sorted(sampler) == list(range(len(tr_refs))), "ChunkBlockSampler permutation mismatch")
    rdr = ShardReader(label_override=ov_store)
    try:
        for ref in tr_refs + va_refs:
            d_ov = rdr.load_dict(ref, keys=("rgb_736x512_u8", "g0_uv", "c_crease", "det_j_min"))
            ref_lbl = recompute_scene_labels(
                ref.scene_idx, seed=20261213, physics_level="fast", pools=pools
            )
            require(np.allclose(d_ov["g0_uv"], ref_lbl["g0_uv"], atol=1e-6), "g0_uv override drift")
            require(
                np.allclose(d_ov["c_crease"], ref_lbl["c_crease"], atol=1e-6),
                "c_crease override drift",
            )
            require(
                abs(float(d_ov["det_j_min"]) - float(ref_lbl["det_j_min"])) < 1e-6,
                "det_j_min override drift",
            )
    finally:
        rdr.close()
    require(
        ov_store.read_labels(0, keys=("det_j_min",)) is not None,
        "ov_store.read_labels(0) returned None",
    )

    p_ov_spec = (("g0_uv", (2, 65, 45), np.float32),)
    ptf_ov = PackedTensorFile.build_or_open(
        PackedTensorSpec(
            cache_dir=troot / "packed_ov_cache",
            name="unit_ov",
            refs=tr_refs,
            field_specs=p_ov_spec,
            extract_fn=lambda ref, r: {"g0_uv": r.load_dict(ref, keys=("g0_uv",))["g0_uv"]},
            source_sig={"ov_sha": ov_store.meta["bin_sha256"]},
            min_free_gb=0.0,
            num_threads=2,
            label_override=ov_store,
        )
    )
    if ptf_ov is None:
        raise AssertionError("PackedTensorFile.build_or_open returned None for override cache")
    try:
        ref0 = recompute_scene_labels(
            tr_refs[0].scene_idx, seed=20261213, physics_level="fast", pools=pools
        )
        require(
            np.allclose(ptf_ov.read_record(0)["g0_uv"], ref0["g0_uv"], atol=1e-6),
            "packed override g0_uv mismatch",
        )
    finally:
        ptf_ov.close()
        ov_store.close()

    _verify_packed_cache_roundtrip_and_telemetry(troot, rng)


def _verify_packed_cache_roundtrip_and_telemetry(troot: Path, rng: np.random.Generator) -> None:
    live_tmp = troot / f".live_file.tmp.{os.getpid()}.12345"
    live_tmp.write_bytes(b"alive")
    dead_tmp = troot / ".dead_file.tmp.999999.12345"
    dead_tmp.write_bytes(b"dead")
    cleanup_stale_tmps(troot)
    require(live_tmp.is_file(), "cleanup_stale_tmps deleted live .tmp.<pid>.<tid>")
    require(not dead_tmp.exists(), "cleanup_stale_tmps missed dead .tmp.<pid>.<tid>")

    p_spec = (("a", (2, 4), np.float32), ("b", (3,), np.uint8), ("flag", (), np.uint8))
    p_recs = [
        {
            "a": rng.standard_normal((2, 4)).astype(np.float32),
            "b": rng.integers(0, 255, (3,), dtype=np.uint8),
            "flag": np.uint8(i % 2),
        }
        for i in range(5)
    ]
    ptf = PackedTensorFile.build_or_open(
        PackedTensorSpec(
            cache_dir=troot / "packed_cache",
            name="unit_test",
            refs=list(range(len(p_recs))),
            field_specs=p_spec,
            extract_fn=lambda idx, _r: p_recs[idx],
            source_sig={"unit": 1},
            min_free_gb=0.0,
            num_threads=2,
        )
    )
    if ptf is None:
        raise AssertionError("PackedTensorFile.build_or_open returned None on initial build")
    try:
        for i, expected in enumerate(p_recs):
            got = ptf.read_record(i)
            require(np.array_equal(got["a"], expected["a"]), "packed cache field 'a' mismatch")
            require(np.array_equal(got["b"], expected["b"]), "packed cache field 'b' mismatch")
            require(int(got["flag"]) == int(expected["flag"]), "packed cache field 'flag' mismatch")
    finally:
        ptf.close()

    ptf_hit = PackedTensorFile.build_or_open(
        PackedTensorSpec(
            cache_dir=troot / "packed_cache",
            name="unit_test",
            refs=list(range(len(p_recs))),
            field_specs=p_spec,
            extract_fn=lambda _idx, _r: (_ for _ in ()).throw(AssertionError("cache miss")),
            source_sig={"unit": 1},
            min_free_gb=0.0,
            num_threads=1,
        )
    )
    if ptf_hit is None:
        raise AssertionError("PackedTensorFile.build_or_open returned None on cache hit")
    ptf_hit.close()

    rebuilt_calls = 0

    def _rebuild_extract(idx: int, _r: ShardReader) -> dict[str, Any]:
        nonlocal rebuilt_calls
        rebuilt_calls += 1
        return p_recs[idx]

    ptf_new = PackedTensorFile.build_or_open(
        PackedTensorSpec(
            cache_dir=troot / "packed_cache",
            name="unit_test",
            refs=list(range(len(p_recs))),
            field_specs=p_spec,
            extract_fn=_rebuild_extract,
            source_sig={"unit": 2},
            min_free_gb=0.0,
            num_threads=1,
        )
    )
    if ptf_new is None:
        raise AssertionError("PackedTensorFile.build_or_open returned None on cache rebuild")
    require(rebuilt_calls == len(p_recs), f"expected {len(p_recs)} rebuilds, got {rebuilt_calls}")
    ptf_new.close()

    tl = TelemetryLogger(gpu_tier="L4")
    tl._start = time.monotonic() - 10.0
    trec = tl.emit(
        TelemetryEvent(
            event="chunk_done",
            stage="render_pool",
            scenes_done=76832,
            scenes_total=100000,
            session_scenes_done=32,
        )
    )
    require(
        2.5 <= trec["scenes_per_sec"] <= 4.0,
        f"Resumed TelemetryLogger rate polluted by skipped scenes: {trec}",
    )


def _verify_flock_sigkill_release() -> None:
    run_sh_text = (repo_root() / "scripts" / "train" / "run_colab_train.sh").read_text(
        encoding="utf-8"
    )
    m_lock = re.search(
        r"acquire_alloc_lock\(\)\s*\{.*?^release_alloc_lock\(\)\s*\{.*?^\}",
        run_sh_text,
        flags=re.DOTALL | re.MULTILINE,
    )
    if m_lock is None:
        raise AssertionError(
            "acquire_alloc_lock/release_alloc_lock not found in run_colab_train.sh"
        )
    with tempfile.TemporaryDirectory(prefix="macrodoc_lock_test_") as lock_td:
        lock_file = Path(lock_td) / ".alloc.lockfile"
        ready_file = Path(lock_td) / "ready"
        t_lk0 = time.perf_counter()
        bash_script = (
            "set -euo pipefail\n"
            f'ALLOC_LOCK_FILE="{lock_file}"\n'
            "ALLOC_LOCK_HELD=0\n"
            f"{m_lock.group(0)}\n"
            f'bash -c \'set -euo pipefail; ALLOC_LOCK_FILE="{lock_file}"; ALLOC_LOCK_HELD=0; {m_lock.group(0)}; acquire_alloc_lock; echo 1 > "{ready_file}"; sleep 30\' &\n'
            "holder_pid=$!\n"
            f'while [ ! -f "{ready_file}" ]; do sleep 0.05; done\n'
            f'if python3 -c \'import fcntl, sys; f=open(sys.argv[1], "a+"); fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)\' "{lock_file}" 2>/dev/null; then echo "FAIL: lock not held" >&2; kill -9 "$holder_pid" 2>/dev/null || true; exit 1; fi\n'
            'kill -9 "$holder_pid" 2>/dev/null || true\n'
            'wait "$holder_pid" 2>/dev/null || true\n'
            "acquire_alloc_lock\n"
            'test "$ALLOC_LOCK_HELD" -eq 1\n'
            "release_alloc_lock\n"
            'test "$ALLOC_LOCK_HELD" -eq 0\n'
        )
        subprocess.run(["bash", "-c", bash_script], check=True)
        lk_dt = time.perf_counter() - t_lk0
        require(lk_dt < 3.0, f"Kernel flock SIGKILL recovery took too long: {lk_dt:.2f}s")


def _make_mock_supervisor_config(
    td_p: Path,
    *,
    session_name: str,
    out_models_dir: Path,
    resume_cache_dir: Path,
    resume: bool,
    public_api: bool = False,
) -> ColabSupervisorConfig:
    return ColabSupervisorConfig(
        colab_bin=td_p / "fake_colab",
        colab_config=td_p / "cfg.json",
        colab_home=td_p / "home",
        colab_token_file=td_p / "tok.json",
        xdg_data_home=td_p / "xdg_d",
        xdg_cache_home=td_p / "xdg_c",
        script_dir=Path(__file__).resolve().parent,
        repo_root=repo_root(),
        session_name=session_name,
        gpu_tier="L4",
        remote_root="/content/mock",
        out_models_dir=out_models_dir,
        resume_cache_dir=resume_cache_dir,
        resume=resume,
        public_api=public_api,
    )


def _verify_lightweight_colab_supervisor() -> None:
    require(
        not hasattr(_cs, "SPLIT_CHUNK_BYTES"),
        "Bulk 20 MiB SPLIT_CHUNK_BYTES relay bloat must be deleted",
    )
    require(
        not hasattr(ColabSupervisor, "_sync_remote_chunks"),
        "Bulk _sync_remote_chunks must be deleted",
    )
    require(
        not hasattr(ColabSupervisor, "_pull_file_bundle"),
        "Bulk _pull_file_bundle must be deleted",
    )
    require(
        not hasattr(ColabSupervisor, "should_pull_chunks_on_exit"),
        "should_pull_chunks_on_exit must be deleted",
    )

    with tempfile.TemporaryDirectory(prefix="macrodoc_sup_offline_") as td_sup:
        td_p = Path(td_sup)
        local_resume = td_p / "local_resume"
        out_models = td_p / "out_models"
        (local_resume / "checkpoints").mkdir(parents=True, exist_ok=True)
        (local_resume / "out").mkdir(parents=True, exist_ok=True)
        (local_resume / "chunks").mkdir(parents=True, exist_ok=True)
        (local_resume / "checkpoints" / "uvdoc_ckpt.pt").write_bytes(b"ckpt-bytes")
        (local_resume / "out" / "uvdoc_crease_65x45.onnx").write_bytes(b"onnx-bytes")
        (local_resume / "chunks" / "chunk_000000.tar").write_bytes(b"bulk-chunk-must-not-upload")

        sup_lite = ColabSupervisor(
            _make_mock_supervisor_config(
                td_p,
                session_name="offline-lite-session",
                out_models_dir=out_models,
                resume_cache_dir=local_resume,
                resume=True,
                public_api=True,
            )
        )
        uploaded_remotes: list[str] = []
        with (
            patch.object(
                sup_lite,
                "batch_remote_stat",
                side_effect=lambda paths, **_k: {p: {"exists": False} for p in paths},
            ),
            patch.object(
                sup_lite,
                "_exec_json_marker",
                side_effect=lambda _code, _marker, **_k: {"ok": True},
            ),
            patch.object(
                sup_lite,
                "upload_file_safe",
                side_effect=lambda _lp, rp, **_k: uploaded_remotes.append(rp),
            ),
        ):
            sup_lite.rehydrate_resume_cache()
        require(
            "/content/mock/checkpoints/uvdoc_ckpt.pt" in uploaded_remotes,
            "missing checkpoint upload",
        )
        require(
            "/content/mock/out/uvdoc_crease_65x45.onnx" in uploaded_remotes,
            "missing onnx upload",
        )
        require(
            not any("chunks" in rp for rp in uploaded_remotes),
            f"Unexpected bulk chunk upload: {uploaded_remotes}",
        )

        remote_blobs = {
            "/content/mock/out/mobilenetv4_docseg_320.onnx": b"docseg-int8",
            "/content/mock/out/uvdoc_crease_65x45.onnx": b"uvdoc-int8",
            "/content/mock/out/uvdoc_crease_65x45_fp16.onnx": b"uvdoc-fp16",
            "/content/mock/out/validation_report.json": b'{"ok":true}',
            "/content/mock/out/val_holdout/chunks/chunk_000000.tar": b"holdout-tar",
            "/content/mock/out/val_holdout/chunks/chunk_000000.manifest.json": b"{}",
        }

        def _mock_stat(remote_paths: list[str], **_k: object) -> dict[str, dict[str, Any]]:
            return {
                p: (
                    {
                        "exists": True,
                        "size": len(remote_blobs[p]),
                        "sha256": hashlib.sha256(remote_blobs[p]).hexdigest(),
                    }
                    if p in remote_blobs
                    else {"exists": False}
                )
                for p in remote_paths
            }

        def _mock_dl_ok(
            remote_path: str,
            local_path: Path,
            *,
            stat_info: dict[str, Any] | None = None,
        ) -> bool:
            _ = stat_info
            if remote_path not in remote_blobs:
                return False
            local_path.parent.mkdir(parents=True, exist_ok=True)
            local_path.write_bytes(remote_blobs[remote_path])
            return True

        with (
            patch.object(sup_lite, "batch_remote_stat", side_effect=_mock_stat),
            patch.object(sup_lite, "download_file_safe", side_effect=_mock_dl_ok),
        ):
            require(sup_lite.harvest_session(pull_val_holdout=True) == 0, "harvest_session failed")
            require(
                (out_models / "uvdoc_crease_65x45_fp16.onnx").read_bytes() == b"uvdoc-fp16",
                "harvested fp16 content mismatch",
            )
            require(
                (out_models / "cloud_validation_report.json").read_bytes() == b'{"ok":true}',
                "harvested validation report mismatch",
            )
            require(
                (out_models / "val_holdout" / "chunks" / "chunk_000000.tar").read_bytes()
                == b"holdout-tar",
                "harvested val_holdout tar mismatch",
            )

        with (
            patch.object(sup_lite, "batch_remote_stat", side_effect=_mock_stat),
            patch.object(
                sup_lite,
                "download_file_safe",
                side_effect=lambda rp, lp, **_k: (
                    False if rp.endswith("uvdoc_crease_65x45.onnx") else _mock_dl_ok(rp, lp)
                ),
            ),
        ):
            require(
                sup_lite.harvest_session(pull_val_holdout=True) == 43,
                "expected exit code 43 on partial harvest failure",
            )

        _verify_colab_supervisor_poll_loop(td_p)


def _verify_colab_supervisor_poll_loop(td_p: Path) -> None:
    sup_loop = ColabSupervisor(
        _make_mock_supervisor_config(
            td_p,
            session_name="offline-loop-session",
            out_models_dir=td_p / "out_loop",
            resume_cache_dir=td_p / "loop_resume",
            resume=False,
        )
    )
    sup_loop.hb_json_path = td_p / "hb.json"
    sup_loop.hb_txt_path = td_p / "hb.txt"
    sup_loop.abort_sentinel = td_p / "no_abort"
    poll_seq = iter(
        [
            {
                "exit_code": None,
                "pid_alive": True,
                "heartbeat": {"stage": "docseg_train", "ckpt_seq": 10},
                "chunks_present": 1,
                "new_offset": 0,
                "delta_b64": "",
            },
            {
                "exit_code": None,
                "pid_alive": True,
                "heartbeat": {"stage": "uvdoc_train", "ckpt_seq": 1},
                "chunks_present": 1,
                "new_offset": 0,
                "delta_b64": "",
            },
            {
                "exit_code": 0,
                "pid_alive": False,
                "heartbeat": {"stage": "uvdoc_train", "ckpt_seq": 2},
                "chunks_present": 1,
                "new_offset": 0,
                "delta_b64": "",
            },
            {
                "exit_code": 0,
                "pid_alive": False,
                "heartbeat": {"stage": "uvdoc_train", "ckpt_seq": 2},
                "chunks_present": 1,
                "new_offset": 0,
                "delta_b64": "",
            },
        ]
    )
    pull_calls: list[bool] = []

    def _mock_loop_exec(
        code: str,
        marker: str,
        *,
        timeout: int = 120,
        env_vars: dict[str, str] | None = None,
        attempts: int = 3,
    ) -> dict[str, Any]:
        _ = (code, timeout, env_vars, attempts)
        if marker == "PREP:":
            return {"ok": True}
        if marker == "LAUNCH:":
            return {"pid": 12345}
        if marker == "POLL:":
            return next(poll_seq)
        raise AssertionError(f"unexpected marker {marker}")

    def _mock_pull(*, pull_val_holdout: bool = True) -> bool:
        pull_calls.append(pull_val_holdout)
        return not pull_val_holdout

    with (
        patch.object(sup_loop, "_exec_json_marker", side_effect=_mock_loop_exec),
        patch.object(sup_loop, "upload_file_safe", side_effect=lambda *_a, **_k: None),
        patch.object(sup_loop, "pull_checkpoints_and_outputs", side_effect=_mock_pull),
        patch.object(_cs, "POLL_INTERVAL_SEC", 0.0),
    ):
        dummy_bundle = td_p / "bundle.tar.gz"
        dummy_bundle.write_bytes(b"bundle")
        rc_43 = sup_loop.launch_and_supervise(
            bundle_tar=dummy_bundle, pipeline_args=[], stage="all"
        )
    require(rc_43 == 43, f"Expected exit code 43 on incomplete pre-teardown sync, got {rc_43}")
    require(pull_calls == [False, False, True], f"Unexpected pull sequence: {pull_calls}")


def verify_offline_unit_primitives() -> None:
    """Verify non-PyTorch offline primitives: TARGA_RAW, LabelOverrideStore v2 (H+delta),
    PackedTensorFile, ChunkBlockSampler, TelemetryLogger, kernel flock, lightweight ColabSupervisor,
    and Real-Photo Holdout self-test."""
    rng = np.random.default_rng(20261214)
    with tempfile.TemporaryDirectory(prefix="macrodoc_opt_prim_") as td:
        troot = Path(td)
        verify_targa_raw_and_portrait_u8(troot, rng)
        _verify_label_override_and_packed_cache(troot, rng)
    _verify_flock_sigkill_release()
    _verify_lightweight_colab_supervisor()
    require(eval_holdout_self_test()["self_test_passed"] is True, "holdout self_test failed")
    print(
        "[parity] Offline unit primitives (TARGA_RAW, LabelOverrideStore v2, PackedTensorFile, "
        "ChunkBlockSampler, flock, lightweight ColabSupervisor, Real-Photo Holdout) VERIFIED"
    )
