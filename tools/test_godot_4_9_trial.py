"""The 4.9-dev1 trial stays off the 4.8 pin."""

import io
import json
import os
import unittest
from unittest.mock import patch

import godot_4_9_trial as trial
import godot_template


class Godot49Trial(unittest.TestCase):
    def test_stable_pin_still_matches(self):
        trial.guard_stable()
        self.assertEqual(godot_template.GODOT_VERSION, "4.8")
        self.assertEqual(godot_template.GODOT_TAG, "4.8-stable")
        self.assertEqual(godot_template.key(), json.loads(godot_template.LOCK.read_text())["key"])
        self.assertEqual(trial.trial()["godot"], "4.9-dev1")
        self.assertEqual(trial.trial()["commit_prefix"], "1d0a6fe97")
        self.assertEqual(trial.compare()["godot"], "4.8-stable")

    def test_requested_version_defaults_to_the_lock(self):
        with patch.dict(os.environ, {"GODOT_TRIAL_VERSION": ""}):
            self.assertEqual(trial.requested_version(None), "4.9-dev1")
        self.assertEqual(trial.requested_version("4.9-dev1"), "4.9-dev1")
        with self.assertRaisesRegex(trial.TrialError, "not the trial lock"):
            trial.requested_version("4.8-stable")

    def test_template_directory_defaults_to_the_stable_pin(self):
        with patch.dict(os.environ, {"GODOT_TEMPLATE_VERSION": ""}):
            self.assertEqual(godot_template.template_release_dir(), "4.8.stable")
        with patch.dict(os.environ, {"GODOT_TEMPLATE_VERSION": "4.9.dev1"}):
            self.assertEqual(godot_template.template_release_dir(), "4.9.dev1")
        with patch.dict(os.environ, {"GODOT_TEMPLATE_VERSION": "4.9-dev1"}), \
             patch("sys.stderr", io.StringIO()):
            with self.assertRaises(SystemExit):
                godot_template.template_release_dir()

    def test_editor_version_must_match_the_lock_commit(self):
        spec = trial.trial()
        self.assertIsNone(trial.editor_version_error("4.9.dev1.official.1d0a6fe97\n", spec))
        self.assertIsNone(trial.editor_version_error("4.8.stable.official.6b1d9928d", trial.compare()))
        self.assertIn("commit", trial.editor_version_error("4.9.dev1.official.aaaaaaaaa", spec) or "")
        self.assertIn("4.9.dev1", trial.editor_version_error("4.9.dev2.official.1d0a6fe97", spec) or "")
        self.assertIn("unrecognized", trial.editor_version_error("Godot Engine", spec) or "")

    def test_published_sums_must_match_the_lock(self):
        artifacts = trial.trial()["artifacts"]
        published = {item["name"]: item["sha512"] for item in artifacts.values()}
        self.assertEqual(trial.provenance_errors(published, artifacts), [])
        published = dict(published)
        published[artifacts["export_templates"]["name"]] = "0" * 128
        errors = trial.provenance_errors(published, artifacts)
        self.assertEqual(len(errors), 1)
        self.assertIn("export_templates", errors[0])

    def test_linux_artifact_names_are_the_official_dev1_files(self):
        artifacts = trial.trial()["artifacts"]
        self.assertEqual(artifacts["editor_linux_x86_64"]["name"], "Godot_v4.9-dev1_linux.x86_64.zip")
        self.assertEqual(artifacts["export_templates"]["name"], "Godot_v4.9-dev1_export_templates.tpz")

    def test_size_table(self):
        stable = {
            "linux": {"bytes": 100, "libraries": [{"name": "libsalt_line_godot.so", "bytes": 5, "sha256": "a"}]},
            "template_linux_x86_64_bytes": 70,
        }
        preview = {
            "linux": {"bytes": 110, "libraries": [{"name": "libsalt_line_godot.so", "bytes": 5, "sha256": "a"}]},
            "template_linux_x86_64_bytes": 80,
        }
        rows = dict((label, (left, right, change)) for label, left, right, change in trial.size_rows(stable, preview))
        self.assertEqual(rows["Linux export (engine + pck)"][2], "+10 B")
        self.assertEqual(rows["Official linux_release.x86_64 template"][2], "+10 B")

    def test_import_lines_unique_to_4_9_are_the_ones_that_matter(self):
        stable = ["ERROR: missing texture", "GDExtension loaded"]
        preview = ["ERROR: missing texture", "SCRIPT ERROR: parse at res://godot/new.gd"]
        self.assertEqual(trial.only_in_trial(preview, stable), ["SCRIPT ERROR: parse at res://godot/new.gd"])
        self.assertEqual(
            trial.interesting_lines("noise\nSCRIPT ERROR: bad\nWARNING: verbose import\n"),
            ["SCRIPT ERROR: bad"],
        )

    def test_workflow_is_manual_and_linux_only(self):
        text = (trial.ROOT / ".github" / "workflows" / "godot-4.9-trial.yml").read_text(encoding="utf-8")
        self.assertIn("workflow_dispatch:", text)
        self.assertNotIn("pull_request:", text)
        self.assertNotIn("macos-", text)
        self.assertIn("ubuntu-latest", text)
        self.assertIn("godot_version:", text)
        self.assertIn("4.9-dev1", text)
        self.assertNotIn("GODOT_VERSION:", text)


if __name__ == "__main__":
    unittest.main()
