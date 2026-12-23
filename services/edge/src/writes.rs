//! A claim can be released only when no external effect is possible.
use std::sync::{Arc, Mutex};

#[derive(Debug, Default, Clone)]
pub(crate) struct Writes(Option<Arc<Mutex<State>>>);

#[derive(Debug, Default)]
struct State {
    begun: usize,
    closed: bool,
}

impl Writes {
    pub fn claimed() -> Self {
        Self(Some(Arc::default()))
    }
    pub fn is_claimed(&self) -> bool {
        self.0.is_some()
    }
    pub fn begin(&self) -> std::io::Result<()> {
        if let Some(state) = &self.0 {
            let mut state = state.lock().expect("claim state");
            if state.closed {
                return Err(std::io::Error::other("claim has ended"));
            }
            state.begun += 1;
        }
        Ok(())
    }
    pub fn unsent(&self) {
        if let Some(state) = &self.0 {
            state.lock().expect("claim state").begun -= 1;
        }
    }
    pub fn close(&self) -> bool {
        self.0.as_ref().is_some_and(|state| {
            let mut state = state.lock().expect("claim state");
            state.closed = true;
            state.begun != 0
        })
    }
}
