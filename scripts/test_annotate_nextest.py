import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class AnnotationTests(unittest.TestCase):
    def report(self, xml=None):
        script = Path(__file__).with_name("annotate_nextest.py").resolve()
        with tempfile.TemporaryDirectory() as directory:
            if xml is not None:
                file = Path(directory, "target/nextest/ci/junit.xml")
                file.parent.mkdir(parents=True)
                file.write_text(xml)
            return subprocess.check_output([sys.executable, script], cwd=directory, text=True)

    def test_non_test_failure_has_no_annotation(self):
        self.assertEqual(self.report(), "")

    def test_only_failures_and_errors_are_annotated_and_output_cannot_add_commands(self):
        report = self.report("""<testsuites><testsuite name="herdr::cli">
            <testcase name="pass"/>
            <testcase name="a::b"><failure type="test failure">panic at x.rs:4
expected 100%&#13;
::warning::extra</failure><system-err>duplicate</system-err></testcase>
            <testcase name="exit"><error message="process exited"/></testcase>
            <testcase name="long"><failure type="test failure"/><system-err>first """ +
            "x" * 5000 + """last</system-err></testcase>
            </testsuite></testsuites>""")
        lines = report.splitlines()
        self.assertEqual(len(lines), 3)
        self.assertEqual(lines[0], "::error::herdr::cli a::b: panic at x.rs:4%0Aexpected 100%25%0D%0A::warning::extra")
        self.assertEqual(lines[1], "::error::herdr::cli exit: process exited")
        self.assertTrue(lines[2].startswith("::error::herdr::cli long: first "))
        self.assertLess(len(lines[2]), 1500)
