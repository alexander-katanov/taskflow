//! Test-only: tests share one process, and its environment (TASKFLOW_HOME and the rest) is
//! process-global. Every test that changes it holds this lock for its whole body.
use std::sync::{Mutex, MutexGuard};

static HOME: Mutex<()> = Mutex::new(());

pub fn home_lock() -> MutexGuard<'static, ()> {
    HOME.lock().unwrap_or_else(|e| e.into_inner())
}
