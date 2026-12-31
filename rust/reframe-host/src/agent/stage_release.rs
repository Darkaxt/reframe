//! Deliver already-committed stage receipts after the trusted host releases a registered lease.
use crate::stage_adapter::StageServices;
use reframe_agent::{StageSession, WindowsIdentityObserver};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
};

const IDLE: u8 = 0;
const RUNNING: u8 = 1;
const QUEUED: u8 = 2;

#[derive(Default)]
pub(super) struct Release(AtomicU8);

/// Shared references let a running turn finish cancellation without releasing its
/// lock under the writer. Background delivery can only start after the last reference drops.
pub(super) struct Owner {
    lease: Option<StageSession>,
    profile: PathBuf,
    release: Arc<Release>,
}

impl Owner {
    pub(super) fn new(lease: StageSession, profile: PathBuf, release: Arc<Release>) -> Arc<Self> {
        Arc::new(Self {
            lease: Some(lease),
            profile,
            release,
        })
    }

    pub(super) fn lease(&self) -> &StageSession {
        self.lease.as_ref().expect("stage owner has not been retired")
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        drop(self.lease.take());
        self.release.flush(self.profile.clone());
    }
}

impl Release {
    fn signal(&self) -> bool {
        self.0.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            Some(if state == IDLE { RUNNING } else { QUEUED })
        }) == Ok(IDLE)
    }

    fn finish_pass(&self) -> bool {
        self.0.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            Some(if state == QUEUED { RUNNING } else { IDLE })
        }) == Ok(QUEUED)
    }

    fn flush(self: &Arc<Self>, profile: PathBuf) {
        if !self.signal() {
            return;
        }
        let flight = self.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("agent-stage-delivery".into())
            .spawn(move || loop {
                // The engine checks its pending marker first and validates each receipt's
                // original registration and ownership under the shared writer lock.
                let outcome = std::panic::catch_unwind(|| {
                    reframe_stage::flush_committed(&profile, &WindowsIdentityObserver, &StageServices)
                });
                match outcome {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => eprintln!("Stage committed delivery deferred: {e}"),
                    Err(_) => eprintln!("Stage committed delivery panicked; inspect pending receipts before retrying"),
                }
                // Only another owner release can schedule another pass. A busy or offline
                // result on its own never triggers a retry.
                if !flight.finish_pass() {
                    break;
                }
            })
        {
            self.0.store(IDLE, Ordering::Release);
            eprintln!("Stage committed delivery did not start: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_releases_coalesce_but_are_not_lost() {
        let release = Release::default();
        assert!(release.signal());
        assert!(!release.signal());
        assert!(!release.signal());
        assert!(release.finish_pass());
        assert!(!release.finish_pass());
        assert!(release.signal());
        assert!(!release.finish_pass());
    }
}
