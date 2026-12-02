//! Images in a conversation message (DPES-1250, migration 0118).
//!
//! A user message may carry images. The turn's transaction writes them with the message's
//! `user_message` entry. The transcript reads their metadata, and the bytes come one image at a
//! time. A history clear and transcript retention delete them with their entries.

use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::{SqliteStore, StoreError};

/// One image to store with a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAttachment {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// One stored image, without its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentMeta {
    pub id: String,
    pub entry_id: String,
    /// The image's position in its message, from 0.
    pub ordinal: i64,
    pub mime_type: String,
    pub byte_size: i64,
}

/// One stored image with its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentBytes {
    pub id: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Writes a message's images in its turn's transaction. An id comes from the turn and the image's
/// position, with the scheme of the daemon's `idempotency::stable_id`, which this crate cannot call.
pub(crate) async fn insert_attachments(
    connection: &mut SqliteConnection,
    conversation_id: &str,
    turn_id: &str,
    entry_id: &str,
    attachments: &[NewAttachment],
) -> Result<(), StoreError> {
    for (ordinal, attachment) in attachments.iter().enumerate() {
        let id = format!(
            "conversation-attachment-{:x}",
            Sha256::digest(format!("{turn_id}:{ordinal}"))
        );
        sqlx::query(
            "INSERT INTO conversation_attachments \
             (id, entry_id, conversation_id, turn_id, ordinal, mime_type, byte_size, bytes) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(entry_id)
        .bind(conversation_id)
        .bind(turn_id)
        .bind(i64::try_from(ordinal).unwrap_or(i64::MAX))
        .bind(&attachment.mime_type)
        .bind(i64::try_from(attachment.bytes.len()).unwrap_or(i64::MAX))
        .bind(&attachment.bytes)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

impl SqliteStore {
    /// The metadata of the images of the messages `entry_ids` name, ordered by entry and position.
    /// No bytes are read; [`Self::conversation_attachment`] reads one image.
    pub fn conversation_attachments_for_entries(
        &self,
        entry_ids: &[String],
    ) -> Result<Vec<AttachmentMeta>, StoreError> {
        let entry_ids = serde_json::to_string(entry_ids)?;
        self.call(move |pool| async move {
            sqlx::query(
                "SELECT id, entry_id, ordinal, mime_type, byte_size FROM conversation_attachments \
                 WHERE entry_id IN (SELECT value FROM json_each(?)) ORDER BY entry_id, ordinal",
            )
            .bind(entry_ids)
            .fetch_all(&pool)
            .await?
            .iter()
            .map(decode_meta)
            .collect()
        })
    }

    /// One stored image with its bytes, or `None` for an unknown id.
    pub fn conversation_attachment(&self, id: &str) -> Result<Option<AttachmentBytes>, StoreError> {
        let id = id.to_owned();
        self.call(move |pool| async move {
            sqlx::query("SELECT id, mime_type, bytes FROM conversation_attachments WHERE id = ?")
                .bind(id)
                .fetch_optional(&pool)
                .await?
                .map(decode_bytes)
                .transpose()
        })
    }
}

fn decode_meta(row: &SqliteRow) -> Result<AttachmentMeta, StoreError> {
    Ok(AttachmentMeta {
        id: row.try_get("id")?,
        entry_id: row.try_get("entry_id")?,
        ordinal: row.try_get("ordinal")?,
        mime_type: row.try_get("mime_type")?,
        byte_size: row.try_get("byte_size")?,
    })
}

fn decode_bytes(row: SqliteRow) -> Result<AttachmentBytes, StoreError> {
    Ok(AttachmentBytes {
        id: row.try_get("id")?,
        mime_type: row.try_get("mime_type")?,
        bytes: row.try_get("bytes")?,
    })
}
