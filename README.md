# vNode

[Join the Vertex Discord](https://discord.gg/F3jstWeYyK)

> **Source available for inspection only.** Under the [license](LICENSE),
> you need the licensor's prior written permission to build, run, modify or
> redistribute this project. Commercial use requires a separate written agreement.

vNode is a Rust service that lets a hosting panel manage Incus containers and virtual machines on a single Linux host. The panel chooses where to run a workload and who can access it. vNode handles provisioning, networking, files and live consoles on that host.

[API reference](docs/api.md) · [Blueprints](docs/blueprints.md) · [Networking](docs/networking.md) · [Consoles](docs/consoles.md) · [Files](docs/files.md) · [Monitoring](docs/stats.md)

## Install

```bash
curl -fsSL https://vnode.vertexapp.net/installer | bash
```

Run in an interactive terminal on a Linux systemd host (amd64 or arm64). The installer downloads the latest stable release, verifies its SHA-256 checksum and asks before installing Incus or changing the vNode service. It prints the installed paths and service commands when done.

For the [rolling nightly](https://github.com/VertexHosting/vNode/releases/tag/nightly), use the installer attached to that prerelease. It downloads the latest successful main build without a GitHub login. The stable installer remains the default.

```bash
curl -fsSL https://github.com/VertexHosting/vNode/releases/download/nightly/install.sh | bash
```

**Private releases** require [GitHub CLI](https://cli.github.com/) access to the release repository. Run `gh auth login` as your normal user first. The same command works without a GitHub login once releases are public.

Builds target Ubuntu 24.04 and compatible glibc systems. If Incus is missing, the installer offers the version available from your configured APT repositories. On other distributions [install Incus](https://linuxcontainers.org/incus/docs/main/installing/) first. Existing Incus installations are left alone.

## Run locally

The private [Vertex Blueprint](https://github.com/VertexHosting/blueprint) library is pinned as a Git submodule. Clone with `--recurse-submodules`, or run this after pulling changes in an existing checkout.

```sh
git submodule update --init --recursive
```

To upgrade, fetch the tags in `blueprint`, check out the desired tag there, then commit the updated gitlink and any lockfile changes in this repository. GitHub Actions uses `BLUEPRINT_READ_TOKEN`, a fine-grained token with Contents read access to VertexHosting/blueprint only.

Use a Linux host with a current stable Rust toolchain, a running Incus daemon and trusted access to its Unix socket. The following commands build vNode and the guest agent used for managed applications.

```sh
cargo build --locked
./target/debug/vnode doctor
./target/debug/vnode
```

`doctor` checks the API address, token configuration, database, Incus connection and storage pool without starting the server. vNode repeats these checks at startup and applies pending database migrations automatically.

Both `vnode doctor` and normal startup run a [guest connectivity check](docs/networking.md#startup-connectivity-check) on the default vNode bridge. It starts and removes a temporary Debian container and may download an image. Connectivity warnings leave the API available. Set `VNODE_DOCTOR=false` to skip automatic startup checks.

With the defaults, you can check the server from another terminal.

```sh
curl -fsS http://127.0.0.1:22014/
```

The health check is public. All `/v1` requests and WebSocket upgrades require `Authorization: Bearer <API_TOKEN>`. Keep the token on the panel backend. It grants administrative access to the node. Use TLS or an encrypted private network for remote connections.

## Configuration

Set environment variables directly or use a local `.env` file. Omit `API_TOKEN` to generate one on first startup. vNode saves it in `.env` in the working directory. An explicitly empty token fails validation.

| Variable | Default |
| --- | --- |
| `API_HOST` | `127.0.0.1:22014` |
| `INCUS_SOCKET_PATH` | `/var/lib/incus/unix.socket` |
| `INCUS_STORAGE_POOL` | `default` |
| `VNODE_DEFAULT_BRIDGE` | `vnodebr0` ([automatic networking](docs/networking.md#automatic-networking)) |
| `VNODE_NETWORK_TAKE_OWNERSHIP` | `false` (opt in to permanent management of the selected external bridge) |
| `VNODE_PORT_LISTEN_ADDRESS` | IPv4 route source address |
| `DB_DSN` | `db/vnode.db` |
| `VNODE_BACKUPS_DIR` | `/var/lib/vnode/backups` ([backup slots and S3 setup](docs/backups.md)) |
| `VNODE_BACKUPS_MAX_BYTES` | `10737418240` (10 GiB per job and maximum configurable slot size) |
| `VNODE_STATS_INTERVAL_SECONDS` | `5` |

If your Incus pool has a different name, set `INCUS_STORAGE_POOL` before running `doctor`. To create a new directory pool, also set `INCUS_STORAGE_SOURCE` to a dedicated absolute path.

For a systemd installation, run `cargo build --release --locked` and launch `./target/release/vnode install` as root. The interactive installer guides you through configuration and service setup.

### Unattended installation

Run the binary as root. Plain `vnode install` opens the guided installer. Any install option skips all prompts and uses defaults for omitted settings.

```bash
sudo ./vnode install --non-interactive
# Or specify just the settings you want to change
sudo ./vnode install --dir /opt/vnode --api-host 127.0.0.1:22014 --pool default --no-start
```

Use `vnode install --help` for storage and database options. Existing configurations are preserved. Use `--replace` to update binaries. By default the service is enabled and started or restarted. `--no-start` leaves its state unchanged.

The matching Bash installer forwards options, for example `bash install.sh --non-interactive`. For unattended setup, have Incus ready and run as root or with passwordless sudo.

## Connect a panel

1. [Create an instance](docs/api.md#instance-lifecycle) and save the returned ID. Follow the `Location` header until creation finishes.
2. If you supplied [blueprint instructions](docs/blueprints.md), poll `provisioning_url` separately. The guest can be ready before its application finishes installing.
3. Use [bulk statistics](docs/stats.md) for the instance list and [WebSocket consoles](docs/consoles.md) for interactive sessions.

## Development

```sh
cargo check --workspace
cargo clippy --workspace --all-targets
cargo test --workspace
cargo test --manifest-path crates/vnode-core/file-worker/Cargo.toml
```

The [Python integration tests](tests/) create real Incus resources. Run them on a test host with the required images and KVM support for VM scenarios.


## Publishing releases

[GitHub Actions](.github/workflows/build.yml) builds both Linux architectures for pull requests, pushes to main and manual runs. Push a stable tag like `v0.1.0` to publish a GitHub release containing both binaries per architecture, checksums and a version-specific installer. See the [release guide](docs/releases.md) for private and public distribution.
