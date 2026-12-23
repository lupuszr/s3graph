"""Sample client and S3 server together during the actual update on macOS."""
import ctypes
import json
import subprocess
import sys
import time

import psutil


class Usage(ctypes.Structure):
    # rusage_info_v0, <sys/resource.h>
    _fields_ = [("uuid", ctypes.c_ubyte * 16)] + [
        (field, ctypes.c_uint64) for field in
        ("user", "system", "idle", "interrupts", "pageins", "wired",
         "rss", "footprint", "started", "exited")
    ]


def profile(command, backend, pid, trial):
    if sys.platform != "darwin":
        raise RuntimeError("paired RSS and footprint sampling requires macOS")
    server = psutil.Process(pid)
    if server.name().lower() != backend:
        raise ValueError("unexpected object server process")
    get_usage = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pid_rusage
    get_usage.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.POINTER(Usage))
    get_usage.restype = ctypes.c_int

    def sample(target):
        value = Usage()
        if get_usage(target, 0, ctypes.byref(value)):
            return None
        return (value.rss, value.footprint)

    initial = sample(pid)
    pairs = []
    with subprocess.Popen(command, stdout=subprocess.PIPE) as child:
        while child.poll() is None:
            start = time.time_ns()
            client, storage = sample(child.pid), sample(pid)
            if client and storage:
                pairs.append((start, time.time_ns(), client, storage))
            time.sleep(.002)
        if child.returncode:
            raise RuntimeError("failed to run DKG update")
        result = json.load(child.stdout)
    if not server.is_running() or initial is None:
        raise RuntimeError("server process changed during measurement")
    lo, hi = result.pop("window_ns")
    before = [s for _, end, _, s in pairs if end <= lo][-1]
    active = [(c, s) for start, end, c, s in pairs if lo <= start and end <= hi]
    if len(active) < 50 or abs((hi - lo) / 1000 - result["us"]) > 1000:
        raise RuntimeError("insufficient samples or inconsistent clocks")
    for i, label in enumerate(["rss", "footprint"]):
        client, storage = max(active, key=lambda pair: pair[0][i] + pair[1][i])
        result[label] = dict(server_before_staging=initial[i], server_before_update=before[i],
                             server_peak=max(s[i] for _, s in active),
                             client_peak=max(c[i] for c, _ in active),
                             simultaneous_peak=client[i] + storage[i],
                             client_at_peak=client[i], server_at_peak=storage[i])
    result.update(samples=len(active), trial=trial)
    print(json.dumps(result, separators=(",", ":")), flush=True)
