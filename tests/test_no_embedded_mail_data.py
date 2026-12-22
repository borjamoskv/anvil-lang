"""Reject personal addresses and Gmail app passwords in tracked files."""

import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OWNER = {"borjamoskv@gmail.com", "moskvtoken@gmail.com"}
ADDRESS = re.compile(r"[\w.+-]+@(?:gmail|yahoo|hotmail|outlook)\.[a-z]{2,}", re.I)
APP_PASSWORD = re.compile(r"""["'](?!xxxx)[a-z]{4}(?: [a-z]{4}){3}["']""")


def findings(text: str) -> list[str]:
    kinds = []
    if any(match.lower() not in OWNER for match in ADDRESS.findall(text)):
        kinds.append("personal address")
    if APP_PASSWORD.search(text):
        kinds.append("app password")
    return kinds


class MailDataChecks(unittest.TestCase):
    def test_third_party_address_is_reported(self) -> None:
        self.assertEqual(findings("someone" + "@gmail.com"), ["personal address"])

    def test_app_password_is_reported(self) -> None:
        self.assertEqual(findings('"' + " ".join(["abcd"] * 4) + '"'), ["app password"])

    def test_tracked_files_contain_no_mail_data(self) -> None:
        names = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT, text=True)
        bad = {}
        for name in filter(None, names.split("\0")):
            path = ROOT / name
            if path.is_file():
                found = findings(path.read_text(encoding="utf-8", errors="ignore"))
                if found:
                    bad[name] = found
        self.assertEqual(bad, {})


if __name__ == "__main__":
    unittest.main()
