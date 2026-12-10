#!/usr/bin/env python3
"""Minimal zero-dependency SOP trail logger & half-life scorer (stdlib only)."""

from __future__ import annotations

import argparse
from datetime import date, datetime
import json
import math
import os
from pathlib import Path
import sys

DEFAULT_TRAIL_FILE = Path(".sop/trail.log")

SYMBOL_CONFIG: dict[str, tuple[float, float | None]] = {
    "+": (1.0, 30.0),
    "-": (-0.6, 45.0),
    "x": (-2.5, 90.0),
    "~": (0.0, 14.0),
    "!": (0.0, 7.0),
}


def parse_iso_date(value: str) -> date:
    return datetime.strptime(value, "%Y-%m-%d").date()


def append_trail(
    trail_path: Path,
    route: str,
    symbol: str,
    note: str = "",
    cooldown_days: int = 0,
    condition: str = "",
    entry_date: date | None = None,
) -> dict[str, object]:
    if symbol not in SYMBOL_CONFIG:
        raise ValueError(f"Unsupported symbol '{symbol}'")

    trail_path.parent.mkdir(parents=True, exist_ok=True)
    record: dict[str, object] = {
        "date": (entry_date or date.today()).isoformat(),
        "route": route.strip(),
        "symbol": symbol,
    }
    if cooldown_days > 0:
        record["cooldown_days"] = cooldown_days
    if condition.strip():
        record["condition"] = condition.strip()
    if note.strip():
        record["note"] = note.strip()

    line = json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n"
    with trail_path.open("a", encoding="utf-8") as fh:
        fh.write(line)
        fh.flush()
        os.fsync(fh.fileno())
    return record


def score_trails(
    trail_path: Path,
    as_of: date,
    grass_threshold: float = 0.15,
) -> list[dict[str, object]]:
    if not trail_path.exists():
        return []

    routes: dict[str, dict[str, object]] = {}

    for raw_line in trail_path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line:
            continue
        item = json.loads(line)
        route = str(item["route"])
        sym = str(item["symbol"])
        rec_date = parse_iso_date(str(item["date"]))
        age_days = max(0, (as_of - rec_date).days)

        state = routes.setdefault(
            route,
            {
                "route": route,
                "score": 0.0,
                "red_shield": False,
                "stale_red_shield": False,
                "active_cooldown_days_left": 0,
                "conditions": [],
                "counts": {k: 0 for k in SYMBOL_CONFIG},
                "last_seen": rec_date.isoformat(),
            },
        )

        if rec_date.isoformat() >= str(state["last_seen"]):
            state["last_seen"] = rec_date.isoformat()

        counts: dict[str, int] = state["counts"]  # type: ignore[assignment]
        if sym in counts:
            counts[sym] += 1

        base_points, half_life = SYMBOL_CONFIG[sym]
        decay = 1.0
        if half_life and half_life > 0:
            decay = math.pow(0.5, age_days / half_life)

        if sym == "x":
            state["red_shield"] = True
            if age_days >= 150:
                state["stale_red_shield"] = True
            state["score"] = float(state["score"]) + base_points * decay
        elif sym == "~":
            cd_days = int(item.get("cooldown_days", 7))
            remaining = max(0, cd_days - age_days)
            if remaining > int(state["active_cooldown_days_left"]):
                state["active_cooldown_days_left"] = remaining
            cond = str(item.get("condition", "")).strip()
            if cond and cond not in state["conditions"]:  # type: ignore[operator]
                state["conditions"].append(cond)  # type: ignore[attr-defined]
        elif sym == "!":
            pass
        else:
            state["score"] = float(state["score"]) + base_points * decay

    results: list[dict[str, object]] = []
    for state in routes.values():
        score_val = round(float(state["score"]), 4)
        red_shield = bool(state["red_shield"])
        stale_shield = bool(state["stale_red_shield"])
        cd_left = int(state["active_cooldown_days_left"])

        if red_shield and stale_shield:
            status = "STALE_RED_SHIELD"
        elif red_shield:
            status = "RED_SHIELD"
        elif cd_left > 0:
            status = f"COOLDOWN({cd_left}d)"
        elif score_val < grass_threshold:
            status = "GRASS"
        else:
            status = "ACTIVE"

        results.append(
            {
                "route": state["route"],
                "score": score_val,
                "status": status,
                "last_seen": state["last_seen"],
                "counts": state["counts"],
                "conditions": state["conditions"],
            }
        )

    results.sort(
        key=lambda r: (
            0 if r["status"] == "ACTIVE" else 1 if str(r["status"]).startswith("COOLDOWN") else 2,
            -float(r["score"]),
        )
    )
    return results


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="SOP.md trail logger and half-life scorer.")
    parser.add_argument("--trail", type=Path, default=DEFAULT_TRAIL_FILE, help="Path to trail log file")
    sub = parser.add_subparsers(dest="command", required=True)

    p_add = sub.add_parser("append", help="Append a single trail record")
    p_add.add_argument("route", help="Route or channel identifier")
    p_add.add_argument("symbol", choices=list(SYMBOL_CONFIG.keys()), help="Trail symbol: +, -, x, ~, !")
    p_add.add_argument("--note", default="", help="Optional short note")
    p_add.add_argument("--cooldown-days", type=int, default=0, help="Cooldown days for '~'")
    p_add.add_argument("--cond", default="", help="Precondition note for '~'")
    p_add.add_argument("--date", default="", help="Override date (YYYY-MM-DD)")

    p_score = sub.add_parser("score", help="Compute decayed scores as of a given date")
    p_score.add_argument("--as-of", default="", help="Target date (YYYY-MM-DD)")
    p_score.add_argument("--threshold", type=float, default=0.15, help="Grass threshold (default: 0.15)")
    p_score.add_argument("--json", action="store_true", help="Output JSON")

    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.command == "append":
        entry_dt = parse_iso_date(args.date) if args.date else date.today()
        rec = append_trail(
            trail_path=args.trail,
            route=args.route,
            symbol=args.symbol,
            note=args.note,
            cooldown_days=args.cooldown_days,
            condition=args.cond,
            entry_date=entry_dt,
        )
        print(json.dumps(rec, ensure_ascii=False))
        return 0

    if args.command == "score":
        as_of_dt = parse_iso_date(args.as_of) if args.as_of else date.today()
        rows = score_trails(args.trail, as_of=as_of_dt, grass_threshold=args.threshold)
        if args.json:
            print(json.dumps(rows, ensure_ascii=False, indent=2))
            return 0
        if not rows:
            print("No trail records found.")
            return 0
        for row in rows:
            print(
                f"[{row['status']}] {row['route']} | score={row['score']} | "
                f"last_seen={row['last_seen']} | counts={row['counts']}"
            )
        return 0

    return 1


if __name__ == "__main__":
    sys.exit(main())
