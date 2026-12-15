#!/usr/bin/env python3
"""Promote a thin-edge.io release from the development to the release repositories.

The packages of the release are copied:
    tedge-main        -> tedge-release
    tedge-main-armv6  -> tedge-release-armv6

Each package format writes the version differently, so the version of each
format is taken from ci/build_scripts/version.sh, e.g. for 1.0.0-rc.1:

    1.0.0_rc.1-r0   (apk)
    1.0.0~rc.1-1    (rpm)
    1.0.0~rc.1      (deb)
    1.0.0-rc.1      (raw)

Packages which are already in the release repository are skipped, so a promote
can be run again after it was interrupted. The promote fails if a development
repository has no packages of the release at all, and warns if it has none
in one of the formats.

Env:
    PUBLISH_TOKEN   Cloudsmith API key. Required to copy packages; optional for --dry-run.

Only the Python standard library is used, so no virtual environment is needed.
"""

import argparse
import os
import pathlib
import re
import subprocess
import sys
import threading
import time
from collections import Counter
from dataclasses import dataclass
from typing import Dict, List, Sequence, Tuple

from cloudsmith_api import DEFAULT_OWNER
from cloudsmith_api import ApiError
from cloudsmith_api import CloudsmithClient
from cloudsmith_api import PackageRef
from cloudsmith_api import argument_parser
from cloudsmith_api import format_duration
from cloudsmith_api import print_failures
from cloudsmith_api import run_bulk_action
from cloudsmith_api import run_main

DEFAULT_PROMOTIONS = (("tedge-main", "tedge-release"), ("tedge-main-armv6", "tedge-release-armv6"))
VERSION_SCRIPT = pathlib.Path(__file__).resolve().parent.parent / "build_scripts" / "version.sh"
# A release tag, e.g. 1.2.3 or 1.2.3-rc.1
RELEASE_VERSION = re.compile(r"^\d+\.\d+\.\d+(-rc\.\d+)?$")

# Cloudsmith package format, version.sh format, and the package release suffix the format adds
FORMATS = (
    ("alpine", "apk", "-r0"),
    ("rpm", "rpm", "-1"),
    ("deb", "deb", ""),
    ("raw", "tarball", ""),
)


@dataclass(frozen=True)
class ReleasePackage:
    format: str
    filename: str
    # Identifies the package in any repository; see `package_key`
    key: Tuple
    identifier: str


def release_version(value: str) -> str:
    # version.sh ignores an empty or missing version and uses `git describe`, which names a development build
    if not RELEASE_VERSION.match(value):
        raise argparse.ArgumentTypeError(f"Not a release version (e.g. 1.2.3 or 1.2.3-rc.1): {value!r}")
    return value


def format_versions(version: str) -> Dict[str, str]:
    """Returns the version of each Cloudsmith package format for a release"""
    versions = {}
    for cloudsmith_format, version_format, suffix in FORMATS:
        command = ["bash", str(VERSION_SCRIPT), version_format, "--version", version]
        try:
            result = subprocess.run(command, check=True, capture_output=True, text=True)
        except subprocess.CalledProcessError as error:
            raise RuntimeError(f"{' '.join(command)} failed: {error.stderr.strip()}") from error
        # bash 3.2 (macOS) keeps the backslash in version.sh's `${GIT_SEMVER//-/\~}`; later versions remove it
        package_version = result.stdout.strip().replace("\\", "")
        if not package_version:
            raise RuntimeError(f"{' '.join(command)} printed no version")
        versions[cloudsmith_format] = package_version + suffix
    return versions


def build_query(versions: Dict[str, str]) -> str:
    """Builds a Cloudsmith search query matching the packages of the release in every format"""
    return " OR ".join(f"(version:^{version}$ AND format:{package_format})" for package_format, version in versions.items())


def package_key(item: dict) -> Tuple:
    """Identifies a package across repositories

    Neither the filename nor the checksum does: the same filename is used for every architecture
    (e.g. tedge-1.2.3-r0.apk, and tedge.tar.gz for every raw package), and rpm packages are signed
    again with the target repository's key when they are copied, which changes their checksum.
    """
    return (
        item["format"],
        item["name"],
        item["filename"],
        tuple(sorted(architecture["name"] for architecture in item.get("architectures") or [])),
        (item.get("distro") or {}).get("slug"),
        (item.get("distro_version") or {}).get("slug"),
    )


def release_packages(items: Sequence[dict], versions: Dict[str, str]) -> List[ReleasePackage]:
    """Keeps the packages whose version is exactly the release's version for their format

    The search query also matches on parts of a version, so the versions are checked exactly here.
    """
    return [
        ReleasePackage(
            format=item["format"],
            filename=item["filename"],
            key=package_key(item),
            identifier=item["slug_perm"],
        )
        for item in items
        if versions.get(item["format"]) == item["version"]
    ]


def plan_promotion(
    source: Sequence[ReleasePackage], target: Sequence[ReleasePackage]
) -> Tuple[List[ReleasePackage], List[ReleasePackage]]:
    """Returns (packages to copy, packages already in the target repository)"""
    in_target = {package.key for package in target}
    to_copy: List[ReleasePackage] = []
    already: List[ReleasePackage] = []
    for package in source:
        (already if package.key in in_target else to_copy).append(package)
    return to_copy, already


def missing_formats(packages: Sequence[ReleasePackage]) -> List[str]:
    found = {package.format for package in packages}
    return [package_format for package_format, _, _ in FORMATS if package_format not in found]


def describe_formats(packages: Sequence[ReleasePackage]) -> str:
    counts = Counter(package.format for package in packages)
    return ", ".join(f"{counts.get(package_format, 0)} {package_format}" for package_format, _, _ in FORMATS)


class Copier:
    """Copies packages with the bulk-action API, or one at a time if the API refuses the bulk copy

    The bulk copy is used by nothing else, so a refusal (e.g. an unsupported action) falls back
    to the per-package copy endpoint rather than leaving a release unpromoted.
    """

    def __init__(self, client: CloudsmithClient, target: str):
        self._client = client
        self._target = target
        self._lock = threading.Lock()
        self._one_at_a_time = False

    def copy(self, repository: str, identifiers: Sequence[str]) -> Tuple[int, dict]:
        if not self._one_at_a_time:
            try:
                return self._client.bulk_action("Copy", repository, identifiers, target_repository=self._target)
            except ApiError as error:
                # A status below 500 is a refusal: the request was not processed, so nothing was copied
                if error.status is None or error.status >= 500:
                    raise
                with self._lock:
                    if not self._one_at_a_time:
                        self._one_at_a_time = True
                        print(f"Bulk copy refused, copying packages one at a time: {error}", file=sys.stderr)
        copied = 0
        failures = {}
        for identifier in identifiers:
            try:
                self._client.copy_package(repository, identifier, self._target)
                copied += 1
            except ApiError as error:
                failures[identifier] = str(error)
        return copied, failures


def parse_promotion(value: str) -> Tuple[str, str]:
    source, separator, target = value.partition("=")
    if not separator or not source or not target:
        raise argparse.ArgumentTypeError(f"Expected SOURCE=TARGET: {value}")
    return source, target


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argument_parser(__doc__)
    parser.add_argument("version", type=release_version, help="release version, e.g. 1.2.3 or 1.2.3-rc.1")
    parser.add_argument("--dry-run", action="store_true", help="only show what would be copied")
    parser.add_argument("--owner", default=DEFAULT_OWNER, help="Cloudsmith namespace (default: %(default)s)")
    parser.add_argument(
        "--promote",
        type=parse_promotion,
        action="append",
        dest="promotions",
        metavar="SOURCE=TARGET",
        help="repositories to copy from and to; can be repeated (default: %s)"
        % ", ".join(f"{source}={target}" for source, target in DEFAULT_PROMOTIONS),
    )
    parser.add_argument("--workers", type=int, default=4, help="parallel API requests (default: %(default)s)")
    parser.add_argument("--verbose", "-v", action="store_true", help="list the packages")
    return parser.parse_args(argv)


def main(argv: Sequence[str]) -> int:
    args = parse_args(argv)
    promotions = args.promotions or list(DEFAULT_PROMOTIONS)
    api_key = os.environ.get("PUBLISH_TOKEN") or None
    if not args.dry_run and not api_key:
        print("PUBLISH_TOKEN must be set to copy packages (or use --dry-run)", file=sys.stderr)
        return 1

    versions = format_versions(args.version)
    query = build_query(versions)
    print(f"Promoting {args.version}: {', '.join(f'{package_format} {version}' for package_format, version in versions.items())}")
    print(f"Cloudsmith query: {query}")

    client = CloudsmithClient(args.owner, api_key)
    plan = []
    empty = False
    for source, target in promotions:
        source_packages = release_packages(client.list_packages(source, query, args.workers), versions)
        target_packages = release_packages(client.list_packages(target, query, args.workers), versions)
        to_copy, already = plan_promotion(source_packages, target_packages)
        print(f"{source} -> {target}: {len(source_packages)} packages ({describe_formats(source_packages)})")
        print(f"  {len(already)} already in {target}, {len(to_copy)} to copy")
        if args.verbose:
            for package in to_copy:
                print(f"    {package.format:<7} {package.filename}")
        if not source_packages:
            print(f"  {source} has no packages of {args.version}", file=sys.stderr)
            empty = True
        elif missing_formats(source_packages):
            print(
                f"  Warning: {source} has no {', '.join(missing_formats(source_packages))} packages of {args.version}",
                file=sys.stderr,
            )
        plan.append((source, target, to_copy))

    if empty:
        print(f"Not promoting {args.version}: it was not published to every development repository", file=sys.stderr)
        return 1
    total = sum(len(to_copy) for _, _, to_copy in plan)
    if total == 0:
        print(f"Nothing to copy: {args.version} is already promoted")
        return 0
    if args.dry_run:
        print(f"Dry run: would copy {total} packages; nothing was copied")
        return 0

    started = time.monotonic()
    copied = 0
    failures: Dict[str, str] = {}
    for source, target, to_copy in plan:
        if not to_copy:
            continue
        count, failed = run_bulk_action(
            [PackageRef(source, package.identifier) for package in to_copy],
            Copier(client, target).copy,
            f"copied to {target}",
            workers=args.workers,
            stop=client.limiter.stop,
        )
        copied += count
        failures.update(failed)
    print(f"Copied {copied} packages in {format_duration(time.monotonic() - started)}")
    if failures:
        print_failures(
            failures, "copy", args.verbose, "Run the same command again to copy them; packages already copied are skipped"
        )
        return 1
    return 0


if __name__ == "__main__":
    run_main(main)
