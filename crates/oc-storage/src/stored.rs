//! Stored message rows as v2.2 writes them: assistant parts that a newer release moved to
//! `session_part` (`core/src/session/history.ts` `withParts`, `projector.ts` `writeParts`) and media
//! kept in `blob` behind `media:<sha256>` refs (`core/src/session/blob.ts`).
//!
//! With `experimental.part_rows` off (the default), opencode-rs writes part rows only for an assistant message inserted with
//! content and for the parts a fork copies, and keeps a message's existing part rows up to date; with it on, the
//! projector writes every assistant part as its own row (`projector.rs` `partRowWrites`). Reads fold them back either
//! way. Blobs are written where the session's location sets `experimental.media_blob` (the projector's
//! `Committing::media`, imports), read back inline or kept as refs for clients that opt in, and released.

mod describe;
mod externalize;
mod hydrate;
mod parts;
mod refs;
mod release;

pub use self::describe::{
    Meta, describe, keep_inbox_refs, keep_refs, parse_object, restore_refs, without_refs,
};
pub use self::externalize::{Pending, Taken, externalize, record_taken, save, split};
pub use self::hydrate::{hydrate, hydrate_inbox, read_blob, restore};
use self::hydrate::{inline_file, inline_tool_item};
pub use self::parts::{MessageRow, insert_parts, part_rows, with_parts, write_parts};
use self::parts::{any_rows, placeholders};
pub use self::refs::{hashes_of, is_media_ref};
use self::refs::{is_file_ref, is_tool_file_ref, ref_hash, str_field, tool_items_mut};
use self::release::record_hashes;
pub use self::release::{record_refs, release_from, release_message, release_session, sync_refs};

/// `PartQueryBatchSize` / blob batches: ids per `IN (...)` query.
pub const BATCH: usize = 500;
