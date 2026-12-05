# Mail tool contract

These are the public inputs, outputs and error codes. All four tools require `mail.read`. The MCP server resolves the mailbox owner using the selected auth mode. No-auth mode uses the single mailbox owner in the deployment configuration. The MCP client treats reference and cursor strings as opaque and passes them back verbatim.

| Tool | Input fields | Result fields |
|---|---|---|
| `mail_list_folders` | Empty object. | `folders[]` with `folder_ref` and `name` for each selectable folder. |
| `mail_search` | Optional `query`, `folder_ref` (defaults to Inbox), `sender`, `recipient`, `subject`, `since`, `before`, `unread`, `limit` and `cursor`. | `messages[]` with `message_ref`, `sender`, `subject` and `received_at`. An optional `next_cursor` continues the search. Indexed searches also return `index` coverage and optional per-message `snippet`. |
| `mail_read` | Required `message_ref`. | `message_ref`, `envelope`, `text` and `truncated`. The envelope includes available sender, recipients, subject and message date. |
| `mail_list_attachments` | Required `message_ref`. | `attachments[]` with `part_ref`, `filename`, `mime_type` and `size_bytes`. Filename may be null. Size is the IMAP-reported MIME body size in octets as transferred. |

A search combines supplied filters with AND. The sender filter matches From, and the recipient filter matches To or Cc. `since` is inclusive and `before` is exclusive. Both are `YYYY-MM-DD` dates applied to the IMAP internal date. Results are ordered by descending UID in a single folder. `limit` defaults to `mail.default_page_size` (20) and accepts 1 through `mail.max_page_size` (50 by default). A continuation repeats the original folder, query and filters.

Without `query`, a search scans live IMAP within its original upper UID boundary. A page may be empty and still have a `next_cursor` when the scan budget runs out before finding a match. Absence of `next_cursor` means that bounded search is exhausted; new arrivals require a fresh search.

Unknown argument fields are rejected. Sender, recipient and subject filters must contain 1 through `mail.filter_bytes` UTF-8 bytes (1,024 by default) without NUL, carriage return or newline. If both dates are present, `since` must precede `before`. Missing envelope fields are null; recipients are an array of available To and Cc addresses.

## Full-text query

When indexing is enabled, supply `query` to search decoded subject, sender, recipients and body text. Words combine with AND; double quotes group a phrase. Matching is case-insensitive and accent-insensitive. Queries must contain searchable words, contain no control characters, close all quoted phrases and fit `index.query_bytes` and `index.query_terms`. Arbitrary FTS expressions and substring matching are not supported. Existing structured filters continue to combine with AND, and ordering remains descending UID within one folder.

```json
{"query":"annual insurance", "since":"2026-01-01", "limit":20}
```

Indexed responses include coverage counts and synchronization timestamps in `index`. Results may have a bounded body prefix in `snippet`; it is not a match-centered excerpt. Pending, failed or truncated messages can contain matches absent from the index. Indexed cursors refer to bounded snapshots, expire after the configured lifetime and expire on restart. Bridge remains required to validate each page against the current folder generation, message existence and structured filters. Pages can be empty with a continuation when candidates are deleted or filtered out. No continuation means the snapshot is exhausted, which does not establish complete mailbox coverage. The snapshot result cap applies before structured filtering; narrow the text query if it exceeds the budget. [Index behavior and configuration](search-index.md)

## Example lookup

The MCP client can ask for one unread invoice in Inbox using the following `mail_search` arguments.

```json
{"sender":"billing@example.org","subject":"invoice","unread":true,"limit":1}
```

A synthetic response is shown below. The strings beginning with `example-` stand in for generated opaque values.

```json
{
  "messages": [
    {
      "message_ref": "example-message-ref",
      "sender": "billing@example.org",
      "subject": "November invoice",
      "received_at": "2026-11-30T09:15:00Z"
    }
  ],
  "next_cursor": "example-cursor"
}
```

Pass `{"message_ref":"example-message-ref"}` to `mail_list_attachments` for the PDF filename, or to `mail_read` for text. This search returns headers; an indexed search can also include a body preview. Listing attachments returns metadata. Both avoid downloading the PDF into the MCP client.

## Failure behavior

| Tool error code | Meaning | MCP client action |
|---|---|---|
| `invalid_arguments` | Input violates the tool contract, such as a page size above `mail.max_page_size`. | Correct the input. |
| `invalid_reference` | A reference or cursor is malformed, fails authentication, belongs to another mailbox owner, or disagrees with the current search. | Discard it and start again from a folder listing or search. |
| `stale_reference` | The folder generation changed after a reference or cursor was issued. | Run a new search and use its message reference. |
| `message_not_found` | The folder generation still matches, but the UID has disappeared. | Refresh results. The message may have moved. |
| `index_unavailable` | Indexing is disabled, not ready, at capacity or unavailable. | Check index status and configuration; retry after recovery. |
| `search_too_broad` | The indexed match snapshot exceeds its configured result budget. | Narrow the text query. |
| `cursor_expired` | The indexed search session expired, MCP restarted, or the index was rebuilt/restored. | Repeat the search without the cursor. |
| `mail_unavailable` | The mail adapter could not complete its read within the deadline or Bridge is unavailable. | Retry with backoff. Persistent failures need operator diagnosis. |

Tool execution failures set MCP's `isError` indication and include `{"code":"invalid_reference","message":"..."}` in structured content (using the appropriate code from the table). HTTP 401/403 belong to [authentication](authentication.md).

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail adapter](mail-adapter.md)
