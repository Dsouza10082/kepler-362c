//! The database of the agent bridge (`xt-bridge`): its jobs, the posts of the other agents and
//! who was last seen. One file, outside every `<data_root>/<agent_id>/`, owned by the process
//! that runs the bridge.
//!
//! This crate knows nothing about a job: a record is a key, a kind and a JSON document that the
//! bridge writes and reads back. Every write is one durable transaction, so a job that the caller
//! was told is stored survives a crash of the bridge.

use std::path::Path;

use tacdb::{Connection, DataParams, DataValue};
use tokio::sync::Mutex;

use crate::actor;
use crate::config::BridgeConfig;
use crate::error::{ErrorKind, StorageError, from_sdk};
use crate::queries;

/// Rows per page of [`BridgeDb::load`].
const PAGE_ROWS: i64 = 64;
/// Key and document of the record that names the layout of this database.
const SCHEMA_UK: &str = "schema";
const SCHEMA_KIND: &str = "schema";
pub const BRIDGE_SCHEMA_VERSION: &str = "1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeRecord {
    /// Unique key. `load` returns the records in key order.
    pub uk: String,
    pub kind: String,
    pub doc: String,
}

/// The open database. Calls are serialized: the bridge connection is one serial channel.
pub struct BridgeDb {
    connection: Mutex<Connection>,
}

impl BridgeDb {
    /// Opens the database at `path` (absolute), creating it when the file does not exist.
    /// A database written by a layout this code does not know is refused.
    pub async fn open(bridge: &BridgeConfig, path: &Path) -> Result<Self, StorageError> {
        if !path.is_absolute() {
            return Err(StorageError::new(
                ErrorKind::Validation,
                format!("bridge database path must be absolute: {}", path.display()),
            ));
        }
        let exists = tokio::fs::try_exists(path).await.map_err(|error| {
            StorageError::new(ErrorKind::Io, format!("stat {}: {error}", path.display()))
        })?;
        let connection = actor::connect(bridge, path, !exists).await?;
        let db = Self {
            connection: Mutex::new(connection),
        };
        match db.check_schema(!exists).await {
            Ok(()) => Ok(db),
            Err(error) => {
                let _ = db.close().await;
                Err(error)
            }
        }
    }

    async fn check_schema(&self, created: bool) -> Result<(), StorageError> {
        let schema = BridgeRecord {
            uk: SCHEMA_UK.to_owned(),
            kind: SCHEMA_KIND.to_owned(),
            doc: BRIDGE_SCHEMA_VERSION.to_owned(),
        };
        if created {
            return self.apply(std::slice::from_ref(&schema), &[]).await;
        }
        let found = self.read_all().await?;
        match found.iter().find(|record| record.uk == SCHEMA_UK) {
            Some(record) if *record == schema => Ok(()),
            Some(record) => Err(StorageError::with_code(
                ErrorKind::Validation,
                "bridge_schema",
                format!(
                    "bridge database has layout {:?}, this build reads {BRIDGE_SCHEMA_VERSION:?}",
                    record.doc
                ),
            )),
            // A file created by an `open` that died before its first commit.
            None if found.is_empty() => self.apply(std::slice::from_ref(&schema), &[]).await,
            None => Err(StorageError::with_code(
                ErrorKind::Validation,
                "bridge_schema",
                "bridge database has records but no layout record",
            )),
        }
    }

    /// Every record except the layout one, in key order.
    pub async fn load(&self) -> Result<Vec<BridgeRecord>, StorageError> {
        let mut records = self.read_all().await?;
        records.retain(|record| record.uk != SCHEMA_UK);
        Ok(records)
    }

    async fn read_all(&self) -> Result<Vec<BridgeRecord>, StorageError> {
        let mut connection = self.connection.lock().await;
        let mut tx = connection
            .begin_read()
            .await
            .map_err(|error| from_sdk("begin bridge read", error))?;
        let mut records = Vec::new();
        let mut after = String::new();
        let read: Result<(), StorageError> = async {
            loop {
                let params = DataParams::from([
                    ("after".to_owned(), DataValue::String(after.clone())),
                    ("limit".to_owned(), DataValue::Int(PAGE_ROWS)),
                ]);
                // Fragments: a document can be larger than one frame.
                let mut stream = tx
                    .query_stream_with_fragments(queries::BRIDGE_RECORDS_PAGE.text, &params)
                    .await
                    .map_err(|error| from_sdk("read bridge records", error))?;
                let mut last = None;
                while let Some(row) = stream
                    .next_row()
                    .await
                    .map_err(|error| from_sdk("read bridge records", error))?
                {
                    let record = decode(row)?;
                    last = Some(record.uk.clone());
                    records.push(record);
                }
                let stats = stream
                    .finish()
                    .await
                    .map_err(|error| from_sdk("read bridge records", error))?;
                if !stats.complete {
                    return Err(data("incomplete read of bridge records"));
                }
                match last {
                    Some(uk) => after = uk,
                    None => return Ok(()),
                }
            }
        }
        .await;
        tx.rollback()
            .await
            .map_err(|error| from_sdk("end bridge read", error))?;
        read.map(|()| records)
    }

    /// Writes `puts` (insert or replace, by key) and removes `deletes`, in one durable
    /// transaction: all of it is stored, or none.
    pub async fn apply(
        &self,
        puts: &[BridgeRecord],
        deletes: &[String],
    ) -> Result<(), StorageError> {
        if puts.is_empty() && deletes.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection.lock().await;
        let mut tx = connection
            .begin_write()
            .await
            .map_err(|error| from_sdk("begin bridge write", error))?;
        let staged: Result<(), StorageError> = async {
            for record in puts {
                let params = DataParams::from([
                    ("uk".to_owned(), DataValue::String(record.uk.clone())),
                    ("kind".to_owned(), DataValue::String(record.kind.clone())),
                    ("doc".to_owned(), DataValue::String(record.doc.clone())),
                ]);
                let written = tx
                    .exec_with_fragmented_params(queries::BRIDGE_RECORD_PUT.text, &params, &["doc"])
                    .await
                    .map_err(|error| from_sdk("put bridge record", error))?;
                if written.rows.len() != 1 {
                    return Err(data(&format!(
                        "put bridge record {}: {} rows, two nodes share the key",
                        record.uk,
                        written.rows.len()
                    )));
                }
            }
            for uk in deletes {
                let params = DataParams::from([("uk".to_owned(), DataValue::String(uk.clone()))]);
                tx.exec(queries::BRIDGE_RECORD_DELETE.text, &params)
                    .await
                    .map_err(|error| from_sdk("delete bridge record", error))?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = staged {
            let _ = tx.rollback().await;
            return Err(error);
        }
        let receipt = tx
            .commit()
            .await
            .map_err(|error| from_sdk("commit bridge write", error))?;
        if !receipt.durable {
            return Err(StorageError {
                kind: ErrorKind::Uncertain,
                code: None,
                message: "bridge write committed without durability".to_owned(),
                commit_token: Some(*receipt.token.as_bytes()),
            });
        }
        Ok(())
    }

    /// Closes the bridge process and waits for it.
    pub async fn close(self) -> Result<(), StorageError> {
        self.connection
            .into_inner()
            .close()
            .await
            .map_err(|error| from_sdk("close bridge database", error))
    }
}

fn decode(row: Vec<DataValue>) -> Result<BridgeRecord, StorageError> {
    match <[DataValue; 3]>::try_from(row) {
        Ok(
            [
                DataValue::String(uk),
                DataValue::String(kind),
                DataValue::String(doc),
            ],
        ) if !uk.is_empty() => Ok(BridgeRecord { uk, kind, doc }),
        _ => Err(data("bridge record row is not (uk, kind, doc) strings")),
    }
}

fn data(message: &str) -> StorageError {
    StorageError::new(ErrorKind::Data, message)
}
