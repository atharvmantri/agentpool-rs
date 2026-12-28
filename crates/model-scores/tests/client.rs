#![cfg(feature = "client")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use flate2::{Compression, write::GzEncoder};
use model_scores::{Client, Error};

const JSON: &str = include_str!("models.json");

/// Answers one request after the other with these, compressed, and tells the head of each.
fn server(answers: Vec<(u16, &'static str)>) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/models", listener.local_addr().unwrap());
    let (tx, asked) = channel();
    std::thread::spawn(move || {
        for (status, body) in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let lines = BufReader::new(&stream).lines().map_while(Result::ok);
            let head: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
            let _ = tx.send(head.join("\n").to_lowercase());
            let mut gz = GzEncoder::new(Vec::new(), Compression::default());
            gz.write_all(body.as_bytes()).unwrap();
            let body = gz.finish().unwrap();
            let length = body.len();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-encoding: gzip\r\ncontent-length: {length}\r\n\
                 connection: close\r\n\r\n"
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    (url, asked)
}

#[test]
fn asks_again_only_when_the_copy_is_old() {
    let folder = tempfile::tempdir().unwrap();
    // With enough models behind them that were not measured, those of the file have a speed.
    let without = (0..20).map(|n| format!(r#",{{"id": "without/{n:02}"}}"#));
    let end = JSON.trim_end().strip_suffix("]\n}").unwrap().trim_end();
    let list = format!("{end}{}]}}", without.collect::<String>());
    let list: &str = list.leak();
    let (url, asked) = server(vec![(200, list), (200, list), (500, "")]);
    let client = Client::new(folder.path().join("made")).with_url(url);
    let first = client.load().unwrap();
    let opus = first.find("claude-opus-5-6").unwrap();
    assert!(opus.coding_agent().is_some() && opus.faster_than_percent.is_some());
    let head = asked.recv().unwrap();
    assert!(head.contains("accept-encoding: gzip"), "{head}");
    assert!(head.contains("user-agent: ureq/"), "{head}");

    // Recent: nobody is asked, and the copy has all that was read.
    let copy = client.load().unwrap();
    assert!(asked.try_recv().is_err());
    assert!(copy.models().eq(first.models()));

    let old = client.with_max_age(Duration::ZERO);
    assert!(!old.load().unwrap().is_outdated());
    asked.recv().unwrap();
    // An error, and then nobody there: the old copy is still good.
    for _ in 0..2 {
        let old = old.load().unwrap();
        assert!(old.is_outdated() && old.models().eq(first.models()));
    }
}

#[test]
fn a_copy_that_is_none_is_replaced() {
    for broken in ["", "[{\"id\":", "{\"data\":[]}", "[]"] {
        let folder = tempfile::tempdir().unwrap();
        let copy = folder.path().join("model-benchmarks.json");
        std::fs::write(&copy, broken).unwrap();
        let (url, _asked) = server(vec![(200, JSON)]);
        let client = Client::new(folder.path()).with_url(url);
        assert!(client.load().unwrap().find("claude-opus-5-6").is_some());
        assert!(client.load().unwrap().find("claude-opus-5-6").is_some());
        // Nothing is left of writing it.
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}

#[test]
fn without_a_copy_an_error_is_one() {
    let folder = tempfile::tempdir().unwrap();
    let (url, _asked) = server(vec![(500, ""), (200, "{\"error\": \"no\"}")]);
    let client = Client::new(folder.path().join("made")).with_url(url);
    assert!(matches!(client.load(), Err(Error::Status(500))));
    assert!(matches!(client.load(), Err(Error::Json(_))));
    assert!(matches!(client.load(), Err(Error::Http(_))));
    assert!(!folder.path().join("made").exists());
}
