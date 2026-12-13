# Authentication and owner binding

The operator signs in to Proton through the dashboard. Bridge persists that session. MCP independently enforces `oauth`, `static-token` or `none` on the selected direct or tunnel route. Missing or invalid configuration for the selected mode fails startup.

The account dashboard trusts its private operator route in all three modes. Any browser on that route can manage Bridge login. The [deployment guide](deployment-compose.md#quickstart) covers local dashboard access through the laptop's loopback interface.

| Credential | Presented by | Accepted by | Purpose |
|---|---|---|---|
| Proton sign-in details and second factor | Operator in the dashboard | Proton through Bridge | Establish the Proton session persisted in the Bridge volume in every variant. |
| Bridge credential | Mail adapter after verified STARTTLS | Bridge IMAP/SMTP listeners | Access the configured Proton Mail account. |
| MCP token | Direct MCP client or tunnel client | MCP server in static-token mode | Authenticate one shared credential mapped to the configured mailbox owner and configured capability grants. |
| OAuth access token | MCP client, forwarded on the tunnel route | MCP server in OAuth mode | Establish the mailbox owner and permitted scopes for this request. |
| Tunnel runtime key | Tunnel client | OpenAI tunnel control plane | Poll for work and post responses on the tunnel route. The MCP server never consumes this key. |

## Capability grants

| Scope | Authorized operations |
|---|---|
| `mail.read` | All six read tools and attachment resources; baseline required for any write. |
| `mail.write` | Draft creation/update, stars, moves and labels. |
| `mail.read_state` | Only explicit read/unread changes. |
| `mail.send` | Only SMTP submission of complete content. |

All write grants default off in `[write.permissions]`. OAuth intersects verified
token scopes with enabled grants; discovery advertises only enabled scopes.
`tools/list` exposes the caller's permitted tools, and `tools/call` enforces the
same capability before argument parsing or IMAP/SMTP access. Missing write scope
is a `permission_denied` tool error. No-auth remains read-only and startup rejects
write grants in that mode.

[Client approval policies](codex-plugin.md#independent-write-approvals) are separate
from server authorization. Read/unread and sending each require their own native
prompt policy. Tool annotations and plugin instructions are not proof that a
host obtained approval; an authorized raw client can perform the granted writes.

## Event subscriptions

When [MCP Events](mcp-events.md) is enabled, authenticated `mail.read` callers can register verified public HTTPS callbacks for matching mail metadata. No mail write grants are required. No-auth cannot enable events. Restrict access to the intended mailbox owner.

The static credential and OAuth policy are loaded at startup. On restart a changed static token, issuer, subject or resource invalidates previous subscriptions. OAuth renewal requires a valid token with `mail.read`. Delivery ends by the verified token expiration or subscription deadline, whichever comes first. The server stores neither bearer token. Offline JWT validation cannot detect every external revocation immediately.

## No-auth mode

Set `auth_mode = "none"` explicitly in `config.toml`. Each request uses the configured mailbox owner and a fixed `mail.read` permission. The MCP server does not establish an individual caller identity or trust an identity asserted in a header. Every caller able to reach the listener can read this mailbox. Use a controlled local route, a private access-controlled proxy, or an appropriately restricted tunnel connection. On the tunnel route, workspace/plugin access and local access to the shared namespace determine who may invoke tools. Discovery and tool calls require no bearer token. OAuth discovery routes are disabled.

## Static-token mode

In the dashboard deployment, MCP generates a random 64-character hexadecimal token on first start and reuses it from `guided-keys`. Authentication compares it in constant time on every MCP request. Missing or incorrect tokens yield 401 with a Bearer challenge. The token grants `mail.read` plus every explicitly enabled `[write.permissions]` capability. Enabling writes authorizes every holder of the existing token; there is no separate write token. Operators can use **Reveal** or **Copy** under **Connect an MCP client** in the private dashboard. The dashboard receives only a read-only token copy, never the reference key. Direct clients receive it through their credential configuration. On the tunnel route, the tunnel client supplies it as a local authorization header. [Dashboard token access](guided-setup.md#runtime-behavior) · [Client setup](codex-plugin.md#direct-connection) · [Tunnel setup](deployment-compose.md#secure-mcp-tunnel-setup)

## OAuth mode

Configure the MCP server with its canonical HTTPS resource URL, the trusted issuer, and the subject allowed by the owner binding. Use an authorization server that supports authorization code with PKCE and a registration method supported by the target MCP client. Register its exact redirect URI when using a pre-registered client. [OpenAI plugin authentication](https://developers.openai.com/plugins/build/auth)

On a direct deployment the flow is as follows.

1. Codex contacts `https://proton.example.com/mcp`. Without a valid OAuth access token, the MCP server returns HTTP 401 and a Bearer challenge advertising `https://proton.example.com/.well-known/oauth-protected-resource/mcp`.
2. Codex reads that public metadata to discover the authorization server, resource, `mail.read` and any deployment-enabled write scopes. The mailbox owner completes browser login and consent. The client requests an OAuth access token for the exact MCP endpoint.
3. Codex retries with the OAuth access token. For the signed-token configuration, the MCP server validates the signature against the trusted issuer's keys, issuer, audience and expiry. It applies the owner binding to the verified `(issuer, subject)` and enforces `mail.read` before mail access.
4. A missing, invalid, expired or wrong-audience credential yields 401. A valid credential for another subject or without the required scope yields 403. All these branches terminate before IMAP access. The Bearer challenge identifies `mail.read` when the required scope is missing. [MCP authorization specification](https://modelcontextprotocol.io/specification/latest/basic/authorization)

The authorization server must issue signed JWT access tokens; opaque-token introspection is not supported. The server discovers the issuer's JWKS through OpenID Connect discovery, falling back to OAuth authorization-server metadata, and checks that the discovered issuer matches exactly. Discovery and JWKS require HTTPS, reject redirects, and use bounded responses and timeouts. Supported signing algorithms are RS256/384/512, PS256/384/512, ES256/384 and EdDSA. Tokens require `exp`, `iss`, `aud` and `sub`; `nbf` is enforced if present, with no expiry leeway. `scope` must be a space-separated string containing `mail.read`. Unsupported JOSE critical header extensions are rejected; a token without `kid` is accepted only when exactly one compatible trusted key exists.

OAuth bounds are internal policy: verification and refresh waits share a 12-second deadline, keys expire after 300 seconds, and unknown-key refreshes are throttled to 60 seconds. Token size, metadata response size, key count and network timeouts are also bounded. Failure to refresh an expired cache rejects authentication. Refresh coordination is separate from cached-key access: a slow unknown-key refresh does not block requests using a known, unexpired key. Concurrent refresh requests share one in-flight fetch, recheck the cache afterward and retain the refresh backoff on failure or cancellation. The server does not trust a key URL supplied by a token. Restart after changing issuer, subject or token material.

`oauth.metadata_url` normally derives from `oauth.resource` using the protected-resource discovery path. Set it explicitly when tunnel or proxy discovery routing differs. The single mailbox uses the internal owner label `personal`; users configure `oauth.subject` for authorization, not a second mailbox-owner label.

On the tunnel route, the tunnel client forwards MCP discovery and the OAuth bearer. Keep the browser login endpoint reachable, configure the discovery origins, and match the issuer’s token audience to the resource advertised through the hosted connection. [Tunnel OAuth settings](deployment-compose.md#secure-mcp-tunnel-setup)

A successful OAuth login grants access to the deployment’s connected mailbox through its owner binding.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [MCP server](mcp-server.md)
