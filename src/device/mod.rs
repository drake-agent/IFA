//! The phone: one session per daemon over a raw link. The link is private
//! to the session; input leaves only through the session's gated methods,
//! each judged by the input gate (`gate`) first.

mod apps_cache;
#[cfg(test)]
pub mod fake;
pub mod gate;
pub mod pause;
pub mod phone;
pub mod session;
