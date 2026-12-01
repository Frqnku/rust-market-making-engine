//! Message transport seam. Production uses WebSocket over TLS; tests drive the
//! source through a controlled in-memory implementation.

use std::fmt;
use std::future::Future;

pub use tokio_tungstenite::tungstenite::Utf8Bytes;

/// One complete inbound WebSocket message.
#[derive(Debug)]
pub enum Frame {
    /// UTF-8 text sharing the transport read buffer.
    Text(Utf8Bytes),
    Binary,
    /// Control ping. The transport answers it.
    Ping,
    Pong,
    Close,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransportError {
    Closed,
    /// A frame or message exceeded the configured byte budget.
    TooLarge,
    /// The peer violated the WebSocket protocol.
    Protocol(String),
    Io(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("connection closed"),
            Self::TooLarge => f.write_str("message exceeds the size limit"),
            Self::Protocol(detail) => write!(f, "protocol violation: {detail}"),
            Self::Io(detail) => write!(f, "transport I/O failed: {detail}"),
        }
    }
}

impl std::error::Error for TransportError {}

pub trait Connector: Send {
    type Connection: Connection;

    fn connect(&mut self) -> impl Future<Output = Result<Self::Connection, TransportError>> + Send;
}

pub trait Connection: Send {
    fn send_text(
        &mut self,
        text: Utf8Bytes,
    ) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Waits for the next message. Dropping the future must not lose data.
    fn next_frame(&mut self) -> impl Future<Output = Result<Frame, TransportError>> + Send;

    /// Best-effort closing handshake. The caller bounds its duration.
    fn close(&mut self) -> impl Future<Output = ()> + Send;
}
