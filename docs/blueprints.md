# Vertex Blueprint Packages

A Vertex Blueprint Package is a ZIP archive with a .vbp extension. The panel imports and validates packages, chooses the image and allocations, and resolves variables. It sends vNode the resolved installation and application instructions. vNode has no package catalogue and does not receive ZIP archives.

## Package layout

    Minecraft Paper.vbp
    ├── Blueprint.toml
    ├── Scripts/
    │   └── Install.sh
    ├── Configuration/
    │   └── Server.properties
    └── Resources/
        └── README.md

Only Blueprint.toml is mandatory. Files referenced by the manifest must exist under their exact names. Use PascalCase for package files and directories. Archive paths use forward slashes and are case-sensitive for references. The validator rejects ambiguous casing across the archive.

| Section | Fields |
| --- | --- |
| blueprint | Required format = 1, reverse-DNS identifier, name and version. Optional description, author, icon and readme. Icon and README references are under Resources/. |
| environment | Guest image alias, optional architecture and instance_type (container or virtual-machine). The panel maps these to its Incus image source and platform choices. |
| requirements | Suggested memory_mib, storage_mib and vcpus. The panel applies these through ordinary instance configuration. |
| installation | script under Scripts/, shell (default /bin/sh), timeout in seconds (default 600, range 1–3600), assets (referenced files) and optional environment. |
| application | name, executable, arguments, absolute guest working_directory, environment, stop_command and start_automatically (default false). |
| variables.NAME | name, description, type (string, integer or boolean), default, editable (default true), choices and optional integer min and max. Variables with no default require a value. Noneditable variables require a default. |
| network.ports | Named TCP or UDP port declarations. These describe what an app listens on. The panel selects vNode networks and pools and sends them in the [instance networking request](networking.md). |

The library accepts metadata-only packages. Resolving a package for provisioning requires an installation, an application, or both. An installation script runs only when vNode executes the resolved result inside its guest. Import, validation, inspection and extraction never run it.

Variable placeholders take the form ${NAME} in executable, arguments, working directory, stop command and environment values. They are substituted once. Application arguments are separate process arguments. The installation script remains byte-for-byte unchanged and receives resolved variables through its guest environment. Variable values can include literal shell syntax or newlines. Installation assets are staged under VNODE_ASSET_DIR and the script starts in that directory.

## Package tooling

    cargo run -p vertex-blueprint --bin vbp -- pack 'examples/Minecraft Paper' 'Minecraft Paper.vbp'
    cargo run -p vertex-blueprint --bin vbp -- inspect 'Minecraft Paper.vbp'
    cargo run -p vertex-blueprint --bin vbp -- extract 'Minecraft Paper.vbp' './Extracted Paper'
    cargo run -p vertex-blueprint --bin vbp -- resolve 'Minecraft Paper.vbp' ACCEPT_EULA=true MEMORY_MIB=2048 > provisioning.json

Read the [Minecraft EULA](https://www.minecraft.net/eula) before selecting ACCEPT_EULA=true for the Paper example. Use a new destination for pack and extract. The example ships as both [editable source](../examples/Minecraft%20Paper/Blueprint.toml) and a [ready-to-import archive](../examples/Minecraft%20Paper.vbp). It pins the [Paper build](https://docs.papermc.io/misc/downloads-service/) and verifies its SHA-256 checksum while installing.

Rust callers use Package::read or Package::from_directory with Limits, inspect the Manifest and file list, and pass typed values to Package::resolve. Use Package::new to assemble an archive in memory. The default untrusted archive limits are 32 MiB compressed, 24 MiB unpacked, 8 MiB per file, 64 KiB for the manifest, and 256 archive entries. VBP v1 uses a single ZIP32 archive with stored or deflate compression. The reader rejects unsafe paths, link and special-file entries, duplicates, overlapping entries, and declared or actual size overruns. Extraction creates a new directory under a parent controlled by the caller and writes regular files without restoring modes from the archive. Pack from a source directory controlled by the caller.

## vNode provisioning API

All routes require the vNode bearer token. POST /v1/instances accepts the existing fields plus an optional provisioning object. Attach the object produced by vbp resolve using the usual instance input:

    {
      "name": "Example",
      "type": "container",
      "start": false,
      "source": {
        "type": "image",
        "alias": "debian/13",
        "server": "https://images.linuxcontainers.org",
        "protocol": "simplestreams",
        "mode": "pull",
        "certificate": "",
        "allow_inconsistent": false
      },
      "provisioning": {
        "blueprint": {"identifier": "dev.vertex.example", "version": "1.0.0"},
        "installation": {
          "script": "mkdir -p /srv/example\ncp Configuration/Message.txt /srv/example/Message.txt\n",
          "shell": "/bin/sh",
          "timeout_seconds": 30,
          "environment": {},
          "assets": [{"path": "Configuration/Message.txt", "data_base64": "SGVsbG8K"}]
        },
        "application": {
          "name": "Example",
          "command": "/usr/bin/sleep",
          "args": ["infinity"],
          "working_directory": "/srv/example",
          "start_automatically": true
        }
      }
    }

| Method | Route | Response |
| --- | --- | --- |
| POST | /v1/instances | 202 with id and, when provisioned, provisioning_url. Provisioning starts the guest even if start is false. |
| GET | /v1/instances/{id}/provisioning | Current attempt, blueprint, application_id when registered, state, stage, timestamp, recent output, truncation flag and failure message. 404 when no configuration exists. |
| POST | /v1/instances/{id}/reinstall | 202 with a new attempt and Location pointing to its status URL. An empty body reuses stored instructions. Pass {"provisioning": {...}} to replace them. 409 while an installation is queued or running. |

GET /v1/instances/{id} continues to report ordinary Incus creation status. A ready Incus instance may still be installing. Poll provisioning_url for queued, running, succeeded, failed or interrupted. During running, stage reports when vNode starts the instance, waits for guest exec, stops an existing app, transfers files, runs the script, checks the agent, registers the app and optionally starts it. output retains up to the latest 64 KiB of combined installer stdout and stderr. It updates during the script. Use application_id with the existing application console endpoints after startup.

vNode validates up to 64 assets, 4 MiB per asset and 8 MiB total decoded, a script up to 256 KiB, and a resolved payload up to 12 MiB. The optional application requires the companion vnode-agent artifact and a Linux guest with systemd. Script-only installs require Linux guest exec and common utilities including flock, timeout and base64. Ephemeral instances are rejected. Guest exec, the selected shell and required tools must be available in the guest image.

## Reinstall and failure handling

The node stores only the latest resolved instructions and attempt in its local database. Stored instructions include the script, variables and assets. Progress updates are stored separately from this payload. Removing or updating the original package in the panel has no effect on a provisioned instance. Pin any dependencies downloaded by an installer if repeatability matters.

Reinstall is in place. It starts the existing guest if needed and gracefully stops its previously provisioned app. It does not erase the guest filesystem, take snapshots or delete customer files. The app ID remains stable across attempts. A replacement with no application leaves the previous app registered and stopped. Failed installs can leave partial changes and the app stopped. Use idempotent scripts, especially for files and commands which may already exist. vNode has no destructive rebuild option on this route.

Queued jobs survive a vNode restart. Running jobs are marked interrupted on startup and require an explicit retry. The guest timeout and guest lock bound script execution and prevent another installer from running alongside it. The node cleans up its unique staging directory on normal completion or error. If it loses contact, interrupted staging under /run may last until the guest reboots. Run one vNode daemon per node database.

Installers run as root inside their target guest. Guest root can alter that guest's data, including its world or app files, and can launch background processes. The node preserves the filesystem across retries but cannot enforce the behavior of an arbitrary installer within its guest. Use suitable Incus isolation and review packages before giving them to workers. The API token and Incus credentials stay on the host. Installation variables go over guest exec stdin and are omitted from node logs. A script can print its own secrets, so restrict access to installer output, the database and backups. Stored config and logs are not encrypted by vNode.

## Verification

    cargo test -p vertex-blueprint -p vnode-db
    cargo build --workspace
    python3 -B tests/incus_provisioning.py

The integration test creates a disposable real Incus guest and checks asset transfer, literal variable input, live bounded output, app lifecycle, data persistence through both reinstall modes, authentication, concurrent request rejection, timeouts and interruption recovery.
