use super::*;
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use std::io::{BufRead, BufReader, BufWriter};

// stdout carries just the archive and a fixed-size transfer receipt. vNode
// strips the receipt before publishing the archive outside the guest.
pub fn write(root: &File, selection: &str, max: u64) -> Result<()> {
    let (includes, excludes): (Vec<String>, Vec<String>) =
        serde_json::from_str(selection).map_err(|_| err(INVALID))?;
    let mut progress = Progress {
        bytes: 0,
        count: 0,
        max,
        last: 0,
        quiet: true,
    };
    let mut skipped = 0u64;
    let mut out = BufWriter::with_capacity(65536, io::stdout().lock());
    let mut tar = tar::Builder::new(GzEncoder::new(&mut out, Compression::fast()));
    for path in includes {
        if path != "." {
            check(&path)?;
        }
        let mut source = node(root, &path)?;
        visit(
            &mut source,
            &path,
            &excludes,
            &mut tar,
            &mut progress,
            &mut skipped,
        )?;
    }
    if progress.count == 0 {
        return Err(err(INVALID));
    }
    tar.into_inner()?.finish()?;
    out.write_all(&skipped.to_be_bytes())?;
    out.write_all(b"VNBK0001")?;
    out.flush()
}

fn visit<W: Write>(
    src: &mut File,
    path: &str,
    excludes: &[String],
    tar: &mut tar::Builder<W>,
    progress: &mut Progress,
    skipped: &mut u64,
) -> Result<()> {
    if path != "." {
        if path.contains(':') {
            return Err(err(INVALID));
        }
        archive::entry(src, path, tar, progress)?;
    }
    if !src.metadata()?.is_dir() {
        return Ok(());
    }
    for name in names(src)? {
        let child = if path == "." {
            name.clone()
        } else {
            format!("{path}/{name}")
        };
        if excludes.contains(&child) {
            continue;
        }
        if name.starts_with(".vnode-files-") {
            *skipped += 1;
            continue;
        }
        check(&child)?;
        match node(src, &name) {
            Ok(mut file) => visit(&mut file, &child, excludes, tar, progress, skipped)?,
            // Never cross a mount or follow links. Don't hide ordinary I/O or permission errors.
            Err(e) if matches!(e.raw_os_error(), Some(18 | 40)) => *skipped += 1,
            Err(e) if e.raw_os_error() == Some(DENIED) => {
                let stat = fs::statat(&*src, &name, AtFlags::SYMLINK_NOFOLLOW)?;
                match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Directory => return Err(e),
                    FileType::RegularFile if stat.st_nlink == 1 => return Err(e),
                    _ => *skipped += 1,
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

// The existing upload protocol ends with an explicit zero frame. A dropped
// stream, even after the last gzip byte, must not publish the staging directory.
struct Frames<R> {
    input: R,
    left: usize,
    ended: bool,
}
impl<R: Read> Read for Frames<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.ended || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut size = [0; 4];
            self.input.read_exact(&mut size)?;
            self.left = u32::from_be_bytes(size) as usize;
            if self.left > 65536 {
                return Err(err(INVALID));
            }
            if self.left == 0 {
                self.ended = true;
                return Ok(0);
            }
        }
        let n = buf.len().min(self.left);
        self.input.read_exact(&mut buf[..n])?;
        self.left -= n;
        Ok(n)
    }
}

pub fn restore(out: &File, progress: &mut Progress) -> Result<()> {
    progress.quiet = true;
    io::stdout().write_all(b"R")?;
    io::stdout().flush()?;
    let mut framed = BufReader::new(Frames {
        input: io::stdin().lock(),
        left: 0,
        ended: false,
    });
    let budget = progress.max.saturating_add(128 << 20);
    archive::unpack(GzDecoder::new(&mut framed), out, progress, budget)?;
    if !framed.fill_buf()?.is_empty() {
        return Err(err(INVALID));
    }
    Ok(())
}
