//! WebSocket transport restricted to public Testnet or the local host.

use crate::transport::{Connection, Connector, Frame, TransportError, Utf8Bytes};
use futures_util::{SinkExt, StreamExt};
use rustls::{ClientConfig, RootCertStore};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{
    Connector as TlsMode, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
};

pub const TESTNET_WS_URL: &str = "wss://api.hyperliquid-testnet.xyz/ws";
/// Outbound traffic is a subscription and heartbeats.
const MAX_WRITE_BUFFER_BYTES: usize = 16 * 1_024;

#[derive(Clone)]
pub struct WebSocketConnector {
    url: String,
    tls: Option<Arc<ClientConfig>>,
    max_message_bytes: usize,
}

impl WebSocketConnector {
    /// TLS with certificate and host name validation against the bundled
    /// public roots. The destination cannot be configured.
    pub fn testnet(max_message_bytes: usize) -> Result<Self, TransportError> {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| TransportError::Protocol(error.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            url: TESTNET_WS_URL.to_owned(),
            tls: Some(Arc::new(tls)),
            max_message_bytes,
        })
    }

    /// Plain WebSocket on this host, for local fixtures.
    pub fn loopback(address: SocketAddr, max_message_bytes: usize) -> Result<Self, TransportError> {
        if !address.ip().is_loopback() {
            return Err(TransportError::Io(
                "only loopback fixtures may bypass Testnet".into(),
            ));
        }
        Ok(Self {
            url: format!("ws://{address}/ws"),
            tls: None,
            max_message_bytes,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    fn config(&self) -> WebSocketConfig {
        // The frame limit is checked on the frame header, before the payload
        // buffer is reserved. The message limit bounds fragmented messages.
        WebSocketConfig::default()
            .max_frame_size(Some(self.max_message_bytes))
            .max_message_size(Some(self.max_message_bytes))
            .write_buffer_size(0)
            .max_write_buffer_size(MAX_WRITE_BUFFER_BYTES)
    }
}

pub struct WebSocketConnection {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

fn transport_error(error: WsError) -> TransportError {
    match error {
        WsError::ConnectionClosed
        | WsError::AlreadyClosed
        | WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => TransportError::Closed,
        WsError::Capacity(_) => TransportError::TooLarge,
        WsError::Protocol(detail) => TransportError::Protocol(detail.to_string()),
        WsError::Utf8(detail) => TransportError::Protocol(detail),
        other => TransportError::Io(other.to_string()),
    }
}

impl Connector for WebSocketConnector {
    type Connection = WebSocketConnection;

    async fn connect(&mut self) -> Result<WebSocketConnection, TransportError> {
        let mode = self
            .tls
            .as_ref()
            .map_or(TlsMode::Plain, |tls| TlsMode::Rustls(Arc::clone(tls)));
        // `true` disables Nagle's algorithm. Redirects are not followed.
        let (stream, _response) =
            connect_async_tls_with_config(self.url.as_str(), Some(self.config()), true, Some(mode))
                .await
                .map_err(transport_error)?;
        Ok(WebSocketConnection { stream })
    }
}

impl Connection for WebSocketConnection {
    async fn send_text(&mut self, text: Utf8Bytes) -> Result<(), TransportError> {
        self.stream
            .send(Message::Text(text))
            .await
            .map_err(transport_error)
    }

    async fn next_frame(&mut self) -> Result<Frame, TransportError> {
        match self.stream.next().await {
            None => Err(TransportError::Closed),
            Some(Err(error)) => Err(transport_error(error)),
            Some(Ok(message)) => Ok(match message {
                Message::Text(text) => Frame::Text(text),
                Message::Binary(_) => Frame::Binary,
                Message::Ping(_) => Frame::Ping,
                Message::Pong(_) => Frame::Pong,
                Message::Close(_) => Frame::Close,
                // Raw frames are only produced for writing.
                Message::Frame(_) => {
                    return Err(TransportError::Protocol("unexpected raw frame".into()));
                }
            }),
        }
    }

    async fn close(&mut self) {
        // A peer that already closed makes this fail, which needs no action.
        let _ = self.stream.close(None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{TESTNET_WS_URL, WebSocketConnector};

    #[test]
    fn destinations_are_testnet_or_loopback_only() {
        let testnet = WebSocketConnector::testnet(1_024).expect("TLS configuration");
        assert_eq!(testnet.url(), TESTNET_WS_URL);
        assert!(testnet.tls.is_some());
        assert!(WebSocketConnector::loopback("[::1]:9".parse().expect("address"), 1_024).is_ok());
        assert!(
            WebSocketConnector::loopback("192.0.2.1:9".parse().expect("address"), 1_024).is_err()
        );
    }
}
