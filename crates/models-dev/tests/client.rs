#![cfg(feature = "client")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use models_dev::{Client, Error};

const JSON: &str = include_str!("catalog.json");

/// Answers one request after the other with these, and tells the `If-None-Match` of each.
fn server(answers: Vec<(u16, &'static str)>) -> (String, Receiver<Option<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api.json", listener.local_addr().unwrap());
    let (tx, asked) = channel();
    std::thread::spawn(move || {
        for (status, body) in answers {
            let (stream, _) = listener.accept().unwrap();
            let lines = BufReader::new(&stream).lines().map_while(Result::ok);
            let head: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
            let etag = head.iter().find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                name.eq_ignore_ascii_case("if-none-match")
                    .then(|| value.to_owned())
            });
            let length = body.len();
            write!(
                &stream,
                "HTTP/1.1 {status} X\r\netag: \"v1\"\r\ncontent-length: {length}\r\n\
                 connection: close\r\n\r\n{body}"
            )
            .unwrap();
            tx.send(etag).unwrap();
        }
    });
    (url, asked)
}

#[test]
fn asks_again_only_for_what_has_changed() {
    let folder = tempfile::tempdir().unwrap();
    let (url, asked) = server(vec![(200, JSON), (304, ""), (500, "")]);
    let client = Client::new(folder.path().join("made")).with_url(url);
    assert!(client.load().unwrap().find("gpt-6-sol").is_some());
    assert_eq!(asked.recv().unwrap(), None);

    // Recent: nobody is asked.
    client.load().unwrap();
    assert!(asked.try_recv().is_err());

    let old = client.clone().with_max_age(Duration::ZERO);
    let unchanged = old.load().unwrap();
    assert!(unchanged.find("gpt-6-sol").is_some() && !unchanged.is_outdated());
    assert_eq!(asked.recv().unwrap().as_deref(), Some("\"v1\""));
    // An error, and then nobody there: the old copy is still good.
    assert!(old.load().unwrap().find("gpt-6-sol").is_some());
    asked.recv().unwrap();
    let offline = old.load().unwrap();
    assert!(offline.find("gpt-6-sol").is_some() && offline.is_outdated());
}

#[test]
fn without_a_copy_an_error_is_one() {
    let folder = tempfile::tempdir().unwrap();
    let (url, _asked) = server(vec![(500, ""), (200, "<html>")]);
    let client = Client::new(folder.path()).with_url(url);
    assert!(matches!(client.load(), Err(Error::Status(500))));
    assert!(matches!(client.load(), Err(Error::Json(_))));
    assert!(matches!(client.load(), Err(Error::Http(_))));
}
