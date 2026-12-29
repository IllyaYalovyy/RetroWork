#!/usr/bin/env python3
"""Merge native worker reports and expose their evidence at the gate's usual paths.

The gate runs the scenarios in one or two rounds. Each worker N of a round leaves its
folder `worker-N`, `worker-N.list` with the scenarios it was given, as the runner lists
them, and `worker-N.status` with its exit status. The report covers all rounds so far.
"""

import json
import sys
import time
from pathlib import Path


def merge(runner, directory, started):
    """Keep every result, fail missing or failed scenarios, and record wall time."""
    duration = time.time_ns() // 1_000_000 - started
    started //= 1000
    path = directory / "report.json"
    if path.exists():
        # The time of the earlier round, without what the gate did in between.
        earlier = json.loads(path.read_text())
        duration += earlier["duration_ms"]
        started = earlier["started_unix_seconds"]
    expected = {}
    results = {}
    workers = []
    passed = True
    lists = sorted(directory.glob("worker-*.list"), key=lambda file: int(file.stem[len("worker-"):]))
    for listing in lists:
        folder = listing.with_suffix("")
        assigned = dict(line.split(maxsplit=1) for line in listing.read_text().splitlines())
        expected.update(assigned)
        status = int(listing.with_suffix(".status").read_text())
        worker = {"worker": folder.name, "exit_status": status}
        workers.append(worker)
        try:
            report = json.loads((folder / "report.json").read_text())
        except (OSError, ValueError) as error:
            print(f"Native {folder.name} did not write a report: {error}", file=sys.stderr)
            passed = False
            continue
        worker.update({key: value for key, value in report.items() if key != "scenarios"})
        if status != 0 or not report["passed"]:
            print(f"Native {folder.name} failed (exit status {status})", file=sys.stderr)
            passed = False
        for scenario in report["scenarios"]:
            name = scenario["name"]
            if name not in assigned or name in results:
                print(f"Unexpected or duplicate native result: {name}", file=sys.stderr)
                passed = False
                continue
            results[name] = scenario
            # Keep the original paths valid for state files and snapshots.
            link = directory / name
            link.unlink(missing_ok=True)
            link.symlink_to(Path(folder.name) / name, target_is_directory=True)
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
        display=", ".join(dict.fromkeys(worker["display"] for worker in reported)),
        renderer="; ".join(dict.fromkeys(worker["renderer"] for worker in reported)),
        application=str(Path(runner).with_name("retrowork")),
        started_unix_seconds=started,
        duration_ms=duration,
        passed=passed,
        scenarios=[results[name] for name in expected],
        workers=workers,
    )
    path.write_text(json.dumps(report, indent=2) + "\n")
    print(f"Merged native report: {len(expected)} scenarios, {duration} ms, {path}")
    return 0 if passed else 1


if __name__ == "__main__":
    runner, directory, started = sys.argv[1:]
    sys.exit(merge(runner, Path(directory), int(started)))
