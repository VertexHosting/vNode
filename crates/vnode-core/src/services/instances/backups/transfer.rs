use super::{Backup, BackupService, Error, files};
use bytes::BytesMut;
use sha2::{Digest, Sha256};
use tokio::{io::AsyncReadExt, time::timeout_at};

impl BackupService {
    pub(super) async fn save(
        &self,
        instance: &str,
        key: &str,
        app: Option<String>,
        selection: &str,
        slot: &super::Slot,
    ) -> Result<(), Error> {
        let mut upload = self.store(&slot.storage_engine)?.begin(key).await?;
        let mut stream = self
            .files
            .archive(instance, app, Some(selection), None, self.max)
            .await?;
        let mut hash = Sha256::new();
        let mut size = 0i64;
        let mut tail = BytesMut::new();
        // Keep only the final 16 bytes (skipped entry count and success marker).
        // The worker exit code must also confirm the transfer.
        while let Some(bytes) = stream.archive_chunk().await? {
            tail.extend_from_slice(&bytes);
            if tail.len() > 16 {
                let chunk = tail.split_to(tail.len() - 16);
                hash.update(&chunk);
                size += chunk.len() as i64;
                if size > slot.max_bytes {
                    return Err(Error::TooLarge);
                }
                upload.write(&chunk).await?;
            }
        }
        if size == 0 || tail.len() != 16 || &tail[8..] != b"VNBK0001" {
            return Err(Error::Integrity);
        }
        let skipped = i64::from_be_bytes(tail[..8].try_into().map_err(|_| Error::Integrity)?);
        if skipped < 0 {
            return Err(Error::Integrity);
        }
        upload.commit().await?;
        self.db()
            .finish(key, size, &format!("{:x}", hash.finalize()), skipped)
            .await?;
        Ok(())
    }

    pub(super) async fn recover(
        &self,
        instance: &str,
        entry: Backup,
        path: &str,
    ) -> Result<(), Error> {
        let mut source = self
            .store(&entry.storage_engine)?
            .open(&entry.id, entry.size_bytes as u64)
            .await?;
        let mut stream = self
            .files
            .archive(instance, entry.application_id, None, Some(path), self.max)
            .await?;
        timeout_at(stream.deadline, async {
            let mut buffer = vec![0; 65536];
            let mut hash = Sha256::new();
            let mut size = 0i64;
            loop {
                let n = source.read(&mut buffer).await?;
                if n == 0 {
                    break;
                }
                size += n as i64;
                if size > entry.size_bytes {
                    return Err(Error::Integrity);
                }
                hash.update(&buffer[..n]);
                stream
                    .send(bytes::Bytes::copy_from_slice(&buffer[..n]))
                    .await?;
            }
            // Only commit the guest staging directory after verifying the stored object.
            if size != entry.size_bytes || Some(format!("{:x}", hash.finalize())) != entry.sha256 {
                return Err(Error::Integrity);
            }
            stream.commit().await?;
            Ok(())
        })
        .await
        .map_err(|_| files::Error::Timeout)?
    }
}
