//! Windows can leave a synchronous recv pending after socket shutdown. Bound
//! that wait below TLS without restarting a request or losing TLS framing.
//! Transport API: https://github.com/algesten/ureq/tree/3.6.0/src/unversioned/transport
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use ureq::{
    unversioned::{
        resolver::DefaultResolver,
        transport::{Buffers, ConnectionDetails, Connector, NativeTlsConnector, NextTimeout, TcpConnector, Transport},
    },
    Error,
};

#[derive(Debug, Default, Clone)]
pub struct Stop(Arc<AtomicBool>, Arc<AtomicBool>);
impl Stop {
    fn check(&self) -> Result<(), Error> {
        if self.0.load(Ordering::Acquire) {
            return Err(Error::Io(io::Error::other("Cancelled")));
        }
        Ok(())
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn agent(&self, config: ureq::config::Config) -> ureq::Agent {
        self.with_resolver(config, DefaultResolver::default())
    }
    pub(crate) fn from_flag(cancel: Arc<AtomicBool>) -> Self {
        Self(cancel, Arc::default())
    }
    pub(crate) fn transmitted(&self) -> bool {
        self.1.load(Ordering::Acquire)
    }
    pub(crate) fn with_resolver(
        &self,
        config: ureq::config::Config,
        resolver: impl ureq::unversioned::resolver::Resolver,
    ) -> ureq::Agent {
        let chain = ().chain(TcpConnector::default()).chain(self.clone()).chain(NativeTlsConnector::default());
        ureq::Agent::with_parts(config, chain, resolver)
    }
}
#[derive(Debug)]
pub struct Interruptible<T>(T, Stop);
impl<T: Transport> Connector<T> for Stop {
    type Out = Interruptible<T>;
    fn connect(&self, _: &ConnectionDetails<'_>, transport: Option<T>) -> Result<Option<Self::Out>, Error> {
        self.check()?;
        Ok(transport.map(|tcp| Interruptible(tcp, self.clone())))
    }
}
impl<T: Transport> Transport for Interruptible<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.0.buffers()
    }
    fn is_open(&mut self) -> bool {
        self.0.is_open()
    }
    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.1.check()?;
        // Below TLS: a failed handshake is conservatively uncertain, but DNS and connect failures are not.
        self.1 .1.store(true, Ordering::Release);
        self.0.transmit_output(amount, timeout)
    }
    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let start = Instant::now();
        let budget = timeout.for_read();
        let slice = Duration::from_millis(500);
        loop {
            self.1.check()?;
            let remaining = if budget.after.is_not_happening() {
                Duration::MAX
            } else {
                budget.after.saturating_sub(start.elapsed())
            };
            if remaining.is_zero() {
                return Err(Error::Timeout(budget.reason));
            }
            let wait = NextTimeout {
                after: remaining.min(slice).into(),
                ..budget
            };
            match self.0.await_input(wait) {
                Err(Error::Timeout(_)) if remaining > slice => continue,
                result => return result,
            }
        }
    }
}
