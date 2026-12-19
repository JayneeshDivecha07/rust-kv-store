mod common;

use common::TempDir;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(dir: &TempDir, port: u16) -> Server {
    let child = Command::new(env!("CARGO_BIN_EXE_kvs-server"))
        .args([
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--dir",
            dir.0.to_str().unwrap(),
        ])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    Server(child)
}

fn session(port: u16, lines: &[&str]) -> Vec<String> {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    lines
        .iter()
        .map(|line| {
            writeln!(writer, "{line}").unwrap();
            let mut response = String::new();
            reader.read_line(&mut response).unwrap();
            response.trim_end().to_string()
        })
        .collect()
}

#[test]
fn serves_requests_and_survives_being_killed() {
    let dir = TempDir::new();
    {
        let _server = start(&dir, 47_311);
        let responses = session(
            47_311,
            &[
                "SET city Leicester",
                "GET city",
                "GET nope",
                "DEL city",
                "DEL city",
                "SET lang Rust",
                "COUNT",
                "FLY",
            ],
        );
        assert_eq!(
            responses,
            [
                "OK",
                "VALUE Leicester",
                "NIL",
                "1",
                "0",
                "OK",
                "1",
                "ERR unknown command FLY"
            ]
        );
    } // server process is killed here (SIGKILL, no clean shutdown)

    let _server = start(&dir, 47_312);
    assert_eq!(
        session(47_312, &["GET lang", "GET city"]),
        ["VALUE Rust", "NIL"]
    );
}

#[test]
fn many_clients_at_once() {
    let dir = TempDir::new();
    let _server = start(&dir, 47_313);
    let clients: Vec<_> = (0..8)
        .map(|c| {
            std::thread::spawn(move || {
                for i in 0..50 {
                    let r = session(
                        47_313,
                        &[&format!("SET c{c}-{i} v{i}"), &format!("GET c{c}-{i}")],
                    );
                    assert_eq!(r, ["OK".to_string(), format!("VALUE v{i}")]);
                }
            })
        })
        .collect();
    for c in clients {
        c.join().unwrap();
    }
    assert_eq!(session(47_313, &["COUNT"]), ["400"]);
}
