"""Publish failed nextest cases without changing the result of the test step."""

from pathlib import Path
import xml.etree.ElementTree as ET


def annotate(report):
    if not report.is_file():
        return  # Compilation or lint failed before nextest ran.
    for suite in ET.parse(report).iter("testsuite"):
        for case in suite.findall("testcase"):
            failure = case.find("failure")
            if failure is None:
                failure = case.find("error")
            if failure is None:
                continue
            detail = (
                failure.text
                or failure.get("message")
                or case.findtext("system-err")
                or case.findtext("system-out")
                or failure.get("type")
                or "test failed"
            )
            message = f"{suite.get('name')} {case.get('name')}: {detail.strip()[:1000]}"
            # Test output is data, even when it contains another workflow command.
            escaped = message.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
            print(f"::error::{escaped}")


if __name__ == "__main__":
    annotate(Path("target/nextest/ci/junit.xml"))
