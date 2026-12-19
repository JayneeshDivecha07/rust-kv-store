//! The storage engine: an append-only log plus an in-memory index.
//!
//! This is the Bitcask design (Basho, 2010, used by the Riak database):
//!
//! - **Writes** are appended to the end of the newest log file, never
//!   written in place. Appending is the fastest thing a disk can do, and a
//!   crash can only damage the very last record.
//! - **The index** (the "keydir") is a hash map in memory from each key to
//!   where its latest value sits on disk. A read is one hash lookup and one
//!   disk read.
//! - **Opening** the store rebuilds the index by replaying every log from
//!   oldest to newest, so later records override earlier ones.
//! - **Compaction** copies only the live values into fresh files and deletes
//!   the old ones, reclaiming the space used by overwritten and deleted keys.
//!
//! The trade-off: every key must fit in memory, and range scans aren't
//! supported (that needs a sorted structure such as an LSM tree).

use crate::error::{Error, Result};
use crate::record::{self, ReadError, MAX_KEY_LEN, MAX_VALUE_LEN};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// When to force writes to physical storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPolicy {
    /// `fsync` after every write: nothing acknowledged is ever lost, but
    /// each write waits for the disk.
    Always,
    /// Leave it to the operating system, which flushes within seconds. Much
    /// faster; a power cut (not a process crash) can lose the last writes.
    Never,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub sync: SyncPolicy,
    /// Start a new log file once the current one passes this size.
    pub max_file_size: u64,
    /// Compact automatically once this many bytes on disk are dead
    /// (overwritten or deleted). `None` = only when `compact` is called.
    pub compaction_threshold: Option<u64>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            sync: SyncPolicy::Never,
            max_file_size: 64 << 20,
            compaction_threshold: Some(256 << 20),
        }
    }
}

/// Where a key's current value lives.
#[derive(Clone, Copy, Debug)]
struct Location {
    file_id: u64,
    record_offset: u64,
    record_len: u64,
    value_offset: u64,
    value_len: u32,
}

/// What `open` found, for logging and tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub files: usize,
    pub keys: usize,
    /// Bytes of damaged tail cut from the newest log (a crash mid-write).
    pub truncated_bytes: u64,
}

struct Inner {
    index: HashMap<Vec<u8>, Location>,
    files: BTreeMap<u64, File>,
    active_id: u64,
    active_len: u64,
    /// Bytes on disk that no longer hold a live value.
    dead_bytes: u64,
}

pub struct KvStore {
    dir: PathBuf,
    options: Options,
    inner: RwLock<Inner>,
    recovery: RecoveryReport,
}

fn log_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:010}.log"))
}

fn existing_log_ids(dir: &Path) -> Result<Vec<u64>> {
    let mut ids: Vec<u64> = fs::read_dir(dir)?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".log")?.parse().ok()
        })
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

impl KvStore {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(dir, Options::default())
    }

    /// Open (or create) a store in `dir`, replaying its logs to rebuild the index.
    pub fn open_with(dir: impl AsRef<Path>, options: Options) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let ids = existing_log_ids(&dir)?;
        let mut inner = Inner {
            index: HashMap::new(),
            files: BTreeMap::new(),
            active_id: 0,
            active_len: 0,
            dead_bytes: 0,
        };
        let mut report = RecoveryReport {
            files: ids.len(),
            ..Default::default()
        };

        for (n, &id) in ids.iter().enumerate() {
            let is_newest = n + 1 == ids.len();
            let file = OpenOptions::new()
                .read(true)
                .append(true)
                .open(log_path(&dir, id))?;
            let valid_len = replay(&file, id, &mut inner)?;
            let actual_len = file.metadata()?.len();
            if valid_len < actual_len {
                if !is_newest {
                    return Err(Error::Corrupt {
                        file_id: id,
                        offset: valid_len,
                    });
                }
                // Crash recovery: drop the half-written tail so new records
                // are appended after the last good one.
                file.set_len(valid_len)?;
                file.sync_all()?;
                report.truncated_bytes = actual_len - valid_len;
            }
            inner.files.insert(id, file);
            inner.active_id = id;
            inner.active_len = valid_len;
        }
        if inner.files.is_empty() {
            Self::start_file(&dir, &mut inner, 1)?;
        }
        report.keys = inner.index.len();
        Ok(KvStore {
            dir,
            options,
            inner: RwLock::new(inner),
            recovery: report,
        })
    }

    pub fn recovery_report(&self) -> &RecoveryReport {
        &self.recovery
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        // A read lock: any number of readers at once. `read_at` reads at an
        // offset without moving a shared file cursor, so readers don't clash.
        let inner = self.inner.read().unwrap();
        let Some(loc) = inner.index.get(key) else {
            return Ok(None);
        };
        let mut value = vec![0u8; loc.value_len as usize];
        inner.files[&loc.file_id].read_exact_at(&mut value, loc.value_offset)?;
        Ok(Some(value))
    }

    pub fn set(&self, key: &[u8], value: &[u8]) -> Result<()> {
        if key.len() > MAX_KEY_LEN {
            return Err(Error::KeyTooLarge(key.len()));
        }
        if value.len() > MAX_VALUE_LEN {
            return Err(Error::ValueTooLarge(value.len()));
        }
        self.write(key, Some(value))
    }

    /// Delete a key. Returns whether it existed.
    pub fn remove(&self, key: &[u8]) -> Result<bool> {
        if !self.inner.read().unwrap().index.contains_key(key) {
            return Ok(false);
        }
        self.write(key, None)?;
        Ok(true)
    }

    pub fn len(&self) -> usize {
        self.inner.read().unwrap().index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All live keys, in no particular order.
    pub fn keys(&self) -> Vec<Vec<u8>> {
        self.inner.read().unwrap().index.keys().cloned().collect()
    }

    /// Bytes on disk that hold overwritten or deleted data.
    pub fn dead_bytes(&self) -> u64 {
        self.inner.read().unwrap().dead_bytes
    }

    /// Total size of all log files.
    pub fn disk_usage(&self) -> Result<u64> {
        let inner = self.inner.read().unwrap();
        inner.files.values().map(|f| Ok(f.metadata()?.len())).sum()
    }

    fn write(&self, key: &[u8], value: Option<&[u8]>) -> Result<()> {
        let bytes = record::encode(key, value);
        let mut inner = self.inner.write().unwrap();
        if inner.active_len > 0
            && inner.active_len + bytes.len() as u64 > self.options.max_file_size
        {
            let next = inner.active_id + 1;
            Self::start_file(&self.dir, &mut inner, next)?;
        }
        let record_offset = inner.active_len;
        let active_id = inner.active_id;
        {
            let file = inner.files.get_mut(&active_id).unwrap();
            file.write_all(&bytes)?;
            if self.options.sync == SyncPolicy::Always {
                file.sync_data()?;
            }
        }
        inner.active_len += bytes.len() as u64;

        let previous = match value {
            Some(v) => inner.index.insert(
                key.to_vec(),
                Location {
                    file_id: active_id,
                    record_offset,
                    record_len: bytes.len() as u64,
                    value_offset: record_offset + record::HEADER_LEN + key.len() as u64,
                    value_len: v.len() as u32,
                },
            ),
            None => {
                // The tombstone itself is dead weight as soon as it's written:
                // it only exists to override older records during replay.
                inner.dead_bytes += bytes.len() as u64;
                inner.index.remove(key)
            }
        };
        if let Some(old) = previous {
            inner.dead_bytes += old.record_len;
        }

        if self
            .options
            .compaction_threshold
            .is_some_and(|t| inner.dead_bytes >= t)
        {
            self.compact_locked(&mut inner)?;
        }
        Ok(())
    }

    /// Rewrite live data into new files and delete the old ones.
    pub fn compact(&self) -> Result<()> {
        let mut inner = self.inner.write().unwrap();
        self.compact_locked(&mut inner)
    }

    /// Crash safety comes from file numbering: compacted files get higher
    /// numbers than every old file, and replay goes oldest to newest. If the
    /// process dies part-way, the old files are still there and the compacted
    /// copies (identical values, newer files) simply win on replay. Old files
    /// are deleted only after the new ones are synced to disk.
    fn compact_locked(&self, inner: &mut Inner) -> Result<()> {
        let old_ids: Vec<u64> = inner.files.keys().copied().collect();
        let mut out_id = inner.active_id + 1;
        Self::start_file(&self.dir, inner, out_id)?;

        // Copy entries in disk order, so the old files are read sequentially.
        let mut live: Vec<(Vec<u8>, Location)> =
            inner.index.iter().map(|(k, l)| (k.clone(), *l)).collect();
        live.sort_unstable_by_key(|(_, l)| (l.file_id, l.record_offset));

        let mut buf = Vec::new();
        for (key, loc) in live {
            buf.resize(loc.record_len as usize, 0);
            inner.files[&loc.file_id].read_exact_at(&mut buf, loc.record_offset)?;
            if inner.active_len > 0
                && inner.active_len + loc.record_len > self.options.max_file_size
            {
                inner.files[&out_id].sync_all()?;
                out_id += 1;
                Self::start_file(&self.dir, inner, out_id)?;
            }
            let record_offset = inner.active_len;
            inner.files.get_mut(&out_id).unwrap().write_all(&buf)?;
            inner.active_len += loc.record_len;
            inner.index.insert(
                key,
                Location {
                    file_id: out_id,
                    record_offset,
                    value_offset: record_offset + (loc.value_offset - loc.record_offset),
                    ..loc
                },
            );
        }
        inner.files[&out_id].sync_all()?;
        File::open(&self.dir)?.sync_all()?; // make the new file names durable

        for id in old_ids {
            inner.files.remove(&id);
            fs::remove_file(log_path(&self.dir, id))?;
        }
        inner.dead_bytes = 0;
        // Keep appending to the last compacted file.
        Ok(())
    }

    fn start_file(dir: &Path, inner: &mut Inner, id: u64) -> Result<()> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .open(log_path(dir, id))?;
        inner.files.insert(id, file);
        inner.active_id = id;
        inner.active_len = 0;
        Ok(())
    }
}

/// Replay one log into the index. Returns how many bytes of it are valid.
fn replay(file: &File, file_id: u64, inner: &mut Inner) -> Result<u64> {
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(0))?;
    let mut offset = 0u64;
    loop {
        let rec = match record::read(&mut reader) {
            Ok(rec) => rec,
            Err(ReadError::Eof | ReadError::Corrupt) => return Ok(offset),
            Err(ReadError::Io(e)) => return Err(e.into()),
        };
        let previous = match &rec.value {
            Some(v) => inner.index.insert(
                rec.key.clone(),
                Location {
                    file_id,
                    record_offset: offset,
                    record_len: rec.len,
                    value_offset: offset + rec.value_offset(),
                    value_len: v.len() as u32,
                },
            ),
            None => {
                inner.dead_bytes += rec.len;
                inner.index.remove(&rec.key)
            }
        };
        if let Some(old) = previous {
            inner.dead_bytes += old.record_len;
        }
        offset += rec.len;
    }
}
