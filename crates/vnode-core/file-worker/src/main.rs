// One request per process. All user-controlled paths are resolved inside the guest.
mod archive;
mod backup;
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, ResolveFlags};
use serde_json::json;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
};
type Result<T> = io::Result<T>;
const MAX_ITEMS: usize = 10_000;
const INVALID: i32 = 22;
const DENIED: i32 = 13;
const LIMIT: i32 = 27;
fn err(n: i32) -> io::Error {
    io::Error::from_raw_os_error(n)
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 10 {
        std::process::exit(1)
    }
    if args[0]
        .strip_prefix("/.vnode-files-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        let _ = std::fs::remove_file(&args[0]);
    }
    if let Err(e) = run(&args) {
        let code = match e.raw_os_error() {
            Some(2) => 2,
            Some(1 | 13 | 18 | 40) => 3,
            Some(17 | 39) => 4,
            Some(27) => 5,
            Some(20 | 21 | 22 | 36) => 6,
            Some(28 | 122) => 7,
            _ => 8,
        };
        std::process::exit(code)
    }
}

fn check(path: &str) -> Result<()> {
    if path.len() > 4095
        || path.split('/').count() > 64
        || path.split('/').any(|p| {
            matches!(p, "" | "." | "..")
                || p.starts_with(".vnode-files-")
                || p.len() > 255
                || p.contains('\\')
                || p.chars().any(char::is_control)
        })
    {
        return Err(err(INVALID));
    }
    Ok(())
}

fn open(base: &File, path: &str, flags: OFlags, mode: u32) -> Result<File> {
    Ok(fs::openat2(
        base,
        path,
        flags
            | OFlags::CLOEXEC
            | if flags.contains(OFlags::PATH) {
                OFlags::empty()
            } else {
                OFlags::NONBLOCK
            },
        Mode::from_raw_mode(mode),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )?
    .into())
}

fn directory(base: &File, path: &str) -> Result<File> {
    open(base, path, OFlags::RDONLY | OFlags::DIRECTORY, 0)
}

fn node(base: &File, path: &str) -> Result<File> {
    let probe = open(base, path, OFlags::PATH, 0)?;
    let meta = probe.metadata()?;
    if !meta.is_dir() && (!meta.is_file() || meta.nlink() != 1) {
        return Err(err(DENIED));
    }
    let file = open(base, path, OFlags::RDONLY, 0)?;
    let actual = file.metadata()?;
    if meta.ino() != actual.ino() || meta.dev() != actual.dev() {
        return Err(err(DENIED));
    }
    Ok(file)
}

fn split<'a>(base: &File, path: &'a str) -> Result<(File, &'a str)> {
    check(path)?;
    let (parent, name) = path.rsplit_once('/').unwrap_or((".", path));
    Ok((directory(base, parent)?, name))
}

fn create(parent: &File, name: &str) -> Result<File> {
    open(
        parent,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        0o600,
    )
}

fn mkdir(parent: &File, name: &str) -> Result<File> {
    fs::mkdirat(parent, name, Mode::from_raw_mode(0o700))?;
    directory(parent, name)
}

fn names(dir: &File) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_str().map_err(|_| err(INVALID))?;
        if matches!(name, "." | "..") {
            continue;
        }
        if names.len() >= MAX_ITEMS {
            return Err(err(LIMIT));
        }
        names.push(name.to_owned());
    }
    names.sort();
    Ok(names)
}

fn list(dir: &File) -> Result<()> {
    let mut items = Vec::new();
    for name in names(dir)? {
        if name.starts_with(".vnode-files-") {
            continue;
        }
        let stat = fs::statat(dir, &name, AtFlags::SYMLINK_NOFOLLOW)?;
        let kind = match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => "directory",
            FileType::RegularFile => "file",
            FileType::Symlink => "symlink",
            _ => "special",
        };
        items.push(json!({"name":name,"type":kind,"size_bytes":stat.st_size,
            "uid":stat.st_uid,"gid":stat.st_gid,"mode":format!("{:04o}",stat.st_mode&0o7777),
            "modified_at":stat.st_mtime}));
    }
    serde_json::to_writer(io::stdout(), &items)?;
    Ok(())
}

fn remove(
    parent: &File,
    name: &str,
    recursive: bool,
    depth: usize,
    mut progress: Option<&mut Progress>,
) -> Result<()> {
    if depth > 64 {
        return Err(err(LIMIT));
    }
    let stat = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let flags = if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
        let dir = directory(parent, name)?;
        if recursive {
            for child in names(&dir)? {
                remove(&dir, &child, true, depth + 1, progress.as_deref_mut())?
            }
        }
        AtFlags::REMOVEDIR
    } else {
        AtFlags::empty()
    };
    fs::unlinkat(parent, name, flags)?;
    if let Some(p) = progress {
        p.count += 1;
        p.report(false);
    }
    Ok(())
}

fn publish(parent: &File, temp: &str, dest: &str, overwrite: bool) -> Result<()> {
    let flags = if overwrite {
        RenameFlags::empty()
    } else {
        RenameFlags::NOREPLACE
    };
    fs::renameat_with(parent, temp, parent, dest, flags)?;
    Ok(())
}

// Publish only after the entire operation succeeds. Never merge into a live tree.
fn stage(
    parent: &File,
    dest: &str,
    temp: &str,
    dir: bool,
    overwrite: bool,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let mut output = if dir {
        mkdir(parent, temp)?
    } else {
        create(parent, temp)?
    };
    let result = write(&mut output)
        .and_then(|_| output.sync_all())
        .and_then(|_| publish(parent, temp, dest, overwrite && !dir));
    if result.is_err() {
        let _ = remove(parent, temp, true, 0, None);
    }
    result
}

fn upload(output: &mut File, max: u64) -> Result<()> {
    let mut stdin = io::stdin().lock();
    let mut left = max;
    let mut buf = [0; 65536];
    loop {
        let mut size = [0; 4];
        stdin.read_exact(&mut size)?;
        let n = u32::from_be_bytes(size) as usize;
        if n == 0 {
            break;
        }
        if n > buf.len() || n as u64 > left {
            return Err(err(LIMIT));
        }
        stdin.read_exact(&mut buf[..n])?;
        output.write_all(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

struct Progress {
    bytes: u64,
    count: usize,
    max: u64,
    last: u64,
    quiet: bool,
}
impl Progress {
    fn item_limit(&self) -> usize {
        if self.quiet { 100_000 } else { MAX_ITEMS }
    }
    fn add(&mut self, n: u64) -> Result<()> {
        if self.count >= self.item_limit() || n > self.max - self.bytes {
            return Err(err(LIMIT));
        }

        self.count += 1;
        Ok(())
    }
    fn reader<R: Read>(&mut self, source: R, size: u64) -> CountingReader<'_, R> {
        CountingReader {
            data: source.take(size),
            progress: self,
        }
    }
    fn report(&mut self, done: bool) {
        if self.quiet {
            return;
        }
        if done || self.count.is_multiple_of(32) || self.bytes - self.last >= 1024 * 1024 {
            println!("{} {}", self.count, self.bytes);
            self.last = self.bytes;
        }
    }
}

struct CountingReader<'a, R> {
    data: io::Take<R>,
    progress: &'a mut Progress,
}
impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self.data.read(buf)?;
        self.progress.bytes += n as u64;
        if self.progress.bytes - self.progress.last >= 1024 * 1024 {
            self.progress.report(false);
        }
        Ok(n)
    }
}

fn copy(src: &mut File, dest: &mut File, progress: &mut Progress, depth: usize) -> Result<()> {
    if depth > 64 {
        return Err(err(LIMIT));
    }
    let meta = src.metadata()?;
    if meta.is_dir() {
        progress.add(0)?;
        for name in names(src)? {
            check(&name)?;
            let mut child = node(src, &name)?;
            let mut out = if child.metadata()?.is_dir() {
                mkdir(dest, &name)?
            } else {
                create(dest, &name)?
            };
            copy(&mut child, &mut out, progress, depth + 1)?;
        }
    } else {
        progress.add(meta.len())?;
        if io::copy(&mut progress.reader(src, meta.len()), dest)? != meta.len() {
            return Err(err(INVALID));
        }
    }
    fs::fchmod(dest, Mode::from_raw_mode(meta.mode() & 0o777))?;
    progress.report(false);
    Ok(())
}

fn run(args: &[String]) -> Result<()> {
    let op = args[1].as_str();
    let guest = File::open("/")?;
    let root = if args[2] == "/" {
        guest
    } else {
        let path = args[2].strip_prefix('/').ok_or(err(INVALID))?;
        check(path)?;
        directory(&guest, path)?
    };
    let path = args[3].as_str();
    if op == "list" && path == "." {
        return list(&root);
    }
    if op == "backup" {
        return backup::write(&root, &args[4], args[7].parse().map_err(|_| err(INVALID))?);
    }
    let (parent, name) = split(&root, path)?;
    let dest = args[4].as_str();
    let overwrite = args[5] == "true";
    let mode = if args[6].is_empty() {
        0o644
    } else {
        u32::from_str_radix(&args[6], 8).map_err(|_| err(INVALID))?
    };
    if mode > 0o777 {
        return Err(err(INVALID));
    }
    let max = args[7].parse().map_err(|_| err(INVALID))?;
    let temp = format!(".vnode-files-{}", args[8]);
    let mut progress = Progress {
        bytes: 0,
        count: 0,
        max,
        last: 0,
        quiet: false,
    };
    match op {
        "restore" => stage(&parent, name, &temp, true, false, |out| {
            backup::restore(out, &mut progress)
        }),
        "list" => list(&directory(&parent, name)?),
        "download" | "text" => {
            let mut file = node(&parent, name)?;
            let meta = file.metadata()?;
            if !meta.is_file() {
                return Err(err(INVALID));
            }
            if op == "text" && meta.len() > 1024 * 1024 {
                return Err(err(LIMIT));
            }
            let mut out = io::stdout().lock();
            out.write_all(&meta.len().to_be_bytes())?;
            if io::copy(&mut Read::by_ref(&mut file).take(meta.len()), &mut out)? != meta.len() {
                return Err(err(INVALID));
            }
            Ok(())
        }
        "mkdir" => {
            let dir = mkdir(&parent, name)?;
            fs::fchmod(dir, Mode::from_raw_mode(mode))?;
            Ok(())
        }
        "create" | "upload" => {
            let old = match fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) if !overwrite => return Err(err(17)),
                Ok(m)
                    if FileType::from_raw_mode(m.st_mode) == FileType::RegularFile
                        && m.st_nlink == 1 =>
                {
                    Some(m)
                }
                Ok(_) => return Err(err(DENIED)),
                Err(rustix::io::Errno::NOENT) => None,
                Err(e) => return Err(e.into()),
            };
            stage(&parent, name, &temp, false, overwrite, |file| {
                if op == "upload" {
                    io::stdout().write_all(b"R")?;
                    io::stdout().flush()?;
                    upload(file, max)?;
                }
                let mut permissions = mode;
                if let Some(stat) = old {
                    fs::fchown(
                        &*file,
                        Some(fs::Uid::from_raw(stat.st_uid)),
                        Some(fs::Gid::from_raw(stat.st_gid)),
                    )?;
                    if args[6].is_empty() {
                        permissions = stat.st_mode & 0o777;
                    }
                }
                fs::fchmod(file, Mode::from_raw_mode(permissions))?;
                Ok(())
            })
        }
        "chmod" => {
            fs::fchmod(node(&parent, name)?, Mode::from_raw_mode(mode))?;
            Ok(())
        }
        "delete" => {
            let recursive = args[9] == "true";
            remove(
                &parent,
                name,
                recursive,
                0,
                recursive.then_some(&mut progress),
            )?;
            if recursive {
                progress.report(true)
            }
            Ok(())
        }
        "move" | "copy" | "compress" | "extract" => {
            let (to, leaf) = split(&root, dest)?;
            if dest == path || dest.starts_with(&format!("{path}/")) {
                return Err(err(INVALID));
            }
            let mut src = node(&parent, name)?;
            if op == "move" {
                let flags = if overwrite && src.metadata()?.is_file() {
                    RenameFlags::empty()
                } else {
                    RenameFlags::NOREPLACE
                };
                fs::renameat_with(&parent, name, &to, leaf, flags)?;
                return Ok(());
            }
            let dir = op == "extract" || (op == "copy" && src.metadata()?.is_dir());
            stage(&to, leaf, &temp, dir, overwrite, |out| match op {
                "copy" => copy(&mut src, out, &mut progress, 0),
                "compress" => archive::compress(&mut src, name, out, &mut progress),
                _ => archive::extract(src, out, &mut progress),
            })?;
            progress.report(true);
            Ok(())
        }
        _ => Err(err(INVALID)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs as stdfs, os::unix::fs::symlink};

    #[test]
    fn scope_and_atomic_publish() {
        let path = std::env::temp_dir().join(format!("vnode-worker-test-{}", std::process::id()));
        stdfs::create_dir(&path).unwrap();
        let base = File::open(&path).unwrap();
        stdfs::write(path.join("original"), b"before").unwrap();
        symlink("/", path.join("link")).unwrap();
        assert!(directory(&base, "link").is_err());
        assert!(node(&base, "link/etc/passwd").is_err());
        assert!(directory(&base, "..").is_err());
        stdfs::hard_link(path.join("original"), path.join("alias")).unwrap();
        assert!(node(&base, "alias").is_err());
        let res = stage(&base, "original", "tmp", false, true, |f| {
            f.write_all(b"partial")?;
            Err(err(INVALID))
        });
        assert!(res.is_err());
        assert!(!path.join("tmp").exists());
        assert!(stage(&base, "original", "tmp", false, false, |_| Ok(())).is_err());
        assert_eq!(stdfs::read(path.join("original")).unwrap(), b"before");
        stdfs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn byte_limit_is_cumulative() {
        let mut p = Progress {
            bytes: 0,
            count: 0,
            max: 3,
            last: 0,
            quiet: false,
        };
        p.add(2).unwrap();
        let n = io::copy(&mut p.reader(&b"ab"[..], 2), &mut io::sink()).unwrap();
        assert_eq!(n, 2);
        assert!(p.add(2).is_err());
        assert!(p.add(u64::MAX).is_err());
    }
}
