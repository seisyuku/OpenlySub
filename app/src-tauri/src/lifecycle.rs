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
    drain: Arc<AtomicBool>,
    pub recording: bool,
    pub origin: Arc<std::sync::OnceLock<std::time::Instant>>,
    pub deferred: bool,
}

impl Ticket {
    pub fn draining(&self) -> bool { self.drain.load(Ordering::Acquire) }
    pub fn cancelled(&self) -> bool { self.cancel.load(Ordering::Acquire) }
    pub fn cancel(&self) { self.cancel.store(true, Ordering::Release); }
}

#[derive(Default)]
pub struct Lifecycle {
    phase: Phase,
    generation: u64,
    owner: Option<Ticket>,
    maintenance: bool,
    armed: bool,
    pub exiting: bool,
}

impl Lifecycle {
    pub fn phase(&self) -> Phase { self.phase }
    pub fn active(&self) -> bool { self.owner.is_some() }
    pub fn busy(&self) -> bool { self.active() || self.maintenance }

    pub fn reserve(&mut self) -> Result<Option<Ticket>, String> {
        self.reserve_session(false, false)
    }

    pub fn recording(&self) -> bool { self.owner.as_ref().is_some_and(|t| t.recording) }

    pub fn deferred(&self) -> bool { self.owner.as_ref().is_some_and(|t| t.deferred) }

    pub fn reserve_session(&mut self, recording: bool, deferred: bool) -> Result<Option<Ticket>, String> {
        if self.exiting || self.maintenance || self.phase == Phase::Stopping {
            return Err("E_SESSION_BUSY".into());
        }
        if self.active() { return Ok(None); }
        self.generation += 1;
        self.armed = false;
        let ticket = Ticket { origin: Arc::default(), id: self.generation, recording, deferred, drain: Arc::new(AtomicBool::new(false)), cancel: Arc::new(AtomicBool::new(false)) };
        self.owner = Some(ticket.clone());
        self.phase = Phase::Starting;
        Ok(Some(ticket))
    }

    pub fn arm(&mut self, ticket: &Ticket) -> bool {
        if !ticket.recording || self.phase != Phase::Starting || self.generation != ticket.id || ticket.cancelled() {
            return false;
        }
        self.armed = true;
        true
    }

    pub fn armed_id(&self) -> Option<u64> {
        self.owner.as_ref().filter(|t| self.armed && self.phase == Phase::Starting && !t.cancelled()).map(|t| t.id)
    }

    pub fn cue(&mut self, id: u64) -> Result<(), String> {
        if self.armed_id() != Some(id) { return Err("E_SESSION_BUSY".into()); }
        self.owner.as_ref().unwrap().origin.set(std::time::Instant::now()).map_err(|_| "E_SESSION_BUSY")?;
        self.armed = false;
        Ok(())
    }

    pub fn ready(&mut self, ticket: &Ticket) -> bool {
        if self.generation != ticket.id || self.phase != Phase::Starting || ticket.cancelled() {
            return false;
        }
        self.phase = Phase::Running;
        true
    }

    pub fn complete_recording(&mut self, id: u64) -> Result<(), String> {
        let owner = self.owner.as_ref().ok_or("E_SESSION_BUSY")?;
        if owner.id != id || !owner.recording || self.phase != Phase::Running {
            return Err("E_SESSION_BUSY".into());
        }
        self.phase = Phase::Stopping;
        owner.drain.store(true, Ordering::Release);
        Ok(())
    }

    pub fn stop(&mut self) -> bool {
        let Some(owner) = &self.owner else { return false };
        if self.phase == Phase::Stopping || owner.deferred && self.phase == Phase::Running { return false; }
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
    fn armed_recording_has_one_origin_and_rejects_stale_cues() {
        let mut state = Lifecycle::default();
        for deferred in [true, false] {
            let first = state.reserve_session(true, deferred).unwrap().unwrap();
            assert!(state.cue(first.id).is_err());
            assert!(state.arm(&first));
            assert!(state.stop());
            assert!(state.cue(first.id).is_err() && first.origin.get().is_none());
            state.finish(&first, false);
            let next = state.reserve_session(true, deferred).unwrap().unwrap();
            assert!(state.arm(&next));
            assert!(state.cue(first.id).is_err());
            state.cue(next.id).unwrap();
            assert!(next.origin.get().is_some() && state.cue(next.id).is_err());
            assert!(state.ready(&next));
            state.complete_recording(next.id).unwrap();
            assert!(next.draining());
            assert!(state.finish(&next, false));
        }
    }

    #[test]
    fn finish_only_drains_the_current_recording() {
        let mut state = Lifecycle::default();
        let first = state.reserve().unwrap().unwrap();
        assert!(state.ready(&first));
        assert!(state.complete_recording(first.id).is_err());
        state.stop();
        state.finish(&first, false);
        let recording = state.reserve_session(true, false).unwrap().unwrap();
        assert!(state.ready(&recording));
        assert!(state.complete_recording(first.id).is_err());
        state.complete_recording(recording.id).unwrap();
        assert!(recording.draining() && !recording.cancelled());
        assert!(!state.stop() && state.reserve().is_err());
        assert!(state.finish(&recording, false));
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
