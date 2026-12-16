# SPDX-License-Identifier: MPL-2.0
"""ONNX FP32 export, static QDQ INT8 quantization, FP16 IO32 conversion, ORT benchmarking,
and smoke/production model gate evaluation."""

from __future__ import annotations

import inspect
import logging
import os
import time
import warnings
from collections import deque
from pathlib import Path
from typing import TYPE_CHECKING, Any

import numpy as np

if TYPE_CHECKING:
    import onnx
    import torch
    from onnxruntime.quantization import CalibrationDataReader
    from torch import nn

try:
    import torch as _torch
except ImportError:
    _torch = None

try:
    import onnx as _onnx
    from onnx import (
        TensorProto as _TensorProto,
        helper as _onnx_helper,
        numpy_helper as _onnx_numpy_helper,
    )
except ImportError:
    _onnx = None
    _TensorProto = None
    _onnx_helper = None
    _onnx_numpy_helper = None

try:
    import onnxruntime as _ort
except ImportError:
    _ort = None

try:
    from onnxruntime.quantization import (
        QuantFormat as _QuantFormat,
        QuantType as _QuantType,
        quantize_static as _quantize_static,
    )
    from onnxruntime.quantization.shape_inference import quant_pre_process as _quant_pre_process
except ImportError:
    _QuantFormat = None
    _QuantType = None
    _quantize_static = None
    _quant_pre_process = None


def _require_torch():
    if _torch is None:
        raise RuntimeError("PyTorch is required for ONNX export; run via .direnv/ml-venv")
    return _torch


def _require_onnx():
    if _onnx is None or _TensorProto is None or _onnx_helper is None or _onnx_numpy_helper is None:
        raise RuntimeError("onnx is required for ONNX graph processing")
    return _onnx, _TensorProto, _onnx_helper, _onnx_numpy_helper


def _require_ort():
    if _ort is None:
        raise RuntimeError("onnxruntime is required for ORT benchmarking; run via .direnv/ml-venv")
    return _ort


def _require_ort_quant():
    if (
        _QuantFormat is None
        or _QuantType is None
        or _quantize_static is None
        or _quant_pre_process is None
    ):
        raise RuntimeError(
            "onnxruntime.quantization is required for QDQ quantization; run via .direnv/ml-venv"
        )
    return _QuantFormat, _QuantType, _quantize_static, _quant_pre_process


def export_torch_to_onnx_fp32(
    model: nn.Module,
    dummy_input: torch.Tensor,
    fp32_path: Path,
    *,
    input_names: list[str],
    output_names: list[str],
    opset_version: int = 19,
) -> Path:
    """Export PyTorch model to a single-file FP32 ONNX graph using PyTorch 2.9+ dynamo API."""
    onnx_mod, _, _, _ = _require_onnx()
    torch = _require_torch()

    fp32_path = Path(fp32_path)
    fp32_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = fp32_path.with_name(f".{fp32_path.name}.tmp.{os.getpid()}")

    model_cpu = model.cpu().eval()
    sig = inspect.signature(torch.onnx.export)
    export_kwargs: dict[str, Any] = {
        "input_names": list(input_names),
        "output_names": list(output_names),
        "opset_version": int(opset_version),
    }
    if "dynamo" in sig.parameters:
        export_kwargs["dynamo"] = True
    if "external_data" in sig.parameters:
        export_kwargs["external_data"] = False
    if "verify" in sig.parameters:
        export_kwargs["verify"] = False

    reg_logger = logging.getLogger("torch.onnx._internal.exporter._registration")
    prev_level = reg_logger.level
    reg_logger.setLevel(logging.ERROR)
    try:
        with warnings.catch_warnings():
            warnings.filterwarnings("ignore", message=".*torchvision is not installed.*")
            torch.onnx.export(model_cpu, (dummy_input,), str(tmp_path), **export_kwargs)
        onnx_mod.checker.check_model(str(tmp_path))
        os.replace(tmp_path, fp32_path)
    finally:
        reg_logger.setLevel(prev_level)
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
    return fp32_path


def pre_process_onnx(fp32_path: Path, preproc_path: Path) -> Path:
    """Run ORT quant_pre_process (shape inference + BN folding + optimization) atomically."""
    onnx_mod, _, _, _ = _require_onnx()
    _, _, _, quant_pre_process = _require_ort_quant()

    fp32_path = Path(fp32_path)
    preproc_path = Path(preproc_path)
    preproc_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = preproc_path.with_name(f".{preproc_path.name}.tmp.{os.getpid()}")
    try:
        quant_pre_process(str(fp32_path), str(tmp_path), skip_symbolic_shape=False)
        onnx_mod.checker.check_model(str(tmp_path))
        os.replace(tmp_path, preproc_path)
    finally:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
    return preproc_path


def _find_output_head_conv_nodes(onnx_path: Path) -> list[str]:
    """Return sorted unique names of the final Conv producer nodes feeding each graph output."""
    onnx_mod, _, _, _ = _require_onnx()
    model = onnx_mod.load(str(onnx_path), load_external_data=False)
    producer_by_output = {out: node for node in model.graph.node for out in node.output if out}
    conv_nodes: set[str] = set()
    for out_info in model.graph.output:
        q: deque[tuple[str, int]] = deque([(out_info.name, 0)])
        visited: set[str] = set()
        while q:
            tensor_name, depth = q.popleft()
            if not tensor_name or tensor_name in visited or depth > 12:
                continue
            visited.add(tensor_name)
            node = producer_by_output.get(tensor_name)
            if node is None:
                continue
            if node.op_type == "Conv":
                if node.name:
                    conv_nodes.add(node.name)
                continue
            q.extend((inp, depth + 1) for inp in node.input if inp)
    return sorted(conv_nodes)


def _find_stem_conv_nodes(
    model: onnx.ModelProto,
    consumers_by_input: dict[str, list[onnx.NodeProto]],
) -> set[str]:
    found: set[str] = set()
    for inp_info in model.graph.input:
        q_in: deque[tuple[str, int]] = deque([(inp_info.name, 0)])
        seen_in: set[str] = set()
        while q_in:
            tname, depth = q_in.popleft()
            if not tname or tname in seen_in or depth > 5:
                continue
            seen_in.add(tname)
            for cnode in consumers_by_input.get(tname, ()):
                if cnode.op_type == "Conv":
                    if cnode.name:
                        found.add(cnode.name)
                    continue
                if cnode.op_type in ("Cast", "Div", "Mul", "Transpose", "Reshape", "Identity"):
                    q_in.extend((out_t, depth + 1) for out_t in cnode.output if out_t)
    return found


def _find_softmax_producer_convs(
    model: onnx.ModelProto,
    producer_by_output: dict[str, onnx.NodeProto],
) -> set[str]:
    found: set[str] = set()
    for node in model.graph.node:
        if node.op_type != "Softmax":
            continue
        q_sm: deque[tuple[str, int]] = deque([(inp, 0) for inp in node.input if inp])
        seen_sm: set[str] = set()
        while q_sm:
            tname, depth = q_sm.popleft()
            if not tname or tname in seen_sm or depth > 4:
                continue
            seen_sm.add(tname)
            pnode = producer_by_output.get(tname)
            if pnode is None:
                continue
            if pnode.op_type == "Conv":
                if pnode.name:
                    found.add(pnode.name)
                continue
            q_sm.extend((pin, depth + 1) for pin in pnode.input if pin)
    return found


def _find_sensitive_quant_exclude_nodes(onnx_path: Path) -> list[str]:
    """Keep coordinate-critical Conv layers in FP32 while quantizing backbone Conv layers to INT8."""
    onnx_mod, _, _, _ = _require_onnx()
    model = onnx_mod.load(str(onnx_path), load_external_data=False)
    producer_by_output = {out: node for node in model.graph.node for out in node.output if out}
    consumers_by_input: dict[str, list[onnx.NodeProto]] = {}
    for node in model.graph.node:
        for inp in node.input:
            if inp:
                consumers_by_input.setdefault(inp, []).append(node)

    excluded: set[str] = set(_find_output_head_conv_nodes(onnx_path))
    excluded.update(_find_stem_conv_nodes(model, consumers_by_input))
    excluded.update(_find_softmax_producer_convs(model, producer_by_output))
    return sorted(excluded)


def _build_qat_tensor_overrides(
    preproc_onnx: Path,
    exclude_nodes: list[str],
    qat_act_abs_max: dict[str, float],
) -> dict[str, list[dict[str, Any]]]:
    """Map QAT `act_abs_max` bounds (keyed by `<module>.weight`) to ORT `TensorQuantOverrides`."""
    onnx_mod, _, _, _ = _require_onnx()
    _, quant_type, _, _ = _require_ort_quant()

    if not qat_act_abs_max:
        return {}
    model = onnx_mod.load(str(preproc_onnx))
    exclude_set = set(exclude_nodes)
    init_names = {init.name for init in model.graph.initializer}
    act_max_by_tensor: dict[str, float] = {}
    for node in model.graph.node:
        if node.op_type != "Conv" or node.name in exclude_set or len(node.input) < 2:
            continue
        act_name, weight_name = node.input[0], node.input[1]
        if not act_name or act_name in init_names:
            continue
        abs_max = qat_act_abs_max.get(weight_name)
        if abs_max is None:
            for k, v in qat_act_abs_max.items():
                if weight_name.endswith(f".{k}") or weight_name.endswith(f"/{k}"):
                    abs_max = v
                    break
        if abs_max is not None and abs_max > 0.0:
            prev = act_max_by_tensor.get(act_name, 0.0)
            act_max_by_tensor[act_name] = max(prev, float(abs_max))
    overrides: dict[str, list[dict[str, Any]]] = {}
    for tensor_name, abs_max in act_max_by_tensor.items():
        scale = float(max(abs_max, 1e-5) / 127.0)
        overrides[tensor_name] = [
            {
                "quant_type": quant_type.QInt8,
                "scale": np.array(scale, dtype=np.float32),
                "zero_point": np.array(0, dtype=np.int8),
            }
        ]
    return overrides


def quantize_onnx_static_qdq(
    fp32_path: Path,
    calib_reader: CalibrationDataReader,
    out_onnx: Path,
    *,
    per_channel: bool = True,
    qat_act_abs_max: dict[str, float] | None = None,
) -> Path:
    """Run ORT quant_pre_process + selective per-channel static INT8 QDQ quantization atomically."""
    onnx_mod, _, _, _ = _require_onnx()
    quant_format, quant_type, quantize_static, _ = _require_ort_quant()

    fp32_path = Path(fp32_path)
    out_onnx = Path(out_onnx)
    out_onnx.parent.mkdir(parents=True, exist_ok=True)
    preproc_tmp = out_onnx.with_name(f".{out_onnx.stem}.preproc.tmp.{os.getpid()}.onnx")
    qdq_tmp = out_onnx.with_name(f".{out_onnx.name}.tmp.{os.getpid()}")
    try:
        pre_process_onnx(fp32_path, preproc_tmp)
        exclude_nodes = _find_sensitive_quant_exclude_nodes(preproc_tmp)
        extra_options: dict[str, Any] = {
            "ActivationSymmetric": True,
            "WeightSymmetric": True,
            "CalibTensorRangeSymmetric": True,
        }
        if qat_act_abs_max:
            overrides = _build_qat_tensor_overrides(preproc_tmp, exclude_nodes, qat_act_abs_max)
            if overrides:
                extra_options["TensorQuantOverrides"] = overrides
        quantize_static(
            model_input=str(preproc_tmp),
            model_output=str(qdq_tmp),
            calibration_data_reader=calib_reader,
            quant_format=quant_format.QDQ,
            activation_type=quant_type.QInt8,
            weight_type=quant_type.QInt8,
            per_channel=bool(per_channel),
            op_types_to_quantize=["Conv"],
            nodes_to_exclude=exclude_nodes,
            extra_options=extra_options,
        )
        onnx_mod.checker.check_model(str(qdq_tmp))
        with qdq_tmp.open("rb") as f:
            os.fsync(f.fileno())
        os.replace(qdq_tmp, out_onnx)
    finally:
        preproc_tmp.unlink(missing_ok=True)
        qdq_tmp.unlink(missing_ok=True)
    return out_onnx


def _collect_resize_float_inputs(graph: onnx.GraphProto) -> set[str]:
    resize_float_inputs = {
        inp for n in graph.node if n.op_type == "Resize" for inp in n.input[1:] if inp
    }
    changed = True
    while changed:
        changed = False
        for n in graph.node:
            if n.op_type in ("Identity", "Cast") and any(
                o in resize_float_inputs for o in n.output
            ):
                for inp in n.input:
                    if inp and inp not in resize_float_inputs:
                        resize_float_inputs.add(inp)
                        changed = True
    return resize_float_inputs


def _cast_graph_body_to_fp16(graph: onnx.GraphProto, resize_float_inputs: set[str]) -> None:
    _, tensor_proto, _, numpy_helper = _require_onnx()
    new_inits = [
        numpy_helper.from_array(numpy_helper.to_array(init).astype(np.float16), name=init.name)
        if init.data_type == tensor_proto.FLOAT and init.name not in resize_float_inputs
        else init
        for init in graph.initializer
    ]
    del graph.initializer[:]
    graph.initializer.extend(new_inits)

    for node in graph.node:
        if any(out in resize_float_inputs for out in node.output):
            continue
        if node.op_type == "Constant":
            for attr in node.attribute:
                if attr.name == "value" and attr.t.data_type == tensor_proto.FLOAT:
                    arr = numpy_helper.to_array(attr.t).astype(np.float16)
                    attr.t.CopyFrom(numpy_helper.from_array(arr))
        elif node.op_type == "Cast":
            for attr in node.attribute:
                if attr.name == "to" and attr.i == tensor_proto.FLOAT:
                    attr.i = tensor_proto.FLOAT16


def _wrap_graph_io_casts_fp16(graph: onnx.GraphProto) -> None:
    _, tensor_proto, helper, _ = _require_onnx()
    in_casts = []
    for inp in graph.input:
        if inp.type.tensor_type.elem_type != tensor_proto.FLOAT:
            continue
        orig = inp.name
        fp16_name = f"{orig}_fp16"
        for node in graph.node:
            for idx, n_in in enumerate(node.input):
                if n_in == orig:
                    node.input[idx] = fp16_name
        in_casts.append(helper.make_node("Cast", [orig], [fp16_name], to=tensor_proto.FLOAT16))

    out_casts = []
    for out in graph.output:
        if out.type.tensor_type.elem_type != tensor_proto.FLOAT:
            continue
        orig = out.name
        fp16_name = f"{orig}_fp16"
        for node in graph.node:
            for idx, n_out in enumerate(node.output):
                if n_out == orig:
                    node.output[idx] = fp16_name
        out_casts.append(helper.make_node("Cast", [fp16_name], [orig], to=tensor_proto.FLOAT))

    del graph.value_info[:]
    new_nodes = in_casts + list(graph.node) + out_casts
    del graph.node[:]
    graph.node.extend(new_nodes)


def convert_fp32_to_fp16_io32(
    fp32_path: Path, out_fp16: Path, *, skip_preprocess: bool = False
) -> Path:
    """Convert BN-folded FP32 ONNX graph to FP16 while preserving original graph I/O dtypes
    (float32 or uint8 inputs, float32 outputs) for seamless `ort_runtime.rs` compatibility."""
    onnx_mod, _, _, _ = _require_onnx()

    out_fp16 = Path(out_fp16)
    out_fp16.parent.mkdir(parents=True, exist_ok=True)
    prep_tmp = out_fp16.with_name(f".{out_fp16.stem}.fp16prep.tmp.{os.getpid()}.onnx")
    out_tmp = out_fp16.with_name(f".{out_fp16.name}.tmp.{os.getpid()}")
    try:
        if skip_preprocess:
            model = onnx_mod.load(str(fp32_path))
        else:
            pre_process_onnx(fp32_path, prep_tmp)
            model = onnx_mod.load(str(prep_tmp))
        graph = model.graph
        resize_float_inputs = _collect_resize_float_inputs(graph)
        _cast_graph_body_to_fp16(graph, resize_float_inputs)
        _wrap_graph_io_casts_fp16(graph)

        onnx_mod.checker.check_model(model)
        onnx_mod.save(model, str(out_tmp))
        with out_tmp.open("rb") as f:
            os.fsync(f.fileno())
        os.replace(out_tmp, out_fp16)
    finally:
        prep_tmp.unlink(missing_ok=True)
        out_tmp.unlink(missing_ok=True)
    return out_fp16


def benchmark_ort_providers(
    onnx_path: Path,
    feed_samples: list[dict[str, np.ndarray]],
    *,
    warmup: int = 5,
    runs: int = 20,
    intra_threads: int = 4,
    include_coreml: bool = True,
) -> dict[str, dict[str, Any]]:
    """Benchmark an ONNX model on ORT CPU (and CoreMLExecutionProvider when available on macOS)."""
    ort_mod = _require_ort()

    available = list(ort_mod.get_available_providers())
    targets: list[tuple[str, list[str]]] = [("cpu", ["CPUExecutionProvider"])]
    if include_coreml and "CoreMLExecutionProvider" in available:
        targets.append(("coreml", ["CoreMLExecutionProvider", "CPUExecutionProvider"]))

    ort_state = ort_mod.capi.onnxruntime_pybind11_state
    ort_errors = (
        RuntimeError,
        OSError,
        ValueError,
        ort_state.Fail,
        ort_state.EPFail,
        ort_state.InvalidArgument,
        ort_state.InvalidGraph,
        ort_state.NotImplemented,
        ort_state.RuntimeException,
    )
    results: dict[str, dict[str, Any]] = {}
    for key, providers in targets:
        try:
            opts = ort_mod.SessionOptions()
            opts.graph_optimization_level = ort_mod.GraphOptimizationLevel.ORT_ENABLE_ALL
            opts.intra_op_num_threads = int(intra_threads)
            sess = ort_mod.InferenceSession(str(onnx_path), sess_options=opts, providers=providers)
            for _ in range(max(1, int(warmup))):
                sess.run(None, feed_samples[0])
            lats: list[float] = []
            for i in range(max(1, int(runs))):
                inp = feed_samples[i % len(feed_samples)]
                t0 = time.perf_counter()
                sess.run(None, inp)
                lats.append((time.perf_counter() - t0) * 1000.0)
            results[key] = {
                "available": True,
                "active_providers": list(sess.get_providers()),
                "mean_ms": round(float(np.mean(lats)), 3),
                "p50_ms": round(float(np.percentile(lats, 50)), 3),
                "p95_ms": round(float(np.percentile(lats, 95)), 3),
            }
        except ort_errors as exc:
            results[key] = {
                "available": False,
                "error": str(exc)[:240],
            }
    return results


def evaluate_model_gates(
    model_kind: str,
    report: dict[str, Any],
    *,
    smoke: bool,
    cloud_gates: bool,
    enforce_latency_gate: bool,
) -> tuple[bool, list[str]]:
    """Evaluate smoke vs production gates explicitly without weakening production targets."""
    failures: list[str] = []
    if not report.get("finite_outputs", True):
        failures.append("non-finite ONNX outputs")
    if not report.get("contract_ok", True):
        failures.append("ONNX tensor contract mismatch")
    if not report.get("size_ok", False):
        failures.append(f"size_bytes={report.get('size_bytes')} exceeds budget")
    if model_kind == "uvdoc" and not report.get("mesh_ok", False):
        failures.append(
            f"ARAP mesh gate failed (min_det_j={report.get('rust_arap_report', {}).get('min_det_j')})"
        )
    if enforce_latency_gate and not report.get("latency_ok", False):
        failures.append(f"ORT Level3 mean_ms={report.get('ort_level3_mean_ms')} exceeded budget")
    if (not smoke or cloud_gates) and not report.get("accuracy_ok", False):
        failures.append("convergence accuracy gates failed")
    return len(failures) == 0, failures
