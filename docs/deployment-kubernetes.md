# Kubernetes deployment

Use native Kustomize with one installation directory and an optional tunnel component. Authentication is a TOML setting; there are no separate overlays for each authentication mode. Docker and Python are not required on the operator's machine when installing a release.

## Requirements

- Kubernetes 1.32 or newer and a compatible `kubectl` with Kustomize 5 support.
- A Linux amd64 node. The checked-in node selector is intentional: Bridge is an amd64 image.
- A default StorageClass providing filesystem volumes with POSIX ownership, group permissions and file locking. The non-root initializers use `fsGroup: 10001` with `OnRootMismatch` and create private owned subdirectories. Storage that overrides those permissions is unsupported.
- A paid Proton Mail account and outbound connectivity to Proton; the tunnel additionally needs outbound HTTPS to OpenAI.

One StatefulSet Pod contains Bridge, MCP, dashboard and optionally the tunnel. Keep one replica. Updates interrupt service briefly. No Ingress controller, certificate manager or GitOps controller is required.

## Quickstart

Download the deployment archive and its SHA-256 checksum from a completed [stack release](ci-releases.md#stack-releases). Verify with `sha256sum -c proton-mcp-deploy.tar.gz.sha256` (macOS: `shasum -a 256 -c proton-mcp-deploy.tar.gz.sha256`), then extract with `tar -xzf proton-mcp-deploy.tar.gz`. The bundle already contains matching image digests. Source checkouts instead require the [development image setup](#source-development).

Run from the extracted bundle or repository root:

```sh
cp -R deploy/kubernetes/example deploy/kubernetes/local
kubectl create namespace proton-mcp
kubectl apply -k deploy/kubernetes/local
kubectl -n proton-mcp port-forward --address 127.0.0.1 \
  --pod-running-timeout=180s service/proton-mcp-dashboard 8766:8766
```

If the namespace already exists, omit its creation. `local/` is ignored by Git and excluded from releases. Review the current kubectl context before applying. Keep the port-forward command running and open [the dashboard](http://127.0.0.1:8766). Use this exact address, connect Proton and complete any account challenge. Do not wait for MCP readiness before signing in: MCP deliberately waits for published mailbox settings.

For direct MCP access, run in another terminal:

```sh
kubectl -n proton-mcp port-forward --address 127.0.0.1 service/proton-mcp 8765:8765
```

Connect the client to `http://127.0.0.1:8765/mcp`. Use the dashboard's **Copy token** button for static-token authentication, OAuth for `oauth`, or no credentials for `none`. Call `mail_list_folders` to verify mailbox access. Port-forwarding works in every authentication mode and does not bypass MCP authentication. See [Codex client setup](codex-plugin.md#direct-connection).

## Deployment architecture

One StatefulSet manages one Pod containing Bridge, MCP and the dashboard. The optional Kustomize tunnel component adds a tunnel container and its preparation init container. All containers share the Pod network namespace. The diagram shows both alternative MCP routes; dashed access arrows identify the recommended port-forward targets.

```mermaid
flowchart TB
    Browser["Operator browser"]
    Client["MCP client"]
    Hosted["OpenAI tunnel endpoint"]
    subgraph Cluster["Kubernetes namespace: proton-mcp"]
        DashboardService["proton-mcp-dashboard<br/>ClusterIP Service:8766<br/>Publishes unready endpoints"]
        McpService["proton-mcp<br/>ClusterIP Service:8765<br/>Direct route only"]
        subgraph Pod["StatefulSet proton-mcp / one Pod"]
            UI["dashboard container"]
            MCP["proton-mcp container"]
            Bridge["bridge container<br/>Bridge + login helper"]
            Tunnel["tunnel-client container<br/>Tunnel route only"]
        end
        BridgeState[("bridge-home<br/>Retained PVC")]
        McpState[("guided-keys, send-receipts, mail-index<br/>Three retained PVCs")]
        RuntimeKey["proton-mcp-tunnel Secret<br/>Runtime key"]
    end
    Browser -.->|kubectl port-forward target| DashboardService
    Client -.->|Direct port-forward target| McpService
    DashboardService -->|8766| UI
    McpService -->|8765| MCP
    Client -->|Tunnel route| Hosted
    Hosted <-->|Outbound HTTPS polling| Tunnel
    Tunnel -->|Pod loopback HTTP| MCP
    UI -->|Unix socket via emptyDir| Bridge
    MCP -->|Pod loopback IMAP and SMTP with STARTTLS| Bridge
    Bridge -->|HTTPS| Proton["Proton Mail"]
    Bridge --- BridgeState
    MCP --- McpState
    RuntimeKey -->|Read-only mount| Tunnel
```

`kubectl port-forward service/...` selects a backing Pod and tunnels through the Kubernetes API server to that Pod; it does not send traffic through the Service's ClusterIP. The Services also provide ordinary in-cluster access. Dashboard access works while MCP is unready because only its Service sets `publishNotReadyAddresses: true`. Port-forwarding is recommended for all auth modes. No Ingress is supplied; exposing a Service through an Ingress is the operator's choice.

| Container | Image | Process |
|---|---|---|
| `dashboard` | `proton-mcp` | `proton-mcp dashboard` |
| `proton-mcp` | `proton-mcp` | `proton-mcp serve` |
| `bridge` | `proton-bridge` | Bridge and the login helper, supervised by `tini`. |
| `tunnel-client` | `ghcr.io/openai/tunnel-client` | Official tunnel client after local MCP readiness, when enabled. |

The governing `proton-mcp-headless` Service, omitted from the diagram, supplies StatefulSet identity. It is not a client access route. Bridge's IMAP/SMTP listeners have no Service. In tunnel mode MCP binds Pod loopback and has no client-facing Service; [direct Pod port-forwarding](#enable-the-tunnel) remains available with the configured MCP authentication.

Kustomize generates a ConfigMap from TOML and mounts it read-only into Bridge, MCP and the dashboard. A changed ConfigMap name replaces the Pod. Four retained PVCs hold Bridge state, MCP keys, receipts and the index; non-root init containers prepare private `data/` directories. Published mailbox settings, helper socket, dashboard token copy and index progress use separate disposable `emptyDir` volumes. A bound account republishes mailbox settings after Pod replacement.

The tunnel preparation init container reads the same TOML and persistent MCP token, then writes native tunnel configuration and, for static-token, a derived bearer header to a separate `emptyDir`. The runtime-key Secret is mounted only by the running tunnel. The tunnel never mounts MCP keys, receipts, Bridge state or indexed mail; the dashboard gets only its read-only socket, token and progress mounts.

Both application images and the tunnel pin come from the same stack release as Compose. See the [logical architecture](architecture.md#runtime-architecture) for component responsibilities, [Services and exposure](#services-and-operator-managed-exposure) for listener details and [recovery and backups](#recovery-and-backups) for PVC ownership.

## Configure the installation

Edit `deploy/kubernetes/local/config.toml` for operator choices. The example lists all operator settings, with descriptions and defaults; optional sections and keys are commented out. Uncomment the relevant headers and keys. Internal listeners, paths and limits are fixed. Choose `auth_mode = "static-token"`, `"oauth"` or `"none"` in this file. No-auth remains read-only. Configure the authorization server, resource audience, subject and discovery URL before choosing OAuth.

Edit `local/kustomization.yaml` for namespace, images, resources and storage patches. The default namespace is `proton-mcp`; change the namespace and service DNS entries in `allowed_hosts` together if installing elsewhere. Use a separate namespace for each account. Preserve the installation's namespace and resource names across upgrades.

Example storage customization, added under `patches` in the local Kustomization before the first installation:

```yaml
patches:
  - target:
      kind: StatefulSet
      name: proton-mcp
    patch: |-
      - op: add
        path: /spec/volumeClaimTemplates/0/spec/storageClassName
        value: your-storage-class
      - op: replace
        path: /spec/volumeClaimTemplates/0/spec/resources/requests/storage
        value: 20Gi
```

Claim order is Bridge, keys, receipts, index. Set `storageClassName` on each required claim. Changing StatefulSet claim templates after creation is not supported by Kubernetes; expand the existing PVC through your storage provider's documented procedure instead. Resource requests default to Bridge 250m/512Mi, MCP 100m/256Mi, dashboard 25m/32Mi and tunnel 50m/64Mi. Patch container resources for your mailbox and workload; these are scheduling defaults, not measured capacity guarantees.

```sh
kubectl diff -k deploy/kubernetes/local
kubectl apply -k deploy/kubernetes/local
kubectl -n proton-mcp rollout status statefulset/proton-mcp
```

`kubectl diff` exits 1 when changes exist. A changed TOML ConfigMap receives a new name, triggering replacement of the Pod. Services read settings at process startup. A route change also changes topology; see the service cleanup step below. Do not use blanket pruning: preserve retained PVCs and separately managed secrets.

## Services and operator-managed exposure

| Endpoint | Listener | Service |
|---|---|---|
| Dashboard | `0.0.0.0:8766` | `proton-mcp-dashboard`, ClusterIP in both routes. |
| MCP, direct route | `0.0.0.0:8765` | `proton-mcp`, ClusterIP for every authentication mode. |
| MCP, tunnel route | `127.0.0.1:8765` | No client-facing MCP Service. |

The additional `proton-mcp-headless` Service supplies StatefulSet identity. It is not the client access route. Bridge IMAP/SMTP ports are never exposed by Services.

The dashboard Service sets `publishNotReadyAddresses: true` so an unready MCP container does not prevent sign-in. The optional [monitoring component](observability.md#kubernetes) also bypasses Pod readiness for private metrics. Dashboard health checks do not depend on Bridge or MCP; MCP has a readiness probe but no login-dependent liveness/startup probe. Port-forwards end when the Pod is replaced; reconnect afterward.

No Ingress, NodePort or LoadBalancer is supplied. To expose the dashboard yourself, point a private Ingress at `proton-mcp-dashboard:8766`, configure TLS and access controls, and set `dashboard.origin` to the exact browser origin. The dashboard has no separate login and trusts its operator route: MCP OAuth/static-token settings do not protect it. The ClusterIP is reachable inside the cluster; use your network policies where required.

For remote direct MCP, route `/mcp` to `proton-mcp:8765`, set `dashboard.mcp_url` and add the public hostname to `allowed_hosts`. OAuth also needs its discovery path routed. Browser MCP clients need explicit scheme and port in `allowed_origins`. No-auth permits everyone with network access to read the mailbox; restrict its route to intended callers.

## Enable the tunnel

In `local/kustomization.yaml`, add:

```yaml
components:
  - ../components/tunnel
```

In `local/config.toml`, set `deployment.route = "tunnel"` and your `deployment.tunnel_id`. For OAuth, configure `deployment.oauth_trusted_origins` and match the issuer's audience to the resource advertised through the hosted tunnel. See [authentication](authentication.md#oauth-mode).

Create the runtime-key Secret from a private file, then apply:

```sh
kubectl -n proton-mcp create secret generic proton-mcp-tunnel \
  --from-file=runtime-key=/absolute/private/path/runtime-key \
  --dry-run=client -o yaml | kubectl apply -f -
kubectl apply -k deploy/kubernetes/local
```

When switching an already-installed direct deployment to the tunnel, also remove its old Service: `kubectl -n proton-mcp delete service proton-mcp --ignore-not-found`. Plain `apply -k` does not delete resources removed from a Kustomization. The new loopback listener prevents direct network access even before cleanup. Switching back to direct restores the Service on apply. The namespace and PVCs remain unchanged.

The tunnel init container reads the same TOML, prepares the official image's configuration and, for static-token, a derived bearer-header file. It reuses the persistent MCP token without printing it. The tunnel mounts only its generated files and runtime-key Secret, never MCP keys, receipts, Bridge state or indexed mail. A shell wait checks local MCP health before starting the official tunnel binary, allowing account setup to take as long as needed.

| MCP mode | Hosted client selection | MCP authentication |
|---|---|---|
| `static-token` | No authentication | The official tunnel client injects the prepared MCP bearer header. |
| `oauth` | OAuth | The caller's token is forwarded and validated by MCP. |
| `none` | No authentication | MCP grants read-only access to callers admitted through the route. |

The runtime key authenticates the tunnel process to OpenAI; MCP never consumes it. Tunnel access permissions and MCP authorization are separate. Static-token tunnel callers share the configured mailbox grants. Header injection is the official image's `mcp.extra_headers` feature, not a modified image. [Tunnel configuration](https://github.com/openai/tunnel-client/blob/v0.0.22/docs/configuration.md)

Direct access remains possible through the Pod, with the selected MCP authentication:

```sh
kubectl -n proton-mcp port-forward --address 127.0.0.1 statefulset/proton-mcp 8765:8765
```

After rotating the runtime-key Secret, restart the StatefulSet: the tunnel reads credentials at startup. Never write plaintext secrets to Git; GitOps users should provision the same named Secret through their existing secret-management system.

## Operations

```sh
kubectl -n proton-mcp get pods,services,pvc
kubectl -n proton-mcp logs statefulset/proton-mcp -c proton-mcp
kubectl -n proton-mcp logs statefulset/proton-mcp -c bridge
kubectl -n proton-mcp logs statefulset/proton-mcp -c dashboard
kubectl -n proton-mcp rollout restart statefulset/proton-mcp
kubectl -n proton-mcp rollout status statefulset/proton-mcp
```

For a pending Pod, inspect scheduling, PVC binding and events with `kubectl -n proton-mcp describe pod proton-mcp-0`. For init failures, inspect the named init container's logs. After correcting an unready StatefulSet template, it may be necessary to normally delete `proton-mcp-0` so the controller creates a Pod with the corrected template; retained PVCs are reused. Permissions failures require restoring correct ownership rather than weakening checks. `Running` does not establish mailbox readiness; verify a tool call after login.

Enable indexing with `[index].enabled = true`, then apply the local Kustomization. Enable writes only after configuring the client's independent approval policies and the required `[write.permissions]` flags. No-auth rejects write grants. See [search indexing](search-index.md) and [mail writes](mail-writes.md).

## Upgrades

Download and verify the new complete release archive, then extract it into a new directory. Copy your previous `deploy/kubernetes/local/` into the new bundle's same relative location. Keep local patches separate from release-owned `base/` and `components/` files. From the new bundle root, run `kubectl diff -k deploy/kubernetes/local`, apply, and check the rollout/dashboard. Explicit image overrides remain operator-owned; otherwise both images and the tunnel pin advance together.

Failed startup leaves PVCs in place. Inspect logs and correct the selected configuration or images. There is no automatic data rollback. An earlier image may require a compatible Bridge backup; an incompatible disposable index requires an explicit rebuild. Preserve the persistent keys and send receipts.

For Flux or Argo CD, vendor the verified release's `base/` and `components/` with an installation overlay at the same relative depth as `example/`. Commit nonsecret configuration and patches only. Reconcile a complete release as a unit. Namespace and external Secret lifecycle must remain separate from application pruning. PVCs created by the StatefulSet retain their default independent lifetime.

## Recovery and backups

| PVC name in the default installation | Contents | Initial request |
|---|---|---|
| `bridge-home-proton-mcp-0` | Proton session, keychain, cache and account/certificate binding | 10Gi |
| `guided-keys-proton-mcp-0` | Reference key, MCP token and index encryption key | 1Gi |
| `send-receipts-proton-mcp-0` | Durable pending/completed send outcomes | 1Gi |
| `mail-index-proton-mcp-0` | Rebuildable encrypted search cache | 2Gi |

Stop before backups: `kubectl -n proton-mcp scale statefulset/proton-mcp --replicas=0`, then wait for `kubectl -n proton-mcp wait --for=delete pod/proton-mcp-0 --timeout=180s`. Use your storage provider's snapshot/backup tooling. Restore the complete Bridge state and keys, and restore send receipts with their matching reference key/account. Each PVC contains a private `data/` directory; preserve ownership and modes, including UID 10001 and mode 0700 for receipts and 0600 for receipt files. Bridge data belongs to UID 10002. Save TOML and tunnel credentials separately.

Restart with `kubectl -n proton-mcp scale statefulset/proton-mcp --replicas=1`. Shared mailbox settings, dashboard token copy and index status are disposable and regenerated. A restarted bound Bridge account republishes its mailbox settings automatically. Normal restart must not require another Proton login.

### Rebuild the index

Increment `[index].rebuild_generation` in `deploy/kubernetes/local/config.toml`, then apply and observe the rollout:

```sh
kubectl apply -k deploy/kubernetes/local
kubectl -n proton-mcp rollout status statefulset/proton-mcp
kubectl -n proton-mcp logs -f statefulset/proton-mcp -c proton-mcp
```

Kustomize's changed ConfigMap name updates the Pod template. MCP rebuilds the derived cache once before indexing; later restarts retain progress. Never decrease the generation, including during image rollbacks. This works when an incompatible or damaged cache prevented MCP startup and preserves Bridge state, keys and send receipts.

For a storage-full condition, increase `index.max_database_bytes` and ensure sufficient PVC/filesystem capacity, then apply the configuration. Keep the generation unchanged: no rebuild is needed. The dashboard shows allocated bytes, the configured limit and recovery guidance.

The offline maintenance alternative remains available. Stop the StatefulSet as above. Create a temporary maintenance Pod using the same MCP image and configuration, mounting only `mail-index-proton-mcp-0` at `/var/lib/proton-mcp/index` with `subPath: data` and the generated ConfigMap at `/run/config`. Run as UID/GID 10001 with command `proton-mcp index-rebuild --config /run/config/config.toml`, `restartPolicy: Never`, and the same amd64 node selector. The command only removes the derived database and its SQLite sidecars; it does not need the key, Bridge or receipt volumes. Wait for successful completion, delete the maintenance Pod, then scale the StatefulSet to one. See [index recovery](search-index.md#recovery).

### Uninstall without deleting state

Scale to zero and wait for Pod termination, then run `kubectl delete -k deploy/kubernetes/local`. The namespace is not part of this Kustomization and the StatefulSet retains its PVCs. Keep the namespace and credentials for reinstall. Deleting the namespace or PVCs is a separate destructive operation, not a normal upgrade or index rebuild step.

## Source development

Source manifests use local image tags; they cannot be pulled as published releases. Build MCP and the dashboard for the local Docker engine architecture; only Bridge is built as amd64:

```sh
docker build -t proton-mcp:local .
docker build --platform linux/amd64 -t proton-bridge:local deploy/bridge
python3 deploy/kubernetes/smoke.py
```

The smoke runner creates a native kind node, requires a matching native MCP image, and imports each image with its own architecture. On ARM, Docker must support amd64 emulation for Bridge; the runner probes it before creating the cluster. Synthetic IMAP and telemetry fixtures use a separate native test image, built and removed by the runner. A stale amd64 MCP image on an ARM engine is rejected with a rebuild instruction. Keep `DOCKER_DEFAULT_PLATFORM` unset when building locally.

For another cluster, push to your registry and override both images in the installation Kustomization using `images`. The release manifests retain their amd64 node selector; a manual ARM development installation needs a local node-selector patch and Bridge emulation. The smoke runner applies this patch only to its temporary copy. Public release bundles and GitHub workflow builds remain amd64.

Run `python3 deploy/kubernetes/check.py` for offline rendering, `python3 deploy/kubernetes/tests/tunnel.py` to validate generated configuration in the pinned official image with networking disabled, and `python3 deploy/kubernetes/smoke.py` with kind and local images for a disposable cluster test. The smoke runner always creates its own kubeconfig and destroys only its own cluster. Local checks automatically use the Docker engine architecture; only Bridge runs under emulation on ARM. The tunnel check also runs MCP and the official tunnel image natively. Docker Engine API 1.49 or newer is required for platform-specific image inspection/export. CI runs on amd64.

## Cold-restart test

Use only an explicitly provisioned test account containing synthetic messages:

1. Sign in through the dashboard, list folders, read an unread message and list attachments; confirm it stays unread.
2. Enable indexing, wait for a completed scan and check body search, coverage and pagination.
3. Delete the StatefulSet Pod normally and let it be replaced. Confirm Bridge session/certificate binding, MCP keys, receipts and index persist without another login.
4. Verify mailbox calls again, reconcile a moved/deleted synthetic message and check the selected direct or hosted tunnel client.
5. For enabled write capabilities, follow [write acceptance](mail-writes.md#configuration-and-acceptance), including durable send-receipt replay.

Manifest rendering, offline Bridge tests and isolated cluster smoke checks do not establish real Proton login or hosted-client compatibility. Record the image versions and actual live acceptance results separately.

[Documentation index](README.md) · [Deployment](deployment.md) · [Architecture](architecture.md)
