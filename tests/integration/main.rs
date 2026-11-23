//! Drives the hook chain end to end against a server that answers like Telegram, so the
//! calls a turn makes, their order, what each replies to and the notification each
//! carries are checked without a network or a chat.

mod architecture;
mod chat;
mod common;
mod review;
mod topics;
mod turns;
