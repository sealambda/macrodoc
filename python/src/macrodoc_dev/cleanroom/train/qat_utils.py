#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Pure-PyTorch Straight-Through Estimator (STE) QAT wrappers for INT8 ONNX deployment.

Wraps `nn.Conv2d` modules in place with symmetric per-channel int8 weight fake-quantization
and EMA per-tensor int8 activation fake-quantization (`[-128, 127]`), then unwraps back to
vanilla `nn.Conv2d` modules before ORT static QDQ ONNX export.
"""

from __future__ import annotations

import torch
import torch.nn.functional as F
from torch import nn
from torch.nn.utils import fuse_conv_bn_eval


def _ste_round(x: torch.Tensor) -> torch.Tensor:
    return (torch.round(x) - x).detach() + x


def fake_quant_weight_sym_per_channel(w: torch.Tensor) -> torch.Tensor:
    w_f = w.float()
    max_abs = w_f.abs().amax(dim=(1, 2, 3), keepdim=True).clamp(min=1e-6)
    scale = max_abs / 127.0
    q = torch.clamp(_ste_round(w_f / scale), -127.0, 127.0) * scale
    return q.to(dtype=w.dtype)


def fake_quant_act_sym_tensor(
    x: torch.Tensor,
    abs_max: torch.Tensor,
    momentum: float = 0.05,
    training: bool = True,
) -> torch.Tensor:
    x_f = x.float()
    if training:
        with torch.no_grad():
            cur_max = x_f.detach().abs().amax().clamp(min=1e-5)
            abs_max.mul_(1.0 - momentum).add_(cur_max * momentum)
    scale = abs_max.clamp(min=1e-5) / 127.0
    q = torch.clamp(_ste_round(x_f / scale), -128.0, 127.0) * scale
    return q.to(dtype=x.dtype)


class FakeQuantConv2d(nn.Module):
    """STE fake-quantized wrapper around an `nn.Conv2d` layer with zero per-step CUDA syncs."""

    act_abs_max: torch.Tensor
    act_initialized: torch.Tensor

    def __init__(self, conv: nn.Conv2d) -> None:
        super().__init__()
        self.conv = conv
        self.register_buffer(
            "act_abs_max", torch.tensor(1.0, dtype=torch.float32, device=conv.weight.device)
        )
        self.register_buffer(
            "act_initialized", torch.tensor(False, dtype=torch.bool, device=conv.weight.device)
        )
        self._act_initialized_host = False

    def _load_from_state_dict(
        self,
        state_dict,
        prefix,
        local_metadata,
        strict,
        missing_keys,
        unexpected_keys,
        error_msgs,
    ) -> None:
        super()._load_from_state_dict(
            state_dict, prefix, local_metadata, strict, missing_keys, unexpected_keys, error_msgs
        )
        self._act_initialized_host = bool(self.act_initialized.item())

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if self.training and not self._act_initialized_host:
            with torch.no_grad():
                init_max = x.detach().float().abs().amax().clamp(min=1e-5)
                self.act_abs_max.copy_(init_max)
                self.act_initialized.fill_(True)
            self._act_initialized_host = True
        xq = fake_quant_act_sym_tensor(x, self.act_abs_max, training=self.training)
        wq = fake_quant_weight_sym_per_channel(self.conv.weight)
        b = self.conv.bias
        if b is not None and b.dtype != xq.dtype:
            b = b.to(dtype=xq.dtype)
        return F.conv2d(
            xq,
            wq.to(dtype=xq.dtype),
            b,
            stride=self.conv.stride,
            padding=self.conv.padding,
            dilation=self.conv.dilation,
            groups=self.conv.groups,
        )


def enable_qat_fake_quant(
    module: nn.Module,
    skip_names: tuple[str, ...] = (
        "stem.0",
        "enc1.0.0",
        "head_w",
        "head_g0",
        "head_g0_coarse",
        "coarse_attn",
        "head_c",
        "head_doc",
        "head_edge",
        "head_finger",
        "head_fng",
    ),
    _prefix: str = "",
) -> int:
    """Recursively replaces `nn.Conv2d` leaves with `FakeQuantConv2d` wrappers, matching
    ORT static QDQ exclusions (input stem Conv, Soft-Argmax `coarse_attn`, and output heads stay FP32)."""
    wrapped = 0
    for name, child in list(module.named_children()):
        full_name = f"{_prefix}.{name}" if _prefix else name
        if isinstance(child, FakeQuantConv2d) or name in skip_names or full_name in skip_names:
            continue
        if isinstance(child, nn.Conv2d):
            setattr(module, name, FakeQuantConv2d(child))
            wrapped += 1
        else:
            wrapped += enable_qat_fake_quant(child, skip_names=skip_names, _prefix=full_name)
    return wrapped


def fuse_conv_bn_in_place(module: nn.Module) -> int:
    """Fold `(nn.Conv2d, nn.BatchNorm2d)` pairs into fused `nn.Conv2d` + `nn.Identity()` in place.

    Uses PyTorch's built-in `fuse_conv_bn_eval` so QAT fake-quantization operates on the exact
    BN-folded weights and biases exported to ONNX (eliminating train-vs-export scale drift).
    Handles both consecutive `(Conv2d, BatchNorm2d)` layers in `nn.Sequential` and paired
    `(conv, bn)` / `(convN, bnN)` attributes on custom residual blocks.
    """
    was_training = module.training
    module.eval()
    fused = 0

    def _recurse(mod: nn.Module) -> None:
        nonlocal fused
        if isinstance(mod, nn.Sequential):
            keys = list(mod._modules.keys())
            i = 0
            while i < len(keys):
                cur = mod._modules[keys[i]]
                nxt = mod._modules[keys[i + 1]] if i + 1 < len(keys) else None
                if isinstance(cur, nn.Conv2d) and isinstance(nxt, nn.BatchNorm2d):
                    mod._modules[keys[i]] = fuse_conv_bn_eval(cur, nxt)
                    mod._modules[keys[i + 1]] = nn.Identity()
                    fused += 1
                    i += 2
                    continue
                if cur is not None:
                    _recurse(cur)
                i += 1
            return

        children = list(mod.named_children())
        consumed_bns: set[str] = set()
        for name, child in children:
            if isinstance(child, nn.Conv2d) and name.startswith("conv"):
                bn_name = f"bn{name[4:]}"
                bn_mod = getattr(mod, bn_name, None)
                if isinstance(bn_mod, nn.BatchNorm2d):
                    setattr(mod, name, fuse_conv_bn_eval(child, bn_mod))
                    setattr(mod, bn_name, nn.Identity())
                    consumed_bns.add(bn_name)
                    fused += 1
        for name, child in children:
            if name in consumed_bns or isinstance(child, (nn.Conv2d, nn.BatchNorm2d, nn.Identity)):
                continue
            _recurse(child)

    with torch.no_grad():
        _recurse(module)
    module.train(was_training)
    return fused


def collect_qat_activation_ranges(module: nn.Module) -> dict[str, float]:
    """Capture learned per-tensor `act_abs_max` bounds from `FakeQuantConv2d` leaves before stripping.

    Keys use the exported ONNX weight initializer name (`<module_path>.weight`) so
    `quantize_onnx_static_qdq` can map each learned QAT activation range directly onto the
    matching ONNX `Conv` node's activation input tensor via `TensorQuantOverrides`.
    """
    ranges: dict[str, float] = {}
    for name, child in module.named_modules():
        if isinstance(child, FakeQuantConv2d) and bool(child.act_initialized.item()):
            val = float(child.act_abs_max.detach().float().item())
            if val > 0.0 and torch.isfinite(torch.tensor(val)):
                ranges[f"{name}.weight"] = max(val, 1e-5)
    return ranges


def strip_qat_fake_quant(module: nn.Module) -> int:
    """Restores wrapped `FakeQuantConv2d` nodes back to bare `nn.Conv2d` leaves for ONNX export."""
    restored = 0
    for name, child in list(module.named_children()):
        if isinstance(child, FakeQuantConv2d):
            setattr(module, name, child.conv)
            restored += 1
        else:
            restored += strip_qat_fake_quant(child)
    return restored
