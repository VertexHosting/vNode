use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    Error, InstallAsset, Instructions, Manifest, ResolvedInstallation, Value, invalid,
    manifest::expand_env, resolved::safe_path,
};

pub const MANIFEST_PATH: &str = "Blueprint.toml";

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub archive_bytes: u64,
    pub total_bytes: usize,
    pub file_bytes: usize,
    pub manifest_bytes: usize,
    pub entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            archive_bytes: 32 * 1024 * 1024,
            total_bytes: 24 * 1024 * 1024,
            file_bytes: 8 * 1024 * 1024,
            manifest_bytes: 64 * 1024,
            entries: 256,
        }
    }
}

pub struct Package {
    manifest: Manifest,
    files: BTreeMap<String, Vec<u8>>,
}

impl Package {
    pub fn read(mut source: impl Read + Seek, limits: Limits) -> Result<Self, Error> {
        let (entries, directory) = zip_directory(&mut source, limits)?;
        source.rewind()?;
        let mut zip = ZipArchive::new(source)?;
        // zip indexes entries by name, so it can otherwise hide exact duplicates.
        if zip.len() != entries
            || zip.central_directory_start() != directory
            || zip.offset() != 0
            || zip.zip64_comment().is_some()
            || zip.has_overlapping_files()?
        {
            return Err(invalid(
                "Duplicate, overlapping or inconsistent ZIP entries",
            ));
        }
        let mut inventory = Inventory::new(limits);
        for index in 0..zip.len() {
            let entry = zip.by_index(index)?;
            let raw = std::str::from_utf8(entry.name_raw())
                .map_err(|_| invalid("ZIP name is not UTF-8"))?;
            let directory = entry.is_dir();
            let path = raw
                .strip_suffix('/')
                .filter(|_| directory)
                .unwrap_or(raw)
                .to_owned();
            let mode = entry.unix_mode().unwrap_or_default() & 0o170000;
            if mode != 0 && mode != if directory { 0o040000 } else { 0o100000 } {
                return Err(invalid("Links and special ZIP entries are not supported"));
            }
            if directory && entry.size() != 0 {
                return Err(invalid("ZIP directory contains data"));
            }
            inventory.add(path, directory, entry.size(), entry)?;
        }
        inventory.finish()
    }

    pub fn new(
        manifest: Manifest,
        files: BTreeMap<String, Vec<u8>>,
        limits: Limits,
    ) -> Result<Self, Error> {
        let mut inventory = Inventory::new(limits);
        let text = manifest.to_toml()?;
        inventory.add(
            MANIFEST_PATH.into(),
            false,
            text.len() as u64,
            text.as_bytes(),
        )?;
        for (path, data) in files {
            inventory.add(path, false, data.len() as u64, data.as_slice())?;
        }
        inventory.finish()
    }

    pub fn from_directory(directory: &Path, limits: Limits) -> Result<Self, Error> {
        if !directory.symlink_metadata()?.is_dir() {
            return Err(invalid("Package source must be a regular directory"));
        }
        let mut inventory = Inventory::new(limits);
        inventory.walk(directory, directory)?;
        inventory.finish()
    }

    pub fn write<W: Write + Seek>(&self, target: W) -> Result<W, Error> {
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut zip = ZipWriter::new(target);
        for (path, data) in &self.files {
            zip.start_file(path, options)?;
            zip.write_all(data)?;
        }
        Ok(zip.finish()?)
    }

    pub fn extract(&self, destination: &Path) -> Result<(), Error> {
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(destination)?;
        for (path, data) in &self.files {
            let file = destination.join(path);
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent)?;
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(file)?
                .write_all(data)?;
        }
        Ok(())
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, usize)> {
        self.files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.len()))
    }

    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    pub fn resolve(&self, supplied: &BTreeMap<String, Value>) -> Result<Instructions, Error> {
        let values = self.manifest.values(supplied)?;
        let installation = self
            .manifest
            .installation
            .as_ref()
            .map(|config| {
                let mut environment = expand_env(&config.environment, &values)?;
                environment.extend(values.clone());
                let script = self.required(&config.script)?;
                Ok::<_, Error>(ResolvedInstallation {
                    script: std::str::from_utf8(script)
                        .map_err(|_| invalid("Installation script is not UTF-8"))?
                        .into(),
                    shell: config.shell.clone(),
                    timeout_seconds: config.timeout,
                    environment,
                    assets: config
                        .assets
                        .iter()
                        .map(|path| {
                            Ok(InstallAsset {
                                path: path.clone(),
                                data_base64: STANDARD.encode(self.required(path)?),
                            })
                        })
                        .collect::<Result<_, Error>>()?,
                })
            })
            .transpose()?;
        let application = self
            .manifest
            .application
            .as_ref()
            .map(|app| app.resolve(&values))
            .transpose()?;
        let result = Instructions {
            blueprint: self.manifest.reference(),
            installation,
            application,
        };
        result.validate()?;
        Ok(result)
    }

    fn required(&self, path: &str) -> Result<&[u8], Error> {
        self.file(path)
            .ok_or_else(|| invalid(format!("Missing referenced file {path:?}")))
    }
}

// The bounds of VBP v1 fit in a single ZIP32 archive. Check the directory
// footer before handing the stream to zip so the entry count is bounded.
fn zip_directory(source: &mut (impl Read + Seek), limits: Limits) -> Result<(usize, u64), Error> {
    let length = source.seek(SeekFrom::End(0))?;
    if length > limits.archive_bytes {
        return Err(invalid("ZIP package exceeds the archive size limit"));
    }
    const END_SIZE: usize = 22;
    let tail_len = length.min((END_SIZE + u16::MAX as usize) as u64) as usize;
    source.seek(SeekFrom::Start(length - tail_len as u64))?;
    let mut tail = vec![0; tail_len];
    source.read_exact(&mut tail)?;
    let (offset, record) = tail
        .windows(END_SIZE)
        .enumerate()
        .rev()
        .find(|(offset, record)| {
            record.starts_with(b"PK\x05\x06")
                && *offset + END_SIZE + u16_at(record, 20) as usize == tail_len
        })
        .ok_or_else(|| invalid("Missing ZIP directory footer"))?;
    let entries = u16_at(record, 10) as usize;
    let start = u64::from(u32_at(record, 16));
    let size = u64::from(u32_at(record, 12));
    let footer = length - tail_len as u64 + offset as u64;
    if u16_at(record, 4) != 0
        || u16_at(record, 6) != 0
        || u16_at(record, 8) as usize != entries
        || entries == u16::MAX as usize
        || entries > limits.entries
        || start + size != footer
        || size < entries as u64 * 46
    {
        return Err(invalid(
            "Invalid or oversized ZIP directory; use a single ZIP32 archive",
        ));
    }
    Ok((entries, start))
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

struct Inventory {
    limits: Limits,
    total: usize,
    entries: usize,
    paths: BTreeMap<String, (String, bool, bool)>,
    files: BTreeMap<String, Vec<u8>>,
}

impl Inventory {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            total: 0,
            entries: 0,
            paths: BTreeMap::new(),
            files: BTreeMap::new(),
        }
    }

    fn walk(&mut self, root: &Path, directory: &Path) -> Result<(), Error> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            let name = path
                .strip_prefix(root)
                .expect("path belongs to package")
                .iter()
                .map(|part| {
                    part.to_str()
                        .ok_or_else(|| invalid("File name is not UTF-8"))
                })
                .collect::<Result<Vec<_>, _>>()?
                .join("/");
            if kind.is_dir() {
                self.add(name, true, 0, std::io::empty())?;
                self.walk(root, &path)?;
            } else if kind.is_file() {
                let file = File::open(path)?;
                self.add(name, false, file.metadata()?.len(), file)?;
            } else {
                return Err(invalid("Links and special files cannot be packed"));
            }
        }
        Ok(())
    }

    fn register(&mut self, path: &str, directory: bool, explicit: bool) -> Result<(), Error> {
        let key = path.to_ascii_lowercase();
        if let Some((existing, was_dir, was_explicit)) = self.paths.get_mut(&key) {
            if existing != path || !directory || !*was_dir || (explicit && *was_explicit) {
                return Err(invalid(format!(
                    "Duplicate or conflicting archive path {path:?}"
                )));
            }
            *was_explicit |= explicit;
        } else {
            self.paths
                .insert(key, (path.to_owned(), directory, explicit));
        }
        Ok(())
    }

    fn add(
        &mut self,
        path: String,
        directory: bool,
        declared: u64,
        reader: impl Read,
    ) -> Result<(), Error> {
        self.entries += 1;
        if self.entries > self.limits.entries || !safe_path(&path) {
            return Err(invalid(format!(
                "Unsafe archive path or entry limit exceeded: {path:?}"
            )));
        }
        for (index, _) in path.match_indices('/') {
            self.register(&path[..index], true, false)?;
        }
        self.register(&path, directory, true)?;
        if directory {
            return Ok(());
        }

        let limit = if path == MANIFEST_PATH {
            self.limits.file_bytes.min(self.limits.manifest_bytes)
        } else {
            self.limits.file_bytes
        };
        let limit = limit.min(self.limits.total_bytes - self.total);
        if declared > limit as u64 {
            return Err(invalid(format!(
                "Package member exceeds size limit: {path:?}"
            )));
        }
        let mut data = Vec::new();
        reader
            .take((limit as u64).saturating_add(1))
            .read_to_end(&mut data)?;
        if data.len() > limit || data.len() as u64 != declared {
            return Err(invalid(format!(
                "Invalid size or size limit exceeded: {path:?}"
            )));
        }
        self.total += data.len();
        self.files.insert(path, data);
        Ok(())
    }

    fn finish(self) -> Result<Package, Error> {
        let bytes = self
            .files
            .get(MANIFEST_PATH)
            .ok_or_else(|| invalid("Missing Blueprint.toml"))?;
        let manifest = Manifest::parse(
            std::str::from_utf8(bytes).map_err(|_| invalid("Blueprint.toml is not UTF-8"))?,
        )?;
        let package = Package {
            manifest,
            files: self.files,
        };
        for reference in package.manifest.references() {
            package.required(reference)?;
        }
        if let Some(installation) = &package.manifest.installation {
            let script = package.required(&installation.script)?;
            if script.is_empty()
                || script.len() > 256 * 1024
                || script.contains(&0)
                || std::str::from_utf8(script).is_err()
            {
                return Err(invalid(
                    "Installation script must be UTF-8 text up to 256 KiB without NUL bytes",
                ));
            }
        }
        Ok(package)
    }
}
