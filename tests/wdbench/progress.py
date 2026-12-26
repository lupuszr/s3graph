"""Stream bounded full-test metrics to Actions. Raw output stays on the runner."""
import json
import os
import sys
from collections import Counter


def report(lines, summary):
    outcomes = Counter()
    limits = Counter()
    queries = reads = read_bytes = 0
    index = result = None
    passed = False
    for line in lines:
        if line.startswith(("Verifying the ", "Checked ", "Archive verified.", "Query ", "test result:",
                            "Error: wrong WDBench index digest", "Error: open index file ",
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
        elif row.get("stage") == "reuse":
            index = row
            print(f'Verified and reused {row["segments"]} segments in {row["verify_ms"] / 1000:.1f} s. '
                  f'{row["rows"]:,} input rows. Rebuild skipped.')
        elif "build_ms" in row:
            print(f'Catalog ready after {row["build_ms"] / 1000:.1f} s')
        elif "full" in row:
            queries += 1
            outcomes[row["status"]] += 1
            reads += row["reads"]
            read_bytes += row["read_bytes"]
            error = row.get("error")
            reason = f'  {error}' if error in ("query I/O budget exhausted", "decoded byte budget exceeded") else ""
            if reason and row["status"] == "error":
                limits[error] += 1
            decoded = f'  {row["decoded_bytes"]:,} decoded bytes' if "decoded_bytes" in row else ""
            print(f'{row["full"]}  {row["status"]}{reason}  rows {row["rows"]}  '
                  f'expected {row["expected_count"]}  {row["query_us"] / 1000:.1f} ms  '
                  f'{row["reads"]} reads ({row["read_bytes"]:,} bytes){decoded}')
            # A running job may only show the tail of the log in Actions.
            print(f'Completed {queries}/2658  {outcomes["count matched"]} matched  '
                  f'{outcomes["no consensus"]} unchecked  {outcomes["count mismatch"]} mismatches  '
                  f'{outcomes["error"]} errors (decode limit {limits["decoded byte budget exceeded"]}, '
                  f'I/O limit {limits["query I/O budget exhausted"]})')
        elif "count_matched" in row:
            result = row

    rows = index["rows"] if index else 0
    totals = (outcomes["count matched"], outcomes["no consensus"],
              outcomes["count mismatch"] + outcomes["error"])
    action = "Reused verified index for" if index and index["stage"] == "reuse" else "Indexed"
    text = (f'### Full WDBench\n\n{action} {rows:,} input rows. Completed {queries:,}/2,658 queries.\n\n'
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
