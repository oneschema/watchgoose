# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Checks that everything a workflow needs has been decided, and prints it as `name=value` lines
# for `$GITHUB_OUTPUT`.
#
#     python3 scripts/release/config.py release watchgoose-0.1.0
#     python3 scripts/release/config.py site
#
# If something is missing, this lists all of it and fails. In a fork, it only prints
# `official=false`, and the workflows then skip everything else.
# </llm-prose>

import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
CONFIG = "scripts/release/config.toml"
GITHUB = "https://github.com/"
PROGRAM = "watchgoose-cli"


class Checker:
    def __init__(self):
        self.config = tomllib.loads((ROOT / CONFIG).read_text())
        self.workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]
        self.outputs = {}
        self.problems = []

    def require(self, table, key, pattern, output=None):
        value = self.config[table][key]
        if not value:
            self.problems.append(f"`{key}` in [{table}] of {CONFIG} is empty")
        elif not re.fullmatch(pattern, value):
            self.problems.append(f"`{key}` in [{table}] of {CONFIG} is invalid: {value}")
        self.outputs[output or f"{table}-{key}"] = value

    def repository(self):
        url = self.workspace.get("repository", "")
        name = url.removeprefix(GITHUB)
        if not url:
            self.problems.append("`repository` in [workspace.package] of Cargo.toml is missing")
        elif not url.startswith(GITHUB) or not re.fullmatch(r"[\w.-]+/[\w.-]+", name):
            self.problems.append(
                f"`repository` in Cargo.toml isn't {GITHUB}OWNER/NAME: {url}"
            )
        return name

    def site_url(self):
        text = (ROOT / "site/mkdocs.yml").read_text()
        url = re.search(r"^site_url: (\S+)$", text, re.MULTILINE)[1]
        if not re.fullmatch(r"https://\S+/", url):
            self.problems.append(
                f"`site_url` in site/mkdocs.yml isn't an https:// address that ends in a slash: {url}"
            )
        return url

    def site(self):
        self.site_url()
        self.require("site", "cloudflare-project", r"[a-z0-9-]+", "cloudflare-project")

    def release(self, tag):
        version = self.workspace["version"]
        if tag != f"watchgoose-{version}":
            self.problems.append(f"the tag is {tag}, but Cargo.toml has version {version}")
        changelog = (ROOT / "CHANGELOG.md").read_text()
        heading = rf"^## \[{re.escape(version)}\] - \d{{4}}-\d\d-\d\d$"
        if not re.search(heading, changelog, re.MULTILINE):
            self.problems.append(f"CHANGELOG.md has no heading `## [{version}] - YYYY-MM-DD`")
        self.protocol(version)
        self.packages()
        self.outputs["version"] = version
        self.outputs["docs-url"] = self.site_url() + "start/"
        self.require("release-meta", "repository", r"[\w.-]+/[\w.-]+")
        owner, _, name = self.outputs["release-meta-repository"].partition("/")
        self.outputs["release-meta-owner"] = owner
        self.outputs["release-meta-name"] = name
        self.require("release-meta", "base-url", r"https://\S+[^/\s]")
        self.require("bot", "name", r".+")
        self.require("bot", "email", r"\S+@\S+")
        self.require("windows", "signing", r"signpath|none")
        if self.outputs["windows-signing"] == "signpath":
            self.require("windows", "signpath-organization-id", r"[0-9a-f-]{36}", "signpath-organization-id")
            self.require("windows", "signpath-project", r"[\w.-]+", "signpath-project")
        # <llm-prose>
        # Other prereleases, such as `-b.1`, are signed with the test certificate.
        # </llm-prose>
        is_release = re.fullmatch(r"\d+\.\d+\.\d+(-rc\.\d+)?", version)
        self.outputs["signpath-policy"] = "release-signing" if is_release else "test-signing"

    # <llm-prose>
    # Without this, the released programs would say that they're development builds, and programs
    # and daemons from different builds would refuse to work with each other.
    # </llm-prose>
    def protocol(self, version):
        path = "crates/types/versions/src/version.rs"
        text = (ROOT / path).read_text()
        latest = re.search(r"const LATEST: Self = Self::(\w+);", text)[1]
        released = f"const NEWEST_RELEASED: Option<Self> = Some(Self::{latest});"
        if "-" not in version and released not in text:
            self.problems.append(f"`NEWEST_RELEASED` in {path} isn't `Some(Self::{latest})`")

    def packages(self):
        command = ["cargo", "metadata", "--no-deps", "--format-version=1"]
        metadata = json.loads(subprocess.check_output(command, cwd=ROOT))
        # <llm-prose>
        # `publish` is an empty list for `publish = false`, and null if there's no restriction.
        # </llm-prose>
        published = [p for p in metadata["packages"] if p["publish"] != []]
        if PROGRAM not in [p["name"] for p in published]:
            self.problems.append(f"{PROGRAM} has `publish = false`")
        for package in published:
            for key in ["description", "license", "repository"]:
                if not package[key]:
                    self.problems.append(f"the crate {package['name']} has no `{key}`")


def main():
    checker = Checker()
    repository = checker.repository()
    running_in = os.environ.get("GITHUB_REPOSITORY", repository)
    if not checker.problems and running_in.lower() != repository.lower():
        print("official=false")
        print(f"This is {running_in} and not {repository}, so nothing is published.", file=sys.stderr)
        return
    match sys.argv[1:]:
        case ["release", tag]:
            checker.release(tag)
        case ["site"]:
            checker.site()
        case _:
            sys.exit("usage: config.py release TAG | config.py site")
    if checker.problems:
        prefix = "::error::" if "GITHUB_ACTIONS" in os.environ else "error: "
        for problem in checker.problems:
            print(f"{prefix}{problem}", file=sys.stderr)
        sys.exit("Nothing was published. internal-docs/releasing.md says what to set up.")
    for name, value in ({"official": "true"} | checker.outputs).items():
        print(f"{name}={value}")


main()
