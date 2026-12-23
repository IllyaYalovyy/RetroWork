#!/usr/bin/env python3
"""Merge native worker reports and expose their evidence at the gate's usual paths."""

import json
import subprocess
import sys
import time
from pathlib import Path


def scenarios(runner, shard):
    """Read the runner's selected scenarios in report order."""
    listing = subprocess.check_output([runner, "--list", "--shard", shard], text=True)
    return dict(line.split(maxsplit=1) for line in listing.splitlines())


def merge(runner, directory, started, statuses):
    """Keep every result, fail missing or failed scenarios, and record wall time."""
    duration = time.time_ns() // 1_000_000 - started
    expected = scenarios(runner, "1/1")
    results = {}
    workers = []
    passed = True
    for index, status in enumerate(statuses, 1):
        folder = directory / f"worker-{index}"
        assigned = scenarios(runner, f"{index}/{len(statuses)}")
        worker = {"shard": f"{index}/{len(statuses)}", "exit_status": status}
        workers.append(worker)
        try:
            report = json.loads((folder / "report.json").read_text())
        except (OSError, ValueError) as error:
            print(f"Native worker {index} did not write a report: {error}", file=sys.stderr)
            passed = False
            continue
        worker.update({key: value for key, value in report.items() if key != "scenarios"})
        if status != 0 or not report["passed"]:
            print(f"Native worker {index} failed (exit status {status})", file=sys.stderr)
            passed = False
        for scenario in report["scenarios"]:
            name = scenario["name"]
            if name not in assigned or name in results:
                print(f"Unexpected or duplicate native result: {name}", file=sys.stderr)
                passed = False
                continue
            results[name] = scenario
            # Keep the original paths valid for state files and snapshots.
            (directory / name).symlink_to(Path(folder.name) / name, target_is_directory=True)
            if scenario["status"] != "passed":
                print(f"Native scenario {name} failed: {scenario['error']}", file=sys.stderr)
                passed = False

    for name, proves in expected.items():
        if name not in results:
            print(f"Native scenario {name} did not report a result", file=sys.stderr)
            passed = False
            results[name] = dict(
                name=name,
                proves=proves,
                status="failed",
                duration_ms=0,
                error="worker did not report a result",
                evidence=[],
            )

    # Retain the single-run report fields and record each display and its renderer.
    reported = [worker for worker in workers if "display" in worker]
    report = dict(
        schema=1,
        tier="rendered-window-e2e",
        input="xtest",
        operating_system_input=bool(reported) and all(
            worker["operating_system_input"] for worker in reported
        ),
        display_kind="external",
        display=", ".join(worker["display"] for worker in reported),
        renderer="; ".join(dict.fromkeys(worker["renderer"] for worker in reported)),
        application=str(Path(runner).with_name("retrowork")),
        started_unix_seconds=started // 1000,
        duration_ms=duration,
        passed=passed,
        scenarios=[results[name] for name in expected],
        workers=workers,
    )
    path = directory / "report.json"
    path.write_text(json.dumps(report, indent=2) + "\n")
    print(f"Merged native report: {len(expected)} scenarios, {duration} ms, {path}")
    return 0 if passed else 1


if __name__ == "__main__":
    runner, directory, started, *statuses = sys.argv[1:]
    sys.exit(merge(runner, Path(directory), int(started), list(map(int, statuses))))
