use super::*;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::collections::HashSet;
use tar::{Archive, Builder, EntryType, Header};

pub fn compress(src: &mut File, name: &str, out: &mut File, progress: &mut Progress) -> Result<()> {
    let mut builder = Builder::new(GzEncoder::new(out, Compression::fast()));
    append(src, name, &mut builder, progress)?;
    builder.into_inner()?.finish()?;
    Ok(())
}

fn append(
    src: &mut File,
    name: &str,
    tar: &mut Builder<GzEncoder<&mut File>>,
    progress: &mut Progress,
) -> Result<()> {
    entry(src, name, tar, progress)?;
    if src.metadata()?.is_dir() {
        for child in names(src)? {
            append(
                &mut node(src, &child)?,
                &format!("{name}/{child}"),
                tar,
                progress,
            )?;
        }
    }
    Ok(())
}

pub(super) fn entry<W: Write>(
    src: &mut File,
    name: &str,
    tar: &mut Builder<W>,
    progress: &mut Progress,
) -> Result<()> {
    check(name)?;
    let meta = src.metadata()?;
    let size = if meta.is_file() { meta.len() } else { 0 };
    progress.add(size)?;
    let mut header = Header::new_ustar();
    header.set_path(name).map_err(|_| err(INVALID))?;
    header.set_mode(meta.mode() & 0o777);
    header.set_entry_type(if meta.is_dir() {
        EntryType::Directory
    } else {
        EntryType::Regular
    });
    header.set_mtime(meta.mtime().max(0) as u64);
    header.set_size(size);
    header.set_cksum();
    let mut data = progress.reader(&mut *src, size);
    tar.append(&header, &mut data)?;
    if data.data.limit() != 0 {
        return Err(err(INVALID));
    }
    progress.report(false);
    Ok(())
}

pub fn extract(src: File, out: &File, progress: &mut Progress) -> Result<()> {
    if !src.metadata()?.is_file() {
        return Err(err(INVALID));
    }
    // Limit both compressed input and actual inflation, including padding and headers.
    let budget = progress.max.saturating_add(16 * 1024 * 1024);
    if src.metadata()?.len() > budget {
        return Err(err(LIMIT));
    }
    unpack(GzDecoder::new(src.take(budget)), out, progress, budget)
}

pub(super) fn unpack(
    reader: impl Read,
    out: &File,
    progress: &mut Progress,
    budget: u64,
) -> Result<()> {
    let decoded = reader.take(budget);
    let mut archive = Archive::new(decoded);
    let mut seen = HashSet::new();
    let mut created = 0;
    // Raw iteration avoids allocating attacker-sized GNU long names and PAX records.
    for entry in archive.entries()?.raw(true) {
        let mut entry = entry.map_err(|_| err(INVALID))?;
        let kind = entry.header().entry_type();
        let size = entry.size();
        if !matches!(kind, EntryType::Directory | EntryType::Regular) || kind.is_dir() && size != 0
        {
            return Err(err(INVALID));
        }
        progress.add(size)?;
        let bytes = entry.path_bytes();
        let raw = std::str::from_utf8(&bytes).map_err(|_| err(INVALID))?;
        let path = if kind.is_dir() {
            raw.strip_suffix('/').unwrap_or(raw)
        } else {
            raw
        };
        check(path)?;
        if path.contains(':') || !seen.insert(path.to_owned()) {
            return Err(err(INVALID));
        }
        let mut parent = out.try_clone()?;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() && kind.is_file() {
                let mut file = create(&parent, part)?;
                if io::copy(&mut progress.reader(&mut entry, size), &mut file)? != size {
                    return Err(err(INVALID));
                }
                break;
            }
            parent = match mkdir(&parent, part) {
                Ok(dir) => {
                    created += 1;
                    if created > progress.item_limit() {
                        return Err(err(LIMIT));
                    }
                    dir
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => directory(&parent, part)?,
                Err(e) => return Err(e),
            };
        }
        progress.report(false);
    }
    let mut decoded = archive.into_inner();
    let mut buf = [0; 8192];
    loop {
        let n = decoded.read(&mut buf).map_err(|_| err(INVALID))?;
        if n == 0 {
            break;
        }
        if buf[..n].iter().any(|b| *b != 0) {
            return Err(err(INVALID));
        }
    }
    if progress.count == 0 {
        return Err(err(INVALID));
    }
    if decoded.limit() == 0 {
        return Err(err(LIMIT));
    }
    Ok(())
}
