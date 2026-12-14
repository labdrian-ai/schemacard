"""Tests for the commit-msg hook: run `python3 .githooks/test_commit_msg.py`."""

import os
import subprocess
import sys
import tempfile
import unittest

HOOK = os.path.join(os.path.dirname(os.path.abspath(__file__)), "commit-msg")


def run(message: str) -> int:
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
        f.write(message)
        path = f.name
    try:
        return subprocess.run(
            [sys.executable, HOOK, path], capture_output=True
        ).returncode
    finally:
        os.unlink(path)


class CommitMsg(unittest.TestCase):
    def test_risk_none_is_accepted(self):
        self.assertEqual(run("docs: a page\n\nRisk: none\n"), 0)

    def test_risk_numbers_are_accepted(self):
        self.assertEqual(run("fix: a bug\n\nBody line.\n\nRisk: 2,3\n"), 0)
        self.assertEqual(run("fix: a bug\n\nRisk: 1\n"), 0)

    def test_no_trailer_is_refused(self):
        self.assertNotEqual(run("chore: the review records\n"), 0)

    def test_risk_outside_the_last_block_is_refused(self):
        self.assertNotEqual(run("fix: x\n\nRisk: none\n\nA closing paragraph.\n"), 0)

    def test_a_bad_value_is_refused(self):
        self.assertNotEqual(run("fix: x\n\nRisk: maybe\n"), 0)
        self.assertNotEqual(run("fix: x\n\nRisk: 7\n"), 0)
        self.assertNotEqual(run("fix: x\n\nRisk:\n"), 0)

    def test_comment_lines_are_ignored(self):
        msg = "fix: x\n\nRisk: none\n\n# Please enter the commit message\n# Lines starting with '#'\n"
        self.assertEqual(run(msg), 0)

    def test_other_trailers_may_share_the_block(self):
        self.assertEqual(run("fix: x\n\nRefs: web-ui\nRisk: 2\n"), 0)


if __name__ == "__main__":
    unittest.main()
