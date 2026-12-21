"""Publish a complete MCP mailbox snapshot under the wrapper volume lock."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
from settings import Settings


class RecoveryRequired(Exception):
    """Fixed, non-sensitive message for the status page."""


def write_file(path, data, mode):
    with path.open("xb") as file:
        os.fchmod(file.fileno(), mode)
        file.write(data)
        file.flush()
        os.fsync(file.fileno())


class Handoff:
    def __init__(self, home, output, settings=None):
        self.settings = settings or Settings()
        version = Path(__file__).with_name("bridge-version")
        self.bridge_version = version.read_text().strip() if version.is_file() else None
        self.output = output
        self.current = output / "current"
        self.binding_path = home / ".proton-mcp-owner.json"
        self.binding = (json.loads(self.binding_path.read_bytes())
                        if self.binding_path.exists() else None)
        if self.current.is_symlink() and self.binding is None:
            raise RecoveryRequired("conflict")

    def publish(self, user, port, cert, smtp_port):
        if not user.id or not user.addresses or not user.password or not 0 < port < 65536 or not 0 < smtp_port < 65536:
            raise RecoveryRequired("settings")
        address = user.addresses[0]
        password = user.password.decode("ascii")
        if any(len(s.encode()) > self.settings.credential_field_bytes or any(ord(c) < 32 for c in s)
               for s in (address, password)):
            raise RecoveryRequired("settings")
        owner_hash = hashlib.sha256(user.id.encode()).hexdigest()
        pin = hashlib.sha256(cert).hexdigest()
        if self.binding:
            if self.binding["owner"] != user.id:
                raise RecoveryRequired("conflict")
            if self.binding["pin"] != pin:
                raise RecoveryRequired("pin")
        else:
            binding = {"owner": user.id, "pin": pin, "login": [user.username, *user.addresses]}
            tmp = self.binding_path.with_suffix(".tmp")
            tmp.unlink(missing_ok=True)
            write_file(tmp, json.dumps(binding).encode(), 0o600)
            os.replace(tmp, self.binding_path)
            self.binding = binding
        files = {
            "cert.pem": cert,
            "credential.toml": (f"username = {json.dumps(address, ensure_ascii=False)}\n"
                                f"password = {json.dumps(password)}\n").encode(),
            "mailbox.json": json.dumps({
                "owner_hash": owner_hash, "port": port, "smtp_port": smtp_port,
                "sender": address, "bridge_version": self.bridge_version,
            }).encode(),
        }
        old = None
        if self.current.is_symlink():
            name = os.readlink(self.current)
            if Path(name).name != name or not name.startswith("mail-"):
                raise RecoveryRequired("conflict")
            old = self.output / name
            if json.loads((old / "mailbox.json").read_bytes())["owner_hash"] != owner_hash:
                raise RecoveryRequired("conflict")
            if (old / "cert.pem").read_bytes() != cert:
                raise RecoveryRequired("pin")
            if all((old / name).read_bytes() == value for name, value in files.items()):
                return
        stage = Path(tempfile.mkdtemp(dir=self.output, prefix="mail-"))
        link = self.output / ".next"
        try:
            for name, value in files.items():
                write_file(stage / name, value, 0o640)
            # Directories and files inherit the MCP reader group from the setgid volume.
            os.chmod(stage, 0o2750)
            link.unlink(missing_ok=True)
            link.symlink_to(stage.name)
            os.replace(link, self.current)
        except BaseException:
            shutil.rmtree(stage)
            raise
        if old is not None:
            shutil.rmtree(old)
