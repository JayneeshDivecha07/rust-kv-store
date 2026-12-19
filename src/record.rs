//! The on-disk record format.
//!
//! ```text
//! +-----------+-----------+-----------+-----------+-------------+
//! | crc32 (4) | key_len(4)| val_len(4)| key bytes | value bytes |
//! +-----------+-----------+-----------+-----------+-------------+
//! ```
//! All integers are little-endian. The CRC covers everything after it.
//! A delete is written as a "tombstone": `val_len = u32::MAX` and no value.

use crate::crc32;
use std::io::{self, Read};

pub const HEADER_LEN: u64 = 12;
const TOMBSTONE: u32 = u32::MAX;
/// Upper bounds, so a corrupted length field can't make us allocate gigabytes.
pub const MAX_KEY_LEN: usize = 64 * 1024;
pub const MAX_VALUE_LEN: usize = 64 * 1024 * 1024;

/// Encode a put (`Some(value)`) or delete (`None`) into bytes ready to append.
pub fn encode(key: &[u8], value: Option<&[u8]>) -> Vec<u8> {
    let val_len = value.map_or(TOMBSTONE, |v| v.len() as u32);
    let mut buf =
        Vec::with_capacity(HEADER_LEN as usize + key.len() + value.map_or(0, |v| v.len()));
    buf.extend_from_slice(&[0; 4]); // CRC placeholder
    buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
    buf.extend_from_slice(&val_len.to_le_bytes());
    buf.extend_from_slice(key);
    if let Some(v) = value {
        buf.extend_from_slice(v);
    }
    let crc = crc32::checksum(&buf[4..]);
    buf[..4].copy_from_slice(&crc.to_le_bytes());
    buf
}

/// One record read back from a log.
#[derive(Debug, PartialEq)]
pub struct Record {
    pub key: Vec<u8>,
    /// None for a tombstone.
    pub value: Option<Vec<u8>>,
    /// Total bytes this record occupies on disk.
    pub len: u64,
}

impl Record {
    /// Where the value starts, relative to the start of the record.
    pub fn value_offset(&self) -> u64 {
        HEADER_LEN + self.key.len() as u64
    }
}

/// Why reading stopped.
#[derive(Debug)]
pub enum ReadError {
    /// Clean end of file: no more records.
    Eof,
    /// A record that was cut short or fails its checksum. After a crash this
    /// is the half-written last record; everything from here on is discarded.
    Corrupt,
    Io(io::Error),
}

/// Read the next record from `reader`.
pub fn read(reader: &mut impl Read) -> Result<Record, ReadError> {
    let mut header = [0u8; HEADER_LEN as usize];
    match read_full(reader, &mut header)? {
        0 => return Err(ReadError::Eof),
        n if n < header.len() => return Err(ReadError::Corrupt),
        _ => {}
    }
    let crc = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let key_len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    let val_len = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let is_tombstone = val_len == TOMBSTONE;
    let val_len = if is_tombstone { 0 } else { val_len as usize };
    if key_len > MAX_KEY_LEN || val_len > MAX_VALUE_LEN {
        return Err(ReadError::Corrupt);
    }

    let mut body = vec![0u8; key_len + val_len];
    if read_full(reader, &mut body)? < body.len() {
        return Err(ReadError::Corrupt);
    }
    let mut hasher = crc32::Hasher::new();
    hasher.update(&header[4..]);
    hasher.update(&body);
    if hasher.finish() != crc {
        return Err(ReadError::Corrupt);
    }

    let value = (!is_tombstone).then(|| body.split_off(key_len));
    body.truncate(key_len);
    Ok(Record {
        key: body,
        value,
        len: HEADER_LEN + (key_len + val_len) as u64,
    })
}

/// Like `read_exact`, but reports how many bytes it got instead of failing
/// on a short read, so a truncated record can be told apart from an I/O error.
fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize, ReadError> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ReadError::Io(e)),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_puts_and_tombstones() {
        let mut bytes = encode(b"name", Some(b"Ada"));
        bytes.extend(encode(b"name", None));
        let mut reader = &bytes[..];
        let put = read(&mut reader).unwrap();
        assert_eq!(
            (put.key.as_slice(), put.value.as_deref()),
            (&b"name"[..], Some(&b"Ada"[..]))
        );
        assert_eq!(put.len, HEADER_LEN + 7);
        let del = read(&mut reader).unwrap();
        assert_eq!(del.value, None);
        assert!(matches!(read(&mut reader), Err(ReadError::Eof)));
    }

    #[test]
    fn empty_value_is_not_a_tombstone() {
        let bytes = encode(b"k", Some(b""));
        assert_eq!(read(&mut &bytes[..]).unwrap().value, Some(vec![]));
    }

    #[test]
    fn truncated_record_is_corrupt() {
        let bytes = encode(b"key", Some(b"value"));
        for cut in 1..bytes.len() {
            assert!(
                matches!(read(&mut &bytes[..cut]), Err(ReadError::Corrupt)),
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn flipped_bit_fails_checksum() {
        let mut bytes = encode(b"key", Some(b"value"));
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        assert!(matches!(read(&mut &bytes[..]), Err(ReadError::Corrupt)));
    }
}
