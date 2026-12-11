use std::{
    collections::BTreeMap,
    env,
    fs::{File, OpenOptions},
    path::Path,
};

use vertex_blueprint::{Limits, Package, Value};

const USAGE: &str = "Usage: vbp pack DIRECTORY PACKAGE.vbp | inspect PACKAGE.vbp | extract PACKAGE.vbp DIRECTORY | resolve PACKAGE.vbp [NAME=VALUE ...]";

fn main() {
    if let Err(error) = run() {
        eprintln!("vbp: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let limits = Limits::default();
    match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => println!("{USAGE}"),
        [verb, directory, output] if verb == "pack" => {
            let package = Package::from_directory(Path::new(directory), limits)?;
            let target = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(output)?;
            package.write(target)?;
        }
        [verb, archive] if verb == "inspect" => {
            let package = Package::read(File::open(archive)?, limits)?;
            println!("{}", package.manifest().to_toml()?);
            for (file, bytes) in package.entries() {
                println!("{file} ({bytes} bytes)");
            }
        }
        [verb, archive, directory] if verb == "extract" => {
            Package::read(File::open(archive)?, limits)?.extract(Path::new(directory))?;
        }
        [verb, archive, supplied @ ..] if verb == "resolve" => {
            let package = Package::read(File::open(archive)?, limits)?;
            let mut variables = BTreeMap::new();
            for entry in supplied {
                let (name, value) = entry
                    .split_once('=')
                    .ok_or("Pass variables as NAME=VALUE")?;
                let definition = package
                    .manifest()
                    .variables
                    .get(name)
                    .ok_or_else(|| format!("Unknown variable {name:?}"))?;
                if variables
                    .insert(name.to_owned(), Value::from_input(definition.kind, value)?)
                    .is_some()
                {
                    return Err(format!("Duplicate variable {name:?}").into());
                }
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&package.resolve(&variables)?)?
            );
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
