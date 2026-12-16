# SPDX-License-Identifier: MPL-2.0
"""Differentiable projective Jacobian barrier, crease, dewarp losses, and OOM backward step."""

from __future__ import annotations

import contextlib
import gc
from collections.abc import Callable
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any

from macrodoc_dev.cleanroom.train.uvdoc_data import augment_uvdoc_gpu
from macrodoc_dev.cleanroom.train.uvdoc_model import require_torch_uvdoc

if TYPE_CHECKING:
    import torch

_SOBEL_KERNEL_CACHE: dict[tuple[str, Any], tuple[Any, Any]] = {}


def _get_sobel_kernels(
    device: torch.device, dtype: torch.dtype
) -> tuple[torch.Tensor, torch.Tensor]:
    torch, _, _, _, _ = require_torch_uvdoc()

    key = (str(device), dtype)
    cached = _SOBEL_KERNEL_CACHE.get(key)
    if cached is not None:
        return cached
    kx = (
        torch.tensor(
            [[-1.0, 0.0, 1.0], [-2.0, 0.0, 2.0], [-1.0, 0.0, 1.0]],
            dtype=dtype,
            device=device,
        )
        .view(1, 1, 3, 3)
        .repeat(3, 1, 1, 1)
        .contiguous()
    )
    ky = (
        torch.tensor(
            [[-1.0, -2.0, -1.0], [0.0, 0.0, 0.0], [1.0, 2.0, 1.0]],
            dtype=dtype,
            device=device,
        )
        .view(1, 1, 3, 3)
        .repeat(3, 1, 1, 1)
        .contiguous()
    )
    _SOBEL_KERNEL_CACHE[key] = (kx, ky)
    return kx, ky


def sobel_edges_loss_per_sample(pred_img: torch.Tensor, gt_img: torch.Tensor) -> torch.Tensor:
    _, _, F, _, _ = require_torch_uvdoc()
    kx, ky = _get_sobel_kernels(pred_img.device, pred_img.dtype)
    p_in = pred_img.contiguous()
    g_in = gt_img.contiguous()
    gx_p = F.conv2d(p_in, kx, padding=1, groups=3)
    gy_p = F.conv2d(p_in, ky, padding=1, groups=3)
    gx_g = F.conv2d(g_in, kx, padding=1, groups=3)
    gy_g = F.conv2d(g_in, ky, padding=1, groups=3)
    return (gx_p - gx_g).abs().mean(dim=(1, 2, 3)) + (gy_p - gy_g).abs().mean(dim=(1, 2, 3))


def _torch_4corner_projective_grid(g0_uv: torch.Tensor) -> torch.Tensor:
    """Exact differentiable 4-corner projective homography grid for [B, 2, R, C]."""
    torch, _, _, _, _ = require_torch_uvdoc()
    bsz, _, rows, cols = g0_uv.shape
    x0 = g0_uv[:, 0, 0, 0].view(bsz, 1, 1)
    y0 = g0_uv[:, 1, 0, 0].view(bsz, 1, 1)
    x1 = g0_uv[:, 0, 0, -1].view(bsz, 1, 1)
    y1 = g0_uv[:, 1, 0, -1].view(bsz, 1, 1)
    x2 = g0_uv[:, 0, -1, -1].view(bsz, 1, 1)
    y2 = g0_uv[:, 1, -1, -1].view(bsz, 1, 1)
    x3 = g0_uv[:, 0, -1, 0].view(bsz, 1, 1)
    y3 = g0_uv[:, 1, -1, 0].view(bsz, 1, 1)

    dx1, dy1 = x1 - x2, y1 - y2
    dx2, dy2 = x3 - x2, y3 - y2
    sx = x0 - x1 + x2 - x3
    sy = y0 - y1 + y2 - y3
    denom = dx1 * dy2 - dx2 * dy1
    ones = torch.ones_like(denom)
    denom_safe = torch.where(denom >= 0.0, ones, -ones) * denom.abs().clamp(min=1e-4)
    g = (sx * dy2 - dx2 * sy) / denom_safe
    h = (dx1 * sy - sx * dy1) / denom_safe

    u = torch.linspace(0.0, 1.0, cols, device=g0_uv.device, dtype=g0_uv.dtype).view(1, 1, cols)
    v = torch.linspace(0.0, 1.0, rows, device=g0_uv.device, dtype=g0_uv.dtype).view(1, rows, 1)
    w = (1.0 + g * u + h * v).clamp(min=0.15)
    hx = (x0 + ((x1 - x0) + g * x1) * u + ((x3 - x0) + h * x3) * v) / w
    hy = (y0 + ((y1 - y0) + g * y1) * u + ((y3 - y0) + h * y3) * v) / w
    return torch.stack([hx, hy], dim=1)


def compute_torch_det_j(g0_uv: torch.Tensor, h_ref: torch.Tensor | None = None) -> torch.Tensor:
    """Differentiable projective Jacobian ratio det(J_G)/det(J_H) for [B, 2, 65, 45]."""
    torch, _, _, _, _ = require_torch_uvdoc()

    def _tri_areas(grid: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        p00 = grid[:, :, :-1, :-1]
        p10 = grid[:, :, :-1, 1:]
        p01 = grid[:, :, 1:, :-1]
        p11 = grid[:, :, 1:, 1:]
        d1 = (p10[:, 0] - p00[:, 0]) * (p11[:, 1] - p00[:, 1]) - (p10[:, 1] - p00[:, 1]) * (
            p11[:, 0] - p00[:, 0]
        )
        d2 = (p11[:, 0] - p00[:, 0]) * (p01[:, 1] - p00[:, 1]) - (p11[:, 1] - p00[:, 1]) * (
            p01[:, 0] - p00[:, 0]
        )
        return d1, d2

    det1_g, det2_g = _tri_areas(g0_uv)
    with torch.no_grad():
        ref_grid = (
            h_ref.detach() if h_ref is not None else _torch_4corner_projective_grid(g0_uv.detach())
        )
        det1_h, det2_h = _tri_areas(ref_grid)
        top_w = torch.hypot(
            g0_uv[:, 0, 0, -1] - g0_uv[:, 0, 0, 0], g0_uv[:, 1, 0, -1] - g0_uv[:, 1, 0, 0]
        ).clamp(min=1e-4)
        left_h = torch.hypot(
            g0_uv[:, 0, -1, 0] - g0_uv[:, 0, 0, 0], g0_uv[:, 1, -1, 0] - g0_uv[:, 1, 0, 0]
        ).clamp(min=1e-4)
        unif_area = ((top_w / 44.0) * (left_h / 64.0)).clamp(min=1e-7).view(-1, 1, 1)
        ref1 = torch.where(det1_h > 1e-7, det1_h, unif_area)
        ref2 = torch.where(det2_h > 1e-7, det2_h, unif_area)
    return torch.minimum(det1_g / ref1, det2_g / ref2)


@dataclass(frozen=True)
class UVDocLossInputs:
    p_w: torch.Tensor
    p_uv: torch.Tensor
    c_logits: torch.Tensor
    t_w: torch.Tensor
    t_uv: torch.Tensor
    t_c: torch.Tensor
    t_unshaded_u8: torch.Tensor
    has_unshaded: torch.Tensor
    teacher_outputs: tuple[torch.Tensor, torch.Tensor, torch.Tensor] | None = None
    p_uv_coarse: torch.Tensor | None = None
    p_delta_uv: torch.Tensor | None = None
    t_delta_uv: torch.Tensor | None = None


def _uvdoc_crease_loss(c_logits_f: torch.Tensor, t_c_f: torch.Tensor) -> torch.Tensor:
    torch, _, F, _, _ = require_torch_uvdoc()
    bce = F.binary_cross_entropy_with_logits(c_logits_f, t_c_f, reduction="none")
    prob = torch.sigmoid(c_logits_f)
    pt = torch.where(t_c_f >= 0.5, prob, 1.0 - prob)
    alpha_t = torch.where(t_c_f >= 0.5, 0.80, 0.20)
    loss_c_focal = (alpha_t * ((1.0 - pt) ** 2.0) * bce).mean() * 8.0

    t_c_bin = (t_c_f >= 0.5).float()
    pos_mask_f = (t_c_bin.sum(dim=(1, 2, 3)) > 0.0).float()
    c_inter = (prob * t_c_bin).sum(dim=(1, 2, 3))
    c_denom = prob.sum(dim=(1, 2, 3)) + t_c_bin.sum(dim=(1, 2, 3))
    dice_per = 1.0 - (2.0 * c_inter + 1e-4) / (c_denom + 1e-4)
    loss_c_dice = (dice_per * pos_mask_f).sum() / pos_mask_f.sum().clamp(min=1.0)

    neg_mask_f = 1.0 - pos_mask_f
    neg_per = F.relu(prob - 0.15).amax(dim=(1, 2, 3)) * 0.5
    loss_c_neg = (neg_per * neg_mask_f).sum() / neg_mask_f.sum().clamp(min=1.0)
    return loss_c_focal + loss_c_dice + loss_c_neg


def _uvdoc_unshaded_dewarp_loss(
    p_uv_f: torch.Tensor,
    t_uv_f: torch.Tensor,
    t_unshaded_u8: torch.Tensor,
    has_unshaded: torch.Tensor,
) -> torch.Tensor:
    torch, _, F, _, _ = require_torch_uvdoc()
    has_uns_f = has_unshaded.float()
    cam_unshaded = t_unshaded_u8.float() * (1.0 / 255.0)
    p_grid = (
        F.interpolate(p_uv_f, size=(256, 192), mode="bilinear", align_corners=True)
        .permute(0, 2, 3, 1)
        .contiguous()
    )
    g_grid = (
        F.interpolate(t_uv_f, size=(256, 192), mode="bilinear", align_corners=True)
        .permute(0, 2, 3, 1)
        .contiguous()
    )
    dewarp_p = F.grid_sample(
        cam_unshaded, p_grid, mode="bilinear", padding_mode="border", align_corners=True
    )
    with torch.no_grad():
        dewarp_g = F.grid_sample(
            cam_unshaded, g_grid, mode="bilinear", padding_mode="border", align_corners=True
        )
    uns_l1_per = (dewarp_p - dewarp_g).abs().mean(dim=(1, 2, 3))
    uns_sobel_per = sobel_edges_loss_per_sample(dewarp_p, dewarp_g)
    return ((uns_l1_per + 0.5 * uns_sobel_per) * has_uns_f).sum() / has_uns_f.sum().clamp(min=1.0)


def compute_uvdoc_loss(inp: UVDocLossInputs) -> torch.Tensor:
    """100% branchless, zero-CUDA-sync, `torch.compile`-safe projective H+delta UVDoc loss."""
    torch, _, F, _, _ = require_torch_uvdoc()

    p_w_f = inp.p_w.float().contiguous()
    p_uv_f = inp.p_uv.float().contiguous()
    c_logits_f = inp.c_logits.float().contiguous()
    t_w_f = inp.t_w.float().contiguous()
    t_uv_f = inp.t_uv.float().contiguous()
    t_c_f = inp.t_c.float().contiguous()
    t_delta_f = inp.t_delta_uv.float().contiguous() if inp.t_delta_uv is not None else None
    t_h_uv = (
        (t_uv_f - t_delta_f)
        if t_delta_f is not None
        else _torch_4corner_projective_grid(t_uv_f).detach()
    )

    loss_w = F.l1_loss(p_w_f, t_w_f)
    loss_uv = F.l1_loss(p_uv_f, t_uv_f)

    p_dr = p_uv_f[:, :, 1:, :] - p_uv_f[:, :, :-1, :]
    t_dr = t_uv_f[:, :, 1:, :] - t_uv_f[:, :, :-1, :]
    p_dc = p_uv_f[:, :, :, 1:] - p_uv_f[:, :, :, :-1]
    t_dc = t_uv_f[:, :, :, 1:] - t_uv_f[:, :, :, :-1]
    loss_jac = F.l1_loss(p_dr, t_dr) + F.l1_loss(p_dc, t_dc)

    d2_pr = p_dr[:, :, 1:, :] - p_dr[:, :, :-1, :]
    d2_tr = t_dr[:, :, 1:, :] - t_dr[:, :, :-1, :]
    w_smooth_r = (1.0 - t_c_f[:, 0:1, 1:-1, :]).clamp(0.0, 1.0)
    d2_pc = p_dc[:, :, :, 1:] - p_dc[:, :, :, :-1]
    d2_tc = t_dc[:, :, :, 1:] - t_dc[:, :, :, :-1]
    w_smooth_c = (1.0 - t_c_f[:, 1:2, :, 1:-1]).clamp(0.0, 1.0)
    loss_curv = ((d2_pr - d2_tr).abs() * w_smooth_r).sum() / (
        w_smooth_r.sum().clamp(min=1.0) * 2.0
    ) + ((d2_pc - d2_tc).abs() * w_smooth_c).sum() / (w_smooth_c.sum().clamp(min=1.0) * 2.0)

    gt_dj = compute_torch_det_j(t_uv_f, h_ref=t_h_uv).detach()
    soft_floor = torch.minimum(gt_dj.clamp(min=0.18), torch.full_like(gt_dj, 0.30))
    hard_floor = torch.minimum(gt_dj.clamp(min=0.16), torch.full_like(gt_dj, 0.22))

    def _det_j_barrier(uv: torch.Tensor) -> torch.Tensor:
        dj = compute_torch_det_j(uv, h_ref=t_h_uv)
        v1 = F.relu(soft_floor - dj)
        v2 = F.relu(hard_floor - dj)
        worst = v2.amax(dim=(1, 2))
        return 2.0 * v1.mean() + 2.0 * worst.mean() + 8.0 * (worst**2).mean()

    loss_coarse = torch.zeros((), dtype=torch.float32, device=p_uv_f.device)
    if inp.p_uv_coarse is not None:
        pc_f = inp.p_uv_coarse.float().contiguous()
        t_h_dr = t_h_uv[:, :, 1:, :] - t_h_uv[:, :, :-1, :]
        t_h_dc = t_h_uv[:, :, :, 1:] - t_h_uv[:, :, :, :-1]
        loss_coarse_jac = F.l1_loss(pc_f[:, :, 1:, :] - pc_f[:, :, :-1, :], t_h_dr) + F.l1_loss(
            pc_f[:, :, :, 1:] - pc_f[:, :, :, :-1], t_h_dc
        )
        p_c4 = torch.stack(
            [pc_f[:, :, 0, 0], pc_f[:, :, 0, -1], pc_f[:, :, -1, -1], pc_f[:, :, -1, 0]], dim=2
        )
        t_c4 = torch.stack(
            [t_h_uv[:, :, 0, 0], t_h_uv[:, :, 0, -1], t_h_uv[:, :, -1, -1], t_h_uv[:, :, -1, 0]],
            dim=2,
        )
        loss_coarse = (
            2.0 * F.l1_loss(pc_f, t_h_uv)
            + 1.0 * F.l1_loss(p_c4, t_c4)
            + 1.0 * loss_coarse_jac
            + 0.5 * _det_j_barrier(pc_f)
        )

    loss_delta = torch.zeros((), dtype=torch.float32, device=p_uv_f.device)
    if inp.p_delta_uv is not None and t_delta_f is not None:
        pd_f = inp.p_delta_uv.float().contiguous()
        loss_delta = 3.0 * F.l1_loss(pd_f, t_delta_f) + 1.5 * (
            F.l1_loss(
                pd_f[:, :, 1:, :] - pd_f[:, :, :-1, :],
                t_delta_f[:, :, 1:, :] - t_delta_f[:, :, :-1, :],
            )
            + F.l1_loss(
                pd_f[:, :, :, 1:] - pd_f[:, :, :, :-1],
                t_delta_f[:, :, :, 1:] - t_delta_f[:, :, :, :-1],
            )
        )

    loss_det = _det_j_barrier(p_uv_f)
    loss_c = _uvdoc_crease_loss(c_logits_f, t_c_f)
    loss_unshaded = _uvdoc_unshaded_dewarp_loss(p_uv_f, t_uv_f, inp.t_unshaded_u8, inp.has_unshaded)

    loss_kd = torch.zeros((), dtype=torch.float32, device=p_uv_f.device)
    if inp.teacher_outputs is not None:
        tw, tuv, tc_logits = inp.teacher_outputs
        loss_kd = (
            F.l1_loss(p_uv_f, tuv.float().detach().contiguous())
            + 0.5 * F.l1_loss(p_w_f, tw.float().detach().contiguous())
            + 0.5
            * F.binary_cross_entropy_with_logits(
                c_logits_f, torch.sigmoid(tc_logits.float().detach().contiguous())
            )
        )

    return (
        loss_uv * 4.0
        + loss_jac * 3.0
        + loss_curv * 0.75
        + loss_coarse
        + loss_delta
        + loss_w
        + loss_det
        + loss_c * 2.0
        + 0.35 * loss_unshaded
        + 0.5 * loss_kd
    )


@dataclass(frozen=True)
class UVDocOomStep:
    xb_u8: torch.Tensor
    uns_t: torch.Tensor
    has_uns: torch.Tensor
    tw_t: torch.Tensor
    tuv_t: torch.Tensor
    tdelta_t: torch.Tensor
    tc_t: torch.Tensor
    tp_t: torch.Tensor | None
    device: torch.device
    use_channels_last: bool
    amp_ctx_fn: Callable[[], contextlib.AbstractContextManager[object]]
    forward_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]]
    eager_forward_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]]
    optimizer: torch.optim.Optimizer
    micro_chunks: int
    stage_label: str


def uvdoc_backward_with_oom_recovery(step: UVDocOomStep) -> tuple[torch.Tensor, int]:
    """Run forward + compute_uvdoc_loss + backward, auto-splitting into gradient-accumulated
    micro-batches on CUDA OutOfMemoryError while preserving exact effective batch size & LR schedule."""
    torch, _, _, _, _ = require_torch_uvdoc()

    oom_exc = getattr(torch, "OutOfMemoryError", torch.cuda.OutOfMemoryError)
    total_bs = int(step.xb_u8.shape[0])
    chunks = max(1, min(int(step.micro_chunks), total_bs))

    def _forward_and_loss(
        s0: int,
        s1: int,
        fwd_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]],
    ) -> torch.Tensor:
        xb = step.xb_u8[s0:s1].to(step.device, non_blocking=True).float().mul_(1.0 / 255.0)
        xb = augment_uvdoc_gpu(xb)
        if step.use_channels_last:
            xb = xb.to(memory_format=torch.channels_last)
        uns = step.uns_t[s0:s1].to(step.device, non_blocking=True)
        huns = step.has_uns[s0:s1].to(step.device, non_blocking=True)
        t_w = step.tw_t[s0:s1].to(step.device, non_blocking=True)
        t_uv = step.tuv_t[s0:s1].to(step.device, non_blocking=True)
        t_delta = step.tdelta_t[s0:s1].to(step.device, non_blocking=True)
        t_c = step.tc_t[s0:s1].to(step.device, non_blocking=True)
        t_outs = None
        if step.tp_t is not None:
            tp_dev = step.tp_t[s0:s1].to(step.device, non_blocking=True)
            t_outs = (tp_dev[:, 0:3], tp_dev[:, 3:5], tp_dev[:, 5:7])
        with step.amp_ctx_fn():
            pw, puv, cl, ph_uv, pdelta = fwd_fn(xb)
            return compute_uvdoc_loss(
                UVDocLossInputs(
                    p_w=pw,
                    p_uv=puv,
                    c_logits=cl,
                    t_w=t_w,
                    t_uv=t_uv,
                    t_c=t_c,
                    t_unshaded_u8=uns,
                    has_unshaded=huns,
                    teacher_outputs=t_outs,
                    p_uv_coarse=ph_uv,
                    p_delta_uv=pdelta,
                    t_delta_uv=t_delta,
                )
            )

    def _run_attempt(cur_chunks: int) -> torch.Tensor:
        step.optimizer.zero_grad(set_to_none=True)
        if cur_chunks == 1:
            loss = _forward_and_loss(0, total_bs, step.forward_fn)
            loss.backward()
            return loss.detach()

        mb_size = (total_bs + cur_chunks - 1) // cur_chunks
        total_loss = torch.zeros((), dtype=torch.float32, device=step.device)
        for s0 in range(0, total_bs, mb_size):
            s1 = min(total_bs, s0 + mb_size)
            frac = float(s1 - s0) / float(total_bs)
            mb_loss = _forward_and_loss(s0, s1, step.eager_forward_fn)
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
