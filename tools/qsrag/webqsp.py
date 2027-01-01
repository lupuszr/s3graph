"""Extract small complete RoG-WebQSP candidate graphs without consulting answers."""

import argparse
import json
from pathlib import Path

import pyarrow.compute as pc
import pyarrow.parquet as pq


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--max-triples", type=int, default=1500)
    args = parser.parse_args()
    for split in ("train", "test"):
        (shard,) = args.directory.glob(f"{split}-00000-*.parquet")
        with (args.directory / f"{split}.jsonl").open("w") as out:
            for batch in pq.ParquetFile(shard).iter_batches(batch_size=8):
                sizes = pc.list_value_length(batch.column("graph"))
                for row in batch.filter(pc.less_equal(sizes, args.max_triples)).to_pylist():
                    # Treat dataset entity names as identifiers, just as supplied.
                    graph = sorted(
                        {(h, r.replace(".", " ").replace("_", " "), t) for h, r, t in row["graph"]}
                    )
                    print(
                        json.dumps(
                            {
                                "id": row["id"],
                                "question": row["question"],
                                "topics": row["q_entity"],
                                "answers": row["a_entity"],
                                "graph": graph,
                            }
                        ),
                        file=out,
                    )


if __name__ == "__main__":
    main()
