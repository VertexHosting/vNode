#![cfg(feature = "packages")]

use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
};

use vertex_blueprint::{Error, Limits, Manifest, Package, Value};
use zip::{ZipWriter, write::SimpleFileOptions};

const MANIFEST: &str = r#"
[blueprint]
format = 1
identifier = "dev.vertex.example"
name = "Example"
version = "1.0.0"
"#;

const CONFIG: &str = r#"
[installation]
script = "Scripts/Install.sh"
assets = ["Configuration/Setting.txt"]

[application]
name = "Example"
executable = "/bin/example"
working_directory = "/opt/example"
arguments = ["--memory", "MEMORY_VARIABLE", "TEXT_VARIABLE"]

[variables.MEMORY]
name = "Memory"
type = "integer"
default = 1024
min = 512
max = 4096

[variables.TEXT]
name = "Text"
type = "string"
default = "default"

[variables.LOCKED]
name = "Locked"
type = "boolean"
editable = false
default = true
"#;

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for &(path, contents) in files {
        zip.start_file(path, options).unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn round_trip_and_resolve_without_shell_substitution() {
    let source = format!("{MANIFEST}{CONFIG}")
        .replace("MEMORY_VARIABLE", "${MEMORY}")
        .replace("TEXT_VARIABLE", "${TEXT}");
    let manifest = Manifest::parse(&source).unwrap();
    let script = b"printf '%s\\n' \"$TEXT\"\n";
    let package = Package::new(
        manifest,
        BTreeMap::from([
            ("Scripts/Install.sh".to_owned(), script.to_vec()),
            ("Configuration/Setting.txt".to_owned(), vec![0, 1, 200]),
        ]),
        Limits::default(),
    )
    .unwrap();
    let file = package.write(Cursor::new(Vec::new())).unwrap();
    let package = Package::read(file, Limits::default()).unwrap();
    let text = "$(echo command)\n".to_owned();
    let resolved = package
        .resolve(&BTreeMap::from([
            ("MEMORY".into(), Value::Integer(2048)),
            ("TEXT".into(), Value::String(text.clone())),
        ]))
        .unwrap();
    assert_eq!(
        resolved.application.unwrap().args,
        ["--memory", "2048", &text]
    );
    let installation = resolved.installation.unwrap();
    assert_eq!(installation.script.as_bytes(), script);
    assert_eq!(installation.environment["TEXT"], text);
    assert_eq!(installation.decode_assets().unwrap()[0].1, [0, 1, 200]);
    assert!(
        package
            .resolve(&BTreeMap::from([("MEMORY".into(), Value::Integer(20))]))
            .is_err()
    );
    assert!(
        package
            .resolve(&BTreeMap::from([("LOCKED".into(), Value::Boolean(false))]))
            .is_err()
    );
    assert!(
        package
            .resolve(&BTreeMap::from([("UNKNOWN".into(), Value::Boolean(false))]))
            .is_err()
    );
    let parent = tempfile::tempdir().unwrap();
    let destination = parent.path().join("Extracted");
    package.extract(&destination).unwrap();
    assert_eq!(
        std::fs::read(destination.join("Scripts/Install.sh")).unwrap(),
        script
    );
    assert!(package.extract(&destination).is_err());
}

#[test]
fn rejects_unsafe_and_conflicting_archive_paths() {
    for paths in [
        vec!["../Escape"],
        vec!["/Absolute"],
        vec!["C:\\Windows"],
        vec!["Resources/CON.txt"],
        vec!["Resources/Icon.png", "resources/icon.png"],
        vec!["Resources", "Resources/Icon.png"],
    ] {
        let mut files = vec![("Blueprint.toml", MANIFEST.as_bytes())];
        files.extend(paths.into_iter().map(|path| (path, &b"x"[..])));
        assert!(Package::read(Cursor::new(zip(&files)), Limits::default()).is_err());
    }

    let mut duplicate = zip(&[
        ("Blueprint.toml", MANIFEST.as_bytes()),
        ("FileA", b"a"),
        ("FileB", b"b"),
    ]);
    for index in 0..duplicate.len() - 4 {
        if &duplicate[index..index + 5] == b"FileB" {
            duplicate[index + 4] = b'A';
        }
    }
    assert!(Package::read(Cursor::new(duplicate), Limits::default()).is_err());

    let mut link = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    link.start_file("Blueprint.toml", options).unwrap();
    link.write_all(MANIFEST.as_bytes()).unwrap();
    link.add_symlink("Resources/Link", "../Blueprint.toml", options)
        .unwrap();
    assert!(Package::read(link.finish().unwrap(), Limits::default()).is_err());
}

#[test]
fn enforces_limits_versions_and_references() {
    let limits = Limits {
        file_bytes: 4096,
        total_bytes: 4096,
        ..Limits::default()
    };
    let oversized = vec![0; 65536];
    let entries = [
        ("Blueprint.toml", MANIFEST.as_bytes()),
        ("Blob", oversized.as_slice()),
    ];
    assert!(Package::read(Cursor::new(zip(&entries)), limits).is_err());

    let limits = Limits {
        total_bytes: 300,
        ..Limits::default()
    };
    let data = [0; 128];
    let entries = [
        ("Blueprint.toml", MANIFEST.as_bytes()),
        ("One", &data[..]),
        ("Two", &data[..]),
    ];
    assert!(Package::read(Cursor::new(zip(&entries)), limits).is_err());

    let limits = Limits {
        manifest_bytes: 20,
        ..Limits::default()
    };
    let bytes = zip(&[("Blueprint.toml", MANIFEST.as_bytes())]);
    assert!(Package::read(Cursor::new(bytes.clone()), limits).is_err());
    assert!(Package::read(Cursor::new(bytes), Limits::default()).is_ok());

    let future = MANIFEST.replace("format = 1", "format = 2");
    assert!(matches!(Manifest::parse(&future), Err(Error::Version(2))));
    let missing = format!("{MANIFEST}\n[installation]\nscript = 'Scripts/Missing.sh'\n");
    let bytes = zip(&[("Blueprint.toml", missing.as_bytes())]);
    assert!(Package::read(Cursor::new(bytes), Limits::default()).is_err());
}
