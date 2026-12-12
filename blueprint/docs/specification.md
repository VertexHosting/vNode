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
