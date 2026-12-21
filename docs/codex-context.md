# Native Codex result measurements

**Keep both JSON representations.** In this fixture, native Codex forwarded one copy for short results. Removing a representation would save HTTP bytes but risks breaking clients that rely on the [mail contract](mail-tools.md). The larger risk here was losing hits to client truncation. Prefer the default ten hits and follow cursors when the client needs complete results. Use smaller pages for long snippets.

## Baseline

Measured with `codex-cli 0.166.0` on macOS ARM64. The client used fallback model metadata for `gpt-5.4` with a local provider. Both searches browse the same 50 synthetic Inbox messages in the same order. Only the ten-hit page carries a cursor. The read uses the first hit. Both downloads use the same deterministic 4,096-byte file.

| Case | MCP body bytes | Text tokens | Structured tokens | Extra block tokens | Forwarded tokens |
|---|---:|---:|---:|---:|---:|
| Search 10 | 7,766 | 1,753 | 1,753 | 0 | 1,753 |
| Search 50 | 34,110 | 7,975 | 7,975 | 0 | 5,781 |
| Read | 3,030 | 380 | 380 | 0 | 380 |
| Link only | 1,464 | 274 | 274 | 128 | 274 |
| Embedded | 6,925 | 274 | 274 | 3,897 | 274 |

- Bytes count the UTF-8 JSON-RPC response body sent by the fixture, including escaping and wrappers. HTTP headers, discovery and requests are excluded.
- Tokens are independent `o200k_base` estimates for the unescaped text value, compact structured JSON, and compact resource link or embedded resource block. These columns describe alternatives for comparison and exclude protocol framing.
- Forwarded tokens measure the actual `function_call_output.output` string in the next Responses request after stripping the CLI timing and output prefix. Four outputs matched one JSON copy byte for byte. Identical representations make it impossible to tell which field supplied that copy.
- The 50-hit output contained a middle truncation marker and only 36 occurrences of `"message_ref"`. A partial reference can survive the cut. Do not treat this as 36 complete hits or assume the client will always truncate at the same size.
- Neither extra resource block appeared in the output string. Link-only saved 5,461 transport bytes with unchanged forwarded metadata. Use it when the client supports resource reads and immediate file bytes are unnecessary. This measurement excludes any subsequent resource read.

## Reproduce

Install the native Codex CLI and uv, then run from the repository root.

```sh
uv run --python 3.13 --with tiktoken==0.12.0 integration/codex_context.py
```

The [fixture](../integration/codex_context.py) starts a loopback MCP endpoint and a scripted Responses endpoint. It runs one ephemeral read-only CLI session in an empty temporary home with only the fixture configured. The provider requests five predetermined calls and observes each returned output in memory. Dependency and tokenizer downloads may require network access. No model account, Bridge, mail credentials or real mail are needed.

This isolates client formatting. The fixture imitates result shapes with synthetic 160-character references, minimal discovery schemas and fixed content. It does not measure live server latency, assistant tool selection, provider-side processing, billing, caching or total conversation usage. Other model metadata, client versions and content can change truncation and forwarding. Repeat before applying these results to another deployment.
