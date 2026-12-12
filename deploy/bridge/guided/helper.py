"""Bridge-side login and status service. Only fixed operations cross the shared socket."""
import asyncio
import base64
import contextlib
import hashlib
import hmac
import json
import os
from pathlib import Path
import secrets
import signal
import tempfile
import time

import grpc
from google.protobuf.empty_pb2 import Empty
from google.protobuf.wrappers_pb2 import BoolValue, StringValue
import bridge_pb2 as pb
from bridge_pb2_grpc import BridgeStub
from handoff import Handoff, RecoveryRequired
from settings import Settings

HOME_DIR = Path.home()
SUBDIR = "data" if os.environ.get("PROTON_MCP_KUBERNETES") == "1" else ""
CONTROL = Path("/run/bridge-control") / SUBDIR / "control.sock"
EXPORT = Path("/run/guided-mail") / SUBDIR
CONFIG = HOME_DIR / ".config/protonmail/bridge-v3/grpcServerConfig.json"
BINARY = "/usr/lib/protonmail/bridge/bridge"


def telemetry(event, **fields):
    """Only fixed lifecycle/state fields; no exceptions, paths or account identifiers."""
    allowed = {"account", "phase", "sync", "provision"}
    print(json.dumps({"timestamp": time.time(), "severity": "INFO",
                      "component": "proton-bridge-helper", "event": event,
                      **{k: v for k, v in fields.items() if k in allowed}}), flush=True)


class Controller:
    def __init__(self, stub, metadata, handoff, settings=None):
        self.settings = settings or Settings()
        self.stub = stub
        self.metadata = metadata
        self.handoff = handoff
        self.lock = asyncio.Lock()
        self.account = "unavailable"
        self.phase = "idle"
        self.notice = ""
        self.provision = "waiting"
        self.login_name = ""
        self.finished_id = None
        self.deadline = 0
        self.sync = "unknown"
        self.progress = self.updated = None
        self.mcp = False
        self.cert = None
        self.last_export = None
        self.last_observed_state = None
        self.pending_reset = asyncio.Event()

    def rpc(self, method, request):
        return getattr(self.stub, method)(request, metadata=self.metadata, timeout=self.settings.rpc_timeout_seconds)

    def snapshot(self):
        stale = self.updated is not None and time.time() - self.updated > self.settings.sync_stale_seconds and self.sync == "active"
        notice = self.notice or {"signed_out": "signed_out", "connected": "ready"}.get(self.account, self.account)
        return dict(account=self.account, phase=self.phase, notice=notice, mcp=self.mcp,
                    sync="unknown" if stale else self.sync, progress=None if stale else self.progress,
                    updated=None if stale else self.updated, provision=self.provision)

    async def certificate(self):
        if self.cert is None:
            with tempfile.TemporaryDirectory(dir=HOME_DIR) as tmp:
                await self.rpc("ExportTLSCertificates", StringValue(value=tmp))
                for _ in range(self.settings.certificate_poll_attempts):
                    if (Path(tmp) / "key.pem").is_file():
                        pem = (Path(tmp) / "cert.pem").read_bytes()
                        if pem.strip().endswith(b"-----END CERTIFICATE-----") and len(pem) < self.settings.certificate_max_bytes:
                            self.cert = pem
                            break
                    await asyncio.sleep(self.settings.certificate_poll_seconds)
            if not self.cert:
                raise RecoveryRequired("settings")
        return self.cert

    async def refresh(self):
        users = (await self.rpc("GetUserList", Empty())).users
        binding = self.handoff.binding
        if len(users) > 1 or (users and binding and users[0].id != binding["owner"]):
            self.account, self.notice = "conflict", "conflict"
            self.provision, self.sync = "error", "unknown"
            self.updated = self.progress = None
            return
        user = users[0] if users else None
        if user is None or user.state != pb.CONNECTED:
            state = "locked" if user and user.state == pb.LOCKED else "signed_out"
            if self.account != state and self.phase == "idle":
                self.notice = ""
            self.account = state
            self.last_export = self.progress = self.updated = None
            self.sync = "unknown"
            if self.phase == "logout":
                self.finish()
            return
        if self.phase == "logout":
            return
        if not binding and self.finished_id != user.id:
            self.account = "existing"
            return
        self.account = "connected"
        if self.phase == "verifying" and self.finished_id == user.id:
            self.finish()
        settings = await self.rpc("MailServerSettings", Empty())
        if settings.useSSLForImap or settings.useSSLForSmtp:
            raise RecoveryRequired("settings")
        stamp = (user.id, tuple(user.addresses), hashlib.sha256(user.password).digest(), settings.imapPort, settings.smtpPort)
        if self.last_export != stamp:
            self.handoff.publish(user, settings.imapPort, await self.certificate(), settings.smtpPort)
            self.last_export = stamp
        self.provision = "ready"
        self.notice = "ready"

    def finish(self, notice=""):
        self.phase, self.login_name, self.deadline, self.notice = "idle", "", 0, notice

    async def action(self, request):
        action = request.get("action")
        if action == "status":
            return True
        async with self.lock:
            if action == "adopt" and self.phase == "idle" and self.account == "existing":
                users = (await self.rpc("GetUserList", Empty())).users
                if len(users) != 1 or users[0].state != pb.CONNECTED or self.handoff.binding:
                    return False
                self.finished_id = users[0].id
                await self.refresh()
                return True
            if action == "logout" and self.phase == "idle" and self.account == "connected":
                # The account can be connected before IMAP settings allow a first export.
                owner = self.handoff.binding["owner"] if self.handoff.binding else self.finished_id
                if not owner:
                    return False
                self.phase = self.notice = "logout"
                self.deadline = time.monotonic() + self.settings.logout_timeout_seconds
                await self.rpc("LogoutUser", StringValue(value=owner))
                return True
            if action == "cancel" and self.phase in ("totp", "mailbox_password"):
                await self.abort("signed_out")
                return True
            password = request.get("password")
            if not isinstance(password, str) or not 0 < len(password.encode()) <= self.settings.password_max_bytes:
                return False
            if action == "login" and self.phase == "idle" and self.account == "signed_out":
                username = request.get("username")
                if not isinstance(username, str) or not 0 < len(username.encode()) <= self.settings.username_max_bytes:
                    return False
                binding = self.handoff.binding
                if binding and username.casefold() not in {s.casefold() for s in binding["login"]}:
                    self.notice = "conflict"
                    return False
                self.finished_id = None
                self.login_name = username
                method = "Login"
            elif action == self.phase and action in ("totp", "mailbox_password"):
                method = "Login2FA" if action == "totp" else "Login2Passwords"
            else:
                return False
            self.phase = self.notice = "verifying"
            self.deadline = time.monotonic() + self.settings.login_timeout_seconds
            await self.rpc(method, pb.LoginRequest(username=self.login_name,
                                                   password=base64.b64encode(password.encode())))
            return True

    async def abort(self, notice):
        await self.rpc("LoginAbort", pb.LoginAbortRequest(username=self.login_name))
        self.finish(notice)

    async def event(self, event):
        category = event.WhichOneof("event")
        if category == "login":
            name = event.login.WhichOneof("event")
            if self.phase not in ("verifying", "totp", "mailbox_password"):
                return
            if name in ("finished", "alreadyLoggedIn"):
                self.finished_id = getattr(event.login, name).userID
                await self.refresh()
            elif name == "error":
                kind = event.login.error.type
                if kind in (pb.TFA_ERROR, pb.TWO_PASSWORDS_ERROR):
                    self.phase = "totp" if kind == pb.TFA_ERROR else "mailbox_password"
                    self.notice = "rejected"
                else:
                    self.finish("paid" if kind == pb.FREE_USER else "rejected")
            elif name in ("tfaRequested", "tfaOrFidoRequested", "twoPasswordRequested"):
                self.phase = "mailbox_password" if name == "twoPasswordRequested" else "totp"
                self.notice = self.phase
                self.deadline = time.monotonic() + self.settings.challenge_timeout_seconds
            else:
                await self.abort("unsupported")
        elif category == "user":
            name = event.user.WhichOneof("event")
            if name not in ("syncStartedEvent", "syncProgressEvent", "syncFinishedEvent"):
                return
            update = getattr(event.user, name)
            binding = self.handoff.binding
            if binding and update.userID == binding["owner"]:
                self.sync = "ended" if name == "syncFinishedEvent" else "active"
                self.progress = max(0., min(1., update.progress)) if name == "syncProgressEvent" else None
                self.updated = int(time.time())

    async def events(self):
        events = self.stub.RunEventStream(pb.EventStreamRequest(ClientPlatform="linux"), metadata=self.metadata)
        async for event in events:
            async with self.lock:
                try:
                    await self.event(event)
                except RecoveryRequired as error:
                    self.notice, self.provision = str(error), "error"
        raise RuntimeError("event stream ended")

    async def monitor(self):
        while True:
            self.mcp = await mcp_health(self.settings)
            async with self.lock:
                if self.deadline and time.monotonic() >= self.deadline:
                    if self.phase in ("totp", "mailbox_password"):
                        await self.abort("expired")
                    else:
                        # An unacknowledged asynchronous login/logout cannot safely be retried.
                        raise RuntimeError("account operation timed out")
                try:
                    await self.refresh()
                except RecoveryRequired as error:
                    self.notice, self.provision = str(error), "error"
            observed = (self.account, self.phase, self.sync, self.provision)
            if observed != self.last_observed_state:
                telemetry("state_changed", account=self.account, phase=self.phase,
                          sync=self.sync, provision=self.provision)
                self.last_observed_state = observed
            await asyncio.sleep(self.settings.monitor_interval_seconds)


async def mcp_health(settings):
    try:
        async with asyncio.timeout(settings.health_timeout_seconds):
            reader, writer = await asyncio.open_connection(settings.health_host, settings.health_port, limit=settings.health_response_max_bytes)
            try:
                writer.write(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")
                await writer.drain()
                return (await reader.readline()).split()[1:2] == [b"200"]
            finally:
                writer.close()
    except (TimeoutError, OSError, ValueError):
        return False


async def serve_controller(controller):
    settings = controller.settings
    slots = asyncio.Semaphore(settings.control_concurrency)

    async def handle(reader, writer):
        try:
            if slots.locked():
                return
            async with slots, asyncio.timeout(settings.control_timeout_seconds):
                request = json.loads(await reader.readline())
                if not isinstance(request, dict):
                    return
                try:
                    ok = await controller.action(request)
                except RecoveryRequired as error:
                    controller.notice, controller.provision = str(error), "error"
                    ok = False
                except grpc.RpcError:
                    # An ambiguous action may already have reached Bridge.
                    controller.pending_reset.set()
                    return
                writer.write(json.dumps({"ok": ok, "status": controller.snapshot()}).encode() + b"\n")
                await writer.drain()
        except (ValueError, OSError, TimeoutError, RecursionError):
            pass
        finally:
            writer.close()

    CONTROL.unlink(missing_ok=True)
    server = await asyncio.start_unix_server(handle, path=CONTROL, limit=settings.control_request_max_bytes)
    os.chmod(CONTROL, 0o660)
    async with server:
        await server.serve_forever()


async def run():
    settings = Settings.load()
    CONFIG.unlink(missing_ok=True)
    CONTROL.unlink(missing_ok=True)
    child = await asyncio.create_subprocess_exec(BINARY, "--grpc", "--log-level", "panic",
        stdout=asyncio.subprocess.DEVNULL, stderr=asyncio.subprocess.DEVNULL)
    tasks = []
    channel = None
    try:
        async with asyncio.timeout(settings.startup_timeout_seconds):
            while not CONFIG.is_file():
                if child.returncode is not None:
                    raise RuntimeError("Bridge exited")
                await asyncio.sleep(settings.startup_poll_seconds)
            cfg = json.loads(CONFIG.read_bytes())
            channel = grpc.aio.secure_channel("unix:" + cfg["fileSocketPath"],
                grpc.ssl_channel_credentials(root_certificates=cfg["cert"].encode()),
                options=(("grpc.ssl_target_name_override", "127.0.0.1"),))
            await channel.channel_ready()
            controller = Controller(BridgeStub(channel), (("server-token", cfg["token"]),), Handoff(HOME_DIR, EXPORT, settings), settings)
            with tempfile.TemporaryDirectory(dir=HOME_DIR) as tmp:
                path = Path(tmp) / "client.json"
                nonce = secrets.token_hex(32)
                path.write_text(json.dumps({"token": nonce}))
                echoed = await controller.rpc("CheckTokens", StringValue(value=str(path)))
                if not hmac.compare_digest(echoed.value, nonce):
                    raise RuntimeError("Bridge handshake failed")
            tasks.append(asyncio.create_task(controller.events()))
            await controller.rpc("GuiReady", Empty())
            await controller.rpc("SetIsAutomaticUpdateOn", BoolValue(value=False))
        tasks.extend(asyncio.create_task(task) for task in (
            controller.monitor(), serve_controller(controller), child.wait(), controller.pending_reset.wait()))
        done, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        for task in done:
            task.result()
        raise RuntimeError("Bridge or helper stopped")
    finally:
        CONTROL.unlink(missing_ok=True)
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        if channel is not None:
            await channel.close()
        if child.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                child.terminate()
            try:
                await asyncio.wait_for(child.wait(), settings.shutdown_timeout_seconds)
            except TimeoutError:
                child.kill()
                await child.wait()


async def main():
    telemetry("service_starting")
    task = asyncio.create_task(run())
    for sig in (signal.SIGTERM, signal.SIGINT):
        asyncio.get_running_loop().add_signal_handler(sig, task.cancel)
    try:
        await task
    except asyncio.CancelledError:
        pass
    finally:
        telemetry("service_stopped")


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except Exception:
        # gRPC / filesystem exceptions may contain credentials, paths or account metadata.
        telemetry("service_failed")
        raise SystemExit(1) from None
