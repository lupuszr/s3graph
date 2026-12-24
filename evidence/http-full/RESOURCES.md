# Resource use and HTTP GETs

[HTTP results](README.md) · [Reproduce](../../benches/full/README.md) · [Storage samples](disk.jsonl.gz) · [RDF traces](ranges.jsonl.gz)

The original query trials supply RSS and CPU. Separate runs reproduce the
disk measurements. All three engines run on the same Mac and communicate
over local HTTP. Only s3graph uses object storage, with a dedicated local
HTTPS RustFS process. The storage controls and trace collection used separate
disposable databases. Some diagnostic runs overlapped. Their timings are
excluded from performance comparisons.

## Repeated SELECT

Median of three full passes. CPU is the total server-process user and
system time, excluding the client. RAM is the sampled peak resident size.
For s3graph both measures include RustFS. Adding separate peaks can
overstate simultaneous RAM. Disk is allocated file space after an independent
load, reopening, checking the same query results and closing the reader.
The RustFS column includes the complete temporary data directory.


| DKG agents | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| Peak RSS, MiB | 360.906 | 245.344 | 389.297 |
| CPU, seconds | 1.939 | 0.723 | 1.394 |
| HTTP wall time, ms | 1,966.312 | 725.766 | 282.096 |
| Disk after reopen, MiB | 16.988 | 83.750 | 82.641 |

| LUBM 1 | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| Peak RSS, MiB | 168.219 | 48.062 | 270.844 |
| CPU, seconds | 0.269 | 0.147 | 0.858 |
| HTTP wall time, ms | 915.365 | 149.022 | 247.244 |
| Disk after reopen, MiB | 10.578 | 22.652 | 27.359 |

| LUBM 10 | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| Peak RSS, MiB | 289.938 | 181.703 | 508.969 |
| CPU, seconds | 1.529 | 1.239 | 2.219 |
| HTTP wall time, ms | 2,109.391 | 1,239.656 | 494.591 |
| Disk after reopen, MiB | 38.605 | 274.055 | 391.344 |

Oxigraph had the lowest aggregate CPU and RSS on all three warm read
workloads. The complete RustFS data directory used the least allocated disk.
Blazegraph took less wall time than the other two on DKG agents and LUBM 10.
The allocation comparison includes different histories, indexes and
storage metadata. It is specific to these fixtures and storage settings.

## Space after closing and after reopening

[Oxigraph](rocks-check.jsonl.gz) · [Blazegraph](blazegraph-check.jsonl.gz) · [RustFS](rustfs-check.jsonl.gz)

The first closure can leave large RocksDB write-ahead logs. The additional
control verifies responses after reopening and again after an explicit
Oxigraph optimize call. It uses a separate load. The read comparisons
above do not require explicit compaction.

| Oxigraph, MiB | Closed | WAL in closed store | After reopen | After optimize |
|---|---:|---:|---:|---:|
| DKG agents | 1,339.309 | 1,255.746 | 83.750 | 74.172 |
| LUBM 1 | 85.105 | 62.645 | 22.652 | 22.902 |
| LUBM 10 | 1,055.582 | 781.719 | 274.055 | 274.305 |

## Write traffic

These single-run macOS disk I/O counters cover the load phase up to the
last response. They include temporary files and background work. They do
not measure S3 transfer or space retained after shutdown. A filesystem
cache can serve reads without device I/O.

| macOS writes, MiB | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| DKG agents | 10.668 | 1,273.277 | 213.297 |
| LUBM 1 | 101.953 | 56.000 | 27.156 |
| LUBM 10 | 1,239.301 | 780.414 | 438.453 |
| DKG, eight clients | 9.203 | 1,272.977 | 213.984 |
| Counter, eight clients | 1.836 | 0.008 | 176.359 |

For LUBM 10 the OS attributed 1,208.27 MiB of writes to s3graph itself
and 31.04 MiB to RustFS. The [membership writer](../../src/tx/membership.rs#L94)
spills edits to a temporary database. The process counters alone do not
identify how many bytes came from that code path.

## Shared RDF range cache proposal

Each HTTP query [prepares a new view](../../src/server/stream.rs#L225).
The B+ metadata cache is shared but the decoded RDF buffers belong to
[one reader](../../src/reader.rs#L277). The model caches raw, immutable
RDF ranges within one database. It keeps HEAD reads and leases and never
shares graph visibility masks. The key is the physical object identity,
offset and length. Production code would still verify object bounds and
page digests and charge for the full backing allocation of borrowed slices.

The first row counts observed S3 GETs. All other rows are estimates from
replaying exactly the same range requests in order, with a byte-bounded
LRU and an assumed 128 bytes of overhead per entry. Each cell gives the
first and next pass. All answers were checked. No change to query
execution, measured network time, CPU or RSS is claimed.

| Budget | DKG agents | LUBM 1 | LUBM 10 |
|---|---:|---:|---:|
| Measured | 571 / 567 | 163 / 162 | 1501 / 1499 |
| 1 MiB | 569 / 550 | 72 / 14 | 1259 / 1234 |
| 2 MiB | 562 / 538 | 72 / 14 | 1004 / 947 |
| 4 MiB | 215 / 4 | 72 / 14 | 825 / 736 |
| 8 MiB | 215 / 4 | 72 / 14 | 663 / 436 |
| 16 MiB | 215 / 4 | 72 / 14 | 663 / 14 |
| 32 MiB | 215 / 4 | 72 / 14 | 663 / 14 |
| 64 MiB | 215 / 4 | 72 / 14 | 663 / 14 |

Start with a shared 16 MiB target, coalesce concurrent misses for identical
ranges and track hit rates, evictions, bytes and actual RSS. Compare
against disabled caching and smaller budgets under concurrent reads
and writes. Test version changes, deletion masks, retention and GC.
A cache hit can avoid a GET while still requiring decompression and
query evaluation. Large scans can still displace hot data.
