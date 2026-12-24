# Vertex Blueprint Packages

A Vertex Blueprint Package is a ZIP archive with a .vbp extension. The panel imports and validates packages, chooses the image and allocations, and resolves variables. It sends vNode the resolved installation and application instructions. vNode has no package catalogue and does not receive ZIP archives.

## Package tooling

The [blueprint repository](https://github.com/VertexHosting/blueprint) owns the [VBP specification](https://github.com/VertexHosting/blueprint/blob/main/docs/specification.md), CLI, package tests and examples. Run from the vNode repository root with the blueprint checkout present.

    cargo run --locked --manifest-path blueprint/Cargo.toml --bin vbp -- inspect 'blueprint/examples/Minecraft Paper.vbp'
    cargo run --locked --manifest-path blueprint/Cargo.toml --bin vbp -- resolve 'blueprint/examples/Minecraft Paper.vbp' MEMORY_MIB=2048 > provisioning.json

Read the [Minecraft EULA](https://www.minecraft.net/eula) before explicitly adding ACCEPT_EULA=true. The example defaults to false. The CLI resolves variables without executing installation scripts. Only send packages you trust to the provisioning endpoint.

## Guest accounts

Set `user` and optionally `group` on each application. The example creates the minecraft account during installation and runs Java as minecraft. Only the application drops privileges. Installation scripts remain trusted guest-root code. The resolver preserves the account names in JSON.

Rebuild Studio and the vNode and agent binaries together. Earlier development builds share these version numbers but cannot interpret the new fields. Update existing guest agents via `POST /v1/instances/{id}/agent/update` and resolve the new package again. Reusing an old JSON payload retains its old identity.

## Multiple applications

A package can supply one shared installer and up to 32 managed applications. Resolve a package with `[[applications]]` to get an `applications` array. Each entry has a stable `key`, an optional `depends_on` list and its own process configuration. The single `application` object remains supported by itself.

vNode saves the configurations together after setup. It requests automatic starts in dependency order. A successful start request means the process is starting or running. A database client still needs to wait for its database to accept connections. Manual starts, guest reboots and individual restarts do not replay this order.

Use `GET /v1/instances/{id}/applications` for the full list and consoles. The provisioning response's `application_id` only identifies the reserved `main` app when present. Its ID equals the instance ID. For other keys use `vertex_blueprint::application_id(instance_id, key)`. This mapping is scoped to the instance and independent of the blueprint name, version and display names.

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
          "script": "id example >/dev/null 2>&1 || useradd --system --user-group example\ninstall -d -o example -g example /srv/example\ncp Configuration/Message.txt /srv/example/Message.txt\n",
          "shell": "/bin/sh",
          "timeout_seconds": 30,
          "environment": {},
          "assets": [{"path": "Configuration/Message.txt", "data_base64": "SGVsbG8K"}]
        },
        "application": {
          "name": "Example",
          "user": "example",
          "group": "example",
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

Reinstall is in place. It starts the existing guest if needed and stops matching applications in reverse launch order. Apps missing from a replacement package stay registered and untouched, except that an installer-only replacement still stops the reserved main app. It does not erase the guest filesystem, take snapshots or delete customer files. Keep keys stable to update the same applications on retries. A failed installer can leave partial file changes and stopped apps. A startup failure stops the sequence and leaves previously started apps running. Use idempotent scripts, especially for files and commands which may already exist. vNode has no destructive rebuild option on this route.

Queued jobs survive a vNode restart. Running jobs are marked interrupted on startup and require an explicit retry. The guest timeout and guest lock bound script execution and prevent another installer from running alongside it. The node cleans up its unique staging directory on normal completion or error. If it loses contact, interrupted staging under /run may last until the guest reboots. Run one vNode daemon per node database.

Installers run as root inside their target guest. Guest root can alter that guest's data, including its world or app files, and can launch background processes. The node preserves the filesystem across retries but cannot enforce the behavior of an arbitrary installer within its guest. Use suitable Incus isolation and review packages before giving them to workers. The API token and Incus credentials stay on the host. Installation variables go over guest exec stdin and are omitted from node logs. A script can print its own secrets, so restrict access to installer output, the database and backups. Stored config and logs are not encrypted by vNode.

## Verification

    cargo test --locked --manifest-path blueprint/Cargo.toml
    cargo test -p vnode-db
    cargo build --workspace
    python3 -B tests/incus_provisioning.py

The integration test creates a disposable real Incus guest and checks asset transfer, literal variable input, live bounded output, app lifecycle, data persistence through both reinstall modes, authentication, concurrent request rejection, timeouts and interruption recovery.
