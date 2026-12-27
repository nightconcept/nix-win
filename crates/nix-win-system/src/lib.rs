//! Machine and desktop settings of a Windows PC, each of which can be read, compared, applied and
//! put back.
//!
//! [`Setting`] is one wanted setting, in the `kind` and `value` form of a plan entry. Its `read`
//! gives a JSON state to record before the first `apply`, and `undo` puts that state back. A
//! setting for which [`Setting::needs_admin`] holds goes through [`elevate`], which starts one
//! administrator process for all of them.
//!
//! Everything reaches Windows through the traits in [`Pc`]. `testing` has a PC in memory.

mod registry;
mod setting;
mod win;

pub mod pc;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use pc::Pc;
pub use registry::{
    Data, Hive, Key, LiveRegistry, RawValue, Registry, RegistryValue, ValueState,
    explorer_reads_at_start, nova_nix_takes,
};
pub use setting::{Comparison, Kind, Outcome, Setting};
