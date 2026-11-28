use swiftsay_core::SessionId;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Capturing(SessionId),
    Processing(SessionId),
}

/// Grants exactly one completion per start/stop pair. A late event from a
/// cancelled or superseded request cannot claim a newer recording.
#[derive(Default)]
pub struct Session {
    phase: Phase,
    generation: u64,
}

impl Session {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn start(&mut self) -> Option<SessionId> {
        if self.phase != Phase::Idle {
            return None;
        }
        self.generation = self.generation.checked_add(1)?;
        let id = SessionId(self.generation);
        self.phase = Phase::Capturing(id);
        Some(id)
    }

    pub fn stop(&mut self) -> Option<SessionId> {
        let Phase::Capturing(id) = self.phase else {
            return None;
        };
        self.phase = Phase::Processing(id);
        Some(id)
    }

    pub fn complete(&mut self, id: SessionId) -> bool {
        if self.phase != Phase::Processing(id) {
            return false;
        }
        self.cancel();
        true
    }

    pub fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn competing_start_repeat_stop_and_repeat_completion_are_ignored() {
        let mut state = Session::default();
        let id = state.start().unwrap();
        assert!(state.start().is_none());
        assert_eq!(state.stop(), Some(id));
        assert!(state.stop().is_none());
        assert!(state.complete(id));
        assert!(!state.complete(id));
    }

    #[test]
    fn cancellation_invalidates_old_upload_while_new_session_processes() {
        let mut state = Session::default();
        let old = state.start().unwrap();
        state.stop();
        state.cancel();
        let new = state.start().unwrap();
        state.stop();
        assert!(!state.complete(old));
        assert!(state.complete(new));
    }
}
