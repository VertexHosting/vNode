use super::storage::{BackupStorage, Reader, Upload};
use crate::env::Env;
use async_trait::async_trait;
use aws_sdk_s3::{
    Client, Config,
    config::{Credentials, Region},
    types::{CompletedMultipartUpload, CompletedPart},
};
use std::io;

const PART: usize = 16 << 20;

#[derive(Clone)]
pub(super) struct S3 {
    client: Client,
    bucket: String,
}

fn unavailable(_: impl std::fmt::Debug) -> io::Error {
    io::Error::other("S3 request failed")
}

impl S3 {
    pub fn configured(env: &Env) -> io::Result<Option<Self>> {
        let Some(bucket) = &env.vnode_backups_s3_bucket else {
            return Ok(None);
        };
        if bucket.trim().is_empty() {
            return Err(io::Error::other("VNODE_BACKUPS_S3_BUCKET cannot be blank"));
        }
        let required = |value: &Option<String>| {
            value
                .clone()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| {
                    io::Error::other(
                        "S3 backups require a region, access key ID and secret access key",
                    )
                })
        };
        let credentials = Credentials::new(
            required(&env.vnode_backups_s3_access_key_id)?,
            required(&env.vnode_backups_s3_secret_access_key)?,
            env.vnode_backups_s3_session_token.clone(),
            None,
            "vnode-backups",
        );
        let mut builder = Config::builder()
            .behavior_version_latest()
            .region(Region::new(required(&env.vnode_backups_s3_region)?))
            .credentials_provider(credentials);
        if let Some(endpoint) = &env.vnode_backups_s3_endpoint {
            if !endpoint.starts_with("https://") {
                return Err(io::Error::other("VNODE_BACKUPS_S3_ENDPOINT requires HTTPS"));
            }
            builder = builder.endpoint_url(endpoint).force_path_style(true);
        }
        Ok(Some(Self {
            client: Client::from_conf(builder.build()),
            bucket: bucket.clone(),
        }))
    }
}

fn object(key: &str) -> String {
    format!("vnode/backups/{key}.tar.gz")
}

#[async_trait]
impl BackupStorage for S3 {
    async fn begin(&self, key: &str) -> io::Result<Box<dyn Upload>> {
        Ok(Box::new(Multipart {
            store: self.clone(),
            key: object(key),
            upload_id: None,
            parts: Vec::new(),
            buffer: Vec::new(),
        }))
    }

    async fn open(&self, key: &str, size: u64) -> io::Result<Reader> {
        let output = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(object(key))
            .send()
            .await
            .map_err(unavailable)?;
        if output.content_length() != Some(size as i64) {
            return Err(io::Error::other("Stored backup size changed"));
        }
        Ok(Box::new(output.body.into_async_read()))
    }

    async fn delete(&self, key: &str) -> io::Result<()> {
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(object(key))
            .send()
            .await
            .map_err(unavailable)?;
        Ok(())
    }
}

struct Multipart {
    store: S3,
    key: String,
    upload_id: Option<String>,
    parts: Vec<CompletedPart>,
    buffer: Vec<u8>,
}

impl Multipart {
    async fn part(&mut self) -> io::Result<()> {
        if self.upload_id.is_none() {
            let job = self
                .store
                .client
                .create_multipart_upload()
                .bucket(&self.store.bucket)
                .key(&self.key)
                .content_type("application/gzip")
                .send()
                .await
                .map_err(unavailable)?;
            self.upload_id = job.upload_id;
        }
        let number = self.parts.len() as i32 + 1;
        let result = self
            .store
            .client
            .upload_part()
            .bucket(&self.store.bucket)
            .key(&self.key)
            .upload_id(self.upload_id.as_deref().ok_or_else(|| unavailable(()))?)
            .part_number(number)
            .body(std::mem::take(&mut self.buffer).into())
            .send()
            .await
            .map_err(unavailable)?;
        self.parts.push(
            CompletedPart::builder()
                .part_number(number)
                .e_tag(result.e_tag.ok_or_else(|| unavailable(()))?)
                .set_checksum_crc32(result.checksum_crc32)
                .build(),
        );
        Ok(())
    }
}

#[async_trait]
impl Upload for Multipart {
    async fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let (head, rest) = bytes.split_at(bytes.len().min(PART - self.buffer.len()));
            self.buffer.extend_from_slice(head);
            bytes = rest;
            if self.buffer.len() == PART {
                self.part().await?;
            }
        }
        Ok(())
    }

    async fn commit(mut self: Box<Self>) -> io::Result<()> {
        if self.upload_id.is_none() {
            self.store
                .client
                .put_object()
                .bucket(&self.store.bucket)
                .key(&self.key)
                .content_type("application/gzip")
                .body(std::mem::take(&mut self.buffer).into())
                .send()
                .await
                .map_err(unavailable)?;
            return Ok(());
        }
        if !self.buffer.is_empty() {
            self.part().await?;
        }
        let parts = CompletedMultipartUpload::builder()
            .set_parts(Some(std::mem::take(&mut self.parts)))
            .build();
        self.store
            .client
            .complete_multipart_upload()
            .bucket(&self.store.bucket)
            .key(&self.key)
            .set_upload_id(self.upload_id.clone())
            .multipart_upload(parts)
            .send()
            .await
            .map_err(unavailable)?;
        self.upload_id = None;
        Ok(())
    }
}

impl Drop for Multipart {
    fn drop(&mut self) {
        let Some(id) = self.upload_id.take() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let abort = self
            .store
            .client
            .abort_multipart_upload()
            .bucket(&self.store.bucket)
            .key(&self.key)
            .upload_id(id);
        runtime.spawn(async move {
            if abort.send().await.is_err() {
                tracing::warn!("Could not abort S3 backup upload");
            }
        });
    }
}
