//! How this machine reaches a database server.
//!
//! * [`route`] — the route a pool dials through (direct, or a tunnel), with
//!   one owner. Drivers ask it where to dial instead of opening tunnels
//!   themselves.

pub mod route;
