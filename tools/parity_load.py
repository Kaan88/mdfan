"""Scripted mixed load for the Fan Control parity recording.

Runs a fixed schedule of CPU and GPU phases and writes each phase's start time (unix ms) to a CSV,
so the replay comparison can be read phase by phase. CPU load is busy-looping worker processes
(a fraction of the logical CPUs); GPU load is an external command (e.g. FurMark) started for the
phase and stopped at its end.

    python -I tools/parity_load.py --phases phases.csv [--gpu-cmd "<command line>"] [--quick]
                                   [--start-at <phase>]

Ctrl+C stops everything cleanly.
"""

import argparse
import csv
import multiprocessing as mp
import os
import subprocess
import sys
import time


def burn(stop):
    x = 1.0001
    while not stop.is_set():
        for _ in range(200_000):
            x = (x * 1.0000001) % 7.0 + 1.0


def schedule(quick):
    # (name, seconds, cpu fraction 0..1, gpu on)
    s = [
        ("idle", 90, 0.0, False),
        ("cpu-full", 180, 1.0, False),
        ("cooldown", 120, 0.0, False),
        ("cpu-half", 150, 0.5, False),
        ("gpu", 180, 0.0, True),
        ("cpu+gpu", 180, 1.0, True),
        ("cooldown", 180, 0.0, False),
    ]
    # On/off bursts: exercise hysteresis, response time and step limits.
    for i in range(8):
        s.append((f"burst-on-{i}", 15, 1.0, False))
        s.append((f"burst-off-{i}", 15, 0.0, False))
    s.append(("final-idle", 120, 0.0, False))
    if quick:
        s = [(n, max(2, d // 30), c, g) for n, d, c, g in s[:3]]
    return s


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--phases", required=True)
    ap.add_argument("--gpu-cmd", default=None)
    ap.add_argument("--quick", action="store_true", help="a few seconds per phase, for testing")
    ap.add_argument("--start-at", default=None, help="skip the phases before the one with this name")
    args = ap.parse_args()

    phases = schedule(args.quick)
    if args.start_at:
        names = [n for n, _, _, _ in phases]
        if args.start_at not in names:
            ap.error(f"no phase named {args.start_at}; phases: {', '.join(names)}")
        phases = phases[names.index(args.start_at):]
    if args.gpu_cmd is None:
        phases = [(n, d, c, False) if not g else (n + "(no-gpu)", d, c, False) for n, d, c, g in phases]
    total = sum(d for _, d, _, _ in phases)
    cpus = os.cpu_count() or 1
    print(f"{len(phases)} phases, {total // 60} min {total % 60} s, {cpus} logical CPUs", flush=True)

    stop = mp.Event()
    workers = []
    gpu = None
    with open(args.phases, "w", newline="") as f:
        out = csv.writer(f)
        out.writerow(["unix_ms", "phase", "cpu_fraction", "gpu"])
        try:
            for name, seconds, cpu_fraction, gpu_on in phases:
                want = round(cpus * cpu_fraction)
                if len(workers) != want:
                    stop.set()
                    for w in workers:
                        w.join()
                    stop = mp.Event()
                    workers = [mp.Process(target=burn, args=(stop,), daemon=True) for _ in range(want)]
                    for w in workers:
                        w.start()
                if gpu_on and gpu is None:
                    # One string: Windows parses the quoting itself (a split would keep the quotes).
                    gpu = subprocess.Popen(args.gpu_cmd)
                elif not gpu_on and gpu is not None:
                    gpu.terminate()
                    gpu.wait(10)
                    gpu = None
                out.writerow([int(time.time() * 1000), name, cpu_fraction, int(gpu_on)])
                f.flush()
                print(f"{time.strftime('%H:%M:%S')} {name:<14} cpu {want:>2}/{cpus}  gpu {'on' if gpu_on else 'off'}  {seconds} s", flush=True)
                time.sleep(seconds)
        except KeyboardInterrupt:
            print("stopped", flush=True)
        finally:
            stop.set()
            for w in workers:
                w.join(5)
            if gpu is not None:
                gpu.terminate()
            out.writerow([int(time.time() * 1000), "end", 0, 0])
    return 0


if __name__ == "__main__":
    sys.exit(main())
