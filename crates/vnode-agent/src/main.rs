mod identity;
use std::{
    env,
    error::Error,
    fs::{self, Permissions},
    io::{self, Read, Write},
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    process::Command,
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, timeout},
};
use vnode_agent::{
    ApplicationConfig, ConsoleOutput, MAX_CONFIG, MAX_INPUT, PROTOCOL_VERSION, Request, Status,
    StopSignal, Stream, VERSION, VersionInfo, valid_id,
};

type AgentError = Box<dyn Error + Send + Sync>;
const AGENT: &str = "/usr/local/lib/vnode-agent/vnode-agent";
const APPS: &str = "/var/lib/vnode-agent/apps";
const RUNTIME: &str = "/run/vnode-agent";
const UNITS: &str = "/etc/systemd/system";

#[tokio::main(flavor = "current_thread")]
async fn main() {
    match dispatch().await {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

async fn dispatch() -> Result<i32, AgentError> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [verb] if verb == "version" => println!(
            "{}",
            serde_json::to_string(&VersionInfo {
                version: VERSION.into(),
                supports_run_as: true,
                protocol: PROTOCOL_VERSION
            })?
        ),
        [verb] if verb == "boot" => boot()?,
        [verb] if verb == "rpc" => {
            let mut input = Vec::new();
            io::stdin()
                .take((MAX_CONFIG + MAX_INPUT + 1024) as u64)
                .read_to_end(&mut input)?;
            println!(
                "{}",
                serde_json::to_string(&rpc(serde_json::from_slice(&input)?).await?)?
            );
        }
        [verb, id] if verb == "run" && valid_id(id) => return run_application(id).await,
        [verb, id] if verb == "graceful" && valid_id(id) => graceful(id).await?,
        _ => return Err("Invalid vnode-agent command".into()),
    }
    Ok(0)
}

fn unit(id: &str) -> String {
    format!("vnode-app-{id}.service")
}
fn config_path(id: &str) -> PathBuf {
    Path::new(APPS).join(format!("{id}.json"))
}
fn exit_path(id: &str) -> PathBuf {
    Path::new(APPS).join(format!("{id}.exit"))
}
fn socket_path(id: &str) -> PathBuf {
    Path::new(RUNTIME).join(format!("{id}.sock"))
}

fn private_dir(path: &str) -> io::Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, Permissions::from_mode(0o700))
}

fn boot() -> Result<(), AgentError> {
    private_dir(APPS)?;
    private_dir(RUNTIME)?;
    // The configuration is the durable source for regenerating service definitions during repair.
    for entry in fs::read_dir(APPS)? {
        let path = entry?.path();
        if let Some(id) = path
            .file_stem()
            .and_then(|name| name.to_str())
            .filter(|id| valid_id(id))
            && path.extension().is_some_and(|ext| ext == "json")
            && let Err(error) = load_config(id).and_then(|config| write_unit(id, &config))
        {
            eprintln!("Could not restore application unit {id}: {error}");
        }
    }
    Ok(())
}

fn load_config(id: &str) -> Result<ApplicationConfig, AgentError> {
    let config: ApplicationConfig = serde_json::from_slice(&fs::read(config_path(id))?)?;
    config.validate()?;
    Ok(config)
}

fn atomic_write(path: &Path, contents: &[u8], mode: u32) -> Result<(), AgentError> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing file parent")?)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn write_unit(id: &str, config: &ApplicationConfig) -> Result<(), AgentError> {
    let signal = match config.shutdown.signal {
        StopSignal::Term => "SIGTERM",
        StopSignal::Int => "SIGINT",
    };
    let stop = if config.shutdown.stdin.is_some() {
        format!("ExecStop={AGENT} graceful {id}\n")
    } else {
        String::new()
    };
    let contents = format!(
        "[Unit]\nDescription=vNode managed application {id}\nAfter=vnode-agent.service\n\n[Service]\nType=exec\nExecStart={AGENT} run {id}\n{stop}KillMode=mixed\nKillSignal={signal}\nTimeoutStopSec={}s\nStandardOutput=journal\nStandardError=journal\nSyslogIdentifier=vnode-app-{id}\n",
        config.shutdown.timeout_seconds
    );
    atomic_write(&Path::new(UNITS).join(unit(id)), contents.as_bytes(), 0o644)
}

async fn systemctl(args: &[&str]) -> Result<String, AgentError> {
    let output = Command::new("systemctl")
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        return Err(format!(
            "systemctl {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

async fn status(id: &str) -> Result<Status, AgentError> {
    if !Path::new(UNITS).join(unit(id)).try_exists()? {
        return Ok(Status {
            state: "stopped".into(),
            exit_code: None,
        });
    }
    let values = systemctl(&[
        "show",
        "-p",
        "ActiveState",
        "-p",
        "ExecMainCode",
        "-p",
        "ExecMainStatus",
        &unit(id),
    ])
    .await?;
    let value = |field: &str| {
        values
            .lines()
            .find_map(|line| line.strip_prefix(field))
            .unwrap_or_default()
    };
    let state = match value("ActiveState=") {
        "active" | "reloading" => "running",
        "activating" => "starting",
        "deactivating" => "stopping",
        "failed" => "failed",
        "inactive" => "stopped",
        _ => "unknown",
    };
    let exit_code = if matches!(state, "stopped" | "failed") {
        let result = value("ExecMainStatus=").parse::<i32>().ok();
        match value("ExecMainCode=") {
            "1" => result,
            "2" | "3" => result.map(|signal| 128 + signal),
            _ => None,
        }
        .or_else(|| fs::read_to_string(exit_path(id)).ok()?.parse().ok())
    } else {
        None
    };
    Ok(Status {
        state: state.into(),
        exit_code,
    })
}

async fn rpc(request: Request) -> Result<Status, AgentError> {
    let id = match &request {
        Request::Status { id }
        | Request::Start { id, .. }
        | Request::Stop { id }
        | Request::Restart { id, .. }
        | Request::Kill { id }
        | Request::Input { id, .. }
        | Request::Remove { id } => id,
    };
    if !valid_id(id) {
        return Err("Invalid application ID".into());
    }
    let service = unit(id);
    match &request {
        Request::Status { .. } => {}
        Request::Start { config, .. } | Request::Restart { config, .. } => {
            config.validate()?;
            // Fail before interrupting an existing process on restart.
            identity::resolve(config)?;
            let current = status(id).await?;
            if matches!(request, Request::Start { .. }) && current.state == "running" {
                return Ok(current);
            }
            if matches!(request, Request::Restart { .. })
                && Path::new(UNITS).join(&service).try_exists()?
            {
                systemctl(&["stop", &service]).await?;
            }
            private_dir(APPS)?;
            atomic_write(&config_path(id), &serde_json::to_vec(config)?, 0o600)?;
            write_unit(id, config)?;
            systemctl(&["daemon-reload"]).await?;
            systemctl(&["start", &service]).await?;
        }
        Request::Stop { .. } => {
            if Path::new(UNITS).join(&service).try_exists()? {
                systemctl(&["stop", &service]).await?;
            }
        }
        Request::Kill { .. } => {
            if matches!(
                status(id).await?.state.as_str(),
                "running" | "starting" | "stopping"
            ) {
                systemctl(&["kill", "--signal=SIGKILL", &service]).await?;
                systemctl(&["stop", &service]).await?;
                atomic_write(&exit_path(id), b"137", 0o600)?;
            }
        }
        Request::Input { data, .. } => send_input(id, data.as_bytes()).await?,
        Request::Remove { .. } => {
            if matches!(
                status(id).await?.state.as_str(),
                "running" | "starting" | "stopping"
            ) {
                return Err("Stop the application before removing its configuration".into());
            }
            remove_file(&Path::new(UNITS).join(&service))?;
            remove_file(&config_path(id))?;
            remove_file(&exit_path(id))?;
            systemctl(&["daemon-reload"]).await?;
        }
    }
    status(id).await
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

async fn graceful(id: &str) -> Result<(), AgentError> {
    let config = load_config(id)?;
    let path = socket_path(id);
    if let Some(mut message) = config.shutdown.stdin
        && path.exists()
    {
        if !message.ends_with('\n') {
            message.push('\n');
        }
        if send_input(id, message.as_bytes()).await.is_ok() {
            let deadline =
                Instant::now() + Duration::from_secs(u64::from(config.shutdown.timeout_seconds));
            while path.exists() && Instant::now() < deadline {
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
    Ok(())
}

async fn send_input(id: &str, data: &[u8]) -> Result<(), AgentError> {
    if data.is_empty() || data.len() > MAX_INPUT {
        return Err("Application input must be 1–8192 bytes".into());
    }
    timeout(Duration::from_secs(3), async {
        let mut connection = UnixStream::connect(socket_path(id)).await?;
        connection.write_all(data).await?;
        connection.shutdown().await?;
        if connection.read_u8().await? != 1 {
            return Err("Application did not accept stdin".into());
        }
        Ok(())
    })
    .await?
}

async fn run_application(id: &str) -> Result<i32, AgentError> {
    remove_file(&exit_path(id))?;
    private_dir(RUNTIME)?;
    let path = socket_path(id);
    remove_file(&path)?;
    let listener = UnixListener::bind(&path)?;
    let _socket_cleanup = SocketCleanup(path);
    let config = load_config(id)?;
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut command = Command::new(&config.command);
    command
        .args(&config.args)
        .current_dir(&config.working_directory)
        .envs(&config.environment);
    if let Some(identity) = identity::resolve(&config)? {
        identity.apply(&mut command)?;
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pid = child.id().ok_or("Application process has no PID")? as libc::pid_t;
    let stdout = tokio::spawn(pump(
        child.stdout.take().expect("piped stdout"),
        Stream::Stdout,
    ));
    let stderr = tokio::spawn(pump(
        child.stderr.take().expect("piped stderr"),
        Stream::Stderr,
    ));
    let mut stdin = child.stdin.take().expect("piped stdin");
    let result = loop {
        tokio::select! {
            status = child.wait() => break status?,
            _ = term.recv() => forward_signal(pid, libc::SIGTERM),
            _ = interrupt.recv() => forward_signal(pid, libc::SIGINT),
            input = listener.accept() => {
                let (mut client, _) = input?;
                let accepted = timeout(Duration::from_secs(2), async {
                    let mut data = Vec::new();
                    (&mut client).take((MAX_INPUT + 1) as u64).read_to_end(&mut data).await?;
                    if data.is_empty() || data.len() > MAX_INPUT { return Ok::<_, io::Error>(false); }
                    stdin.write_all(&data).await?;
                    Ok(true)
                }).await;
                let _ = timeout(Duration::from_millis(100), client.write_u8(u8::from(matches!(accepted, Ok(Ok(true)))))).await;
            }
        }
    };
    for mut task in [stdout, stderr] {
        if timeout(Duration::from_secs(1), &mut task).await.is_err() {
            task.abort();
        }
    }
    let code = result
        .code()
        .or_else(|| result.signal().map(|signal| 128 + signal))
        .unwrap_or(1);
    atomic_write(&exit_path(id), code.to_string().as_bytes(), 0o600)?;
    Ok(code)
}

struct SocketCleanup(PathBuf);
impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn forward_signal(pid: libc::pid_t, signal: libc::c_int) {
    // SAFETY: pid is the live child spawned by this guest-side runner.
    unsafe {
        libc::kill(pid, signal);
    }
}

async fn pump(mut reader: impl AsyncRead + Unpin, stream: Stream) {
    let mut buffer = [0; 4096];
    while let Ok(size) = reader.read(&mut buffer).await {
        if size == 0 {
            break;
        }
        let entry = ConsoleOutput {
            stream,
            data: String::from_utf8_lossy(&buffer[..size]).into_owned(),
        };
        if let Ok(line) = serde_json::to_string(&entry) {
            println!("{line}");
        }
    }
}
