"""Estimate the cost of the two capacity counters in synthetic mail_search results."""

import base64
import hashlib
import json

import tiktoken


def reference(seed):
    data = hashlib.shake_256(str(seed).encode()).digest(120)
    return base64.urlsafe_b64encode(data).decode()


def page(count):
    index = dict(
        state="ready", sync_state="synchronized", updated_at=1796031000,
        last_synced_at=1796030990, indexed=50, header_only=0, pending=0,
        failed=0, truncated=0,
        storage=dict(database_bytes=262144, max_database_bytes=1073741824, full=False),
    )
    hits = [
        dict(
            message_ref=reference(i), sender="billing@example.org", subject=f"Invoice {50-i}",
            received_at="2026-11-30T09:15:00Z", unread=True, starred=False, has_attachments=True,
        )
        for i in range(count)
    ]
    result = dict(sort="received_desc", messages=hits, index=index)
    if count == 10:
        result["next_cursor"] = reference("cursor")
    return result


def serialize(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True)


def measure(payload, encoding):
    text = serialize(payload)
    result = dict(content=[dict(type="text", text=text)], structuredContent=payload, isError=False)
    response = serialize(dict(jsonrpc="2.0", id=1, result=result))
    return len(response.encode()), len(encoding.encode(text))


if __name__ == "__main__":
    encoding = tiktoken.get_encoding("o200k_base")
    print("hits  current(bytes, tokens)  compact(bytes, tokens)")
    for count in (0, 10, 50):
        payload = page(count)
        current = measure(payload, encoding)
        storage = payload["index"]["storage"]
        del storage["database_bytes"], storage["max_database_bytes"]
        print(count, current, measure(payload, encoding))
