"""Drive the compiled service through the official MCP SDK, with independent IMAP assertions."""

import argparse
import asyncio
import base64
import json
import os
import smtplib
import ssl
import subprocess
import tempfile
from contextlib import asynccontextmanager
from email import message_from_bytes
from email.message import EmailMessage
from email.policy import SMTP
from pathlib import Path
from urllib.parse import urlsplit

import httpx
import httpx2
from fixture import HERE, docker, eventually, mail_server, mailbox, process, response
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client

TOKEN = "synthetic-bearer-credential-for-tests-only"
CONTENT = {
    "to": ["alice@example.test"],
    "bcc": ["bob@example.test"],
    "subject": "Local delivery",
    "body": "Delivery text",
}
SEND = {"idempotency_key": "synthetic-delivery-0001", "content": CONTENT}


def message(subject, body="Bonjour café orchid", attachment=b"exact bytes\n"):
    msg = EmailMessage(policy=SMTP)
    msg["From"] = "robot@example.test"
    msg["To"] = "alice@example.test"
    msg["Subject"] = subject
    msg.set_content(body)
    msg.add_attachment(attachment, maintype="text", subtype="plain", filename="report.txt")
    return msg


def seed(m, subject, **kwargs):
    msg = message(subject, **kwargs)
    assert m.append("INBOX", None, None, msg.as_bytes())[0] == "OK"


def ids(m, folder="INBOX", *criteria):
    assert m.select(folder, readonly=True)[0] == "OK"
    status, data = m.uid("SEARCH", None, *(criteria or ("ALL",)))
    assert status == "OK"
    return data[0].split()


@asynccontextmanager
async def stack(root, ports, user="alice", token=TOKEN, **options):
    state = root / user
    state.mkdir(exist_ok=True)
    (state / "credential.toml").write_text(f'username="{user}"\npassword="synthetic-only"\n')
    with process(
        root, "lib", TEST_OWNER=user, TEST_IMAP=str(ports[0]), TEST_SMTP=str(ports[1]), **options
    ) as child:
        info = json.loads(response(child))

        def control(command):
            return json.loads(response(child, command))

        async with (
            httpx2.AsyncClient(
                headers={"Authorization": f"Bearer {token}"}, trust_env=False, timeout=40
            ) as http,
            streamable_http_client(info["url"], http_client=http) as (read, write),
            ClientSession(read, write) as client,
        ):
            await client.initialize()

            async def call(name, error=None, **args):
                result = await client.call_tool("mail_" + name, args)
                assert bool(result.is_error) == bool(error), (name, result.content)
                if error:
                    actual = json.loads(result.content[0].text)["code"]
                    assert actual == error, (name, actual, error)
                assert json.loads(result.content[0].text) == result.structured_content
                return result.structured_content

            yield call, client, control, info, child


def event(info, method, params, token=TOKEN):
    reply = httpx.post(
        info["url"],
        trust_env=False,
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": "2025-03-26",
        },
        json={"jsonrpc": "2.0", "id": 1, "method": "events/" + method, "params": params},
    )
    reply.raise_for_status()
    data = reply.json()
    assert "result" in data, data
    return data["result"]


def subscribe(info, token=TOKEN):
    delivery = {
        "mode": "webhook",
        "url": info["callback"],
        "secret": "whsec_" + base64.b64encode(bytes([1]) * 32).decode(),
    }
    return event(
        info,
        "subscribe",
        {
            "name": "mail.received",
            "arguments": {"subject": "Incoming"},
            "delivery": delivery,
            "cursor": None,
        },
        token,
    )["id"]


async def workflows(root, name, ports):
    with mailbox(root / "mail", ports[0]) as m:
        seed(m, "Older")
        seed(m, "Facture été")
        original = ids(m)
    # Hold a read in flight, cancel it, and verify recovery on the same client.
    async with stack(root, ports) as (call, _, _, _, _):
        docker("pause", name)
        try:
            request = asyncio.create_task(call("list_folders"))
            await asyncio.sleep(0.2)
            assert not request.done()
            request.cancel()
            try:
                await request
            except asyncio.CancelledError:
                pass
            else:
                raise AssertionError("request was not cancelled")
        finally:
            docker("unpause", name)
        assert (await call("list_folders"))["folders"]
        docker("pause", name)
        try:
            in_flight = asyncio.create_task(call("list_folders", error="mail_unavailable"))
            await asyncio.sleep(0.2)
            assert not in_flight.done()
            docker("kill", name)
        finally:
            if docker("inspect", "-f", "{{.State.Paused}}", name) == "true":
                docker("unpause", name)
        await in_flight
        docker("start", name)
        with eventually(lambda: mailbox(root / "mail", ports[0])):
            assert (await call("list_folders"))["folders"]
    with eventually(lambda: mailbox(root / "mail", ports[0])) as m:
        assert ids(m) == original
        async with stack(root, ports) as (call, client, control, info, child):
            tools = (await client.list_tools()).tools
            assert len(tools) == 13
            assert all(t.output_schema and t.output_schema["type"] == "object" for t in tools)
            folders = {f["name"]: f for f in (await call("list_folders"))["folders"]}
            assert folders["Labels/Work"]["kind"] == "label" and "Folders/Café" in folders
            control("index")
            page = await call("search", limit=1)
            assert page["sort"] == "received_desc"
            ref = page["messages"][0]["message_ref"]
            seed(m, "Later")
            second = await call("search", limit=1, cursor=page["next_cursor"])
            assert second["messages"][0]["subject"] == "Older"
            assert (await call("search", subject="été", unread=True))["messages"][0][
                "message_ref"
            ] == ref
            assert "Bonjour café" in (await call("read", message_ref=ref))["text"]
            parts = await call("list_attachments", message_ref=ref)
            part = parts["attachments"][0]["part_ref"]
            assert "exact bytes" in (await call("read_attachment", part_ref=part))["text"]
            file = await call("get_attachment", part_ref=part)
            resource = await client.read_resource(file["uri"])
            assert base64.b64decode(resource.contents[0].blob) == b"exact bytes\n"
            assert len(ids(m, "INBOX", "UNSEEN")) == 3
            control("index")
            filtered = await call(
                "search", sender="robot", recipient="alice", since="2020-01-01", before="2100-01-01"
            )
            assert len(filtered["messages"]) == 3
            print("Passed pagination, MIME, search and unread checks", flush=True)
            control("index")
            assert len((await call("search", query="orchid"))["messages"]) == 3
            await call("set_starred", message_ref=ref, starred=True)
            assert ids(m, "INBOX", "FLAGGED", "UNSEEN") == original[-1:]
            await call("set_read_state", message_ref=ref, read=True)
            assert ids(m, "INBOX", "FLAGGED", "SEEN") == original[-1:]
            label = folders["Labels/Work"]["folder_ref"]
            extra = folders["Labels/Finance"]["folder_ref"]
            await call("update_labels", message_ref=ref, add=[label, extra])
            assert len(ids(m, "Labels/Finance", "FLAGGED", "SEEN")) == 1
            for _ in range(2):
                await call("update_labels", message_ref=ref, add=[label])
                assert len(ids(m, "Labels/Work")) == 1
            updated = await call("update_labels", message_ref=ref, remove=[label, extra])
            assert not ids(m, "Labels/Work") and not ids(m, "Labels/Finance") and len(ids(m)) == 3
            moved = await call(
                "move",
                message_ref=updated["message_ref"],
                destination_ref=folders["Archive"]["folder_ref"],
            )
            assert len(ids(m, "Archive", "FLAGGED")) == 1
            assert "orchid" in (await call("read", message_ref=moved["message_ref"]))["text"]
            control("index")
            assert len((await call("search", query="orchid"))["messages"]) == 2
            # A separate client moves the message behind the indexer's back.
            assert m.select("Archive")[0] == "OK"
            assert m.uid("MOVE", "1:*", "Folders/Invoices")[0] == "OK"
            await call("read", message_ref=moved["message_ref"], error="message_not_found")
            control("index")
            relocated = await call(
                "search", query="orchid", folder_ref=folders["Folders/Invoices"]["folder_ref"]
            )
            assert len(relocated["messages"]) == 1
            draft = await call("create_draft", **CONTENT)
            read = await call("read", draft=True, message_ref=draft["message_ref"])
            assert read["content"]["bcc"] == CONTENT["bcc"]
            args = {"message_ref": draft["message_ref"], "patch": {"subject": "Revised"}}
            await call("update_draft", expected_revision="wrong", error="draft_conflict", **args)
            replacement = await call("update_draft", expected_revision=read["revision"], **args)
            assert (await call("read", draft=True, message_ref=replacement["message_ref"]))[
                "content"
            ]["subject"] == "Revised"
            assert len(ids(m, "Drafts")) == len(ids(m, "Trash")) == 1
            print("Passed index, flags, labels, moves and drafts", flush=True)
            sub = subscribe(info)
            assert control(sub)["type"] == "verification"
            assert not control("scan")
            assert (await call("send", **SEND))["outcome"] == "accepted"
            eventually(lambda: len(ids(m)) == 3)
            assert not control("scan")
            with smtplib.SMTP("127.0.0.1", ports[1], timeout=5) as smtp:
                smtp.starttls(
                    context=ssl.create_default_context(cafile=str(root / "mail/cert.pem"))
                )
                smtp.login("bob", "synthetic-only")
                msg = message("Incoming")
                msg.replace_header("From", "bob@example.test")
                smtp.send_message(msg)
            eventually(lambda: len(ids(m)) == 4)
            # Stalwart makes new messages visible before its subject index catches up.
            eventually(lambda: ids(m, "INBOX", "SUBJECT", "Incoming"))
            pending = control("queue")
            port = str(urlsplit(info["callback"]).port)
            child.kill()
        async with stack(root, ports, TEST_CALLBACK_PORT=port) as (call, _, control, info, child):
            assert control("scan")
            received = control(sub)
            assert received["eventId"] == pending
            assert not control("scan")
            delivered = received["data"]["message_ref"]

            assert "Bonjour café" in (await call("read", message_ref=delivered))["text"]
            event(
                info,
                "unsubscribe",
                {
                    "name": "mail.received",
                    "arguments": {"subject": "Incoming"},
                    "delivery": {"mode": "webhook", "url": info["callback"]},
                    "cursor": None,
                },
            )
            child.kill()
        async with stack(root, ports) as (call, _, control, _, _):
            assert (await call("send", **SEND))["replayed"]
            assert len(ids(m)) == 4
            assert len((await call("search", query="orchid"))["messages"]) == 2
            control("index")
            assert len((await call("search", query="orchid"))["messages"]) == 3
        async with stack(root, ports, "bob") as (call, _, control, _, _):
            await call("read", message_ref=delivered, error="invalid_reference")
            await call("search", limit=1, cursor=page["next_cursor"], error="invalid_reference")
            await call("get_attachment", part_ref=part, error="invalid_reference")
            control("index")
            assert not (await call("search", query="orchid"))["messages"]
            assert len((await call("search"))["messages"]) == 1
            with mailbox(root / "mail", ports[0], "bob") as recipient:
                (uid,) = ids(recipient)
                raw = recipient.uid("FETCH", uid, "(BODY.PEEK[])")[1][0][1]

                delivered_mail = message_from_bytes(raw, policy=SMTP)
                assert (
                    delivered_mail["Bcc"] is None
                    and delivered_mail.get_content().strip() == "Delivery text"
                )
        async with stack(root, ports) as (call, _, _, _, _):
            assert "Bonjour" in (await call("read", message_ref=delivered))["text"]
            assert (await call("send", **SEND))["replayed"]
        print("Passed delivery, events, crash replay and account isolation", flush=True)


def interrupted(root, ports, step, tool=None, generation=0):
    # This request must lose the connection exactly at the named test checkpoint.
    with process(
        root,
        "lib",
        TEST_OWNER="alice",
        TEST_IMAP=str(ports[0]),
        TEST_SMTP=str(ports[1]),
        TEST_EXIT_AT=step,
        TEST_GENERATION=str(generation),
    ) as child:
        if step != "index-initialized":
            info = json.loads(response(child))
            if tool:
                try:
                    httpx.post(
                        info["url"],
                        trust_env=False,
                        headers={
                            "Authorization": "Bearer " + TOKEN,
                            "Accept": "application/json, text/event-stream",
                        },
                        json={"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": tool},
                        timeout=10,
                    )
                except httpx.RemoteProtocolError:
                    pass
            else:
                print("index", file=child.stdin, flush=True)
        assert child.wait(timeout=12) == 86, step


async def recovery(root, ports):
    with mailbox(root / "mail", ports[0]) as m:
        # Break only this temporary storage path, then restore it for a fresh process.
        async with stack(root, ports) as (call, _, _, _, _):
            state = root / "alice/state"
            saved = state.rename(root / "alice/retained")
            try:
                await call(
                    "send",
                    idempotency_key="synthetic-storage-error",
                    content={**CONTENT, "subject": "Blocked"},
                    error="receipt_unavailable",
                )
            finally:
                saved.rename(state)
        for step in ["before-smtp", "after-smtp"]:
            args = {
                "idempotency_key": "interrupted-" + step,
                "content": {**CONTENT, "subject": step},
            }
            interrupted(root, ports, step, {"name": "mail_send", "arguments": args})
            async with stack(root, ports) as (call, _, _, _, _):
                replay = await call("send", **args)
                assert replay == {"outcome": "unknown", "replayed": True}
        eventually(lambda: len(ids(m, "INBOX", "SUBJECT", "after-smtp")) == 1)
        assert not ids(m, "INBOX", "SUBJECT", "before-smtp")
        assert not ids(m, "INBOX", "SUBJECT", "Blocked")
        async with stack(root, ports) as (call, _, _, _, _):
            args = {
                "idempotency_key": "concurrent-attempt-01",
                "content": {**CONTENT, "subject": "Concurrent"},
            }
            results = await asyncio.gather(call("send", **args), call("send", **args))
            assert sorted(r["replayed"] for r in results) == [False, True]
            draft = await call("create_draft", **CONTENT)
        eventually(lambda: len(ids(m, "INBOX", "SUBJECT", "Concurrent")) == 1)
        interrupted(
            root,
            ports,
            "draft-appended",
            {
                "name": "mail_update_draft",
                "arguments": {
                    "message_ref": draft["message_ref"],
                    "expected_revision": draft["revision"],
                    "patch": {"subject": "Interrupted"},
                },
            },
        )
        assert len(ids(m, "Drafts")) == 3
        seed(m, "Checkpoint")
        interrupted(root, ports, "index-put")
        async with stack(root, ports) as (call, _, control, _, _):
            control("index")
            assert len((await call("search", query="orchid"))["messages"]) == 4
            control("old-content")
        interrupted(root, ports, "index-initialized")
        async with stack(root, ports) as (call, _, control, _, _):
            await call("search", error="index_unavailable", query="orchid")
            control("index")
            assert len((await call("search", query="orchid"))["messages"]) == 4
            assert (await call("send", **SEND))["replayed"]
        interrupted(root, ports, "index-initialized", generation=1)
        async with stack(root, ports, TEST_GENERATION="1") as (call, _, control, _, child):
            control("index")
            result = await call("search", query="orchid")
            assert len(result["messages"]) == 4
            assert result["index"]["failed"] == 0, result["index"]
            assert (await call("send", **SEND))["replayed"]
            print("stop", file=child.stdin, flush=True)
            assert child.wait(timeout=5) == 0
        print(
            "Passed interrupted submission, concurrent replay, draft retirement and rebuild recovery"
        )


async def sdk(root, ports):
    with mailbox(root / "mail", ports[0]) as m:
        seed(m, "SDK fixture", body="SDK body", attachment=bytes(range(256)) * 4096)
    async with stack(root, ports) as (_, _, control, info, _):
        control("index")
        await asyncio.to_thread(
            subprocess.run,
            ["node", HERE / "sdk.mjs", info["url"]],
            env={**os.environ, "TEST_TOKEN": TOKEN},
            check=True,
            timeout=45,
        )


def main():
    if not __debug__:
        raise RuntimeError("Integration assertions require Python without -O")
    parser = argparse.ArgumentParser()
    parser.add_argument("suites", nargs="+", choices=["mail", "dashboard", "oauth", "sdk"])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        if "dashboard" in args.suites:
            with process(root, "bin") as child:
                subprocess.run(
                    ["node", HERE / "dashboard.mjs", response(child), root], check=True, timeout=60
                )
        if set(args.suites) - {"dashboard"}:
            with mail_server(root) as (name, *ports):
                if "mail" in args.suites:
                    asyncio.run(workflows(root, name, ports))
                if "sdk" in args.suites:
                    asyncio.run(sdk(root, ports))
                if "oauth" in args.suites:
                    from oauth import oauth

                    asyncio.run(oauth(root, ports, stack, subscribe))
                if "mail" in args.suites:
                    asyncio.run(recovery(root, ports))


if __name__ == "__main__":
    main()
