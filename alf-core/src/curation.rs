//! Curation types: approved edits to a live store and their results.
//!
//! Implements the data types of the adapter operation `apply_edits`
//! (specification Section 6.5) and the content hash rule (Section 6.5.1).
//! Edits and results are not part of an `.alf` file or a delta bundle.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ids::sha256_hex;

pub mod files;
pub mod markdown;

/// The layer that an edit changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Memory,
    Identity,
    Principal,
}

/// What an edit does. The layers `Identity` and `Principal` accept only
/// `Update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Create,
    Update,
    Delete,
}

/// One approved edit, as the service sends it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Edit {
    pub id: Uuid,
    pub layer: Layer,
    pub operation: Operation,
    /// The target in its layer. `None` for a create.
    pub target_key: Option<String>,
    /// The full new text of the target. `None` for a delete.
    pub content: Option<String>,
    /// The [`content_hash`] of `content`. `None` for a delete.
    pub content_hash: Option<String>,
    /// The [`content_hash`] of the text that the author of the edit saw.
    /// `None` for a create.
    pub base_hash: Option<String>,
    /// For a create that explains another edit: the ID of that edit.
    pub note_for: Option<Uuid>,
}

/// What the adapter did with one edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The adapter wrote the edit.
    Applied {
        /// For a create, the key of the new record.
        target_key: String,
        /// The [`content_hash`] of the record as the store holds it after the
        /// write. It can differ from the hash of the edit. `None` for a delete.
        written_hash: Option<String>,
        /// The files that the adapter wrote.
        wrote: Vec<PathBuf>,
    },
    /// The store already holds the result of the edit. Nothing was written.
    AlreadyApplied {
        target_key: String,
        /// `None` for a delete.
        written_hash: Option<String>,
    },
    /// The current content differs from the base of the edit. Nothing was
    /// written.
    NeedsReview { current_hash: String },
    /// The adapter cannot apply the edit. Nothing was written.
    Failed { reason: String },
    /// The store is busy. Nothing was written. The edit stays approved, and the
    /// next sync tries again.
    Deferred { reason: String },
}

/// The result of one edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditResult {
    pub edit_id: Uuid,
    pub outcome: Outcome,
}

impl EditResult {
    /// A result with the outcome [`Outcome::Failed`].
    pub fn failed(edit_id: Uuid, reason: impl Into<String>) -> Self {
        Self {
            edit_id,
            outcome: Outcome::Failed {
                reason: reason.into(),
            },
        }
    }
}

/// The content hash of `text` (specification Section 6.5.1): `sha256:` and the
/// lowercase hex SHA-256 of the text without its trailing white space.
pub fn content_hash(text: &str) -> String {
    format!("sha256:{}", sha256_hex(text.trim_end().as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn content_hash_matches_the_specification_vectors() {
        #[derive(Deserialize)]
        struct Vector {
            name: String,
            text: String,
            hash: String,
        }
        #[derive(Deserialize)]
        struct VectorFile {
            vectors: Vec<Vector>,
        }

        // A copy of `schemas/content-hash-vectors.json` from
        // https://github.com/agent-life/agent-life-data-format. Do not edit the
        // copy: change the source, then copy the file again.
        let file: VectorFile =
            serde_json::from_str(include_str!("../tests/fixtures/content-hash-vectors.json"))
                .unwrap();
        assert_eq!(file.vectors.len(), 15);
        for v in &file.vectors {
            assert_eq!(content_hash(&v.text), v.hash, "vector: {}", v.name);
        }
    }

    #[test]
    fn edit_reads_the_service_json() {
        let edits: Vec<Edit> = serde_json::from_value(serde_json::json!([
            {
                "id": "0193f1c2-5d0e-7a40-9c1e-2f6b8d3a1e01",
                "layer": "memory",
                "operation": "update",
                "target_key": "0193a9e0-11aa-7b2c-8d3e-4f5a6b7c8d9e",
                "content": "new",
                "content_hash": "sha256:aa",
                "base_hash": "sha256:bb",
                "note_for": null
            },
            {
                "id": "0193f1c2-5d0f-7a40-9c1e-2f6b8d3a1e02",
                "layer": "memory",
                "operation": "create",
                "target_key": null,
                "content": "note",
                "content_hash": "sha256:cc",
                "base_hash": null,
                "note_for": "0193f1c2-5d0e-7a40-9c1e-2f6b8d3a1e01"
            }
        ]))
        .unwrap();
        assert_eq!(edits[0].layer, Layer::Memory);
        assert_eq!(edits[0].operation, Operation::Update);
        assert_eq!(edits[0].base_hash.as_deref(), Some("sha256:bb"));
        assert_eq!(edits[1].operation, Operation::Create);
        assert_eq!(edits[1].target_key, None);
        assert_eq!(edits[1].note_for, Some(edits[0].id));
    }
}
