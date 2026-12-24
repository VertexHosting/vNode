use super::{Entry, Error};
use bytes::{Buf, Bytes, BytesMut};
use serde::Serialize;
use tokio::{
    sync::OwnedSemaphorePermit,
    time::{Instant, timeout_at},
};
use vnode_incus::{ExecOutput, ExecSession};

#[derive(Serialize)]
pub struct Progress {
    entries: u64,
    bytes: u64,
}

pub struct Transfer {
    session: ExecSession,
    pub deadline: Instant,
    _permit: OwnedSemaphorePermit,
    limit: u64,
    transferred: u64,
    buffer: BytesMut,
}

impl Transfer {
    pub(super) fn new(
        session: ExecSession,
        deadline: Instant,
        limit: u64,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            session,
            deadline,
            _permit: permit,
            limit,
            transferred: 0,
            buffer: BytesMut::new(),
        }
    }

    async fn output(&mut self) -> Result<Option<Bytes>, Error> {
        timeout_at(self.deadline, async {
            while let Some(output) = self.session.next_output().await? {
                if let ExecOutput::Stdout(data) = output
                    && !data.is_empty()
                {
                    return Ok(Some(data));
                }
            }
            match self.session.exit_code().await? {
                0 => Ok(None),
                2 => Err(Error::Missing),
                3 => Err(Error::Denied),
                4 => Err(Error::Conflict),
                5 => Err(Error::Limit),
                6 => Err(Error::Invalid),
                7 => Err(Error::Full),
                _ => Err(Error::Guest),
            }
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    pub(super) async fn ready(&mut self) -> Result<(), Error> {
        if self.output().await?.as_deref() != Some(b"R") {
            return Err(Error::Guest);
        }
        Ok(())
    }

    pub async fn complete(mut self) -> Result<(), Error> {
        if self.output().await?.is_some() {
            return Err(Error::Guest);
        }
        Ok(())
    }

    pub async fn list(mut self) -> Result<Vec<Entry>, Error> {
        while let Some(data) = self.output().await? {
            if self.buffer.len() + data.len() > 8 * 1024 * 1024 {
                return Err(Error::Limit);
            }
            self.buffer.extend_from_slice(&data);
        }
        serde_json::from_slice(&self.buffer).map_err(|_| Error::Guest)
    }

    pub async fn send(&mut self, data: Bytes) -> Result<(), Error> {
        if data.len() as u64 > self.limit - self.transferred {
            return Err(Error::Limit);
        }
        self.transferred += data.len() as u64;
        for chunk in data.chunks(65536) {
            let mut frame = BytesMut::with_capacity(chunk.len() + 4);
            frame.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
            frame.extend_from_slice(chunk);
            self.session.write(frame.freeze()).await?;
        }
        Ok(())
    }

    pub async fn commit(mut self) -> Result<u64, Error> {
        let size = self.transferred;
        // A dropped request never sends this explicit end marker.
        self.session.write(Bytes::from_static(&[0; 4])).await?;
        self.session.finish_input().await?;
        self.complete().await?;
        Ok(size)
    }

    pub async fn download_size(&mut self) -> Result<u64, Error> {
        while self.buffer.len() < 8 {
            let data = self.output().await?.ok_or(Error::Guest)?;
            self.buffer.extend_from_slice(&data);
        }
        self.limit = self.buffer.get_u64();
        Ok(self.limit)
    }

    // Unlike a file download, the compressed size is unknown up front.
    pub(crate) async fn archive_chunk(&mut self) -> Result<Option<Bytes>, Error> {
        let chunk = self.output().await?;
        if let Some(data) = &chunk {
            if data.len() as u64 > self.limit - self.transferred {
                return Err(Error::Limit);
            }
            self.transferred += data.len() as u64;
        }
        Ok(chunk)
    }

    pub async fn read(&mut self) -> Result<Option<Bytes>, Error> {
        let data = if self.buffer.is_empty() {
            self.output().await?
        } else {
            Some(self.buffer.split().freeze())
        };
        if let Some(chunk) = &data {
            if chunk.len() as u64 > self.limit - self.transferred {
                return Err(Error::Interrupted);
            }
            self.transferred += chunk.len() as u64;
        } else if self.transferred != self.limit {
            return Err(Error::Interrupted);
        }
        Ok(data)
    }

    pub async fn text(mut self) -> Result<String, Error> {
        let size = self.download_size().await?;
        if size > 1024 * 1024 {
            return Err(Error::Limit);
        }
        let mut bytes = Vec::with_capacity(size as usize);
        while let Some(data) = self.read().await? {
            bytes.extend_from_slice(&data);
        }
        String::from_utf8(bytes).map_err(|_| Error::Invalid)
    }

    pub async fn progress(&mut self) -> Result<Option<Progress>, Error> {
        loop {
            if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line = self.buffer.split_to(end + 1);
                let (entries, bytes) = std::str::from_utf8(&line[..end])
                    .ok()
                    .and_then(|s| s.split_once(' '))
                    .ok_or(Error::Guest)?;
                return Ok(Some(Progress {
                    entries: entries.parse().map_err(|_| Error::Guest)?,
                    bytes: bytes.parse().map_err(|_| Error::Guest)?,
                }));
            }
            if self.buffer.len() > 64 {
                return Err(Error::Guest);
            }
            let Some(data) = self.output().await? else {
                return if self.buffer.is_empty() {
                    Ok(None)
                } else {
                    Err(Error::Guest)
                };
            };
            self.buffer.extend_from_slice(&data);
        }
    }
}
