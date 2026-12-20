"""Install only selected integration dependencies, concurrently with Cargo in CI."""

import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

MAIL = "stalwartlabs/stalwart:v0.15.5@sha256:dcf575db2d53d9ef86d6ced8abe4ba491984659a0f8862cc6079ee7b41c3c568"
KEYCLOAK = "quay.io/keycloak/keycloak:26.4.7@sha256:9409c59bdfb65dbffa20b11e6f18b8abb9281d480c7ca402f51ed3d5977e6007"
PROXY = (
    "nginx:1.28.0-alpine@sha256:30f1c0d78e0ad60901648be663a710bdadf19e4c10ac6782c235200619158284"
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
