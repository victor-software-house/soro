//! Integration test suite for `soro-git`.

mod checkout_dirty;
mod common;
mod fetch_checkout;
mod fetch_edge_cases;
mod git_ops;
#[cfg(feature = "push")]
mod smart_http_deltas;
