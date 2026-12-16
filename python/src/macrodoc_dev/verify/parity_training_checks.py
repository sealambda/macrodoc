# SPDX-License-Identifier: MPL-2.0
"""PyTorch, QAT, ORT Level3 latency, checkpoint resume, and training-primitive parity checks."""

from __future__ import annotations

import contextlib
import gc
import io
import json
import logging
import shutil
import tempfile
import time
import warnings
import weakref
from pathlib import Path
from typing import TYPE_CHECKING
from unittest.mock import patch

import numpy as np
import onnx
from onnx import numpy_helper
from PIL import Image

from macrodoc_dev.cleanroom.blender.patch_shard_labels import build_sidecar_labels
from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    BANNED_PROVENANCE_TOKENS,
    ShardDatasetIndex,
)
from macrodoc_dev.cleanroom.train.ml_train_utils import PackedTensorFile
from macrodoc_dev.cleanroom.train.train_docseg_320 import (
    DOCSEG_CONTRACT,
    DocSegOomStep,
    DocSegTrainConfig,
    _docseg_backward_with_oom_recovery,
    _make_scheduler as docseg_make_scheduler,
    _step_scheduler_safe as docseg_step_scheduler_safe,
    build_torch_docseg_model,
    export_static_qdq_int8,
    extract_projective_quad_corners,
    train_and_export as docseg_train_and_export,
)
from macrodoc_dev.cleanroom.train.train_uvdoc_crease_65x45 import (
    UVDOC_CONTRACT,
    UVDocLossInputs,
    UVDocOomStep,
    UVDocTrainConfig,
    _compute_uvdoc_loss,
    _uvdoc_backward_with_oom_recovery,
    build_torch_uvdoc_model,
    convert_fp32_to_fp16_io32,
    export_fp32_onnx,
    quantize_to_qdq_int8,
    train_and_export as uvdoc_train_and_export,
)
from macrodoc_dev.verify.parity_geometry_checks import require, verify_rust_arap_validator
from macrodoc_dev.verify.parity_storage_checks import (
    build_synthetic_260_chunk_dataset,
    verify_offline_unit_primitives,
)

if TYPE_CHECKING:
    import torch

try:
    import torch as _torch
except ImportError:
    _torch = None

try:
    import onnxruntime as _ort
except ImportError:
    _ort = None

try:
    from macrodoc_dev.cleanroom.train.qat_utils import (
        FakeQuantConv2d as _FakeQuantConv2d,
        collect_qat_activation_ranges as _collect_qat_activation_ranges,
        enable_qat_fake_quant as _enable_qat_fake_quant,
        fuse_conv_bn_in_place as _fuse_conv_bn_in_place,
        strip_qat_fake_quant as _strip_qat_fake_quant,
    )
except ImportError:
    _FakeQuantConv2d = None
    _collect_qat_activation_ranges = None
    _enable_qat_fake_quant = None
    _fuse_conv_bn_in_place = None
    _strip_qat_fake_quant = None


def _require_torch():
    if _torch is None:
        raise RuntimeError(
            "PyTorch is required for training parity checks; run via .direnv/ml-venv"
        )
    return _torch


def _require_ort():
    if _ort is None:
        raise RuntimeError(
            "onnxruntime is required for ORT latency parity checks; run via .direnv/ml-venv"
        )
    return _ort


def _require_qat_utils():
    if (
        _FakeQuantConv2d is None
        or _collect_qat_activation_ranges is None
        or _enable_qat_fake_quant is None
        or _fuse_conv_bn_in_place is None
        or _strip_qat_fake_quant is None
    ):
        raise RuntimeError("qat_utils (PyTorch) is required for QAT parity checks")
    return (
        _FakeQuantConv2d,
        _collect_qat_activation_ranges,
        _enable_qat_fake_quant,
        _fuse_conv_bn_in_place,
        _strip_qat_fake_quant,
    )


def verify_cjk_and_model_budgets(corpus_dir: Path) -> None:
    manifest_path = corpus_dir / "provenance_manifest.json"
    mdata = json.loads(manifest_path.read_text(encoding="utf-8"))
    serialized = json.dumps(mdata).lower()
    for banned in BANNED_PROVENANCE_TOKENS:
        if banned in serialized:
            raise SystemExit(f"FAIL: banned token '{banned}' in Typst manifest")
    cjk_items = [
        it
        for it in mdata.get("items", [])
        if it.get("template") == "multilingual_prose" and "CJK" in it.get("scripts", [])
    ]
    if not cjk_items:
        raise SystemExit("FAIL: Typst corpus missing multilingual_prose template with CJK scripts")
    typ_text = (corpus_dir / cjk_items[0]["typ_relpath"]).read_text(encoding="utf-8")
    for font_name in ("Noto Sans CJK SC", "Noto Sans CJK JP", "Noto Sans CJK KR"):
        if font_name not in typ_text:
            raise SystemExit(f"FAIL: CJK template source missing {font_name}")
    png_path = corpus_dir / cjk_items[0]["png_relpath"]
    with Image.open(png_path) as im:
        arr = np.asarray(im.convert("L"), dtype=np.uint8)
    # ZH/JA/KO lines sit around rows 28%-48% on the 724pt page; verify non-blank glyph ink.
    ink_frac = float(np.mean(arr[int(arr.shape[0] * 0.28) : int(arr.shape[0] * 0.48), :] < 200))
    if ink_frac < 0.005:
        raise SystemExit(
            f"FAIL: CJK template {png_path} appears blank in CJK region (ink_frac={ink_frac:.4f})"
        )

    # Verify projective 4-corner accuracy on tilted trapezoid
    gt = np.array([[30.0, 16.0], [130.0, 24.0], [12.0, 106.0], [148.0, 96.0]], dtype=np.float32)
    poly = np.array([gt[0], gt[1], gt[3], gt[2]], dtype=np.float32)
    yy, xx = np.mgrid[0:120, 0:160]
    px = xx + 0.5
    py = yy + 0.5
    inside = np.ones((120, 160), dtype=bool)
    for e in range(4):
        a, b = poly[e], poly[(e + 1) % 4]
        inside &= ((b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0])) >= 0
    mask = np.where(inside, 0.95, 0.0).astype(np.float32)
    pred = extract_projective_quad_corners(mask)
    if pred is None:
        raise SystemExit("FAIL: extract_projective_quad_corners returned None on valid trapezoid")
    corner_err = float(np.linalg.norm(pred - gt * 2.0, axis=-1).mean())
    if corner_err >= 2.0:
        raise SystemExit(f"FAIL: projective trapezoid corner error {corner_err:.3f} px >= 2.0 px")

    # Verify UVDocCreaseNet parameter budget (~6.5M - 7.8M)
    uv_params = sum(p.numel() for p in build_torch_uvdoc_model().parameters())
    if not (6_500_000 <= uv_params <= 7_800_000):
        raise SystemExit(f"FAIL: UVDocCreaseNet param_count={uv_params} outside [6.5M, 7.8M]")
    print(
        f"[parity] CJK ink_frac={ink_frac:.3f}, trapezoid corner_err={corner_err:.3f}px, "
        f"UVDocCreaseNet params={uv_params:,} VERIFIED"
    )


def verify_smoke_ort_latency(docseg_calib: list[np.ndarray], uvdoc_calib: list[np.ndarray]) -> None:
    ort = _require_ort()
    torch = _require_torch()

    torch.manual_seed(20261213)
    log_buf = io.StringIO()
    log_handler = logging.StreamHandler(log_buf)
    root_logger = logging.getLogger()
    root_logger.addHandler(log_handler)
    try:
        with (
            tempfile.TemporaryDirectory(prefix="macrodoc_parity_ort_") as td,
            warnings.catch_warnings(record=True) as caught,
        ):
            warnings.simplefilter("always")
            tdir = Path(td)
            ds_onnx = tdir / "docseg_qdq.onnx"
            ds_model = build_torch_docseg_model()
            export_static_qdq_int8(ds_model, docseg_calib[:16], ds_onnx)
            ds_bytes = ds_onnx.stat().st_size

            uv_fp32 = tdir / "uvdoc_fp32.onnx"
            uv_onnx = tdir / "uvdoc_qdq.onnx"
            uv_fp16 = tdir / "uvdoc_fp16.onnx"
            uv_model = build_torch_uvdoc_model()
            export_fp32_onnx(uv_model, uv_fp32)
            quantize_to_qdq_int8(uv_fp32, uvdoc_calib[:16], uv_onnx)
            convert_fp32_to_fp16_io32(uv_fp32, uv_fp16)
            uv_bytes = uv_onnx.stat().st_size
            uv_fp16_bytes = uv_fp16.stat().st_size

            onnx_deprecations = [
                str(w.message)
                for w in caught
                if issubclass(w.category, DeprecationWarning)
                and ("torch.onnx" in str(w.filename) or "TorchScript" in str(w.message))
            ]
            if onnx_deprecations:
                raise SystemExit(
                    f"FAIL: unexpected ONNX export DeprecationWarning(s): {onnx_deprecations}"
                )

            def bench_ort(
                path: Path, in_name: str, samples: list[np.ndarray], runs: int = 20
            ) -> float:
                opts = ort.SessionOptions()
                opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
                opts.intra_op_num_threads = 4
                sess = ort.InferenceSession(
                    str(path), sess_options=opts, providers=["CPUExecutionProvider"]
                )
                for _ in range(4):
                    sess.run(None, {in_name: samples[0][None, ...]})
                times = []
                for i in range(runs):
                    x = samples[i % len(samples)][None, ...]
                    t0 = time.perf_counter()
                    outs = sess.run(None, {in_name: x})
                    times.append((time.perf_counter() - t0) * 1000.0)
                    for o in outs:
                        if not np.all(np.isfinite(np.asarray(o))):
                            raise SystemExit(f"FAIL: non-finite ORT output in {path.name}")
                return float(np.mean(times))

            ds_ms = bench_ort(ds_onnx, "frame_ycrcb_hp", docseg_calib)
            uv_ms = bench_ort(uv_onnx, "rgb_proxy", uvdoc_calib)

            print(
                f"[parity] Smoke ORT Level3: DocSeg-320={ds_bytes} B ({ds_ms:.2f} ms), "
                f"UVDoc-65x45={uv_bytes} B ({uv_ms:.2f} ms), FP16-pivot={uv_fp16_bytes} B"
            )
            if (
                ds_bytes > DOCSEG_CONTRACT["max_int8_bytes"]
                or ds_ms > DOCSEG_CONTRACT["max_ort_level3_ms"]
            ):
                raise SystemExit(
                    f"FAIL: DocSeg smoke budget exceeded ({ds_bytes} B, {ds_ms:.2f} ms)"
                )
            if (
                uv_bytes > UVDOC_CONTRACT["max_int8_bytes"]
                or uv_ms > UVDOC_CONTRACT["max_ort_level3_ms"]
            ):
                raise SystemExit(
                    f"FAIL: UVDoc smoke budget exceeded ({uv_bytes} B, {uv_ms:.2f} ms)"
                )
            if uv_fp16_bytes > UVDOC_CONTRACT["max_fp16_pivot_bytes"]:
                raise SystemExit(
                    f"FAIL: UVDoc FP16 pivot exceeded {UVDOC_CONTRACT['max_fp16_pivot_bytes']} B ({uv_fp16_bytes} B)"
                )
    finally:
        root_logger.removeHandler(log_handler)
    ort_logs = log_buf.getvalue()
    if "pre-processing before quantization" in ort_logs:
        raise SystemExit(f"FAIL: ORT quantization pre-processing warning emitted:\n{ort_logs}")


def _verify_stage_done_negative_checks(
    data_dir: Path,
    ds_onnx: Path,
    work_root: Path,
) -> None:
    torch = _require_torch()
    mismatch_ckpt = work_root / "mismatch_ckpt"
    mismatch_ckpt.mkdir(parents=True, exist_ok=True)
    torch.save(
        {
            "stage": "done",
            "epoch": 24,
            "ckpt_seq": 39,
            "config": {
                "train_count": 999_999,
                "epochs": 24,
                "teacher_epochs": 10,
                "qat_epochs": 4,
                "distill_teacher": True,
                "qat": True,
            },
        },
        mismatch_ckpt / "docseg_ckpt.pt",
    )
    mismatch_onnx = work_root / "mismatch_docseg.onnx"
    shutil.copyfile(ds_onnx, mismatch_onnx)
    ds_retrained = docseg_train_and_export(
        DocSegTrainConfig(
            data_dir=data_dir,
            out_onnx=mismatch_onnx,
            epochs=1,
            batch_size=4,
            lr=1.5e-3,
            smoke=True,
            distill_teacher=False,
            qat=False,
            checkpoint_dir=mismatch_ckpt,
            resume=True,
            use_packed_cache=False,
        )
    )
    require(
        not ds_retrained.get("resumed_done"),
        "Mismatched train_count must NOT trigger stage=='done' O(1) skip",
    )

    patched_dir = work_root / "patched_sidecar_dataset"
    shutil.copytree(data_dir, patched_dir, ignore=shutil.ignore_patterns("chunks"))
    pat_tr, _ = ShardDatasetIndex.discover_shards(patched_dir, allow_tiny_overlap=True)
    build_sidecar_labels(
        patched_dir,
        scene_indices=sorted(r.scene_idx for r in pat_tr),
        seed=20261213,
        physics_level="fast",
        docs_count=32,
        workers=1,
    )
    pat_ckpt = work_root / "pat_ckpt"
    pat_ckpt.mkdir(parents=True, exist_ok=True)
    torch.save(
        {
            "stage": "done",
            "epoch": 24,
            "ckpt_seq": 39,
            "config": {
                "train_count": len(pat_tr),
                "epochs": 24,
                "teacher_epochs": 10,
                "qat_epochs": 4,
                "distill_teacher": False,
                "qat": False,
            },
        },
        pat_ckpt / "docseg_ckpt.pt",
    )
    pat_onnx = work_root / "nested_new_dir" / "pat_docseg.onnx"
    pat_onnx.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(ds_onnx, pat_onnx)
    ds_pat = docseg_train_and_export(
        DocSegTrainConfig(
            data_dir=patched_dir,
            out_onnx=pat_onnx,
            epochs=1,
            batch_size=4,
            lr=1.5e-3,
            smoke=True,
            distill_teacher=False,
            qat=False,
            checkpoint_dir=pat_ckpt,
            resume=True,
            use_packed_cache=False,
        )
    )
    require(
        not ds_pat.get("resumed_done"),
        "New labels_override.bin must invalidate pre-patch stage=='done' checkpoint",
    )

    nested_uv_onnx = work_root / "brand_new_subdir" / "uvdoc_nested.onnx"
    uv_nested = uvdoc_train_and_export(
        UVDocTrainConfig(
            data_dir=data_dir,
            out_onnx=nested_uv_onnx,
            epochs=1,
            batch_size=2,
            lr=1.0e-3,
            smoke=True,
            force_fp16_pivot=False,
            distill_teacher=False,
            qat=False,
            use_packed_cache=False,
        )
    )
    require(nested_uv_onnx.is_file(), "UVDoc failed with non-existent out_onnx.parent")
    require(bool(uv_nested["size_ok"]), "UVDoc failed with non-existent out_onnx.parent")


def verify_stage_done_o1_resume(
    *,
    data_dir: Path,
    ds_onnx: Path,
    uv_onnx: Path,
    work_root: Path,
) -> None:
    """Regression test: stage=='done' checkpoints with matching train_count & existing ONNX must
    execute O(1) validation immediately even if default epoch counts changed, without building
    PackedTensorFile caches or retraining (and mismatched train_count must NOT falsely skip)."""
    torch = _require_torch()

    work_root.mkdir(parents=True, exist_ok=True)
    sample_npz_path = sorted(data_dir.glob("shard_*.npz"))[0]
    big_dir = work_root / "big_260_dataset"
    build_synthetic_260_chunk_dataset(big_dir, sample_npz_path.read_bytes())

    ckpt_dir = work_root / "ckpts"
    ckpt_dir.mkdir(parents=True, exist_ok=True)
    torch.save(
        {
            "stage": "done",
            "epoch": 24,
            "ckpt_seq": 39,
            "config": {
                "train_count": 260,
                "epochs": 24,
                "teacher_epochs": 10,
                "qat_epochs": 4,
                "distill_teacher": True,
                "qat": True,
            },
        },
        ckpt_dir / "docseg_ckpt.pt",
    )
    torch.save(
        {
            "stage": "done",
            "epoch": 28,
            "ckpt_seq": 45,
            "precision": "int8",
            "param_count": 7_134_078,
            "config": {
                "arch_version": "projective_h_delta_v2",
                "train_count": 260,
                "epochs": 28,
                "teacher_epochs": 12,
                "qat_epochs": 4,
                "distill_teacher": True,
                "qat": True,
            },
        },
        ckpt_dir / "uvdoc_ckpt.pt",
    )

    def _forbid_packed_cache(*_args: object, **_kwargs: object) -> None:
        raise AssertionError(
            "PackedTensorFile.build_or_open must NOT be called when resuming stage=='done'"
        )

    with patch.object(PackedTensorFile, "build_or_open", side_effect=_forbid_packed_cache):
        t0 = time.perf_counter()
        ds_resumed = docseg_train_and_export(
            DocSegTrainConfig(
                data_dir=big_dir,
                out_onnx=ds_onnx,
                epochs=20,
                batch_size=64,
                lr=1.8e-3,
                smoke=False,
                distill_teacher=True,
                teacher_epochs=8,
                qat=True,
                qat_epochs=4,
                checkpoint_dir=ckpt_dir,
                resume=True,
                use_packed_cache=True,
            )
        )
        uv_resumed = uvdoc_train_and_export(
            UVDocTrainConfig(
                data_dir=big_dir,
                out_onnx=uv_onnx,
                epochs=24,
                batch_size=32,
                lr=1.6e-3,
                smoke=False,
                force_fp16_pivot=False,
                distill_teacher=True,
                teacher_epochs=10,
                qat=True,
                qat_epochs=4,
                checkpoint_dir=ckpt_dir,
                resume=True,
                use_packed_cache=True,
            )
        )
        elapsed_o1 = time.perf_counter() - t0
        require(ds_resumed.get("resumed_done") is True, f"DocSeg O(1) resume failed: {ds_resumed}")
        require(ds_resumed.get("epochs") == 24, f"DocSeg O(1) resume failed: {ds_resumed}")
        require(uv_resumed.get("resumed_done") is True, f"UVDoc O(1) resume failed: {uv_resumed}")
        require(uv_resumed.get("epochs") == 28, f"UVDoc O(1) resume failed: {uv_resumed}")
        require(
            not (ckpt_dir / "cache").exists(),
            "stage=='done' resume must not create packed cache directory",
        )

    _verify_stage_done_negative_checks(data_dir, ds_onnx, work_root)
    print(
        f"[parity] Backward-compatible stage=='done' O(1) resume + sidecar invalidation + missing parent mkdir ({elapsed_o1:.2f}s) VERIFIED"
    )


def verify_distill_and_qat_smoke(data_dir: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="macrodoc_parity_kd_qat_") as td:
        tdir = Path(td)
        ds_rep = docseg_train_and_export(
            DocSegTrainConfig(
                data_dir=data_dir,
                out_onnx=tdir / "docseg_kd_qat.onnx",
                epochs=1,
                batch_size=4,
                lr=1.5e-3,
                smoke=True,
                distill_teacher=True,
                teacher_epochs=1,
                qat=True,
                qat_epochs=1,
            )
        )
        uv_rep = uvdoc_train_and_export(
            UVDocTrainConfig(
                data_dir=data_dir,
                out_onnx=tdir / "uvdoc_kd_qat.onnx",
                epochs=1,
                batch_size=2,
                lr=1.0e-3,
                smoke=True,
                force_fp16_pivot=False,
                distill_teacher=True,
                teacher_epochs=1,
                qat=True,
                qat_epochs=1,
            )
        )
        if not (
            ds_rep["size_ok"]
            and ds_rep["latency_ok"]
            and ds_rep["distill_teacher"]
            and ds_rep["qat"]
        ):
            raise SystemExit(f"FAIL: DocSeg distill+QAT smoke failed: {ds_rep}")
        if not (
            uv_rep["size_ok"]
            and uv_rep["latency_ok"]
            and uv_rep["mesh_ok"]
            and uv_rep["distill_teacher"]
            and uv_rep["qat"]
        ):
            raise SystemExit(f"FAIL: UVDoc distill+QAT smoke failed: {uv_rep}")
        print(
            f"[parity] Distill+QAT smoke PASSED: DocSeg={ds_rep['size_bytes']} B ({ds_rep['ort_level3_mean_ms']} ms), "
            f"UVDoc={uv_rep['size_bytes']} B ({uv_rep['ort_level3_mean_ms']} ms, min_det_j={uv_rep['rust_arap_report']['min_det_j']})"
        )
        verify_stage_done_o1_resume(
            data_dir=data_dir,
            ds_onnx=tdir / "docseg_kd_qat.onnx",
            uv_onnx=tdir / "uvdoc_kd_qat.onnx",
            work_root=tdir / "done_resume_regression",
        )


def _verify_uvdoc_bf16_and_loss_edge_cases(g0_good: np.ndarray) -> None:
    torch = _require_torch()
    uv_bf16 = build_torch_uvdoc_model().eval()
    x_bf = torch.rand((1, 3, 736, 512))
    with torch.inference_mode(), torch.amp.autocast("cpu", dtype=torch.bfloat16):
        w_bf, g_bf, c_bf, h_bf, d_bf = uv_bf16.forward_train(x_bf)
    require(w_bf.dtype == torch.float32, "w_bf dtype not float32")
    require(g_bf.dtype == torch.float32, "g_bf dtype not float32")
    require(c_bf.dtype == torch.float32, "c_bf dtype not float32")
    require(h_bf.dtype == torch.float32, "h_bf dtype not float32")
    require(d_bf.dtype == torch.float32, "d_bf dtype not float32")

    for case_name, crease_val, unsh_flags in (
        ("all_neg_no_unsh", 0.0, [False, False]),
        ("all_pos_mixed_unsh", 1.0, [True, False]),
        ("mixed_all_unsh", 0.5, [True, True]),
    ):
        pw = torch.zeros((2, 3, 65, 45), requires_grad=True)
        pg = torch.from_numpy(np.stack([g0_good, g0_good], axis=0)).requires_grad_(True)
        pc = torch.zeros((2, 2, 65, 45), requires_grad=True)
        pgc = pg.detach().clone().requires_grad_(True)
        pdelta = torch.zeros((2, 2, 65, 45), requires_grad=True)
        gw = torch.zeros((2, 3, 65, 45))
        gg = torch.from_numpy(np.stack([g0_good, g0_good], axis=0))
        gdelta = torch.zeros((2, 2, 65, 45))
        gc_t = torch.full((2, 2, 65, 45), float(crease_val))
        if case_name == "mixed_all_unsh":
            gc_t[:, :, :32, :] = 0.0
            gc_t[:, :, 32:, :] = 1.0
        unsh = torch.randint(0, 256, (2, 3, 256, 192), dtype=torch.uint8)
        has_unsh = torch.tensor(unsh_flags, dtype=torch.bool)
        loss = _compute_uvdoc_loss(
            UVDocLossInputs(
                p_w=pw,
                p_uv=pg,
                c_logits=pc,
                t_w=gw,
                t_uv=gg,
                t_c=gc_t,
                t_unshaded_u8=unsh,
                has_unshaded=has_unsh,
                teacher_outputs=(gw, gg, torch.zeros_like(gc_t)),
                p_uv_coarse=pgc,
                p_delta_uv=pdelta,
                t_delta_uv=gdelta,
            )
        )
        require(
            bool(torch.isfinite(loss)), f"Non-finite UVDoc loss in edge case {case_name}: {loss}"
        )
        loss.backward()
        for t in (pw, pg, pc, pgc, pdelta):
            if t.grad is None:
                raise AssertionError(f"Missing grad in {case_name}")
            require(bool(torch.all(torch.isfinite(t.grad))), f"Non-finite grad in {case_name}")


def _verify_docseg_bn_fusion_and_qat_scales() -> None:
    torch = _require_torch()
    (
        fake_quant_conv2d,
        collect_qat_activation_ranges,
        enable_qat_fake_quant,
        fuse_conv_bn_in_place,
        strip_qat_fake_quant,
    ) = _require_qat_utils()

    ds_qat = build_torch_docseg_model().eval()
    x_ds_probe = torch.randint(0, 256, (1, 240, 320, 4), dtype=torch.uint8)
    with torch.inference_mode():
        ref_ds = ds_qat(x_ds_probe)
    ds_fused = fuse_conv_bn_in_place(ds_qat)
    require(ds_fused > 0, "Expected DocSeg BN fusion to fold Conv2d+BatchNorm2d pairs")
    with torch.inference_mode():
        fused_ds = ds_qat(x_ds_probe)
    for a, b in zip(ref_ds, fused_ds, strict=True):
        require(float((a - b).abs().max()) < 1e-4, f"DocSeg BN fusion drift: {(a - b).abs().max()}")

    wrapped = enable_qat_fake_quant(ds_qat)
    require(wrapped > 0, "Expected QAT to wrap backbone Conv2d layers")
    require(
        not isinstance(ds_qat.stem[0], fake_quant_conv2d),
        "Expected DocSeg stem.0 excluded from QAT fake-quant",
    )
    for hname in ("head_doc", "head_edge", "head_finger"):
        mod = getattr(ds_qat, hname)
        require(
            not isinstance(mod, fake_quant_conv2d),
            f"Expected {hname} excluded from QAT fake-quant",
        )
    ds_qat.train()
    _ = ds_qat(x_ds_probe)
    qat_ranges = collect_qat_activation_ranges(ds_qat)
    require(
        len(qat_ranges) == wrapped,
        f"Expected {wrapped} QAT activation ranges, got {len(qat_ranges)}",
    )
    require(strip_qat_fake_quant(ds_qat) == wrapped, "strip_qat_fake_quant count mismatch")
    with tempfile.TemporaryDirectory(prefix="macrodoc_qat_scale_") as qdir:
        q_onnx = Path(qdir) / "docseg_qat_scales.onnx"
        export_static_qdq_int8(
            ds_qat,
            [x_ds_probe[0].numpy()],
            q_onnx,
            qat_act_abs_max=qat_ranges,
        )
        qm = onnx.load(str(q_onnx))
        inits = {init.name: numpy_helper.to_array(init) for init in qm.graph.initializer}
        expected_scales = {round(v / 127.0, 5) for v in qat_ranges.values()}
        ql_scales: set[float] = set()
        for node in qm.graph.node:
            if node.op_type == "QuantizeLinear" and len(node.input) >= 2 and node.input[1] in inits:
                arr = inits[node.input[1]]
                if arr.ndim == 0 or arr.size == 1:
                    ql_scales.add(round(float(np.asarray(arr).reshape(-1)[0]), 5))
        matched_scales = expected_scales & ql_scales
        require(
            bool(matched_scales),
            "Expected QAT activation scales preserved in QDQ QuantizeLinear initializers "
            f"(expected sample={sorted(expected_scales)[:5]}, found sample={sorted(ql_scales)[:5]})",
        )


def _verify_uvdoc_bn_fusion_and_qat_scales() -> None:
    torch = _require_torch()
    (
        fake_quant_conv2d,
        _collect_qat_activation_ranges,
        enable_qat_fake_quant,
        fuse_conv_bn_in_place,
        strip_qat_fake_quant,
    ) = _require_qat_utils()

    uv_qat = build_torch_uvdoc_model().eval()
    x_uv_probe = torch.rand((1, 3, 736, 512), dtype=torch.float32)
    with torch.inference_mode():
        ref_uv = uv_qat(x_uv_probe)
    uv_fused = fuse_conv_bn_in_place(uv_qat)
    require(
        uv_fused > 0,
        "Expected UVDoc BN fusion to fold Sequential and BottleneckDilatedBlock pairs",
    )
    with torch.inference_mode():
        fused_uv = uv_qat(x_uv_probe)
    for a, b in zip(ref_uv, fused_uv, strict=True):
        require(float((a - b).abs().max()) < 1e-4, f"UVDoc BN fusion drift: {(a - b).abs().max()}")

    uv_wrapped = enable_qat_fake_quant(uv_qat)
    require(uv_wrapped > 0, "Expected QAT to wrap UVDoc backbone Conv2d layers")
    require(
        not isinstance(uv_qat.enc1[0][0], fake_quant_conv2d),
        "Expected UVDoc enc1.0.0 excluded from QAT fake-quant",
    )
    require(
        isinstance(uv_qat.enc1[1][0], fake_quant_conv2d),
        "Expected UVDoc enc1.1.0 wrapped in FakeQuantConv2d",
    )
    require(
        not isinstance(uv_qat.coarse_attn, fake_quant_conv2d),
        "Expected UVDoc coarse_attn excluded from QAT",
    )
    require(strip_qat_fake_quant(uv_qat) == uv_wrapped, "UVDoc strip_qat_fake_quant mismatch")


def _verify_docseg_oom_recovery() -> None:
    torch = _require_torch()
    oom_exc = getattr(torch, "OutOfMemoryError", torch.cuda.OutOfMemoryError)
    cpu_dev = torch.device("cpu")

    ds_oom_mod = build_torch_docseg_model()
    ds_oom_opt = torch.optim.SGD(ds_oom_mod.parameters(), lr=1e-3)
    ds_orig_ff = ds_oom_mod.forward_features
    ds_refs: list[weakref.ReferenceType[torch.Tensor]] = []
    ds_alive_on_retry: list[int] = []

    def _ds_oom_backward(x: torch.Tensor) -> tuple[torch.Tensor, ...]:
        dl, pe, fl = ds_orig_ff(x)
        ds_refs.append(weakref.ref(dl))
        dl.register_hook(lambda _g: (_ for _ in ()).throw(oom_exc("simulated backward OOM")))
        return dl, pe, fl

    def _ds_spy_retry(x: torch.Tensor) -> tuple[torch.Tensor, ...]:
        gc.collect()
        ds_alive_on_retry.append(sum(1 for r in ds_refs if r() is not None))
        return ds_orig_ff(x)

    ds_loss, ds_chunks = _docseg_backward_with_oom_recovery(
        DocSegOomStep(
            xb_t=torch.randint(0, 256, (4, 240, 320, 4), dtype=torch.uint8),
            td_t=torch.zeros((4, 1, 120, 160)),
            te_t=torch.zeros((4, 2, 120, 160)),
            tf_t=torch.zeros((4, 1, 120, 160)),
            wt_t=torch.ones((4,)),
            pos_w=torch.tensor([24.0]),
            device=cpu_dev,
            amp_ctx_fn=contextlib.nullcontext,
            forward_fn=_ds_oom_backward,
            eager_forward_fn=_ds_spy_retry,
            optimizer=ds_oom_opt,
            micro_chunks=1,
            stage_label="DocSeg-OOM-Test",
        )
    )
    require(ds_chunks == 2, f"DocSeg OOM recovery failed: chunks={ds_chunks} loss={ds_loss}")
    require(bool(torch.isfinite(ds_loss)), f"DocSeg OOM recovery loss non-finite: {ds_loss}")
    require(bool(ds_alive_on_retry), "DocSeg retry spy never invoked")
    require(
        ds_alive_on_retry[0] == 0,
        f"DocSeg failed autograd graph still alive on retry: {ds_alive_on_retry}",
    )
    require(
        any(
            p.grad is not None and bool(torch.all(torch.isfinite(p.grad)))
            for p in ds_oom_mod.parameters()
        ),
        "DocSeg OOM recovery produced no finite grads",
    )


def _verify_uvdoc_oom_recovery(g0_good: np.ndarray) -> None:
    torch = _require_torch()
    oom_exc = getattr(torch, "OutOfMemoryError", torch.cuda.OutOfMemoryError)
    cpu_dev = torch.device("cpu")

    uv_oom_mod = build_torch_uvdoc_model()
    uv_oom_opt = torch.optim.SGD(uv_oom_mod.parameters(), lr=1e-3)
    uv_orig_ft = uv_oom_mod.forward_train
    uv_refs: list[weakref.ReferenceType[torch.Tensor]] = []
    uv_alive_on_retry: list[int] = []

    def _uv_oom_backward(x: torch.Tensor) -> tuple[torch.Tensor, ...]:
        pw, puv, cl, ph_uv, pdelta = uv_orig_ft(x)
        uv_refs.append(weakref.ref(puv))
        puv.register_hook(lambda _g: (_ for _ in ()).throw(oom_exc("simulated backward OOM")))
        return pw, puv, cl, ph_uv, pdelta

    def _uv_spy_retry(x: torch.Tensor) -> tuple[torch.Tensor, ...]:
        gc.collect()
        uv_alive_on_retry.append(sum(1 for r in uv_refs if r() is not None))
        return uv_orig_ft(x)

    uv_loss, uv_chunks = _uvdoc_backward_with_oom_recovery(
        UVDocOomStep(
            xb_u8=torch.randint(0, 256, (4, 3, 736, 512), dtype=torch.uint8),
            uns_t=torch.randint(0, 256, (4, 3, 256, 192), dtype=torch.uint8),
            has_uns=torch.tensor([True, False, True, False]),
            tw_t=torch.zeros((4, 3, 65, 45)),
            tuv_t=torch.from_numpy(np.broadcast_to(g0_good[None, ...], (4, 2, 65, 45)).copy()),
            tdelta_t=torch.zeros((4, 2, 65, 45)),
            tc_t=torch.zeros((4, 2, 65, 45)),
            tp_t=None,
            device=cpu_dev,
            use_channels_last=False,
            amp_ctx_fn=contextlib.nullcontext,
            forward_fn=_uv_oom_backward,
            eager_forward_fn=_uv_spy_retry,
            optimizer=uv_oom_opt,
            micro_chunks=1,
            stage_label="UVDoc-OOM-Test",
        )
    )
    require(uv_chunks == 2, f"UVDoc OOM recovery failed: chunks={uv_chunks} loss={uv_loss}")
    require(bool(torch.isfinite(uv_loss)), f"UVDoc OOM recovery loss non-finite: {uv_loss}")
    require(bool(uv_alive_on_retry), "UVDoc retry spy never invoked")
    require(
        uv_alive_on_retry[0] == 0,
        f"UVDoc failed autograd graph still alive on retry: {uv_alive_on_retry}",
    )
    require(
        any(
            p.grad is not None and bool(torch.all(torch.isfinite(p.grad)))
            for p in uv_oom_mod.parameters()
        ),
        "UVDoc OOM recovery produced no finite grads",
    )


def _verify_onecycle_and_oom_recovery(g0_good: np.ndarray) -> None:
    torch = _require_torch()
    p_lr = torch.nn.Parameter(torch.zeros(1))
    opt_lr = torch.optim.AdamW([p_lr], lr=1e-3)
    sched_lr, spb_lr, tot_lr = docseg_make_scheduler(opt_lr, 1e-3, epochs=2, steps_per_epoch=3)
    for _ in range(tot_lr):
        opt_lr.step()
        docseg_step_scheduler_safe(sched_lr, spb_lr)
    require(
        sched_lr.last_epoch == tot_lr - 1,
        f"OneCycleLR last_epoch mismatch: {sched_lr.last_epoch}",
    )
    require(
        opt_lr.param_groups[0]["lr"] <= 2e-6,
        f"OneCycleLR bounced past minimum: lr={opt_lr.param_groups[0]['lr']}",
    )
    _verify_docseg_oom_recovery()
    _verify_uvdoc_oom_recovery(g0_good)


def verify_optimization_primitives() -> None:
    """Verify offline primitives + Rust ARAP validator + PyTorch projective H+delta loss, QAT, and OOM recovery."""
    verify_offline_unit_primitives()
    ys = np.linspace(-0.8, 0.8, 65, dtype=np.float32)[:, None]
    xs = np.linspace(-0.8, 0.8, 45, dtype=np.float32)[None, :]
    g0_good = np.stack(
        [np.broadcast_to(xs, (65, 45)), np.broadcast_to(ys, (65, 45))], axis=0
    ).copy()
    verify_rust_arap_validator(g0_good)
    _verify_uvdoc_bf16_and_loss_edge_cases(g0_good)
    _verify_docseg_bn_fusion_and_qat_scales()
    _verify_uvdoc_bn_fusion_and_qat_scales()
    _verify_onecycle_and_oom_recovery(g0_good)
    print(
        "[parity] Rust ARAP mesh validator, projective H+delta loss, QAT/QDQ stem parity, OneCycleLR & OOM recovery VERIFIED"
    )
