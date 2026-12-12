use std::{error::Error, ffi::OsString};

use vnode_core::env::Env;

mod install;

type CommandError = Box<dyn Error + Send + Sync>;

/// Returns false when no command was supplied and the API should start.
pub async fn dispatch(args: impl IntoIterator<Item = OsString>) -> Result<bool, CommandError> {
    let mut args = args.into_iter();
    let Some(command) = args.next() else {
        return Ok(false);
    };
    if command == "install" {
        install::run(args)?;
        return Ok(true);
    }
    if let Some(extra) = args.next() {
        return Err(format!("Unexpected argument {extra:?}. Run `vnode help` for usage.").into());
    }

    match command.to_str() {
        Some("help" | "--help" | "-h") => print_help(),
        Some("migrate") => {
            let env = Env::load()?;
            let db = vnode_db::connect(env.db_driver, &env.db_dsn).await?;
            db.migrations.migrate().await?;
            println!("Database migrations complete.");
        }
        Some("doctor") => vnode_core::doctor::check(&Env::load()?).await?,
        _ => {
            return Err(format!("Unknown command {command:?}. Run `vnode help` for usage.").into());
        }
    }
    Ok(true)
}

fn print_help() {
    println!(
        "vNode\n\nUsage: vnode [command]\n\n  (no command)  Run preflight checks and start the API\n  doctor        Check this environment without starting the API\n  migrate       Apply pending database migrations using the current environment\n  install       Set up the systemd service (see vnode install --help)\n  help          Show this help\n\nSet VNODE_DOCTOR=false to skip the automatic startup checks."
    );
}
