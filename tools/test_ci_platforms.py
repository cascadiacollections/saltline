"""Guard platform selection and the determinism artifact contract."""
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

from ci_platforms import needs_apple, plan


class PlatformTests(unittest.TestCase):
    def test_gameplay_and_docs_defer_apple_to_main(self):
        self.assertFalse(needs_apple(["crates/salt-line-sim/src/world.rs", "godot/game.gd", "README.md"]))

    def test_build_and_apple_changes_require_apple(self):
        for path in ["Cargo.lock", "crates/salt-line-godot/Cargo.toml",
                     ".github/workflows/ci.yml", "tools/ci_platforms.py",
                     "export_presets.cfg", "crates/salt-line-godot/src/ios.rs"]:
            with self.subTest(path=path):
                self.assertTrue(needs_apple([path]))

    def test_rename_out_of_apple_path_still_selects_apple(self):
        script = Path(__file__).with_name("ci_platforms.py").resolve()
        with TemporaryDirectory() as directory:
            repo = Path(directory)

            def git(*args):
                return subprocess.check_output([
                    "git", "-c", "user.name=Platform Tests",
                    "-c", "user.email=tests@example.com", "-c", "commit.gpgsign=false",
                    "-c", "core.hooksPath=/dev/null", *args,
                ], cwd=repo, text=True).strip()

            git("init", "-q")
            (repo / "ios.gd").write_text("extends Node\n", encoding="utf-8")
            git("add", "ios.gd")
            git("commit", "-qm", "Add Apple script")
            base = git("rev-parse", "HEAD")
            git("mv", "ios.gd", "game.gd")
            git("commit", "-qm", "Rename to a generic path")
            output = repo / "outputs"
            env = dict(os.environ, EVENT="pull_request", BASE_SHA=base,
                       HEAD_SHA=git("rev-parse", "HEAD"), GITHUB_OUTPUT=str(output),
                       GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="diff.renames",
                       GIT_CONFIG_VALUE_0="true")
            subprocess.run([sys.executable, str(script)], cwd=repo, env=env,
                           check=True, capture_output=True)
            self.assertIn("apple=true", output.read_text(encoding="utf-8").splitlines())

    def test_matrix_matches_required_digest_count(self):
        for apple in (False, True):
            outputs = plan(apple)
            sim = json.loads(outputs["sim"])
            playable = json.loads(outputs["playable"])
            self.assertEqual("macos-latest" in sim, apple)
            self.assertEqual(any(p["os"] == "macos-latest" for p in playable), apple)
            self.assertEqual(int(outputs["digests"]), len(sim) + 1 + int(apple))
            self.assertEqual(len(playable), 3 + int(apple))


if __name__ == "__main__":
    unittest.main()
