# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Runs all tests for a release, and says which families of tests really ran.
#
# A test that can't do its work here, for example because jj isn't installed, prints a line that
# starts with `skipped: ` and passes. `cargo nextest run` then looks the same as if it had run. This
# script fails if every test of a family that `families.toml` requires on this system was skipped,
# is missing, or was never started. It also fails if a regex there matches no test at all, because
# then a test was probably renamed.
#
# Arguments are passed on to `cargo nextest run`.
# </llm-prose>

import re
import subprocess
import sys
import tomllib
import xml.etree.ElementTree as ElementTree
from pathlib import Path

HERE = Path(__file__).resolve().parent
SYSTEMS = {"linux": "linux", "darwin": "macos", "sunos": "illumos", "win32": "windows"}
# <llm-prose>
# nextest always writes it here, also if `CARGO_TARGET_DIR` is set.
# </llm-prose>
JUNIT = HERE.parent.parent / "target" / "nextest" / "release" / "junit.xml"
SKIPPED = re.compile(r"^skipped: (.*)$", re.MULTILINE)


def main():
    if sys.argv[1:2] == ["--report"]:
        families, junit = map(Path, sys.argv[2:])
        sys.exit(report(families, junit))
    # <llm-prose>
    # If nextest doesn't get as far as writing a report, we mustn't read the one from last time.
    # </llm-prose>
    JUNIT.unlink(missing_ok=True)
    command = ["cargo", "nextest", "run", "--workspace", "--profile=release", "--run-ignored=all"]
    tests = subprocess.run(command + sys.argv[1:], cwd=HERE)
    if not JUNIT.exists():
        sys.exit("error: nextest wrote no report")
    is_incomplete = report(HERE / "families.toml", JUNIT)
    sys.exit(tests.returncode or is_incomplete)


def report(families, junit):
    system = SYSTEMS[sys.platform]
    ran, skipped = [], {}
    for suite in ElementTree.parse(junit).getroot().iter("testsuite"):
        for case in suite.iter("testcase"):
            name = f"{suite.get('name')} {case.get('name')}"
            by_test = SKIPPED.search(case.findtext("system-out", default=""))
            by_nextest = case.find("skipped")
            if by_test is not None:
                skipped[name] = by_test[1]
            elif by_nextest is not None:
                skipped[name] = by_nextest.get("message", "nextest gave no reason")
            else:
                ran.append(name)
    print()
    errors = []
    for family in tomllib.loads(families.read_text())["family"]:
        if system not in family["systems"]:
            continue
        patterns = [re.compile(pattern) for pattern in family["tests"]]
        count = sum(1 for name in ran if any(p.search(name) for p in patterns))
        left_out = sum(1 for name in skipped if any(p.search(name) for p in patterns))
        print(f"{family['name']}: {count} tests ran, {left_out} were skipped")
        if count == 0:
            errors.append(f"no test ran for: {family['name']}")
        for pattern in patterns:
            if not any(map(pattern.search, [*ran, *skipped])):
                errors.append(f"no test of {family['name']} matches {pattern.pattern}")
    for name, reason in sorted(skipped.items()):
        print(f"skipped: {name}: {reason}")
    print(f"{len(ran)} tests ran, {len(skipped)} were skipped")
    for error in errors:
        print(f"error: {error}")
    return 1 if errors else 0


if __name__ == "__main__":
    main()
