"""Prints the version x.y.z that a build of the checked-out commit gets.

    python packaging/release_version.py

pyproject.toml holds the version of the last major or minor change. The commit
that sets it is released as that version, and each later commit on main that
changes more than documentation and .github adds one to z. Counting commits
instead of looking up the last release gives merges close together different
versions. Needs the full git history.
"""

import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).parent.parent
# The same files as paths-ignore of the push trigger in .github/workflows/release.yml.
NO_RELEASE = (":(exclude)*.md", ":(exclude)LICENSE", ":(exclude).github")


def release_version(root: Path) -> str:
    def git(*args: str) -> str:
        return subprocess.run(["git", *args], cwd=root, check=True, capture_output=True, text=True).stdout.strip()

    if git("rev-parse", "--is-shallow-repository") == "true":
        raise SystemExit("The version is counted from the git history: fetch all of it first.")
    text = (root / "pyproject.toml").read_text(encoding="utf-8")
    found = re.search(r'^version = "(\d+)\.(\d+)\.(\d+)"', text, re.MULTILINE)
    if not found:
        raise SystemExit("pyproject.toml needs a version such as 0.1.0.")
    x, y, z = map(int, found.groups())
    # --first-parent: a merge counts once, however many commits it brings.
    set_in = git("log", "--first-parent", "-1", "--format=%H", '-G^version = "', "--", "pyproject.toml")
    later = git("rev-list", "--count", "--first-parent", f"{set_in}..HEAD", "--", ".", *NO_RELEASE)
    return f"{x}.{y}.{z + int(later)}"


if __name__ == "__main__":
    print(release_version(ROOT))
