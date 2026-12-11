use std::{
    env,
    error::Error,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use crate::host_checks;

type MountError = Box<dyn Error + Send + Sync>;

struct Layout<'a> {
    mount: &'a Path,
    parent: &'a Path,
    size: u64,
    pool_path: PathBuf,
    image: PathBuf,
}

fn layout<'a>(
    mountpoint: &'a str,
    size_gib: u64,
    existing_pool_source: Option<&str>,
) -> Result<Layout<'a>, MountError> {
    let size = size_gib
        .checked_mul(1 << 30)
        .filter(|size| *size > 0)
        .ok_or("INCUS_STORAGE_DIR_QUOTA_SIZE_GIB must be a positive size in GiB")?;
    let mount = Path::new(mountpoint);
    let parent = mount
        .parent()
        .filter(|_| mount.is_absolute() && mount.file_name().is_some())
        .ok_or("INCUS_STORAGE_SOURCE must identify a dedicated absolute mount path")?;
    if !mountpoint
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
        || mountpoint
            .split('/')
            .skip(1)
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("Managed mount paths must use letters, numbers, slashes, dots, underscores or hyphens without relative components".into());
    }

    // Keep Incus's source inside the filesystem so it is absent before the mount is ready.
    let pool_path = mount.join("incus");
    if existing_pool_source.is_some_and(|source| Path::new(source) != pool_path) {
        return Err(format!("The existing directory pool uses a different source. Choose a new INCUS_STORAGE_POOL name to provision {pool_path:?}.").into());
    }

    Ok(Layout {
        mount,
        parent,
        size,
        pool_path,
        image: PathBuf::from(format!("{mountpoint}.vnode-ext4.img")),
    })
}

pub(super) fn preflight(
    mountpoint: &str,
    size_gib: u64,
    existing_pool_source: Option<&str>,
) -> Result<(), MountError> {
    let Layout {
        mount,
        parent,
        image,
        size,
        ..
    } = layout(mountpoint, size_gib, existing_pool_source)?;
    // SAFETY: geteuid reads process identity and takes no arguments.
    if unsafe { libc::geteuid() } != 0 {
        return Err("The managed quota filesystem requires root".into());
    }
    let path = env::var_os("PATH").unwrap_or_default();
    for tool in ["findmnt", "losetup", "systemd-escape", "systemctl", "mount"] {
        require_tool(&path, tool)?;
    }
    run("systemctl", &["show", "--property=Version", "--value"])?;

    let writable_parent = host_checks::check_creatable_directory(parent)?;
    check_parent(writable_parent, writable_parent == parent)?;
    if let Some(info) = find_mount(mountpoint)? {
        verify_mount(&info, &image)?;
    } else if mount.try_exists()? && fs::read_dir(mount)?.next().transpose()?.is_some() {
        return Err(format!("Refusing to mount over nonempty directory {mount:?}").into());
    }
    if fs::symlink_metadata(mount).is_ok() {
        check_mount_directory(mount)?;
    }

    let (unit_name, unit_path, unit) = mount_unit(mountpoint, &image)?;
    let unit_exists = check_unit(&unit_name, &unit_path, &unit)?;
    host_checks::access(Path::new("/etc/systemd/system"), libc::W_OK | libc::X_OK)?;
    if !check_image(&image, size, existing_pool_source.is_some() || unit_exists)? {
        require_tool(&path, "fallocate")?;
        require_tool(&path, "mkfs.ext4")?;
        if host_checks::available_space(writable_parent)? < size {
            return Err(format!(
                "Not enough free space for the {size_gib} GiB quota image at {image:?}"
            )
            .into());
        }
    }
    Ok(())
}

pub(super) fn prepare(
    mountpoint: &str,
    size_gib: u64,
    existing_pool_source: Option<&str>,
) -> Result<String, MountError> {
    let Layout {
        mount,
        parent,
        size,
        pool_path,
        image,
    } = layout(mountpoint, size_gib, existing_pool_source)?;

    fs::create_dir_all(parent)?;
    check_parent(parent, true)?;
    fs::create_dir_all(mount)?;
    check_mount_directory(mount)?;

    let mount_info = find_mount(mountpoint)?;
    if let Some(info) = &mount_info {
        verify_mount(info, &image)?;
    } else if fs::read_dir(mount)?.next().transpose()?.is_some() {
        return Err(format!("Refusing to mount over nonempty directory {mount:?}").into());
    }

    let (unit_name, unit_path, unit) = mount_unit(mountpoint, &image)?;
    let unit_exists = check_unit(&unit_name, &unit_path, &unit)?;
    if !check_image(
        &image,
        size,
        existing_pool_source.is_some() || unit_exists || mount_info.is_some(),
    )? {
        let file = tempfile::NamedTempFile::new_in(parent)?;
        let path = file.path().to_str().ok_or("Invalid backing image path")?;
        run("fallocate", &["-l", &size.to_string(), "--", path])?;
        run(
            "mkfs.ext4",
            &[
                "-F",
                "-m",
                "0",
                "-O",
                "quota,project",
                "-E",
                "quotatype=prjquota",
                path,
            ],
        )?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&image)?;
    }

    if !unit_exists {
        let mut file = tempfile::NamedTempFile::new_in("/etc/systemd/system")?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
        file.write_all(unit.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&unit_path)?;
    }
    run("systemctl", &["enable", "--now", &unit_name])?;
    let info = find_mount(mountpoint)?.ok_or("The managed quota filesystem did not mount")?;
    verify_mount(&info, &image)?;

    fs::create_dir_all(&pool_path)?;
    tracing::info!(%mountpoint, size_gib, "Using a dedicated ext4 filesystem with project quotas");
    pool_path
        .into_os_string()
        .into_string()
        .map_err(|_| "Invalid quota pool path".into())
}

fn require_tool(path: &std::ffi::OsStr, name: &str) -> Result<(), MountError> {
    if env::split_paths(path).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file() && host_checks::access(&candidate, libc::X_OK).is_ok()
    }) {
        Ok(())
    } else {
        Err(format!("Missing required tool {name} for the managed quota filesystem").into())
    }
}

fn check_parent(parent: &Path, direct_parent: bool) -> Result<(), MountError> {
    if parent.canonicalize()? != parent {
        return Err("The managed quota mount path must not use symlinks".into());
    }
    for ancestor in parent.ancestors() {
        let metadata = ancestor.metadata()?;
        let sticky_shared = metadata.mode() & 0o1000 != 0 && (!direct_parent || ancestor != parent);
        if metadata.uid() != 0 || (metadata.mode() & 0o022 != 0 && !sticky_shared) {
            return Err(format!(
                "Managed quota mount path has an untrusted parent directory: {ancestor:?}"
            )
            .into());
        }
    }
    Ok(())
}

fn check_mount_directory(mount: &Path) -> Result<(), MountError> {
    let metadata = fs::symlink_metadata(mount)?;
    if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
        return Err(
            "The managed quota mount path must be a root-owned directory writable only by root"
                .into(),
        );
    }
    Ok(())
}

fn mount_unit(mountpoint: &str, image: &Path) -> Result<(String, PathBuf, String), MountError> {
    let unit_name = run(
        "systemd-escape",
        &["--path", "--suffix=mount", "--", mountpoint],
    )?;
    let unit_name = unit_name.trim().to_owned();
    let unit_path = Path::new("/etc/systemd/system").join(&unit_name);
    let unit = format!(
        "# Managed by vNode\n[Unit]\nDescription=vNode quota filesystem\nBefore=incus.service\n\n[Mount]\nWhat={}\nWhere={mountpoint}\nType=ext4\nOptions=loop,prjquota,nofail\n\n[Install]\nWantedBy=local-fs.target\n",
        image.display(),
    );
    Ok((unit_name, unit_path, unit))
}

fn check_unit(name: &str, path: &Path, expected: &str) -> Result<bool, MountError> {
    let exists = path.try_exists()?;
    if exists && fs::read(path)? != expected.as_bytes() {
        return Err(format!("Mount unit {name} already exists with different settings").into());
    }
    Ok(exists)
}

fn check_image(image: &Path, size: u64, must_exist: bool) -> Result<bool, MountError> {
    match fs::symlink_metadata(image) {
        Ok(metadata) => {
            if !metadata.is_file() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
                return Err(format!("Backing image {image:?} must be a root-owned regular file writable only by root").into());
            }
            if metadata.len() != size {
                return Err(format!(
                    "Backing image {image:?} already exists with a different size"
                )
                .into());
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !must_exist => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "Backing image {image:?} is missing. Restore it before starting vNode."
        )
        .into()),
        Err(error) => Err(error.into()),
    }
}

fn find_mount(mountpoint: &str) -> Result<Option<String>, MountError> {
    let output = Command::new("findmnt")
        .args([
            "--noheadings",
            "--raw",
            "--output",
            "SOURCE,FSTYPE,OPTIONS",
            "--mountpoint",
            mountpoint,
        ])
        .output()?;
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(None);
    }
    command_output("findmnt", output).map(Some)
}

fn verify_mount(info: &str, image: &Path) -> Result<(), MountError> {
    let mut fields = info.split_whitespace();
    let device = fields
        .next()
        .ok_or("Cannot determine the device for the quota filesystem")?;
    let filesystem = fields.next();
    let has_project_quota = fields
        .next()
        .is_some_and(|options| options.split(',').any(|option| option == "prjquota"));
    if filesystem != Some("ext4") || !has_project_quota {
        return Err("The dedicated mount must be ext4 with prjquota enabled".into());
    }

    let image_path = image.to_str().ok_or("Invalid backing image path")?;
    let devices = run(
        "losetup",
        &[
            "--list",
            "--noheadings",
            "--output",
            "NAME",
            "--associated",
            image_path,
        ],
    )?;
    if !devices.split_whitespace().any(|name| name == device) {
        return Err(format!("The quota filesystem is not backed by {image:?}").into());
    }
    Ok(())
}

fn run(command: &str, args: &[&str]) -> Result<String, MountError> {
    let output = Command::new(command)
        .args(args)
        .output()
        .map_err(|error| format!("Could not run {command}: {error}"))?;
    command_output(command, output)
}

fn command_output(command: &str, output: Output) -> Result<String, MountError> {
    if output.status.success() {
        Ok(String::from_utf8(output.stdout)?)
    } else {
        Err(format!(
            "{command} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into())
    }
}
