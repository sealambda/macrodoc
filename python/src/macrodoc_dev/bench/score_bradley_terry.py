#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Bradley-Terry MLE (Davidson Tie Model) with 1,000-Resample 95% Bootstrap CIs."""

from __future__ import annotations

import argparse
import csv
import json
import math
import random
from collections import defaultdict
from collections.abc import Sequence
from pathlib import Path
from typing import Any


def load_sealed_key(key_path: Path) -> dict[str, dict[str, str]]:
    payload = json.loads(key_path.read_text(encoding="utf-8"))
    by_id: dict[str, dict[str, str]] = {}
    for item in payload.get("items", []):
        by_id[str(item["blind_id"])] = item
    return by_id


def parse_rater_sheets(
    sheet_paths: Sequence[Path], key_map: dict[str, dict[str, str]]
) -> list[dict[str, str]]:
    """Loads rated comparisons and unseals contenders via sealed_key_map.json."""
    comparisons: list[dict[str, str]] = []
    for sp in sheet_paths:
        with sp.open("r", encoding="utf-8", newline="") as f:
            reader = csv.DictReader(f)
            for row in reader:
                choice = (row.get("rater_choice_a_or_b_or_tie") or "").strip().lower()
                if choice not in ("a", "b", "tie", "t"):
                    continue
                bid_a = str(row["blind_id_a"]).strip()
                bid_b = str(row["blind_id_b"]).strip()
                meta_a = key_map.get(bid_a)
                meta_b = key_map.get(bid_b)
                if not meta_a or not meta_b:
                    raise KeyError(f"Unknown blind_id in sheet {sp}: {bid_a} vs {bid_b}")
                cont_a = meta_a.get("contender") or meta_a.get("source_pdf", bid_a)
                cont_b = meta_b.get("contender") or meta_b.get("source_pdf", bid_b)
                cat = (row.get("category") or meta_a.get("category") or "ALL").strip()
                norm_choice = "tie" if choice in ("tie", "t") else choice
                comparisons.append(
                    {
                        "category": cat,
                        "contender_a": cont_a,
                        "contender_b": cont_b,
                        "outcome": norm_choice,
                    }
                )
    return comparisons


def _tally_comparisons(
    comparisons: Sequence[dict[str, str]],
    names: list[str],
    prior_alpha: float,
) -> tuple[list[list[float]], list[list[float]]]:
    k = len(names)
    idx_of = {name: i for i, name in enumerate(names)}
    wins = [[0.0] * k for _ in range(k)]
    ties = [[0.0] * k for _ in range(k)]

    for comp in comparisons:
        ia = idx_of[comp["contender_a"]]
        ib = idx_of[comp["contender_b"]]
        if ia == ib:
            continue
        out = comp["outcome"]
        if out == "a":
            wins[ia][ib] += 1.0
        elif out == "b":
            wins[ib][ia] += 1.0
        elif out == "tie":
            ties[ia][ib] += 1.0
            ties[ib][ia] += 1.0

    # Small symmetric Jeffreys-like prior prevents divergence on 100% win graphs
    if prior_alpha > 0.0:
        for i in range(k):
            for j in range(i + 1, k):
                wins[i][j] += prior_alpha
                wins[j][i] += prior_alpha
    return wins, ties


def _mm_update_pi(
    pi: list[float],
    nu: float,
    wins: list[list[float]],
    ties: list[list[float]],
) -> list[float]:
    k = len(pi)
    updated = pi[:]
    for i in range(k):
        s_i = 0.0
        denom = 0.0
        for j in range(k):
            if i == j:
                continue
            n_ij = wins[i][j] + wins[j][i] + ties[i][j]
            if n_ij <= 0.0:
                continue
            s_i += wins[i][j] + 0.5 * ties[i][j]
            root = math.sqrt(updated[i] * updated[j])
            d_ij = updated[i] + updated[j] + nu * root
            denom += n_ij * (1.0 + 0.5 * nu * math.sqrt(updated[j] / updated[i])) / d_ij
        if denom > 0.0 and s_i > 0.0:
            updated[i] = s_i / denom

    log_mean = sum(math.log(max(1e-12, p)) for p in updated) / k
    scale = math.exp(-log_mean)
    return [p * scale for p in updated]


def _mm_update_nu(
    pi: list[float],
    nu: float,
    wins: list[list[float]],
    ties: list[list[float]],
    total_ties: float,
) -> float:
    k = len(pi)
    nu_denom = 0.0
    for i in range(k):
        for j in range(i + 1, k):
            n_ij = wins[i][j] + wins[j][i] + ties[i][j]
            if n_ij <= 0.0:
                continue
            root = math.sqrt(pi[i] * pi[j])
            nu_denom += n_ij * root / (pi[i] + pi[j] + nu * root)
    return total_ties / nu_denom if nu_denom > 0.0 else nu


def fit_davidson_bradley_terry(
    comparisons: Sequence[dict[str, str]],
    contenders: Sequence[str] | None = None,
    prior_alpha: float = 0.05,
    max_iter: int = 400,
    tol: float = 1e-8,
) -> dict[str, Any]:
    """Fits Davidson (1970) Bradley-Terry MLE with ties via Minorization-Maximization."""
    if contenders is None:
        names = sorted(
            {c["contender_a"] for c in comparisons} | {c["contender_b"] for c in comparisons}
        )
    else:
        names = list(contenders)

    k = len(names)
    if k < 2:
        raise ValueError("Need at least 2 contenders for Bradley-Terry estimation")

    wins, ties = _tally_comparisons(comparisons, names, prior_alpha)
    pi = [1.0] * k
    total_ties = sum(ties[i][j] for i in range(k) for j in range(i + 1, k))
    nu = 0.5 if total_ties > 0.0 else 0.0

    for _ in range(max_iter):
        prev_pi = pi
        prev_nu = nu
        pi = _mm_update_pi(pi, nu, wins, ties)
        if total_ties > 0.0:
            nu = _mm_update_nu(pi, nu, wins, ties, total_ties)
        delta = max(abs(math.log(pi[i]) - math.log(prev_pi[i])) for i in range(k))
        if max(delta, abs(nu - prev_nu)) < tol:
            break

    log_strengths = {names[i]: math.log(pi[i]) for i in range(k)}
    elo = {names[i]: 1500.0 + 400.0 * math.log10(pi[i]) for i in range(k)}
    return {
        "contenders": names,
        "pi": {names[i]: pi[i] for i in range(k)},
        "log_strength": log_strengths,
        "elo": elo,
        "tie_nu": nu,
    }


def bootstrap_bradley_terry(
    comparisons: Sequence[dict[str, str]],
    contenders: Sequence[str] | None = None,
    n_bootstrap: int = 1000,
    seed: int = 20261213,
) -> dict[str, Any]:
    """Fits Davidson Bradley-Terry MLE + 95% bootstrap confidence intervals."""
    point = fit_davidson_bradley_terry(comparisons, contenders=contenders)
    names = point["contenders"]

    if not comparisons:
        raise ValueError("Cannot bootstrap empty comparison list")

    rng = random.Random(seed)  # noqa: S311  # deterministic non-crypto bootstrap
    n = len(comparisons)
    boot_log: dict[str, list[float]] = {name: [] for name in names}
    boot_elo: dict[str, list[float]] = {name: [] for name in names}

    for _ in range(n_bootstrap):
        sample = [comparisons[rng.randrange(n)] for _ in range(n)]
        fit = fit_davidson_bradley_terry(sample, contenders=names)
        for name in names:
            boot_log[name].append(fit["log_strength"][name])
            boot_elo[name].append(fit["elo"][name])

    def _ci95(vals: list[float]) -> tuple[float, float]:
        s = sorted(vals)
        lo_idx = max(0, math.floor(0.025 * (len(s) - 1)))
        hi_idx = min(len(s) - 1, math.ceil(0.975 * (len(s) - 1)))
        return s[lo_idx], s[hi_idx]

    ranked = sorted(names, key=lambda nm: point["log_strength"][nm], reverse=True)
    ratings: dict[str, Any] = {}
    for rank_idx, name in enumerate(ranked, start=1):
        log_lo, log_hi = _ci95(boot_log[name])
        elo_lo, elo_hi = _ci95(boot_elo[name])
        wins_cnt = sum(
            1
            for c in comparisons
            if (c["contender_a"] == name and c["outcome"] == "a")
            or (c["contender_b"] == name and c["outcome"] == "b")
        )
        ties_cnt = sum(
            1
            for c in comparisons
            if c["outcome"] == "tie" and (c["contender_a"] == name or c["contender_b"] == name)
        )
        total_cnt = sum(
            1 for c in comparisons if c["contender_a"] == name or c["contender_b"] == name
        )
        ratings[name] = {
            "rank": rank_idx,
            "pi": round(point["pi"][name], 6),
            "log_strength": round(point["log_strength"][name], 4),
            "log_strength_ci95": [round(log_lo, 4), round(log_hi, 4)],
            "elo": round(point["elo"][name], 1),
            "elo_ci95": [round(elo_lo, 1), round(elo_hi, 1)],
            "wins": wins_cnt,
            "ties": ties_cnt,
            "comparisons": total_cnt,
        }

    return {
        "n_comparisons": len(comparisons),
        "n_bootstrap": n_bootstrap,
        "tie_nu": round(point["tie_nu"], 4),
        "ranking": ranked,
        "ratings": ratings,
    }


def score_bradley_terry_report(
    sheet_paths: Sequence[Path],
    key_path: Path,
    n_bootstrap: int = 1000,
    seed: int = 20261213,
) -> dict[str, Any]:
    key_map = load_sealed_key(key_path)
    comparisons = parse_rater_sheets(sheet_paths, key_map)
    if not comparisons:
        raise ValueError("No completed rater choices ('a', 'b', or 'tie') found in sheet(s)")

    all_contenders = sorted(
        {c["contender_a"] for c in comparisons} | {c["contender_b"] for c in comparisons}
    )
    overall = bootstrap_bradley_terry(
        comparisons, contenders=all_contenders, n_bootstrap=n_bootstrap, seed=seed
    )

    by_cat: dict[str, list[dict[str, str]]] = defaultdict(list)
    for comp in comparisons:
        by_cat[comp["category"]].append(comp)

    per_category: dict[str, Any] = {}
    for cat in sorted(by_cat):
        per_category[cat] = bootstrap_bradley_terry(
            by_cat[cat], contenders=all_contenders, n_bootstrap=n_bootstrap, seed=seed
        )

    return {
        "overall": overall,
        "per_category": per_category,
    }


def render_bt_markdown(report: dict[str, Any]) -> str:
    ov = report["overall"]
    lines = [
        "# Bradley-Terry Double-Blind Panel Ranking (Davidson Tie Model)",
        "",
        f"- **Comparisons Scored:** `{ov['n_comparisons']}`",
        f"- **Bootstrap Resamples:** `{ov['n_bootstrap']}` (`95%` CI)",
        f"- **Estimated Tie Parameter (`nu`):** `{ov['tie_nu']:.4f}`",
        "",
        "## Overall Ranking",
        "",
        "| Rank | Contender | Elo (95% CI) | Log-Strength (95% CI) | Wins / Ties / Total |",
        "| ---: | :--- | ---: | ---: | ---: |",
    ]
    for name in ov["ranking"]:
        r = ov["ratings"][name]
        lines.append(
            f"| {r['rank']} | `{name}` | {r['elo']:.1f} ({r['elo_ci95'][0]:.1f}..{r['elo_ci95'][1]:.1f}) | "
            f"{r['log_strength']:.3f} ({r['log_strength_ci95'][0]:.3f}..{r['log_strength_ci95'][1]:.3f}) | "
            f"{r['wins']} / {r['ties']} / {r['comparisons']} |"
        )
    lines.append("")
    lines.append("## Per-Category Leaders (`C1`-`C8`)")
    lines.append("")
    for cat, cr in report["per_category"].items():
        top = cr["ranking"][0]
        top_r = cr["ratings"][top]
        lines.append(
            f"- **`{cat}`** (`{cr['n_comparisons']}` pairs): `#1 {top}` (Elo `{top_r['elo']:.1f}`, 95% CI `{top_r['elo_ci95'][0]:.1f}..{top_r['elo_ci95'][1]:.1f}`)"
        )
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Score double-blind Bradley-Terry CSV sheets")
    parser.add_argument(
        "--sheet", type=Path, action="append", required=True, help="Rated CSV sheet (repeatable)"
    )
    parser.add_argument("--key", type=Path, required=True, help="sealed_key_map.json")
    parser.add_argument("--bootstrap", type=int, default=1000)
    parser.add_argument("--seed", type=int, default=20261213)
    parser.add_argument("--out-json", type=Path, default=None)
    parser.add_argument("--out-md", type=Path, default=None)
    args = parser.parse_args()

    report = score_bradley_terry_report(
        args.sheet, args.key, n_bootstrap=args.bootstrap, seed=args.seed
    )
    if args.out_json:
        args.out_json.parent.mkdir(parents=True, exist_ok=True)
        args.out_json.write_text(json.dumps(report, indent=2), encoding="utf-8")
    if args.out_md:
        args.out_md.parent.mkdir(parents=True, exist_ok=True)
        args.out_md.write_text(render_bt_markdown(report), encoding="utf-8")

    ov = report["overall"]
    print(
        f"Bradley-Terry MLE ranking ({ov['n_comparisons']} pairs, {ov['n_bootstrap']} bootstrap): {ov['ranking']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
