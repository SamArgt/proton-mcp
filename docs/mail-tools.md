# Mail tool contract

These are the public inputs, outputs and error codes. All tools and attachment resource reads require `mail.read`. The MCP server resolves the mailbox owner using the selected auth mode. No-auth mode uses the application's fixed mailbox owner. The MCP client treats reference and cursor strings as opaque and passes them back verbatim.

| Tool | Input fields | Result fields |
|---|---|---|
| `mail_list_folders` | Empty object. | `folders[]` with `folder_ref`, `name`, `kind` and optional system `role` for each selectable folder. |
| `mail_search` | Optional `query`, `sort`, `folder_ref` or `folder_role` (defaults to Inbox), `sender`, `recipient`, `subject`, `since`, `before`, `unread`, `has_attachments`, `limit` and `cursor`. | Effective `sort`, `index` coverage and `messages[]` with `message_ref`, `sender`, `subject`, `received_at`, `unread`, `starred` and `has_attachments`. An optional `next_cursor` continues the search. Text queries can also return a `snippet` for each match. |
| `mail_read` | Required `message_ref`; optional `draft` (false by default). | `message_ref`, `envelope`, `text` and `truncated`. The envelope includes available sender, recipients, subject and message date. With `draft: true`, returns complete `content`, `revision`, `starred` and `message_ref` instead; unsupported drafts fail. |
| `mail_list_attachments` | Required `message_ref`. | `attachments[]` with `part_ref`, `filename`, `mime_type` and `size_bytes`. The filename is omitted when unavailable. Size is the IMAP-reported MIME body size in octets as transferred. |
| `mail_read_attachment` | Required `part_ref`. | `part_ref`, `uri`, `filename`, `mime_type`, decoded `size_bytes`, `sha256`, `text`, `truncated` and `needs_ocr`. Image previews use an MCP image content block with `text: null`. |
| `mail_get_attachment` | Required `part_ref`, optional `link_only` (default false). | `part_ref`, `uri`, `filename`, `mime_type`, decoded `size_bytes` and `sha256`, plus an embedded binary MCP resource containing the complete original file or a resource link when `link_only` is true. |

Seven additional opt-in tools support drafts, sending, stars, moves, labels and
independently authorized read/unread changes. Their complete inputs, outcomes,
limits and partial-operation behavior are defined in [Mail writes](mail-writes.md).
The six tools above and attachment resources remain side-effect free.

Each tool advertises an `outputSchema` in `tools/list`. Read `isError` before using the result. The first text block contains the same JSON as `structuredContent`, including for tool errors. Image blocks, resource links and embedded files are separate from that JSON.

Clients should handle missing optional fields. Search hits omit unavailable sender, subject and received date values and blank snippets. Envelopes omit missing fields and empty recipient lists. Folders without a system role and attachments without a filename omit those fields. This also applies to previews and downloads. An unknown attachment status remains `null`. Empty result arrays, false flags, coverage counts and complete draft recipient lists remain explicit.

Use `folder_role` for standard folders. Allowed values are `inbox`, `drafts`, `sent`, `archive`, `trash`, `spam`, `all` and `starred`. For example, `{"folder_role":"sent","limit":5}` returns the five most recent messages in Sent when available. Choose either a role or a `folder_ref` from `mail_list_folders`. An unavailable role fails without falling back to Inbox.

A search combines supplied filters with AND. `sender` and `subject` match case-insensitive substrings of the returned address and decoded subject, respectively. Accents remain significant. Only the first From address is used. A display name alone cannot satisfy `sender`. The recipient filter matches To or Cc. `since` is inclusive and `before` is exclusive. Both are `YYYY-MM-DD` dates applied to the IMAP internal date. Each search covers one folder. `limit` defaults to 10 and accepts 1 through 50. A continuation repeats the original folder, query, sort and filters.

| `sort` | When to use it |
|---|---|
| `received_desc` | Default without `query`. Newest IMAP internal date first, comparing instants across time zones. Missing dates come last. Equal dates use descending UID. Also valid with `query`. |
| `relevance` | Default with `query`. Weighted full-text ranking favors subject matches. Ties use received time, then descending UID. Requires `query`. |

Set `has_attachments` to `true` for messages with files or `false` for messages known to have none. Omit it to include unknowns. Both filter values exclude unknowns. When this happens, `attachment_unknown_skipped` counts otherwise matching messages skipped **on that page**. Check every page before claiming completeness. To investigate gaps, start a fresh search without this filter and use `mail_list_attachments` for null hints.

Every search uses an encrypted index snapshot. The server checks successive batches against live Bridge filters to fill the page. A [bounded scan](search-index.md#search-and-pagination) can return a short or empty page with a `next_cursor`. Continue until the cursor disappears or you have enough matches. A fresh search is needed to pick up new arrivals or completed backfill. Cursors expire after five minutes, at restart, or earlier when new searches evict the oldest snapshot.

For a verified individual match, report limitations only when relevant to the answer. For exhaustive requests, totals, reconciliation and negative answers, check `index.sync_state`, `last_synced_at`, `pending`, `failed`, `header_only` and `truncated`. Explain relevant gaps. A synchronized scan can have partial coverage. Retry suitable sender, subject or date filters without `query` to find candidates via live headers. Coverage describes the folder at the start of the search, including messages whose text extraction failed. Those messages remain eligible for browsing without a query. `index_unavailable` can mean the worker has not prepared that folder yet.

Unknown argument fields are rejected. Sender, recipient and subject filters must contain 1 through 1,024 UTF-8 bytes without NUL, carriage return or newline. If both dates are present, `since` must precede `before`. The envelope lists available To and Cc addresses in `recipients` when present.

## Full-text query

Supply `query` to search decoded subject, sender, recipients and body text. Words combine with AND; double quotes group a phrase. Matching is case-insensitive and accent-insensitive. Queries must contain searchable words, contain no control characters, close all quoted phrases and fit `index.query_bytes` and `index.query_terms`. Arbitrary FTS expressions and substring matching are not supported. To find the newest match, include `"sort":"received_desc"`.

```json
{"query":"annual insurance", "since":"2026-01-01", "limit":20}
```

Text matches can include up to 512 UTF-8 bytes of plain text in `snippet`. The excerpt shows a matching body passage or the opening body text for header-only matches. A recovered result carries `header_only: true` and no body snippet. Its indexed headers can match a query. Pending, failed, header-only or truncated text can hide body matches. The 10,000-result cap applies to text matches before structured filtering, so narrow the text query itself after `search_too_broad`. Browsing without a text query uses an ordered index scan and has no such result cap. [Coverage, storage and pagination](search-index.md#search-and-pagination)

## Example lookup

The MCP client can ask for one unread invoice with an attachment in Inbox using the following `mail_search` arguments.

```json
{"sender":"billing@example.org","subject":"invoice","unread":true,"has_attachments":true,"limit":1}
```

A synthetic response is shown below. The strings beginning with `example-` stand in for generated opaque values.

```json
{
  "sort": "received_desc",
  "index": {
    "state": "ready", "sync_state": "synchronized", "updated_at": 1796031000, "last_synced_at": 1796030990,
    "indexed": 42, "header_only": 0, "pending": 0, "failed": 0, "truncated": 0,
    "storage": {"database_bytes": 262144, "max_database_bytes": 1073741824, "full": false}
  },
  "messages": [
    {
      "message_ref": "example-message-ref",
      "sender": "billing@example.org",
      "subject": "November invoice",
      "received_at": "2026-11-30T09:15:00Z",
      "unread": true,
      "starred": false,
      "has_attachments": true
    }
  ],
  "next_cursor": "example-cursor"
}
```

Pass `{"message_ref":"example-message-ref"}` to `mail_list_attachments` for the PDF filename, or to `mail_read` for text. Search includes live unread and starred flags by default. The cached `has_attachments` value is `null` when unknown, including for messages indexed before schema version 4. Use `mail_list_attachments` to check those messages. A text search can also include a body preview. Listing attachments returns metadata. Both avoid downloading the PDF into the MCP client.

## Attachment reading and downloads

First call `mail_list_attachments` with a message reference. It returns metadata and MCP `resource_link` content blocks without fetching attachment bodies. Each resource URI has the form `proton-mail://attachment/<part_ref>`. These URIs identify authenticated MCP resources, not public web links; the reference alone does not grant access.

Pass the returned `part_ref` unchanged to either new tool:

```json
{"part_ref":"example-part-ref"}
```

`mail_read_attachment` supports `text/*`, JSON, XML, XHTML, PNG, JPEG, GIF, WebP and PDF text layers. Text uses the declared charset, defaulting to UTF-8. HTML/XHTML is converted to text without loading external content. Images are returned as MCP image blocks; rendering depends on the client. PDF extraction uses the local Poppler `pdftotext` executable. An empty PDF text layer sets `needs_ocr: true`; OCR is not implemented, and partially scanned PDFs may still contain unread visual content even when that flag is false. DOCX, archives and other formats return `unsupported_attachment` and remain available through `mail_get_attachment`.

Clients supporting `resources/read` can set `link_only: true` on `mail_get_attachment` to receive decoded metadata and a resource link without placing Base64 bytes in the tool result. MCP still downloads and checks the file to compute its digest. To skip this download when metadata is unnecessary, use the links from `mail_list_attachments` directly.

`mail_get_attachment` decodes MIME transfer encoding without changing the original file bytes or its character encoding. The embedded resource uses `blob` for base64 transport and includes the MIME type and resource URI. The structured result contains metadata, not another copy of the binary payload. `sha256` is the lowercase hexadecimal SHA-256 of the decoded original file. Filenames are untrusted metadata: clients choose a destination and sanitize filenames when saving. The server never accepts a destination path or writes attachments to persistent storage.

Defaults are 3 MiB transferred MIME body, 2 MiB decoded file and 64 KiB preview text. PDF extraction has a 10-second wall/CPU limit and a 512 MiB address-space limit on Linux. All work, including waiting for the shared semaphore, also fits the normal 30-second mail deadline. Attachment and wire budgets are fixed internal policy, including space for protocol and MIME headers. MCP base64 output is approximately one third larger than the decoded file. Complete-file retrieval fails on excessive size or an incomplete transfer; it never returns a truncated file. Only text previews may set `truncated: true`.

### Attachment resources

The server advertises the `resources` capability and the `proton-mail://attachment/{part_ref}` template. `resources/list` returns an empty list; discover individual attachments through `mail_list_attachments`. There are no resource subscriptions. `resources/read` retrieves the same original bytes as `mail_get_attachment` over the authenticated MCP connection:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "resources/read",
  "params": {"uri": "proton-mail://attachment/example-part-ref"}
}
```

This example shows the method and parameters; clients supply their negotiated protocol metadata. Resource reads revalidate permission, reference type/owner, folder generation and MIME part, and use the same size limits and cancellation handling as tool calls. Resource results use private cache scope with a zero freshness lifetime. Invalid, stale or missing references and excessive size produce JSON-RPC `-32602`; backend failures use `-32603`. Error `data.code` carries the stable mail error code below.

The client saves the bytes or presents its own download UI. The server does not implement an MCP Apps download widget or public HTTP download endpoint. Direct/tunnel client support for resource reads, embedded blobs, image previews, PDF extraction results and local file saving must be verified with a provisioned test deployment. [Official MCP content types](https://modelcontextprotocol.io/specification/2026-07-28/server/tools#tool-result) · [Resources](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)

## Failure behavior

Search validation failures identify the affected `field` when possible. For example, `{"code":"invalid_arguments","field":"limit","message":"Expected an integer between 1 and 50."}` indicates that the caller can retry with a corrected page size. Validation messages omit caller-supplied values.

| Tool error code | Meaning | MCP client action |
|---|---|---|
| `permission_denied` | The requested write capability is not granted. | Review server grants and token scopes; client approval does not grant server permission. |
| `unsupported_operation` | Unsupported folder, draft format or safe Bridge operation. | Use a supported message/folder or another mail client. |
| `draft_conflict` | The draft revision changed. | Read the complete draft again and reconcile the edit. |
| `outcome_unknown` | A write may have taken effect. | Inspect mailbox state; for sends preserve the original key and never resubmit with a new one. |
| `rate_limited` | A configured write/send rate was exceeded. | Wait before a new operation. |
| `idempotency_conflict` | A send key was reused with different content. | Preserve the original request; do not bypass an uncertain send with a new key. |
| `receipt_unavailable` | MCP could not read or reserve a durable send receipt. | Operator recovery is needed; no new send was started. |
| `invalid_arguments` | Input violates the tool contract, such as a page size above 50. | Correct the input. |
| `invalid_reference` | A reference or cursor is malformed, fails authentication, belongs to another mailbox owner, or disagrees with the current search. | Discard it and start again from a folder listing or search. |
| `stale_reference` | The folder generation changed after a reference or cursor was issued. | Run a new search and use its message reference. |
| `message_not_found` | The folder generation still matches, but the UID has disappeared. | Refresh results. The message may have moved. |
| `index_unavailable` | The folder index is unavailable or still being prepared. | Check index status and configuration; retry after recovery. |
| `index_storage_full` | A database write exceeded the configured page budget or filesystem capacity. | Increase `index.max_database_bytes` or free disk space and restart MCP; no rebuild is required. |
| `search_too_broad` | The indexed match snapshot exceeds the application's result budget. | Narrow the text query. |
| `cursor_expired` | The snapshot expired or was evicted, MCP restarted, or the index was rebuilt/restored. | Repeat the search without the cursor. |
| `attachment_too_large` | Attachment transfer or decoded file size exceeds its supported limit. | Use another mail client for this attachment. |
| `unsupported_attachment` | Reading this format or character encoding is unsupported. | Retrieve the original with `mail_get_attachment`. |
| `invalid_attachment` | MIME transfer decoding failed, transfer length disagrees with BODYSTRUCTURE, or content is invalid. | Retrieve through another mail client; never treat partial bytes as a complete file. |
| `extraction_unavailable` | PDF extractor is missing, failed, or exceeded its time/memory limits. | Check the local Poppler installation/limits, or retrieve the original file. |
| `mail_unavailable` | The mail adapter could not complete its read within the deadline or Bridge is unavailable. | Retry with backoff. Persistent failures need operator diagnosis. |

Tool execution failures set MCP's `isError` indication and include `{"code":"invalid_reference","message":"..."}` in structured content (using the appropriate code from the table). HTTP 401/403 belong to [authentication](authentication.md).

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail adapter](mail-adapter.md)
