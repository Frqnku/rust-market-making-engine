//! Protected transport for correlated, single-action Testnet requests.

use crate::exchange::{
    Action, MAX_REPLY_BYTES, ResponseEvidence, SignedAction, TESTNET_EXCHANGE_URL, WalletAddress,
};
use mm_engine::VenueAttestation;
use std::io;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_REQUEST_BYTES: usize = 4096;

/// A future qualified venue writer must supply this token at final handoff.
/// Lot 08-B has no issuer. Simulated handoffs and raw signatures cannot be
/// converted into this token. The signed body is consumed with the token.
///
/// ```compile_fail
/// fn wrong(transport: &mut mm_hyperliquid::signed_transport::TestnetTransport,
///          action: mm_hyperliquid::exchange::SignedAction) {
///     transport.submit(action);
/// }
/// ```
#[must_use]
pub struct VenueExecutionPermit {
    _attestation: VenueAttestation,
    action: Action,
    signed: SignedAction,
    signer: WalletAddress,
    nonce: u64,
    expires_after: u64,
    correlation: Correlation,
    lane: Lane,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lane {
    Ordinary,
    Emergency,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Correlation {
    pub client: mm_domain::ClientOrderId,
    pub request: Option<mm_domain::RequestId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    NotSubmitted,
    PossiblySubmitted,
    RateLimited,
    Malformed,
    Venue(ResponseEvidence),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Receipt {
    pub correlation: Correlation,
    pub outcome: Outcome,
}

/// One caller and one pooled blocking connection. Compose separate owners on
/// ordinary and emergency workers so their connection state is independent.
pub struct TestnetTransport(HttpRoute);

impl TestnetTransport {
    pub fn new(timeout: Duration) -> io::Result<Self> {
        Ok(Self(HttpRoute::new(TESTNET_EXCHANGE_URL, true, timeout)?))
    }

    pub fn submit(&mut self, permit: VenueExecutionPermit) -> Receipt {
        let VenueExecutionPermit {
            action,
            signed,
            signer,
            nonce,
            expires_after,
            correlation,
            ..
        } = permit;
        let outcome = if signed.signer() == signer
            && signed.matches(&action, nonce, expires_after)
            && SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|now| now.as_millis() < u128::from(expires_after))
        {
            self.0.send(&action, &signed)
        } else {
            Outcome::NotSubmitted
        };
        Receipt {
            correlation,
            outcome,
        }
    }
}

/// Each lane has one in-flight request plus one queued request and one owned
/// connection pool. A worker executes each admitted request once.
pub struct TestnetWorkers {
    ordinary: Worker<VenueExecutionPermit, Receipt>,
    emergency: Worker<VenueExecutionPermit, Receipt>,
}

impl TestnetWorkers {
    pub fn start(timeout: Duration) -> io::Result<Self> {
        let mut ordinary = TestnetTransport::new(timeout)?;
        let mut emergency = TestnetTransport::new(timeout)?;
        Ok(Self {
            ordinary: Worker::start("testnet-ordinary", move |permit| ordinary.submit(permit))?,
            emergency: Worker::start("testnet-emergency", move |permit| emergency.submit(permit))?,
        })
    }

    pub fn try_submit(&self, permit: VenueExecutionPermit) -> Result<PendingResponse, Refused> {
        let correlation = permit.correlation;
        let worker = match permit.lane {
            Lane::Ordinary => &self.ordinary,
            Lane::Emergency => &self.emergency,
        };
        worker
            .try_send(permit)
            .map(WorkerResponse)
            .map(PendingResponse)
            .map_err(|reason| Refused {
                correlation,
                reason,
            })
    }

    pub fn shutdown(self) -> Result<(), QueueError> {
        let Self {
            mut ordinary,
            mut emergency,
        } = self;
        let ordinary_result = ordinary.close();
        let emergency_result = emergency.close();
        ordinary_result.and(emergency_result)
    }
}

/// Independent bounded transport lanes for offline delivery adapters. This
/// shares the worker contract used by the sealed Testnet transport.
pub struct ProtectedWorkers<T, R> {
    ordinary: Worker<T, R>,
    emergency: Worker<T, R>,
}

impl<T: Send + 'static, R: Send + 'static> ProtectedWorkers<T, R> {
    pub fn start(
        ordinary: impl FnMut(T) -> R + Send + 'static,
        emergency: impl FnMut(T) -> R + Send + 'static,
        changed: impl Fn() + Send + Clone + 'static,
    ) -> io::Result<Self> {
        Ok(Self {
            ordinary: Worker::start_waking("simulation-ordinary", ordinary, changed.clone())?,
            emergency: Worker::start_waking("simulation-emergency", emergency, changed)?,
        })
    }

    pub fn try_submit(&self, emergency: bool, value: T) -> Result<WorkerResponse<R>, QueueError> {
        let worker = if emergency {
            &self.emergency
        } else {
            &self.ordinary
        };
        worker.try_send(value).map(WorkerResponse)
    }
}

pub struct WorkerResponse<R>(Receiver<R>);

impl<R> WorkerResponse<R> {
    pub fn poll(&self) -> Result<Option<R>, QueueError> {
        match self.0.try_recv() {
            Ok(value) => Ok(Some(value)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(QueueError::Stopped),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueError {
    Full,
    Stopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Refused {
    pub correlation: Correlation,
    pub reason: QueueError,
}

#[must_use]
pub struct PendingResponse(WorkerResponse<Receipt>);

impl PendingResponse {
    pub fn poll(&self) -> Result<Option<Receipt>, QueueError> {
        self.0.poll()
    }
}

struct Work<T, R>(T, SyncSender<R>);

struct Worker<T, R> {
    input: Option<SyncSender<Work<T, R>>>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Send + 'static, R: Send + 'static> Worker<T, R> {
    fn start(name: &str, deliver: impl FnMut(T) -> R + Send + 'static) -> io::Result<Self> {
        Self::start_waking(name, deliver, || {})
    }

    fn start_waking(
        name: &str,
        mut deliver: impl FnMut(T) -> R + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let (input, commands) = mpsc::sync_channel::<Work<T, R>>(1);
        let thread = thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(Work(command, reply)) = commands.recv() {
                let _ = reply.send(deliver(command));
                changed();
            }
        })?;
        Ok(Self {
            input: Some(input),
            thread: Some(thread),
        })
    }

    fn try_send(&self, request: T) -> Result<Receiver<R>, QueueError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.input
            .as_ref()
            .ok_or(QueueError::Stopped)?
            .try_send(Work(request, reply))
            .map_err(|error| match error {
                TrySendError::Full(_) => QueueError::Full,
                TrySendError::Disconnected(_) => QueueError::Stopped,
            })?;
        Ok(result)
    }
}

impl<T, R> Worker<T, R> {
    fn close(&mut self) -> Result<(), QueueError> {
        self.input.take();
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| QueueError::Stopped)?;
        }
        Ok(())
    }
}

impl<T, R> Drop for Worker<T, R> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

struct HttpRoute {
    agent: ureq::Agent,
    endpoint: String,
}

impl HttpRoute {
    fn new(endpoint: &str, https_only: bool, timeout: Duration) -> io::Result<Self> {
        if timeout.is_zero() || timeout > Duration::from_secs(30) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(timeout))
                .max_idle_connections(1)
                .max_idle_connections_per_host(1)
                .max_redirects(0)
                .max_redirects_will_error(false)
                .https_only(https_only)
                .http_status_as_error(false)
                .proxy(None)
                .build()
                .into(),
            endpoint: endpoint.into(),
        })
    }

    fn send(&mut self, action: &Action, signed: &SignedAction) -> Outcome {
        if signed.as_bytes().len() > MAX_REQUEST_BYTES {
            return Outcome::NotSubmitted;
        }
        let Ok(mut response) = self
            .agent
            .post(&self.endpoint)
            .header("Content-Type", "application/json")
            .send(signed.as_bytes())
        else {
            return Outcome::PossiblySubmitted;
        };
        match response.status().as_u16() {
            429 => return Outcome::RateLimited,
            200 => {}
            _ => return Outcome::PossiblySubmitted,
        }
        let bytes = match response
            .body_mut()
            .with_config()
            .limit(MAX_REPLY_BYTES as u64)
            .read_to_vec()
        {
            Ok(bytes) => bytes,
            Err(ureq::Error::BodyExceedsLimit(_)) => return Outcome::Malformed,
            Err(_) => return Outcome::PossiblySubmitted,
        };
        action
            .decode_response(&bytes)
            .map_or(Outcome::Malformed, Outcome::Venue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InstrumentMetadata;
    use crate::exchange::{BtcActions, PERP_MIN_ORDER_NOTIONAL, TestnetSigner, TestnetSigning};
    use mm_domain::{ClientOrderId, InstrumentId, OrderParams, Price, Quantity, Side};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn signed_http_outcomes_are_classified_with_no_retry_or_redirect() {
        let instrument = InstrumentId::new(1).unwrap();
        let action = BtcActions::new(
            &InstrumentMetadata {
                symbol: "BTC".into(),
                asset_index: 3,
                size_decimals: 5,
                universe_len: 4,
                response_bytes: 0,
                response_fingerprint: 0,
            },
            instrument,
            PERP_MIN_ORDER_NOTIONAL,
            500,
        )
        .unwrap()
        .place(
            instrument,
            ClientOrderId::from_u128((1u128 << 64) | 1),
            OrderParams {
                side: Side::Buy,
                price: Price::from_atoms(100_000 * Price::SCALE).unwrap(),
                quantity: Quantity::from_atoms(300),
            },
            false,
        )
        .unwrap();
        let account = WalletAddress::parse("0x0101010101010101010101010101010101010101").unwrap();
        let signer = WalletAddress::parse("0x7e5f4552091a69125d5dfcb7b8c2659029395bdf").unwrap();
        let signer =
            TestnetSigner::read_from(format!("{:064x}", 1).as_bytes(), account, signer).unwrap();
        let signed = signer
            .sign(TestnetSigning::testnet(), &action, 1, 2)
            .unwrap();
        let rejection = r#"{"status":"ok","response":{"type":"order","data":{"statuses":[{"error":"Insufficient margin to place order."}]}}}"#;
        for (status, body, expected) in [
            (
                "200 OK",
                rejection.to_owned(),
                Outcome::Venue(ResponseEvidence::PlacementRejected),
            ),
            ("200 OK", "broken".into(), Outcome::Malformed),
            (
                "200 OK",
                " ".repeat(MAX_REPLY_BYTES + 1),
                Outcome::Malformed,
            ),
            ("429 Too Many Requests", String::new(), Outcome::RateLimited),
            (
                "307 Temporary Redirect",
                String::new(),
                Outcome::PossiblySubmitted,
            ),
            ("", String::new(), Outcome::PossiblySubmitted),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}/exchange", listener.local_addr().unwrap());
            let mut route = HttpRoute::new(&endpoint, false, Duration::from_secs(2)).unwrap();
            thread::scope(|scope| {
                let expected_body = signed.as_bytes();
                let server = scope.spawn(move || {
                    let (mut client, _) = listener.accept().unwrap();
                    client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut request = BufReader::new(&mut client);
                    let mut line = String::new();
                    request.read_line(&mut line).unwrap();
                    assert_eq!(line, "POST /exchange HTTP/1.1\r\n");
                    loop {
                        line.clear();
                        assert_ne!(request.read_line(&mut line).unwrap(), 0);
                        if line == "\r\n" { break; }
                    }
                    let mut received = vec![0; expected_body.len()];
                    request.read_exact(&mut received).unwrap();
                    assert!(received == expected_body);
                    if !status.is_empty() {
                        let reply = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nLocation: /unexpected\r\nConnection: close\r\n\r\n{body}", body.len());
                        let _ = client.write_all(reply.as_bytes());
                    }
                });
                assert_eq!(route.send(&action, &signed), expected);
                server.join().unwrap();
            });
        }
    }

    #[test]
    fn emergency_queue_proceeds_while_ordinary_transport_is_saturated() {
        let (entered, ordinary_active) = mpsc::sync_channel(1);
        let (release, blocker) = mpsc::sync_channel(1);
        let ordinary = Worker::start("ordinary-test", move |value| {
            if value == 1 {
                entered.send(()).unwrap();
                blocker.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            value
        })
        .unwrap();
        let emergency = Worker::start("emergency-test", |value| value).unwrap();
        let first = ordinary.try_send(1).unwrap();
        ordinary_active
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let queued = ordinary.try_send(2).unwrap();
        assert_eq!(ordinary.try_send(3).err(), Some(QueueError::Full));
        let priority = emergency.try_send(4).unwrap();
        assert_eq!(priority.recv_timeout(Duration::from_secs(2)).unwrap(), 4);
        assert_eq!(first.try_recv(), Err(TryRecvError::Empty));
        release.send(()).unwrap();
        assert_eq!(first.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
        assert_eq!(queued.recv_timeout(Duration::from_secs(2)).unwrap(), 2);
    }
}
