//! Object storage for claim documents: any S3-compatible service
//! (Cloudflare R2 in production). Objects are already AES-256-GCM
//! ciphertext when they get here; the storage provider never sees a
//! readable document.

use std::time::Duration;

use anyhow::Context;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

const SIGNATURE_TTL: Duration = Duration::from_secs(60);

/// Its errors never name the object: the address is taken off them, since the
/// name of a certificate's page has a TIN in it.
pub struct ObjectStore {
    bucket: Bucket,
    credentials: Credentials,
    http: reqwest::Client,
}

impl ObjectStore {
    pub fn new(endpoint: &str, region: &str, bucket: &str, key_id: &str, secret: &str) -> anyhow::Result<Self> {
        let endpoint = endpoint.parse().context("S3_ENDPOINT must be a URL")?;
        let bucket = Bucket::new(endpoint, UrlStyle::Path, bucket.to_owned(), region.to_owned())
            .context("S3 bucket settings are not valid")?;
        let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
        Ok(Self { bucket, credentials: Credentials::new(key_id, secret), http })
    }

    pub async fn put(&self, key: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        let url = self.bucket.put_object(Some(&self.credentials), key).sign(SIGNATURE_TTL);
        let sent = self.http.put(url).body(bytes).send().await.and_then(reqwest::Response::error_for_status);
        sent.map_err(reqwest::Error::without_url).context("object upload failed")?;
        Ok(())
    }

    /// The object's bytes, or `None` if it does not exist.
    pub async fn get(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let url = self.bucket.get_object(Some(&self.credentials), key).sign(SIGNATURE_TTL);
        let response = self.http.get(url).send().await.map_err(reqwest::Error::without_url)?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response =
            response.error_for_status().map_err(reqwest::Error::without_url).context("object download failed")?;
        let bytes = response.bytes().await.map_err(reqwest::Error::without_url)?;
        Ok(Some(bytes.to_vec()))
    }

    /// Deleting a missing object succeeds.
    pub async fn delete(&self, key: &str) -> anyhow::Result<()> {
        let url = self.bucket.delete_object(Some(&self.credentials), key).sign(SIGNATURE_TTL);
        let response = self.http.delete(url).send().await.map_err(reqwest::Error::without_url)?;
        if response.status() != reqwest::StatusCode::NOT_FOUND {
            response.error_for_status().map_err(reqwest::Error::without_url).context("object delete failed")?;
        }
        Ok(())
    }
}

/// Where claim document ciphertext lives: in Postgres (development) or in
/// object storage (production).
pub enum DocumentStore {
    Database,
    Objects(Box<ObjectStore>),
}

impl DocumentStore {
    /// Whether files live in object storage (so deleting rows leaves
    /// objects to delete).
    pub fn is_objects(&self) -> bool {
        matches!(self, Self::Objects(_))
    }

    /// Removes objects whose rows were purged, and answers the ones it
    /// could not remove: (key, why). Nothing to do for the database store.
    pub async fn delete_each(&self, keys: &[String]) -> Vec<(String, anyhow::Error)> {
        let Self::Objects(store) = self else { return Vec::new() };
        let mut failed = Vec::new();
        for key in keys {
            if let Err(error) = store.delete(key).await {
                failed.push((key.clone(), error));
            }
        }
        failed
    }
}
