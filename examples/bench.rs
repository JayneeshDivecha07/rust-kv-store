//! Throughput benchmark: `cargo run --release --example bench`.
//!
//! Measures sequential writes, random reads (from the page cache), mixed
//! concurrent reads, compaction and recovery time. Results vary by disk, so
//! the numbers in the README are from one machine, not a promise.

use kvs::{KvStore, Options, SyncPolicy};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const KEYS: u64 = 200_000;
const VALUE_LEN: usize = 100;

fn key(i: u64) -> Vec<u8> {
    format!("key{i:08}").into_bytes()
}

/// A small xorshift generator so the benchmark has no dependencies.
fn rng(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn report(name: &str, ops: u64, elapsed: Duration) {
    let rate = ops as f64 / elapsed.as_secs_f64();
    let micros = elapsed.as_secs_f64() * 1e6 / ops as f64;
    println!("{name:<34} {ops:>9} ops  {rate:>12.0} ops/s  {micros:>8.2} us/op");
}

fn main() -> kvs::Result<()> {
    let dir = std::env::temp_dir().join(format!("kvs-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let value = vec![b'x'; VALUE_LEN];

    // Writes with fsync off.
    let store = KvStore::open_with(&dir, Options::default())?;
    let start = Instant::now();
    for i in 0..KEYS {
        store.set(&key(i), &value)?;
    }
    report("set (sync: never)", KEYS, start.elapsed());

    // Random reads, single thread.
    let mut seed = 0x9E37_79B9_7F4A_7C15;
    let start = Instant::now();
    for _ in 0..KEYS {
        let k = key(rng(&mut seed) % KEYS);
        assert!(store.get(&k)?.is_some());
    }
    report("get, random keys (1 thread)", KEYS, start.elapsed());

    // Random reads from 4 threads at once: reads share a read lock.
    let store = Arc::new(store);
    let threads = 4;
    let start = Instant::now();
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                let mut seed = 0x1234_5678 + t;
                for _ in 0..KEYS {
                    let k = key(rng(&mut seed) % KEYS);
                    assert!(store.get(&k).unwrap().is_some());
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    report(
        "get, random keys (4 threads)",
        KEYS * threads,
        start.elapsed(),
    );

    // Overwrite everything once, so half the log is dead, then compact.
    for i in 0..KEYS {
        store.set(&key(i), &value)?;
    }
    let before = store.disk_usage()?;
    let start = Instant::now();
    store.compact()?;
    println!(
        "compact                            {:.1} MB -> {:.1} MB in {:?}",
        before as f64 / 1e6,
        store.disk_usage()? as f64 / 1e6,
        start.elapsed()
    );
    drop(store);

    // Recovery: reopen and rebuild the index from disk.
    let start = Instant::now();
    let store = KvStore::open(&dir)?;
    println!(
        "reopen (rebuild index)             {} keys in {:?}",
        store.len(),
        start.elapsed()
    );
    drop(store);

    // Writes with fsync after every write: durable, but bound by the disk.
    let sync_dir = dir.join("sync");
    let options = Options {
        sync: SyncPolicy::Always,
        ..Options::default()
    };
    let store = KvStore::open_with(&sync_dir, options)?;
    let n = 2_000;
    let start = Instant::now();
    for i in 0..n {
        store.set(&key(i), &value)?;
    }
    report("set (sync: always)", n, start.elapsed());

    drop(store);
    std::fs::remove_dir_all(&dir).ok();
    Ok(())
}
