//! Filesystem ownership for one provisioned Testnet API wallet.

use mm_domain::SessionId;
use mm_hyperliquid::exchange::WalletAddress;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"MMSIGN\0\x01";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Binding {
    pub signer: WalletAddress,
    pub trading_account: WalletAddress,
    pub session: SessionId,
    pub config_digest: [u8; 32],
}

impl Binding {
    fn encode(self) -> [u8; 88] {
        let mut bytes = [0; 88];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..28].copy_from_slice(&self.signer.bytes());
        bytes[28..48].copy_from_slice(&self.trading_account.bytes());
        bytes[48..56].copy_from_slice(&self.session.get().to_le_bytes());
        bytes[56..].copy_from_slice(&self.config_digest);
        bytes
    }
}

/// Keep this guard for the lifetime of the WAL, signer and transport owner.
/// All processes for this signing address must use the provisioned root.
/// The lock file is never removed or recreated to recover a lock.
pub struct SignerStore {
    _lock: File,
    journal_path: PathBuf,
}

impl SignerStore {
    pub fn provision(root: &Path, binding: Binding) -> io::Result<Self> {
        Self::open(root, binding, true)
    }

    pub fn reopen(root: &Path, binding: Binding) -> io::Result<Self> {
        Self::open(root, binding, false)
    }

    fn open(root: &Path, binding: Binding, provision: bool) -> io::Result<Self> {
        if binding.signer == binding.trading_account || binding.config_digest == [0; 32] {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let root = root.canonicalize()?;
        let base = binding.signer.to_string();
        let lock_path = root.join(format!("{base}.lock"));
        if !provision && !lock_path.symlink_metadata()?.file_type().is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(provision)
            .open(lock_path)?;
        lock.try_lock().map_err(io::Error::from)?;
        if provision {
            lock.write_all(&binding.encode())?;
            lock.sync_all()?;
            #[cfg(unix)]
            File::open(&root)?.sync_all()?;
        } else {
            let mut stored = [0; 88];
            lock.read_exact(&mut stored)?;
            if stored != binding.encode() || lock.read(&mut [0])? != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(Self {
            _lock: lock,
            journal_path: root.join(format!("{base}.wal")),
        })
    }

    pub fn journal_path(&self) -> &Path {
        &self.journal_path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signer_has_one_store_and_state_binding_in_the_provisioned_root() {
        let root = std::env::temp_dir().join(format!("mm-signing-store-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let result = std::panic::catch_unwind(|| {
            let binding = Binding {
                signer: WalletAddress::parse("0x0101010101010101010101010101010101010101").unwrap(),
                trading_account: WalletAddress::parse("0x0202020202020202020202020202020202020202")
                    .unwrap(),
                session: SessionId::new(1).unwrap(),
                config_digest: [3; 32],
            };
            let held = SignerStore::provision(&root, binding).unwrap();
            assert!(SignerStore::provision(&root, binding).is_err());
            assert!(SignerStore::reopen(&root.join("."), binding).is_err());
            let path = held.journal_path().to_owned();
            drop(held);
            // Crash-test children may transiently inherit the file handle
            // between process creation and execution of the test binary.
            let reopen = |binding| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                loop {
                    match SignerStore::reopen(&root, binding) {
                        Err(error)
                            if error.kind() == io::ErrorKind::WouldBlock
                                && std::time::Instant::now() < deadline =>
                        {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        result => break result,
                    }
                }
            };
            let other = Binding {
                session: SessionId::new(2).unwrap(),
                ..binding
            };
            assert_eq!(
                reopen(other).err().unwrap().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(reopen(binding).unwrap().journal_path(), path);
        });
        std::fs::remove_dir_all(&root).unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
