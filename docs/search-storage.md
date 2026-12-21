# Storage diagnostics in mail_search

**Keep both capacity counters on every page.** Removing `index.storage.database_bytes` and `index.storage.max_database_bytes` saved 116 bytes per synthetic response and about 15 tokens per JSON copy. The saving was 18% of the tokens on an empty page, but only 0.86% at the default ten hits and 0.19% at fifty. The fixed saving on populated pages is too small to justify breaking existing clients.

## Measurement

| Hits | Current bytes | Compact bytes | Current tokens | Compact tokens |
|---:|---:|---:|---:|---:|
| 0 | 730 | 614 | 82 | 67 |
| 10 | 7,766 | 7,650 | 1,753 | 1,738 |
| 50 | 34,110 | 33,994 | 7,975 | 7,960 |

The [synthetic fixture](../integration/search_storage.py) models a folder with 50 indexed messages, 160-character references, no snippets and a 256 KiB database with a 1 GiB limit. The empty page represents a filter with no matches. Only the ten-hit page has a continuation. Each compact page drops only the two counters, retaining `storage.full`, both state fields, timestamps and all coverage counts.

Bytes cover the uncompressed UTF-8 JSON-RPC response body, including both the escaped text and structured JSON required by the [mail contract](mail-tools.md). Token estimates use `o200k_base` on one unescaped JSON copy. Client forwarding determines actual model context use. Different numbers, references and message lengths can change these results.

Reproduce from the repository root with `uv run --python 3.13 --with tiktoken==0.12.0 integration/search_storage.py`.

## Compatibility

- The [search result](../src/mail/mod.rs) uses [IndexStatus and IndexStorage](../src/index.rs). Both counters are required integers in the generated output schema. Clients validating against the current schema or deserializing into matching types could reject compact pages.
- The [search skill](../plugins/proton/skills/search-mail/SKILL.md) checks freshness and coverage without reading capacity. The [Python](../integration/run.py) and [JavaScript](../integration/sdk.mjs) client fixtures check agreement between text and structured results. Neither directly reads the counters. These checks cannot establish compatibility for external clients.
- The [dashboard](../src/dashboard/dashboard.js) shows allocated space, the configured limit, utilization and a full-storage warning. Its aggregate status can [go stale when storage fills](search-index.md#storage-capacity). Keep exhaustion visible to clients even when the operator cannot see fresh dashboard data.
