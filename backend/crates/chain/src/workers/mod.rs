//! Background workers for the chain service.
//!
//! Each worker owns a polling loop and delegates network I/O to the chain
//! clients or senders registered with it.

pub mod withdrawal;

pub use withdrawal::{BatchResult, WithdrawalJob, WithdrawalSender, WithdrawalWorker};
