"""Separate LUBM 10 control varying only the shared decoded page cache."""
import argparse
import ctypes
from pathlib import Path

import lifecycle as life
from read_ablation import api, resource, read_metrics, delta


def bench(args):
    args.work = args.work.resolve()
    api.EXE = args.work / "s3graph"
    path = args.work / "cache-check.jsonl"
    if path.exists():
        raise RuntimeError("cache evidence already exists")
    life.sample = ctypes.CDLL(str(args.work/"lifecycle.dylib")).lifecycle_sample
    life.sample.argtypes = [ctypes.c_int,ctypes.POINTER(ctypes.c_uint64)]
    resource.initialize(args.work)
    ref = resource.expected("rustfs","lubm10")
    with api.fresh("rustfs",args.work) as (start,cleanup):
        with start() as (procs,clients):
            queries, _ = resource.load(args,"lubm10","rustfs",procs,clients,None)
        for trial, sizes in enumerate(((32,8,0),(0,8,32)),1):
            for mib in sizes:
                for n in (1,8):
                    with start(n,["--decoded-cache-mib",str(mib)]) as (procs,clients):
                        for phase in ("first","repeat"):
                            prev = read_metrics(clients[0])
                            if n == 1:
                                def send():
                                    return [api.post(clients[0],body,life.QUERY) for body in queries.values()]
                                names = list(queries)
                            else:
                                def send():
                                    return life.request_group(clients,[(queries["q08"],life.QUERY)]*8)
                                names = ["q08"]*8
                            replies,row = life.Sampling(procs).run(send)
                            m = delta(prev,read_metrics(clients[0]))
                            if len(replies)!=len(names) or any(api.answer(data)!=ref[q] for data,q in zip(replies,names)):
                                raise RuntimeError("LUBM result mismatch")
                            assert m["queries"] == len(names) and m["errors"] == 0
                            api.save(path, dict(trial=trial,mib=mib,n=n,phase=phase,io=m,**row))
                            print(trial,mib,n,phase,round(row["us"]/1000),
                                  round(row["resources"]["s3graph"]["rss"]/2**20,1),flush=True)
                            del replies
    assert cleanup["remaining"]==0
    api.save(path,cleanup)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("work",type=Path)
    p.add_argument("--lubm",type=Path,default=Path("work/lubm"))
    bench(p.parse_args())
