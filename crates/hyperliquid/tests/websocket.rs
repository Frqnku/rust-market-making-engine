//! The real WebSocket transport against an in-process loopback server.

mod support;

use futures_util::{SinkExt, StreamExt};
use mm_engine::{CaptureMessage, FeedEvent, GenerationEndReason};
use mm_hyperliquid::{
    Connection, Connector, FeedGate, FeedStats, Frame, MarketDataSource, RandomJitter,
    SourceOutputs, SourceStatus, SystemWallClock, TransportError, WallClock, WebSocketConnector,
};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use support::{PONG, TestClock, ack, book, btc_config, btc_metadata};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::frame::Frame as RawFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{Data, OpCode};
use tokio_tungstenite::{WebSocketStream, accept_async};

const LIMIT: usize = 256 * 1_024;
const PATIENCE: Duration = Duration::from_secs(10);

type Server = WebSocketStream<TcpStream>;

/// Accepts one WebSocket connection and runs the script on it.
async fn serve<F, Fut>(script: F) -> (SocketAddr, tokio::task::JoinHandle<()>)
where
    F: FnOnce(Server) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        script(accept_async(stream).await.expect("handshake")).await;
    });
    (address, task)
}

/// Holds the connection open until the client goes away.
async fn linger(mut server: Server) {
    while let Some(Ok(_)) = server.next().await {}
}

async fn connect(address: SocketAddr) -> mm_hyperliquid::WebSocketConnection {
    let mut connector = WebSocketConnector::loopback(address, LIMIT).expect("loopback");
    connector.connect().await.expect("connect")
}

async fn next(
    connection: &mut mm_hyperliquid::WebSocketConnection,
) -> Result<Frame, TransportError> {
    timeout(PATIENCE, connection.next_frame())
        .await
        .expect("frame in time")
}

#[tokio::test]
async fn exchanges_text_in_both_directions() {
    let (address, server) = serve(|mut server| async move {
        let request = server.next().await.expect("request").expect("frame");
        assert_eq!(request.to_text().expect("text"), "hello");
        server.send(Message::text("world")).await.expect("send");
        linger(server).await;
    })
    .await;
    let mut connection = connect(address).await;
    connection.send_text("hello".into()).await.expect("send");
    assert!(matches!(next(&mut connection).await, Ok(Frame::Text(text)) if text == "world"));
    connection.close().await;
    drop(connection);
    timeout(PATIENCE, server)
        .await
        .expect("in time")
        .expect("server");
}

#[tokio::test]
async fn a_message_at_the_limit_passes_and_one_byte_more_fails() {
    let (address, _server) = serve(|mut server| async move {
        for size in [LIMIT, LIMIT + 1] {
            server
                .send(Message::text("a".repeat(size)))
                .await
                .expect("send");
        }
        linger(server).await;
    })
    .await;
    let mut connection = connect(address).await;
    assert!(matches!(next(&mut connection).await, Ok(Frame::Text(t)) if t.len() == LIMIT));
    assert!(matches!(
        next(&mut connection).await,
        Err(TransportError::TooLarge)
    ));
}

#[tokio::test]
async fn an_oversize_frame_header_is_rejected_before_its_payload() {
    // A raw server announces a 1 GiB frame and sends none of it.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_async(stream).await.expect("handshake");
        let mut header = vec![0x81, 127];
        header.extend_from_slice(&(1u64 << 30).to_be_bytes());
        socket.get_mut().write_all(&header).await.expect("header");
        let mut sink = [0; 64];
        let _ = socket.get_mut().read(&mut sink).await;
    });
    let mut connection = connect(address).await;
    assert!(matches!(
        next(&mut connection).await,
        Err(TransportError::TooLarge)
    ));
    drop(connection);
    timeout(PATIENCE, server)
        .await
        .expect("in time")
        .expect("server");
}

#[tokio::test]
async fn a_fragmented_message_is_bounded_as_a_whole() {
    let (address, _server) = serve(|mut server| async move {
        let part = vec![b'a'; LIMIT / 2 + 1];
        let first = RawFrame::message(part.clone(), OpCode::Data(Data::Text), false);
        let last = RawFrame::message(part, OpCode::Data(Data::Continue), true);
        for frame in [first, last] {
            server.send(Message::Frame(frame)).await.expect("send");
        }
        linger(server).await;
    })
    .await;
    let mut connection = connect(address).await;
    assert!(matches!(
        next(&mut connection).await,
        Err(TransportError::TooLarge)
    ));
}

#[tokio::test]
async fn control_pings_are_answered_and_close_is_surfaced() {
    let (address, server) = serve(|mut server| async move {
        server
            .send(Message::Ping("beat".into()))
            .await
            .expect("ping");
        let reply = server.next().await.expect("reply").expect("frame");
        assert!(matches!(reply, Message::Pong(data) if data == "beat"));
        server.close(None).await.expect("close");
        linger(server).await;
    })
    .await;
    let mut connection = connect(address).await;
    assert!(matches!(next(&mut connection).await, Ok(Frame::Ping)));
    // Reading again flushes the queued pong, then observes the close.
    assert!(matches!(next(&mut connection).await, Ok(Frame::Close)));
    assert!(matches!(
        next(&mut connection).await,
        Err(TransportError::Closed)
    ));
    timeout(PATIENCE, server)
        .await
        .expect("in time")
        .expect("server");
}

#[tokio::test]
async fn an_abrupt_disconnect_is_a_closed_transport() {
    let (address, _server) = serve(|server| async move { drop(server) }).await;
    let mut connection = connect(address).await;
    assert!(matches!(
        next(&mut connection).await,
        Err(TransportError::Closed)
    ));
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut request = [0; 1_024];
        let _ = stream.read(&mut request).await.expect("request");
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: ws://{address}/other\r\nContent-Length: 0\r\n\r\n"
        );
        stream
            .write_all(response.as_bytes())
            .await
            .expect("respond");
        // A followed redirect would open a second connection.
        assert!(
            timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err()
        );
    });
    let mut connector = WebSocketConnector::loopback(address, LIMIT).expect("loopback");
    assert!(connector.connect().await.is_err());
    timeout(PATIENCE, server)
        .await
        .expect("in time")
        .expect("server");
}

#[tokio::test]
async fn the_source_runs_over_a_real_socket() {
    let (address, server) = serve(|mut server| async move {
        let subscribe = server.next().await.expect("request").expect("frame");
        assert!(subscribe.to_text().expect("text").contains("l2Book"));
        server
            .send(Message::text(ack("BTC", false)))
            .await
            .expect("ack");
        let now = SystemWallClock.unix_millis().expect("clock").get();
        server
            .send(Message::text(book(now, 1)))
            .await
            .expect("book");
        server.send(Message::text(PONG)).await.expect("pong");
        server
            .send(Message::text("x".repeat(LIMIT + 1)))
            .await
            .expect("oversize");
        linger(server).await;
    })
    .await;
    let (market_sender, mut market) = mpsc::channel(8);
    let (capture_sender, mut capture) = mpsc::channel(8);
    let (stop, stop_receiver) = watch::channel(false);
    let gate = FeedGate::new();
    let stats = Arc::new(FeedStats::default());
    let source = MarketDataSource::new(
        btc_config(),
        btc_metadata(),
        WebSocketConnector::loopback(address, LIMIT).expect("loopback"),
        TestClock(Instant::now()),
        SystemWallClock,
        RandomJitter::from_seed(1),
        SourceOutputs {
            market: market_sender,
            capture: capture_sender,
            gate: gate.clone(),
            stats: Arc::clone(&stats),
            status: watch::Sender::new(SourceStatus::default()),
        },
    )
    .expect("source");
    let source = tokio::spawn(source.run(stop_receiver));

    let update = timeout(PATIENCE, market.recv())
        .await
        .expect("in time")
        .expect("update");
    assert_eq!(update.sequence.get(), 1);
    let mut reason = None;
    while reason.is_none() {
        let message = timeout(PATIENCE, capture.recv())
            .await
            .expect("in time")
            .expect("record");
        if let CaptureMessage::Record(record) = message
            && let FeedEvent::GenerationEnded { reason: ended, .. } = record.event
        {
            reason = Some(ended);
        }
    }
    assert_eq!(reason, Some(GenerationEndReason::InvalidInput));
    assert_eq!(gate.state().current(), None);
    stop.send_replace(true);
    timeout(PATIENCE, source)
        .await
        .expect("in time")
        .expect("no panic")
        .expect("clean");
    timeout(PATIENCE, server)
        .await
        .expect("in time")
        .expect("server");
}
