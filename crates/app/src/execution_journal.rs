//! Framed, synchronous execution WAL. Call from the journal owner, outside
//! the market/risk hot path. Recovery validates the whole committed prefix
//! before an open file can issue new acknowledgements.

use crate::capture::crc32c::{Crc32c, checksum};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};

const MAGIC: &[u8; 8] = b"MMEXWAL\0";
const VERSION: u16 = 1;
const HEADER_BYTES: usize = 76;
const FRAME_BYTES: usize = 16;
const CRC_BYTES: usize = 4;
pub const MAX_RECORD_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub session: NonZeroU64,
    pub config_digest: [u8; 32],
    pub signer: [u8; 20],
}

impl Identity {
    fn encode(self) -> [u8; HEADER_BYTES] {
        let mut bytes = [0; HEADER_BYTES];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
        bytes[12..20].copy_from_slice(&self.session.get().to_le_bytes());
        bytes[20..52].copy_from_slice(&self.config_digest);
        bytes[52..72].copy_from_slice(&self.signer);
        let crc = checksum(&bytes[..72]);
        bytes[72..].copy_from_slice(&crc.to_le_bytes());
        bytes
    }

    fn verify(self, bytes: &[u8; HEADER_BYTES]) -> Result<(), Error> {
        if bytes[..8] != MAGIC[..] || read_u16(&bytes[8..10]) != VERSION {
            return Err(Error::Format);
        }
        if bytes[10..12] != [0; 2] || checksum(&bytes[..72]) != read_u32(&bytes[72..]) {
            return Err(Error::Corrupt(0));
        }
        if bytes != &self.encode() {
            return Err(Error::Identity);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Lane {
    Ordinary = 0,
    Emergency = 1,
    Control = 2,
}

impl Lane {
    fn decode(value: u8, sequence: u64) -> Result<Self, Error> {
        match value {
            0 => Ok(Self::Ordinary),
            1 => Ok(Self::Emergency),
            2 => Ok(Self::Control),
            _ => Err(Error::Corrupt(sequence)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Kind {
    Session = 1,
    Input = 2,
    Intent = 3,
    Handoff = 4,
    RetiredUnsent = 5,
    Response = 6,
    Lifecycle = 7,
    Fill = 8,
    Funding = 9,
    Account = 10,
    RiskTransition = 11,
    Halt = 12,
    Reconciliation = 13,
    Restatement = 14,
    WriterReconstruction = 15,
    Shutdown = 16,
    RecoveryComplete = 17,
    IdentityRange = 18,
}

impl Kind {
    fn decode(value: u8, sequence: u64) -> Result<Self, Error> {
        match value {
            1 => Ok(Self::Session),
            2 => Ok(Self::Input),
            3 => Ok(Self::Intent),
            4 => Ok(Self::Handoff),
            5 => Ok(Self::RetiredUnsent),
            6 => Ok(Self::Response),
            7 => Ok(Self::Lifecycle),
            8 => Ok(Self::Fill),
            9 => Ok(Self::Funding),
            10 => Ok(Self::Account),
            11 => Ok(Self::RiskTransition),
            12 => Ok(Self::Halt),
            13 => Ok(Self::Reconciliation),
            14 => Ok(Self::Restatement),
            15 => Ok(Self::WriterReconstruction),
            16 => Ok(Self::Shutdown),
            17 => Ok(Self::RecoveryComplete),
            18 => Ok(Self::IdentityRange),
            _ => Err(Error::Corrupt(sequence)),
        }
    }
}

/// Quotas include frame overhead. A full ordinary lane cannot consume
/// emergency or control capacity. These are logical limits on one device and
/// give no protection against physical storage failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    pub ordinary_bytes: u64,
    pub emergency_bytes: u64,
    pub control_bytes: u64,
    /// Part of `control_bytes` that only protected control records can use.
    pub protected_bytes: u64,
}

impl Limits {
    fn remaining(self) -> [u64; 3] {
        [
            self.ordinary_bytes,
            self.emergency_bytes,
            self.control_bytes,
        ]
    }
}

/// Logical admission class of a record. Emergency and protected records
/// cannot be refused because ordinary or general control traffic used bytes,
/// queue slots or reservations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Budget {
    /// Ordinary lane.
    Ordinary,
    /// Emergency lane. Protected.
    Emergency,
    /// Control lane, excluding the protected floor and the protected slot.
    Control,
    /// Control lane, including the protected floor: halt, revocation,
    /// recovery, retirement and shutdown records.
    Protected,
}

impl Budget {
    pub const fn lane(self) -> Lane {
        match self {
            Self::Ordinary => Lane::Ordinary,
            Self::Emergency => Lane::Emergency,
            Self::Control | Self::Protected => Lane::Control,
        }
    }

    pub const fn is_protected(self) -> bool {
        matches!(self, Self::Emergency | Self::Protected)
    }
}

/// Encoded size of one frame holding `payload` bytes.
pub const fn frame_bytes(payload: usize) -> u64 {
    (FRAME_BYTES + payload + CRC_BYTES) as u64
}

/// Follow-up records a lifecycle reservation holds, as payload upper bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lifecycle {
    pub marker: usize,
    pub response: usize,
    pub unsent: usize,
    /// Budget of the retirement record on the control lane.
    pub unsent_budget: Budget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Part {
    Marker = 0,
    Response = 1,
    Unsent = 2,
}

/// Bytes held for follow-up records of one admitted intent. Each part is
/// consumed by its record or released exactly once.
#[must_use]
#[derive(Debug)]
pub struct Reservation {
    owner: Arc<()>,
    parts: [Option<(Budget, u64)>; 3],
}

impl Reservation {
    pub fn holds(&self, part: Part) -> bool {
        self.parts[part as usize].is_some()
    }

    pub fn is_settled(&self) -> bool {
        self.parts.iter().all(Option::is_none)
    }

    /// Frame bytes still reserved on each lane.
    pub fn bytes(&self) -> [u64; 3] {
        let mut bytes = [0u64; 3];
        for (budget, amount) in self.parts.iter().flatten() {
            bytes[budget.lane() as usize] += amount;
        }
        bytes
    }
}

/// Logical byte accounting at admission. Used bytes include queued records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LedgerState {
    pub limits: [u64; 3],
    pub protected_floor: u64,
    pub used: [u64; 3],
    pub reserved: [u64; 3],
}

impl LedgerState {
    /// Bytes a record of this budget could still use, after reservations.
    pub fn available(&self, budget: Budget) -> u64 {
        let lane = budget.lane() as usize;
        let ceiling = if budget == Budget::Control {
            self.limits[lane] - self.protected_floor
        } else {
            self.limits[lane]
        };
        ceiling.saturating_sub(self.used[lane].saturating_add(self.reserved[lane]))
    }
}

struct Ledger {
    state: LedgerState,
}

impl Ledger {
    fn new(limits: Limits, used: [u64; 3]) -> Result<Self, Error> {
        let limits_array = limits.remaining();
        if limits.protected_bytes > limits.control_bytes
            || used
                .iter()
                .zip(limits_array)
                .any(|(used, limit)| *used > limit)
        {
            return Err(Error::Invariant("ledger limits"));
        }
        Ok(Self {
            state: LedgerState {
                limits: limits_array,
                protected_floor: limits.protected_bytes,
                used,
                reserved: [0; 3],
            },
        })
    }

    /// All-or-nothing check of frame-byte demands. Pure.
    fn check(&self, demands: &[(Budget, u64)]) -> Result<(), Error> {
        let mut extra = [0u64; 3];
        for &(budget, bytes) in demands {
            let lane = budget.lane() as usize;
            extra[lane] = extra[lane]
                .checked_add(bytes)
                .ok_or(Error::Invariant("ledger overflow"))?;
        }
        for &(budget, _) in demands {
            if extra[budget.lane() as usize] > self.state.available(budget) {
                return Err(Error::Quota(budget));
            }
        }
        Ok(())
    }

    fn charge_used(&mut self, budget: Budget, bytes: u64) -> Result<(), Error> {
        let lane = budget.lane() as usize;
        let used = self.state.used[lane]
            .checked_add(bytes)
            .ok_or(Error::Invariant("ledger overflow"))?;
        if used
            .checked_add(self.state.reserved[lane])
            .is_none_or(|total| total > self.state.limits[lane])
        {
            return Err(Error::Invariant("ledger over limit"));
        }
        self.state.used[lane] = used;
        Ok(())
    }

    fn reserve(&mut self, budget: Budget, bytes: u64) -> Result<(), Error> {
        let lane = budget.lane() as usize;
        let reserved = self.state.reserved[lane]
            .checked_add(bytes)
            .ok_or(Error::Invariant("ledger overflow"))?;
        if reserved
            .checked_add(self.state.used[lane])
            .is_none_or(|total| total > self.state.limits[lane])
        {
            return Err(Error::Invariant("ledger over limit"));
        }
        self.state.reserved[lane] = reserved;
        Ok(())
    }

    fn unreserve(&mut self, budget: Budget, bytes: u64) -> Result<(), Error> {
        let lane = budget.lane() as usize;
        self.state.reserved[lane] = self.state.reserved[lane]
            .checked_sub(bytes)
            .ok_or(Error::Invariant("reservation released twice"))?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Io(io::ErrorKind),
    Lock(io::ErrorKind),
    Format,
    Identity,
    Corrupt(u64),
    Incomplete(u64),
    Payload(u64),
    /// Direct `Journal::append` quota refusal.
    Full(Lane),
    /// Admission quota refusal. Recoverable, nothing queued, no ordinal used.
    Quota(Budget),
    /// Invalid request: oversized record.
    Length,
    Exhausted,
    /// The worker refused or failed an earlier record and writes nothing more.
    Faulted,
    /// Queue slots of this lane are occupied. Recoverable.
    Backpressure(Lane),
    WorkerStopped,
    /// Internal accounting or reservation misuse. Terminal for the writer.
    Invariant(&'static str),
}

impl Error {
    /// Expected logical refusals that leave the journal healthy.
    pub const fn is_admission_refusal(self) -> bool {
        matches!(self, Self::Quota(_) | Self::Backpressure(_))
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for Error {}

/// Proof that this file owner wrote and synchronized a particular record.
#[must_use]
pub struct Commit {
    owner: Arc<()>,
    sequence: u64,
    kind: Kind,
    lane: Lane,
    body: Arc<[u8]>,
}

impl Commit {
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn matches_record(&self, sequence: u64, kind: Kind, lane: Lane, body: &[u8]) -> bool {
        self.sequence == sequence && self.kind == kind && self.lane == lane && *self.body == *body
    }
}

pub struct Frame<'a> {
    pub sequence: u64,
    pub kind: Kind,
    pub lane: Lane,
    pub body: &'a [u8],
}

pub struct Journal {
    file: File,
    owner: Arc<()>,
    sequence: u64,
    limits: Limits,
    remaining: [u64; 3],
    faulted: bool,
}

impl Journal {
    pub(crate) const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Frame bytes written per lane.
    pub fn used(&self) -> [u64; 3] {
        let limits = self.limits.remaining();
        std::array::from_fn(|lane| limits[lane] - self.remaining[lane])
    }

    /// Explicit provisioning only. Reopen never creates or replaces a file.
    /// A caller must establish directory entry durability before enabling a
    /// network action. Unix syncs directory metadata here. Windows callers
    /// must qualify the pre-provisioned path separately.
    pub fn create(path: &Path, identity: Identity, limits: Limits) -> Result<Self, Error> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        lock(&file)?;
        file.write_all(&identity.encode())?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
            File::open(parent.unwrap_or_else(|| Path::new(".")))?.sync_all()?;
        }
        Ok(Self {
            file,
            owner: Arc::new(()),
            sequence: 0,
            limits,
            remaining: limits.remaining(),
            faulted: false,
        })
    }

    /// The replay callback must only update a quarantined candidate state.
    /// Any corruption or incomplete tail denies the whole open operation.
    pub fn reopen(
        path: &Path,
        identity: Identity,
        limits: Limits,
        mut replay: impl FnMut(Frame<'_>) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        lock(&file)?;
        let mut header = [0; HEADER_BYTES];
        read_part(&mut file, &mut header, 0, false)?;
        identity.verify(&header)?;
        let mut sequence = 0u64;
        let mut remaining = limits.remaining();
        let mut body = Vec::new();
        let mut header = [0; FRAME_BYTES];
        let mut crc = [0; CRC_BYTES];
        loop {
            let next = sequence.checked_add(1).ok_or(Error::Exhausted)?;
            if !read_part(&mut file, &mut header, next, true)? {
                break;
            }
            if read_u64(&header[..8]) != next || header[14..] != [0; 2] {
                return Err(Error::Corrupt(next));
            }
            let length = read_u32(&header[8..12]) as usize;
            if length > MAX_RECORD_BYTES {
                return Err(Error::Corrupt(next));
            }
            let kind = Kind::decode(header[12], next)?;
            let lane = Lane::decode(header[13], next)?;
            charge(&mut remaining, lane, length)?;
            body.resize(length, 0);
            read_part(&mut file, &mut body, next, false)?;
            read_part(&mut file, &mut crc, next, false)?;
            if frame_crc(&header, &body) != read_u32(&crc) {
                return Err(Error::Corrupt(next));
            }
            replay(Frame {
                sequence: next,
                kind,
                lane,
                body: &body,
            })?;
            sequence = next;
        }
        // A complete record can survive process loss even when the previous
        // owner did not receive sync success. Stabilize the verified prefix.
        file.sync_all()?;
        Ok(Self {
            file,
            owner: Arc::new(()),
            sequence,
            limits,
            remaining,
            faulted: false,
        })
    }

    pub fn append(&mut self, kind: Kind, lane: Lane, body: &[u8]) -> Result<Commit, Error> {
        self.append_record(kind, lane, body)
    }

    fn append_record(
        &mut self,
        kind: Kind,
        lane: Lane,
        body: impl AsRef<[u8]> + Into<Arc<[u8]>>,
    ) -> Result<Commit, Error> {
        self.append_with_hook(kind, lane, body, || {})
    }

    fn append_with_hook(
        &mut self,
        kind: Kind,
        lane: Lane,
        body: impl AsRef<[u8]> + Into<Arc<[u8]>>,
        before_sync: impl FnOnce(),
    ) -> Result<Commit, Error> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        let bytes = body.as_ref();
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(Error::Length);
        }
        let sequence = self.sequence.checked_add(1).ok_or(Error::Exhausted)?;
        charge(&mut self.remaining, lane, bytes.len())?;
        let mut header = [0; FRAME_BYTES];
        header[..8].copy_from_slice(&sequence.to_le_bytes());
        header[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        header[12] = kind as u8;
        header[13] = lane as u8;
        let crc = frame_crc(&header, bytes).to_le_bytes();
        let result = write_and_sync(&mut self.file, &header, bytes, &crc, before_sync);
        if let Err(error) = result {
            self.faulted = true;
            return Err(error.into());
        }
        self.sequence = sequence;
        Ok(Commit {
            owner: Arc::clone(&self.owner),
            sequence,
            kind,
            lane,
            body: body.into(),
        })
    }

    pub fn recognizes(&self, commit: &Commit, kind: Kind) -> bool {
        !self.faulted
            && Arc::ptr_eq(&self.owner, &commit.owner)
            && commit.kind == kind
            && commit.sequence <= self.sequence
    }
}

/// A pending append. Polling never waits for disk. Dropping it does not cancel
/// the append and does not establish that the record was absent.
#[must_use]
pub struct PendingCommit(Receiver<Result<Commit, Error>>);

impl PendingCommit {
    pub fn poll(&self) -> Result<Option<Commit>, Error> {
        match self.0.try_recv() {
            Ok(result) => result.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Error::WorkerStopped),
        }
    }

    /// Blocks the caller. Use `poll` in a running execution writer.
    pub fn wait(self) -> Result<Commit, Error> {
        self.0.recv().map_err(|_| Error::WorkerStopped)?
    }
}

struct Append {
    kind: Kind,
    lane: Lane,
    body: Arc<[u8]>,
    reply: SyncSender<Result<Commit, Error>>,
}

/// Worker test stall point within one append.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PausePhase {
    BeforeWrite,
    BeforeSync,
    BeforeReply,
    /// Fails the append as a storage error without writing it.
    FailWrite,
}

#[cfg(test)]
struct PauseAppend {
    kind: Kind,
    phase: PausePhase,
    entered: SyncSender<()>,
    release: Receiver<()>,
}

#[cfg(test)]
type WorkerPause = Arc<std::sync::Mutex<Vec<PauseAppend>>>;

/// One FIFO and one file owner. The single writer charges byte budgets,
/// reservations and queue slots synchronously before a record is queued, so
/// an expected refusal never reaches the worker and never uses an ordinal.
/// Any refusal inside the worker is an invariant violation: it faults the
/// worker, so the file stays a contiguous prefix of the assigned ordinals.
pub struct JournalWorker {
    owner: Arc<()>,
    faulted: Arc<AtomicBool>,
    occupied: Arc<[AtomicUsize; 3]>,
    limits: [usize; 3],
    ledger: Ledger,
    send: Option<SyncSender<Append>>,
    thread: Option<JoinHandle<()>>,
    changed: Arc<tokio::sync::Notify>,
    #[cfg(test)]
    pause: WorkerPause,
}

/// Queue slots a budget may occupy. The last control slot is protected.
pub const fn slot_ceiling(limits: [usize; 3], budget: Budget) -> usize {
    let limit = limits[budget.lane() as usize];
    if matches!(budget, Budget::Control) && limit > 1 {
        limit - 1
    } else {
        limit
    }
}

impl JournalWorker {
    pub fn start(journal: Journal, limits: [usize; 3]) -> Result<Self, Error> {
        let capacity = limits
            .into_iter()
            .try_fold(0usize, |total, limit| {
                total.checked_add(limit).filter(|_| limit > 0)
            })
            .filter(|capacity| *capacity <= 1024)
            .ok_or(Error::Length)?;
        let ledger = Ledger::new(journal.limits, journal.used())?;
        let (send, receive) = mpsc::sync_channel::<Append>(capacity);
        let occupied = Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));
        let slots = occupied.clone();
        let faulted = Arc::new(AtomicBool::new(false));
        let health = faulted.clone();
        let owner = journal.owner.clone();
        let changed = Arc::new(tokio::sync::Notify::new());
        let wake = Arc::clone(&changed);
        #[cfg(test)]
        let pause: WorkerPause = Arc::default();
        #[cfg(test)]
        let worker_pause = Arc::clone(&pause);
        let thread = thread::Builder::new()
            .name("execution-journal".into())
            .spawn(move || {
                let mut journal = journal;
                #[cfg(test)]
                let take = |kind, phase| {
                    let mut pauses = worker_pause.lock().unwrap();
                    let index = pauses.iter().position(|pause: &PauseAppend| {
                        pause.kind == kind && pause.phase == phase
                    })?;
                    Some(pauses.swap_remove(index))
                };
                #[cfg(test)]
                let stall = |kind, phase| {
                    if let Some(stall) = take(kind, phase) {
                        let _ = stall.entered.send(());
                        let _ = stall
                            .release
                            .recv_timeout(std::time::Duration::from_secs(8));
                    }
                };
                while let Ok(command) = receive.recv() {
                    #[cfg(test)]
                    stall(command.kind, PausePhase::BeforeWrite);
                    #[cfg(test)]
                    let injected = take(command.kind, PausePhase::FailWrite).is_some();
                    #[cfg(not(test))]
                    let injected = false;
                    #[cfg(test)]
                    let before_sync = || stall(command.kind, PausePhase::BeforeSync);
                    #[cfg(not(test))]
                    let before_sync = || {};
                    let result = if injected {
                        Err(Error::Io(io::ErrorKind::Other))
                    } else {
                        journal.append_with_hook(
                            command.kind,
                            command.lane,
                            command.body,
                            before_sync,
                        )
                    }
                    .map_err(|error| match error {
                        // Admission charged this record. A worker refusal
                        // means the two accounts disagree.
                        Error::Full(_) => Error::Invariant("worker quota accounting"),
                        error => error,
                    });
                    // The writer assigned ordinals when it queued each offer.
                    // Writing anything after a refused record would shift
                    // those ordinals, so the file must end at this prefix.
                    if result.is_err() {
                        journal.faulted = true;
                        health.store(true, Ordering::Release);
                    }
                    #[cfg(test)]
                    stall(command.kind, PausePhase::BeforeReply);
                    slots[command.lane as usize].fetch_sub(1, Ordering::AcqRel);
                    let _ = command.reply.send(result);
                    wake.notify_one();
                }
            })?;
        Ok(Self {
            owner,
            faulted,
            occupied,
            limits,
            ledger,
            send: Some(send),
            thread: Some(thread),
            changed,
            #[cfg(test)]
            pause,
        })
    }

    /// Current admission accounting.
    pub fn ledger(&self) -> LedgerState {
        self.ledger.state
    }

    /// Pure byte check of frame demands given as payload upper bounds.
    pub fn check_bytes(&self, demands: &[(Budget, usize)]) -> Result<(), Error> {
        let mut frames = [(Budget::Ordinary, 0u64); 4];
        if demands.len() > frames.len() {
            return Err(Error::Invariant("too many demands"));
        }
        for (frame, &(budget, payload)) in frames.iter_mut().zip(demands) {
            if payload > MAX_RECORD_BYTES {
                return Err(Error::Length);
            }
            *frame = (budget, frame_bytes(payload));
        }
        self.ledger.check(&frames[..demands.len()])
    }

    /// Pure queue slot check.
    pub fn check_slot(&self, budget: Budget) -> Result<(), Error> {
        if self.is_faulted() {
            return Err(Error::Faulted);
        }
        if self.occupied(budget.lane()) >= slot_ceiling(self.limits, budget) {
            return Err(Error::Backpressure(budget.lane()));
        }
        Ok(())
    }

    pub fn try_append(
        &mut self,
        kind: Kind,
        budget: Budget,
        body: Arc<[u8]>,
    ) -> Result<PendingCommit, Error> {
        let bytes = self.admissible(&body)?;
        self.ledger.check(&[(budget, bytes)])?;
        let pending = self.enqueue(kind, budget, body)?;
        self.ledger.charge_used(budget, bytes)?;
        Ok(pending)
    }

    /// Queues an intent and reserves its marker, response and retirement.
    pub fn try_append_lifecycle(
        &mut self,
        kind: Kind,
        budget: Budget,
        body: Arc<[u8]>,
        lifecycle: Lifecycle,
    ) -> Result<(PendingCommit, Reservation), Error> {
        let bytes = self.admissible(&body)?;
        if [lifecycle.marker, lifecycle.response, lifecycle.unsent]
            .into_iter()
            .any(|payload| payload > MAX_RECORD_BYTES)
            || lifecycle.unsent_budget.lane() != Lane::Control
        {
            return Err(Error::Length);
        }
        let parts = [
            Some((budget, frame_bytes(lifecycle.marker))),
            Some((budget, frame_bytes(lifecycle.response))),
            Some((lifecycle.unsent_budget, frame_bytes(lifecycle.unsent))),
        ];
        let mut demands = [(budget, bytes); 4];
        for (demand, part) in demands[1..].iter_mut().zip(parts) {
            *demand = part.expect("lifecycle part");
        }
        self.ledger.check(&demands)?;
        let pending = self.enqueue(kind, budget, body)?;
        self.ledger.charge_used(budget, bytes)?;
        for (budget, bytes) in parts.into_iter().flatten() {
            self.ledger.reserve(budget, bytes)?;
        }
        Ok((
            pending,
            Reservation {
                owner: Arc::clone(&self.owner),
                parts,
            },
        ))
    }

    /// Queues a follow-up record within its reserved bound. The unused part
    /// of the bound returns to the budget.
    pub fn try_append_reserved(
        &mut self,
        kind: Kind,
        body: Arc<[u8]>,
        reservation: &mut Reservation,
        part: Part,
    ) -> Result<PendingCommit, Error> {
        let bytes = self.admissible(&body)?;
        let (budget, bound) = self.reserved_part(reservation, part)?;
        if bytes > bound {
            return Err(Error::Invariant("record exceeds its reserved bound"));
        }
        // Required follow-up records use the protected control slot.
        let slot = if budget.lane() == Lane::Control {
            Budget::Protected
        } else {
            budget
        };
        let pending = self.enqueue(kind, slot, body)?;
        self.ledger.unreserve(budget, bound)?;
        self.ledger.charge_used(budget, bytes)?;
        reservation.parts[part as usize] = None;
        Ok(pending)
    }

    /// Returns a part that can no longer be used.
    pub fn release(&mut self, reservation: &mut Reservation, part: Part) -> Result<(), Error> {
        let (budget, bound) = self.reserved_part(reservation, part)?;
        self.ledger.unreserve(budget, bound)?;
        reservation.parts[part as usize] = None;
        Ok(())
    }

    /// Re-establishes the outstanding parts of a recovered lifecycle.
    pub fn restore(
        &mut self,
        budget: Budget,
        lifecycle: Lifecycle,
        parts: [bool; 3],
    ) -> Result<Reservation, Error> {
        let bounds = [
            (budget, frame_bytes(lifecycle.marker)),
            (budget, frame_bytes(lifecycle.response)),
            (lifecycle.unsent_budget, frame_bytes(lifecycle.unsent)),
        ];
        let mut restored = [None; 3];
        for (index, bound) in bounds.into_iter().enumerate() {
            if parts[index] {
                restored[index] = Some(bound);
            }
        }
        let demands: Vec<_> = restored.iter().flatten().copied().collect();
        // Restored parts were admitted before the restart; any budget may use them.
        let demands: Vec<_> = demands
            .into_iter()
            .map(|(budget, bytes)| {
                let budget = if budget == Budget::Control {
                    Budget::Protected
                } else {
                    budget
                };
                (budget, bytes)
            })
            .collect();
        self.ledger.check(&demands)?;
        for (budget, bytes) in restored.iter().flatten() {
            self.ledger.reserve(*budget, *bytes)?;
        }
        Ok(Reservation {
            owner: Arc::clone(&self.owner),
            parts: restored,
        })
    }

    fn reserved_part(&self, reservation: &Reservation, part: Part) -> Result<(Budget, u64), Error> {
        if !Arc::ptr_eq(&reservation.owner, &self.owner) {
            return Err(Error::Invariant("foreign reservation"));
        }
        reservation.parts[part as usize].ok_or(Error::Invariant("reservation part not held"))
    }

    fn admissible(&self, body: &[u8]) -> Result<u64, Error> {
        if self.is_faulted() {
            return Err(Error::Faulted);
        }
        if body.len() > MAX_RECORD_BYTES {
            return Err(Error::Length);
        }
        Ok(frame_bytes(body.len()))
    }

    fn enqueue(&self, kind: Kind, budget: Budget, body: Arc<[u8]>) -> Result<PendingCommit, Error> {
        let lane = budget.lane();
        let send = self.send.as_ref().ok_or(Error::WorkerStopped)?;
        let occupied = &self.occupied[lane as usize];
        let ceiling = slot_ceiling(self.limits, budget);
        occupied
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < ceiling).then_some(count + 1)
            })
            .map_err(|_| Error::Backpressure(lane))?;
        let (reply, result) = mpsc::sync_channel(1);
        match send.try_send(Append {
            kind,
            lane,
            body,
            reply,
        }) {
            Ok(()) => Ok(PendingCommit(result)),
            Err(error) => {
                occupied.fetch_sub(1, Ordering::AcqRel);
                Err(match error {
                    TrySendError::Full(_) => Error::Backpressure(lane),
                    TrySendError::Disconnected(_) => Error::WorkerStopped,
                })
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_next(&self, kind: Kind) -> (Receiver<()>, SyncSender<()>) {
        self.pause_at(kind, PausePhase::BeforeWrite)
    }

    #[cfg(test)]
    pub(crate) fn pause_at(&self, kind: Kind, phase: PausePhase) -> (Receiver<()>, SyncSender<()>) {
        let (entered, observed) = mpsc::sync_channel(1);
        let (released, release) = mpsc::sync_channel(1);
        let mut pauses = self.pause.lock().unwrap();
        assert!(
            !pauses
                .iter()
                .any(|pause| pause.kind == kind && pause.phase == phase)
        );
        pauses.push(PauseAppend {
            kind,
            phase,
            entered,
            release,
        });
        drop(pauses);
        (observed, released)
    }

    pub(crate) fn notification(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.changed)
    }

    pub fn recognizes(&self, commit: &Commit, kind: Kind) -> bool {
        !self.is_faulted() && Arc::ptr_eq(&self.owner, &commit.owner) && commit.kind == kind
    }

    pub fn is_faulted(&self) -> bool {
        self.faulted.load(Ordering::Acquire)
            || self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn occupied(&self, lane: Lane) -> usize {
        self.occupied[lane as usize].load(Ordering::Acquire)
    }

    pub fn shutdown(mut self) -> Result<(), Error> {
        self.close()
    }

    fn close(&mut self) -> Result<(), Error> {
        self.send.take();
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| Error::WorkerStopped)?;
        }
        if self.faulted.load(Ordering::Acquire) {
            Err(Error::Faulted)
        } else {
            Ok(())
        }
    }
}

impl Drop for JournalWorker {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

trait DurableWrite: Write {
    fn sync_record(&self) -> io::Result<()>;
}

impl DurableWrite for File {
    fn sync_record(&self) -> io::Result<()> {
        self.sync_all()
    }
}

fn write_and_sync(
    file: &mut impl DurableWrite,
    header: &[u8; FRAME_BYTES],
    body: &[u8],
    crc: &[u8; CRC_BYTES],
    before_sync: impl FnOnce(),
) -> io::Result<()> {
    file.write_all(header)?;
    file.write_all(body)?;
    file.write_all(crc)?;
    before_sync();
    file.sync_record()
}

fn lock(file: &File) -> Result<(), Error> {
    // Test builds only: crash tests spawn worker processes while other tests
    // close and reopen journals. On Unix a child shares the open file
    // descriptions of the test process until the kernel closes them during
    // `exec`, which happens after a vfork-style spawn has already returned,
    // so a journal another test has just closed can briefly keep its `flock`.
    // A held lock still fails after the bound (see `execution_identity`).
    #[cfg(test)]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match file.try_lock() {
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    thread::sleep(std::time::Duration::from_millis(1));
                }
                result => {
                    return result.map_err(|error| Error::Lock(io::Error::from(error).kind()));
                }
            }
        }
    }
    #[cfg(not(test))]
    file.try_lock()
        .map_err(|error| Error::Lock(io::Error::from(error).kind()))
}

fn charge(remaining: &mut [u64; 3], lane: Lane, length: usize) -> Result<(), Error> {
    let remaining = &mut remaining[lane as usize];
    *remaining = remaining
        .checked_sub((FRAME_BYTES + length + CRC_BYTES) as u64)
        .ok_or(Error::Full(lane))?;
    Ok(())
}

fn read_part(
    file: &mut impl Read,
    mut bytes: &mut [u8],
    sequence: u64,
    allow_eof: bool,
) -> Result<bool, Error> {
    if bytes.is_empty() {
        return Ok(true);
    }
    loop {
        match file.read(bytes) {
            Ok(0) if allow_eof => return Ok(false),
            Ok(0) => return Err(Error::Incomplete(sequence)),
            Ok(count) => {
                bytes = &mut bytes[count..];
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    file.read_exact(bytes).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            Error::Incomplete(sequence)
        } else {
            error.into()
        }
    })?;
    Ok(true)
}

fn frame_crc(header: &[u8; FRAME_BYTES], body: &[u8]) -> u32 {
    let mut crc = Crc32c::new();
    crc.update(header);
    crc.update(body);
    crc.finish()
}

fn read_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes.try_into().expect("fixed field width"))
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().expect("fixed field width"))
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("fixed field width"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static PATH_ID: AtomicU64 = AtomicU64::new(0);
    const LIMITS: Limits = Limits {
        ordinary_bytes: 68 * 1024,
        emergency_bytes: 2 * 1024,
        control_bytes: 2 * 1024,
        protected_bytes: 512,
    };

    fn identity() -> Identity {
        Identity {
            session: NonZeroU64::new(8).unwrap(),
            config_digest: [17; 32],
            signer: [34; 20],
        }
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mm-wal-test-{}-{}",
                std::process::id(),
                PATH_ID.fetch_add(1, Ordering::Relaxed)
            ));
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn independent_golden_frame_round_trips_bytes_and_sequence() {
        let scratch = Scratch::new();
        let mut file = Journal::create(&scratch.0, identity(), LIMITS).unwrap();
        let ack = file.append(Kind::Fill, Lane::Ordinary, b"abc").unwrap();
        assert!(file.recognizes(&ack, Kind::Fill));
        assert_eq!(ack.sequence(), 1);
        drop(file);
        let actual: String = fs::read(&scratch.0)
            .unwrap()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let golden: String = include_str!("../tests/fixtures/execution-wal-v1.hex")
            .lines()
            .collect();
        assert_eq!(actual, golden);
        let mut count = 0;
        let mut reopened = Journal::reopen(&scratch.0, identity(), LIMITS, |frame| {
            assert_eq!(frame.sequence, 1);
            assert_eq!(frame.kind, Kind::Fill);
            assert_eq!(frame.lane, Lane::Ordinary);
            assert_eq!(frame.body, b"abc");
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
        assert!(!reopened.recognizes(&ack, Kind::Fill));
        assert_eq!(
            reopened
                .append(Kind::Halt, Lane::Control, b"")
                .unwrap()
                .sequence(),
            2
        );
    }

    #[test]
    fn worker_receipt_binds_exact_bytes_and_dropped_ack_still_replays() {
        let scratch = Scratch::new();
        let journal = Journal::create(&scratch.0, identity(), LIMITS).unwrap();
        let mut worker = JournalWorker::start(journal, [2, 1, 1]).unwrap();
        let first = worker
            .try_append(Kind::Intent, Budget::Ordinary, Arc::from(&b"first"[..]))
            .unwrap();
        let second = worker
            .try_append(Kind::Intent, Budget::Emergency, Arc::from(&b"second"[..]))
            .unwrap();
        let receipt = first.wait().unwrap();
        assert!(worker.recognizes(&receipt, Kind::Intent));
        assert!(receipt.matches_record(1, Kind::Intent, Lane::Ordinary, b"first"));
        assert!(!receipt.matches_record(2, Kind::Intent, Lane::Ordinary, b"first"));
        assert!(!receipt.matches_record(1, Kind::Intent, Lane::Ordinary, b"other"));
        assert!(!receipt.matches_record(1, Kind::Intent, Lane::Emergency, b"first"));
        drop(second);
        worker.shutdown().unwrap();
        let mut bodies = Vec::new();
        let reopened = Journal::reopen(&scratch.0, identity(), LIMITS, |frame| {
            bodies.push(frame.body.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(bodies, [b"first".to_vec(), b"second".to_vec()]);
        assert!(!reopened.recognizes(&receipt, Kind::Intent));
    }

    #[test]
    fn all_nonempty_frame_prefixes_refuse_reopen() {
        let original = Scratch::new();
        let mut file = Journal::create(&original.0, identity(), LIMITS).unwrap();
        let _ack = file.append(Kind::Intent, Lane::Ordinary, b"body").unwrap();
        drop(file);
        let data = fs::read(&original.0).unwrap();
        for end in HEADER_BYTES + 1..data.len() {
            let truncated = Scratch::new();
            fs::write(&truncated.0, &data[..end]).unwrap();
            let result = Journal::reopen(&truncated.0, identity(), LIMITS, |_| unreachable!());
            assert_eq!(result.err(), Some(Error::Incomplete(1)), "length {end}");
        }
    }

    #[test]
    fn refuses_bad_version_sequence_length_crc_and_identity() {
        let scratch = Scratch::new();
        let mut file = Journal::create(&scratch.0, identity(), LIMITS).unwrap();
        let _first = file
            .append(Kind::Intent, Lane::Ordinary, b"intent")
            .unwrap();
        let _second = file
            .append(Kind::Handoff, Lane::Ordinary, b"handoff")
            .unwrap();
        drop(file);
        let data = fs::read(&scratch.0).unwrap();
        let mut wrong = identity();
        wrong.signer[0] = 33;
        assert_eq!(
            Journal::reopen(&scratch.0, wrong, LIMITS, |_| Ok(())).err(),
            Some(Error::Identity)
        );
        for (index, error) in [
            (8, Error::Format),
            (72, Error::Corrupt(0)),
            (HEADER_BYTES, Error::Corrupt(1)),
            (HEADER_BYTES + 10, Error::Corrupt(1)),
            (HEADER_BYTES + FRAME_BYTES, Error::Corrupt(1)),
        ] {
            let mut edited = data.clone();
            edited[index] ^= 0x80;
            fs::write(&scratch.0, edited).unwrap();
            assert_eq!(
                Journal::reopen(&scratch.0, identity(), LIMITS, |_| unreachable!()).err(),
                Some(error)
            );
        }
    }

    #[test]
    fn record_size_cap_and_emergency_quota_are_independent() {
        let scratch = Scratch::new();
        let mut file = Journal::create(&scratch.0, identity(), LIMITS).unwrap();
        let body = vec![0; MAX_RECORD_BYTES + 1];
        assert_eq!(
            file.append(Kind::Input, Lane::Ordinary, &body).err(),
            Some(Error::Length)
        );
        let _ack = file
            .append(Kind::Input, Lane::Ordinary, &body[..MAX_RECORD_BYTES])
            .unwrap();
        assert_eq!(
            file.append(Kind::Input, Lane::Ordinary, &body[..4_096])
                .err(),
            Some(Error::Full(Lane::Ordinary))
        );
        assert_eq!(
            file.append(Kind::Intent, Lane::Emergency, b"cancel")
                .unwrap()
                .sequence(),
            2
        );
        assert_eq!(
            file.append(Kind::Halt, Lane::Control, b"kill")
                .unwrap()
                .sequence(),
            3
        );
    }

    // D1: the worker answers every record queued behind a refused append
    // with `Faulted`, so later offers never reach the file under shifted
    // ordinals. Admission now refuses quotas before queueing; a worker-side
    // refusal is a storage failure, injected here.
    #[test]
    fn refused_append_keeps_later_offers_out_of_the_file() {
        let scratch = Scratch::new();
        let journal = Journal::create(&scratch.0, identity(), LIMITS).unwrap();
        let mut worker = JournalWorker::start(journal, [2, 1, 2]).unwrap();
        let (entered, release) = worker.pause_next(Kind::Input);
        let _ = worker.pause_at(Kind::Fill, PausePhase::FailWrite);
        let mut offer =
            |kind, budget, body: &[u8]| worker.try_append(kind, budget, Arc::from(body)).unwrap();
        // Offers are queued with ordinals 1 to 4 before the worker answers.
        let first = offer(Kind::Input, Budget::Ordinary, b"fits");
        let refused = offer(Kind::Fill, Budget::Ordinary, b"storage error");
        let control = offer(Kind::Halt, Budget::Protected, b"halt");
        let emergency = offer(Kind::Intent, Budget::Emergency, b"cancel");
        entered.recv().unwrap();
        release.send(()).unwrap();
        assert_eq!(first.wait().unwrap().sequence(), 1);
        assert_eq!(refused.wait().err(), Some(Error::Io(io::ErrorKind::Other)));
        assert_eq!(control.wait().err(), Some(Error::Faulted));
        assert_eq!(emergency.wait().err(), Some(Error::Faulted));
        assert!(worker.is_faulted());
        assert_eq!(worker.shutdown(), Err(Error::Faulted));
        assert_eq!(sequences(&scratch, LIMITS), [1]);
    }

    fn frames(scratch: &Scratch, limits: Limits) -> Vec<(u64, Kind, Lane)> {
        let mut frames = Vec::new();
        Journal::reopen(&scratch.0, identity(), limits, |frame| {
            frames.push((frame.sequence, frame.kind, frame.lane));
            Ok(())
        })
        .unwrap();
        frames
    }

    fn sequences(scratch: &Scratch, limits: Limits) -> Vec<u64> {
        frames(scratch, limits)
            .into_iter()
            .map(|(sequence, ..)| sequence)
            .collect()
    }

    // D1 with mixed lanes: an injected failure on a protected record still
    // ends the file at the contiguous prefix, whichever lanes follow it.
    #[test]
    fn refused_protected_append_keeps_mixed_lanes_contiguous() {
        let scratch = Scratch::new();
        let journal = Journal::create(&scratch.0, identity(), LIMITS).unwrap();
        let mut worker = JournalWorker::start(journal, [2, 2, 3]).unwrap();
        let (entered, release) = worker.pause_next(Kind::Input);
        let _ = worker.pause_at(Kind::Halt, PausePhase::FailWrite);
        let records = [
            (Kind::Input, Budget::Ordinary),
            (Kind::Intent, Budget::Emergency),
            (Kind::Halt, Budget::Protected),
            (Kind::Fill, Budget::Ordinary),
            (Kind::RiskTransition, Budget::Control),
        ];
        let pending: Vec<_> = records
            .iter()
            .map(|&(kind, budget)| {
                worker
                    .try_append(kind, budget, Arc::from(&b"x"[..]))
                    .unwrap()
            })
            .collect();
        entered.recv().unwrap();
        release.send(()).unwrap();
        let replies: Vec<_> = pending.into_iter().map(PendingCommit::wait).collect();
        assert_eq!(replies[0].as_ref().unwrap().sequence(), 1);
        assert_eq!(replies[1].as_ref().unwrap().sequence(), 2);
        assert_eq!(
            replies[2].as_ref().err(),
            Some(&Error::Io(io::ErrorKind::Other))
        );
        assert!(
            replies[3..]
                .iter()
                .all(|reply| reply.as_ref().err() == Some(&Error::Faulted))
        );
        drop(worker);
        assert_eq!(
            frames(&scratch, LIMITS),
            [
                (1, Kind::Input, Lane::Ordinary),
                (2, Kind::Intent, Lane::Emergency)
            ]
        );
    }

    const FRAME_OVERHEAD: u64 = (FRAME_BYTES + CRC_BYTES) as u64;

    // D3: an ordinary quota refusal is synchronous. It assigns nothing, keeps
    // the worker healthy and leaves every protected budget usable.
    #[test]
    fn ordinary_quota_refusal_is_recoverable_and_keeps_protected_lanes() {
        let scratch = Scratch::new();
        // Exactly two 100-byte ordinary frames fit.
        let limits = Limits {
            ordinary_bytes: 2 * (100 + FRAME_OVERHEAD),
            ..LIMITS
        };
        let journal = Journal::create(&scratch.0, identity(), limits).unwrap();
        let mut worker = JournalWorker::start(journal, [4, 2, 2]).unwrap();
        let body = |length: usize| Arc::<[u8]>::from(vec![7u8; length]);
        let first = worker
            .try_append(Kind::Input, Budget::Ordinary, body(100))
            .unwrap();
        // One byte over the exact remaining quota.
        assert_eq!(
            worker
                .try_append(Kind::Input, Budget::Ordinary, body(101))
                .err(),
            Some(Error::Quota(Budget::Ordinary))
        );
        let exact = worker
            .try_append(Kind::Input, Budget::Ordinary, body(100))
            .unwrap();
        let before = worker.ledger();
        assert_eq!(before.used[0], limits.ordinary_bytes);
        for _ in 0..1_000 {
            assert_eq!(
                worker
                    .try_append(Kind::Input, Budget::Ordinary, body(0))
                    .err(),
                Some(Error::Quota(Budget::Ordinary))
            );
        }
        assert_eq!(worker.ledger(), before, "repeated refusals change nothing");
        assert!(!worker.is_faulted());
        let halt = worker
            .try_append(Kind::Halt, Budget::Protected, body(8))
            .unwrap();
        let cancel = worker
            .try_append(Kind::Intent, Budget::Emergency, body(64))
            .unwrap();
        assert_eq!(first.wait().unwrap().sequence(), 1);
        assert_eq!(exact.wait().unwrap().sequence(), 2);
        assert_eq!(halt.wait().unwrap().sequence(), 3);
        assert_eq!(cancel.wait().unwrap().sequence(), 4);
        worker.shutdown().unwrap();
        assert_eq!(sequences(&scratch, limits), [1, 2, 3, 4]);
    }

    #[test]
    fn protected_floor_and_slot_exclude_general_control() {
        let scratch = Scratch::new();
        let limits = Limits {
            control_bytes: 4 * (32 + FRAME_OVERHEAD),
            protected_bytes: 2 * (32 + FRAME_OVERHEAD),
            ..LIMITS
        };
        let journal = Journal::create(&scratch.0, identity(), limits).unwrap();
        let mut worker = JournalWorker::start(journal, [2, 1, 2]).unwrap();
        let body = || Arc::<[u8]>::from(vec![1u8; 32]);
        let (entered, release) = worker.pause_next(Kind::Input);
        let general = worker
            .try_append(Kind::Input, Budget::Control, body())
            .unwrap();
        entered.recv().unwrap();
        // The last control slot is protected.
        assert_eq!(
            worker
                .try_append(Kind::Input, Budget::Control, body())
                .err(),
            Some(Error::Backpressure(Lane::Control))
        );
        let protected = worker
            .try_append(Kind::Halt, Budget::Protected, body())
            .unwrap();
        assert_eq!(
            worker
                .try_append(Kind::Halt, Budget::Protected, body())
                .err(),
            Some(Error::Backpressure(Lane::Control))
        );
        release.send(()).unwrap();
        let _ = general.wait().unwrap();
        let _ = protected.wait().unwrap();
        // Protected usage also counts against the general share, so general
        // control can never leave less than the floor to protected records.
        let state = worker.ledger();
        assert_eq!(state.available(Budget::Control), 0);
        assert_eq!(
            worker
                .try_append(Kind::Input, Budget::Control, body())
                .err(),
            Some(Error::Quota(Budget::Control))
        );
        assert_eq!(
            state.available(Budget::Protected),
            2 * (32 + FRAME_OVERHEAD)
        );
        for _ in 0..2 {
            let _ = worker
                .try_append(Kind::Halt, Budget::Protected, body())
                .unwrap()
                .wait()
                .unwrap();
        }
        assert_eq!(
            worker
                .try_append(Kind::Halt, Budget::Protected, body())
                .err(),
            Some(Error::Quota(Budget::Protected))
        );
        assert!(!worker.is_faulted());
    }

    const BOUNDS: Lifecycle = Lifecycle {
        marker: 200,
        response: 100,
        unsent: 50,
        unsent_budget: Budget::Control,
    };

    // Reserved follow-ups survive ordinary exhaustion, are charged once and
    // released once, and return their unused bound.
    #[test]
    fn lifecycle_reservation_holds_follow_ups_against_ordinary_exhaustion() {
        let scratch = Scratch::new();
        let journal = Journal::create(&scratch.0, identity(), LIMITS).unwrap();
        let mut worker = JournalWorker::start(journal, [4, 2, 2]).unwrap();
        let body = |length: usize| Arc::<[u8]>::from(vec![3u8; length]);
        let empty = worker.ledger();
        let (intent, mut reservation) = worker
            .try_append_lifecycle(Kind::Intent, Budget::Ordinary, body(300), BOUNDS)
            .unwrap();
        let _ = intent.wait().unwrap();
        let held = worker.ledger();
        assert_eq!(held.used[0], frame_bytes(300));
        assert_eq!(held.reserved[0], frame_bytes(200) + frame_bytes(100));
        assert_eq!(held.reserved[2], frame_bytes(50));
        // Ordinary traffic fills everything it can; reserved bytes stay held.
        let fill = usize::try_from(held.available(Budget::Ordinary) - FRAME_OVERHEAD).unwrap();
        let mut remaining = fill;
        while remaining > 0 {
            let length = remaining.min(MAX_RECORD_BYTES);
            let _ = worker
                .try_append(Kind::Input, Budget::Ordinary, body(length))
                .unwrap()
                .wait()
                .unwrap();
            remaining -= length;
            if remaining > 0 && remaining <= FRAME_OVERHEAD as usize {
                break;
            }
            remaining = usize::try_from(
                worker
                    .ledger()
                    .available(Budget::Ordinary)
                    .saturating_sub(FRAME_OVERHEAD),
            )
            .unwrap();
        }
        assert_eq!(
            worker
                .try_append(Kind::Input, Budget::Ordinary, body(1))
                .err(),
            Some(Error::Quota(Budget::Ordinary))
        );
        // A follow-up above its bound is an invariant violation and queues nothing.
        let used = worker.ledger().used;
        assert_eq!(
            worker
                .try_append_reserved(Kind::Handoff, body(201), &mut reservation, Part::Marker)
                .err(),
            Some(Error::Invariant("record exceeds its reserved bound"))
        );
        assert_eq!(worker.ledger().used, used);
        let marker = worker
            .try_append_reserved(Kind::Handoff, body(150), &mut reservation, Part::Marker)
            .unwrap();
        worker.release(&mut reservation, Part::Unsent).unwrap();
        assert_eq!(
            worker.release(&mut reservation, Part::Unsent).err(),
            Some(Error::Invariant("reservation part not held"))
        );
        assert_eq!(
            worker
                .try_append_reserved(Kind::Handoff, body(1), &mut reservation, Part::Marker)
                .err(),
            Some(Error::Invariant("reservation part not held"))
        );
        let response = worker
            .try_append_reserved(Kind::Response, body(100), &mut reservation, Part::Response)
            .unwrap();
        assert!(reservation.is_settled());
        let _ = marker.wait().unwrap();
        let _ = response.wait().unwrap();
        let settled = worker.ledger();
        assert_eq!(settled.reserved, empty.reserved);
        // The unused 50 bytes of the marker bound returned to the budget.
        assert_eq!(settled.available(Budget::Ordinary), 50);
        assert!(!worker.is_faulted());
    }

    #[test]
    fn lifecycle_admission_is_all_or_nothing_and_reservations_are_owned() {
        let scratch = Scratch::new();
        let limits = Limits {
            ordinary_bytes: frame_bytes(300) + frame_bytes(200) + frame_bytes(100),
            ..LIMITS
        };
        let journal = Journal::create(&scratch.0, identity(), limits).unwrap();
        let mut worker = JournalWorker::start(journal, [4, 2, 2]).unwrap();
        let body = |length: usize| Arc::<[u8]>::from(vec![3u8; length]);
        assert_eq!(
            worker
                .try_append_lifecycle(Kind::Intent, Budget::Ordinary, body(301), BOUNDS)
                .err(),
            Some(Error::Quota(Budget::Ordinary))
        );
        assert_eq!(worker.ledger().used, [0; 3]);
        assert_eq!(worker.ledger().reserved, [0; 3]);
        let (pending, mut reservation) = worker
            .try_append_lifecycle(Kind::Intent, Budget::Ordinary, body(300), BOUNDS)
            .unwrap();
        let _ = pending.wait().unwrap();
        assert_eq!(worker.ledger().available(Budget::Ordinary), 0);
        let other = Scratch::new();
        let mut foreign = JournalWorker::start(
            Journal::create(&other.0, identity(), LIMITS).unwrap(),
            [4, 2, 2],
        )
        .unwrap();
        assert_eq!(
            foreign.release(&mut reservation, Part::Marker).err(),
            Some(Error::Invariant("foreign reservation"))
        );
        for part in [Part::Marker, Part::Response, Part::Unsent] {
            worker.release(&mut reservation, part).unwrap();
            assert!(!reservation.holds(part));
            // A released part cannot be released again or consumed.
            let reserved = worker.ledger().reserved;
            assert_eq!(
                worker.release(&mut reservation, part).err(),
                Some(Error::Invariant("reservation part not held"))
            );
            assert_eq!(
                worker
                    .try_append_reserved(Kind::Handoff, body(1), &mut reservation, part)
                    .err(),
                Some(Error::Invariant("reservation part not held"))
            );
            assert_eq!(worker.ledger().reserved, reserved);
        }
        assert!(reservation.is_settled());
        assert_eq!(worker.ledger().reserved, [0; 3]);
    }

    #[test]
    fn ledger_arithmetic_refuses_overflow() {
        let scratch = Scratch::new();
        let limits = Limits {
            ordinary_bytes: u64::MAX,
            emergency_bytes: u64::MAX,
            control_bytes: u64::MAX,
            protected_bytes: u64::MAX,
        };
        let journal = Journal::create(&scratch.0, identity(), limits).unwrap();
        let worker = JournalWorker::start(journal, [1, 1, 1]).unwrap();
        assert_eq!(
            worker
                .ledger
                .check(&[(Budget::Ordinary, u64::MAX), (Budget::Ordinary, 1)]),
            Err(Error::Invariant("ledger overflow"))
        );
        assert_eq!(worker.ledger.check(&[(Budget::Ordinary, u64::MAX)]), Ok(()));
        assert_eq!(worker.ledger().available(Budget::Control), 0);
        let mut ledger = Ledger::new(limits, [u64::MAX, 0, 0]).unwrap();
        assert_eq!(
            ledger.reserve(Budget::Ordinary, 1),
            Err(Error::Invariant("ledger over limit"))
        );
        assert_eq!(
            ledger.unreserve(Budget::Ordinary, 1),
            Err(Error::Invariant("reservation released twice"))
        );
        assert!(
            Ledger::new(
                Limits {
                    protected_bytes: 2,
                    control_bytes: 1,
                    ..limits
                },
                [0; 3]
            )
            .is_err()
        );
    }

    struct FaultyFile {
        bytes: Vec<u8>,
        remaining: usize,
        sync_ok: bool,
    }

    impl Write for FaultyFile {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let n = data.len().min(self.remaining);
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            self.remaining -= n;
            self.bytes.extend_from_slice(&data[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl DurableWrite for FaultyFile {
        fn sync_record(&self) -> io::Result<()> {
            if self.sync_ok {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::Other))
            }
        }
    }

    #[test]
    fn partial_write_and_sync_failure_never_return_success() {
        let mut disk = FaultyFile {
            bytes: Vec::new(),
            remaining: FRAME_BYTES + 1,
            sync_ok: true,
        };
        assert_eq!(
            write_and_sync(&mut disk, &[0; FRAME_BYTES], b"abc", &[0; CRC_BYTES], || {})
                .unwrap_err()
                .kind(),
            io::ErrorKind::StorageFull
        );
        assert_eq!(disk.bytes.len(), FRAME_BYTES + 1);
        let mut disk = FaultyFile {
            bytes: Vec::new(),
            remaining: 100,
            sync_ok: false,
        };
        assert_eq!(
            write_and_sync(&mut disk, &[0; FRAME_BYTES], b"abc", &[0; CRC_BYTES], || {})
                .unwrap_err()
                .kind(),
            io::ErrorKind::Other
        );
        assert_eq!(disk.bytes.len(), FRAME_BYTES + 3 + CRC_BYTES);
    }

    /// Seeded admission trace replayed by the independent B4 model. Every
    /// accepted record is synchronized before the next step, so the trace
    /// covers byte accounting and reservations, not queue slots.
    #[test]
    fn seeded_admission_trace() {
        const BUDGETS: [Budget; 4] = [
            Budget::Ordinary,
            Budget::Emergency,
            Budget::Control,
            Budget::Protected,
        ];
        const PARTS: [Part; 3] = [Part::Marker, Part::Response, Part::Unsent];
        let limits = Limits {
            ordinary_bytes: 8_192,
            emergency_bytes: 4_096,
            control_bytes: 3_072,
            protected_bytes: 1_024,
        };
        let lifecycle = |emergency: bool| Lifecycle {
            marker: 384,
            response: 240,
            unsent: 96,
            unsent_budget: if emergency {
                Budget::Protected
            } else {
                Budget::Control
            },
        };
        let mut digest = 0u64;
        for seed in 1..=16u64 {
            let scratch = Scratch::new();
            let journal = Journal::create(&scratch.0, identity(), limits).unwrap();
            let mut worker = JournalWorker::start(journal, [4, 2, 2]).unwrap();
            let mut state = seed;
            let mut next = move || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            };
            let mut open: Vec<(u64, Reservation, [usize; 3])> = Vec::new();
            let mut accepted = 0u64;
            for step in 0..200 {
                let operation = next() % 4;
                let line = match operation {
                    0 | 1 => {
                        let (budget, payload, result) = if operation == 0 {
                            let budget = BUDGETS[(next() % 4) as usize];
                            let payload = 1 + (next() % 400) as usize;
                            let result = worker
                                .try_append(Kind::Input, budget, vec![7; payload].into())
                                .map(|pending| pending.wait().unwrap().sequence());
                            (budget, payload, result)
                        } else {
                            let emergency = next() % 2 == 1;
                            let budget = BUDGETS[usize::from(emergency)];
                            let payload = 1 + (next() % 700) as usize;
                            let result = worker
                                .try_append_lifecycle(
                                    Kind::Intent,
                                    budget,
                                    vec![9; payload].into(),
                                    lifecycle(emergency),
                                )
                                .map(|(pending, reservation)| {
                                    let sequence = pending.wait().unwrap().sequence();
                                    open.push((sequence, reservation, [384, 240, 96]));
                                    sequence
                                });
                            (budget, payload, result)
                        };
                        let result = match result {
                            Ok(sequence) => {
                                accepted += 1;
                                assert_eq!(sequence, accepted);
                                format!("ok:{sequence}")
                            }
                            Err(Error::Quota(budget)) => format!("quota:{budget:?}"),
                            Err(error) => panic!("unexpected refusal {error:?}"),
                        };
                        format!(
                            "op={} budget={budget:?} payload={payload} result={result}",
                            if operation == 0 {
                                "append"
                            } else {
                                "lifecycle"
                            }
                        )
                    }
                    _ if open.is_empty() => "op=skip".to_owned(),
                    _ => {
                        let index = (next() % open.len() as u64) as usize;
                        let (intent, reservation, bounds) = &mut open[index];
                        let held: Vec<Part> = PARTS
                            .into_iter()
                            .filter(|part| reservation.holds(*part))
                            .collect();
                        let part = held[(next() % held.len() as u64) as usize];
                        let line = if operation == 2 {
                            let payload = 1 + (next() % bounds[part as usize] as u64) as usize;
                            let kind =
                                [Kind::Handoff, Kind::Response, Kind::RetiredUnsent][part as usize];
                            let sequence = worker
                                .try_append_reserved(
                                    kind,
                                    vec![5; payload].into(),
                                    reservation,
                                    part,
                                )
                                .unwrap()
                                .wait()
                                .unwrap()
                                .sequence();
                            accepted += 1;
                            assert_eq!(sequence, accepted);
                            format!(
                                "op=consume intent={intent} part={part:?} payload={payload} result=ok:{sequence}"
                            )
                        } else {
                            worker.release(reservation, part).unwrap();
                            format!("op=release intent={intent} part={part:?}")
                        };
                        if reservation.is_settled() {
                            drop(open.swap_remove(index));
                        }
                        line
                    }
                };
                let ledger = worker.ledger();
                for lane in 0..3 {
                    assert!(ledger.used[lane] + ledger.reserved[lane] <= ledger.limits[lane]);
                }
                let line = format!(
                    "b4_ledger seed={seed} step={step} {line} used={:?} reserved={:?}",
                    ledger.used, ledger.reserved
                );
                digest = line.bytes().fold(digest, |hash, byte| {
                    (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
                });
                println!("{line}");
            }
            let used = worker.ledger().used;
            for (_, mut reservation, _) in open.drain(..) {
                for part in PARTS {
                    if reservation.holds(part) {
                        worker.release(&mut reservation, part).unwrap();
                    }
                }
            }
            assert_eq!(worker.ledger().reserved, [0; 3]);
            drop(worker);
            let journal = Journal::reopen(&scratch.0, identity(), limits, |_| Ok(())).unwrap();
            assert_eq!(journal.used(), used);
            assert_eq!(journal.sequence(), accepted);
            println!("b4_ledger_reopen seed={seed} records={accepted} used={used:?}");
        }
        println!("b4_ledger_digest={digest:016x}");
    }
}
