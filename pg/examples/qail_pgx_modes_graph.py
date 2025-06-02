#!/usr/bin/env python3
"""Run or parse the 3-way pgx/qail-rs/qail-zig benchmark and emit CSV + SVG.

Examples:
  python3 qail_pgx_modes_graph.py --rounds 12 --output-dir /tmp/qail-graphs
  python3 qail_pgx_modes_graph.py --input /tmp/qail_3way_round12.txt --output-dir /tmp/qail-graphs
"""

from __future__ import annotations

import argparse
import csv
import math
import re
import statistics
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List


RUNNERS = ("pgx", "qail-rs", "qail-zig")
COLORS = {
    "pgx": "#4c566a",
    "qail-rs": "#c26d00",
    "qail-zig": "#0f8b6d",
}
MODE_KEYS = {
    "Mode 1": "single",
    "Mode 2": "pipeline",
    "Mode 3": "pool10",
}
MODE_TITLES = {
    "single": "Single prepared query",
    "pipeline": "Prepared pipeline",
    "pool10": "Pool10 prepared singles",
}


@dataclass
class RoundSample:
    mode: str
    round_index: int
    runner: str
    qps: int
    order_position: int
    order_label: str


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", type=Path, help="Existing benchmark log to parse")
    parser.add_argument("--rounds", type=int, default=12, help="Rounds to run when --input is not provided")
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=Path("/tmp/qail-pgx-modes-graphs"),
        help="Directory for log/csv/svg output",
    )
    return parser.parse_args()


def run_benchmark(rounds: int, output_dir: Path) -> Path:
    script = Path(__file__).with_name("abba_qail_pgx_modes.sh")
    log_path = output_dir / f"benchmark_rounds_{rounds}.log"
    cmd = ["bash", "-lc", f"ROUNDS={rounds} {script}"]
    completed = subprocess.run(cmd, check=True, capture_output=True, text=True)
    log_path.write_text(completed.stdout)
    return log_path


def parse_log(path: Path) -> List[RoundSample]:
    mode_re = re.compile(r"^(Mode \d):")
    round_re = re.compile(r"^  Round (\d+) \(([^)]+)\)$")
    runner_re = re.compile(r"^\s+(pgx|qail-rs|qail-zig)\s*: +([0-9]+) q/s$")

    current_mode: str | None = None
    current_round = 0
    current_order: Dict[str, int] = {}
    current_order_label = ""
    rows: List[RoundSample] = []

    for raw_line in path.read_text().splitlines():
        line = raw_line.rstrip()
        mode_match = mode_re.match(line)
        if mode_match:
            current_mode = MODE_KEYS[mode_match.group(1)]
            current_round = 0
            current_order = {}
            current_order_label = ""
            continue

        round_match = round_re.match(line)
        if round_match:
            current_round = int(round_match.group(1))
            ordered = [part.strip().replace("qail_rs", "qail-rs").replace("qail_zig", "qail-zig") for part in round_match.group(2).split("->")]
            current_order = {runner: idx + 1 for idx, runner in enumerate(ordered)}
            current_order_label = " -> ".join(ordered)
            continue

        runner_match = runner_re.match(line)
        if runner_match and current_mode and current_round:
            runner = runner_match.group(1)
            rows.append(
                RoundSample(
                    mode=current_mode,
                    round_index=current_round,
                    runner=runner,
                    qps=int(runner_match.group(2)),
                    order_position=current_order[runner],
                    order_label=current_order_label,
                )
            )

    if not rows:
        raise SystemExit(f"no benchmark samples parsed from {path}")
    return rows


def percentile(values: List[int], p: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    rank = math.ceil(p * len(ordered))
    rank = max(1, min(rank, len(ordered)))
    return float(ordered[rank - 1])

