"""Ephemeral, loopback-only integration infrastructure. Never use operator state."""

import imaplib
import json
import os
import ssl
import subprocess
import time
import uuid
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from functools import cache
from ipaddress import ip_address
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import NameOID
from prepare import MAIL, PROXY

HERE = Path(__file__).resolve().parent


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=120).strip()


def eventually(check, timeout=30):
    end = time.monotonic() + timeout
    while True:
        try:
            if result := check():
                return result
        except (OSError, imaplib.IMAP4.abort):
            if time.monotonic() >= end:
                raise
        if time.monotonic() >= end:
            raise TimeoutError(check)
        time.sleep(0.2)


def certificate(root):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "localhost")])
    now = datetime.now(UTC)
    cert = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - timedelta(minutes=5))
        .not_valid_after(now + timedelta(days=1))
        .add_extension(
            x509.SubjectAlternativeName(
                [x509.IPAddress(ip_address("127.0.0.1")), x509.DNSName("localhost")]
            ),
            False,
        )
        .add_extension(x509.BasicConstraints(ca=False, path_length=None), True)
        .sign(key, hashes.SHA256())
    )
    (root / "cert.pem").write_bytes(cert.public_bytes(serialization.Encoding.PEM))
    (root / "key.pem").write_bytes(
        key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
    )


@contextmanager
def container(root, image, ports, *args, options=()):
    name = "mail-test-" + uuid.uuid4().hex[:12]
    docker("network", "create", "--internal", name)
    try:
        publish = [arg for port in ports for arg in ("-p", f"127.0.0.1::{port}")]
        docker(
            "run",
            "-d",
            "--name",
            name,
            "--network",
            name,
            "-v",
            f"{root}:/fixture:ro",
            *options,
            image,
            *args,
        )
        try:
            # Docker does not publish ports on internal networks. Only the TCP
            # forwarder has an external interface, with fixed upstreams.
            proxy = name + "-proxy"
            config = root.parent / (name + ".conf")
            config.write_text(
                "events {}\nstream {\n"
                + "".join(f"server {{ listen {p}; proxy_pass {name}:{p}; }}\n" for p in ports)
                + "}\n"
            )
            docker(
                "create",
                "--name",
                proxy,
                *publish,
                "-v",
                f"{config}:/etc/nginx/nginx.conf:ro",
                PROXY,
            )
            try:
                docker("network", "connect", name, proxy)
                docker("start", proxy)
                yield name, [int(docker("port", proxy, str(p)).rsplit(":", 1)[1]) for p in ports]
            finally:
                docker("rm", "-fv", proxy)
        finally:
            docker("rm", "-fv", name)
    finally:
        docker("network", "rm", name)


def mailbox(root, port, user="alice"):
    client = imaplib.IMAP4("127.0.0.1", port, timeout=5)
    client.starttls(ssl.create_default_context(cafile=str(root / "cert.pem")))
    client.login(user, "synthetic-only")
    return client


@contextmanager
def mail_server(root):
    fixture = root / "mail"
    fixture.mkdir()
    certificate(fixture)
    (fixture / "config.toml").write_bytes((HERE / "stalwart.toml").read_bytes())
    with container(
        fixture,
        MAIL,
        [1143, 587],
        "--config",
        "/fixture/config.toml",
        options=("--entrypoint", "/usr/local/bin/stalwart"),
    ) as (name, ports):
        imap, smtp = ports
        with eventually(lambda: mailbox(fixture, imap)) as m:
            assert {b"MOVE", b"UIDPLUS"} <= set(m.capability()[1][0].split())
            for folder in (
                "Archive",
                "Trash",
                "Sent",
                "Spam",
                "Folders/Invoices",
                "Labels/Work",
                "Labels/Finance",
                "Folders/Caf&AOk-",
            ):
                m.create(folder)
        yield name, imap, smtp


@cache
def executable(binary):
    command = ["cargo", "test", "--locked", "--" + binary]
    if binary == "bin":
        command.append("proton-mcp")
    command.extend(["--no-run", "--message-format=json"])
    artifacts = subprocess.check_output(command, cwd=HERE.parent, text=True)
    (exe,) = [
        a["executable"]
        for a in map(json.loads, artifacts.splitlines())
        if a.get("executable") and a["profile"]["test"]
    ]
    return exe


@contextmanager
def process(root, binary, **env):
    target = "mail_stack" if binary == "lib" else "dashboard_stack"
    clean = {k: v for k, v in os.environ.items() if not k.startswith("TEST_")}
    with subprocess.Popen(
        [executable(binary), target, "--ignored", "--nocapture"],
        text=True,
        env={**clean, "TEST_ROOT": str(root), **env},
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.kill()


def response(child, command=None):
    if command:
        print(command, file=child.stdin, flush=True)
    for line in child.stdout:
        if line.startswith("STACK "):
            return line[6:].strip()
    raise RuntimeError(f"Fixture exited: {child.wait()}")
