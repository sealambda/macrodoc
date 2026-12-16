# SPDX-License-Identifier: MPL-2.0
"""UVDoc-Crease-65x45 tensor contracts, multi-scale dilated FPN model, and run context."""

from __future__ import annotations

import contextlib
import hashlib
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
from macrodoc_dev.cleanroom.train.ml_train_utils import PackedTensorFile, maybe_compile_method

if TYPE_CHECKING:
    import torch
    from torch import nn
    from torch.utils.data import DataLoader, Dataset

try:
    import torch as _torch
    import torch.nn.functional as _torch_f
    from torch import nn as _torch_nn
    from torch.utils.data import DataLoader as _DataLoader, Dataset as _Dataset
except ImportError:
    _torch = None
    _torch_f = None
    _torch_nn = None
    _DataLoader = None
    _Dataset = None


def require_torch_uvdoc():
    if (
        _torch is None
        or _torch_nn is None
        or _torch_f is None
        or _DataLoader is None
        or _Dataset is None
    ):
        raise RuntimeError("PyTorch is required for UVDoc training; run via .direnv/ml-venv")
    return _torch, _torch_nn, _torch_f, _DataLoader, _Dataset


UVDOC_CONTRACT: dict[str, Any] = {
    "model_name": "UVDoc-Crease-65x45",
    "input_name": "rgb_proxy",
    "input_shape": [1, 3, 736, 512],
    "outputs": {
        "w_3d": [1, 3, 65, 45],
        "g0_uv": [1, 2, 65, 45],
        "c_crease": [1, 2, 65, 45],
    },
    "max_int8_bytes": 8_000_000,
    "max_fp16_pivot_bytes": 15_000_000,
    "max_ort_level3_ms": 25.0,
    "gates": {
        "uv_endpoint_err_px_max": 1.8,
        "c0_crease_hinge_f1_min": 0.90,
        "min_det_j": 0.15,
    },
    "cloud_gates": {
        "uv_endpoint_err_px_max": 1.3,
        "c0_crease_hinge_f1_min": 0.92,
        "min_det_j": 0.15,
    },
    "dataset_provenance": "MacroDoc-Synth3D-CC0 (CC0-1.0)",
    "weights_license": "Apache-2.0",
}


def export_pure_onnx_init(out_onnx: str) -> None:
    """Exports a deterministic random-init opset-19 ONNX graph without requiring PyTorch."""
    rng = np.random.default_rng(20261211)

    def kaiming(shape: tuple[int, ...]) -> np.ndarray:
        fan_in = int(np.prod(shape[1:]))
        std = float(np.sqrt(2.0 / max(fan_in, 1)))
        return rng.normal(0.0, std, size=shape).astype(np.float32)

    initializers = [
        numpy_helper.from_array(kaiming((48, 3, 3, 3)), name="e1_w"),
        numpy_helper.from_array(np.zeros((48,), dtype=np.float32), name="e1_b"),
        numpy_helper.from_array(kaiming((64, 48, 3, 3)), name="e2_w"),
        numpy_helper.from_array(np.zeros((64,), dtype=np.float32), name="e2_b"),
        numpy_helper.from_array(kaiming((96, 64, 3, 3)), name="e3_w"),
        numpy_helper.from_array(np.zeros((96,), dtype=np.float32), name="e3_b"),
        numpy_helper.from_array(np.array([], dtype=np.float32), name="empty_roi"),
        numpy_helper.from_array(np.array([], dtype=np.float32), name="empty_scales"),
        numpy_helper.from_array(np.array([1, 96, 65, 45], dtype=np.int64), name="grid_sizes"),
        numpy_helper.from_array(kaiming((3, 96, 1, 1)), name="w_w"),
        numpy_helper.from_array(np.zeros((3,), dtype=np.float32), name="w_b"),
        numpy_helper.from_array(kaiming((2, 96, 1, 1)), name="g0_w"),
        numpy_helper.from_array(np.zeros((2,), dtype=np.float32), name="g0_b"),
        numpy_helper.from_array(kaiming((2, 96, 1, 1)), name="c_w"),
        numpy_helper.from_array(np.zeros((2,), dtype=np.float32), name="c_b"),
    ]

    nodes = [
        helper.make_node(
            "Conv",
            ["rgb_proxy", "e1_w", "e1_b"],
            ["h1"],
            kernel_shape=[3, 3],
            strides=[2, 2],
            pads=[1, 1, 1, 1],
        ),
        helper.make_node("Relu", ["h1"], ["a1"]),
        helper.make_node(
            "Conv",
            ["a1", "e2_w", "e2_b"],
            ["h2"],
            kernel_shape=[3, 3],
            strides=[2, 2],
            pads=[1, 1, 1, 1],
        ),
        helper.make_node("Relu", ["h2"], ["a2"]),
        helper.make_node(
            "Conv",
            ["a2", "e3_w", "e3_b"],
            ["h3"],
            kernel_shape=[3, 3],
            strides=[1, 1],
            dilations=[2, 2],
            pads=[2, 2, 2, 2],
        ),
        helper.make_node("Relu", ["h3"], ["a3"]),
        helper.make_node(
            "Resize",
            ["a3", "empty_roi", "empty_scales", "grid_sizes"],
            ["feat"],
            mode="linear",
        ),
        helper.make_node("Conv", ["feat", "w_w", "w_b"], ["w_3d"], kernel_shape=[1, 1]),
        helper.make_node("Conv", ["feat", "g0_w", "g0_b"], ["g0_raw"], kernel_shape=[1, 1]),
        helper.make_node("Tanh", ["g0_raw"], ["g0_uv"]),
        helper.make_node("Conv", ["feat", "c_w", "c_b"], ["c_raw"], kernel_shape=[1, 1]),
        helper.make_node("Sigmoid", ["c_raw"], ["c_crease"]),
    ]

    graph = helper.make_graph(
        nodes,
        "UVDocCrease65x45Init",
        [helper.make_tensor_value_info("rgb_proxy", TensorProto.FLOAT, [1, 3, 736, 512])],
        [
            helper.make_tensor_value_info("w_3d", TensorProto.FLOAT, [1, 3, 65, 45]),
            helper.make_tensor_value_info("g0_uv", TensorProto.FLOAT, [1, 2, 65, 45]),
            helper.make_tensor_value_info("c_crease", TensorProto.FLOAT, [1, 2, 65, 45]),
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


def build_torch_uvdoc_model(teacher: bool = False):
    torch, nn, F, _, _ = require_torch_uvdoc()

    class BottleneckDilatedBlock(nn.Module):
        def __init__(self, channels: int, dilation: int = 1, groups: int = 1) -> None:
            super().__init__()
            self.conv1 = nn.Conv2d(
                channels,
                channels,
                3,
                padding=dilation,
                dilation=dilation,
                groups=groups,
                bias=False,
            )
            self.bn1 = nn.BatchNorm2d(channels)
            self.conv2 = nn.Conv2d(channels, channels, 1, bias=False)
            self.bn2 = nn.BatchNorm2d(channels)
            self.act = nn.ReLU(inplace=True)

        def forward(self, x: torch.Tensor) -> torch.Tensor:
            h = self.act(self.bn1(self.conv1(x)))
            h = self.bn2(self.conv2(h))
            return self.act(x + h)

    def _conv_bn_relu(
        c_in: int, c_out: int, k: int = 3, s: int = 1, p: int = 1, groups: int = 1
    ) -> nn.Sequential:
        return nn.Sequential(
            nn.Conv2d(c_in, c_out, kernel_size=k, stride=s, padding=p, groups=groups, bias=False),
            nn.BatchNorm2d(c_out),
            nn.ReLU(inplace=True),
        )

    class UVDocCreaseNet(nn.Module):
        """~6.76M-param multi-scale dilated FPN student (<= 8 MB QDQ INT8, <= 15 MB FP16, <= 25 ms ORT)."""

        attn_prior: torch.Tensor
        coord_flat: torch.Tensor
        coord_f4: torch.Tensor
        grid_u01: torch.Tensor
        grid_v01: torch.Tensor
        base_uv: torch.Tensor

        def __init__(self, is_teacher: bool = False) -> None:
            super().__init__()
            c2, c3, c4, fpn = (128, 320, 768, 224) if is_teacher else (96, 224, 480, 160)
            c1_mid = 32 if is_teacher else 24
            c1_out = 64 if is_teacher else 48
            self.enc1 = nn.Sequential(
                _conv_bn_relu(3, c1_mid, k=3, s=2, p=1),
                _conv_bn_relu(c1_mid, c1_out, k=3, s=2, p=1),
            )
            self.enc2 = nn.Sequential(
                _conv_bn_relu(c1_out, c2, k=3, s=2, p=1),
                _conv_bn_relu(c2, c2, k=3, s=1, p=1, groups=c2),
                _conv_bn_relu(c2, c2, k=1, s=1, p=0),
            )
            self.enc3 = nn.Sequential(
                _conv_bn_relu(c2, c3, k=3, s=2, p=1),
                BottleneckDilatedBlock(c3, dilation=1, groups=c3 if not is_teacher else 4),
                BottleneckDilatedBlock(c3, dilation=2, groups=c3 if not is_teacher else 4),
            )
            enc4_layers: list[nn.Module] = [
                _conv_bn_relu(c3, c4, k=3, s=2, p=1),
                BottleneckDilatedBlock(c4, dilation=1, groups=2),
                BottleneckDilatedBlock(c4, dilation=2, groups=2),
                BottleneckDilatedBlock(c4, dilation=3, groups=2),
                BottleneckDilatedBlock(c4, dilation=1, groups=2),
            ]
            if is_teacher:
                enc4_layers.append(BottleneckDilatedBlock(c4, dilation=2, groups=2))
            self.enc4 = nn.Sequential(*enc4_layers)

            self.lat4 = _conv_bn_relu(c4 + 2, fpn, k=1, s=1, p=0)
            self.lat3 = _conv_bn_relu(c3, fpn, k=1, s=1, p=0)
            self.lat2 = _conv_bn_relu(c2, fpn, k=1, s=1, p=0)
            c1_lat = 96 if is_teacher else 64
            self.lat1 = _conv_bn_relu(c1_out, c1_lat, k=1, s=1, p=0)
            self.fuse3 = _conv_bn_relu(fpn, fpn, k=3, s=1, p=1)
            self.attn_proj = _conv_bn_relu(fpn, fpn, k=3, s=1, p=1)
            # Projective H + delta residual formulation:
            # 4-corner spatial soft-argmax -> closed-form 8-DoF projective homography H([0,1]^2) -> residual delta_uv.
            self.coarse_attn = nn.Conv2d(fpn, 4, kernel_size=1)
            self.ctx_fuse = _conv_bn_relu(fpn + c1_lat + fpn + 4, fpn, k=1, s=1, p=0)
            self.refine = nn.Sequential(
                nn.Conv2d(fpn, fpn, 5, padding=2, dilation=1, groups=fpn, bias=False),
                nn.BatchNorm2d(fpn),
                nn.ReLU(inplace=True),
                _conv_bn_relu(fpn, fpn, k=1, s=1, p=0),
                _conv_bn_relu(fpn, fpn, k=3, s=1, p=1, groups=fpn),
                _conv_bn_relu(fpn, fpn, k=1, s=1, p=0),
            )
            self.head_w = nn.Conv2d(fpn, 3, kernel_size=1)
            self.head_g0 = nn.Conv2d(fpn, 2, kernel_size=1)
            self.head_c = nn.Conv2d(fpn, 2, kernel_size=1)

            corners_prior = torch.tensor(
                [[-0.75, -0.75], [0.75, -0.75], [0.75, 0.75], [-0.75, 0.75]],
                dtype=torch.float32,
            )
            xs_c = corners_prior[:, 0].view(4, 1, 1)
            ys_c = corners_prior[:, 1].view(4, 1, 1)
            ys_4 = torch.linspace(-1.0, 1.0, 23).view(1, 23, 1).expand(1, 23, 16)
            xs_4 = torch.linspace(-1.0, 1.0, 16).view(1, 1, 16).expand(1, 23, 16)
            self.register_buffer(
                "attn_prior",
                (-3.0 * ((xs_4 - xs_c) ** 2 + (ys_4 - ys_c) ** 2)).unsqueeze(0),
            )
            self.register_buffer(
                "coord_flat",
                torch.stack([xs_4.reshape(-1), ys_4.reshape(-1)], dim=-1),
            )
            ys_f4 = torch.linspace(-1.0, 1.0, 23).view(1, 1, 23, 1).expand(1, 1, 23, 16)
            xs_f4 = torch.linspace(-1.0, 1.0, 16).view(1, 1, 1, 16).expand(1, 1, 23, 16)
            self.register_buffer("coord_f4", torch.cat([xs_f4, ys_f4], dim=1))
            v_unit = (
                torch.linspace(0.0, 1.0, 65).view(1, 1, 65, 1).expand(1, 1, 65, 45).contiguous()
            )
            u_unit = (
                torch.linspace(0.0, 1.0, 45).view(1, 1, 1, 45).expand(1, 1, 65, 45).contiguous()
            )
            self.register_buffer("grid_u01", u_unit)
            self.register_buffer("grid_v01", v_unit)
            ys = torch.linspace(-0.75, 0.75, 65).view(1, 1, 65, 1).expand(1, 1, 65, 45)
            xs = torch.linspace(-0.75, 0.75, 45).view(1, 1, 1, 45).expand(1, 1, 65, 45)
            self.register_buffer("base_uv", torch.cat([xs, ys], dim=1))
            nn.init.normal_(self.coarse_attn.weight, mean=0.0, std=1e-3)
            if self.coarse_attn.bias is not None:
                nn.init.zeros_(self.coarse_attn.bias)
            nn.init.normal_(self.head_g0.weight, mean=0.0, std=1e-4)
            if self.head_g0.bias is not None:
                nn.init.zeros_(self.head_g0.bias)

        def _corners_to_projective_grid(self, corners_4: torch.Tensor) -> torch.Tensor:
            """Exact closed-form 8-DoF unit-square-to-quad homography (Heckbert 1989) in opset-19 native ops."""
            x0 = corners_4[:, 0, 0].view(-1, 1, 1, 1)
            y0 = corners_4[:, 0, 1].view(-1, 1, 1, 1)
            x1 = corners_4[:, 1, 0].view(-1, 1, 1, 1)
            y1 = corners_4[:, 1, 1].view(-1, 1, 1, 1)
            x2 = corners_4[:, 2, 0].view(-1, 1, 1, 1)
            y2 = corners_4[:, 2, 1].view(-1, 1, 1, 1)
            x3 = corners_4[:, 3, 0].view(-1, 1, 1, 1)
            y3 = corners_4[:, 3, 1].view(-1, 1, 1, 1)

            dx1, dy1 = x1 - x2, y1 - y2
            dx2, dy2 = x3 - x2, y3 - y2
            sx = x0 - x1 + x2 - x3
            sy = y0 - y1 + y2 - y3

            denom = dx1 * dy2 - dx2 * dy1
            ones = torch.ones_like(denom)
            sign_d = torch.where(denom >= 0.0, ones, -ones)
            denom_safe = sign_d * torch.clamp(denom.abs(), min=1e-3)

            g = (sx * dy2 - dx2 * sy) / denom_safe
            h = (dx1 * sy - sx * dy1) / denom_safe

            a = (x1 - x0) + g * x1
            b = (x3 - x0) + h * x3
            d = (y1 - y0) + g * y1
            e = (y3 - y0) + h * y3

            u = self.grid_u01.to(dtype=x0.dtype)
            v = self.grid_v01.to(dtype=x0.dtype)
            w = torch.clamp(1.0 + g * u + h * v, min=0.15)
            hx = (x0 + a * u + b * v) / w
            hy = (y0 + d * u + e * v) / w
            return torch.clamp(torch.cat([hx, hy], dim=1), -0.995, 0.995)

        def forward_train(
            self, rgb: torch.Tensor
        ) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor, torch.Tensor, torch.Tensor]:
            f1 = self.enc1(rgb)
            f2 = self.enc2(f1)
            f3 = self.enc3(f2)
            f4 = self.enc4(f3)

            coord4 = self.coord_f4.expand(f4.shape[0], -1, -1, -1).to(dtype=f4.dtype)
            p4 = self.lat4(torch.cat([f4, coord4], dim=1))
            attn_feat = self.attn_proj(p4)
            with torch.amp.autocast(device_type=rgb.device.type, enabled=False):
                logits_f = self.coarse_attn(attn_feat.float()) + self.attn_prior.float()
                attn = F.softmax(logits_f.flatten(2), dim=-1)
                cf = self.coord_flat.float().unsqueeze(0).expand(f4.shape[0], -1, -1)
                corners_4 = torch.bmm(attn, cf)
                h_uv = self._corners_to_projective_grid(corners_4)

            p3 = self.lat3(f3) + F.interpolate(
                p4, size=f3.shape[-2:], mode="bilinear", align_corners=False
            )
            p3 = self.fuse3(p3)
            p2 = self.lat2(f2) + F.interpolate(
                p3, size=f2.shape[-2:], mode="bilinear", align_corners=False
            )
            p1 = self.lat1(f1)

            sample_grid = h_uv.permute(0, 2, 3, 1).to(dtype=p2.dtype).contiguous()
            aligned_p4 = F.grid_sample(
                p4,
                sample_grid.to(dtype=p4.dtype),
                mode="bilinear",
                padding_mode="border",
                align_corners=True,
            )
            aligned_p2 = F.grid_sample(
                p2, sample_grid, mode="bilinear", padding_mode="border", align_corners=True
            )
            aligned_p1 = F.grid_sample(
                p1,
                sample_grid.to(dtype=p1.dtype),
                mode="bilinear",
                padding_mode="border",
                align_corners=True,
            )

            coord = self.base_uv.expand(aligned_p2.shape[0], -1, -1, -1).to(dtype=aligned_p2.dtype)
            h_feat = h_uv.to(dtype=aligned_p2.dtype)
            x = self.ctx_fuse(torch.cat([aligned_p2, aligned_p1, aligned_p4, h_feat, coord], dim=1))
            feat = self.refine(x)
            with torch.amp.autocast(device_type=rgb.device.type, enabled=False):
                feat_f = feat.float()
                w_3d = self.head_w(feat_f)
                delta_uv = 0.30 * torch.tanh(self.head_g0(feat_f))
                g0_uv = torch.clamp(h_uv + delta_uv, -0.995, 0.995)
                c_logits = self.head_c(feat_f)
            return (w_3d, g0_uv, c_logits, h_uv, delta_uv)

        def forward_raw(self, rgb: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
            w_3d, g0_uv, c_logits, _, _ = self.forward_train(rgb)
            return w_3d, g0_uv, c_logits

        def forward(self, rgb: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
            w_3d, g0_uv, c_logits = self.forward_raw(rgb)
            return w_3d, g0_uv, torch.sigmoid(c_logits)

    return UVDocCreaseNet(is_teacher=teacher)


def model_weights_fingerprint(model: nn.Module) -> str:
    """Fast deterministic SHA-256 over key trainable weights to invalidate stale teacher target caches."""
    raw = getattr(model, "_orig_mod", model)
    h = hashlib.sha256()
    params = list(raw.named_parameters())
    sample_items = params[:3] + params[-3:] if len(params) > 6 else params
    for name, tensor in sample_items:
        h.update(name.encode("utf-8"))
        arr = tensor.detach().float().cpu().contiguous().numpy()
        h.update(arr.tobytes()[:65536])
    return h.hexdigest()[:16]


def maybe_compile_uvdoc(
    model: nn.Module, enable: bool, device: torch.device, method_name: str = "forward_train"
) -> Callable[[torch.Tensor], tuple[torch.Tensor, ...]]:
    return maybe_compile_method(model, enable, device, method_name, log_tag="UVDoc-65x45")


def select_torch_device() -> torch.device:
    torch, _, _, _, _ = require_torch_uvdoc()
    if torch.cuda.is_available():
        torch.backends.cudnn.benchmark = True
        torch.set_float32_matmul_precision("high")
        return torch.device("cuda")
    if torch.backends.mps.is_available():
        return torch.device("mps")
    return torch.device("cpu")


@dataclass(frozen=True)
class UVDocTrainConfig:
    data_dir: pathlib.Path
    out_onnx: pathlib.Path
    epochs: int
    batch_size: int
    lr: float
    smoke: bool
    force_fp16_pivot: bool = False
    allow_tiny_overlap: bool = False
    distill_teacher: bool = False
    teacher_epochs: int = 40
    qat: bool = False
    qat_epochs: int = 15
    cloud_gates: bool = False
    allow_python_mesh_fallback: bool = False
    skip_latency_gate: bool = False
    num_workers: int = 4
    checkpoint_dir: pathlib.Path | None = None
    resume: bool = True
    heartbeat_json: pathlib.Path | None = None
    abort_file: pathlib.Path | None = None
    max_hours: float | None = None
    stage_tag: str = "uvdoc_train"
    compile_model: bool = False
    use_packed_cache: bool = True
    export_precision: str = "auto"


@dataclass
class UVDocRunCtx:
    cfg: UVDocTrainConfig
    epochs: int
    teacher_epochs: int
    qat_epochs: int
    batch_size: int
    workers: int
    effective_export_precision: str
    device: torch.device
    use_amp: bool
    use_channels_last: bool
    train_paths: list[ShardRef]
    val_paths: list[ShardRef]
    label_override: LabelOverrideStore | None
    packed_cache: PackedTensorFile | None
    cache_root: pathlib.Path | None
    ckpt_path: pathlib.Path | None
    teacher_ckpt_path: pathlib.Path | None
    cfg_sig: dict[str, Any]
    source_sig: dict[str, Any]
    ckpt_state: dict[str, Any] | None
    ckpt_seq: int
    t_train0: float

    def amp_ctx(self) -> contextlib.AbstractContextManager[object]:
        torch, _, _, _, _ = require_torch_uvdoc()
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

    def make_loader(self, ds: Dataset[Any]) -> tuple[DataLoader[Any], ChunkBlockSampler | None]:
        _, _, _, data_loader_cls, _ = require_torch_uvdoc()
        use_block_sampler = (
            self.packed_cache is None
            and bool(self.train_paths)
            and isinstance(self.train_paths[0], ShardRef)
            and len(self.train_paths) >= 64
        )
        sampler = (
            ChunkBlockSampler(self.train_paths, block_chunks=16, seed=20261213)
            if use_block_sampler
            else None
        )
        lk: dict[str, Any] = {
            "batch_size": self.batch_size,
            "num_workers": self.workers,
            "pin_memory": (self.device.type == "cuda"),
        }
        if sampler is not None:
            lk["sampler"] = sampler
        else:
            lk["shuffle"] = True
        if self.workers > 0:
            lk["persistent_workers"] = True
            lk["prefetch_factor"] = 4
        return data_loader_cls(ds, **lk), sampler
