"""Measure host scheduling delays without creating load or reading VM data."""
import argparse
import json
import math
import time


def measure(seconds, period_ms=20, clock=time.monotonic_ns, sleep=time.sleep):
    """Skip missed ticks so one long stall cannot inflate the sample count."""
    period = period_ms * 1_000_000
    start = clock()
    end = start + seconds * 1_000_000_000
    due = start + period
    delays = []
    missed = 0
    while due <= end:
        now = clock()
        if now < due:
            sleep((due - now) / 1_000_000_000)
            now = clock()
        late = max(0, now - due)
        delays.append(late / 1_000_000)
        skipped = (min(now, end) - due) // period
        missed += max(0, skipped)
        due += (1 + max(0, skipped)) * period
    delays.sort()
    return {
        "period_ms": period_ms, "samples": len(delays), "missed_ticks": missed,
        "stalls_over_100_ms": sum(d > 100 for d in delays),
        "max_ms": round(delays[-1], 3),
        **{f"p{p}_ms": round(delays[math.ceil(len(delays) * p / 100) - 1], 3)
           for p in (50, 95, 99)},
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=30)
    args = parser.parse_args()
    if not 1 <= args.seconds <= 3600:
        parser.error("Choose a duration between 1 and 3600 seconds")
    print(json.dumps(measure(args.seconds)))
