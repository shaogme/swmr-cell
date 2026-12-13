# Reclamation: v0.4.1 compared with 0.4.0

Compared with [0.4.0 at `c070425`](https://github.com/shaogme/swmr-cell/tree/c0704250ee5babb2f66dcde042b28899bf933704). Measurements were taken on 2026-12-13 with Rust/Cargo 1.100.1, Linux x86-64 (kernel 7.3.8-xanmod1), and an AMD Ryzen 9 7950X (16 cores, 32 threads). The performance governor was active and CPU boost was disabled. The serial runs were pinned to logical CPU 8; concurrent runs to CPUs 2–8. These are measurements of this system, not platform-wide guarantees.

The candidate source is commit `23d24cc` with the package version set to 0.4.1. It uses `swmr-barrier` 0.2.2; the 0.4.0 baseline at `c070425` uses 0.2.0. The comparison therefore includes both the cell changes and that dependency update. Both versions were built with `cargo build --locked --release --example reclamation` and run from fresh processes. All table cells are **baseline / candidate**; ratios are candidate divided by baseline.

**Outcome.** With 256 registered readers and one guard held across the writes, 4,096 writes were 5.07× faster on Portable and 14.43× faster on Accelerated. With no held guard, the same 256-reader workloads were 3–4% slower by median. In the concurrent long-pin cases, writer p99 was lower in 9 of 13 rows. These results describe different contention patterns; the change is not a general throughput or tail-latency win.

## Fixed registrations and blocked reclamation

Both versions use the same [example](../examples/reclamation.rs); it also builds against the 0.4.0 API. One thread registers the readers before timing. `short` holds no guard during the writes; `hold` keeps one initial guard. Each run times `try_store(black_box(i))` on `usize`, checks the value and backlog, releases the guard, then separately times a full manual collection. Reader creation and final destruction are outside the timed write loop.

Runs were pinned to CPU 8. For each case, one warm-up pair was followed by 31 alternating pairs at 4,096 writes or 15 pairs at 65,536 writes, with a fresh process per run. `ns/write` is the median of per-run means. Drain and RSS are medians of per-run values; RSS is Linux process VmHWM, not live bytes allocated by the cell.

| Backend · slots · writes · pin | ns/write B/C | Ratio | Drain µs B/C | Peak RSS KiB B/C |
| --- | ---: | ---: | ---: | ---: |
| portable 1 4096 short | 8.76/9.57 | 1.09 | 0.07/0.10 | 2412/2416 |
| portable 1 4096 hold | 35.00/31.77 | 0.91 | 33.61/34.45 | 2648/2608 |
| portable 256 4096 short | 27.76/28.85 | 1.04 | 0.32/0.35 | 2476/2472 |
| portable 256 65536 short | 27.75/28.73 | 1.04 | 0.30/0.34 | 2516/2512 |
| portable 256 4096 hold | 166.05/32.72 | 0.20 | 33.69/34.52 | 2572/2584 |
| portable 256 65536 hold | 133.38/23.68 | 0.18 | 487.66/499.19 | 5256/5244 |
| accelerated 1 4096 short | 22.56/23.84 | 1.06 | 0.30/0.31 | 2416/2420 |
| accelerated 1 4096 hold | 261.95/30.39 | 0.12 | 27.89/28.27 | 2592/2608 |
| accelerated 256 4096 short | 42.07/43.76 | 1.04 | 0.54/0.57 | 2460/2468 |
| accelerated 256 65536 short | 42.52/43.83 | 1.03 | 0.55/0.57 | 2504/2520 |
| accelerated 256 4096 hold | 457.05/31.67 | 0.07 | 27.80/28.51 | 2624/2568 |
| accelerated 256 65536 hold | 458.22/28.02 | 0.06 | 494.99/511.09 | 5244/5300 |

The long-held guard prevents reclamation during the writes, so backlog reaches the write count in those cases. After the guard is released, manual collection leaves the two newest retirements in both versions. A blocked reader can still retain every older value; faster writes do not bound retained memory.

## Simultaneous readers

Concurrent runs were pinned to CPUs 2–8. Each case had one warm-up pair followed by nine alternating pairs, with a fresh process per run. Portable writes 16,384 values; Accelerated writes 4,096. `reuse` pins a persistent reader; `churn` clones/registers a reader for each read. `hold` has one worker keep the initial guard. Heavy destructors do 128 black-boxed arithmetic steps. Read throughput is aggregate reads during the writer interval. Write p50/p99 are per-run order statistics of individual writes, then medians across runs. Peak backlog is sampled after each write. Drain is manual collection after the workers and held guard are released.

| Backend · workers · pin · registration · drop | Reads M/s B/C | Write p50 ns B/C | Write p99 ns B/C | p99 ratio | Peak backlog B/C | Drain µs B/C | Peak RSS KiB B/C | Writer ms B/C |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| P 1 short reuse light | 119.08/88.94 | 80/40 | 210/230 | 1.10 | 16/16 | 0.1/0.2 | 2664/2576 | 2.02/1.59 |
| P 1 short reuse heavy | 240.33/267.20 | 60/40 | 1130/1180 | 1.04 | 16/16 | 0.3/0.3 | 2620/2672 | 3.04/2.54 |
| P 1 short churn light | 6.31/6.34 | 50/40 | 1310/1310 | 1.00 | 16/16 | 0.7/0.7 | 2600/2684 | 2.44/2.14 |
| P 1 short churn heavy | 7.79/8.71 | 60/40 | 2260/2290 | 1.01 | 16/16 | 0.8/1.0 | 2700/2636 | 3.86/3.33 |
| P 1 hold reuse light | 290.94/316.52 | 70/80 | 370/400 | 1.08 | 16384/16384 | 217.5/221.1 | 3196/3260 | 2.23/2.20 |
| P 1 hold reuse heavy | 299.47/361.78 | 80/70 | 860/880 | 1.02 | 16384/16384 | 843.7/928.7 | 3208/3244 | 2.19/1.95 |
| P 1 hold churn light | 3.33/15.25 | 260/50 | 1350/1070 | 0.79 | 16384/16384 | 151.6/167.5 | 3256/3260 | 7.34/1.95 |
| P 1 hold churn heavy | 3.33/14.75 | 240/60 | 1370/1190 | 0.87 | 16384/16384 | 849.2/908.1 | 3292/3280 | 7.40/2.15 |
| P 4 short reuse light | 231.28/253.55 | 120/50 | 380/300 | 0.79 | 36/46 | 0.1/0.2 | 2716/2656 | 2.70/1.68 |
| P 4 short reuse heavy | 796.04/921.88 | 110/60 | 1080/1070 | 0.99 | 16/16 | 0.4/0.2 | 2644/2724 | 3.50/2.62 |
| P 4 short churn light | 5.73/5.38 | 40/20 | 2000/1570 | 0.79 | 16/16 | 0.7/0.9 | 2752/2688 | 2.30/1.92 |
| P 4 short churn heavy | 7.11/6.67 | 50/30 | 3460/3410 | 0.99 | 16/16 | 1.3/1.0 | 2756/2708 | 3.70/3.29 |
| P 4 hold reuse light | 486.64/459.88 | 280/100 | 920/930 | 1.01 | 16384/16384 | 184.2/186.2 | 3208/3308 | 5.16/2.50 |
| P 4 hold reuse heavy | 489.65/452.50 | 290/100 | 890/980 | 1.10 | 16384/16384 | 850.1/954.0 | 3220/3288 | 5.26/2.55 |
| P 4 hold churn light | 3.79/6.84 | 40/50 | 2691/2280 | 0.85 | 16384/16384 | 150.8/160.2 | 3320/3288 | 5.45/2.23 |
| P 4 hold churn heavy | 3.82/6.72 | 40/50 | 2680/2310 | 0.86 | 16384/16384 | 845.5/892.9 | 3236/3288 | 5.40/2.33 |
| P 16 short reuse light | 2507.46/2263.22 | 280/80 | 470/340 | 0.72 | 8289/5518 | 51.6/46.2 | 3112/3068 | 12.74/5.41 |
| P 16 short reuse heavy | 2604.75/2290.50 | 320/110 | 1130/1050 | 0.93 | 6766/6764 | 87.8/267.0 | 3112/3088 | 16.15/6.32 |
| P 16 short churn light | 7.35/6.40 | 40/30 | 4000/4070 | 1.02 | 32/46 | 1.6/1.6 | 3664/2972 | 5.77/5.55 |
| P 16 short churn heavy | 7.67/7.02 | 50/30 | 5251/5701 | 1.09 | 22/16 | 2.0/1.9 | 4028/2976 | 9.45/8.90 |
| P 16 hold reuse light | 2035.93/2447.91 | 330/110 | 1090/1040 | 0.95 | 16384/16384 | 182.8/187.2 | 3372/3320 | 11.10/6.48 |
| P 16 hold reuse heavy | 2659.99/2371.74 | 350/110 | 1080/1040 | 0.96 | 16384/16384 | 1103.0/987.4 | 3328/3376 | 18.55/6.28 |
| P 16 hold churn light | 6.98/6.81 | 90/50 | 18621/3360 | 0.18 | 16384/16384 | 138.0/153.9 | 4472/3524 | 23.66/3.98 |
| P 16 hold churn heavy | 6.96/6.79 | 80/50 | 19301/3390 | 0.18 | 16384/16384 | 852.6/892.2 | 4236/3532 | 22.64/3.66 |
| A 4 short reuse light | 830.12/1057.53 | 120/50 | 1590/1610 | 1.01 | 16/16 | 0.5/0.5 | 2780/2732 | 1.09/0.81 |
| A 4 hold reuse light | 1768.76/745.57 | 1540/100 | 2450/1591 | 0.65 | 4096/4096 | 45.2/47.0 | 2944/2972 | 6.37/0.79 |

`P` means Portable and `A` means Accelerated. The 16-worker cases oversubscribe the seven CPUs in the affinity set. Several p99 improvements accompany a much shorter writer interval; for example, the 16-worker Portable `hold churn` writer interval fell from about 23 ms to 4 ms. Since reads are counted only during that interval, read rates across those runs should not be interpreted as a fixed-duration reader-only comparison. The table reports medians, not significance tests.

## Reproduction

Build the candidate and baseline with the same example. `c070425` predates this example, so copy it into that checkout before building. Alternate the binaries, not their builds.

```sh
cargo build --locked --release --example reclamation
cargo build --locked --release --example reclamation

taskset -c 8 target/release/examples/reclamation portable 256 4096 hold serial
taskset -c 8 target/release/examples/reclamation accelerated 256 4096 short serial
taskset -c 2-8 target/release/examples/reclamation portable 4 16384 hold reuse light
taskset -c 2-8 target/release/examples/reclamation portable 16 16384 short churn heavy
```

The example prints its package version so results can be checked against the intended binary. Acceleration must be available; the harness does not silently substitute Portable.
