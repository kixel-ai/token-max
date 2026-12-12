"""Make a synthetic Claude home for profiling doctor with a frozen clock.

    python3 assets/bench/keepalive.py .tmp/history --turns 512 --caps 16 --max-pings 691
    HOME=$PWD/.tmp/history FAKETIME="2026-12-12 22:00:00" TZ=UTC NO_FAKE_STAT=1 \
      LD_PRELOAD=/path/to/libfaketimeMT.so.1 token-max doctor --plain --no-interactive --details \
      --claude-dir "$PWD/.tmp/history/.claude"

Compare release builds on the same home with separate absolute XDG_CACHE_HOME
directories. Check the reports for the number of priced caps: a change to the
selected TTL or window can change the workload.
"""

import argparse
import json
from datetime import UTC, datetime, timedelta
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("home", type=Path)
parser.add_argument("--turns", type=int, default=512)
parser.add_argument("--caps", type=int, default=16)
parser.add_argument("--max-pings", type=int, default=691)
args = parser.parse_args()
if not 2 <= args.caps <= args.max_pings <= 2419:
    parser.error("need 2 <= caps <= max-pings <= 2419 (seven days)")
if not 2 <= args.turns <= 7 * 86400:
    parser.error("turns must fit in seven days at one turn per second")

project = args.home / ".claude/projects/synthetic"
project.mkdir(parents=True)
start = datetime(2026, 12, 4, tzinfo=UTC)


def write(session, seconds):
    with (project / f"{session}.jsonl").open("x") as out:
        for i, offset in enumerate(seconds):
            key = f"{session}-{i}"
            prefix = 20_000 + 120 * i
            usage = {
                "input_tokens": 20,
                "output_tokens": 40,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": prefix,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": prefix,
                    "ephemeral_1h_input_tokens": 0,
                },
                "service_tier": "standard",
                "speed": "standard",
                "inference_geo": "global",
            }
            record = {
                "type": "assistant",
                "uuid": key,
                "sessionId": session,
                "timestamp": (start + timedelta(seconds=offset)).isoformat(),
                "version": "2.1.314",
                "entrypoint": "cli",
                "message": {"id": key, "model": "claude-opus-5-5", "usage": usage},
            }
            print(json.dumps(record), file=out)


# Short turns stay inside the TTL. Other sessions set the line-wide caps.
for i in range(16):
    write(f"busy-{i}", range(args.turns))
for i in range(1, args.caps):
    pings = 1 + i * (args.max_pings - 1) // (args.caps - 1)
    write(f"return-{i}", [0, 300 + (pings - 1) * 250])
