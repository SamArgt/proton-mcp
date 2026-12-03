# Mail tool contract

These are the public inputs, outputs and error codes. All four tools require `mail.read`. The MCP server resolves the mailbox owner using the selected auth mode. No-auth mode uses the single mailbox owner in the deployment configuration. The MCP client treats reference and cursor strings as opaque and passes them back verbatim.

| Tool | Input fields | Result fields |
|---|---|---|
| `mail_list_folders` | Empty object. | `folders[]` with `folder_ref` and `name` for each selectable folder. |
| `mail_search` | Optional `folder_ref` (defaults to Inbox), `sender`, `recipient`, `subject`, `since`, `before`, `unread`, `limit` and `cursor`. | `messages[]` with `message_ref`, `sender`, `subject` and `received_at`. An optional `next_cursor` continues the search. |
| `mail_read` | Required `message_ref`. | `message_ref`, `envelope`, `text` and `truncated`. The envelope includes available sender, recipients, subject and message date. |
| `mail_list_attachments` | Required `message_ref`. | `attachments[]` with `part_ref`, `filename`, `mime_type` and `size_bytes`. Filename may be null. Size is the IMAP-reported MIME body size in octets as transferred. |

A search combines supplied filters with AND. The sender filter matches From, and the recipient filter matches To or Cc. `since` is inclusive and `before` is exclusive. Both are `YYYY-MM-DD` dates applied to the IMAP internal date. Results are ordered by descending UID in a single folder. `limit` defaults to 20 and accepts 1–50. A continuation repeats the original folder and filters. A page may be empty and still have a `next_cursor` if the scan budget ran out before finding a match. Absence of `next_cursor` means the search is exhausted.

Unknown argument fields are rejected. Sender, recipient and subject filters must contain 1–1,024 UTF-8 bytes without NUL, carriage return or newline. If both dates are present, `since` must precede `before`. Missing envelope fields are null; recipients are an array of available To and Cc addresses.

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

Pass `{"message_ref":"example-message-ref"}` to `mail_list_attachments` for the PDF filename, or to `mail_read` for text. Search returns headers. Listing attachments returns metadata. Both avoid downloading the PDF into the MCP client.

## Failure behavior

| Tool error code | Meaning | MCP client action |
|---|---|---|
| `invalid_arguments` | Input violates the tool contract, such as a page size above 50. | Correct the input. |
| `invalid_reference` | A reference or cursor is malformed, fails authentication, belongs to another mailbox owner, or disagrees with the current search. | Discard it and start again from a folder listing or search. |
| `stale_reference` | The folder generation changed after a reference or cursor was issued. | Run a new search and use its message reference. |
| `message_not_found` | The folder generation still matches, but the UID has disappeared. | Refresh results. The message may have moved. |
| `mail_unavailable` | The mail adapter could not complete its read within the deadline or Bridge is unavailable. | Retry with backoff. Persistent failures need operator diagnosis. |

Tool execution failures set MCP's `isError` indication and include `{"code":"invalid_reference","message":"..."}` in structured content (using the appropriate code from the table). HTTP 401/403 belong to [authentication](authentication.md). Future attachment-content, draft or send tools would require their own contracts.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail adapter](mail-adapter.md)
