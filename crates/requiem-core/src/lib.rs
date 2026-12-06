//! Domain types, provider and engine traits, the session actor, and the files a user keeps.

mod files;
mod session;
mod types;

#[cfg(any(test, feature = "test-util"))]
pub mod testing;

#[cfg(test)]
mod tests;

pub use files::replace_private;
pub use session::{
    PagePart, PagesSink, PersistSink, PersistState, SavedCollection, SavedPages, Session,
    SessionConfig,
};
pub use types::*;
