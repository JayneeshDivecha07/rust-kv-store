# kvs: a crash-safe key-value store in Rust

[![CI](https://github.com/JayneeshDivecha07/rust-kv-store/actions/workflows/ci.yml/badge.svg)](https://github.com/JayneeshDivecha07/rust-kv-store/actions/workflows/ci.yml)

A persistent key-value store built from scratch in Rust with **no dependencies**, based on
the [Bitcask](https://riak.com/assets/bitcask-intro.pdf) design used by Riak. It comes as a
library, a multi-threaded TCP server and a command-line client.

```
$ cargo run --release --bin kvs-server -- --dir ./data
opened ./data: 0 keys in 0 files
listening on 127.0.0.1:4000

$ cargo run --release --bin kvs-cli -- SET language Rust
OK
$ cargo run --release --bin kvs-cli -- GET language
VALUE Rust
```

## Features

- **Append-only log storage.** Every write is a checksummed record appended to the end of a
  log file. Nothing on disk is ever modified in place.
- **O(1) reads.** An in-memory hash map (the *keydir*) maps each key to the exact file and
  byte offset of its latest value, so a read is one positioned `pread`.
- **Crash recovery.** On start-up the logs are replayed oldest to newest to rebuild the index.
  Every record carries a CRC-32, so a write that was cut off by a crash is detected and the
  torn tail is truncated. Corruption anywhere other than the tail is reported as an error
  rather than silently skipped.
- **Compaction.** Overwrites and deletes leave dead records behind. Compaction copies only the
  live records into new files and deletes the old ones. It is crash-safe at every step (see
  [how it works](#how-it-works)). It runs automatically once dead data passes a threshold.
- **Concurrency.** Readers share a `RwLock` and use positioned reads, so many threads can read
  at once without fighting over a file cursor.
- **Configurable durability.** `SyncPolicy::Always` calls `fsync` before acknowledging each
  write. `SyncPolicy::Never` leaves flushing to the OS for much higher throughput.
- **Network server.** A thread-per-connection TCP server speaking a line-based text protocol
  you can drive with `nc`.

## Library usage

```rust
use kvs::KvStore;

let store = KvStore::open("./data")?;
store.set(b"user:1", b"Ada Lovelace")?;
assert_eq!(store.get(b"user:1")?, Some(b"Ada Lovelace".to_vec()));
store.remove(b"user:1")?;
```

## How it works

### Record format

```
+-----------+-------------+-------------+---------+-----------+
| crc32 (4) | key_len (4) | val_len (4) | key ... | value ... |
+-----------+-------------+-------------+---------+-----------+
```

All integers are little-endian. The CRC covers everything after itself. A delete is written
as a *tombstone*: a record whose `val_len` is `u32::MAX` and which has no value bytes.

### Log files

Data lives in numbered files: `0000000001.log`, `0000000002.log`, and so on. Writes go to the
newest (*active*) file. When it reaches `max_file_size` (64 MB by default) a new file is
started. Replaying the files in number order means a later record always overrides an earlier
one for the same key.

### Recovery

`KvStore::open` reads every record of every file, checking each CRC. If the newest file ends
in a partial or corrupt record (what you get if the process is killed mid-write), it is
truncated back to the last good record and the store opens normally. The `RecoveryReport`
says how many bytes were dropped.

### Crash-safe compaction

Compaction writes the live records into files numbered **higher** than every existing file,
syncs them to disk, syncs the directory, and only then deletes the old files (oldest first).
If the process dies at any point:

- before the new files are complete: the old files are untouched, and the half-written new
  file is the newest file, so its torn tail is truncated on recovery;
- after the new files are synced: the new files hold the same values as the old ones and
  replay last, so they win.

Either way no acknowledged write is lost.

## Testing

```
cargo test
```

- **Unit tests** for the CRC (checked against the standard test vector), record encoding and
  the protocol parser.
- **Storage integration tests** for overwrites, binary keys, reopening, file rollover,
  manual and automatic compaction, recovery from a torn write and from a garbage tail, the
  error on corruption in an older file, and 4 writer threads racing 4 reader threads.
- **A randomised model test**: thousands of random `set`/`remove` operations checked against a
  `HashMap`, with reopens, compactions and simulated crashes (a torn final record) mixed in.
- **Server tests** start the real `kvs-server` binary, **kill the process**, restart it and
  check the data survived, and run 8 clients against one server at once.

CI runs `cargo fmt --check`, `cargo clippy -D warnings`, the tests and the benchmark on Linux
and macOS.

## Benchmark

```
cargo run --release --example bench
```

One run in a 4-core Linux container (100-byte values, 200,000 keys):

| Operation                          | Throughput       | Latency     |
|------------------------------------|------------------|-------------|
| `set`, `SyncPolicy::Never`         | ~800,000 ops/s   | 1.25 µs/op  |
| `get`, random keys, 1 thread       | ~860,000 ops/s   | 1.16 µs/op  |
| `get`, random keys, 4 threads      | ~2,100,000 ops/s | 0.47 µs/op  |
| `set`, `SyncPolicy::Always`        | ~8,800 ops/s     | 114 µs/op   |
| Compaction (49 MB to 25 MB)        | 0.33 s           |             |
| Reopen, rebuilding 200,000 keys    | 0.20 s           |             |

`fsync` on every write is about 90 times slower, which is the durability trade-off the
`SyncPolicy` option exposes. Reads come from the OS page cache here; cold reads depend on the
disk.

## Limitations

- The whole keydir lives in memory, so the number of keys is bounded by RAM (as in Bitcask).
- Only one process may open a data directory at a time; there is no lock file yet.
- The text protocol cannot carry keys with spaces or values with newlines.

## Project layout

```
src/crc32.rs      CRC-32 (IEEE), table driven
src/record.rs     on-disk record encoding and decoding
src/store.rs      the storage engine: logs, keydir, recovery, compaction
src/protocol.rs   request parsing and handling for the server
src/bin/          kvs-server and kvs-cli
tests/            integration tests
examples/bench.rs benchmark
```

See [WALKTHROUGH.md](WALKTHROUGH.md) for a guided tour of the code and the design decisions.
