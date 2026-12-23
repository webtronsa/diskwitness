//! Upkeep tools: files stored more than once, what starts by itself, and a
//! Windows that does not start. Unlike the recovery crates these change the
//! computer, so they do what can be taken back: files go to the Recycle Bin or
//! Trash, startup items are switched off rather than deleted, and startup
//! records are copied before a repair.

pub mod boot;
pub mod dupes;
pub mod launchd;
pub mod startup;
