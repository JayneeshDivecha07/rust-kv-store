# Walkthrough

A guided tour of the code, in the order it was built, with the reasoning behind each decision.
Read this before talking about the project in an interview.

## 1. Why this design?

The goal was a store that is **simple enough to reason about** and **never loses acknowledged
data after a crash**. Bitcask fits: writes only ever append, so the only thing a crash can do
is leave a half-written record at the very end of the newest file. That single failure mode is
easy to detect and repair. Compare a B-tree that updates pages in place, where a crash mid-
update can corrupt the structure and needs a separate write-ahead log to fix.

The cost is that the key index must fit in memory, and that dead records pile up until
compaction removes them.

## 2. `src/crc32.rs`: detecting damage

A CRC-32 (the IEEE polynomial used by zip and Ethernet) is computed over each record. The
table-driven version precomputes the CRC of every possible byte at compile time (a `const` block)
so the hot loop is one table lookup and a shift per byte. The test checks the standard value
`checksum("123456789") == 0xCBF43926`.

**Interview question:** why a CRC and not a hash like SHA-256? A CRC is designed to catch
accidental corruption (torn writes, bit flips) and is very fast. We are not defending against
an attacker who edits the file on purpose.

## 3. `src/record.rs`: the on-disk format

`crc | key_len | val_len | key | value`, little-endian. Reading returns one of three outcomes:

- `Ok(record)`,
- `Eof` when the file ends cleanly on a record boundary,
- `Corrupt` when the header is incomplete, the lengths are impossible, or the CRC fails.

Distinguishing a clean end from a corrupt one is what makes recovery possible. Lengths are
checked against limits (64 KB keys, 64 MB values) **before** allocating, so a corrupt length
field can't make us try to allocate 4 GB.

A delete is a tombstone (`val_len = u32::MAX`), because in an append-only log you cannot erase
the old record; you can only write something newer that overrides it.

## 4. `src/store.rs`: the engine

### The keydir

`HashMap<Vec<u8>, Location>`. A `Location` holds the file id, where the record starts, its
length, and where the value starts. A `get` looks up the key and does one `read_exact_at`
(a positioned read, `pread`) of exactly the value bytes.

### Writes

`set` encodes the record, rolls to a new file if the active one would exceed `max_file_size`,
appends, optionally calls `fsync` (`SyncPolicy::Always`), then updates the keydir. The size of
the record it replaced is added to `dead_bytes`, which drives automatic compaction.

### Locking

The whole state sits behind one `RwLock`. Writes take the write lock (appends to one file must
be serialised anyway). Reads take the read lock and use `pread`, which takes an explicit offset
and does not move a shared file cursor, so any number of readers can run at once. With a normal
`seek` + `read`, two readers would race on the cursor.

### Recovery (`open_with`)

Replay every file oldest to newest, rebuilding the keydir. If a file has bytes after its last
valid record:

- if it is the **newest** file, that is a torn write from a crash: truncate it (`set_len`),
  `fsync`, and carry on;
- if it is an **older** file, something else is wrong (disk damage, a bug), so return
  `Error::Corrupt` with the file and offset instead of quietly dropping data.

### Compaction

Copy each live record into new files numbered above every existing file, `fsync` them and the
directory, then delete the old files. Live records are copied in disk order so the old files
are read sequentially. The comment above `compact_locked` explains why every crash point is
safe; the short version is that the copies are newer than the originals, so replay prefers
them, and the originals are only deleted once the copies are durable.

**Interview question:** why sync the directory? Creating a file adds an entry to the
directory. Until the directory itself is synced, a power cut can lose the new file's name even
if its contents were synced.

## 5. `src/protocol.rs` and `src/bin/`: the server

A line-based protocol (`SET k v`, `GET k`, `DEL k`, `COUNT`, `COMPACT`) so it is easy to test by
hand with `nc`. `parse` returns `Request<'a>`, which borrows slices of the input line instead
of copying them; the lifetime `'a` tells the compiler the request can't outlive the line.

The server uses one OS thread per connection, sharing the store through an `Arc`. That is the
simplest correct model and fine for tens of clients; for thousands you would switch to async
I/O (e.g. `tokio`) or a thread pool.

## 6. Tests

- `tests/store.rs` covers each behaviour above. The crash tests fake a crash by appending half
  a record (or random garbage) to the newest file, then reopening.
- `randomised_operations_match_a_hashmap_model` is a model-based test: it runs thousands of
  random operations against both the store and a `HashMap`, mixing in reopens, compactions and
  torn writes, and checks they always agree. This style of test finds the edge cases you didn't
  think to write by hand.
- `tests/server.rs` runs the real server binary, kills it with `SIGKILL`, restarts it and
  checks the data is still there.

## 7. Numbers worth remembering

From `cargo run --release --example bench` on a 4-core container: about 800k writes/s without
`fsync`, about 8.8k with `fsync` on every write (around 90x slower: the cost of durability),
about 2.1M reads/s across 4 threads, and 200,000 keys recovered in about 0.2 s.

## 8. What I would add next

- A lock file so two processes can't open the same directory.
- *Hint files* (as in Bitcask): compaction writes a small file of keys and offsets so start-up
  doesn't have to read every value.
- Group commit: batch several writers' records into one `fsync` to get most of the durability
  of `SyncPolicy::Always` at much higher throughput.
- Compaction in a background thread instead of on the writer's thread.
