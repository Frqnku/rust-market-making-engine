//! The metadata HTTP client against a loopback server.

use mm_hyperliquid::metadata::{MAX_METADATA_BYTES, REQUEST_BODY};
use mm_hyperliquid::{MetadataEndpoint, MetadataError, fetch_metadata};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(10);
const META: &str = include_str!("fixtures/meta_testnet.json");

/// Serves one request with a fixed response and returns the received request.
fn serve(status: &str, headers: &str, body: Vec<u8>) -> (MetadataEndpoint, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let endpoint =
        MetadataEndpoint::loopback(listener.local_addr().expect("address")).expect("loopback");
    let head = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let task = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("header");
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().expect("length");
            }
            request.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let mut payload = vec![0; length];
        reader.read_exact(&mut payload).expect("body");
        request.push_str(&String::from_utf8(payload).expect("utf-8"));
        let mut stream = reader.into_inner();
        // The client may stop reading once it hits its cap.
        let _ = stream
            .write_all(head.as_bytes())
            .and_then(|()| stream.write_all(&body));
        request
    });
    (endpoint, task)
}

#[test]
fn posts_the_meta_request_and_resolves_the_symbol() {
    let (endpoint, server) = serve("200 OK", "", META.into());
    let metadata = fetch_metadata(&endpoint, "BTC", DEADLINE).expect("metadata");
    assert_eq!(metadata.size_decimals, 5);
    let request = server.join().expect("server");
    assert!(request.starts_with("POST /info HTTP/1.1\r\n"), "{request}");
    assert!(
        request
            .to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    assert!(request.ends_with(REQUEST_BODY));
}

#[test]
fn non_success_statuses_and_redirects_fail() {
    for (status, headers, code) in [
        ("500 Internal Server Error", "", 500),
        ("429 Too Many Requests", "", 429),
        ("302 Found", "Location: http://127.0.0.1:9/info\r\n", 302),
        ("204 No Content", "", 204),
    ] {
        let (endpoint, server) = serve(status, headers, Vec::new());
        assert_eq!(
            fetch_metadata(&endpoint, "BTC", DEADLINE),
            Err(MetadataError::Status(code))
        );
        server.join().expect("server");
    }
}

#[test]
fn a_body_over_the_cap_is_rejected() {
    let size = usize::try_from(MAX_METADATA_BYTES).expect("fits") + 1;
    let (endpoint, server) = serve("200 OK", "", vec![b' '; size]);
    assert_eq!(
        fetch_metadata(&endpoint, "BTC", DEADLINE),
        Err(MetadataError::TooLarge)
    );
    server.join().expect("server");
}

#[test]
fn an_invalid_body_fails() {
    let (endpoint, server) = serve("200 OK", "", b"<html>".to_vec());
    assert!(matches!(
        fetch_metadata(&endpoint, "BTC", DEADLINE),
        Err(MetadataError::Decode(_))
    ));
    server.join().expect("server");
}

#[test]
fn an_unresponsive_server_hits_the_deadline() {
    // The connection is accepted by the OS backlog and never answered.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let endpoint =
        MetadataEndpoint::loopback(listener.local_addr().expect("address")).expect("loopback");
    assert!(matches!(
        fetch_metadata(&endpoint, "BTC", Duration::from_millis(200)),
        Err(MetadataError::Transport(_))
    ));
}
