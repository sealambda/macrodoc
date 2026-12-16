# SPDX-License-Identifier: MPL-2.0
"""MobileNetV4-DocSeg-320 tensor contracts, architecture, losses, and OOM-safe training step."""

from __future__ import annotations

import contextlib
import gc
import pathlib
import time
from collections.abc import Callable
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any

import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    ChunkBlockSampler,
    LabelOverrideStore,
    ShardRef,
    atomic_write_json,
)
from macrodoc_dev.cleanroom.train.ml_train_utils import maybe_compile_method

if TYPE_CHECKING:
    import torch
    from torch import nn

try:
    import torch as _torch
    import torch.nn.functional as _torch_f
    from torch import nn as _torch_nn
except ImportError:
    _torch = None
    _torch_f = None
    _torch_nn = None


def require_torch_model():
    if _torch is None or _torch_nn is None or _torch_f is None:
        raise RuntimeError("PyTorch is required for DocSeg model training; run via .direnv/ml-venv")
    return _torch, _torch_nn, _torch_f


DOCSEG_CONTRACT: dict[str, Any] = {
    "model_name": "MobileNetV4-DocSeg-320",
    "input_name": "frame_ycrcb_hp",
    "input_shape": [1, 240, 320, 4],
    "input_dtype": "uint8",
    "outputs": {
        "p_doc": [1, 1, 120, 160],
        "d_edge": [1, 2, 120, 160],
        "p_finger": [1, 1, 120, 160],
    },
    "max_int8_bytes": 1_500_000,
    "max_fp16_bytes": 3_000_000,
    "max_ort_level3_ms": 8.0,
    "gates": {
        "white_on_white_iou_min": 0.975,
        "p_finger_recall_min": 0.94,
        "corner_err_px_max": 2.5,
    },
    "cloud_gates": {
        "white_on_white_iou_min": 0.985,
        "p_finger_recall_min": 0.94,
        "corner_err_px_max": 2.0,
    },
    "dataset_provenance": "MacroDoc-Synth3D-CC0 (CC0-1.0)",
    "weights_license": "Apache-2.0",
}


def docseg_contract_for_channels(input_channels: int = 4) -> dict[str, Any]:
    """Return canonical 4-ch YCbCr+HP contract (Rust default) or opt-in 3-ch RGB ablation contract."""
    ch = int(input_channels)
    if ch not in (3, 4):
        raise ValueError(f"Unsupported DocSeg input_channels={ch}; expected 3 or 4")
    c = dict(DOCSEG_CONTRACT)
    if ch == 3:
        c["input_name"] = "frame_rgb"
        c["input_shape"] = [1, 240, 320, 3]
        c["ablation_mode"] = "rgb_3ch_opt_in"
    return c


def export_pure_onnx_init(out_onnx: str, input_channels: int = 4) -> None:
    """Exports a deterministic random-init opset-19 ONNX graph without requiring PyTorch."""
    contract = docseg_contract_for_channels(input_channels)
    in_name = str(contract["input_name"])
    ch = int(input_channels)
    rng = np.random.default_rng(20261211)

    def kaiming(shape: tuple[int, ...]) -> np.ndarray:
        fan_in = int(np.prod(shape[1:]))
        std = float(np.sqrt(2.0 / max(fan_in, 1)))
        return rng.normal(0.0, std, size=shape).astype(np.float32)

    initializers = [
        numpy_helper.from_array(np.array(255.0, dtype=np.float32), name="scale_255"),
        numpy_helper.from_array(kaiming((24, ch, 3, 3)), name="c1_w"),
        numpy_helper.from_array(np.zeros((24,), dtype=np.float32), name="c1_b"),
        numpy_helper.from_array(kaiming((32, 24, 3, 3)), name="c2_w"),
        numpy_helper.from_array(np.zeros((32,), dtype=np.float32), name="c2_b"),
        numpy_helper.from_array(kaiming((1, 32, 1, 1)), name="doc_w"),
        numpy_helper.from_array(np.zeros((1,), dtype=np.float32), name="doc_b"),
        numpy_helper.from_array(kaiming((2, 32, 1, 1)), name="edge_w"),
        numpy_helper.from_array(np.zeros((2,), dtype=np.float32), name="edge_b"),
        numpy_helper.from_array(kaiming((1, 32, 1, 1)), name="fng_w"),
        numpy_helper.from_array(np.zeros((1,), dtype=np.float32), name="fng_b"),
    ]

    nodes = [
        helper.make_node("Cast", [in_name], ["x_f32"], to=TensorProto.FLOAT),
        helper.make_node("Div", ["x_f32", "scale_255"], ["x_norm"]),
        helper.make_node("Transpose", ["x_norm"], ["x_nchw"], perm=[0, 3, 1, 2]),
        helper.make_node(
            "Conv",
            ["x_nchw", "c1_w", "c1_b"],
            ["h1"],
            kernel_shape=[3, 3],
            strides=[2, 2],
            pads=[1, 1, 1, 1],
        ),
        helper.make_node("HardSwish", ["h1"], ["a1"]),
        helper.make_node(
            "Conv",
            ["a1", "c2_w", "c2_b"],
            ["h2"],
            kernel_shape=[3, 3],
            strides=[1, 1],
            pads=[1, 1, 1, 1],
        ),
        helper.make_node("HardSwish", ["h2"], ["feat"]),
        helper.make_node("Conv", ["feat", "doc_w", "doc_b"], ["p_doc_logits"], kernel_shape=[1, 1]),
        helper.make_node("Sigmoid", ["p_doc_logits"], ["p_doc"]),
        helper.make_node("Conv", ["feat", "edge_w", "edge_b"], ["d_edge"], kernel_shape=[1, 1]),
        helper.make_node(
            "Conv", ["feat", "fng_w", "fng_b"], ["p_finger_logits"], kernel_shape=[1, 1]
        ),
        helper.make_node("Sigmoid", ["p_finger_logits"], ["p_finger"]),
    ]

    graph = helper.make_graph(
        nodes,
        "MobileNetV4DocSeg320Init",
        [helper.make_tensor_value_info(in_name, TensorProto.UINT8, [1, 240, 320, ch])],
        [
            helper.make_tensor_value_info("p_doc", TensorProto.FLOAT, [1, 1, 120, 160]),
            helper.make_tensor_value_info("d_edge", TensorProto.FLOAT, [1, 2, 120, 160]),
            helper.make_tensor_value_info("p_finger", TensorProto.FLOAT, [1, 1, 120, 160]),
        ],
        initializer=initializers,
    )
    model = helper.make_model(
        graph,
        producer_name="macrodoc-cleanroom-ml",
        opset_imports=[helper.make_opsetid("", 19)],
    )
    model.ir_version = 9
    onnx.checker.check_model(model)
    out_path = pathlib.Path(out_onnx)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    onnx.save(model, str(out_path))


def build_torch_docseg_model(teacher: bool = False, input_channels: int = 4):
    torch, nn, F = require_torch_model()

    in_ch = int(input_channels)
    if in_ch not in (3, 4):
        raise ValueError(f"Unsupported DocSeg input_channels={in_ch}; expected 3 or 4")

    class InvertedBottleneck(nn.Module):
        def __init__(
            self, in_c: int, out_c: int, stride: int = 1, expand: int = 3, dw_k: int = 3
        ) -> None:
            super().__init__()
            hidden = in_c * expand
            self.use_res = stride == 1 and in_c == out_c
            pad = dw_k // 2
            self.block = nn.Sequential(
                nn.Conv2d(in_c, hidden, 1, bias=False),
                nn.BatchNorm2d(hidden),
                nn.ReLU6(inplace=True),
                nn.Conv2d(
                    hidden, hidden, dw_k, stride=stride, padding=pad, groups=hidden, bias=False
                ),
                nn.BatchNorm2d(hidden),
                nn.ReLU6(inplace=True),
                nn.Conv2d(hidden, out_c, 1, bias=False),
                nn.BatchNorm2d(out_c),
            )

        def forward(self, x: torch.Tensor) -> torch.Tensor:
            out = self.block(x)
            return x + out if self.use_res else out

    class MobileNetV4DocSeg320(nn.Module):
        def __init__(self, is_teacher: bool = False, channels: int = 4) -> None:
            super().__init__()
            self.input_channels = int(channels)
            c0, c1, c2, c3, c4, fpn = (
                (48, 64, 96, 160, 256, 96) if is_teacher else (24, 32, 48, 80, 128, 48)
            )
            self.stem = nn.Sequential(
                nn.Conv2d(self.input_channels, c0, kernel_size=3, stride=2, padding=1, bias=False),
                nn.BatchNorm2d(c0),
                nn.ReLU6(inplace=True),
            )
            self.s1 = InvertedBottleneck(c0, c1, stride=1, expand=2, dw_k=3)
            self.s2 = nn.Sequential(
                InvertedBottleneck(c1, c2, stride=2, expand=3, dw_k=3),
                InvertedBottleneck(c2, c2, stride=1, expand=2, dw_k=3),
            )
            self.s3 = nn.Sequential(
                InvertedBottleneck(c2, c3, stride=2, expand=3, dw_k=5),
                InvertedBottleneck(c3, c3, stride=1, expand=3, dw_k=5),
            )
            self.s4 = nn.Sequential(
                InvertedBottleneck(c3, c4, stride=2, expand=3, dw_k=3),
                InvertedBottleneck(c4, c4, stride=1, expand=2, dw_k=3),
            )

            self.lat4 = nn.Conv2d(c4, fpn, 1, bias=False)
            self.lat3 = nn.Conv2d(c3, fpn, 1, bias=False)
            self.lat2 = nn.Conv2d(c2, fpn, 1, bias=False)
            self.lat1 = nn.Conv2d(c1, fpn, 1, bias=False)

            self.refine = nn.Sequential(
                nn.Conv2d(fpn, fpn, 3, padding=1, groups=fpn, bias=False),
                nn.BatchNorm2d(fpn),
                nn.ReLU6(inplace=True),
                nn.Conv2d(fpn, fpn, 1, bias=False),
                nn.BatchNorm2d(fpn),
                nn.ReLU6(inplace=True),
            )
            self.head_doc = nn.Conv2d(fpn, 1, kernel_size=1)
            self.head_edge = nn.Conv2d(fpn, 2, kernel_size=1)
            self.head_finger = nn.Conv2d(fpn, 1, kernel_size=1)

        def forward_features(
            self, frame_nhwc: torch.Tensor
        ) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
            x = frame_nhwc.permute(0, 3, 1, 2).float() * (1.0 / 255.0)
            c1 = self.s1(self.stem(x))
            c2 = self.s2(c1)
            c3 = self.s3(c2)
            c4 = self.s4(c3)

            p4 = self.lat4(c4)
            p3 = self.lat3(c3) + F.interpolate(
                p4, size=(30, 40), mode="bilinear", align_corners=False
            )
            p2 = self.lat2(c2) + F.interpolate(
                p3, size=(60, 80), mode="bilinear", align_corners=False
            )
            p1 = self.lat1(c1) + F.interpolate(
                p2, size=(120, 160), mode="bilinear", align_corners=False
            )
            feat = self.refine(p1)
            return self.head_doc(feat), self.head_edge(feat), self.head_finger(feat)

        def forward(
            self, frame_nhwc: torch.Tensor
        ) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
            doc_logits, d_edge, finger_logits = self.forward_features(frame_nhwc)
            return torch.sigmoid(doc_logits), d_edge, torch.sigmoid(finger_logits)

    return MobileNetV4DocSeg320(is_teacher=teacher, channels=in_ch)


@dataclass(frozen=True)
class DocSegLossInputs:
    doc_logits: torch.Tensor
    p_edge: torch.Tensor
    fng_logits: torch.Tensor
    t_doc: torch.Tensor
    t_edge: torch.Tensor
    t_fng: torch.Tensor
    w_t: torch.Tensor
    pos_w: torch.Tensor
    teacher_outs: tuple[torch.Tensor, torch.Tensor, torch.Tensor] | None = None


def compute_docseg_loss(inp: DocSegLossInputs) -> torch.Tensor:
    torch, _, F = require_torch_model()

    dl = inp.doc_logits.float().contiguous()
    pe = inp.p_edge.float().contiguous()
    fl = inp.fng_logits.float().contiguous()
    td = inp.t_doc.float().contiguous()
    te = inp.t_edge.float().contiguous()
    tf = inp.t_fng.float().contiguous()
    wt = inp.w_t.float().contiguous()

    p_doc = torch.sigmoid(dl)
    bce_doc = F.binary_cross_entropy_with_logits(dl, td, reduction="none") * wt
    inter = (p_doc * td).sum(dim=(2, 3))
    dice = 1.0 - (2.0 * inter + 1e-4) / (p_doc.sum(dim=(2, 3)) + td.sum(dim=(2, 3)) + 1e-4)
    loss_edge = F.smooth_l1_loss(pe, te)
    p_fng = torch.sigmoid(fl)
    fng_inter = (p_fng * tf).sum(dim=(2, 3))
    fng_dice = 1.0 - (2.0 * fng_inter + 1.0) / (p_fng.sum(dim=(2, 3)) + tf.sum(dim=(2, 3)) + 1.0)
    loss_fng = (
        F.binary_cross_entropy_with_logits(fl, tf, pos_weight=inp.pos_w) + 0.5 * fng_dice.mean()
    )
    loss = bce_doc.mean() + 0.5 * dice.mean() + 0.5 * loss_edge + 1.0 * loss_fng

    if inp.teacher_outs is not None:
        t_dl, t_pe, t_fl = inp.teacher_outs
        kd_doc = F.binary_cross_entropy_with_logits(
            dl, torch.sigmoid(t_dl.float().detach().contiguous())
        )
        kd_edge = F.smooth_l1_loss(pe, t_pe.float().detach().contiguous())
        kd_fng = F.binary_cross_entropy_with_logits(
            fl, torch.sigmoid(t_fl.float().detach().contiguous())
        )
        loss = loss + 0.4 * (kd_doc + 0.5 * kd_edge + 1.0 * kd_fng)
    return loss


def maybe_compile_docseg(
    model: nn.Module, enable: bool, device: torch.device, method_name: str = "forward_features"
) -> Callable[[torch.Tensor], tuple[torch.Tensor, ...]]:
    return maybe_compile_method(model, enable, device, method_name, log_tag="DocSeg-320")


def select_torch_device() -> torch.device:
    torch, _, _ = require_torch_model()
    if torch.cuda.is_available():
        torch.backends.cudnn.benchmark = True
        torch.set_float32_matmul_precision("high")
        return torch.device("cuda")
    if torch.backends.mps.is_available():
        return torch.device("mps")
    return torch.device("cpu")


@dataclass(frozen=True)
class DocSegOomStep:
    xb_t: torch.Tensor
    td_t: torch.Tensor
    te_t: torch.Tensor
    tf_t: torch.Tensor
    wt_t: torch.Tensor
    pos_w: torch.Tensor
    device: torch.device
    amp_ctx_fn: Callable[[], contextlib.AbstractContextManager[object]]
    forward_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]]
    eager_forward_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]]
    optimizer: torch.optim.Optimizer
    micro_chunks: int
    stage_label: str
    teacher_forward_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]] | None = None


def docseg_backward_with_oom_recovery(step: DocSegOomStep) -> tuple[torch.Tensor, int]:
    """Run forward + compute_docseg_loss + backward, auto-splitting into gradient-accumulated
    micro-batches on CUDA OutOfMemoryError while preserving exact effective batch size & LR schedule."""
    torch, _, _ = require_torch_model()

    oom_exc = getattr(torch, "OutOfMemoryError", torch.cuda.OutOfMemoryError)
    total_bs = int(step.xb_t.shape[0])
    chunks = max(1, min(int(step.micro_chunks), total_bs))

    def _teacher_forward(
        xb: torch.Tensor,
    ) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor] | None:
        if step.teacher_forward_fn is None:
            return None
        with torch.no_grad(), step.amp_ctx_fn():
            t_dl, t_pe, t_fl = step.teacher_forward_fn(xb)
            return t_dl, t_pe, t_fl

    def _run_attempt(cur_chunks: int) -> torch.Tensor:
        step.optimizer.zero_grad(set_to_none=True)
        if cur_chunks == 1:
            xb = step.xb_t.to(step.device, non_blocking=True)
            td = step.td_t.to(step.device, non_blocking=True)
            te = step.te_t.to(step.device, non_blocking=True)
            tf = step.tf_t.to(step.device, non_blocking=True)
            wt = step.wt_t.view(-1, 1, 1, 1).to(step.device, non_blocking=True)
            t_outs = _teacher_forward(xb)
            with step.amp_ctx_fn():
                dl, pe, fl = step.forward_fn(xb)
                loss = compute_docseg_loss(
                    DocSegLossInputs(dl, pe, fl, td, te, tf, wt, step.pos_w, t_outs)
                )
            loss.backward()
            return loss.detach()

        mb_size = (total_bs + cur_chunks - 1) // cur_chunks
        total_loss = torch.zeros((), dtype=torch.float32, device=step.device)
        for s0 in range(0, total_bs, mb_size):
            s1 = min(total_bs, s0 + mb_size)
            frac = float(s1 - s0) / float(total_bs)
            xb = step.xb_t[s0:s1].to(step.device, non_blocking=True)
            td = step.td_t[s0:s1].to(step.device, non_blocking=True)
            te = step.te_t[s0:s1].to(step.device, non_blocking=True)
            tf = step.tf_t[s0:s1].to(step.device, non_blocking=True)
            wt = step.wt_t[s0:s1].view(-1, 1, 1, 1).to(step.device, non_blocking=True)
            t_outs = _teacher_forward(xb)
            with step.amp_ctx_fn():
                dl, pe, fl = step.eager_forward_fn(xb)
                mb_loss = compute_docseg_loss(
                    DocSegLossInputs(dl, pe, fl, td, te, tf, wt, step.pos_w, t_outs)
                )
            (mb_loss * frac).backward()
            total_loss += mb_loss.detach() * frac
        return total_loss

    while True:
        oom_hit = False
        try:
            return _run_attempt(chunks), chunks
        except oom_exc:
            if chunks >= total_bs:
                step.optimizer.zero_grad(set_to_none=True)
                if step.device.type == "cuda":
                    torch.cuda.empty_cache()
                raise
            oom_hit = True
        # Outside `except`, the unwound `_run_attempt` locals and exception traceback are
        # completely freed so `empty_cache()` actually reclaims the failed autograd graph.
        if oom_hit:
            step.optimizer.zero_grad(set_to_none=True)
            gc.collect()
            if step.device.type == "cuda":
                torch.cuda.empty_cache()
            next_chunks = min(total_bs, chunks * 2)
            print(
                f"[{step.stage_label}] WARN: CUDA OOM at batch_size={total_bs} (micro_chunks={chunks}); "
                f"retrying with micro_chunks={next_chunks} (effective batch preserved).",
                flush=True,
            )
            chunks = next_chunks


@dataclass(frozen=True)
class DocSegTrainConfig:
    data_dir: pathlib.Path
    out_onnx: pathlib.Path
    epochs: int
    batch_size: int
    lr: float
    smoke: bool
    allow_tiny_overlap: bool = False
    distill_teacher: bool = False
    teacher_epochs: int = 30
    qat: bool = False
    qat_epochs: int = 12
    cloud_gates: bool = False
    num_workers: int = 4
    checkpoint_dir: pathlib.Path | None = None
    resume: bool = True
    heartbeat_json: pathlib.Path | None = None
    abort_file: pathlib.Path | None = None
    max_hours: float | None = None
    stage_tag: str = "docseg_train"
    compile_model: bool = False
    use_packed_cache: bool = True
    input_channels: int = 4
    export_precision: str = "int8"


@dataclass
class DocSegRunCtx:
    cfg: DocSegTrainConfig
    epochs: int
    teacher_epochs: int
    qat_epochs: int
    batch_size: int
    in_ch: int
    device: torch.device
    use_amp: bool
    use_channels_last: bool
    train_paths: list[ShardRef]
    val_paths: list[ShardRef]
    label_override: LabelOverrideStore | None
    ckpt_path: pathlib.Path | None
    teacher_ckpt_path: pathlib.Path | None
    cfg_sig: dict[str, Any]
    ckpt_state: dict[str, Any] | None
    ckpt_seq: int
    t_train0: float
    pos_w: torch.Tensor
    train_ds: Any
    sampler: ChunkBlockSampler | None
    loader: Any

    def amp_ctx(self) -> contextlib.AbstractContextManager[object]:
        torch, _, _ = require_torch_model()
        return (
            torch.amp.autocast("cuda", dtype=torch.bfloat16)
            if self.use_amp
            else contextlib.nullcontext()
        )

    def emit_hb(
        self,
        stage_name: str,
        epoch_num: int,
        total_ep: int,
        loss_val: float,
        *,
        val_probe: dict[str, Any] | None = None,
        paused_reason: str | None = None,
    ) -> None:
        if self.cfg.heartbeat_json is None:
            return
        atomic_write_json(
            self.cfg.heartbeat_json,
            {
                "ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                "status": "paused" if paused_reason else "running",
                "stage": self.cfg.stage_tag,
                "substage": stage_name,
                "epoch": int(epoch_num),
                "total_epochs": int(total_ep),
                "loss": round(float(loss_val), 4),
                "val_probe": val_probe,
                "ckpt_seq": int(self.ckpt_seq),
                "paused_reason": paused_reason,
            },
        )
