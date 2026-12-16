# SPDX-License-Identifier: MPL-2.0
"""Model hydration helpers: PP-OCRv5 dictionary verification and PNG-to-PPM fixture conversion."""

from __future__ import annotations

import argparse
from collections.abc import Sequence
from pathlib import Path

import onnx
import yaml
from PIL import Image


def extract_ppocrv5_keys(dl_dir: Path) -> Path:
    """Verify `ppocrv5_rec_inference.yml` against ONNX output classes and write `ppocrv5_keys.txt`."""
    cfg = yaml.safe_load((dl_dir / "ppocrv5_rec_inference.yml").read_text(encoding="utf-8"))
    post = cfg.get("PostProcess", {}) if isinstance(cfg, dict) else {}
    char_dict = list(post.get("character_dict", []))
    use_space = bool(post.get("use_space_char", True))

    rec_model = onnx.load(str(dl_dir / "ppocrv5_mobile_rec.onnx"), load_external_data=False)
    rec_out = rec_model.graph.output[0].type.tensor_type.shape.dim
    classes = int(rec_out[-1].dim_value)
    print(
        f"PP-OCRv5_rec: output_classes={classes}, yaml_dict_len={len(char_dict)}, "
        f"use_space={use_space}"
    )

    if len(char_dict) == classes - 2 and use_space:
        char_dict.append(" ")
    elif len(char_dict) != classes - 1:
        raise ValueError(
            f"PP-OCRv5 dictionary length {len(char_dict)} incompatible with ONNX classes={classes}"
        )

    keys_path = dl_dir / "ppocrv5_keys.txt"
    keys_path.write_text("".join(f"{ch}\n" for ch in char_dict), encoding="utf-8")
    print(f"Wrote {len(char_dict)} keys (+ blank -> {classes}) to {keys_path}")

    for name in ("ppocrv5_mobile_det.onnx", "pp_doclayout_s.onnx"):
        model = onnx.load(str(dl_dir / name), load_external_data=False)
        ins = [
            (x.name, [d.dim_value or d.dim_param for d in x.type.tensor_type.shape.dim])
            for x in model.graph.input
        ]
        outs = [
            (x.name, [d.dim_value or d.dim_param for d in x.type.tensor_type.shape.dim])
            for x in model.graph.output
        ]
        print(f"ONNX {name}: inputs={ins} outputs={outs}")
    return keys_path


def convert_png_to_ppm(
    src_png: Path, dst_ppm: Path, *, width: int = 2048, height: int = 2560
) -> None:
    """Convert an RGB PNG receipt fixture to exact binary P6 PPM dimensions."""
    img = Image.open(src_png).convert("RGB")
    if img.size != (width, height):
        img = img.resize((width, height), Image.Resampling.LANCZOS)
    w, h = img.size
    with dst_ppm.open("wb") as handle:
        handle.write(f"P6\n{w} {h}\n255\n".encode("ascii"))
        handle.write(img.tobytes())
    print(f"Rendered Typst receipt fixture: {w}x{h} -> {dst_ppm}")


def main_ppocr_keys(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Extract and verify PP-OCRv5 keys from YAML/ONNX.")
    parser.add_argument("dl_dir", type=Path, help="Downloaded model directory")
    args = parser.parse_args(list(argv) if argv is not None else None)
    try:
        extract_ppocrv5_keys(args.dl_dir)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"FAIL: {exc}") from exc
    return 0


def main_png_to_ppm(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Convert a rendered PNG fixture to P6 PPM.")
    parser.add_argument("src_png", type=Path)
    parser.add_argument("dst_ppm", type=Path)
    parser.add_argument("--width", type=int, default=2048)
    parser.add_argument("--height", type=int, default=2560)
    args = parser.parse_args(list(argv) if argv is not None else None)
    convert_png_to_ppm(args.src_png, args.dst_ppm, width=args.width, height=args.height)
    return 0
