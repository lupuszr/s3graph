"""Count requests after each single-writer increment, outside the timing series."""
from pathlib import Path
import sys

import run
from group_race import INCREMENT, read_counter


def main(work):
    file = work / "counter-io.jsonl"
    if file.exists():
        raise FileExistsError(file)
    result = []
    with run.fresh("rustfs", work) as (start, cleanup):
        with start() as (_, clients):
            c = clients[0]
            run.post(c, b"INSERT DATA { <urn:counter> <urn:value> 0 }", "sparql-update")
            prev = run.oc.metrics(c)
            for i in range(1, 137):
                run.post(c, INCREMENT, "sparql-update", i)
                new = run.oc.metrics(c)
                result.append({k: new[k] - prev[k] for k in (
                    "s3_gets", "s3_puts", "head_puts", "s3_deletes", "update_retries")})
                prev = new
            if read_counter(c) != 136:
                raise ValueError("bad counter")
    run.save(file, dict(after=136, requests=result, **cleanup))


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
