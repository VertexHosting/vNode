use std::{
    env, fs,
    io::{self, Write},
    net::SocketAddr,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path},
    process::Command,
};

use nanoid::nanoid;
use tempfile::NamedTempFile;

use crate::CommandError;

const SERVICE: &str = "vnode.service";
const SYSTEMD_DIR: &str = "/etc/systemd/system";

#[derive(Default)]
struct Options {
    unattended: bool,
    values: std::collections::BTreeMap<String, String>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<Self, CommandError> {
        let mut options = Self::default();
        while let Some(arg) = args.next() {
            options.unattended = true;
            let arg = arg.to_str().ok_or("Expected UTF-8 install options")?;
            let (key, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(k, v)| (k, Some(v)));
            let value = match key {
                "--non-interactive" | "--no-start" | "--replace" | "--lvm-thin"
                    if inline.is_none() =>
                {
                    String::new()
                }
                "--dir" | "--api-host" | "--incus-socket" | "--db-dsn" | "--storage" | "--pool"
                | "--storage-source" | "--quota-size-gib" => inline
                    .map(String::from)
                    .or_else(|| args.next()?.into_string().ok())
                    .filter(|s| {
                        !s.is_empty() && !s.starts_with("--") && !s.chars().any(char::is_control)
                    })
                    .ok_or_else(|| format!("Expected a value for {key}"))?,
                _ => {
                    return Err(
                        format!("Invalid install option {key}. See vnode install --help").into(),
                    );
                }
            };
            if options.values.insert(key.to_owned(), value).is_some() {
                return Err(format!("Duplicate option {key}").into());
            }
        }
        let storage = options
            .values
            .get("--storage")
            .map(String::as_str)
            .unwrap_or("existing");
        for (flag, allowed) in [
            ("--lvm-thin", storage == "lvm"),
            ("--storage-source", matches!(storage, "dir" | "quota-dir")),
            ("--quota-size-gib", storage == "quota-dir"),
        ] {
            if !allowed && options.has(flag) {
                return Err(format!("{flag} cannot be used with storage mode {storage}").into());
            }
        }
        Ok(options)
    }
    fn has(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
    fn value(
        &self,
        key: &str,
        label: &str,
        default: &str,
        valid: impl Fn(&str) -> bool,
    ) -> Result<String, CommandError> {
        if !self.unattended {
            return ask(label, default, valid);
        }
        let value = self.values.get(key).map(String::as_str).unwrap_or(default);
        if !valid(value) {
            return Err(format!("Invalid value for {key}").into());
        }
        Ok(value.into())
    }
}

pub(super) fn run(args: impl Iterator<Item = std::ffi::OsString>) -> Result<(), CommandError> {
    let mut args = args.peekable();
    if matches!(args.peek().and_then(|v| v.to_str()), Some("--help" | "-h")) {
        println!(
            "Usage: vnode install [options]

No options opens the guided installer. Any option skips all prompts.
  --non-interactive       Install with defaults
  --dir PATH              Installation directory [/opt/vnode]
  --api-host IP:PORT      API listen address [{}]
  --incus-socket PATH     Incus socket [/var/lib/incus/unix.socket]
  --db-dsn PATH           Database file [db/vnode.db]
  --storage MODE          existing (default), dir, quota-dir, lvm, zfs
  --pool NAME             Existing pool [default] or new pool [vnode]
  --storage-source PATH   Directory pool path [DIR/instances]
  --quota-size-gib N      Quota directory size [20]
  --lvm-thin              Enable thin provisioning for LVM
  --replace               Replace installed binaries, keeping .env
  --no-start              Leave service enablement and runtime unchanged",
            vnode_core::env::default_api_host()
        );
        return Ok(());
    }
    let opts = Options::parse(args)?;

    // SAFETY: geteuid takes no arguments and reads only the process identity.
    if unsafe { libc::geteuid() } != 0 {
        return Err("The systemd installer needs root. Run `sudo ./vnode install`.".into());
    }

    println!("vNode installer");
    let directory = opts.value(
        "--dir",
        "Installation directory",
        "/opt/vnode",
        valid_install_path,
    )?;
    let destination = Path::new(&directory);
    validate_directory(destination)?;

    let binary = destination.join("vnode");
    let env_file = destination.join(".env");
    let unit_path = Path::new(SYSTEMD_DIR).join(SERVICE);
    let unit = service_unit(&directory);
    let unit_exists = inspect_file(&unit_path)?.is_some();
    if unit_exists && fs::read(&unit_path)? != unit.as_bytes() {
        return Err(format!(
            "{} already exists with different settings",
            unit_path.display()
        )
        .into());
    }

    let executable = env::current_exe()?;
    let agent_source = executable.with_file_name("vnode-agent");
    let agent_destination = destination.join("vnode-agent");
    let agent_exists = inspect_file(&agent_destination)?.is_some();
    let binary_exists = inspect_file(&binary)?.is_some();
    let copy_binary = match (binary_exists, executable == binary) {
        (false, _) => true,
        (true, false) if opts.unattended => opts.has("--replace"),
        (true, false) => confirm("Replace the installed vNode binary", false)?,
        (true, true) => false,
    };
    if !copy_binary && fs::metadata(&binary)?.mode() & 0o100 == 0 {
        return Err(format!("{} is not executable", binary.display()).into());
    }

    let config = match inspect_file(&env_file)? {
        Some(metadata) if metadata.mode() & 0o077 != 0 => {
            return Err(format!(
                "{} contains credentials and must have owner-only permissions (0600)",
                env_file.display()
            )
            .into());
        }
        Some(_) => {
            println!("Keeping the existing {}.", env_file.display());
            None
        }
        None => Some(configuration(destination, &opts)?),
    };
    let start = if opts.unattended {
        !opts.has("--no-start")
    } else {
        confirm("Enable at boot and start or restart the service now", true)?
    };
    println!(
        "Binary  {}\nConfig  {}\nService {}",
        binary.display(),
        env_file.display(),
        unit_path.display()
    );
    if !opts.unattended && !confirm("Install vNode with these settings", false)? {
        println!("Installation cancelled.");
        return Ok(());
    }

    fs::create_dir_all(destination)?;
    validate_directory(destination)?;
    if copy_binary {
        copy_executable(&executable, &binary, binary_exists)?;
    }
    if agent_source != agent_destination && agent_source.is_file() && (!agent_exists || copy_binary)
    {
        copy_executable(&agent_source, &agent_destination, agent_exists)?;
    }
    if let Some(config) = config {
        write_new(&env_file, config.as_bytes(), 0o600)?;
    }
    if !unit_exists {
        write_new(&unit_path, unit.as_bytes(), 0o644)?;
    }

    println!("\nInstalled vNode");
    println!("  Directory    {}", destination.display());
    println!("  Executable   {}", binary.display());
    if agent_destination.is_file() {
        println!("  Guest agent  {}", agent_destination.display());
    }
    println!("  Config       {} (contains API_TOKEN)", env_file.display());
    println!("  Systemd unit {}", unit_path.display());
    // Read the installed config, independent of the shell that launched the installer.
    let settings = dotenvy::from_path_iter(&env_file)?
        .collect::<Result<std::collections::HashMap<_, _>, _>>()?;
    if let Some(path) = settings.get("DB_DSN") {
        println!("  Database     {}", destination.join(path).display());
    }
    for (label, key) in [
        ("API address", "API_HOST"),
        ("Incus socket", "INCUS_SOCKET_PATH"),
        ("Storage pool", "INCUS_STORAGE_POOL"),
    ] {
        if let Some(value) = settings.get(key) {
            println!("  {label:<12} {value}");
        }
    }

    systemctl(&["daemon-reload"])?;
    if start {
        // A running service already owns its listen port. It runs doctor on restart.
        let running = Command::new("systemctl")
            .args(["is-active", "--quiet", SERVICE])
            .status()?
            .success();
        if !running {
            let status = Command::new(&binary)
                .arg("doctor")
                .current_dir(destination)
                .env_clear()
                .env(
                    "PATH",
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                )
                .status()?;
            if !status.success() {
                return Err(format!(
                    "Preflight failed. Check {} and run the installer again.",
                    env_file.display()
                )
                .into());
            }
        }
        systemctl(&["enable", SERVICE])?;
        systemctl(&[if running { "restart" } else { "start" }, SERVICE])?;
        println!("\nEnabled {SERVICE} at boot and requested startup.");
    } else {
        println!("\nService state unchanged. To start, run sudo systemctl enable --now {SERVICE}");
    }
    println!("  Status       systemctl status {SERVICE}");
    println!("  Logs         journalctl -fu {SERVICE}");
    Ok(())
}

fn configuration(destination: &Path, opts: &Options) -> Result<String, CommandError> {
    let host = opts.value(
        "--api-host",
        "API listen IP:port",
        &vnode_core::env::default_api_host(),
        |value| {
            value
                .parse::<SocketAddr>()
                .is_ok_and(|addr| addr.port() != 0)
        },
    )?;
    let socket = opts.value(
        "--incus-socket",
        "Incus Unix socket",
        "/var/lib/incus/unix.socket",
        |value| Path::new(value).is_absolute(),
    )?;
    let database = opts.value(
        "--db-dsn",
        "Database file (relative to the install directory or absolute)",
        "db/vnode.db",
        |value| Path::new(value).file_name().is_some(),
    )?;
    let storage = opts.value(
        "--storage",
        "Storage setup (existing / dir / quota-dir / lvm / zfs)",
        "existing",
        |value| matches!(value, "existing" | "dir" | "quota-dir" | "lvm" | "zfs"),
    )?;
    let default_pool = if storage == "existing" {
        "default"
    } else {
        "vnode"
    };
    let pool = opts.value("--pool", "Incus storage pool name", default_pool, |value| {
        !matches!(value, "." | "..")
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    })?;

    let mut config = String::new();
    for (key, value) in [
        ("API_HOST", host.as_str()),
        ("API_TOKEN", &nanoid!(64)),
        ("INCUS_SOCKET_PATH", socket.as_str()),
        ("INCUS_STORAGE_POOL", pool.as_str()),
        ("DB_DSN", database.as_str()),
        ("VNODE_BACKUPS_DIR", "/var/lib/vnode/backups"),
        ("DB_DRIVER", "turso"),
        ("RUST_LOG", "info"),
    ] {
        env_value(&mut config, key, value);
    }

    match storage.as_str() {
        "dir" | "quota-dir" => {
            let default = destination.join("instances");
            let source = opts.value(
                "--storage-source",
                "Incus storage directory",
                default.to_str().expect("UTF-8 installation path"),
                |value| {
                    Path::new(value).is_absolute()
                        && (storage != "quota-dir"
                            || (valid_install_path(value)
                                && value.bytes().all(|byte| {
                                    byte.is_ascii_alphanumeric() || b"/._-".contains(&byte)
                                })))
                },
            )?;
            env_value(&mut config, "INCUS_STORAGE_DRIVER", "dir");
            env_value(&mut config, "INCUS_STORAGE_SOURCE", &source);
            if storage == "quota-dir" {
                let size = opts.value(
                    "--quota-size-gib",
                    "Total quota filesystem size in GiB",
                    "20",
                    |value| {
                        value
                            .parse::<u64>()
                            .is_ok_and(|size| size > 0 && size <= (i64::MAX as u64 >> 30))
                    },
                )?;
                env_value(&mut config, "INCUS_STORAGE_DIR_QUOTA_SIZE_GIB", &size);
            }
        }
        "lvm" => {
            env_value(&mut config, "INCUS_STORAGE_DRIVER", "lvm");
            if opts.has("--lvm-thin")
                || (!opts.unattended && confirm("Use LVM thin provisioning", false)?)
            {
                env_value(&mut config, "INCUS_STORAGE_LVM_THIN", "true");
            }
        }
        "zfs" => env_value(&mut config, "INCUS_STORAGE_DRIVER", "zfs"),
        _ => {}
    }
    Ok(config)
}

fn ask(label: &str, default: &str, valid: impl Fn(&str) -> bool) -> Result<String, CommandError> {
    loop {
        print!("{label} [{default}]: ");
        io::stdout().flush()?;
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer)? == 0 {
            return Err("Installer input ended before confirmation".into());
        }
        let answer = match answer.trim() {
            "" => default,
            answer => answer,
        };
        if !answer.chars().any(char::is_control) && valid(answer) {
            return Ok(answer.into());
        }
        println!("Invalid value for {label}. Try again.");
    }
}

fn confirm(label: &str, default: bool) -> Result<bool, CommandError> {
    let label = format!("{label} (y/n)");
    let answer = ask(&label, if default { "y" } else { "n" }, |answer| {
        matches!(
            answer.to_ascii_lowercase().as_str(),
            "y" | "yes" | "n" | "no"
        )
    })?;
    Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
}

fn valid_install_path(value: &str) -> bool {
    let path = Path::new(value);
    path.is_absolute()
        && !value.starts_with("//")
        && value
            .split('/')
            .skip(1)
            .all(|part| !matches!(part, "" | "." | ".."))
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

fn validate_directory(path: &Path) -> Result<(), CommandError> {
    for directory in path.ancestors() {
        match fs::symlink_metadata(directory) {
            Ok(metadata)
                if metadata.is_dir()
                    && metadata.uid() == 0
                    && (metadata.mode() & 0o022 == 0
                        || (directory != path && metadata.mode() & 0o1000 != 0)) => {}
            Ok(_) => {
                return Err(format!(
                    "The service needs a root-owned, protected installation path. Check {}.",
                    directory.display()
                )
                .into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn inspect_file(path: &Path) -> Result<Option<fs::Metadata>, CommandError> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0 =>
        {
            Ok(Some(metadata))
        }
        Ok(_) => Err(format!("Expected a root-owned regular file at {}", path.display()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn env_value(config: &mut String, key: &str, value: &str) {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$");
    config.push_str(&format!("{key}=\"{escaped}\"\n"));
}

fn service_unit(directory: &str) -> String {
    let working_dir = directory.replace('%', "%%");
    let executable = format!("{working_dir}/vnode")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(
        "# Managed by the vNode installer\n[Unit]\nDescription=vNode API\nAfter=network-online.target incus.service\nWants=network-online.target\n\n[Service]\nType=exec\nWorkingDirectory={working_dir}\nExecStart=:\"{executable}\"\nRestart=on-failure\nRestartSec=5s\n\n[Install]\nWantedBy=multi-user.target\n"
    )
}

fn write_new(path: &Path, contents: &[u8], mode: u32) -> Result<(), CommandError> {
    let mut file = NamedTempFile::new_in(path.parent().expect("installation file parent"))?;
    file.write_all(contents)?;
    publish(file, path, mode, false)
}

fn copy_executable(source: &Path, destination: &Path, replace: bool) -> Result<(), CommandError> {
    let mut source = fs::File::open(source)?;
    let mut file = NamedTempFile::new_in(destination.parent().expect("installation file parent"))?;
    io::copy(&mut source, &mut file)?;
    publish(file, destination, 0o755, replace)
}

fn publish(file: NamedTempFile, path: &Path, mode: u32, replace: bool) -> Result<(), CommandError> {
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<(), CommandError> {
    let status = Command::new("systemctl").args(args).status()?;
    if !status.success() {
        return Err(format!(
            "systemctl {} failed ({status}). Check `journalctl -u {SERVICE}`.",
            args.join(" ")
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Options, CommandError> {
        Options::parse(args.iter().map(std::ffi::OsString::from))
    }
    #[test]
    fn unattended_defaults() {
        assert!(!parse(&[]).unwrap().unattended);
        let opts = parse(&["--non-interactive"]).unwrap();
        let config = configuration(Path::new("/opt/vnode"), &opts).unwrap();
        assert!(config.contains("INCUS_STORAGE_POOL=\"default\""));
        assert!(config.contains(&vnode_core::env::default_api_host()));
        assert!(config.contains("API_TOKEN="));
    }
    #[test]
    fn mixed_options_and_invalid_combinations() {
        let opts = parse(&[
            "--storage=quota-dir",
            "--quota-size-gib",
            "40",
            "--no-start",
        ])
        .unwrap();
        let config = configuration(Path::new("/opt/custom"), &opts).unwrap();
        assert!(config.contains("/opt/custom/instances"));
        assert!(config.contains("INCUS_STORAGE_DIR_QUOTA_SIZE_GIB=\"40\""));
        assert!(opts.has("--no-start"));
        for args in [
            vec!["--pool"],
            vec!["--lvm-thin"],
            vec!["--bad"],
            vec!["--dir", "--no-start"],
            vec!["--pool=x", "--pool=y"],
        ] {
            assert!(parse(&args).is_err());
        }
        let bad = parse(&["--api-host", "invalid"]).unwrap();
        assert!(configuration(Path::new("/opt/vnode"), &bad).is_err());
    }
}
