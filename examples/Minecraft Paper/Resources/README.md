# Minecraft Paper

This blueprint installs the pinned Paper 1.21.11 build 132 in an Ubuntu 24.04 guest. The guest needs outbound HTTPS for the download and package access if Java 21 is missing. To use a different Paper build, replace both the download URL and its published SHA-256 checksum.

Read the [Minecraft EULA](https://www.minecraft.net/eula) before resolving with ACCEPT_EULA=true. The installer preserves an existing world, plugins and server properties. Back up the world before replacing the Paper build.

Allocate enough memory for the Java heap plus the JVM and the guest OS. The port declaration describes a TCP listener on 25565. Configure network access separately if you want players to connect.
