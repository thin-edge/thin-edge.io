#!/usr/bin/env python3
"""Remove development packages from the thin-edge.io Cloudsmith repositories.

Packages are grouped by the commit they were built from, which every package
format carries in its version, e.g.

    2.1.2~44+gd46aba4       (deb)
    2.1.2~44+gd46aba4-1     (rpm)
    2.1.2_rc44+gd46aba4-r0  (apk)
    2.1.2-rc44+gd46aba4     (raw)

so all formats of a version are kept or removed together.
A commit's age is the upload time of its newest package.
Official releases (versions without a commit id, e.g. 2.0.0) are never removed.

Which commits are removed is controlled by --keep and --max-age:
  * --keep only: remove all but the N most recently uploaded commits
  * --max-age only: remove commits uploaded more than DAYS days ago
  * both: remove commits which are outside the N most recent AND older than DAYS days
  * neither: same as --keep 50

The repositories are listed once, then the removal is shown and confirmed
before anything is deleted. Use --yes to skip the confirmation (e.g. in CI).

Env:
    PUBLISH_TOKEN   Cloudsmith API key. Required to delete packages; optional for --dry-run.

Only the Python standard library is used, so no virtual environment is needed.
"""

import argparse
import datetime
import os
import re
import sys
import time
from collections import defaultdict
from dataclasses import dataclass
from typing import Dict, Iterable, List, Optional, Sequence, Tuple

from cloudsmith_api import DEFAULT_OWNER
from cloudsmith_api import CloudsmithClient
from cloudsmith_api import PackageRef
from cloudsmith_api import argument_parser
from cloudsmith_api import format_duration
from cloudsmith_api import non_negative_int
from cloudsmith_api import print_failures
from cloudsmith_api import run_bulk_action
from cloudsmith_api import run_main

DEFAULT_REPOSITORIES = ("tedge-main", "tedge-main-armv6")
DEFAULT_KEEP = 50

# The commit id follows a "+", and is optionally followed by a package release suffix ("-1", "-r0")
COMMIT_PATTERN = re.compile(r"\+(g[0-9a-f]{7,})(?:-[0-9a-z]+)?$")


@dataclass(frozen=True)
class Package:
    commit: str
    uploaded_at: datetime.datetime
    repository: str
    identifier: str
    version: str


@dataclass(frozen=True)
class Commit:
    commit: str
    newest_upload: datetime.datetime
    newest_version: str
    packages: Tuple[Package, ...]


def parse_commit(version: str) -> Optional[str]:
    """Returns the commit id of a development version, or None for an official release"""
    match = COMMIT_PATTERN.search(version)
    return match.group(1) if match else None


def parse_timestamp(value: str) -> datetime.datetime:
    # fromisoformat() only accepts a "Z" suffix from Python 3.11
    return datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))


def group_by_commit(packages: Iterable[Package]) -> List[Commit]:
    """Groups the packages by commit, newest commit first"""
    by_commit: Dict[str, List[Package]] = defaultdict(list)
    for package in packages:
        by_commit[package.commit].append(package)

    commits = []
    for commit, commit_packages in by_commit.items():
        newest = max(commit_packages, key=lambda p: p.uploaded_at)
        commits.append(
            Commit(
                commit=commit,
                newest_upload=newest.uploaded_at,
                newest_version=newest.version,
                packages=tuple(commit_packages),
            )
        )
    # The commit id breaks ties, so the order (and with it --keep) does not depend on the listing order
    commits.sort(key=lambda c: (c.newest_upload, c.commit), reverse=True)
    return commits


def resolve_retention(keep: Optional[int], max_age_days: Optional[int]) -> Tuple[Optional[int], Optional[int]]:
    """Applies the default when neither --keep nor --max-age is given"""
    if keep is None and max_age_days is None:
        return DEFAULT_KEEP, None
    return keep, max_age_days


def select_commits_to_remove(
    commits: Sequence[Commit],
    keep: Optional[int],
    max_age_days: Optional[int],
    now: datetime.datetime,
) -> List[Commit]:
    """Selects the commits to remove; see the module documentation for the rules

    `commits` must be sorted newest first, as returned by `group_by_commit`.
    A rule which is None does not apply; see `resolve_retention` for the default.
    """
    cutoff = None
    if max_age_days is not None:
        cutoff = now - datetime.timedelta(days=max_age_days)

    selected = []
    for index, commit in enumerate(commits):
        if keep is not None and index < keep:
            continue
        if cutoff is not None and commit.newest_upload > cutoff:
            continue
        selected.append(commit)
    return selected


def list_dev_packages(client: CloudsmithClient, repository: str, workers: int) -> List[Package]:
    """Lists the development packages of a repository"""
    packages = []
    # The query narrows the listing down; parse_commit decides what is a development version
    for item in client.list_packages(repository, "version:g", workers):
        commit = parse_commit(item["version"])
        if commit is None:
            continue
        packages.append(
            Package(
                commit=commit,
                uploaded_at=parse_timestamp(item["uploaded_at"]),
                repository=repository,
                identifier=item["slug_perm"],
                version=item["version"],
            )
        )
    return packages


def print_commits(commits: Sequence[Commit]) -> None:
    for commit in commits:
        print(f"  {commit.newest_upload:%Y-%m-%d %H:%M}  {commit.newest_version:<32} {len(commit.packages):>4} packages")


def confirm(prompt: str, assume_yes: bool) -> bool:
    if assume_yes:
        return True
    if not sys.stdin.isatty():
        print("Refusing to delete without confirmation. Use --yes when running non-interactively", file=sys.stderr)
        return False
    return input(f"{prompt} [y/N] ").strip().lower() in ("y", "yes")


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argument_parser(__doc__)
    parser.add_argument(
        "--keep",
        type=non_negative_int,
        help=f"number of most recently uploaded commits to keep (default: {DEFAULT_KEEP}, unless --max-age is given)",
    )
    parser.add_argument("--max-age", type=non_negative_int, metavar="DAYS", help="only remove commits older than DAYS days")
    parser.add_argument("--dry-run", action="store_true", help="only show what would be removed")
    parser.add_argument("--yes", "-y", action="store_true", help="delete without asking for confirmation")
    parser.add_argument("--owner", default=DEFAULT_OWNER, help="Cloudsmith namespace (default: %(default)s)")
    parser.add_argument(
        "--repository",
        action="append",
        dest="repositories",
        help="repository to clean up; can be repeated (default: %s)" % ", ".join(DEFAULT_REPOSITORIES),
    )
    parser.add_argument("--workers", type=int, default=8, help="parallel API requests (default: %(default)s)")
    parser.add_argument("--verbose", "-v", action="store_true", help="list every commit to be removed")
    return parser.parse_args(argv)


def main(argv: Sequence[str]) -> int:
    args = parse_args(argv)
    repositories = args.repositories or list(DEFAULT_REPOSITORIES)
    api_key = os.environ.get("PUBLISH_TOKEN") or None
    if not args.dry_run and not api_key:
        print("PUBLISH_TOKEN must be set to delete packages (or use --dry-run)", file=sys.stderr)
        return 1

    keep, max_age = resolve_retention(args.keep, args.max_age)
    print(f"Settings: keep={keep}, max_age_days={max_age}, repositories={', '.join(repositories)}")

    client = CloudsmithClient(args.owner, api_key)
    started = time.monotonic()
    packages: List[Package] = []
    for repository in repositories:
        repository_packages = list_dev_packages(client, repository, args.workers)
        print(f"Listed {len(repository_packages)} development packages in {repository}")
        packages.extend(repository_packages)
    commits = group_by_commit(packages)
    print(f"Found {len(packages)} development packages from {len(commits)} commits in {time.monotonic() - started:.0f}s")

    now = datetime.datetime.now(datetime.timezone.utc)
    to_remove = select_commits_to_remove(commits, keep, max_age, now)
    to_delete = [package for commit in to_remove for package in commit.packages]
    if not to_remove:
        print("Nothing to remove")
        return 0

    if args.verbose or len(to_remove) <= 20:
        print_commits(to_remove)
    else:
        print_commits(to_remove[:10])
        print(f"  ... {len(to_remove) - 20} more commits (use --verbose to list all)")
        print_commits(to_remove[-10:])
    kept = len(commits) - len(to_remove)
    print(f"To remove: {len(to_delete)} packages from {len(to_remove)} commits ({kept} commits are kept)")
    rate_limit = client.limiter.describe()
    if rate_limit:
        print(f"{rate_limit}. Deleted packages have counted as one request each, so the deletion may pause until the reset")

    if args.dry_run:
        print("Dry run: nothing was removed")
        return 0
    if not confirm(f"Delete {len(to_delete)} packages from {len(to_remove)} commits?", args.yes):
        print("Aborted: nothing was removed")
        return 1

    started = time.monotonic()
    deleted, failures = run_bulk_action(
        [PackageRef(package.repository, package.identifier) for package in to_delete],
        lambda repository, identifiers: client.bulk_action("Delete", repository, identifiers),
        "deleted",
        workers=min(args.workers, 4),
        stop=client.limiter.stop,
    )
    print(f"Deleted {deleted} packages in {format_duration(time.monotonic() - started)}")
    if failures:
        print_failures(
            failures, "delete", args.verbose, "Run the same command again to retry them; their commits are still selected"
        )
        return 1
    return 0


if __name__ == "__main__":
    run_main(main)
