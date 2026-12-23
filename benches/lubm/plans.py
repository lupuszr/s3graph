"""Separate control. Use the same storage and text for both planner settings."""
from run import COMMANDS, IDS, rotate, worker

COMMANDS["s3graph"] = ["./default-lubm", "--static"]
COMMANDS["hash"] = ["./hash-lubm"]
for trial in range(1, 6):
    order = rotate(IDS, 3 * (trial - 1))
    for engine in rotate(["s3graph", "hash"], trial - 1):
        worker(engine, order + order, trial, "session")
