//! Commands reserve slots here. The owner does all blocking work outside this lock.
use serde::Serialize;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Starting,
    Running,
    Stopping,
    Failed,
}

#[derive(Clone)]
pub struct Ticket {
    pub id: u64,
    cancel: Arc<AtomicBool>,
}

impl Ticket {
    pub fn cancelled(&self) -> bool { self.cancel.load(Ordering::Acquire) }
    pub fn cancel(&self) { self.cancel.store(true, Ordering::Release); }
}

#[derive(Default)]
pub struct Lifecycle {
    phase: Phase,
    generation: u64,
    owner: Option<Ticket>,
    maintenance: bool,
    pub exiting: bool,
}

impl Lifecycle {
    pub fn phase(&self) -> Phase { self.phase }
    pub fn active(&self) -> bool { self.owner.is_some() }
    pub fn busy(&self) -> bool { self.active() || self.maintenance }

    pub fn reserve(&mut self) -> Result<Option<Ticket>, String> {
        if self.exiting || self.maintenance || self.phase == Phase::Stopping {
            return Err("E_SESSION_BUSY".into());
        }
        if self.active() { return Ok(None); }
        self.generation += 1;
        let ticket = Ticket { id: self.generation, cancel: Arc::new(AtomicBool::new(false)) };
        self.owner = Some(ticket.clone());
        self.phase = Phase::Starting;
        Ok(Some(ticket))
    }

    pub fn ready(&mut self, ticket: &Ticket) -> bool {
        if self.generation != ticket.id || self.phase != Phase::Starting || ticket.cancelled() {
            return false;
        }
        self.phase = Phase::Running;
        true
    }

    pub fn stop(&mut self) -> bool {
        let Some(owner) = &self.owner else { return false };
        if self.phase == Phase::Stopping { return false; }
        owner.cancel();
        self.phase = Phase::Stopping;
        true
    }

    pub fn finish(&mut self, ticket: &Ticket, failed: bool) -> bool {
        if !self.active() || self.generation != ticket.id { return false; }
        self.owner = None;
        self.phase = if failed { Phase::Failed } else { Phase::Idle };
        true
    }
}

pub struct Maintenance<'a>(&'a Mutex<Lifecycle>);

impl<'a> Maintenance<'a> {
    pub fn begin(slot: &'a Mutex<Lifecycle>) -> Result<Self, String> {
        let mut state = slot.lock().unwrap();
        if state.busy() || state.exiting { return Err("E_SESSION_BUSY".into()); }
        state.maintenance = true;
        Ok(Self(slot))
    }
}

impl Drop for Maintenance<'_> {
    fn drop(&mut self) { self.0.lock().unwrap().maintenance = false; }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_blocks_late_ready_and_stale_finish() {
        let mut s = Lifecycle::default();
        for _ in 0..100 {
            let old = s.reserve().unwrap().unwrap();
            assert!(s.reserve().unwrap().is_none());
            assert!(s.stop());
            assert!(!s.ready(&old) && !s.stop() && old.cancelled());
            assert!(s.reserve().is_err());
            assert!(s.finish(&old, false));
            let new = s.reserve().unwrap().unwrap();
            assert!(!s.finish(&old, true));
            assert!(s.ready(&new));
            assert!(s.finish(&new, true));
            assert_eq!(s.phase(), Phase::Failed);
            assert!(!s.finish(&new, false));
        }
    }

    #[test]
    fn engine_operations_exclude_sessions_both_ways() {
        let slot = Mutex::new(Lifecycle::default());
        let lease = Maintenance::begin(&slot).unwrap();
        assert!(slot.lock().unwrap().reserve().is_err());
        drop(lease);
        let ticket = slot.lock().unwrap().reserve().unwrap().unwrap();
        assert!(Maintenance::begin(&slot).is_err());
        slot.lock().unwrap().stop();
        assert!(Maintenance::begin(&slot).is_err());
        slot.lock().unwrap().finish(&ticket, false);
        assert!(Maintenance::begin(&slot).is_ok());
    }
}
