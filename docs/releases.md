# Publishing vNode

Push a tag in the form `vMAJOR.MINOR.PATCH` from the commit to release. For example, for the first release:

```sh
git tag v0.1.0
git push origin v0.1.0
```

The [workflow](../.github/workflows/build.yml) builds native amd64 and arm64 archives on Ubuntu 24.04. Each contains `vnode` and `vnode-agent`. After both architectures build on a push to main, the workflow refreshes a single public `nightly` prerelease in the source repository. The tag follows the published commit. It includes both archives, SHA256SUMS and a nightly installer. Use `bash install.sh --nightly` from a checkout to try it. Pull requests and manual builds only produce temporary Actions artifacts.

A version tag publishes a stable release. The optional distribution repository settings below apply to stable releases. The publish job marks the tagged version latest, so only tag versions you intend to distribute as stable.

## Release access

By default GitHub stores assets in the source repository. The public bootstrap tries anonymous access first. If GitHub returns 403 or 404 it uses the caller's GitHub CLI credentials. The caller must be able to read the release repository. A missing first release can also produce a 404. The bootstrap never contains a GitHub token. The checksum catches corrupted or mismatched files and relies on the same trusted release publisher as the archive.

For public downloads while keeping the source private:

1. Create a separate public repository with an initial README and no private source. Set the Actions variable `VNODE_RELEASE_REPO` on the source repository to its `owner/name`.
2. Set the Actions secret `VNODE_RELEASE_TOKEN` to a fine-grained token scoped to the distribution repository with Contents read/write permission. Keep the token out of the installer and the public repository.
3. Publish a new tag. GitHub CLI creates the corresponding tag on the distribution repository's default branch. GitHub's automatic source archives will then contain the distribution repository's contents.
4. Update the public bootstrap's `repo` value to the distribution repository and redeploy it. Leave `version` empty to follow the latest release.

If releases stay in the original repository, changing its visibility to public also exposes its source and Git history.

## Public bootstrap

Caddy serves a static copy of [install.sh](../install.sh) at `https://vnode.vertexapp.net/installer`. Only the installer is hosted there. New releases do not need a Caddy change. When editing the bootstrap itself, review and lint it, then replace the deployed file atomically on the Caddy host.

```sh
bash -n install.sh
shellcheck install.sh
sudo install -o root -g root -m 0644 install.sh /srv/vnode-installer/install.sh.new
sudo mv /srv/vnode-installer/install.sh.new /srv/vnode-installer/install.sh
curl -fsSL https://vnode.vertexapp.net/installer | cmp - install.sh
```

The script uses sudo only for system changes. A fresh Incus setup can initialize default storage and networking with user confirmation. Ubuntu VM hosts may also need `qemu-system`. The interactive vNode installer preserves an existing protected configuration and asks before replacing binaries. On a stopped service it checks the installed configuration with `vnode doctor` before enabling startup. An already running service performs its own startup checks on restart.
