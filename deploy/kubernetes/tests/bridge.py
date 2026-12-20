"""Synthetic STARTTLS IMAP peer for a disposable smoke cluster; no Proton login."""
import os
from pathlib import Path
import signal
import socket
import socketserver
import ssl
import subprocess
import sys
from types import SimpleNamespace

sys.path.insert(0, "/run/smoke")
from handoff import Handoff

home = Path("/home/bridge")
mail = Path("/run/guided-mail")
if os.environ.get("PROTON_MCP_KUBERNETES") == "1":
    from volumes import prepare
    home /= "data"
    mail /= "data"
    prepare(home)
    prepare(mail, 10001)
cert = home / "smoke-cert.pem"
key = home / "smoke-key.pem"
if not cert.exists():
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", "/CN=synthetic-smoke", "-addext", "subjectAltName=IP:127.0.0.1",
                    "-keyout", str(key), "-out", str(cert)], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
os.chmod(key, 0o600)
Handoff(home, mail).publish(
    SimpleNamespace(id="synthetic-smoke-account", username="synthetic", addresses=["synthetic@example.test"],
                    password=b"synthetic-imap-password"), 1143, cert.read_bytes(), 1025)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(cert, key)


class Handler(socketserver.BaseRequestHandler):
    def handle(self):
        peer = self.request
        peer.settimeout(10)
        peer.sendall(b"* OK synthetic peer\r\n")
        stream = peer.makefile("rb")
        tag, command = stream.readline(4096).decode().strip().split(" ", 1)
        assert command == "STARTTLS"
        peer.sendall(f"{tag} OK upgrade\r\n".encode())
        stream.close()
        peer = context.wrap_socket(peer, server_side=True)
        stream = peer.makefile("rb")
        try:
            while line := stream.readline(4096):
                tag, command = line.decode().strip().split(" ", 1)
                verb = command.split(" ", 1)[0]
                # Record only command names, never credentials.
                with (home / "smoke-commands").open("a") as log:
                    log.write(verb + "\n")
                output = ""
                if verb == "LOGIN":
                    if (home / "offline").exists():
                        peer.sendall(f"{tag} NO unavailable\r\n".encode())
                        return
                elif verb == "LIST":
                    output = '* LIST () "/" "INBOX"\r\n'
                elif verb == "EXAMINE":
                    output = '* 0 EXISTS\r\n* OK [UIDVALIDITY 7] generation\r\n* OK [UIDNEXT 1] next\r\n'
                elif verb == "LOGOUT":
                    output = "* BYE finished\r\n"
                else:
                    raise AssertionError("unexpected or mutating IMAP command")
                peer.sendall((output + f"{tag} OK complete\r\n").encode())
                if verb == "LOGOUT":
                    break
        finally:
            stream.close()
            peer.close()


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


# As PID 1, explicitly handle SIGTERM so disposable pods can stop immediately.
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
with Server(("127.0.0.1", 1143), Handler) as server:
    server.serve_forever()
