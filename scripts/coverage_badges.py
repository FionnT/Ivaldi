#!/usr/bin/env python3
"""Generate README coverage badges from an lcov report and coverage.py JSON output."""

from __future__ import annotations

import argparse
import json
from pathlib import Path


def rust_coverage_percent(lcov_path: Path) -> float:
    found = 0
    hit = 0
    for line in lcov_path.read_text(encoding="utf-8").splitlines():
        if line.startswith("LF:"):
            found += int(line[3:])
        elif line.startswith("LH:"):
            hit += int(line[3:])
    if found == 0:
        raise ValueError(f"No line coverage records found in {lcov_path}")
    return hit / found * 100


def python_coverage_percent(coverage_json_path: Path) -> float:
    data = json.loads(coverage_json_path.read_text(encoding="utf-8"))
    return float(data["totals"]["percent_covered"])


def badge_color(percent: float) -> str:
    if percent >= 90:
        return "#4c1"
    if percent >= 80:
        return "#97ca00"
    if percent >= 70:
        return "#dfb317"
    if percent >= 60:
        return "#fe7d37"
    return "#e05d44"


def render_badge(label: str, message: str, color: str) -> str:
    label_width = len(label) * 6 + 10
    message_width = len(message) * 6 + 10
    total_width = label_width + message_width
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{total_width}" height="20" role="img" aria-label="{label}: {message}">\n'
        f"  <title>{label}: {message}</title>\n"
        f'  <g shape-rendering="crispEdges">\n'
        f'    <rect width="{label_width}" height="20" fill="#555"/>\n'
        f'    <rect x="{label_width}" width="{message_width}" height="20" fill="{color}"/>\n'
        f"  </g>\n"
        f'  <g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11">\n'
        f'    <text x="{label_width / 2:g}" y="14">{label}</text>\n'
        f'    <text x="{label_width + message_width / 2:g}" y="14">{message}</text>\n'
        f"  </g>\n"
        f"</svg>\n"
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("lcov", type=Path, help="Path to the Rust lcov.info report")
    parser.add_argument("coverage_json", type=Path, help="Path to the Python coverage.py JSON report")
    parser.add_argument("--output-dir", type=Path, default=Path("badges"))
    args = parser.parse_args()

    badges = {
        "python-coverage.svg": ("python coverage", python_coverage_percent(args.coverage_json)),
        "rust-coverage.svg": ("rust coverage", rust_coverage_percent(args.lcov)),
    }

    args.output_dir.mkdir(parents=True, exist_ok=True)
    for filename, (label, percent) in badges.items():
        message = f"{percent:.1f}%"
        svg = render_badge(label, message, badge_color(percent))
        (args.output_dir / filename).write_text(svg, encoding="utf-8")
        print(f"{filename}: {label} {message}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
