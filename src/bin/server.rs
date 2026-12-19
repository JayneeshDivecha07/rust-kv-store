//! `kvs-server [--addr 127.0.0.1:4000] [--dir ./data] [--sync]`
//!
//! Serves the store over TCP with one thread per connection. The store does
//! its own locking, so connections share one `Arc<KvStore>`.

use kvs::{protocol, KvStore, Options, SyncPolicy};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::{env, process, thread};

fn main() {
    let mut addr = "127.0.0.1:4000".to_string();
    let mut dir = "data".to_string();
    let mut options = Options::default();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--addr" => addr = args.next().unwrap_or_else(|| usage()),
            "--dir" => dir = args.next().unwrap_or_else(|| usage()),
            "--sync" => options.sync = SyncPolicy::Always,
            _ => usage(),
        }
    }

    let store = match KvStore::open_with(&dir, options) {
        Ok(store) => Arc::new(store),
        Err(e) => {
            eprintln!("could not open store in {dir}: {e}");
            process::exit(1);
        }
    };
    let report = store.recovery_report();
    eprintln!(
        "opened {dir}: {} keys in {} files{}",
        report.keys,
        report.files,
        if report.truncated_bytes > 0 {
            format!(", repaired {} bytes of torn write", report.truncated_bytes)
        } else {
            String::new()
        }
    );

    let listener = TcpListener::bind(&addr).unwrap_or_else(|e| {
        eprintln!("could not listen on {addr}: {e}");
        process::exit(1);
    });
    eprintln!("listening on {addr}");
    for stream in listener.incoming().flatten() {
        let store = Arc::clone(&store);
        thread::spawn(move || {
            if let Err(e) = serve(stream, &store) {
                eprintln!("connection error: {e}");
            }
        });
    }
}

fn serve(stream: TcpStream, store: &KvStore) -> std::io::Result<()> {
    let reader = BufReader::new(stream.try_clone()?);
    let mut writer = BufWriter::new(stream);
    for line in reader.lines() {
        let response = protocol::handle(store, &line?);
        writeln!(writer, "{response}")?;
        writer.flush()?;
    }
    Ok(())
}

fn usage() -> ! {
    eprintln!("usage: kvs-server [--addr HOST:PORT] [--dir PATH] [--sync]");
    process::exit(2);
}
