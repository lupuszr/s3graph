# Reusing the prepared DBpedia index

The public KB replay spends time on two different preparations. Building exact routes for a fixed set of ranked endpoints reads RDF pages. Reconstructing the interleaved Bloom filter (IBF) for subjects, predicates and objects used to read and transpose every section filter on each process start. Both artifacts now survive process exit. Each new query reader still checks its pinned snapshot.

## Run another experiment

Use the same private absolute path in `ROUTES` on consecutive runs. Keep each trial's output separate. The [complete example](ZIPPER_LEARNING.md#reproduce) includes the replay command and inputs.

```bash
set -eu
umask 077
cargo build --release --locked --example public_kb
kb="$PWD/target/release/examples/public_kb"
catalog=$(node -p 'require(process.argv[1]).sha256' "$PREPARED/data/pin.json")
routes=${ROUTES:-"$PWD/work/prepared/$catalog"}
"$kb" "$PREPARED" prepare-routes "$routes"
hash=$(node -p 'require(process.argv[1]).digest' "$routes/manifest.json")
```

* Pass `--entity-routes --prepared-routes "$routes/routes.bin" --routes-sha256 "$hash"` to `policy-replay`. It opens the IBF next to the routes and shares it across variants within one process. You can skip the preparation command for a trusted, completed directory. A changed model or planner can reuse these files as long as the snapshot and ranked inputs stay the same.
* The [directed predicate index](ZIPPER_PREDICATES.md#default-behavior) is included by default. Running preparation once upgrades an existing route directory. Predicate walks automatically load its verified files. Pass `--no-predicate-index` on replay for the original behavior.
* On a first build, leave the original section filters and the file-backed RDF mirror available. For a directory with existing exact routes, running the command once adds the ready IBF. Use `--filters-only` to prepare or measure the IBF alone. A single process should own initial exact-route generation. Concurrent IBF preparation is serialized by a file lock.
* Repeating `prepare-routes` checks the catalog, frontier and seed digests and verifies the saved route bytes. It returns before any RDF scan on a hit. The replay also decodes the route table and checks its snapshot against the reader. An existing manifest records the original build time. Use the new invocation's log to time a hit.
* A different ranked input requires a separate routes directory. With unchanged filter pins, the same immutable IBF file and pin can be shared across these directories. Changed pins select a different file. On checksum failure, use a fresh private directory and rebuild from trusted inputs. A replay without prepared routes keeps the original in-memory behavior.

## File and trust boundary

The [writer and reader](src/reader/interleaved/prepared.rs) store a disposable local cache. The RDF database format, HTTP server and S3 object layout stay unchanged. The benchmark keeps `ibf/v1-<sha256(filters/pins)>.bin` with a raw 32-byte `.sha256` pin. The directory, source pins and route manifest must come from a trusted build. The digest detects corruption. An attacker who can replace the pin and data together can forge the cache.

All integers are little endian. Each offset below starts immediately after the preceding field. There are no aligned fields, unused lane slots or page boundaries added by the encoding.

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | ASCII `S3IBFR01` |
| 8 | 8 | Hash compatibility check using `DictionaryFilter::hash(b"IBF")` |
| 16 | 32 | SHA-256 of the ordered sequence of segment u64, section u64, dictionary root digest and SPO root digest, both 32 bytes |
| 48 | 4 | Number of sections, u32 |
| 52 | variable | Three banks in subject, predicate, object order |

Each bank starts with a u32 group count. Each group contains one u8 lane count L (1, 2, 4, 8, 16, 32 or 64), a u32 width W in 64-bit words per lane, L u32 section ordinals and W × L interleaved u64 words. Each role covers every ordinal exactly once. Total size in bytes is `64 + 12 × sections + 5 × groups + bit bytes`. This counts layout overhead separately from the existing filter width rounding.

The [local adapter](examples/public_kb/ready_ibf.rs) publishes a synced, read-only temporary file by rename and publishes the pin last. The owner must keep published inodes immutable for the entire lifetime of the readers. Never truncate or write them in place. On Unix a read-only private mapping holds a shared file lock and lives until the last borrowed `Bytes` is dropped. Other platforms use a bounded buffer. The loader checks the entire file digest, layout identity, hash compatibility, budget, all group boundaries and lane coverage. Verification touches every page even on a hit. The mapping avoids allocating a second owned array for the bit planes. Page cache, virtual mappings, slot metadata and the decoded route table still consume resources. Unaligned words use `u64::from_le_bytes`.

## Full DBpedia preparation

The pinned snapshot has 2,542,400,441 records in 3,080 sections. The existing per-section scratch files and their pins occupy 3,476,736,875 bytes. The extra prepared file is 1,839,973,216 bytes, including 1,839,932,832 bytes of bit planes and 40,384 bytes of metadata across 672 groups. The separate pin adds 32 bytes. The existing 24,957,711-byte exact route table covers 1,169 ranked endpoint terms and 299,340 postings. These routes cover a specific candidate pool. The IBF covers the entire snapshot.

### NAS

[NAS timings and the original route manifest](evidence/prepared-ibf/nas.json) refer to the same catalog, frontier, seeds and route digest. The first preparation on the NAS took 3,715.47 s. This included 833.22 s before starting exact routing and 2,876.43 s building the routes. The exact routes were already persistable. The recurring cost addressed here is the filter assembly, which the replay previously repeated even with saved routes.

The ready IBF built on the Mac was copied once to the NAS. The transfer took about 351 s on this link and is excluded from reopen times. A build in place requires no transfer. We did not time a new first save on the NAS. Five separate Linux processes reopened the local prepared files with a 640 MiB cgroup memory cap and low scheduling priority while other jobs were running. No page cache was forcibly evicted. This is a comparison to one earlier initialization under different load, rather than a paired estimate under identical I/O conditions.

| NAS operation | Median | Range |
| --- | ---: | ---: |
| Map and verify all role filters | 50.10 s | 23.12–75.43 s |
| Whole preparation process, including exact route checksum | 51.05 s | 23.92–77.80 s |
| User CPU per process | 19.65 s | 19.59–19.69 s |
| Peak RSS per process | 624.7 MiB | 599.1–632.0 MiB |

The median filter open was **16.6× faster** than the earlier assembly, saving about 13 min 03 s per new process on this setup. All five opened the same digest with zero build and save time. The full command verifies the saved route bytes. Deserializing those routes for a live reader, generating candidate embeddings, RustFS query I/O and answering questions are outside this timing. The original 61 min 55 s also included generating the exact routes, so it would overstate the recurring IBF saving to use it as the filter baseline.

### Mac

[Full-index measurements](evidence/prepared-ibf/mac.json) used an Apple M3 with 16 GiB of memory and macOS 15.5. The test transferred the original section filters, the pinned catalog and routes. No RDF segments were needed for this step. Five fresh processes built a new IBF in an empty cache each time, and five fresh processes reopened the original prepared IBF. All builds produced the same SHA-256. Runs alternated build and reopen. Filesystem caches were left intact. Other work including the file transfer to the NAS could run concurrently.

| Phase | Median | Range |
| --- | ---: | ---: |
| Verify source filters and transpose | 17.78 s | 17.31–19.18 s |
| Additional first save, including checksum and sync | 5.67 s | 5.50–6.05 s |
| Reopen and verify mapped IBF | 7.61 s | 7.15–12.79 s |
| Process wall time, new IBF and existing exact routes | 23.77 s | 23.07–25.48 s |
| Process wall time, both already prepared | 7.75 s | 7.29–13.03 s |

The paired phases show a **57.2% reduction** in filter setup time relative to assembly alone. The first save adds work. On this machine its median cost was smaller than the saving on one subsequent use. Medians are computed independently. An [additional reopen](evidence/prepared-ibf/reopen.json) verified the same file in 7.50 s with no local section-filter files or RDF segments present. Only the pins and metadata were needed alongside the prepared files.

The median peak physical footprint reported by macOS `time -l` fell from 2,189.1 to 10.6 MiB. Median maximum RSS rose from 1,473.7 to 1,758.8 MiB. These measurements include the save on the build path. The OS can reclaim clean file-backed pages, but the checksum step reads all of them. A 10.6 MiB footprint does not mean the full index fits in that amount of RAM.

To repeat the measurement, use a fresh private output directory for each build with a copy of the matching `routes.bin` and `manifest.json`. Time the command below twice in separate processes. Capture the JSON output and wall time separately. `build_us` measures the original verification and assembly code. `save_us` is incremental persistence cost. On a hit both are zero and `elapsed_us` measures the verified IBF open. Wall time also covers process startup, catalog, inputs and route digest verification.

```bash
/usr/bin/time -l "$kb" "$PREPARED" prepare-routes "$routes" --no-predicate-index
/usr/bin/time -l "$kb" "$PREPARED" prepare-routes "$routes" --no-predicate-index
```

## Correctness and query timing

[Local paired observations](evidence/prepared-ibf/control.json) cover the 51,551-triple, 151-section disk control. Five alternating pairs of fresh processes each replayed all 150 English QALD-9 questions under six policies. Both sides used the same exact routes. The original executable rebuilt its IBF once per process. The new one mapped it. All 4,500 paired cases agreed on ordered answers, chosen and candidate queries, exploration events, grading, learned counters and reported I/O. Every suite issued 5,159 local reads for 116,835,177 bytes. No S3 calls were involved.

| Median of five | Rebuild | Reopen |
| --- | ---: | ---: |
| Whole process | 4.88 s | 4.83 s |
| First reader setup | 110.82 ms | 103.82 ms |
| First question | 3.57 ms | 9.03 ms |
| Sum of 900 question times | 3.108 s | 3.060 s |
| Peak RSS | 214.63 MiB | 217.22 MiB |
| Peak physical footprint | 92.86 MiB | 90.39 MiB |

First-question timings were noisy and the median increased. This small control establishes parity. It gives little evidence for a change in query throughput. In a separate eight-process simultaneous IBF cold start, one writer published the file and seven readers mapped it. Deliberate corruption of the IBF and of the routes produced errors in separate trials.
