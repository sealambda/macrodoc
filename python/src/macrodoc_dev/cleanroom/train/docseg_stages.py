# SPDX-License-Identifier: MPL-2.0
"""Teacher distillation, student EMA, and QAT training stage runners for MobileNetV4-DocSeg-320."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any

from macrodoc_dev.cleanroom.train.docseg_export import evaluate_docseg_val_probe
from macrodoc_dev.cleanroom.train.docseg_model import (
    DocSegOomStep,
    DocSegRunCtx,
    build_torch_docseg_model,
    docseg_backward_with_oom_recovery,
    maybe_compile_docseg,
    require_torch_model,
)
from macrodoc_dev.cleanroom.train.ml_train_utils import (
    ModelEMA,
    make_adamw,
    make_lr_scheduler,
    restore_scheduler_safe,
    save_torch_ckpt,
    should_pause_training,
    step_scheduler_safe,
)

if TYPE_CHECKING:
    import torch
    from torch import nn

try:
    from macrodoc_dev.cleanroom.train.qat_utils import (
        collect_qat_activation_ranges as _collect_qat_activation_ranges,
        enable_qat_fake_quant as _enable_qat_fake_quant,
        fuse_conv_bn_in_place as _fuse_conv_bn_in_place,
        strip_qat_fake_quant as _strip_qat_fake_quant,
    )
except ImportError:
    _collect_qat_activation_ranges = None
    _enable_qat_fake_quant = None
    _fuse_conv_bn_in_place = None
    _strip_qat_fake_quant = None


def _require_qat_utils():
    if (
        _collect_qat_activation_ranges is None
        or _enable_qat_fake_quant is None
        or _fuse_conv_bn_in_place is None
        or _strip_qat_fake_quant is None
    ):
        raise RuntimeError(
            "qat_utils (PyTorch) is required for DocSeg QAT; run via .direnv/ml-venv"
        )
    return (
        _collect_qat_activation_ranges,
        _enable_qat_fake_quant,
        _fuse_conv_bn_in_place,
        _strip_qat_fake_quant,
    )


@dataclass(frozen=True)
class _StageOptState:
    optimizer: torch.optim.Optimizer
    scheduler: torch.optim.lr_scheduler.LRScheduler
    step_per_batch: bool
    total_steps: int


@dataclass
class _StudentBestState:
    score: float = float("-inf")
    state_dict: dict[str, Any] | None = None


@dataclass
class _StudentStageBundle:
    model: nn.Module
    ema: ModelEMA
    opt_state: _StageOptState
    best: _StudentBestState
    student_run: Callable[[torch.Tensor], tuple[torch.Tensor, ...]]
    teacher_fwd: Callable[[torch.Tensor], tuple[torch.Tensor, ...]] | None


def _load_docseg_teacher_resume(
    ctx: DocSegRunCtx,
    teacher_model: nn.Module,
    opt_state: _StageOptState,
) -> tuple[int, int, bool, bool]:
    torch, _, _ = require_torch_model()
    start_t_ep, start_t_step = 0, 0
    teacher_loaded, teacher_ckpt_persisted = False, False
    if ctx.cfg.resume and ctx.teacher_ckpt_path is not None and ctx.teacher_ckpt_path.is_file():
        try:
            t_loaded = torch.load(ctx.teacher_ckpt_path, map_location="cpu", weights_only=True)
            if t_loaded.get("config") == ctx.cfg_sig and t_loaded.get("teacher_state") is not None:
                teacher_model.load_state_dict(t_loaded["teacher_state"], strict=False)
                teacher_loaded = True
                if t_loaded.get("done"):
                    start_t_ep = ctx.teacher_epochs
                    teacher_ckpt_persisted = True
        except (OSError, RuntimeError, ValueError, EOFError) as exc:
            print(
                f"[DocSeg-Teacher] WARN: ignoring unreadable teacher ckpt {ctx.teacher_ckpt_path}: {exc}",
                flush=True,
            )
    if ctx.ckpt_state is not None:
        if (not teacher_loaded) and ctx.ckpt_state.get("teacher_state") is not None:
            teacher_model.load_state_dict(ctx.ckpt_state["teacher_state"], strict=False)
            teacher_loaded = True
        if ctx.ckpt_state.get("stage") == "teacher":
            start_t_ep = int(ctx.ckpt_state.get("epoch", 0))
            start_t_step = max(0, int(ctx.ckpt_state.get("resume_step", 0)))
            if ctx.ckpt_state.get("opt_state") is not None:
                opt_state.optimizer.load_state_dict(ctx.ckpt_state["opt_state"])
            restore_scheduler_safe(
                opt_state.scheduler,
                opt_state.step_per_batch,
                opt_state.total_steps,
                ctx.ckpt_state,
                start_epoch=start_t_ep,
                steps_per_epoch=len(ctx.loader),
            )
        elif ctx.ckpt_state.get("stage") in ("student", "qat", "done"):
            if ctx.ckpt_state.get("stage") == "student" and not teacher_loaded:
                raise RuntimeError(
                    "FAIL: Cannot resume DocSeg student distillation without trained teacher weights "
                    f"(missing {ctx.teacher_ckpt_path} and no embedded teacher_state in {ctx.ckpt_path})"
                )
            start_t_ep = ctx.teacher_epochs
    return start_t_ep, start_t_step, teacher_loaded, teacher_ckpt_persisted


def _save_docseg_teacher_ckpt(
    ctx: DocSegRunCtx,
    teacher_model: nn.Module,
    opt_state: _StageOptState,
    *,
    epoch: int,
    resume_step: int | None = None,
) -> dict[str, torch.Tensor]:
    t_state_cpu = {k: v.detach().cpu() for k, v in teacher_model.state_dict().items()}
    if ctx.ckpt_path is not None:
        payload: dict[str, Any] = {
            "config": ctx.cfg_sig,
            "stage": "teacher",
            "epoch": epoch,
            "ckpt_seq": ctx.ckpt_seq,
            "teacher_state": t_state_cpu,
            "opt_state": opt_state.optimizer.state_dict(),
            "sched_state": opt_state.scheduler.state_dict(),
            "sched_type": "onecycle" if opt_state.step_per_batch else "cosine",
            "sched_total_steps": opt_state.total_steps,
        }
        if resume_step is not None:
            payload["resume_step"] = resume_step
        save_torch_ckpt(ctx.ckpt_path, payload)
    return t_state_cpu


def _run_docseg_teacher_epoch(
    ctx: DocSegRunCtx,
    teacher_model: nn.Module,
    teacher_run: Callable[[torch.Tensor], tuple[torch.Tensor, ...]],
    opt_state: _StageOptState,
    *,
    ep: int,
    skip_steps: int,
    micro_chunks: int,
) -> tuple[float, int, dict[str, Any] | None]:
    torch, _, _ = require_torch_model()
    ctx.train_ds.set_epoch(ep)
    if ctx.sampler is not None:
        ctx.sampler.set_epoch(ep)
    teacher_model.train()
    eager_fn = maybe_compile_docseg(teacher_model, False, ctx.device, "forward_features")
    loss_accum = torch.zeros((), dtype=torch.float32, device=ctx.device)
    steps = 0
    for batch_idx, (xb_t, td_t, te_t, tf_t, wt_t) in enumerate(ctx.loader):
        if batch_idx < skip_steps:
            continue
        step_loss, micro_chunks = docseg_backward_with_oom_recovery(
            DocSegOomStep(
                xb_t=xb_t,
                td_t=td_t,
                te_t=te_t,
                tf_t=tf_t,
                wt_t=wt_t,
                pos_w=ctx.pos_w,
                device=ctx.device,
                amp_ctx_fn=ctx.amp_ctx,
                forward_fn=teacher_run,
                eager_forward_fn=eager_fn,
                optimizer=opt_state.optimizer,
                micro_chunks=micro_chunks,
                stage_label="DocSeg-Teacher",
            )
        )
        opt_state.optimizer.step()
        if opt_state.step_per_batch:
            step_scheduler_safe(opt_state.scheduler, True)
        loss_accum += step_loss
        steps += 1
        if steps % 50 == 0:
            mid_pause = should_pause_training(ctx.cfg.abort_file, ctx.t_train0, ctx.cfg.max_hours)
            if mid_pause is not None:
                mid_loss = float(loss_accum.item()) / max(steps, 1)
                ctx.ckpt_seq += 1
                _save_docseg_teacher_ckpt(
                    ctx, teacher_model, opt_state, epoch=ep, resume_step=batch_idx + 1
                )
                ctx.emit_hb("teacher", ep, ctx.teacher_epochs, mid_loss, paused_reason=mid_pause)
                return (
                    mid_loss,
                    micro_chunks,
                    {
                        "model": "MobileNetV4-DocSeg-320",
                        "paused": True,
                        "paused_reason": mid_pause,
                        "stage": "teacher",
                        "epoch": ep,
                    },
                )
    if not opt_state.step_per_batch:
        step_scheduler_safe(opt_state.scheduler, False)
    return float(loss_accum.item()) / max(steps, 1), micro_chunks, None


def run_docseg_teacher_stage(ctx: DocSegRunCtx) -> tuple[nn.Module | None, dict[str, Any] | None]:
    torch, _, _ = require_torch_model()
    if not ctx.cfg.distill_teacher:
        return None, None

    teacher_model: nn.Module = build_torch_docseg_model(teacher=True, input_channels=ctx.in_ch).to(
        ctx.device
    )
    if ctx.use_channels_last:
        teacher_model = teacher_model.to(memory_format=torch.channels_last)
    t_opt = make_adamw(teacher_model, lr=ctx.cfg.lr, device=ctx.device, weight_decay=1e-4)
    t_sched, t_step_per_batch, t_total_steps = make_lr_scheduler(
        t_opt, ctx.cfg.lr, ctx.teacher_epochs, len(ctx.loader)
    )
    opt_state = _StageOptState(t_opt, t_sched, t_step_per_batch, t_total_steps)
    start_t_ep, start_t_step, teacher_loaded, teacher_ckpt_persisted = _load_docseg_teacher_resume(
        ctx, teacher_model, opt_state
    )
    teacher_run = (
        maybe_compile_docseg(
            teacher_model,
            ctx.cfg.compile_model and not ctx.cfg.smoke,
            ctx.device,
            "forward_features",
        )
        if start_t_ep < ctx.teacher_epochs
        else None
    )
    t_micro_chunks = 1
    for ep in range(start_t_ep, ctx.teacher_epochs):
        if teacher_run is None:
            raise RuntimeError("Teacher runner missing during active teacher epoch")
        avg_loss, t_micro_chunks, mid_paused = _run_docseg_teacher_epoch(
            ctx,
            teacher_model,
            teacher_run,
            opt_state,
            ep=ep,
            skip_steps=start_t_step if ep == start_t_ep else 0,
            micro_chunks=t_micro_chunks,
        )
        if mid_paused is not None:
            return None, mid_paused
        ctx.ckpt_seq += 1
        pause_why = should_pause_training(ctx.cfg.abort_file, ctx.t_train0, ctx.cfg.max_hours)
        t_state_cpu: dict[str, torch.Tensor] | None = None
        if ctx.ckpt_path is not None and (
            pause_why is not None or (ep + 1) == ctx.teacher_epochs or (ep + 1) % 4 == 0
        ):
            t_state_cpu = _save_docseg_teacher_ckpt(ctx, teacher_model, opt_state, epoch=ep + 1)
        if ctx.teacher_ckpt_path is not None and (ep + 1) == ctx.teacher_epochs:
            if t_state_cpu is None:
                t_state_cpu = {k: v.detach().cpu() for k, v in teacher_model.state_dict().items()}
            save_torch_ckpt(
                ctx.teacher_ckpt_path,
                {"config": ctx.cfg_sig, "done": True, "teacher_state": t_state_cpu},
            )
            teacher_ckpt_persisted = True
        ctx.emit_hb("teacher", ep + 1, ctx.teacher_epochs, avg_loss, paused_reason=pause_why)
        if ep == 0 or (ep + 1) == ctx.teacher_epochs or (ep + 1) % 5 == 0:
            print(
                f"[DocSeg-Teacher] epoch={ep + 1}/{ctx.teacher_epochs} device={ctx.device.type} loss={avg_loss:.4f}",
                flush=True,
            )
        if pause_why:
            return None, {
                "model": "MobileNetV4-DocSeg-320",
                "paused": True,
                "paused_reason": pause_why,
                "stage": "teacher",
                "epoch": ep + 1,
            }

    if (
        ctx.teacher_ckpt_path is not None
        and not teacher_ckpt_persisted
        and (teacher_loaded or start_t_ep < ctx.teacher_epochs)
    ):
        save_torch_ckpt(
            ctx.teacher_ckpt_path,
            {
                "config": ctx.cfg_sig,
                "done": True,
                "teacher_state": {
                    k: v.detach().cpu() for k, v in teacher_model.state_dict().items()
                },
            },
        )
    teacher_model.eval()
    for p in teacher_model.parameters():
        p.requires_grad_(False)
    return teacher_model, None


def _save_docseg_student_ckpt(
    ctx: DocSegRunCtx,
    model: nn.Module,
    ema: ModelEMA,
    opt_state: _StageOptState,
    best: _StudentBestState,
    *,
    epoch: int,
    resume_step: int | None = None,
) -> None:
    if ctx.ckpt_path is None:
        return
    payload: dict[str, Any] = {
        "config": ctx.cfg_sig,
        "stage": "student",
        "epoch": epoch,
        "ckpt_seq": ctx.ckpt_seq,
        "best_score": best.score,
        "best_student_state": best.state_dict,
        "student_state": {k: v.detach().cpu() for k, v in model.state_dict().items()},
        "ema_state": ema.state_dict(),
        "ema_updates": ema.updates,
        "opt_state": opt_state.optimizer.state_dict(),
        "sched_state": opt_state.scheduler.state_dict(),
        "sched_type": "onecycle" if opt_state.step_per_batch else "cosine",
        "sched_total_steps": opt_state.total_steps,
    }
    if resume_step is not None:
        payload["resume_step"] = resume_step
    save_torch_ckpt(ctx.ckpt_path, payload)


def _load_docseg_student_resume(
    ctx: DocSegRunCtx,
    model: nn.Module,
    ema: ModelEMA,
    opt_state: _StageOptState,
) -> tuple[int, int, _StudentBestState]:
    start_s_ep, start_s_step = 0, 0
    best = _StudentBestState()
    if ctx.ckpt_state is None:
        return start_s_ep, start_s_step, best
    if ctx.ckpt_state.get("student_state") is not None and ctx.ckpt_state.get("stage") in (
        "student",
        "qat",
        "done",
    ):
        model.load_state_dict(ctx.ckpt_state["student_state"], strict=False)
    resumed_ep = (
        int(ctx.ckpt_state.get("epoch", 0)) if ctx.ckpt_state.get("stage") == "student" else 0
    )
    saved_ema_updates = ctx.ckpt_state.get("ema_updates")
    ema_updates = (
        int(saved_ema_updates) if saved_ema_updates is not None else (resumed_ep * len(ctx.loader))
    )
    if ctx.ckpt_state.get("ema_state") is not None:
        ema.load_state_dict(ctx.ckpt_state["ema_state"], updates=ema_updates)
    else:
        ema.load_state_dict(
            {k: v.detach().cpu() for k, v in model.state_dict().items()}, updates=ema_updates
        )
    best.score = float(ctx.ckpt_state.get("best_score", float("-inf")))
    best.state_dict = ctx.ckpt_state.get("best_student_state")
    if ctx.ckpt_state.get("stage") == "student":
        start_s_ep = int(ctx.ckpt_state.get("epoch", 0))
        start_s_step = max(0, int(ctx.ckpt_state.get("resume_step", 0)))
        if ctx.ckpt_state.get("opt_state") is not None:
            opt_state.optimizer.load_state_dict(ctx.ckpt_state["opt_state"])
        restore_scheduler_safe(
            opt_state.scheduler,
            opt_state.step_per_batch,
            opt_state.total_steps,
            ctx.ckpt_state,
            start_epoch=start_s_ep,
            steps_per_epoch=len(ctx.loader),
        )
    elif ctx.ckpt_state.get("stage") in ("qat", "done"):
        start_s_ep = ctx.epochs
    return start_s_ep, start_s_step, best


def _probe_docseg_student_epoch(
    ctx: DocSegRunCtx,
    model: nn.Module,
    ema: ModelEMA,
    best: _StudentBestState,
) -> tuple[dict[str, Any], bool]:
    raw_probe = evaluate_docseg_val_probe(
        model,
        ctx.val_paths,
        ctx.device,
        label_override=ctx.label_override,
        use_amp=ctx.use_amp,
        input_channels=ctx.in_ch,
    )
    ema_probe = evaluate_docseg_val_probe(
        ema.ema,
        ctx.val_paths,
        ctx.device,
        label_override=ctx.label_override,
        use_amp=ctx.use_amp,
        input_channels=ctx.in_ch,
    )

    def _score(vp: dict[str, float]) -> float:
        return vp["white_iou"] + 0.5 * vp["finger_recall"] - 0.01 * vp["corner_err_px"]

    raw_sc, ema_sc = _score(raw_probe), _score(ema_probe)
    use_ema = ema_sc >= raw_sc
    val_probe: dict[str, Any] = {**(ema_probe if use_ema else raw_probe), "used_ema": use_ema}
    cand_score = ema_sc if use_ema else raw_sc
    improved = False
    if cand_score >= best.score:
        best.score = cand_score
        best.state_dict = (
            ema.state_dict()
            if use_ema
            else {k: v.detach().cpu() for k, v in model.state_dict().items()}
        )
        improved = True
    return val_probe, improved


def _run_docseg_student_epoch(
    ctx: DocSegRunCtx,
    bundle: _StudentStageBundle,
    *,
    epoch: int,
    skip_steps: int,
    micro_chunks: int,
) -> tuple[float, int, dict[str, Any] | None]:
    torch, _, _ = require_torch_model()
    ctx.train_ds.set_epoch(1000 + epoch)
    if ctx.sampler is not None:
        ctx.sampler.set_epoch(1000 + epoch)
    bundle.model.train()
    eager_fn = maybe_compile_docseg(bundle.model, False, ctx.device, "forward_features")
    loss_accum = torch.zeros((), dtype=torch.float32, device=ctx.device)
    steps = 0
    for batch_idx, (xb_t, td_t, te_t, tf_t, wt_t) in enumerate(ctx.loader):
        if batch_idx < skip_steps:
            continue
        step_loss, micro_chunks = docseg_backward_with_oom_recovery(
            DocSegOomStep(
                xb_t=xb_t,
                td_t=td_t,
                te_t=te_t,
                tf_t=tf_t,
                wt_t=wt_t,
                pos_w=ctx.pos_w,
                device=ctx.device,
                amp_ctx_fn=ctx.amp_ctx,
                forward_fn=bundle.student_run,
                eager_forward_fn=eager_fn,
                optimizer=bundle.opt_state.optimizer,
                micro_chunks=micro_chunks,
                stage_label="DocSeg-320",
                teacher_forward_fn=bundle.teacher_fwd,
            )
        )
        bundle.opt_state.optimizer.step()
        if bundle.opt_state.step_per_batch:
            step_scheduler_safe(bundle.opt_state.scheduler, True)
        bundle.ema.update(bundle.model)
        loss_accum += step_loss
        steps += 1
        if steps % 50 == 0:
            mid_pause = should_pause_training(ctx.cfg.abort_file, ctx.t_train0, ctx.cfg.max_hours)
            if mid_pause is not None:
                mid_loss = float(loss_accum.item()) / max(steps, 1)
                ctx.ckpt_seq += 1
                _save_docseg_student_ckpt(
                    ctx,
                    bundle.model,
                    bundle.ema,
                    bundle.opt_state,
                    bundle.best,
                    epoch=epoch,
                    resume_step=batch_idx + 1,
                )
                ctx.emit_hb("student", epoch, ctx.epochs, mid_loss, paused_reason=mid_pause)
                return (
                    mid_loss,
                    micro_chunks,
                    {
                        "model": "MobileNetV4-DocSeg-320",
                        "paused": True,
                        "paused_reason": mid_pause,
                        "stage": "student",
                        "epoch": epoch,
                    },
                )
    if not bundle.opt_state.step_per_batch:
        step_scheduler_safe(bundle.opt_state.scheduler, False)
    return float(loss_accum.item()) / max(steps, 1), micro_chunks, None


def run_docseg_student_stage(
    ctx: DocSegRunCtx, teacher_model: nn.Module | None
) -> tuple[nn.Module, dict[str, Any] | None]:
    torch, _, _ = require_torch_model()
    model: nn.Module = build_torch_docseg_model(teacher=False, input_channels=ctx.in_ch).to(
        ctx.device
    )
    if ctx.use_channels_last:
        model = model.to(memory_format=torch.channels_last)
    ema = ModelEMA(model, decay=0.999)
    optimizer = make_adamw(model, lr=ctx.cfg.lr, device=ctx.device, weight_decay=1e-4)
    scheduler, step_per_batch, s_total_steps = make_lr_scheduler(
        optimizer, ctx.cfg.lr, ctx.epochs, len(ctx.loader)
    )
    opt_state = _StageOptState(optimizer, scheduler, step_per_batch, s_total_steps)
    start_s_ep, start_s_step, best = _load_docseg_student_resume(ctx, model, ema, opt_state)
    student_run = (
        maybe_compile_docseg(
            model, ctx.cfg.compile_model and not ctx.cfg.smoke, ctx.device, "forward_features"
        )
        if start_s_ep < ctx.epochs
        else None
    )
    teacher_fwd = (
        maybe_compile_docseg(teacher_model, False, ctx.device, "forward_features")
        if teacher_model is not None
        else None
    )
    s_micro_chunks = 1

    for epoch in range(start_s_ep, ctx.epochs):
        if student_run is None:
            raise RuntimeError("Student forward runner missing during active training epoch")
        bundle = _StudentStageBundle(model, ema, opt_state, best, student_run, teacher_fwd)
        avg_loss, s_micro_chunks, mid_paused = _run_docseg_student_epoch(
            ctx,
            bundle,
            epoch=epoch,
            skip_steps=start_s_step if epoch == start_s_ep else 0,
            micro_chunks=s_micro_chunks,
        )
        if mid_paused is not None:
            return model, mid_paused

        val_probe: dict[str, Any] | None = None
        improved_best = False
        if (not ctx.cfg.smoke) and ((epoch + 1) % 4 == 0 or (epoch + 1) == ctx.epochs):
            val_probe, improved_best = _probe_docseg_student_epoch(ctx, model, ema, best)

        ctx.ckpt_seq += 1
        pause_why = should_pause_training(ctx.cfg.abort_file, ctx.t_train0, ctx.cfg.max_hours)
        if ctx.ckpt_path is not None and (
            pause_why is not None
            or improved_best
            or (epoch + 1) == ctx.epochs
            or (epoch + 1) % 4 == 0
        ):
            _save_docseg_student_ckpt(ctx, model, ema, opt_state, best, epoch=epoch + 1)
        ctx.emit_hb(
            "student", epoch + 1, ctx.epochs, avg_loss, val_probe=val_probe, paused_reason=pause_why
        )
        if epoch == 0 or (epoch + 1) == ctx.epochs or (epoch + 1) % 4 == 0:
            probe_s = f" val={val_probe}" if val_probe else ""
            print(
                f"[DocSeg-320] epoch={epoch + 1}/{ctx.epochs} device={ctx.device.type} loss={avg_loss:.4f}{probe_s}",
                flush=True,
            )
        if pause_why:
            return model, {
                "model": "MobileNetV4-DocSeg-320",
                "paused": True,
                "paused_reason": pause_why,
                "stage": "student",
                "epoch": epoch + 1,
            }

    in_post_student_ckpt = ctx.ckpt_state is not None and ctx.ckpt_state.get("stage") in (
        "qat",
        "done",
    )
    if not in_post_student_ckpt:
        if best.state_dict is not None:
            model.load_state_dict(best.state_dict, strict=False)
        elif not ctx.cfg.smoke:
            model.load_state_dict(ema.state_dict(), strict=False)
    return model, None


def _run_docseg_qat_epoch(
    ctx: DocSegRunCtx,
    model: nn.Module,
    q_opt: torch.optim.Optimizer,
    *,
    qep: int,
    total_q_epochs: int,
    skip_q: int,
    micro_chunks: int,
) -> tuple[float, int, dict[str, Any] | None]:
    torch, _, _ = require_torch_model()
    ctx.train_ds.set_epoch(2000 + qep)
    if ctx.sampler is not None:
        ctx.sampler.set_epoch(2000 + qep)
    model.train()
    fwd_fn = maybe_compile_docseg(model, False, ctx.device, "forward_features")
    q_accum = torch.zeros((), dtype=torch.float32, device=ctx.device)
    qsteps = 0
    for q_idx, (xb_t, td_t, te_t, tf_t, wt_t) in enumerate(ctx.loader):
        if q_idx < skip_q:
            continue
        step_loss, micro_chunks = docseg_backward_with_oom_recovery(
            DocSegOomStep(
                xb_t=xb_t,
                td_t=td_t,
                te_t=te_t,
                tf_t=tf_t,
                wt_t=wt_t,
                pos_w=ctx.pos_w,
                device=ctx.device,
                amp_ctx_fn=ctx.amp_ctx,
                forward_fn=fwd_fn,
                eager_forward_fn=fwd_fn,
                optimizer=q_opt,
                micro_chunks=micro_chunks,
                stage_label="DocSeg-QAT",
            )
        )
        q_opt.step()
        q_accum += step_loss
        qsteps += 1
        if qsteps % 50 == 0:
            mid_pause = should_pause_training(ctx.cfg.abort_file, ctx.t_train0, ctx.cfg.max_hours)
            if mid_pause is not None:
                mid_qavg = float(q_accum.item()) / max(qsteps, 1)
                ctx.ckpt_seq += 1
                if ctx.ckpt_path is not None:
                    save_torch_ckpt(
                        ctx.ckpt_path,
                        {
                            "config": ctx.cfg_sig,
                            "stage": "qat",
                            "epoch": qep,
                            "resume_step": q_idx + 1,
                            "ckpt_seq": ctx.ckpt_seq,
                            "qat_state": {
                                k: v.detach().cpu() for k, v in model.state_dict().items()
                            },
                        },
                    )
                ctx.emit_hb("qat", qep, total_q_epochs, mid_qavg, paused_reason=mid_pause)
                return (
                    mid_qavg,
                    micro_chunks,
                    {
                        "model": "MobileNetV4-DocSeg-320",
                        "paused": True,
                        "paused_reason": mid_pause,
                        "stage": "qat",
                        "epoch": qep,
                    },
                )
    return float(q_accum.item()) / max(qsteps, 1), micro_chunks, None


def run_docseg_qat_stage(
    ctx: DocSegRunCtx, model: nn.Module
) -> tuple[nn.Module, dict[str, float] | None, dict[str, Any] | None]:
    torch, _, _ = require_torch_model()
    if not ctx.cfg.qat:
        return model, None, None
    (
        collect_qat_activation_ranges,
        enable_qat_fake_quant,
        fuse_conv_bn_in_place,
        strip_qat_fake_quant,
    ) = _require_qat_utils()

    fused_bn = fuse_conv_bn_in_place(model)
    wrapped = enable_qat_fake_quant(model)
    model.to(ctx.device)
    if ctx.use_channels_last:
        model = model.to(memory_format=torch.channels_last)
    q_opt = make_adamw(model, lr=ctx.cfg.lr * 0.1, device=ctx.device, weight_decay=1e-4)
    total_q_epochs = max(1, ctx.qat_epochs)
    start_q_ep, start_q_step = 0, 0
    if ctx.ckpt_state is not None and ctx.ckpt_state.get("stage") in ("qat", "done"):
        if ctx.ckpt_state.get("qat_state") is not None:
            model.load_state_dict(ctx.ckpt_state["qat_state"], strict=False)
        if ctx.ckpt_state.get("stage") == "qat":
            start_q_ep = int(ctx.ckpt_state.get("epoch", 0))
            start_q_step = max(0, int(ctx.ckpt_state.get("resume_step", 0)))
        else:
            start_q_ep = total_q_epochs

    q_micro_chunks = 1
    for qep in range(start_q_ep, total_q_epochs):
        qavg, q_micro_chunks, mid_paused = _run_docseg_qat_epoch(
            ctx,
            model,
            q_opt,
            qep=qep,
            total_q_epochs=total_q_epochs,
            skip_q=start_q_step if qep == start_q_ep else 0,
            micro_chunks=q_micro_chunks,
        )
        if mid_paused is not None:
            return model, None, mid_paused
        ctx.ckpt_seq += 1
        pause_why = should_pause_training(ctx.cfg.abort_file, ctx.t_train0, ctx.cfg.max_hours)
        if ctx.ckpt_path is not None and (
            pause_why is not None or (qep + 1) == total_q_epochs or (qep + 1) % 2 == 0
        ):
            save_torch_ckpt(
                ctx.ckpt_path,
                {
                    "config": ctx.cfg_sig,
                    "stage": "qat",
                    "epoch": qep + 1,
                    "ckpt_seq": ctx.ckpt_seq,
                    "qat_state": {k: v.detach().cpu() for k, v in model.state_dict().items()},
                },
            )
        ctx.emit_hb("qat", qep + 1, total_q_epochs, qavg, paused_reason=pause_why)
        print(
            f"[DocSeg-QAT] epoch={qep + 1}/{total_q_epochs} fused_bn={fused_bn} wrapped={wrapped} loss={qavg:.4f}",
            flush=True,
        )
        if pause_why:
            return (
                model,
                None,
                {
                    "model": "MobileNetV4-DocSeg-320",
                    "paused": True,
                    "paused_reason": pause_why,
                    "stage": "qat",
                    "epoch": qep + 1,
                },
            )
    qat_act_ranges = collect_qat_activation_ranges(model)
    strip_qat_fake_quant(model)
    return model, qat_act_ranges, None
