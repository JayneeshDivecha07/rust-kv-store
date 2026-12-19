//! The line-based text protocol spoken by `kvs-server`.
//!
//! One request per line, one response per line, so it can be driven with
//! `nc localhost 4000` as well as with `kvs-cli`:
//!
//! ```text
//! SET <key> <value...>   -> OK
//! GET <key>              -> VALUE <value> | NIL
//! DEL <key>              -> 1 | 0
//! COUNT                  -> <n>
//! COMPACT                -> OK
//! (anything else)        -> ERR <reason>
//! ```
//! Keys cannot contain spaces; values are the rest of the line (UTF-8 text).

use crate::KvStore;

#[derive(Debug, PartialEq, Eq)]
pub enum Request<'a> {
    Set { key: &'a str, value: &'a str },
    Get { key: &'a str },
    Del { key: &'a str },
    Count,
    Compact,
}

pub fn parse<'a>(line: &'a str) -> Result<Request<'a>, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
    let one_key = |rest: &'a str| -> Result<&'a str, String> {
        match rest.split(' ').collect::<Vec<_>>().as_slice() {
            [key] if !key.is_empty() => Ok(*key),
            _ => Err(format!(
                "{} takes exactly one key",
                command.to_ascii_uppercase()
            )),
        }
    };
    match command.to_ascii_uppercase().as_str() {
        "SET" => match rest.split_once(' ') {
            Some((key, value)) if !key.is_empty() => Ok(Request::Set { key, value }),
            _ => Err("usage: SET <key> <value>".into()),
        },
        "GET" => Ok(Request::Get {
            key: one_key(rest)?,
        }),
        "DEL" => Ok(Request::Del {
            key: one_key(rest)?,
        }),
        "COUNT" if rest.is_empty() => Ok(Request::Count),
        "COMPACT" if rest.is_empty() => Ok(Request::Compact),
        "" => Err("empty command".into()),
        other => Err(format!("unknown command {other}")),
    }
}

/// Run one request line against the store and produce the response line.
pub fn handle(store: &KvStore, line: &str) -> String {
    let request = match parse(line) {
        Ok(r) => r,
        Err(e) => return format!("ERR {e}"),
    };
    let result = match request {
        Request::Set { key, value } => store
            .set(key.as_bytes(), value.as_bytes())
            .map(|_| "OK".to_string()),
        Request::Get { key } => store.get(key.as_bytes()).map(|v| match v {
            Some(v) => format!("VALUE {}", String::from_utf8_lossy(&v)),
            None => "NIL".to_string(),
        }),
        Request::Del { key } => store
            .remove(key.as_bytes())
            .map(|existed| if existed { "1" } else { "0" }.to_string()),
        Request::Count => Ok(store.len().to_string()),
        Request::Compact => store.compact().map(|_| "OK".to_string()),
    };
    result.unwrap_or_else(|e| format!("ERR {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_case_insensitively() {
        assert_eq!(
            parse("set name Ada Lovelace\r\n"),
            Ok(Request::Set {
                key: "name",
                value: "Ada Lovelace"
            })
        );
        assert_eq!(parse("GET name"), Ok(Request::Get { key: "name" }));
        assert_eq!(parse("del name"), Ok(Request::Del { key: "name" }));
        assert_eq!(parse("COUNT"), Ok(Request::Count));
    }

    #[test]
    fn set_allows_empty_value() {
        assert_eq!(
            parse("SET k "),
            Ok(Request::Set {
                key: "k",
                value: ""
            })
        );
    }

    #[test]
    fn rejects_malformed_commands() {
        assert!(parse("GET").is_err());
        assert!(parse("GET a b").is_err());
        assert!(parse("SET onlykey").is_err());
        assert!(parse("FLY away").is_err());
        assert!(parse("").is_err());
    }
}
