#!/usr/bin/env python3
"""Analyze a driftwm Tracy capture: frame cadence and per-zone timing.

Exports CSVs from a .tracy file via `tracy-csvexport`, then reports:
  - exec-time stats for each Tracy zone (span)
  - frame-to-frame interval cadence during *active* rendering (idle gaps
    filtered out — driftwm parks the render loop when nothing moves, so raw
    intervals are dominated by multi-second idle pauses)
  - the frames in the capture, and the gaps the cadence leaves out: how many,
    the longest, their total
  - optional: frame times bucketed by a Tracy plot value (e.g. the chunked
    tile-bg's `bg_chunks.target_lod`), for per-LOD / per-state breakdowns

Usage:
    dev/scripts/tracy_analyze.py CAPTURE.tracy
    dev/scripts/tracy_analyze.py CAPTURE.tracy --bucket-by bg_chunks.target_lod
    dev/scripts/tracy_analyze.py CAPTURE.tracy --bucket-by frame.commits
    dev/scripts/tracy_analyze.py CAPTURE.tracy --frame-zone winit::frame
    dev/scripts/tracy_analyze.py CAPTURE.tracy --gpu
    dev/scripts/tracy_analyze.py CAPTURE.tracy --refresh-hz 75
    dev/scripts/tracy_analyze.py CAPTURE.tracy --json summary.json
    dev/scripts/tracy_analyze.py --compare BEFORE.json AFTER.json

The csvexport binary is found via $TRACY_CSVEXPORT, else `tracy-csvexport` on
PATH, else ~/tracy/csvexport/build/tracy-csvexport (the from-source build that
dev/docs/profiling.md describes).
"""

import argparse
import bisect
import csv
import json
import os
import shutil
import subprocess
import sys

# An interval longer than this means the render loop was parked (no damage),
# not a slow frame — exclude from cadence stats.
IDLE_GAP_NS = 100_000_000  # 100 ms
# One vblank; main() sets it from --refresh-hz.
VBLANK_NS = 1e9 / 60
# How many zones --json keeps and --compare shows, by total time.
TOP_ZONES = 10


def find_csvexport() -> str:
    env = os.environ.get("TRACY_CSVEXPORT")
    if env and os.path.exists(env):
        return env
    on_path = shutil.which("tracy-csvexport")
    if on_path:
        return on_path
    fallback = os.path.expanduser("~/tracy/csvexport/build/tracy-csvexport")
    if os.path.exists(fallback):
        return fallback
    sys.exit(
        "tracy-csvexport not found. Set $TRACY_CSVEXPORT, put it on PATH, or "
        "build it (see dev/docs/profiling.md)."
    )


def export(csvexport: str, trace: str, extra_args: list[str]) -> str:
    proc = subprocess.run(
        [csvexport, *extra_args, trace], capture_output=True, text=True
    )
    if proc.returncode != 0:
        sys.exit(f"tracy-csvexport failed: {proc.stderr.strip()}")
    return proc.stdout


def fmt_ms(ns: float) -> float:
    return ns / 1e6


def summarize(vals_ns: list[int]) -> dict | None:
    if not vals_ns:
        return None
    v = sorted(vals_ns)
    n = len(v)

    def pct(p: float) -> int:
        return v[min(n - 1, int(n * p))]

    return {
        "n": n,
        "mean_ms": fmt_ms(sum(v) / n),
        "p50_ms": fmt_ms(pct(0.5)),
        "p90_ms": fmt_ms(pct(0.9)),
        "p99_ms": fmt_ms(pct(0.99)),
        "max_ms": fmt_ms(v[-1]),
        "total_ms": fmt_ms(sum(v)),
        "over_vblank_pct": sum(1 for x in v if x > VBLANK_NS) * 100.0 / n,
    }


def stats(label: str, vals_ns: list[int]) -> dict | None:
    s = summarize(vals_ns)
    if s is None:
        print(f"{label:<28}(no samples)")
        return None
    print(
        f"{label:<28}N={s['n']:<6}mean={s['mean_ms']:<7.2f}"
        f"p50={s['p50_ms']:<7.2f}p90={s['p90_ms']:<7.2f}"
        f"p99={s['p99_ms']:<7.2f}max={s['max_ms']:<8.2f}"
        f">{fmt_ms(VBLANK_NS):.1f}ms={s['over_vblank_pct']:.1f}%"
    )
    return s


def parse_zones(unwrapped_csv: str) -> dict[str, list[tuple[int, int]]]:
    """name -> [(start_ns, exec_ns), ...]"""
    zones: dict[str, list[tuple[int, int]]] = {}
    for row in csv.DictReader(unwrapped_csv.splitlines()):
        try:
            t = int(row["ns_since_start"])
            dt = int(row["exec_time_ns"])
        except (ValueError, KeyError):
            continue
        zones.setdefault(row["name"], []).append((t, dt))
    for v in zones.values():
        v.sort()
    return zones


def parse_plot(plots_csv: str, plot_name: str) -> list[tuple[int, float]]:
    # `-u -p` emits the zone rows first, then appends plot rows under the same
    # header — so this stream is zones-then-plots, not plots only. Filtering by
    # name skips the zone rows; only `name`/`ns_since_start`/`value` are read,
    # all of which the plot rows populate correctly.
    out: list[tuple[int, float]] = []
    for row in csv.DictReader(plots_csv.splitlines()):
        if row.get("name") != plot_name:
            continue
        try:
            out.append((int(row["ns_since_start"]), float(row["value"])))
        except (ValueError, TypeError, KeyError):
            continue
    out.sort()
    return out


def report_zone_times(zones: dict[str, list[tuple[int, int]]]) -> list[dict]:
    """Prints every zone; returns the top ones by total time."""
    print("=== zone exec times ===")
    by_total = sorted(
        zones.items(), key=lambda kv: sum(d for _, d in kv[1]), reverse=True
    )
    top = []
    for name, samples in by_total:
        s = stats(name, [d for _, d in samples])
        if s is not None and len(top) < TOP_ZONES:
            top.append({"name": name, **s})
    return top


def report_cadence(frame_starts: list[int]) -> dict:
    intervals = [
        frame_starts[i + 1] - frame_starts[i] for i in range(len(frame_starts) - 1)
    ]
    active = [iv for iv in intervals if iv < IDLE_GAP_NS]
    # What the cadence drops: a parked loop, but also a single frame that
    # took that long, or a load that paused.
    gaps = [iv for iv in intervals if iv >= IDLE_GAP_NS]
    gap_keys = {
        "gaps": len(gaps),
        "gap_max_ms": fmt_ms(max(gaps, default=0)),
        "gap_total_ms": fmt_ms(sum(gaps)),
    }
    print("\n=== frame cadence (idle gaps >100ms removed) ===")
    print(f"frames: {len(frame_starts)}")
    cadence = stats("active interval", active)
    print(f"gaps >= {fmt_ms(IDLE_GAP_NS):.0f} ms (dropped above): {len(gaps)}, "
          f"longest {gap_keys['gap_max_ms']:.1f} ms, total {gap_keys['gap_total_ms']:.1f} ms")
    if not active:
        return {"n": 0, **gap_keys}
    n = len(active)
    late, later = 1.5 * VBLANK_NS, 2.5 * VBLANK_NS
    one = sum(1 for v in active if v < late)
    two = sum(1 for v in active if late <= v < later)
    more = sum(1 for v in active if v >= later)
    hz = 1e9 / VBLANK_NS
    print(f"\nactive frames: {n}   effective fps: {1000 / (sum(active) / n / 1e6):.1f}")
    print(f"  1 vblank  (<{fmt_ms(late):.0f} ms, ~{hz:.0f}fps):"
          f"{'':<4}{one:>5} ({one * 100.0 / n:.1f}%)")
    print(f"  2 vblanks ({fmt_ms(late):.0f}-{fmt_ms(later):.0f} ms, ~{hz / 2:.0f}fps):"
          f"{'':<2}{two:>5} ({two * 100.0 / n:.1f}%)")
    print(f"  3+ vblanks (>{fmt_ms(later):.0f} ms, <={hz / 3:.0f}fps):"
          f"{'':<2}{more:>5} ({more * 100.0 / n:.1f}%)")
    return {
        **cadence,
        "effective_fps": 1000 / (sum(active) / n / 1e6),
        # A late frame missed at least one vblank.
        "late_pct": (two + more) * 100.0 / n,
        "one_vblank_pct": one * 100.0 / n,
        "two_vblanks_pct": two * 100.0 / n,
        "three_plus_vblanks_pct": more * 100.0 / n,
        **gap_keys,
    }


COMPARE_ROWS = [
    ("active frames", "n", "{:.0f}"),
    ("effective fps", "effective_fps", "{:.1f}"),
    ("interval mean ms", "mean_ms", "{:.2f}"),
    ("interval p50 ms", "p50_ms", "{:.2f}"),
    ("interval p90 ms", "p90_ms", "{:.2f}"),
    ("interval p99 ms", "p99_ms", "{:.2f}"),
    ("interval max ms", "max_ms", "{:.2f}"),
    ("late frames %", "late_pct", "{:.1f}"),
    ("gaps >= 100 ms", "gaps", "{:.0f}"),
    ("longest gap ms", "gap_max_ms", "{:.1f}"),
    ("gaps total ms", "gap_total_ms", "{:.1f}"),
]


def compare(path_a: str, path_b: str) -> None:
    """Two --json summaries side by side: frame cadence, then the zones
    either one ranks in its top."""
    a, b = (json.load(open(p)) for p in (path_a, path_b))

    def cell(value, fmt: str, missing: str) -> str:
        return missing if value is None else fmt.format(value)

    def row(label: str, va, vb, fmt: str, missing: str = "-") -> None:
        delta = "" if va is None or vb is None else fmt.replace("{:", "{:+").format(vb - va)
        print(f"{label:<34}{cell(va, fmt, missing):>12}{cell(vb, fmt, missing):>12}{delta:>12}")

    print(f"A: {path_a} ({a['refresh_hz']:g} Hz)")
    print(f"B: {path_b} ({b['refresh_hz']:g} Hz)")
    print(f"\n{'frame cadence':<34}{'A':>12}{'B':>12}{'B - A':>12}")
    row("frames in capture", a.get("frames"), b.get("frames"), "{:.0f}")
    ca, cb = a.get("cadence") or {}, b.get("cadence") or {}
    for label, key, fmt in COMPARE_ROWS:
        row(label, ca.get(key), cb.get(key), fmt)
    za = {z["name"]: z for z in a["zones"]}
    zb = {z["name"]: z for z in b["zones"]}
    print(f"\n{'zone mean ms (p99 ms)':<34}{'A':>12}{'B':>12}{'B - A':>12}")
    for name in list(za) + [n for n in zb if n not in za]:
        ma = za.get(name, {}).get("mean_ms")
        mb = zb.get(name, {}).get("mean_ms")
        row(name[:33], ma, mb, "{:.2f}", "not in top")
        row("  p99", za.get(name, {}).get("p99_ms"), zb.get(name, {}).get("p99_ms"), "{:.2f}", "not in top")


def report_buckets(
    frames: list[tuple[int, int]], plot: list[tuple[int, float]], plot_name: str
) -> None:
    if not plot:
        print(f"\n(plot '{plot_name}' has no samples — nothing to bucket)")
        return
    times = [t for t, _ in plot]
    vals = [v for _, v in plot]
    buckets: dict[float, list[int]] = {}
    interval_buckets: dict[float, list[int]] = {}
    starts = [t for t, _ in frames]
    for n, (start, dt) in enumerate(frames):
        # Skip the first frame after an idle gap: a cumulative plot sample
        # there (e.g. frame.commits) covers the whole gap, not one frame.
        if n > 0 and start - starts[n - 1] >= IDLE_GAP_NS:
            continue
        i = bisect.bisect_right(times, start + dt) - 1
        if i < 0:
            continue
        # The interval n→n+1 is bucketed by the plot value at frame n. For
        # plots emitted at frame start (frame.commits), that value covers the
        # *preceding* interval — the work submitted before this render, which
        # is what contends with it.
        buckets.setdefault(vals[i], []).append(dt)
        if n + 1 < len(starts) and starts[n + 1] - start < IDLE_GAP_NS:
            interval_buckets.setdefault(vals[i], []).append(starts[n + 1] - start)
    print(f"\n=== frame exec time bucketed by {plot_name} ===")
    for key in sorted(buckets):
        stats(f"{plot_name}={key:g}", buckets[key])
    print(f"\n=== frame interval bucketed by {plot_name} (stutter = >{fmt_ms(VBLANK_NS):.1f}ms) ===")
    for key in sorted(interval_buckets):
        stats(f"{plot_name}={key:g}", interval_buckets[key])


def report_gpu(csvexport: str, trace: str, frames: list[tuple[int, int]] | None) -> None:
    """GPU zone stats from `tracy-csvexport -g`, split by proximity to slow
    frames. Fixed-work zones (clear, draw_solid) stretching near slow frames
    indicate whole-GPU stalls/contention rather than an expensive shader."""
    gpu: dict[str, list[tuple[float, float]]] = {}
    raw_rows = 0
    for row in csv.DictReader(export(csvexport, trace, ["-g"]).splitlines()):
        raw_rows += 1
        try:
            t = float(row["Time from start of program"])
            dt = float(row["GPU execution time"])
        except (ValueError, TypeError, KeyError):
            continue
        gpu.setdefault(row["name"], []).append((t, dt))
    if not gpu:
        if raw_rows:
            print(
                "\n(GPU rows present but columns unrecognized — "
                "tracy-csvexport version mismatch?)"
            )
        else:
            print("\n(no GPU zones in capture — udev + profile-with-tracy required)")
        return

    print("\n=== GPU zone exec times ===")
    for name, spans in sorted(gpu.items(), key=lambda kv: -sum(d for _, d in kv[1])):
        stats(name, [int(d) for _, d in spans])

    if not frames:
        return
    starts = [t for t, _ in frames]
    slow = sorted(
        starts[i]
        for i in range(len(starts) - 1)
        if 1.5 * VBLANK_NS <= starts[i + 1] - starts[i] < IDLE_GAP_NS
    )
    if not slow:
        print("\n(no slow frames — skipping near-slow GPU split)")
        return

    def near_slow(t: float) -> bool:
        j = bisect.bisect_left(slow, t)
        return any(
            0 <= k < len(slow) and abs(slow[k] - t) < 0.5e9 for k in (j - 1, j)
        )

    print("\n=== GPU zones near slow frames (±0.5s) vs calm ===")
    for name, spans in sorted(gpu.items(), key=lambda kv: -sum(d for _, d in kv[1])):
        stats(f"{name} (near slow)", [int(d) for t, d in spans if near_slow(t)])
        stats(f"{name} (calm)", [int(d) for t, d in spans if not near_slow(t)])


def write_json(path: str | None, summary: dict) -> None:
    if path:
        with open(path, "w") as f:
            json.dump(summary, f, indent=2)
            f.write("\n")


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("trace", nargs="?", help="path to a .tracy capture")
    ap.add_argument(
        "--frame-zone",
        default="udev::render_frame",
        help="zone whose starts define frame boundaries "
        "(default: udev::render_frame; use winit::frame for the winit backend)",
    )
    ap.add_argument(
        "--bucket-by",
        metavar="PLOT",
        help="bucket frame exec times by this Tracy plot (e.g. bg_chunks.target_lod)",
    )
    ap.add_argument(
        "--gpu",
        action="store_true",
        help="also report GPU zone stats, split by proximity to slow frames",
    )
    ap.add_argument(
        "--refresh-hz",
        type=float,
        default=60,
        help="the display's refresh rate, which sets the vblank the cadence "
        "is judged against (default: 60)",
    )
    ap.add_argument(
        "--json",
        metavar="PATH",
        help="also write the frame count, the frame cadence with its gaps, the "
        "late-frame share and the top zones to PATH, for --compare",
    )
    ap.add_argument(
        "--compare",
        nargs=2,
        metavar=("A.json", "B.json"),
        help="print two --json summaries side by side (no capture needed)",
    )
    args = ap.parse_args()
    if args.compare:
        compare(*args.compare)
        return
    if args.trace is None:
        ap.error("give a capture, or --compare A.json B.json")
    global VBLANK_NS
    VBLANK_NS = 1e9 / args.refresh_hz

    if not os.path.exists(args.trace):
        sys.exit(f"no such file: {args.trace}")

    csvexport = find_csvexport()
    zones = parse_zones(export(csvexport, args.trace, ["-u"]))

    top = report_zone_times(zones)
    # A capture of a scene holding still may have no frame at all: that is a
    # result, not an error.
    frames = zones.get(args.frame_zone, [])
    summary = {
        "trace": os.path.abspath(args.trace),
        "refresh_hz": args.refresh_hz,
        "frame_zone": args.frame_zone,
        "frames": len(frames),
        "cadence": report_cadence([t for t, _ in frames]),
        "zones": top,
    }
    write_json(args.json, summary)
    if not frames:
        # No frames is a result of its own (a scene holding still), unless
        # the capture is the winit backend's, read with udev's zone.
        if args.frame_zone != "winit::frame" and "winit::frame" in zones:
            print(
                f"(no '{args.frame_zone}' zone, but a 'winit::frame' one: "
                f"try --frame-zone winit::frame)"
            )
        if args.gpu:
            report_gpu(csvexport, args.trace, None)
        return

    if args.bucket_by:
        plot = parse_plot(export(csvexport, args.trace, ["-u", "-p"]), args.bucket_by)
        report_buckets(frames, plot, args.bucket_by)

    if args.gpu:
        report_gpu(csvexport, args.trace, frames)


if __name__ == "__main__":
    main()
