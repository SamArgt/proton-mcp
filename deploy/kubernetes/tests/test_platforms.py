"""Keep local checks native while importing Bridge's separate amd64 variant."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from platforms import load_images, native_platform, require_image


class PlatformTests(unittest.TestCase):
    def test_native_target_comes_from_docker_engine(self):
        for reported, expected in (("aarch64", "linux/arm64"), ("arm64", "linux/arm64"),
                                   ("x86_64", "linux/amd64"), ("amd64", "linux/amd64")):
            with self.subTest(reported=reported), patch("platforms.subprocess.check_output", return_value=reported):
                self.assertEqual(native_platform(), expected)
        with patch("platforms.subprocess.check_output", return_value="unsupported"), self.assertRaises(SystemExit):
            native_platform()

    def test_mismatched_or_missing_image_is_rejected_before_launch(self):
        for status, actual in ((0, "linux/amd64\n"), (1, "")):
            result = subprocess.CompletedProcess([], status, stdout=actual)
            with patch("platforms.subprocess.run", return_value=result) as command:
                with self.assertRaisesRegex(SystemExit, "must be built for linux/arm64"):
                    require_image("proton-mcp:local", "linux/arm64")
                self.assertEqual(command.call_count, 1)
        with patch("platforms.subprocess.run", return_value=subprocess.CompletedProcess([], 0, stdout="linux/arm64\n")):
            require_image("proton-mcp:local", "linux/arm64")

    def test_mixed_images_are_imported_with_their_own_platforms(self):
        expected = {"mcp:local": "linux/arm64", "bridge:local": "linux/amd64", "fixtures:local": "linux/arm64"}
        imported = []
        def command(args, **_):
            if args[:3] == ["docker", "image", "save"]:
                image = args[-1]
                self.assertEqual(args[args.index("--platform") + 1], expected[image])
                Path(args[args.index("-o") + 1]).write_text(image)
            else:
                self.assertEqual(args[:3], ["kind", "load", "image-archive"])
                imported.append(Path(args[-1]).read_text())
        with tempfile.TemporaryDirectory() as directory, patch("platforms.subprocess.run", side_effect=command):
            load_images("synthetic-cluster", Path(directory), list(expected.items()))
            self.assertEqual(imported, list(expected))
            self.assertEqual(list(Path(directory).iterdir()), [])


if __name__ == "__main__":
    unittest.main()
