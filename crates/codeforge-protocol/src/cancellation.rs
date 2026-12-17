//! Cooperative cancellation signal shared by the verification pipeline,
//! transform apply/undo, and the MCP transport.
//!
//! The token is a cheap-to-clone handle over a single `AtomicBool`. Producers
//! poll `is_cancelled` at safe checkpoints; consumers call `cancel` once. The
//! API mirrors `tokio_util::sync::CancellationToken` closely enough that we
//! can drop the local copy if we ever adopt that crate.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    inner: Arc<TokenState>,
}

#[derive(Debug, Default)]
struct TokenState {
    flag: AtomicBool,
}

impl PartialEq for CancellationToken {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for CancellationToken {}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.inner.flag.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.flag.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_cancellation_state() {
        let token = CancellationToken::new();
        let clone = token.clone();
        assert!(!token.is_cancelled());
        clone.cancel();
        assert!(token.is_cancelled());
    }

    #[test]
    fn equality_tracks_underlaying_arc() {
        let a = CancellationToken::new();
        let b = a.clone();
        let c = CancellationToken::new();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
