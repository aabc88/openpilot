//! Voice-assistant bridge: same-origin permission stores, services, adapters, and HTTP routes.
//! Port of `openpilot/selfdrive/ssikssik/server/{features,services}/assistant_*.py`.
pub mod adapters;
pub mod http;
#[cfg(test)]
mod http_tests;
pub mod permissions;
pub mod services;
