//! Test-only: tests share one process, and TASKFLOW_HOME is process-global.
//! Every test that sets it holds this lock for its whole body.
use std::sync::{Mutex, MutexGuard};

static HOME: Mutex<()> = Mutex::new(());

pub fn home_lock() -> MutexGuard<'static, ()> {
    HOME.lock().unwrap_or_else(|e| e.into_inner())
}
