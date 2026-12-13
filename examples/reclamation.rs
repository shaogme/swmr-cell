//! Reclamation benchmark. See docs/reclamation.md for paired-run methodology.
//! Keep this harness usable against 0.4.0 as well: no new API is required.
use std::{
    env,
    hint::black_box,
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};
use swmr_cell::{Accelerated, Backend, Portable, SwmrCell};

fn serial<B: Backend>(backend: B, slots: usize, hold: bool, writes: usize) {
    let mut cell = SwmrCell::with_backend(0, backend);
    let readers: Vec<_> = (0..slots).map(|_| cell.local_reader()).collect();
    let guard = hold.then(|| readers[0].pin());
    let start = Instant::now();
    for i in 1..=writes {
        cell.try_store(black_box(i)).unwrap();
    }
    let ns = start.elapsed().as_nanos();
    let backlog = cell.garbage_count();
    assert_eq!(*cell.get(), writes);
    if let Some(old) = guard {
        assert_eq!(*old, 0);
        assert_eq!(backlog, writes);
    }
    let start = Instant::now();
    cell.try_collect().unwrap();
    let drain = start.elapsed().as_nanos();
    assert_eq!(cell.garbage_count(), 2);
    println!(
        "mean_ns={:.2} backlog={backlog} drain_ns={drain}",
        ns as f64 / writes as f64
    );
}

struct Value<const HEAVY: bool>(usize);

impl<const HEAVY: bool> Drop for Value<HEAVY> {
    fn drop(&mut self) {
        if HEAVY {
            let mut n = self.0;
            for _ in 0..128 {
                n = black_box(n.rotate_left(7).wrapping_mul(3));
            }
        }
    }
}

fn concurrent<B: Backend, const HEAVY: bool>(
    backend: B,
    workers: usize,
    hold: bool,
    writes: usize,
    churn: bool,
) {
    let mut cell = SwmrCell::with_backend(Value::<HEAVY>(0), backend);
    let ready = Barrier::new(workers + 1);
    let started = AtomicBool::new(false);
    let stop = AtomicBool::new(false);
    let mut latencies = Vec::with_capacity(writes);
    let mut peak = 0;
    let (reads, elapsed) = thread::scope(|scope| {
        let mut threads = Vec::with_capacity(workers);
        for i in 0..workers {
            let local = cell.local_reader();
            let (ready, started, stop) = (&ready, &started, &stop);
            threads.push(scope.spawn(move || {
                let _old = (hold && i == 0).then(|| local.pin());
                let mut count = 0u64;
                ready.wait();
                while !started.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                while !stop.load(Ordering::Acquire) {
                    if churn {
                        black_box(local.clone().pin().0);
                    } else {
                        black_box(local.pin().0);
                    }
                    count += 1;
                }
                count
            }));
        }
        ready.wait();
        let start = Instant::now();
        started.store(true, Ordering::Release);
        for i in 1..=writes {
            let t = Instant::now();
            cell.try_store(Value(black_box(i))).unwrap();
            latencies.push(t.elapsed().as_nanos());
            peak = peak.max(cell.garbage_count());
        }
        let elapsed = start.elapsed();
        stop.store(true, Ordering::Release);
        let reads: u64 = threads.into_iter().map(|h| h.join().unwrap()).sum();
        (reads, elapsed)
    });
    assert_eq!(cell.get().0, writes);
    if hold {
        assert_eq!(peak, writes);
    }
    let start = Instant::now();
    cell.try_collect().unwrap();
    let drain = start.elapsed().as_nanos();
    assert_eq!(cell.garbage_count(), 2);
    latencies.sort_unstable();
    println!(
        "read_mps={:.2} writer_p50_ns={} writer_p99_ns={} peak={peak} drain_ns={drain} elapsed_ns={}",
        reads as f64 / elapsed.as_secs_f64() / 1e6,
        latencies[writes / 2],
        latencies[writes * 99 / 100],
        elapsed.as_nanos()
    );
}

fn run<B: Backend>(backend: B, args: &[String]) {
    let workers: usize = args[2].parse().unwrap();
    let writes: usize = args[3].parse().unwrap();
    assert!(workers > 0 && writes >= 3);
    let hold = match args[4].as_str() {
        "hold" => true,
        "short" => false,
        _ => panic!("expected hold or short"),
    };
    let churn = match args[5].as_str() {
        "serial" => return serial(backend, workers, hold, writes),
        "reuse" => false,
        "churn" => true,
        _ => panic!("expected serial, reuse or churn"),
    };
    match args.get(6).expect("expected light or heavy").as_str() {
        "light" => concurrent::<_, false>(backend, workers, hold, writes, churn),
        "heavy" => concurrent::<_, true>(backend, workers, hold, writes, churn),
        _ => panic!("expected light or heavy"),
    }
}

fn main() {
    let args: Vec<_> = env::args().collect();
    assert!(
        args.len() >= 6,
        "portable|accelerated SLOTS WRITES hold|short serial|reuse|churn [light|heavy]"
    );
    match args[1].as_str() {
        "portable" => run(Portable, &args),
        "accelerated" => run(Accelerated::try_init().unwrap(), &args),
        _ => panic!("expected portable or accelerated"),
    }
    // An optional Linux process high-water mark, not an allocator measurement.
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(hwm) = status.lines().find_map(|s| s.strip_prefix("VmHWM:"))
        && let Some(kib) = hwm.split_whitespace().next()
    {
        println!("rss_kib={kib}");
    }
}
