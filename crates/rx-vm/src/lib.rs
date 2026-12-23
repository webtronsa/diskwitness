//! From a drive to a virtual machine.
//!
//! [`convert`] copies a drive, a partition or an image to a virtual disk file;
//! the source is only ever read. [`machines`] finds VirtualBox, VMware and
//! Hyper-V, lists their virtual machines and attaches such a file to one that
//! is switched off, or to a new one. A virtual machine writes to the file,
//! never to the original drive.

pub mod convert;
pub mod format;
pub mod machines;
mod place;
mod table;
mod tools;

pub use convert::{check, convert, Converted, Options};
pub use format::Format;
pub use machines::{attach, detect, list, App, Attached, Machine, Target};
