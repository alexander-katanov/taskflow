//! Seams for the outside world: git, gh, claude and tmux. Each is a trait with a real
//! implementation that runs the program; orchestration code takes the traits so tests can
//! substitute fakes.

pub mod age;
pub mod claude;
pub mod exec;
#[cfg(test)]
pub mod fakes;
#[allow(dead_code)]
pub mod gh;
pub mod git;
pub mod hub;
pub mod procs;
pub mod secrets;
pub mod sha256;
pub mod tar;
#[allow(dead_code)]
pub mod tmux;
pub mod wait;

pub use claude::{ClaudeRunner, RealClaude};
#[allow(unused_imports)]
pub use gh::{Gh, RealGh};
pub use git::{Git, RealGit};
pub use procs::{Procs, RealProcs};
#[allow(unused_imports)]
pub use tmux::{RealTmux, Tmux};
