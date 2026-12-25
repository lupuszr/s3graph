"""Stream bounded full-test metrics to Actions. Raw output stays on the runner."""
import json
import os
import sys
from collections import Counter


def report(lines, summary):
    outcomes = Counter()
    queries = reads = read_bytes = 0
    index = result = None
    passed = False
    for line in lines:
        if line.startswith(("Verifying the ", "Archive verified.", "Query ", "test result:",
                            "Error: N-Triples row ", "test wdbench_full ")):
            print(line.rstrip())
            passed |= line.startswith("test result: ok. 1 passed;")
        if not line.startswith("{"):
            continue
        row = json.loads(line)
        if row.get("stage") == "index":
            index = row
            print(f'Index {row["segment"]}/{row["segments"]}  '
                  f'{row["rows"]:,}/{row["total"]:,} rows ({100 * row["rows"] / row["total"]:.2f}%)  '
                  f'{row["elapsed_s"]} s  {row["object_bytes"] / 2**30:.2f} GiB written  '
                  f'peak RSS {row["peak_rss_bytes"] / 2**20:.0f} MiB')
        elif "build_ms" in row:
            print(f'Catalog ready after {row["build_ms"] / 1000:.1f} s')
        elif "full" in row:
            queries += 1
            outcomes[row["status"]] += 1
            reads += row["reads"]
            read_bytes += row["read_bytes"]
            print(f'{row["full"]}  {row["status"]}  rows {row["rows"]}  '
                  f'expected {row["expected_count"]}  {row["query_us"] / 1000:.1f} ms  '
                  f'{row["reads"]} reads ({row["read_bytes"]:,} bytes)')
        elif "count_matched" in row:
            result = row

    rows = index["rows"] if index else 0
    totals = (outcomes["count matched"], outcomes["no consensus"],
              outcomes["count mismatch"] + outcomes["error"])
    text = (f'### Full WDBench\n\nIndexed {rows:,} input rows. Completed {queries:,}/2,658 queries.\n\n'
            f'- {totals[0]:,} counts matched independent results\n'
            f'- {totals[1]:,} queries without a consensus count\n'
            f'- {outcomes["count mismatch"]} mismatches and {outcomes["error"]} errors\n'
            f'- {reads:,} logical reads, {read_bytes:,} bytes\n')
    print(text)
    summary.write(text + "\n")
    if not (passed and rows == 1_257_169_959 and queries == 2658 and totals == (2082, 576, 0)
            and result and (result["count_matched"], result["unchecked"], result["failures"]) == totals):
        raise SystemExit("Full WDBench failed or returned incomplete results. Check the runner log.")


if __name__ == "__main__":
    with open(os.environ.get("GITHUB_STEP_SUMMARY", os.devnull), "a", encoding="utf-8") as output:
        report(sys.stdin, output)
