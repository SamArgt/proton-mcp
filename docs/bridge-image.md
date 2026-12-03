# Bridge image

The repository builds `proton-bridge:local` using [deploy/bridge/Dockerfile](../deploy/bridge/Dockerfile). It wraps the official Proton Mail Bridge amd64 package at the release and SHA-256 pinned in that Dockerfile. The build checks SHA-256 pins for the package, public signing key and verification policy, then verifies the package's embedded signature with `debsig-verify` before installing it. A failed download, checksum or signature stops the build. [Proton's releases](https://github.com/ProtonMail/proton-bridge/releases) · [Package verification](https://proton.me/support/verifying-bridge-package)

Follow the [deployment quickstart](deployment.md#quickstart) to build the full stack and sign in. No published image or third-party wrapper is needed. The supported deployment target is x86-64 Linux. The Compose service explicitly uses `linux/amd64`; ARM machines require Docker's amd64 emulation, and native ARM Bridge binaries are not packaged here.

## Runtime and persistent state

The wrapper runs as UID/GID `10002:10002`. Docker initializes the named `bridge-home` volume from the owned `/home/bridge` directory. That volume holds the Bridge session, encrypted cache, configuration, `pass` password store, GnuPG private key and exported TLS files. Only Bridge mounts it; the MCP server receives a separate copy of the public certificate and its Bridge credential.

On a new volume, the wrapper generates a local GPG encryption key and initializes `pass`. **The GPG key has no passphrase**, allowing Bridge to recover its session after a cold container restart without an interactive unlock. Protect the volume and its backups as credentials: anyone who can read the entire volume can also use its key to decrypt the stored secrets. This setup relies on host and volume access controls, not on a separately entered unlock secret.

Startup checks that the private key is available and can decrypt. It refuses to replace a missing identity for an existing Bridge vault or password store. A volume lock prevents concurrent daemon and login sessions. `init: true` in Compose reaps background keychain processes and forwards shutdown signals.

Bridge's IMAP and SMTP listeners are not published. The MCP server uses IMAP through the shared network namespace and exposes only its four read-only tools. The wrapper starts the packaged `bridge` binary directly, avoiding the launcher that selects downloaded updates. Disable Bridge auto-updates during initial CLI setup; upgrade the pinned image instead.

## Wrapper commands

Run these from `deploy/`, after selecting an auth mode in `.env` and building the images:

| Command | Purpose |
|---|---|
| `docker compose -f compose.yaml run --rm --no-deps bridge --cli` | Interactive Bridge login/settings. Stop the running stack first if it already uses this volume. |
| `docker compose -f compose.yaml run --rm --no-deps -T bridge --check-keychain` | Initialize/check the persistent keychain without opening a Proton session. Requires exclusive use of the volume. |
| `docker compose -f compose.yaml run --rm --no-deps -T bridge --export-cert` | Emit only the public certificate previously exported by the CLI. Requires exclusive use of the volume. |
| `docker compose -f compose.yaml run --rm --no-deps -T bridge --version` | Display the packaged Bridge version. |

With no arguments, the entrypoint starts Bridge in noninteractive mode. It uses `--log-level panic` and suppresses daemon stdout/stderr to avoid sending identifying Bridge output to Docker logs. Interactive CLI output is visible only during operator setup; `info` includes credentials, so do not record or paste that output into tickets. Bridge owns any internal diagnostic files within its private volume.

For certificate export, run `cert export` in the Bridge CLI and choose `/home/bridge/export`. Bridge writes both `cert.pem` and `key.pem` there; the wrapper's `--export-cert` emits only `cert.pem`. Redirect that output to the MCP certificate file as shown in the quickstart. Regenerating Bridge's certificate requires repeating this export and restarting the MCP server.

## Backup, restore and upgrades

Stop the selected Compose stack before backing up its named Bridge volume. Back up the **whole volume**, including hidden `.gnupg`, `.password-store` and `.config` directories, retaining ownership and permissions. Also back up the separate MCP configuration, credential, certificate and reference key. Restore the Bridge volume with ownership accessible to `10002:10002`. Never use `docker compose down -v` to perform an upgrade; it deletes the persisted Bridge state.

Renovate proposes Bridge release and package SHA-256 updates together in the Dockerfile; the download URL and offline version check use that pin. Review the release, rebuild and run the offline checks below. Signing-key and policy hashes remain independent trust pins: verify any changes against Proton's published material before updating them. If Proton changes the asset naming or Debian package revision, update the URL and review the new hash manually. Keep signature verification enabled. Check upstream CLI/package changes before changing the wrapper, then perform the live cold-restart acceptance test with a provisioned test account. The installed package includes Proton's licensing material. After relevant changes merge to `main`, the [image release workflow](ci-releases.md#independent-image-releases) builds, verifies and publishes the wrapper to GHCR with an independent image version and a digest in its GitHub release notes.

After rebuilding, stop and recreate the selected stack while keeping the volume. Recreate the MCP server and tunnel client together with Bridge: they share its network namespace. A rollback of the image may also require restoring a compatible volume backup if Bridge migrated its stored data.

## Verification

```sh
# From the repository root:
docker build --platform linux/amd64 -t proton-bridge:local deploy/bridge
python3 deploy/bridge/check.py
python3 deploy/check.py
```

The first check uses a disposable volume and disables container networking. It checks version, non-root execution, keychain encryption/decryption across fresh containers, certificate export, exclusive volume use, daemon startup/shutdown and missing-key rejection. It does not sign in to Proton or inspect real mail. The second check renders all six deployment variants and validates documentation links and JSON.

These checks do **not** establish that a real Proton session survives a cold restart. That requires the [deployment acceptance test](deployment.md#cold-restart-test) with an explicitly provisioned test account, including unread preservation and a call through the intended MCP client.

[Deployment guide](deployment.md) · [Architecture](architecture.md) · [Documentation index](README.md)
