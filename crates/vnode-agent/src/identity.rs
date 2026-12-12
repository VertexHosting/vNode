use super::{AgentError, ApplicationConfig};
use tokio::process::Command;

pub(super) struct Identity {
    uid: u32,
    gid: u32,
    home: String,
    user: String,
}

fn lookup(database: &str, key: &str) -> Result<Vec<String>, AgentError> {
    let output = std::process::Command::new("/usr/bin/getent")
        .args([database, key])
        .output()?;
    if !output.status.success() {
        return Err(format!("Guest account lookup failed for {database} {key}").into());
    }
    let entry = String::from_utf8(output.stdout)?;
    let fields: Vec<_> = entry.trim_end().split(':').map(String::from).collect();
    if entry.lines().count() != 1 || fields.len() < 4 {
        return Err("Invalid guest account record".into());
    }
    Ok(fields)
}

pub(super) fn resolve(config: &ApplicationConfig) -> Result<Option<Identity>, AgentError> {
    let Some(user) = config.user.as_deref() else {
        return Ok(None);
    };
    let passwd = lookup("passwd", user)?;
    let uid = passwd[2].parse::<u32>()?;
    let group = lookup("group", config.group.as_deref().unwrap_or(&passwd[3]))?;
    let gid = group[2].parse::<u32>()?;
    if matches!(uid, 0 | u32::MAX) || matches!(gid, 0 | u32::MAX) {
        return Err("Refusing root or invalid application UID/GID".into());
    }
    let home = passwd.get(5).ok_or("Missing account home")?.clone();
    Ok(Some(Identity {
        uid,
        gid,
        home,
        user: user.to_owned(),
    }))
}

impl Identity {
    pub(super) fn apply(self, command: &mut Command) -> Result<(), AgentError> {
        // This runner owns one application. Set on the spawning thread so the child
        // inherits the restriction even if guest systemd ignores sandbox options.
        // SAFETY: PR_SET_NO_NEW_PRIVS takes a flag and three zero arguments, no pointers.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // Command::uid also drops inherited supplementary groups before exec.
        command
            .gid(self.gid)
            .uid(self.uid)
            .env("HOME", self.home)
            .env("USER", &self.user)
            .env("LOGNAME", self.user);
        Ok(())
    }
}
