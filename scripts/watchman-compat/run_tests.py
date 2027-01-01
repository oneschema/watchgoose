# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Runs Watchman's own tests against watchgoose, including the Node.js ones, because
# `test_nodejs.py` wraps each one in a Python test. `scripts/watchman-compat.sh` sets up the work
# directory, and then calls this script.
#
# We can't use Watchman's test runner, `runtests.py`, which still uses old import paths for the
# test library. So this script discovers the tests and runs them, by running itself in subprocesses:
#
# 1. with `--list`, to get the test names, since importing the tests needs `PYTHONPATH` set
# 2. with `--run-one` for each test, so that a hang or a daemon crash only affects that test
# </llm-prose>

import argparse
import asyncio
import concurrent.futures
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path

TEST_DIRS = {
    "integration": "watchman/integration",
    "python": "watchman/python/tests",
    "async": "watchman/test/async",
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--work-dir", type=Path, required=True)
    parser.add_argument("--expected-failures", type=Path)
    parser.add_argument("--jobs", type=int, default=16)
    parser.add_argument("--timeout-secs", type=int, default=300)
    parser.add_argument("--verbose", action="store_true")
    parser.add_argument("--run-one", nargs=2, metavar=("SUITE", "TEST"))
    parser.add_argument("--list", action="store_true")
    parser.add_argument("filters", nargs="*")
    args = parser.parse_args()
    if args.run_one:
        run_one(*args.run_one)
    elif args.list:
        list_tests()
    elif args.expected_failures is None:
        parser.error("--expected-failures is needed to run the tests")
    else:
        sys.exit(run_all(args))


def load_suites():
    src = Path(os.environ["WATCHMAN_SRC_DIR"]).parent
    for suite, path in TEST_DIRS.items():
        directory = src / path
        if not directory.is_dir():
            sys.exit(f"error: {directory} is missing, so the {suite} tests can't run")
        # <llm-prose>
        # The integration tests are part of the `watchman` package, so they're loaded with fully
        # qualified names such as `watchman.integration.test_since`. `test/async` has no
        # `__init__.py`, and its modules import each other by unqualified names, so it has to be its
        # own top-level directory.
        # </llm-prose>
        if suite != "integration":
            sys.path.insert(0, str(directory))
        pattern = "test*.py"
        top = src if suite == "integration" else directory
        loader = unittest.TestLoader()
        for test in flatten(loader.discover(str(directory), pattern, str(top))):
            yield suite, test


def flatten(suite):
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            yield from flatten(test)
        else:
            yield test


def list_tests():
    for suite, test in load_suites():
        print(json.dumps([suite, test.id()]))


class Result(unittest.TestResult):
    def __init__(self):
        super().__init__()
        self.messages = []

    def addFailure(self, test, err):
        super().addFailure(test, err)
        self.messages.append(str(err[1]))

    def addSubTest(self, test, subtest, err):
        super().addSubTest(test, subtest, err)
        if err is not None:
            self.messages.append(str(err[1]))


def run_one(suite, test_id):
    # <llm-prose>
    # Watchman's asyncio tests call `asyncio.get_event_loop`, which raises on Python 3.14 and later
    # unless an event loop has been set.
    # </llm-prose>
    asyncio.set_event_loop(asyncio.new_event_loop())
    result = Result()
    found = [t for s, t in load_suites() if s == suite and t.id() == test_id]
    if len(found) != 1:
        sys.exit(f"{len(found)} tests are named {test_id}")
    found[0].run(result)
    tracebacks = "\n".join(text for _, text in result.errors + result.failures)
    if result.errors:
        outcome = {"status": "error", "detail": tracebacks}
    elif result.failures:
        outcome = {"status": "failed", "detail": tracebacks}
    elif result.skipped:
        outcome = {"status": "skipped", "detail": result.skipped[0][1]}
    elif result.testsRun != 1:
        outcome = {"status": "error", "detail": "the test didn't run"}
    else:
        outcome = {"status": "passed", "detail": ""}
    outcome["messages"] = result.messages
    Path(os.environ["COMPAT_OUTCOME"]).write_text(json.dumps(outcome))


def environment(work_dir, temp_dir):
    src = work_dir / "src" / "watchman"
    # <llm-prose>
    # Tests must not talk to the user's own daemon, or pick up the user's settings. So we drop
    # variables such as `WATCHMAN_SOCK`, which points clients at a daemon, and `XDG_STATE_HOME`,
    # which moves watchgoose's socket. The empty home directory hides the user's `config.toml`.
    # </llm-prose>
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith("WATCHMAN_") and not key.startswith("XDG_")
    }
    home = temp_dir / "home"
    home.mkdir()
    env.update(
        {
            "HGUSER": "John Smith <smith@example.com>",
            "HOME": str(home),
            "NOSCMLOG": "1",
            "PATH": f"{work_dir / 'bin'}{os.pathsep}{env['PATH']}",
            "PYTHONPATH": f"{src / 'python'}{os.pathsep}{src.parent}",
            "PYWATCHMAN_PATH": str(src / "python"),
            "TMPDIR": str(temp_dir),
            "WATCHMAN_BINARY": str(work_dir / "bin" / "watchman"),
            "WATCHMAN_EMPTY_ENV_VAR": "",
            "WATCHMAN_ENABLE_EDEN_SUPPORT": "0",
            "WATCHMAN_NO_SPAWN": "1",
            "WATCHMAN_SRC_DIR": str(src),
            "npm_config_cache": str(work_dir / "npm-cache"),
        }
    )
    return env


class RunningTests:
    """Knows the process and the temporary directory of each running test."""

    def __init__(self):
        self.lock = threading.Lock()
        self.processes = {}
        self.is_over = False

    def start(self, temp_dir, command, **options):
        with self.lock:
            if self.is_over:
                raise RuntimeError("the run was interrupted")
            process = subprocess.Popen(command, start_new_session=True, **options)
            self.processes[temp_dir] = process
        return process

    def stop(self, temp_dir):
        with self.lock:
            process = self.processes.pop(temp_dir, None)
        if process is not None:
            stop_processes(process, temp_dir)

    def stop_all(self):
        with self.lock:
            self.is_over = True
            temp_dirs = list(self.processes)
        for temp_dir in temp_dirs:
            self.stop(temp_dir)


def stop_processes(process, temp_dir):
    # <llm-prose>
    # Watchman's test library normally starts daemons as child processes, so they're in the test's
    # process group. We kill that first, so that nothing in it can start another daemon.
    # </llm-prose>
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    # <llm-prose>
    # A daemon that a `watchman` command starts calls `setsid`, and leaves the group.
    # `test_failingSpawner`, for example, expects that none starts, so it doesn't stop ours. All
    # paths in a daemon's arguments are in the test's own directory.
    # </llm-prose>
    listing = subprocess.run(
        ["ps", "-A", "-ww", "-o", "pid=", "-o", "args="], stdout=subprocess.PIPE, check=True
    )
    for line in listing.stdout.decode(errors="replace").splitlines():
        pid, _, args = line.strip().partition(" ")
        if f"{temp_dir}/" in args:
            try:
                os.kill(int(pid), signal.SIGKILL)
            except ProcessLookupError:
                pass


def spawn_and_wait(args, running, suite, test_id):
    # <llm-prose>
    # The tests create Unix sockets under `temp_dir`, and a Unix socket path is limited to about
    # 100 bytes. So we create `temp_dir` in a directory called `t`, with no prefix.
    # </llm-prose>
    base = args.work_dir / "t"
    base.mkdir(exist_ok=True)
    temp_dir = Path(tempfile.mkdtemp(prefix="", dir=base))
    outcome_path = temp_dir / "outcome.json"
    env = environment(args.work_dir, temp_dir)
    env["COMPAT_OUTCOME"] = str(outcome_path)
    command = [sys.executable, __file__, "--work-dir", str(args.work_dir)]
    command += ["--run-one", suite, test_id]
    with open(temp_dir / "output", "w+b") as output:
        process = running.start(
            temp_dir,
            command,
            cwd=env["WATCHMAN_SRC_DIR"],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        try:
            process.wait(timeout=args.timeout_secs)
            timed_out = False
        except subprocess.TimeoutExpired:
            timed_out = True
        running.stop(temp_dir)
        process.wait()
        output.seek(0)
        text = output.read().decode(errors="replace")
    if timed_out:
        detail = f"timed out after {args.timeout_secs}s"
        outcome = {"status": "timed out", "detail": detail, "messages": []}
    elif process.returncode == 0 and outcome_path.exists():
        outcome = json.loads(outcome_path.read_text())
    else:
        detail = f"exited with {process.returncode}, and without a result"
        if outcome_path.exists():
            detail = f"exited with {process.returncode} after the test"
        outcome = {"status": "crashed", "detail": detail, "messages": []}
    make_writable_and_remove(temp_dir)
    return outcome, text


def make_writable_and_remove(directory):
    # <llm-prose>
    # Some tests remove a directory's permissions and don't always restore them, which would make
    # `rmtree` fail. `os.walk` is top-down, so we `chmod` each directory before the walk lists it.
    # </llm-prose>
    for path, names, _ in os.walk(directory):
        for name in names:
            child = os.path.join(path, name)
            if not os.path.islink(child):
                os.chmod(child, 0o700)
    shutil.rmtree(directory, ignore_errors=True)


class ExpectedFailure:
    def __init__(self, when, tests, reason, message=None):
        if when not in ("always", "sometimes", "not run"):
            raise ValueError(f"`when` can't be {when!r}")
        if (message is None) != (when == "not run"):
            raise ValueError("`message` is for tests that run, and they need one")
        self.when = when
        self.tests = re.compile(tests)
        self.reason = " ".join(reason.split())
        self.message = None if message is None else re.compile(message)

    def explains(self, outcome):
        # <llm-prose>
        # Only a failed assertion can be expected. A daemon that hangs or crashes leads to one of
        # the other kinds of failures.
        # </llm-prose>
        return (
            outcome["status"] == "failed"
            and self.message is not None
            and all(map(self.message.search, outcome["messages"]))
        )


def read_expected_failures(path):
    expected = []
    for entry in tomllib.loads(path.read_text())["test"]:
        try:
            expected.append(ExpectedFailure(**entry))
        except (TypeError, ValueError, re.error) as error:
            sys.exit(f"error: this entry in {path} is invalid: {entry}: {error}")
    return expected


def missing_from_environment(label):
    # <llm-prose>
    # These tests change the socket's group to one of the user's supplementary groups, and skip
    # themselves if the user has none. In a container, the user can appear to have a supplementary
    # group that `chown` rejects. The tests then fail against any daemon, so we skip them.
    # </llm-prose>
    needs_group = [
        "test_custom_sock_group",
        "test_sock_access_group_change",
        "test_user_previously_in_sock_group",
    ]
    if any(label.endswith(name) for name in needs_group):
        # <llm-prose>
        # A container often maps only some of the host's group IDs. All the user's unmapped groups
        # show up as one placeholder ID, the _overflow GID_, and `chown` to it fails.
        # </llm-prose>
        overflow_gid = Path("/proc/sys/kernel/overflowgid")
        others = set(os.getgroups()) - {os.getgid(), os.getegid()}
        if overflow_gid.exists() and others == {int(overflow_gid.read_text())}:
            return "the user has no second group that exists in this container"
    return None


def run_all(args):
    args.work_dir = args.work_dir.resolve()
    expected = read_expected_failures(args.expected_failures)
    with tempfile.TemporaryDirectory(dir=args.work_dir) as temp_dir:
        listing = subprocess.run(
            [sys.executable, __file__, "--work-dir", str(args.work_dir), "--list"],
            env=environment(args.work_dir, Path(temp_dir)),
            stdout=subprocess.PIPE,
        )
    if listing.returncode != 0:
        sys.exit("error: the tests can't be listed")
    tests = [json.loads(line) for line in listing.stdout.splitlines()]
    tests = [
        (suite, name)
        for suite, name in tests
        if not args.filters or any(f in f"{suite}.{name}" for f in args.filters)
    ]
    if not tests:
        sys.exit("error: no tests match")

    # <llm-prose>
    # An expected failure that matches no test, for example because Watchman renamed the test, is
    # an error, so that its entry doesn't stay in the file unnoticed. With a filter, most entries
    # match nothing, so we don't check.
    # </llm-prose>
    labels = [f"{suite}.{name}" for suite, name in tests]
    stale = [e.tests.pattern for e in expected if not any(map(e.tests.fullmatch, labels))]
    if stale and not args.filters:
        sys.exit(
            f"error: these patterns in {args.expected_failures} match no test: {stale}"
        )

    results = {}
    for suite, name in list(tests):
        label = f"{suite}.{name}"
        not_run = (e.reason for e in expected if e.when == "not run" and e.tests.fullmatch(label))
        reason = missing_from_environment(label) or next(not_run, None)
        if reason is not None:
            results[label] = ("skipped", reason)
            tests.remove((suite, name))
    # <llm-prose>
    # The tests have sessions of their own, so Ctrl-C doesn't reach them, and we stop them. By
    # default, SIGTERM and SIGHUP would end this script without running the `except` below.
    # </llm-prose>
    for number in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, lambda number, _: sys.exit(128 + number))
    running = RunningTests()
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        try:
            return run_in_pool(pool, args, running, tests, expected, results)
        except BaseException:
            pool.shutdown(wait=False, cancel_futures=True)
            running.stop_all()
            raise


def run_in_pool(pool, args, running, tests, expected, results):
    futures = {
        pool.submit(spawn_and_wait, args, running, suite, name): (suite, name)
        for suite, name in tests
    }
    for future in concurrent.futures.as_completed(futures):
        suite, name = futures[future]
        outcome, output = future.result()
        status, detail = outcome["status"], outcome["detail"]
        label = f"{suite}.{name}"
        known = next((e for e in expected if e.tests.fullmatch(label)), None)
        if known is not None and known.explains(outcome):
            status = "expected failure"
            detail = "\n".join(outcome["messages"])
        elif known is not None and status == "failed":
            detail += f"\nThis failure was expected to match {known.message.pattern!r}"
        elif known is not None and status == "passed" and known.when == "always":
            status = "unexpected pass"
        results[label] = (status, known.reason if status == "expected failure" else detail)
        print(f"{status:>16}  {label}", flush=True)
        if status not in ("passed", "skipped"):
            print(detail)
            if args.verbose:
                print(output)

    print()
    counts = {}
    for label, (status, detail) in sorted(results.items()):
        counts[status] = counts.get(status, 0) + 1
        if status != "passed":
            last_line = detail.strip().splitlines()[-1] if detail.strip() else ""
            print(f"{status}: {label}: {last_line}")
    print(", ".join(f"{count} {status}" for status, count in sorted(counts.items())))
    return 0 if counts.keys() <= {"passed", "skipped", "expected failure"} else 1


if __name__ == "__main__":
    main()
