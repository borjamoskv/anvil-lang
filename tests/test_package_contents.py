"""Check the real Cargo file list or a saved list piped to this script."""

import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REQUIRED = {
    "Cargo.toml", "README.md", "LICENSE", "SOVEREIGN_LICENSE.md",
    "src/main.rs", "src/core/grammar.pest", "frontend/index.html",
}
MAIL = {
    "check_mail.scpt", "inbound_sentinel.py", "run_sentinel.sh", "send_report.py",
    "sentinel.sb", "tools/create_super_mail.py", "tools/mail_sentinel.py",
    "tools/send_via_api.py",
}


def check_contents(paths: set[str]) -> None:
    unexpected = MAIL & paths | {p for p in paths if p.startswith("agents-archi-mvp/")}
    missing = REQUIRED - paths
    if missing or unexpected:
        raise ValueError(f"Missing files {sorted(missing)}, unexpected files {sorted(unexpected)}")


class PackageChecks(unittest.TestCase):
    def test_both_licensing_documents_and_build_inputs_survive(self) -> None:
        check_contents(REQUIRED)

    def test_incomplete_archives_fail(self) -> None:
        for path in REQUIRED:
            with self.subTest(path=path), self.assertRaises(ValueError):
                check_contents(REQUIRED - {path})

    def test_archives_containing_mail_or_other_projects_fail(self) -> None:
        for path in MAIL | {"agents-archi-mvp/api/main.py"}:
            with self.subTest(path=path), self.assertRaises(ValueError):
                check_contents(REQUIRED | {path})

    def test_cargo_file_list(self) -> None:
        names = subprocess.check_output(
            ["cargo", "package", "--list", "--allow-dirty", "--offline"],
            cwd=ROOT, text=True,
        )
        check_contents(set(names.splitlines()))


if __name__ == "__main__":
    if sys.argv[1:] == ["--stdin"]:
        check_contents(set(sys.stdin.read().splitlines()))
    else:
        unittest.main()
