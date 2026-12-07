# Bridge image

The login helper emits sanitized JSON lifecycle and state-change events to stdout for the shared host/node log collector. Upstream Bridge output remains suppressed. The helper does not receive OTLP credentials or export traces. [Observability](observability.md)

The Bridge container runs Proton Mail Bridge and the login helper. The dashboard manages account sign-in. Choose the [Compose](deployment-compose.md#quickstart) or [Kubernetes](deployment-kubernetes.md#quickstart) quickstart.

## Package and protocol

The [Dockerfile](../deploy/bridge/Dockerfile) installs Proton’s pinned amd64 Debian package. It verifies the package SHA-256, signing key, verification policy and embedded signature before installation. It also checks the matching gRPC schema checksum and generates Python stubs for the login helper. Failed verification stops the build. [Proton releases](https://github.com/ProtonMail/proton-bridge/releases) · [Package verification](https://proton.me/support/verifying-bridge-package)

The supported target is x86-64 Linux. Compose uses `linux/amd64`, so ARM hosts require emulation.

## Runtime and persistent state

- The wrapper runs as UID/GID `10002:10002`. The `bridge-home` volume contains the Proton session, encrypted cache, configuration, `pass` store and GnuPG key.
- On first start, it creates a passphrase-free local GPG key for unattended restarts. Protect the volume and backups as credentials. Startup rejects missing key material for an existing vault.
- A volume lock enforces exclusive Bridge ownership. The image’s `tini` entrypoint forwards shutdown signals and reaps child processes on both deployment platforms.
- The helper starts the packaged binary in gRPC mode, disables automatic updates and owns its event stream. It publishes the shared IMAP/SMTP credential, STARTTLS ports, sending address and public certificate through `guided-mail`.
- Bridge and MCP communicate over loopback in a shared network namespace. Bridge’s IMAP, SMTP and gRPC interfaces stay private.
- Daemon output is suppressed and exceptions are sanitized. Bridge’s internal diagnostics remain in its private volume.

## Backup, restore and upgrades

Back up the complete deployment while stopped, retaining volume ownership and permissions. Restore `bridge-home` for UID/GID `10002:10002` together with its matching published settings and MCP keys. [Volume inventory](deployment-compose.md#recovery-and-backups)

Renovate proposes Bridge version and package checksum updates. Review the matching schema checksum and any signing-key or policy changes, rebuild, and run the offline checks below. Image publication follows the [release workflow](ci-releases.md#stack-releases).

Use the [manual upgrade command](deployment-compose.md#manual-upgrades) to install a stack release. It recreates Bridge, MCP and the tunnel together because they share a network namespace, retaining the volumes. A rollback may require a compatible backup if Bridge migrated its stored data.

When upgrading MCP alongside Bridge, also follow the [index schema validation and rebuild procedures](search-index.md#schema-and-rebuilds). The MCP search database and its encryption key are separate from Bridge's cache and keychain; restoring one does not restore the other.

## Verification

Run from the repository root.

```sh
docker build --platform linux/amd64 -t proton-bridge:local deploy/bridge
python3 deploy/bridge/check.py
python3 deploy/check.py
```

The Bridge check uses a disposable, offline volume. It covers non-root startup, keychain persistence, certificate export, volume locking, shutdown, missing-key rejection, synthetic login challenges and the signed-out gRPC handshake. Deployment checks cover Compose and Kubernetes topology, documentation links and JSON. Live login and persistence require the cold-restart acceptance test for [Compose](deployment-compose.md#cold-restart-test) or [Kubernetes](deployment-kubernetes.md#cold-restart-test).

[Documentation index](README.md) · [Account dashboard](guided-setup.md)

MCP requires the published SMTP port and sender in the immutable mailbox
snapshot for mail writes. The stack release supplies the matching helper and MCP.
The offline helper tests validate SMTP/sender changes and reject implicit TLS.
Live SMTP submission and unread-state preservation still require a provisioned
test account. [Write acceptance](mail-writes.md#configuration-and-acceptance)
