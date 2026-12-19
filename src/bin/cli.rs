//! `kvs-cli [--addr 127.0.0.1:4000] <COMMAND...>`, e.g. `kvs-cli SET name Ada`.
//! With no command, reads commands from stdin, one per line.

use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::{env, process};

fn main() -> io::Result<()> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut addr = "127.0.0.1:4000".to_string();
    if args.first().map(String::as_str) == Some("--addr") {
        if args.len() < 2 {
            eprintln!("usage: kvs-cli [--addr HOST:PORT] [COMMAND...]");
            process::exit(2);
        }
        addr = args.remove(1);
        args.remove(0);
    }
    let stream = TcpStream::connect(&addr).unwrap_or_else(|e| {
        eprintln!("could not connect to {addr}: {e}");
        process::exit(1);
    });
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut send = |line: &str| -> io::Result<String> {
        writeln!(writer, "{line}")?;
        let mut response = String::new();
        reader.read_line(&mut response)?;
        Ok(response.trim_end().to_string())
    };

    if !args.is_empty() {
        let response = send(&args.join(" "))?;
        println!("{response}");
        if response.starts_with("ERR") {
            process::exit(1);
        }
        return Ok(());
    }
    for line in io::stdin().lock().lines() {
        println!("{}", send(&line?)?);
    }
    Ok(())
}
