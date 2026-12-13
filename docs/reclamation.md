# Reclamation: paired measurements

Compared with [0.4.0 at c070425](https://github.com/shaogme/swmr-cell/tree/c0704250ee5babb2f66dcde042b28899bf933704). Rust 1.100.1, release, Linux x86-64, Intel Xeon Platinum 8573C as reported by the VM. Both builds used published swmr-barrier 0.2.0. These measurements characterize one shared machine, not platform-wide guarantees. Every cell in the tables is **baseline / candidate**, except ratios (candidate divided by baseline). P = Portable, A = Accelerated. Compare within each row, not between different experiments.

**Outcome.** A reader blocking the entire prefix no longer forces a barrier on every write. At 256 registrations, 4,096 writes were 6.38× faster on Portable and 10.49× faster on Accelerated. All 12 serial medians improved. This is not a universal reader-throughput or tail-latency win: see the concurrent and caller controls below.

## Fixed registrations and blocked reclamation

Use the same [example](../examples/reclamation.rs) in both source trees. One thread registers the readers before timing. `short` here means no guard held; `hold` retains one initial guard. Each fresh process times a batch of `try_store(black_box(i))` on `usize`, checks the value, releases the pin, then separately times a full manual collection. This excludes reader creation and final destruction from the measured writes.

Linux CPU 8, alternating order, one warm-up pair then 31 pairs at 4,096 writes and 15 pairs at 65,536 writes. The times below are medians of per-run means, not per-operation percentiles. All unpinned controls finish with 16 retirements; blocked runs retain every old value. Manual collection after release always leaves two.

| Backend · slots · writes · pin | ns/write | Time ratio | Drain µs | Peak RSS KiB |
|---|---:|---:|---:|---:|
| portable 1 4096 short | 26.87/16.71 | 0.62 | 0.21/0.24 | 1216/1224 |
| portable 1 4096 hold | 78.23/34.10 | 0.44 | 30.69/30.75 | 1408/1408 |
| portable 256 4096 short | 36.22/29.49 | 0.81 | 0.34/0.39 | 1268/1272 |
| portable 256 65536 short | 48.85/36.38 | 0.74 | 0.35/0.39 | 1268/1288 |
| portable 256 4096 hold | 256.30/40.15 | 0.16 | 30.83/30.69 | 1372/1376 |
| portable 256 65536 hold | 273.98/43.28 | 0.16 | 731.72/632.85 | 4152/4248 |
| accelerated 1 4096 short | 32.61/24.15 | 0.74 | 0.29/0.33 | 1220/1228 |
| accelerated 1 4096 hold | 232.96/43.29 | 0.19 | 31.17/32.13 | 1408/1412 |
| accelerated 256 4096 short | 47.15/35.78 | 0.76 | 0.45/0.51 | 1276/1276 |
| accelerated 256 65536 short | 54.95/42.10 | 0.77 | 0.45/0.51 | 1276/1292 |
| accelerated 256 4096 hold | 373.75/35.62 | 0.10 | 30.89/32.09 | 1376/1384 |
| accelerated 256 65536 hold | 400.76/45.97 | 0.11 | 637.89/624.98 | 4140/4248 |

At 4,096 writes an initial pin used to trigger 4,080 scans. It now triggers 68, versus 272 with no pin and no backlog obstruction. The eager and adaptive counts are checked directly in the regression suite; the baseline count follows from the old threshold. Progress, not timer expiry, permits reclamation. Most importantly, these speedups do **not** fix retention by a blocked reader. Budget admission separately.

### Registration and candidate selection

A separate allocation-counting System wrapper measured 65,536 create/drop cycles with one persistent reader, no writes and no collection. This is not the concurrent harness. The counts below are medians across 11 paired runs; byte counts are extra live requested bytes, excluding allocator overhead. Slot allocations were identifiable by layout in this build (128 bytes, alignment 64); this is not a stable ABI.

- Registration p50, p99, p99.9 (ns): 130/112, 1386/239, 8351/466. Total allocations: 65551/65540. Peak additional slot allocations: 65536/64. Peak extra bytes: 9961440/8672.
- A periodic full prune gave a ~2.4 µs p99 in a separate trial. The adopted cursor inspects at most four slots per registration above the cutoff. It does not promise a global slot cap or a background drain.
- Kept separate scan and retain passes. In exploratory 256-slot unpinned trials the fused pass cost 37.51/44.34 ns per write (P/A), versus 26.68/38.12 ns with two passes. Explicitly separating the registry onto a new cache line gave mixed read and tail results, so no additional padding was adopted.
- A separate checked version with the previous atomic RMW operations was slower than exclusive publication in the one-slot unpinned trial (30.20 vs 17.89 ns P, 44.29 vs 24.13 ns A). These trials guided selection, not acceptance. The writer still publishes pointer then version with Release; neither side loses its barrier, Acquire loads or validation.

## Simultaneous readers

CPU set 2–8; 16 workers oversubscribe those seven virtual CPUs. Nine alternating pairs per case after warm-up, fresh process per run. P writes 16,384 values, A writes 4,096. `fixed` reuses readers; `new` clones/registers per read. In `hold` exactly one worker also keeps the initial guard. Heavy destructors use 128 black-boxed arithmetic steps; a long pin defers that work into the reported drain. Throughput is aggregate reads during the writer interval. Percentiles are per-run order statistics of individual timed writes, then medians across runs. Scans are medians from five separate instrumented pairs (old queue length before the write ≥16 vs the new writer counter); they are not counts from the timing trials. Peak backlog is sampled after each write; RSS is Linux process VmHWM, not live bytes allocated by the cell.

| Backend · readers · pin · registration · drop | Scans | Reads M/s | Write p50 ns | Write p99 ns | p99 ratio | Peak backlog | Drain µs | Peak RSS KiB | Writer ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| P 1 short fixed light | 1958/951 | 45.29/36.44 | 114/66 | 1015/1133 | 1.12 | 796/782 | 0.9/0.6 | 1368/1432 | 5.05/4.15 |
| P 1 short fixed heavy | 3575/1082 | 59.48/67.15 | 97/47 | 2631/2752 | 1.05 | 1039/1294 | 2.1/2.6 | 1400/1432 | 6.07/6.11 |
| P 1 short new light | 1092/1092 | 1.36/1.23 | 43/30 | 2536/2288 | 0.90 | 82/16 | 1.5/1.3 | 1512/1432 | 6.39/5.47 |
| P 1 short new heavy | 1117/1092 | 1.90/1.69 | 64/31 | 5789/4906 | 0.85 | 58/18 | 3.4/3.0 | 1544/1432 | 10.97/8.89 |
| P 1 hold fixed light | 16368/260 | 181.58/214.82 | 166/168 | 1422/1369 | 0.96 | 16384/16384 | 330.3/319.2 | 2184/2200 | 5.86/5.01 |
| P 1 hold fixed heavy | 16368/260 | 198.03/121.50 | 251/113 | 1369/1245 | 0.91 | 16384/16384 | 2392.7/2205.1 | 2088/2200 | 6.15/4.43 |
| P 1 hold new light | 16368/260 | 0.55/3.19 | 87/69 | 19366/2351 | 0.12 | 16384/16384 | 272.6/273.1 | 2228/2200 | 9.72/6.91 |
| P 1 hold new heavy | 16368/260 | 0.71/2.46 | 87/49 | 2527/1858 | 0.74 | 16384/16384 | 2251.1/2341.8 | 2108/2200 | 8.89/5.33 |
| P 4 short fixed light | 7099/899 | 83.59/100.48 | 232/98 | 1277/1226 | 0.96 | 903/1806 | 0.8/9.0 | 1412/1456 | 7.72/5.39 |
| P 4 short fixed heavy | 6971/885 | 132.58/154.34 | 292/113 | 3450/3259 | 0.94 | 898/2574 | 2.7/27.7 | 1392/1560 | 10.91/8.97 |
| P 4 short new light | 1109/1090 | 1.48/1.60 | 57/30 | 2978/2493 | 0.84 | 55/16 | 2.8/2.8 | 1592/1432 | 6.67/5.81 |
| P 4 short new heavy | 1170/1092 | 1.73/1.67 | 61/31 | 16596/13278 | 0.80 | 105/16 | 3.9/4.6 | 1692/1432 | 15.43/11.07 |
| P 4 hold fixed light | 16368/260 | 213.11/137.41 | 431/212 | 1737/1501 | 0.86 | 16384/16384 | 344.3/336.6 | 2084/2200 | 10.62/5.39 |
| P 4 hold fixed heavy | 16368/260 | 223.01/137.92 | 413/236 | 1813/1431 | 0.79 | 16384/16384 | 2505.1/2130.5 | 2092/2200 | 12.02/6.93 |
| P 4 hold new light | 16368/260 | 1.10/2.21 | 120/56 | 19748/2202 | 0.11 | 16384/16384 | 269.1/290.6 | 2176/2200 | 13.96/6.06 |
| P 4 hold new heavy | 16368/260 | 1.18/2.41 | 121/75 | 14630/4232 | 0.29 | 16384/16384 | 2174.9/2099.8 | 2220/2200 | 14.92/7.02 |
| P 16 short fixed light | 13789/732 | 90.01/118.89 | 393/151 | 1273/1300 | 1.02 | 6504/6615 | 138.3/154.0 | 1788/1816 | 10.16/6.54 |
| P 16 short fixed heavy | 14589/643 | 137.25/179.30 | 462/155 | 3302/3214 | 0.97 | 7735/7319 | 1023.2/859.6 | 1776/1840 | 11.70/8.81 |
| P 16 short new light | 1103/1091 | 1.52/1.72 | 57/42 | 2491/3674 | 1.47 | 51/142 | 8.2/6.8 | 2056/1668 | 8.27/7.23 |
| P 16 short new heavy | 1167/1092 | 1.63/2.58 | 60/44 | 17434/18877 | 1.08 | 100/142 | 11.7/7.2 | 2464/1716 | 18.25/20.78 |
| P 16 hold fixed light | 16368/260 | 173.86/167.15 | 492/248 | 1877/1559 | 0.83 | 16384/16384 | 361.6/324.3 | 2088/2200 | 11.81/8.61 |
| P 16 hold fixed heavy | 16368/260 | 204.26/122.57 | 505/240 | 1866/1559 | 0.84 | 16384/16384 | 2421.6/2312.3 | 2096/2200 | 14.24/6.57 |
| P 16 hold new light | 16368/260 | 1.79/2.27 | 117/71 | 12364/5346 | 0.43 | 16384/16384 | 310.2/328.2 | 3156/2224 | 19.78/11.75 |
| P 16 hold new heavy | 16368/260 | 1.27/2.48 | 123/74 | 16836/7274 | 0.43 | 16384/16384 | 2175.0/2272.0 | 2780/2224 | 18.02/12.55 |
| A 4 short fixed light | 275/274 | 858.80/828.40 | 188/107 | 98274/75999 | 0.77 | 17/16 | 1.1/1.2 | 1408/1428 | 18.37/14.47 |
| A 4 hold fixed light | 4080/68 | 936.55/667.29 | 30367/227 | 338384/26818 | 0.08 | 4096/4096 | 92.0/80.8 | 1596/1604 | 224.49/5.16 |

The writer p99 fell in all 13 long-hold cases. It rose in some short-pin cases, especially 16 oversubscribed Portable readers registering per lightweight read (2.49 to 3.67 µs), where the median writer duration still fell. Four fixed Portable readers with heavy drops saw peak backlog grow from 898 to 2,574 in the short-pin case. For workloads sensitive to reclamation latency, measure the eager retry setting and budget the backlog explicitly rather than inferring a limit from these samples.

### Controls: distinguish reader cost from a changing write rate

The all-out benchmark changes the amount of contention *and* the observation window: faster writers perform the same number of invalidations in less time. It cannot alone diagnose pin latency. A separate four-reader control uses a target of 1,024 writes over 102.4 ms, with 11 paired runs. The zero-worker control times 4,194,304 outer pin/deref/unpin operations (nine pairs, CPU 8).

| Backend · workers · pin | Reads M/s (zero workers: ns/pin) | Ratio |
|---|---:|---:|
| P 0 short | 11.298/11.348 | 1.00 |
| P 4 short | 161.220/273.950 | 1.70 |
| P 4 hold | 325.650/537.040 | 1.65 |
| A 0 short | 1.555/1.856 | 1.19 |
| A 4 short | 827.480/1290.920 | 1.56 |
| A 4 hold | 844.430/1269.220 | 1.50 |

A second external program varies caller shape around the same API, 8,388,608 iterations on CPU 8 (15 A pairs, nine P pairs). `outer` is one guard, `nested` keeps a previous guard, `twice` obtains two guards per iteration. `function` uses a non-inlined helper, `split` drops the guard before passing the value to black_box, `reference` and `guard` pass different objects to black_box. Small changes to inlining and loop layout matter at this scale.

| Backend · caller | ns/iteration | Ratio |
|---|---:|---:|
| A outer | 2.235/1.602 | 0.72 |
| A nested | 1.637/1.252 | 0.76 |
| A twice | 2.875/2.842 | 0.99 |
| A function | 2.748/2.508 | 0.91 |
| A split | 2.372/2.231 | 0.94 |
| A reference | 2.852/2.726 | 0.96 |
| A guard | 3.110/2.252 | 0.72 |
| P outer | 11.052/11.339 | 1.03 |
| P nested | 1.878/1.351 | 0.72 |
| P twice | 14.388/13.571 | 0.94 |

The paced runs improved in all four cases, but the unpaced Accelerated long-hold workload lost reader throughput (937 to 667 M/s) as the writer window shrank from 224 to 5 ms. One zero-worker Accelerated control also regressed by 0.30 ns per iteration: the generated loop retained a pin-count branch. Isolating the last-release path reduced the cost without dropping the overflow check. All seven dedicated Accelerated caller shapes were as fast or faster by median, including the nested and outer cases; Portable outer increased by 0.29 ns. These short measurements are sensitive to code placement, scheduling and cache traffic. They are descriptive medians, not significance tests.

## Reproduction

```sh
cargo build --locked --release --example reclamation
taskset -c 8 target/release/examples/reclamation portable 256 4096 hold serial
taskset -c 8 target/release/examples/reclamation accelerated 256 4096 short serial
taskset -c 2-8 target/release/examples/reclamation portable 4 16384 hold reuse light
taskset -c 2-8 target/release/examples/reclamation portable 16 16384 short churn heavy
```

Copy the same example into an unmodified c070425 checkout and build there too. Alternate binaries, not builds. The example accepts `portable|accelerated`, slot/worker count, write count, `short|hold`, then either `serial` or `reuse|churn` followed by `light|heavy`. Acceleration must be available; the harness never silently substitutes Portable.
