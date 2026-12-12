"""Bridge-owned volume directories in the Kubernetes Pod."""
import os
from pathlib import Path
import stat
import tempfile


def prepare(path, group=None):
    mode = 0o700 if group is None else 0o2750
    try:
        info = path.lstat()
    except FileNotFoundError:
        # Publish only after setting permissions. MCP may already be polling.
        with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
            if group is not None:
                os.chown(tmp, -1, group)
            os.chmod(tmp, mode)
            os.rename(tmp, path)
        info = path.lstat()
    if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid()
            or stat.S_IMODE(info.st_mode) != mode
            or (group is not None and info.st_gid != group)):
        raise SystemExit(f"Invalid volume ownership or permissions: {path}")


if __name__ == "__main__":
    prepare(Path("/home/bridge/data"))
    prepare(Path("/run/guided-mail/data"), 10001)
    prepare(Path("/run/bridge-control/data"), 10001)
