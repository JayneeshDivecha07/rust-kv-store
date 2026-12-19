mod common;

use common::{Rng, TempDir};
use kvs::{Error, KvStore, Options, SyncPolicy};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::Arc;
use std::thread;

fn small_files() -> Options {
    Options {
        sync: SyncPolicy::Never,
        max_file_size: 4096,
        compaction_threshold: None,
    }
}

fn log_files(dir: &TempDir) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    files
}

#[test]
fn set_get_overwrite_remove() {
    let dir = TempDir::new();
    let store = KvStore::open(&dir.0).unwrap();
    assert_eq!(store.get(b"missing").unwrap(), None);
    store.set(b"k", b"v1").unwrap();
    store.set(b"k", b"v2").unwrap();
    assert_eq!(store.get(b"k").unwrap(), Some(b"v2".to_vec()));
    assert!(store.remove(b"k").unwrap());
    assert!(!store.remove(b"k").unwrap());
    assert_eq!(store.get(b"k").unwrap(), None);
    assert!(store.is_empty());
}

#[test]
fn binary_keys_and_empty_values() {
    let dir = TempDir::new();
    let store = KvStore::open(&dir.0).unwrap();
    store.set(&[0, 255, 10, 13], b"").unwrap();
    assert_eq!(store.get(&[0, 255, 10, 13]).unwrap(), Some(vec![]));
}

#[test]
fn data_survives_reopen() {
    let dir = TempDir::new();
    {
        let store = KvStore::open(&dir.0).unwrap();
        store.set(b"a", b"1").unwrap();
        store.set(b"b", b"2").unwrap();
        store.set(b"a", b"3").unwrap();
        store.remove(b"b").unwrap();
    }
    let store = KvStore::open(&dir.0).unwrap();
    assert_eq!(store.get(b"a").unwrap(), Some(b"3".to_vec()));
    assert_eq!(store.get(b"b").unwrap(), None);
    assert_eq!(store.recovery_report().keys, 1);
}

#[test]
fn rolls_over_to_new_files_and_reads_across_them() {
    let dir = TempDir::new();
    let store = KvStore::open_with(&dir.0, small_files()).unwrap();
    for i in 0..500u32 {
        store
            .set(format!("key{i}").as_bytes(), &[i as u8; 50])
            .unwrap();
    }
    assert!(log_files(&dir).len() > 5);
    drop(store);
    let store = KvStore::open_with(&dir.0, small_files()).unwrap();
    for i in 0..500u32 {
        assert_eq!(
            store.get(format!("key{i}").as_bytes()).unwrap(),
            Some(vec![i as u8; 50])
        );
    }
}

#[test]
fn compaction_reclaims_space_and_keeps_live_data() {
    let dir = TempDir::new();
    let store = KvStore::open_with(&dir.0, small_files()).unwrap();
    for round in 0..20u8 {
        for i in 0..50u32 {
            store
                .set(format!("key{i}").as_bytes(), &[round; 40])
                .unwrap();
        }
    }
    store.remove(b"key0").unwrap();
    let before = store.disk_usage().unwrap();
    assert!(store.dead_bytes() > before / 2);

    store.compact().unwrap();
    let after = store.disk_usage().unwrap();
    assert!(after < before / 10, "{before} -> {after}");
    assert_eq!(store.dead_bytes(), 0);
    assert_eq!(store.get(b"key0").unwrap(), None);
    assert_eq!(store.get(b"key7").unwrap(), Some(vec![19; 40]));

    // Still correct after writing more and reopening.
    store.set(b"after", b"compaction").unwrap();
    drop(store);
    let store = KvStore::open_with(&dir.0, small_files()).unwrap();
    assert_eq!(store.len(), 50);
    assert_eq!(store.get(b"key49").unwrap(), Some(vec![19; 40]));
    assert_eq!(store.get(b"after").unwrap(), Some(b"compaction".to_vec()));
}

#[test]
fn automatic_compaction_triggers_on_threshold() {
    let dir = TempDir::new();
    let options = Options {
        compaction_threshold: Some(10_000),
        ..small_files()
    };
    let store = KvStore::open_with(&dir.0, options).unwrap();
    for _ in 0..1000 {
        store.set(b"same-key", &[7; 100]).unwrap();
    }
    assert!(store.disk_usage().unwrap() < 12_000);
    assert_eq!(store.get(b"same-key").unwrap(), Some(vec![7; 100]));
}

#[test]
fn recovers_from_a_torn_write_at_the_end_of_the_log() {
    let dir = TempDir::new();
    {
        let store = KvStore::open(&dir.0).unwrap();
        store.set(b"safe", b"value").unwrap();
        store
            .set(b"torn", b"this record will be cut short")
            .unwrap();
    }
    // Simulate a crash mid-write: chop the last record in half.
    let path = log_files(&dir).pop().unwrap();
    let len = fs::metadata(&path).unwrap().len();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 10)
        .unwrap();

    let store = KvStore::open(&dir.0).unwrap();
    assert_eq!(store.get(b"safe").unwrap(), Some(b"value".to_vec()));
    assert_eq!(store.get(b"torn").unwrap(), None);
    assert!(store.recovery_report().truncated_bytes > 0);

    // New writes go after the last good record and survive another reopen.
    store.set(b"next", b"write").unwrap();
    drop(store);
    let store = KvStore::open(&dir.0).unwrap();
    assert_eq!(store.get(b"next").unwrap(), Some(b"write".to_vec()));
    assert_eq!(store.recovery_report().truncated_bytes, 0);
}

#[test]
fn garbage_appended_after_a_crash_is_discarded() {
    let dir = TempDir::new();
    KvStore::open(&dir.0).unwrap().set(b"k", b"v").unwrap();
    let path = log_files(&dir).pop().unwrap();
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0xAB; 37])
        .unwrap();
    let store = KvStore::open(&dir.0).unwrap();
    assert_eq!(store.get(b"k").unwrap(), Some(b"v".to_vec()));
    assert_eq!(store.recovery_report().truncated_bytes, 37);
}

#[test]
fn corruption_in_an_older_file_is_reported_not_hidden() {
    let dir = TempDir::new();
    {
        let store = KvStore::open_with(&dir.0, small_files()).unwrap();
        for i in 0..200u32 {
            store.set(format!("key{i}").as_bytes(), &[1; 50]).unwrap();
        }
    }
    let first = log_files(&dir).remove(0);
    let mut bytes = fs::read(&first).unwrap();
    bytes[100] ^= 0xFF;
    fs::write(&first, bytes).unwrap();
    assert!(matches!(
        KvStore::open_with(&dir.0, small_files()),
        Err(Error::Corrupt { file_id: 1, .. })
    ));
}

#[test]
fn rejects_oversized_keys() {
    let dir = TempDir::new();
    let store = KvStore::open(&dir.0).unwrap();
    assert!(matches!(
        store.set(&vec![0; 70_000], b"v"),
        Err(Error::KeyTooLarge(70_000))
    ));
}

#[test]
fn concurrent_readers_and_writers() {
    let dir = TempDir::new();
    let store = Arc::new(KvStore::open_with(&dir.0, small_files()).unwrap());
    let writers: Vec<_> = (0..4u32)
        .map(|t| {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                for i in 0..500u32 {
                    store
                        .set(
                            format!("t{t}-{i}").as_bytes(),
                            format!("{t}:{i}").as_bytes(),
                        )
                        .unwrap();
                }
            })
        })
        .collect();
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                for i in 0..2000u32 {
                    // Any value that is present must be complete and correct.
                    let key = format!("t{}-{}", i % 4, i % 500);
                    if let Some(v) = store.get(key.as_bytes()).unwrap() {
                        assert_eq!(v, format!("{}:{}", i % 4, i % 500).into_bytes());
                    }
                }
            })
        })
        .collect();
    for h in writers.into_iter().chain(readers) {
        h.join().unwrap();
    }
    assert_eq!(store.len(), 2000);
}

/// Random operations checked against a HashMap after every step, with the
/// store reopened, compacted and crashed (torn tail) at random points.
#[test]
fn randomised_operations_match_a_hashmap_model() {
    for seed in 1..=5u64 {
        let dir = TempDir::new();
        let mut rng = Rng::new(seed);
        let mut model: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
        let mut store = KvStore::open_with(&dir.0, small_files()).unwrap();

        for step in 0..3000 {
            let key = format!("k{}", rng.below(60)).into_bytes();
            match rng.below(100) {
                0..=54 => {
                    let value = vec![rng.below(256) as u8; rng.below(120) as usize];
                    store.set(&key, &value).unwrap();
                    model.insert(key, value);
                }
                55..=74 => {
                    assert_eq!(
                        store.remove(&key).unwrap(),
                        model.remove(&key).is_some(),
                        "seed {seed} step {step}"
                    );
                }
                75..=96 => {
                    assert_eq!(
                        store.get(&key).unwrap(),
                        model.get(&key).cloned(),
                        "seed {seed} step {step}"
                    );
                }
                97 => store.compact().unwrap(),
                98 => {
                    drop(store);
                    store = KvStore::open_with(&dir.0, small_files()).unwrap();
                }
                _ => {
                    // Crash: append half a record, as if the process died mid-write.
                    drop(store);
                    let path = log_files(&dir).pop().unwrap();
                    OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .unwrap()
                        .write_all(&[9, 9, 9, 9, 3, 0])
                        .unwrap();
                    store = KvStore::open_with(&dir.0, small_files()).unwrap();
                }
            }
        }
        assert_eq!(store.len(), model.len());
        for (k, v) in &model {
            assert_eq!(store.get(k).unwrap().as_ref(), Some(v));
        }
    }
}
