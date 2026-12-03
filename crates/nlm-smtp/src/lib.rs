//! E-mail receiver for NAS notifications (M3).
//!
//! [`Session`] is a small SMTP server state machine (RFC 5321 subset: EHLO/HELO, STARTTLS,
//! AUTH PLAIN / LOGIN, MAIL, RCPT, DATA, RSET, NOOP, QUIT). It never relays: a received message
//! only becomes a notification ([`to_notification`]). The service runs it on the direct link's
//! host address only; TLS itself (STARTTLS / implicit) is done by the transport.

pub mod convert;
pub mod session;

pub use convert::to_notification;
pub use session::{Envelope, Limits, Output, Policy, Session};
