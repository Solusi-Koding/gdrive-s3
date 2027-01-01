use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use axum::http::StatusCode;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::{
    body,
    drive::{Account, ByteStream, Drive},
    error::{S3Error, S3Result},
    util::{now, valid_bucket_name},
};

/// Headroom left on every account so Drive's own usage accounting lag doesn't make uploads fail midway.
const ACCOUNT_MARGIN: i64 = 16 * 1024 * 1024;

const GC_GRACE_SECS: i64 = 3600;
const GC_RETRY_SECS: i64 = 600;
/// Multipart uploads without a new part for this long are treated as abandoned.
const UPLOAD_IDLE_SECS: i64 = 7 * 24 * 3600;

#[derive(Clone, Debug, sqlx::FromRow, Serialize)]
pub struct ObjectMeta {
    pub id: String,
    pub bucket: String,
    pub key: String,
    pub size: i64,
    pub etag: String,
    pub content_type: String,
    pub metadata: String,
    pub last_modified: i64,
}

impl ObjectMeta {
    pub fn metadata_map(&self) -> BTreeMap<String, String> {
        serde_json::from_str(&self.metadata).unwrap_or_default()
    }
}

#[derive(Clone, Debug, sqlx::FromRow, Serialize, Deserialize)]
pub struct Chunk {
    pub size: i64,
    pub account_id: String,
    pub file_id: String,
}

#[derive(Clone, Debug, sqlx::FromRow, Serialize)]
pub struct Bucket {
    pub name: String,
    pub user_id: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Upload {
    pub upload_id: String,
    pub user_id: String,
    pub bucket: String,
    pub key: String,
    pub content_type: String,
    pub metadata: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Part {
    pub part_number: i64,
    pub size: i64,
    pub etag: String,
    pub chunks: String,
    pub created_at: i64,
}

impl Part {
    fn chunk_list(&self) -> Vec<Chunk> {
        serde_json::from_str(&self.chunks).unwrap_or_default()
    }
}

#[derive(Default, Debug)]
pub struct Listing {
    pub objects: Vec<ObjectMeta>,
    pub prefixes: Vec<String>,
    pub truncated: bool,
    pub next_marker: Option<String>,
}

/// Totals of everything beneath a folder. `files` leaves out empty `name/` marker objects.
#[derive(Clone, Debug, sqlx::FromRow, Serialize)]
pub struct FolderStats {
    pub prefix: String,
    pub files: i64,
    pub size: i64,
    pub last_modified: i64,
}

pub struct NewObject {
    pub content_type: String,
    pub metadata: BTreeMap<String, String>,
    /// `If-None-Match: *`: fail instead of replacing an existing object.
    pub only_if_absent: bool,
}

pub struct Storage {
    pub db: SqlitePool,
    pub drive: Arc<Drive>,
    reserved: Mutex<HashMap<String, i64>>,
}

struct Reservation<'a> {
    storage: &'a Storage,
    items: Vec<(String, i64)>,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut reserved = self.storage.reserved.lock().unwrap();
        for (id, n) in &self.items {
            if let Some(v) = reserved.get_mut(id) {
                *v -= n;
            }
        }
    }
}

/// Hands out consecutive fixed-size slices of one body stream, so a single upload can span accounts.
struct Splitter {
    inner: ByteStream,
    leftover: Option<Bytes>,
}

fn take_part(splitter: Arc<tokio::sync::Mutex<Splitter>>, n: u64) -> ByteStream {
    Box::pin(async_stream::try_stream! {
        let mut s = splitter.lock().await;
        let mut remaining = n;
        while remaining > 0 {
            let mut chunk = match s.leftover.take() {
                Some(b) => b,
                None => match s.inner.next().await {
                    Some(c) => c?,
                    None => Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "body ended early"))?,
                },
            };
            if chunk.len() as u64 > remaining {
                let rest = chunk.split_off(remaining as usize);
                s.leftover = Some(rest);
            }
            remaining -= chunk.len() as u64;
            yield chunk;
        }
    })
}

fn map_body_error(err: anyhow::Error) -> S3Error {
    let text = format!("{err:#}");
    if text.contains("SignatureDoesNotMatch") {
        S3Error::signature_mismatch()
    } else if text.contains("XAmzContentSHA256Mismatch") {
        S3Error::new(
            StatusCode::BAD_REQUEST,
            "XAmzContentSHA256Mismatch",
            "The provided 'x-amz-content-sha256' header does not match what was computed.",
        )
    } else if text.contains("Content-Length")
        || text.contains("aws-chunked")
        || text.contains("body ended")
    {
        S3Error::new(StatusCode::BAD_REQUEST, "IncompleteBody", text)
    } else {
        S3Error::internal(text)
    }
}

impl Storage {
    pub fn new(db: SqlitePool, drive: Arc<Drive>) -> Self {
        Self {
            db,
            drive,
            reserved: Mutex::new(HashMap::new()),
        }
    }

    pub async fn accounts(&self) -> S3Result<Vec<Account>> {
        Ok(
            sqlx::query_as::<_, Account>("SELECT * FROM accounts ORDER BY created_at")
                .fetch_all(&self.db)
                .await?,
        )
    }

    pub async fn user_accounts(&self, user_id: &str) -> S3Result<Vec<Account>> {
        Ok(
            sqlx::query_as::<_, Account>(
                "SELECT * FROM accounts WHERE user_id = ? ORDER BY created_at",
            )
            .bind(user_id)
            .fetch_all(&self.db)
            .await?,
        )
    }

    async fn account_map(&self) -> S3Result<HashMap<String, Account>> {
        Ok(self
            .accounts()
            .await?
            .into_iter()
            .map(|a| (a.id.clone(), a))
            .collect())
    }

    fn allocate(
        &self,
        accounts: Vec<Account>,
        size: i64,
    ) -> S3Result<(Reservation<'_>, Vec<(Account, i64)>)> {
        let mut reserved = self.reserved.lock().unwrap();
        let mut candidates: Vec<(Account, i64)> = accounts
            .into_iter()
            .filter(|a| a.enabled)
            .map(|a| {
                let avail = a
                    .free()
                    .saturating_sub(ACCOUNT_MARGIN)
                    .saturating_sub(*reserved.get(&a.id).unwrap_or(&0));
                (a, avail)
            })
            .filter(|(_, avail)| *avail > 0)
            .collect();
        // An account whose last check failed (say, revoked access) is only used when nothing else fits.
        candidates.sort_by_key(|(a, avail)| (a.last_error.is_some(), std::cmp::Reverse(*avail)));

        let mut plan = Vec::new();
        let mut remaining = size;
        for (account, avail) in candidates {
            if remaining == 0 {
                break;
            }
            let n = remaining.min(avail);
            remaining -= n;
            plan.push((account, n));
        }
        if remaining > 0 || plan.is_empty() {
            return Err(S3Error::insufficient_storage());
        }
        for (account, n) in &plan {
            *reserved.entry(account.id.clone()).or_default() += n;
        }
        let items = plan.iter().map(|(a, n)| (a.id.clone(), *n)).collect();
        Ok((
            Reservation {
                storage: self,
                items,
            },
            plan,
        ))
    }

    /// Streams a body into Drive, spreading it over as many of the user's accounts as needed. Returns the chunks and MD5.
    pub async fn write_chunks(
        &self,
        user_id: &str,
        label: &str,
        size: u64,
        body: ByteStream,
        expected_sha256: Option<String>,
    ) -> S3Result<(Vec<Chunk>, String)> {
        let (stream, digests) = body::hashing(body, size, expected_sha256);
        if size == 0 {
            stream
                .try_for_each(|_| async { Ok(()) })
                .await
                .map_err(|e| map_body_error(e.into()))?;
            let md5 = digests.lock().unwrap().md5.clone();
            return Ok((Vec::new(), md5));
        }
        let accounts = self.user_accounts(user_id).await?;
        if accounts.is_empty() {
            return Err(S3Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "ServiceUnavailable",
                "No Google Drive account is connected yet.",
            ));
        }
        let (_reservation, plan) = self.allocate(accounts, size as i64)?;
        let splitter = Arc::new(tokio::sync::Mutex::new(Splitter {
            inner: stream,
            leftover: None,
        }));
        let mut chunks: Vec<Chunk> = Vec::new();
        let total = plan.len();
        for (i, (account, n)) in plan.into_iter().enumerate() {
            let name = if total > 1 {
                format!("{label}.{i}")
            } else {
                label.to_string()
            };
            match self
                .drive
                .upload(
                    &account,
                    &name,
                    n as u64,
                    take_part(splitter.clone(), n as u64),
                )
                .await
            {
                Ok(file) => {
                    sqlx::query("UPDATE accounts SET quota_used = quota_used + ? WHERE id = ?")
                        .bind(file.size)
                        .bind(&account.id)
                        .execute(&self.db)
                        .await?;
                    chunks.push(Chunk {
                        size: file.size,
                        account_id: account.id.clone(),
                        file_id: file.id,
                    });
                }
                Err(err) => {
                    self.delete_chunks_now(&chunks).await;
                    return Err(map_body_error(err));
                }
            }
        }
        let md5 = digests.lock().unwrap().md5.clone();
        Ok((chunks, md5))
    }

    async fn delete_chunk(&self, account: &Account, chunk: &Chunk) -> bool {
        match self.drive.delete(account, &chunk.file_id).await {
            Ok(()) => {
                let _ = sqlx::query(
                    "UPDATE accounts SET quota_used = MAX(0, quota_used - ?) WHERE id = ?",
                )
                .bind(chunk.size)
                .bind(&account.id)
                .execute(&self.db)
                .await;
                true
            }
            Err(e) => {
                tracing::warn!(file = %chunk.file_id, "failed to delete drive file: {e:#}");
                false
            }
        }
    }

    async fn delete_chunks_now(&self, chunks: &[Chunk]) {
        let Ok(accounts) = self.account_map().await else {
            return;
        };
        for chunk in chunks {
            if let Some(account) = accounts.get(&chunk.account_id) {
                self.delete_chunk(account, chunk).await;
            }
        }
    }

    /// For chunks nobody can be reading yet (failed or superseded uploads).
    pub fn delete_chunks_later(self: &Arc<Self>, chunks: Vec<Chunk>) {
        if chunks.is_empty() {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move { this.delete_chunks_now(&chunks).await });
    }

    /// Queues chunks of a replaced or deleted object; a download that started before the change may
    /// still be streaming them, so they're only removed after a grace period.
    async fn schedule_gc(conn: &mut sqlx::SqliteConnection, chunks: &[Chunk]) -> S3Result<()> {
        let due = now() + GC_GRACE_SECS;
        for chunk in chunks {
            sqlx::query(
                "INSERT INTO chunk_gc (account_id, file_id, size, delete_after) VALUES (?, ?, ?, ?)",
            )
            .bind(&chunk.account_id)
            .bind(&chunk.file_id)
            .bind(chunk.size)
            .bind(due)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    pub async fn run_gc(&self) {
        let due: Vec<(i64, String, String, i64)> = match sqlx::query_as(
            "SELECT id, account_id, file_id, size FROM chunk_gc WHERE delete_after <= ? ORDER BY delete_after LIMIT 500",
        )
        .bind(now())
        .fetch_all(&self.db)
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("chunk gc query failed: {e:#}");
                return;
            }
        };
        if due.is_empty() {
            return;
        }
        let Ok(accounts) = self.account_map().await else {
            return;
        };
        for (id, account_id, file_id, size) in due {
            let done = match accounts.get(&account_id) {
                None => true,
                Some(account) => {
                    let chunk = Chunk {
                        size,
                        account_id,
                        file_id,
                    };
                    self.delete_chunk(account, &chunk).await
                }
            };
            let res = if done {
                sqlx::query("DELETE FROM chunk_gc WHERE id = ?")
                    .bind(id)
                    .execute(&self.db)
                    .await
            } else {
                sqlx::query("UPDATE chunk_gc SET delete_after = ? WHERE id = ?")
                    .bind(now() + GC_RETRY_SECS)
                    .bind(id)
                    .execute(&self.db)
                    .await
            };
            if let Err(e) = res {
                tracing::warn!("chunk gc update failed: {e:#}");
            }
        }
    }

    /// Discards uploads nobody finished, such as a browser tab closed halfway; their parts are
    /// invisible in listings but take up Drive space.
    pub async fn abort_idle_uploads(&self) {
        let idle: Vec<(String, String, String)> = match sqlx::query_as(
            "SELECT u.user_id, u.bucket, u.upload_id FROM multipart_uploads u
             WHERE MAX(u.created_at, COALESCE((SELECT MAX(p.created_at) FROM multipart_parts p WHERE p.upload_id = u.upload_id), 0)) < ?",
        )
        .bind(now() - UPLOAD_IDLE_SECS)
        .fetch_all(&self.db)
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("idle upload query failed: {e:#}");
                return;
            }
        };
        for (user_id, bucket, upload_id) in idle {
            match self.abort_upload(&user_id, &bucket, &upload_id).await {
                Ok(()) => tracing::info!(%bucket, "discarded an abandoned multipart upload"),
                Err(e) => tracing::warn!(%bucket, "discarding an abandoned upload failed: {e}"),
            }
        }
    }

    /// Removes the queued files of an account that is being disconnected, while its token is still known.
    pub async fn drain_account_gc(self: &Arc<Self>, account: Account) -> S3Result<()> {
        let chunks: Vec<Chunk> = sqlx::query_as(
            "DELETE FROM chunk_gc WHERE account_id = ? RETURNING size, account_id, file_id",
        )
        .bind(&account.id)
        .fetch_all(&self.db)
        .await?;
        let this = self.clone();
        tokio::spawn(async move {
            for chunk in &chunks {
                this.delete_chunk(&account, chunk).await;
            }
        });
        Ok(())
    }

    pub async fn list_buckets(&self, user_id: &str) -> S3Result<Vec<Bucket>> {
        Ok(
            sqlx::query_as::<_, Bucket>("SELECT * FROM buckets WHERE user_id = ? ORDER BY name")
                .bind(user_id)
                .fetch_all(&self.db)
                .await?,
        )
    }

    pub async fn require_bucket(&self, user_id: &str, name: &str) -> S3Result<()> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT user_id FROM buckets WHERE name = ?")
                .bind(name)
                .fetch_optional(&self.db)
                .await?;
        match row {
            None => Err(S3Error::no_such_bucket()),
            Some((owner,)) if owner == user_id => Ok(()),
            Some(_) => Err(S3Error::access_denied("Access Denied")),
        }
    }

    pub async fn create_bucket(&self, user_id: &str, name: &str) -> S3Result<()> {
        if !valid_bucket_name(name) {
            return Err(S3Error::new(
                StatusCode::BAD_REQUEST,
                "InvalidBucketName",
                "The specified bucket is not valid.",
            ));
        }
        let res = sqlx::query(
            "INSERT INTO buckets (name, user_id, created_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
        )
        .bind(name)
        .bind(user_id)
        .bind(now())
        .execute(&self.db)
        .await?;
        if res.rows_affected() == 0 {
            let owner: Option<(String,)> =
                sqlx::query_as("SELECT user_id FROM buckets WHERE name = ?")
                    .bind(name)
                    .fetch_optional(&self.db)
                    .await?;
            if owner.is_some_and(|(o,)| o == user_id) {
                return Err(S3Error::new(
                    StatusCode::CONFLICT,
                    "BucketAlreadyOwnedByYou",
                    "Your previous request to create the named bucket succeeded and you already own it.",
                ));
            }
            return Err(S3Error::new(
                StatusCode::CONFLICT,
                "BucketAlreadyExists",
                "The requested bucket name is not available. The bucket namespace is shared by all users.",
            ));
        }
        Ok(())
    }

    pub async fn delete_bucket(&self, user_id: &str, name: &str) -> S3Result<()> {
        self.require_bucket(user_id, name).await?;
        // One transaction, so an upload committed between the emptiness check and the delete
        // can't leave objects or multipart parts behind in a bucket that no longer exists.
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let (objects,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM objects WHERE bucket = ?")
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
        if objects > 0 {
            return Err(S3Error::new(
                StatusCode::CONFLICT,
                "BucketNotEmpty",
                "The bucket you tried to delete is not empty.",
            ));
        }
        let parts = sqlx::query_as::<_, Part>(
            "SELECT p.part_number, p.size, p.etag, p.chunks, p.created_at
             FROM multipart_parts p JOIN multipart_uploads u ON u.upload_id = p.upload_id
             WHERE u.bucket = ?",
        )
        .bind(name)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM multipart_uploads WHERE bucket = ?")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM buckets WHERE name = ? AND user_id = ?")
            .bind(name)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let chunks: Vec<Chunk> = parts.iter().flat_map(|p| p.chunk_list()).collect();
        self.delete_chunks_now(&chunks).await;
        Ok(())
    }

    pub async fn head_object(&self, bucket: &str, key: &str) -> S3Result<ObjectMeta> {
        sqlx::query_as::<_, ObjectMeta>("SELECT * FROM objects WHERE bucket = ? AND key = ?")
            .bind(bucket)
            .bind(key)
            .fetch_optional(&self.db)
            .await?
            .ok_or_else(S3Error::no_such_key)
    }

    pub async fn chunks(&self, object_id: &str) -> S3Result<Vec<Chunk>> {
        Ok(sqlx::query_as::<_, Chunk>(
            "SELECT size, account_id, file_id FROM chunks WHERE object_id = ? ORDER BY idx",
        )
        .bind(object_id)
        .fetch_all(&self.db)
        .await?)
    }

    /// Opens a lazily-chained download over the chunks covering `[start, end]` (inclusive).
    pub async fn open(&self, object: &ObjectMeta, start: u64, end: u64) -> S3Result<ByteStream> {
        let chunks = self.chunks(&object.id).await?;
        let accounts = self.account_map().await?;
        let mut plan = Vec::new();
        let mut offset = 0u64;
        for chunk in chunks {
            let len = chunk.size as u64;
            let (c_start, c_end) = (offset, offset + len.saturating_sub(1));
            offset += len;
            if len == 0 || c_end < start || c_start > end {
                continue;
            }
            let from = start.max(c_start) - c_start;
            let to = end.min(c_end) - c_start;
            let account = accounts.get(&chunk.account_id).cloned().ok_or_else(|| {
                S3Error::internal(format!("account {} for chunk is missing", chunk.account_id))
            })?;
            let range = if from == 0 && to == len - 1 {
                None
            } else {
                Some((from, to))
            };
            plan.push((account, chunk.file_id, range));
        }
        if plan.is_empty() {
            return Ok(Box::pin(futures::stream::empty()));
        }
        // Open the first chunk eagerly so Drive errors surface as a proper status code, not a cut stream.
        let mut plan = plan.into_iter();
        let (account, file_id, range) = plan.next().unwrap();
        let first = self.drive.download(&account, &file_id, range).await?;
        let drive = self.drive.clone();
        let rest = futures::stream::iter(plan).then(move |(account, file_id, range)| {
            let drive = drive.clone();
            async move {
                drive
                    .download(&account, &file_id, range)
                    .await
                    .map_err(std::io::Error::other)
            }
        });
        Ok(body::concat(
            futures::stream::once(async { Ok(first) }).chain(rest),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_object(
        self: &Arc<Self>,
        user_id: &str,
        bucket: &str,
        key: &str,
        size: i64,
        etag: &str,
        new: &NewObject,
        chunks: &[Chunk],
    ) -> S3Result<ObjectMeta> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let meta =
            Self::insert_object(&mut tx, user_id, bucket, key, size, etag, new, chunks).await?;
        tx.commit().await?;
        Ok(meta)
    }

    /// Writes the object row, replacing any previous version and queueing its chunks for GC.
    #[allow(clippy::too_many_arguments)]
    async fn insert_object(
        tx: &mut sqlx::SqliteConnection,
        user_id: &str,
        bucket: &str,
        key: &str,
        size: i64,
        etag: &str,
        new: &NewObject,
        chunks: &[Chunk],
    ) -> S3Result<ObjectMeta> {
        // Uploads can take minutes; the bucket may have been deleted and re-created by someone else.
        let owner: Option<(String,)> = sqlx::query_as("SELECT user_id FROM buckets WHERE name = ?")
            .bind(bucket)
            .fetch_optional(&mut *tx)
            .await?;
        if owner.is_none_or(|(o,)| o != user_id) {
            return Err(S3Error::no_such_bucket());
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let old: Option<(String,)> =
            sqlx::query_as("SELECT id FROM objects WHERE bucket = ? AND key = ?")
                .bind(bucket)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((old_id,)) = &old {
            if new.only_if_absent {
                return Err(S3Error::precondition_failed());
            }
            let old_chunks = sqlx::query_as::<_, Chunk>(
                "SELECT size, account_id, file_id FROM chunks WHERE object_id = ?",
            )
            .bind(old_id)
            .fetch_all(&mut *tx)
            .await?;
            Self::schedule_gc(&mut *tx, &old_chunks).await?;
            sqlx::query("DELETE FROM objects WHERE id = ?")
                .bind(old_id)
                .execute(&mut *tx)
                .await?;
        }
        let ts = now();
        sqlx::query(
            "INSERT INTO objects (id, bucket, key, size, etag, content_type, metadata, last_modified) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(bucket)
        .bind(key)
        .bind(size)
        .bind(etag)
        .bind(&new.content_type)
        .bind(serde_json::to_string(&new.metadata).unwrap())
        .bind(ts)
        .execute(&mut *tx)
        .await?;
        for (idx, chunk) in chunks.iter().enumerate() {
            sqlx::query("INSERT INTO chunks (object_id, idx, size, account_id, file_id) VALUES (?, ?, ?, ?, ?)")
                .bind(&id)
                .bind(idx as i64)
                .bind(chunk.size)
                .bind(&chunk.account_id)
                .bind(&chunk.file_id)
                .execute(&mut *tx)
                .await?;
        }
        Ok(ObjectMeta {
            id,
            bucket: bucket.into(),
            key: key.into(),
            size,
            etag: etag.into(),
            content_type: new.content_type.clone(),
            metadata: serde_json::to_string(&new.metadata).unwrap(),
            last_modified: ts,
        })
    }

    pub async fn put_object(
        self: &Arc<Self>,
        user_id: &str,
        bucket: &str,
        key: &str,
        size: u64,
        body: ByteStream,
        expected_sha256: Option<String>,
        new: NewObject,
    ) -> S3Result<ObjectMeta> {
        self.require_bucket(user_id, bucket).await?;
        validate_key(key)?;
        // Checked again when the object is committed; this only spares a pointless upload.
        if new.only_if_absent && self.head_object(bucket, key).await.is_ok() {
            return Err(S3Error::precondition_failed());
        }
        let label = format!("{bucket}/{key}");
        let (chunks, md5) = self
            .write_chunks(user_id, &label, size, body, expected_sha256)
            .await?;
        match self
            .commit_object(user_id, bucket, key, size as i64, &md5, &new, &chunks)
            .await
        {
            Ok(meta) => Ok(meta),
            Err(e) => {
                self.delete_chunks_later(chunks);
                Err(e)
            }
        }
    }

    pub async fn delete_object(
        self: &Arc<Self>,
        user_id: &str,
        bucket: &str,
        key: &str,
    ) -> S3Result<()> {
        self.require_bucket(user_id, bucket).await?;
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let row: Option<(String,)> =
            sqlx::query_as("SELECT id FROM objects WHERE bucket = ? AND key = ?")
                .bind(bucket)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((id,)) = row else { return Ok(()) };
        let chunks = sqlx::query_as::<_, Chunk>(
            "SELECT size, account_id, file_id FROM chunks WHERE object_id = ?",
        )
        .bind(&id)
        .fetch_all(&mut *tx)
        .await?;
        Self::schedule_gc(&mut tx, &chunks).await?;
        sqlx::query("DELETE FROM objects WHERE id = ?")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn copy_object(
        self: &Arc<Self>,
        user_id: &str,
        src: &ObjectMeta,
        bucket: &str,
        key: &str,
        new: NewObject,
    ) -> S3Result<ObjectMeta> {
        self.require_bucket(user_id, bucket).await?;
        validate_key(key)?;
        let accounts = self.account_map().await?;
        let mut copied = Vec::new();
        for (i, chunk) in self.chunks(&src.id).await?.into_iter().enumerate() {
            let account = accounts
                .get(&chunk.account_id)
                .ok_or_else(|| S3Error::internal("account for chunk is missing"))?;
            match self
                .drive
                .copy(account, &chunk.file_id, &format!("{bucket}/{key}.{i}"))
                .await
            {
                Ok(file) => {
                    sqlx::query("UPDATE accounts SET quota_used = quota_used + ? WHERE id = ?")
                        .bind(chunk.size)
                        .bind(&account.id)
                        .execute(&self.db)
                        .await?;
                    copied.push(Chunk {
                        size: chunk.size,
                        account_id: account.id.clone(),
                        file_id: file.id,
                    });
                }
                Err(e) => {
                    self.delete_chunks_now(&copied).await;
                    return Err(e.into());
                }
            }
        }
        match self
            .commit_object(user_id, bucket, key, src.size, &src.etag, &new, &copied)
            .await
        {
            Ok(meta) => Ok(meta),
            Err(e) => {
                self.delete_chunks_later(copied);
                Err(e)
            }
        }
    }

    pub async fn list_objects(
        &self,
        user_id: &str,
        bucket: &str,
        prefix: &str,
        delimiter: Option<&str>,
        after: Option<&str>,
        max_keys: usize,
    ) -> S3Result<Listing> {
        self.require_bucket(user_id, bucket).await?;
        let mut listing = Listing::default();
        let mut cursor = after.unwrap_or("").to_string();
        if cursor.as_str() < prefix {
            cursor = String::new();
        }
        // A marker that is itself a common prefix must skip everything beneath it.
        if let Some(d) = delimiter.filter(|d| !d.is_empty())
            && cursor.len() > prefix.len()
            && cursor.starts_with(prefix)
            && cursor.ends_with(d)
        {
            cursor.push('\u{10FFFF}');
        }
        let prefix_len = prefix.chars().count() as i64;
        let delimiter = delimiter.filter(|d| !d.is_empty());
        let mut count = 0usize;
        let mut last_returned: Option<String> = None;
        if max_keys == 0 {
            return Ok(listing);
        }

        'outer: loop {
            let rows = sqlx::query_as::<_, ObjectMeta>(
                "SELECT * FROM objects WHERE bucket = ?1 AND key >= ?2 AND substr(key, 1, ?3) = ?2 AND key > ?4 ORDER BY key LIMIT 1000",
            )
            .bind(bucket)
            .bind(prefix)
            .bind(prefix_len)
            .bind(&cursor)
            .fetch_all(&self.db)
            .await?;
            if rows.is_empty() {
                break;
            }
            let mut skip_until: Option<String> = None;
            for obj in rows {
                if let Some(skip) = &skip_until {
                    if obj.key.starts_with(skip.as_str()) {
                        continue;
                    }
                    skip_until = None;
                }
                if count >= max_keys {
                    listing.truncated = true;
                    break 'outer;
                }
                let rest = &obj.key[prefix.len()..];
                if let Some(pos) = delimiter.and_then(|d| rest.find(d).map(|p| p + d.len())) {
                    let common = format!("{prefix}{}", &rest[..pos]);
                    // Jump the cursor past every key sharing this prefix.
                    cursor = format!("{common}\u{10FFFF}");
                    skip_until = Some(common.clone());
                    last_returned = Some(common.clone());
                    listing.prefixes.push(common);
                    count += 1;
                    continue;
                }
                cursor = obj.key.clone();
                last_returned = Some(obj.key.clone());
                listing.objects.push(obj);
                count += 1;
            }
        }
        if listing.truncated {
            listing.next_marker = last_returned;
        }
        Ok(listing)
    }

    /// Recursive totals for each direct subfolder of `prefix`. Objects that sit directly in
    /// `prefix` are summed under an entry whose prefix equals `prefix`.
    pub async fn folder_stats(
        &self,
        user_id: &str,
        bucket: &str,
        prefix: &str,
    ) -> S3Result<Vec<FolderStats>> {
        self.require_bucket(user_id, bucket).await?;
        Ok(sqlx::query_as::<_, FolderStats>(
            "SELECT ?2 || substr(key, ?3 + 1, instr(substr(key, ?3 + 1), '/')) AS prefix,
                    SUM(substr(key, -1) <> '/') AS files,
                    SUM(size) AS size,
                    MAX(last_modified) AS last_modified
             FROM objects
             WHERE bucket = ?1 AND key >= ?2 AND key < ?4 AND substr(key, 1, ?3) = ?2
             GROUP BY 1
             ORDER BY 1",
        )
        .bind(bucket)
        .bind(prefix)
        .bind(prefix.chars().count() as i64)
        .bind(format!("{prefix}\u{10FFFF}"))
        .fetch_all(&self.db)
        .await?)
    }

    /// Files anywhere beneath `prefix` whose path below it contains `text`, ignoring ASCII case.
    pub async fn search_objects(
        &self,
        user_id: &str,
        bucket: &str,
        prefix: &str,
        text: &str,
        limit: usize,
    ) -> S3Result<(Vec<ObjectMeta>, bool)> {
        self.require_bucket(user_id, bucket).await?;
        let mut rows = sqlx::query_as::<_, ObjectMeta>(
            "SELECT * FROM objects
             WHERE bucket = ?1 AND key >= ?2 AND key < ?4 AND substr(key, 1, ?3) = ?2
               AND substr(key, -1) <> '/'
               AND instr(lower(substr(key, ?3 + 1)), lower(?5)) > 0
             ORDER BY key LIMIT ?6",
        )
        .bind(bucket)
        .bind(prefix)
        .bind(prefix.chars().count() as i64)
        .bind(format!("{prefix}\u{10FFFF}"))
        .bind(text)
        .bind(limit as i64 + 1)
        .fetch_all(&self.db)
        .await?;
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        Ok((rows, truncated))
    }

    pub async fn create_upload(
        &self,
        user_id: &str,
        bucket: &str,
        key: &str,
        new: NewObject,
    ) -> S3Result<String> {
        self.require_bucket(user_id, bucket).await?;
        validate_key(key)?;
        let id = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        sqlx::query(
            "INSERT INTO multipart_uploads (upload_id, user_id, bucket, key, content_type, metadata, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(user_id)
        .bind(bucket)
        .bind(key)
        .bind(&new.content_type)
        .bind(serde_json::to_string(&new.metadata).unwrap())
        .bind(now())
        .execute(&self.db)
        .await?;
        Ok(id)
    }

    pub async fn get_upload(
        &self,
        user_id: &str,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> S3Result<Upload> {
        self.require_bucket(user_id, bucket).await?;
        sqlx::query_as::<_, Upload>(
            "SELECT * FROM multipart_uploads WHERE upload_id = ? AND bucket = ? AND key = ? AND user_id = ?",
        )
        .bind(upload_id)
        .bind(bucket)
        .bind(key)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await?
        .ok_or_else(S3Error::no_such_upload)
    }

    pub async fn upload_part(
        self: &Arc<Self>,
        upload: &Upload,
        part_number: i64,
        size: u64,
        body: ByteStream,
        expected_sha256: Option<String>,
    ) -> S3Result<String> {
        if !(1..=10000).contains(&part_number) {
            return Err(S3Error::invalid_argument(
                "Part number must be an integer between 1 and 10000",
            ));
        }
        let label = format!("{}/{}.part{part_number}", upload.bucket, upload.key);
        let (chunks, md5) = self
            .write_chunks(&upload.user_id, &label, size, body, expected_sha256)
            .await?;
        let res: S3Result<Option<(String,)>> = async {
            let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
            let old: Option<(String,)> = sqlx::query_as(
                "SELECT chunks FROM multipart_parts WHERE upload_id = ? AND part_number = ?",
            )
            .bind(&upload.upload_id)
            .bind(part_number)
            .fetch_optional(&mut *tx)
            .await?;
            // Fails on the foreign key once the upload has been completed or aborted.
            sqlx::query(
                "INSERT INTO multipart_parts (upload_id, part_number, size, etag, chunks, created_at) VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT (upload_id, part_number) DO UPDATE SET size = excluded.size, etag = excluded.etag, chunks = excluded.chunks, created_at = excluded.created_at",
            )
            .bind(&upload.upload_id)
            .bind(part_number)
            .bind(size as i64)
            .bind(&md5)
            .bind(serde_json::to_string(&chunks).unwrap())
            .bind(now())
            .execute(&mut *tx)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(d) if d.is_foreign_key_violation() => {
                    S3Error::no_such_upload()
                }
                _ => e.into(),
            })?;
            tx.commit().await?;
            Ok(old)
        }
        .await;
        match res {
            Ok(old) => {
                if let Some((old,)) = old {
                    self.delete_chunks_later(serde_json::from_str(&old).unwrap_or_default());
                }
                Ok(md5)
            }
            Err(e) => {
                self.delete_chunks_later(chunks);
                Err(e)
            }
        }
    }

    pub async fn list_parts(&self, upload_id: &str) -> S3Result<Vec<Part>> {
        Ok(sqlx::query_as::<_, Part>(
            "SELECT part_number, size, etag, chunks, created_at FROM multipart_parts WHERE upload_id = ? ORDER BY part_number",
        )
        .bind(upload_id)
        .fetch_all(&self.db)
        .await?)
    }

    pub async fn list_uploads(&self, user_id: &str, bucket: &str) -> S3Result<Vec<Upload>> {
        self.require_bucket(user_id, bucket).await?;
        Ok(sqlx::query_as::<_, Upload>(
            "SELECT * FROM multipart_uploads WHERE bucket = ? AND user_id = ? ORDER BY key, created_at",
        )
        .bind(bucket)
        .bind(user_id)
        .fetch_all(&self.db)
        .await?)
    }

    pub async fn complete_upload(
        self: &Arc<Self>,
        upload: &Upload,
        requested: &[(i64, String)],
        only_if_absent: bool,
    ) -> S3Result<ObjectMeta> {
        if requested.is_empty() {
            return Err(S3Error::new(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                "You must specify at least one part",
            ));
        }
        // Parts are read, the object committed and the upload removed in one transaction, so a
        // concurrent part re-upload or abort can't delete chunks the new object points at.
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let (exists,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM multipart_uploads WHERE upload_id = ?")
                .bind(&upload.upload_id)
                .fetch_one(&mut *tx)
                .await?;
        if exists == 0 {
            return Err(S3Error::no_such_upload());
        }
        let parts: HashMap<i64, Part> = sqlx::query_as::<_, Part>(
            "SELECT part_number, size, etag, chunks, created_at FROM multipart_parts WHERE upload_id = ?",
        )
        .bind(&upload.upload_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|p| (p.part_number, p))
        .collect();
        let mut chunks = Vec::new();
        let mut size = 0i64;
        let mut prev = 0i64;
        for (number, etag) in requested {
            if *number <= prev {
                return Err(S3Error::new(
                    StatusCode::BAD_REQUEST,
                    "InvalidPartOrder",
                    "The list of parts was not in ascending order.",
                ));
            }
            prev = *number;
            let part = parts
                .get(number)
                .filter(|p| p.etag == etag.trim_matches('"'))
                .ok_or_else(|| {
                    S3Error::new(
                        StatusCode::BAD_REQUEST,
                        "InvalidPart",
                        "One or more of the specified parts could not be found.",
                    )
                })?;
            size += part.size;
            chunks.extend(part.chunk_list());
        }
        let etag = multipart_etag(requested);
        let new = NewObject {
            content_type: upload.content_type.clone(),
            metadata: serde_json::from_str(&upload.metadata).unwrap_or_default(),
            only_if_absent,
        };
        sqlx::query("DELETE FROM multipart_uploads WHERE upload_id = ?")
            .bind(&upload.upload_id)
            .execute(&mut *tx)
            .await?;
        let meta =
            Self::insert_object(
                &mut tx,
                &upload.user_id,
                &upload.bucket,
                &upload.key,
                size,
                &etag,
                &new,
                &chunks,
            )
            .await?;
        tx.commit().await?;

        let used: std::collections::HashSet<i64> = requested.iter().map(|(n, _)| *n).collect();
        let unused: Vec<Chunk> = parts
            .values()
            .filter(|p| !used.contains(&p.part_number))
            .flat_map(|p| p.chunk_list())
            .collect();
        self.delete_chunks_later(unused);
        Ok(meta)
    }

    pub async fn abort_upload(&self, user_id: &str, bucket: &str, upload_id: &str) -> S3Result<()> {
        self.require_bucket(user_id, bucket).await?;
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let parts = sqlx::query_as::<_, Part>(
            "SELECT part_number, size, etag, chunks, created_at FROM multipart_parts WHERE upload_id = ?",
        )
        .bind(upload_id)
        .fetch_all(&mut *tx)
        .await?;
        let res = sqlx::query(
            "DELETE FROM multipart_uploads WHERE upload_id = ? AND bucket = ? AND user_id = ?",
        )
        .bind(upload_id)
        .bind(bucket)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            return Err(S3Error::no_such_upload());
        }
        tx.commit().await?;
        let chunks: Vec<Chunk> = parts.iter().flat_map(|p| p.chunk_list()).collect();
        self.delete_chunks_now(&chunks).await;
        Ok(())
    }

    pub async fn refresh_quota(&self, account: &Account) {
        match self.drive.quota(account).await {
            Ok(q) => {
                let _ = sqlx::query(
                    "UPDATE accounts SET quota_total = COALESCE(?, CASE WHEN kind = 'local' THEN quota_total END), quota_used = ?, quota_checked_at = ?, last_error = NULL WHERE id = ?",
                )
                .bind(q.total)
                .bind(q.used)
                .bind(now())
                .bind(&account.id)
                .execute(&self.db)
                .await;
            }
            Err(e) => {
                tracing::warn!(account = %account.email, "quota refresh failed: {e:#}");
                let _ = sqlx::query(
                    "UPDATE accounts SET last_error = ?, quota_checked_at = ? WHERE id = ?",
                )
                .bind(format!("{e:#}"))
                .bind(now())
                .bind(&account.id)
                .execute(&self.db)
                .await;
            }
        }
    }

    pub async fn refresh_all_quotas(&self) {
        if let Ok(accounts) = self.accounts().await {
            for account in accounts {
                self.refresh_quota(&account).await;
            }
        }
    }

    /// Bytes this service has stored on the account, including parts of unfinished multipart uploads.
    pub async fn stored_on_account(&self, account_id: &str) -> S3Result<(i64, i64)> {
        let (objects, bytes): (i64, Option<i64>) =
            sqlx::query_as("SELECT COUNT(*), SUM(size) FROM chunks WHERE account_id = ?")
                .bind(account_id)
                .fetch_one(&self.db)
                .await?;
        let (part_bytes,): (Option<i64>,) = sqlx::query_as(
            "SELECT SUM(json_extract(c.value, '$.size')) FROM multipart_parts p, json_each(p.chunks) c WHERE json_extract(c.value, '$.account_id') = ?",
        )
        .bind(account_id)
        .fetch_one(&self.db)
        .await?;
        Ok((objects, bytes.unwrap_or(0) + part_bytes.unwrap_or(0)))
    }
}

/// S3's multipart ETag: MD5 over the concatenated binary part MD5s, suffixed with the part count.
pub fn multipart_etag(parts: &[(i64, String)]) -> String {
    let mut md5s = Md5::new();
    for (_, etag) in parts {
        md5s.update(hex::decode(etag.trim_matches('"')).unwrap_or_default());
    }
    format!("{}-{}", hex::encode(md5s.finalize()), parts.len())
}

pub fn validate_key(key: &str) -> S3Result<()> {
    if key.is_empty() || key.len() > 1024 {
        return Err(S3Error::new(
            StatusCode::BAD_REQUEST,
            "KeyTooLongError",
            "Your key is too long or empty.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{TryStreamExt, stream};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    async fn setup_test_storage() -> (Arc<Storage>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("gdrive-s3-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .unwrap()
            .foreign_keys(true);
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        let drive = Arc::new(Drive::new(None, Some(dir.clone())));
        (Arc::new(Storage::new(db, drive)), dir)
    }

    async fn seed_user_with_local_account(storage: &Storage, user_id: &str, email: &str) {
        let ts = now();
        sqlx::query(
            "INSERT INTO users (id, email, name, password_hash, role, disabled, created_at)
             VALUES (?, ?, ?, 'hash', 'user', 0, ?)",
        )
        .bind(user_id)
        .bind(email)
        .bind(user_id)
        .bind(ts)
        .execute(&storage.db)
        .await
        .unwrap();

        let mut acc = Account {
            id: format!("acc-{user_id}"),
            user_id: user_id.into(),
            kind: "local".into(),
            email: format!("drive-{user_id}"),
            refresh_token: String::new(),
            folder_id: String::new(),
            quota_total: Some(100 * 1024 * 1024),
            quota_used: 0,
            enabled: true,
            last_error: None,
            quota_checked_at: ts,
            created_at: ts,
        };
        acc.folder_id = storage.drive.create_root_folder(&acc).await.unwrap();
        sqlx::query(
            "INSERT INTO accounts (id, user_id, kind, email, folder_id, quota_total, quota_used, enabled, quota_checked_at, created_at)
             VALUES (?, ?, 'local', ?, ?, ?, 0, 1, ?, ?)",
        )
        .bind(&acc.id)
        .bind(&acc.user_id)
        .bind(&acc.email)
        .bind(&acc.folder_id)
        .bind(acc.quota_total)
        .bind(acc.quota_checked_at)
        .bind(acc.created_at)
        .execute(&storage.db)
        .await
        .unwrap();
    }

    fn body(data: &'static [u8]) -> ByteStream {
        Box::pin(stream::once(async move { Ok(Bytes::from_static(data)) }))
    }

    fn plain() -> NewObject {
        NewObject {
            content_type: "text/plain".into(),
            metadata: BTreeMap::new(),
            only_if_absent: false,
        }
    }

    #[tokio::test]
    async fn replaced_chunks_wait_for_gc() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        storage.create_bucket("alice", "bkt").await.unwrap();
        let first = storage
            .put_object("alice", "bkt", "k", 3, body(b"one"), None, plain())
            .await
            .unwrap();
        let download = storage.open(&first, 0, 2).await.unwrap();
        storage
            .put_object("alice", "bkt", "k", 3, body(b"two"), None, plain())
            .await
            .unwrap();
        storage.run_gc().await;

        // The download opened before the overwrite still reads the old version.
        let old: Vec<Bytes> = download.try_collect().await.unwrap();
        assert_eq!(old.concat(), b"one");

        let (queued, file_id): (i64, String) =
            sqlx::query_as("SELECT COUNT(*), MAX(file_id) FROM chunk_gc")
                .fetch_one(&storage.db)
                .await
                .unwrap();
        assert_eq!(queued, 1);
        let account = storage.accounts().await.unwrap().remove(0);

        sqlx::query("UPDATE chunk_gc SET delete_after = 0")
            .execute(&storage.db)
            .await
            .unwrap();
        storage.run_gc().await;
        let (queued,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM chunk_gc")
            .fetch_one(&storage.db)
            .await
            .unwrap();
        assert_eq!(queued, 0);
        assert!(storage.drive.download(&account, &file_id, None).await.is_err());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn folder_stats_and_search_cover_nested_objects() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        seed_user_with_local_account(&storage, "bob", "bob@example.com").await;
        storage.create_bucket("alice", "bkt").await.unwrap();
        for (key, data) in [
            ("root.txt", &b"1"[..]),
            ("é_a/", b""),
            ("é_a/one.SQL", b"22"),
            ("é_a/deep/er/two.sql", b"333"),
            ("éxa/three.sql", b"4444"),
        ] {
            storage
                .put_object("alice", "bkt", key, data.len() as u64, body(data), None, plain())
                .await
                .unwrap();
        }
        let stats = |prefix: &'static str| {
            let storage = storage.clone();
            async move {
                storage
                    .folder_stats("alice", "bkt", prefix)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|f| (f.prefix, f.files, f.size))
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(
            stats("").await,
            [("".into(), 1, 1), ("é_a/".into(), 2, 5), ("éxa/".into(), 1, 4)]
        );
        assert_eq!(stats("é_a/").await, [("é_a/".into(), 1, 2), ("é_a/deep/".into(), 1, 3)]);
        assert!(stats("missing/").await.is_empty());

        let (hits, more) = storage.search_objects("alice", "bkt", "é_a/", "SQL", 10).await.unwrap();
        let keys: Vec<_> = hits.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, ["é_a/deep/er/two.sql", "é_a/one.SQL"]);
        assert!(!more);
        // The folder being searched is not part of the match, and % is not a wildcard.
        assert!(storage.search_objects("alice", "bkt", "é_a/", "_a", 10).await.unwrap().0.is_empty());
        assert!(storage.search_objects("alice", "bkt", "", "%", 10).await.unwrap().0.is_empty());
        let (hits, more) = storage.search_objects("alice", "bkt", "", "sql", 2).await.unwrap();
        assert_eq!((hits.len(), more), (2, true));

        assert_eq!(storage.folder_stats("bob", "bkt", "").await.unwrap_err().code, "AccessDenied");
        assert_eq!(
            storage.search_objects("bob", "bkt", "", "sql", 10).await.unwrap_err().code,
            "AccessDenied"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn conditional_put_never_replaces_an_object() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        storage.create_bucket("alice", "bkt").await.unwrap();
        let once = || NewObject {
            only_if_absent: true,
            ..plain()
        };
        let put = |data, new| storage.put_object("alice", "bkt", "k", 3, body(data), None, new);
        put(b"one", once()).await.unwrap();
        let err = put(b"two", once()).await.unwrap_err();
        assert_eq!(err.code, "PreconditionFailed");
        let id = storage.create_upload("alice", "bkt", "k", plain()).await.unwrap();
        let upload = storage.get_upload("alice", "bkt", "k", &id).await.unwrap();
        let e1 = storage.upload_part(&upload, 1, 3, body(b"abc"), None).await.unwrap();
        let err = storage.complete_upload(&upload, &[(1, e1)], true).await.unwrap_err();
        assert_eq!(err.code, "PreconditionFailed");
        assert_eq!(
            storage.head_object("bkt", "k").await.unwrap().etag,
            "f97c5d29941bfb1b2fdab0874906ab82"
        );
        put(b"two", plain()).await.unwrap();

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn only_idle_uploads_are_discarded() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        storage.create_bucket("alice", "bkt").await.unwrap();
        let mut ids = Vec::new();
        for key in ["idle", "active", "fresh"] {
            let id = storage.create_upload("alice", "bkt", key, plain()).await.unwrap();
            let upload = storage.get_upload("alice", "bkt", key, &id).await.unwrap();
            storage.upload_part(&upload, 1, 3, body(b"abc"), None).await.unwrap();
            ids.push(id);
        }
        // "active" started long ago but got a part just now.
        sqlx::query("UPDATE multipart_uploads SET created_at = 0 WHERE key != 'fresh'")
            .execute(&storage.db)
            .await
            .unwrap();
        sqlx::query("UPDATE multipart_parts SET created_at = 0 WHERE upload_id = ?")
            .bind(&ids[0])
            .execute(&storage.db)
            .await
            .unwrap();
        storage.abort_idle_uploads().await;
        let left: Vec<String> = storage
            .list_uploads("alice", "bkt")
            .await
            .unwrap()
            .into_iter()
            .map(|u| u.key)
            .collect();
        assert_eq!(left, ["active", "fresh"]);
        assert_eq!(storage.stored_on_account("acc-alice").await.unwrap().1, 6);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn accounts_with_errors_are_used_last() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        let good = storage.accounts().await.unwrap().remove(0);
        let broken = Account {
            id: "broken".into(),
            quota_total: Some(good.quota_total.unwrap() * 2),
            last_error: Some("invalid_grant".into()),
            ..good.clone()
        };
        let (_r, plan) = storage.allocate(vec![broken, good.clone()], 10).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].0.id, good.id);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn completed_upload_rejects_late_parts_and_second_complete() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        storage.create_bucket("alice", "bkt").await.unwrap();
        let id = storage.create_upload("alice", "bkt", "k", plain()).await.unwrap();
        let upload = storage.get_upload("alice", "bkt", "k", &id).await.unwrap();
        let e1 = storage.upload_part(&upload, 1, 3, body(b"abc"), None).await.unwrap();
        let e2 = storage.upload_part(&upload, 2, 3, body(b"def"), None).await.unwrap();
        let parts = vec![(1, e1), (2, e2)];
        let meta = storage.complete_upload(&upload, &parts, false).await.unwrap();
        assert_eq!(meta.etag, multipart_etag(&parts));
        assert_eq!(meta.size, 6);

        let again = storage.complete_upload(&upload, &parts, false).await.unwrap_err();
        assert_eq!(again.code, "NoSuchUpload");
        assert_eq!(
            storage.upload_part(&upload, 3, 3, body(b"ghi"), None).await.unwrap_err().code,
            "NoSuchUpload"
        );
        assert_eq!(
            storage.abort_upload("alice", "bkt", &id).await.unwrap_err().code,
            "NoSuchUpload"
        );

        let data: Vec<Bytes> = storage
            .open(&meta, 0, 5)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(data.concat(), b"abcdef");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn upload_never_lands_in_a_recreated_bucket_of_another_user() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        seed_user_with_local_account(&storage, "bob", "bob@example.com").await;
        storage.create_bucket("alice", "bkt").await.unwrap();
        let id = storage.create_upload("alice", "bkt", "k", plain()).await.unwrap();
        let upload = storage.get_upload("alice", "bkt", "k", &id).await.unwrap();
        let e1 = storage.upload_part(&upload, 1, 3, body(b"abc"), None).await.unwrap();

        // Simulates the bucket disappearing while the upload is still in flight.
        sqlx::query("DELETE FROM buckets WHERE name = 'bkt'")
            .execute(&storage.db)
            .await
            .unwrap();
        storage.create_bucket("bob", "bkt").await.unwrap();

        let err = storage.complete_upload(&upload, &[(1, e1)], false).await.unwrap_err();
        assert_eq!(err.code, "NoSuchBucket");
        let listing = storage.list_objects("bob", "bkt", "", None, None, 10).await.unwrap();
        assert!(listing.objects.is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn multi_tenant_bucket_and_drive_isolation() {
        let (storage, dir) = setup_test_storage().await;
        seed_user_with_local_account(&storage, "alice", "alice@example.com").await;
        seed_user_with_local_account(&storage, "bob", "bob@example.com").await;

        storage.create_bucket("alice", "shared-name").await.unwrap();
        // Same user creating same bucket -> BucketAlreadyOwnedByYou
        let own_err = storage.create_bucket("alice", "shared-name").await.unwrap_err();
        assert_eq!(own_err.code, "BucketAlreadyOwnedByYou");

        // Different user creating same bucket -> BucketAlreadyExists
        let taken_err = storage.create_bucket("bob", "shared-name").await.unwrap_err();
        assert_eq!(taken_err.code, "BucketAlreadyExists");

        // Bob cannot list or access Alice's bucket
        assert!(storage.list_buckets("bob").await.unwrap().is_empty());
        let deny_err = storage
            .list_objects("bob", "shared-name", "", None, None, 100)
            .await
            .unwrap_err();
        assert_eq!(deny_err.code, "AccessDenied");

        // Alice uploads an object -> stored strictly on Alice's account, not Bob's
        let payload = Bytes::from_static(b"hello multi-tenant saas");
        let stream: ByteStream = Box::pin(stream::once(async move { Ok(payload) }));
        storage
            .put_object(
                "alice",
                "shared-name",
                "notes.txt",
                23,
                stream,
                None,
                NewObject {
                    content_type: "text/plain".into(),
                    metadata: BTreeMap::new(),
                    only_if_absent: false,
                },
            )
            .await
            .unwrap();

        let (_, alice_bytes) = storage.stored_on_account("acc-alice").await.unwrap();
        let (_, bob_bytes) = storage.stored_on_account("acc-bob").await.unwrap();
        assert_eq!(alice_bytes, 23);
        assert_eq!(bob_bytes, 0);

        let _ = std::fs::remove_dir_all(dir);
    }
}
