//! The classic server's durable writes use the keeper's durability module.

pub use crate::stream::keeper::durability::{SyncMode, sync_directory, sync_file};
