"""Architecture policy for local container checks; only Bridge may be emulated."""
import subprocess


def native_platform():
    arch = subprocess.check_output(
        ["docker", "info", "--format", "{{.Architecture}}"], text=True).strip()
    arch = {"aarch64": "arm64", "x86_64": "amd64"}.get(arch, arch)
    if arch not in ("amd64", "arm64"):
        raise SystemExit(f"Unsupported local Docker architecture: {arch}")
    return f"linux/{arch}"


def require_image(image, platform):
    result = subprocess.run(
        ["docker", "image", "inspect", "--platform", platform, "--format",
         "{{.Os}}/{{.Architecture}}", image], capture_output=True, text=True)
    if result.returncode or result.stdout.strip() != platform:
        raise SystemExit(f"Image {image} must be built for {platform}. Rebuild it for this test target.")


def load_images(cluster, directory, images):
    # Export each platform independently: native MCP/fixtures and amd64 Bridge
    # cannot share a single --platform export on an ARM engine.
    for number, (image, platform) in enumerate(images):
        archive = directory / f"image-{number}.tar"
        subprocess.run(["docker", "image", "save", "--platform", platform,
                        "-o", str(archive), image], check=True)
        subprocess.run(["kind", "load", "image-archive", "--name", cluster,
                        str(archive)], check=True)
        archive.unlink()
