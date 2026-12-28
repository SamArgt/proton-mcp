"""Install only selected integration dependencies, concurrently with Cargo in CI."""

import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

MAIL = "stalwartlabs/stalwart:v1.4.0@sha256:268bd7156574885e3ef61bda9875a3cf264210461a006930543af978854c1353"
KEYCLOAK = "quay.io/keycloak/keycloak:26.8.4@sha256:787cf57bff6f1b363a17e15bb87e08b9807159c67c22dc643cf794b740157504"
PROXY = (
    "nginx:1.31.11-alpine@sha256:25a0ee122bb000ec1286aa01f6dd34c8e01fb1a2c730e723398c513093cdc2c8"
)


def run(*args):
    subprocess.run(args, cwd=Path(__file__).parent, check=True)


def python():
    run(sys.executable, "-m", "venv", ".venv")
    run(".venv/bin/pip", "install", "--disable-pip-version-check", "-r", "requirements.txt")


def javascript(browser):
    run("npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
    if browser:
        run("npx", "--no-install", "playwright", "install", "chromium", "--only-shell")


if __name__ == "__main__":
    suites = set(sys.argv[1:])
    with ThreadPoolExecutor(max_workers=5) as pool:
        tasks = [pool.submit(python)]
        if suites & {"dashboard", "sdk"}:
            tasks.append(pool.submit(javascript, "dashboard" in suites))
        if suites & {"mail", "oauth", "sdk"}:
            images = [MAIL, PROXY]
            if "oauth" in suites:
                images.append(KEYCLOAK)
            for image in images:
                tasks.append(pool.submit(run, "docker", "pull", "--quiet", image))
        for task in tasks:
            task.result()
