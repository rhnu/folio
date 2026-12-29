//! Cancellation checkpoints shared by semantic queries and declaration validation.
use super::AnalysisCancelled;

pub(super) fn checkpoint(cancelled: &dyn Fn() -> bool) -> Result<(), AnalysisCancelled> {
    if cancelled() {
        Err(AnalysisCancelled)
    } else {
        Ok(())
    }
}

/// Check the adapter's cancellation predicate once per batch of inspected entries.
pub(super) struct Cancellation<'a> {
    cancelled: &'a dyn Fn() -> bool,
    remaining: u8,
}

impl<'a> Cancellation<'a> {
    pub(super) fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            cancelled,
            remaining: 0,
        }
    }

    pub(super) fn check(&mut self) -> Result<(), AnalysisCancelled> {
        if self.remaining == 0 {
            checkpoint(self.cancelled)?;
            self.remaining = 63;
        } else {
            self.remaining -= 1;
        }
        Ok(())
    }
}
