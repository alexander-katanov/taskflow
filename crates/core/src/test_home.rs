//! Test-only, shared by the test builds of both crates (`tf` includes this file by path: tf-core is
//! built without cfg(test) there). Before `main`, HOME and TASKFLOW_HOME point at a scratch folder,
//! so no test can read or write the user's `~/.taskflow`, whatever the shell had set.
//!
//! A hand-run ignored test that needs a prepared tracker names it in TF_TEST_HOME.

use std::path::PathBuf;
use std::sync::OnceLock;

static SCRATCH: OnceLock<PathBuf> = OnceLock::new();

extern "C" {
    fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
}

/// Runs before `main`, while the process has one thread.
extern "C" fn isolate() {
    let dir = std::env::temp_dir().join(format!("tf-test-home-{}", std::process::id()));
    // no scratch folder, no tests: a panic here aborts the process
    std::fs::create_dir_all(&dir).expect("scratch home for tests");
    let home = match std::env::var_os("TF_TEST_HOME") {
        Some(h) => PathBuf::from(h),
        None => dir.join(".taskflow"),
    };
    std::env::set_var("HOME", &dir);
    std::env::set_var("TASKFLOW_HOME", home);
    // these lead out of the scratch folder too: another tf binary, the real claude config
    std::env::remove_var("TF_EXE");
    std::env::remove_var("CLAUDE_CONFIG_DIR");
    let _ = SCRATCH.set(dir);
    // SAFETY: registers a plain function with no arguments
    unsafe { atexit(cleanup) };
}

extern "C" fn cleanup() {
    if let Some(dir) = SCRATCH.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[used]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func,mod_init_funcs")]
#[cfg_attr(not(target_os = "macos"), link_section = ".init_array")]
static ISOLATE: extern "C" fn() = isolate;

#[test]
fn tests_run_in_a_scratch_home() {
    let dir = SCRATCH.get().expect("the scratch home is set up before any test");
    assert!(dir.starts_with(std::env::temp_dir()));
    assert_eq!(std::env::var_os("HOME"), Some(dir.clone().into_os_string()));
    if std::env::var_os("TF_TEST_HOME").is_none() {
        // other tests point it at their own scratch folders, never outside the temp folder
        if let Some(h) = std::env::var_os("TASKFLOW_HOME") {
            // macOS: the temp folder is a symlink, and some tests resolve it
            let tmp = std::env::temp_dir();
            let resolved = tmp.canonicalize().unwrap_or_else(|_| tmp.clone());
            assert!([tmp, resolved].iter().any(|t| PathBuf::from(&h).starts_with(t)), "{h:?}");
        }
    }
}
