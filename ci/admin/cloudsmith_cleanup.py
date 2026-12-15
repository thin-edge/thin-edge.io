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
import concurrent.futures
import datetime
import http.client
import json
import os
import re
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from dataclasses import dataclass
from typing import Callable, Dict, Iterable, List, Optional, Sequence, Tuple

API_URL = "https://api.cloudsmith.io/v1"
DEFAULT_OWNER = "thinedge"
DEFAULT_REPOSITORIES = ("tedge-main", "tedge-main-armv6")
DEFAULT_KEEP = 50
LIST_PAGE_SIZE = 500
# The most identifiers the bulk-action API accepts per request
BULK_ACTION_LIMIT = 100
MAX_RETRIES = 5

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


def select_commits_to_remove(
    commits: Sequence[Commit],
    keep: Optional[int],
    max_age_days: Optional[int],
    now: datetime.datetime,
) -> List[Commit]:
    """Selects the commits to remove; see the module documentation for the rules

    `commits` must be sorted newest first, as returned by `group_by_commit`.
    """
    if keep is None and max_age_days is None:
        keep = DEFAULT_KEEP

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


def batches(items: Sequence[str], size: int) -> List[Sequence[str]]:
    return [items[i : i + size] for i in range(0, len(items), size)]


class Interrupted(Exception):
    """Raised in worker threads when the user stops the script"""


class RateLimiter:
    """Makes all requests wait together when the API rate limit is reached

    Bulk deletes have been seen to count one request per package against the hourly limit,
    so a large clean up uses up the limit and has to pause until it is reset.
    All workers share one pause, so they do not keep sending requests which are throttled.
    """

    def __init__(self, clock=time.time, out=sys.stderr, wait_for_stop=None):
        self._clock = clock
        self._out = out
        self._lock = threading.Lock()
        self._stopped = threading.Event()
        # Waits up to the given seconds and returns True if stopped; replaceable to test without sleeping
        self._wait_for_stop = wait_for_stop or self._stopped.wait
        self._resume_at = 0.0
        self._showing_countdown = False
        # (remaining, limit, reset) from the latest response, for display
        self.latest: Optional[Tuple[float, float, float]] = None

    def pause_until(self, resume_at: float) -> None:
        with self._lock:
            self._resume_at = max(self._resume_at, resume_at)

    def update(self, headers) -> None:
        """Pauses before the next request if a response says the limit is used up"""
        remaining = parse_number(headers.get("X-RateLimit-Remaining"))
        reset = parse_number(headers.get("X-RateLimit-Reset"))
        limit = parse_number(headers.get("X-RateLimit-Limit"))
        if None not in (remaining, limit, reset):
            self.latest = (remaining, limit, reset)
        if remaining is not None and remaining <= 0 and reset is not None:
            self.pause_until(reset)
        interval = parse_number(headers.get("X-RateLimit-Interval"))
        if interval:
            self.pause_until(self._clock() + interval)

    def now(self) -> float:
        return self._clock()

    def stop(self) -> None:
        self._stopped.set()

    def sleep(self, seconds: float) -> None:
        if self._wait_for_stop(max(0.0, seconds)) or self._stopped.is_set():
            raise Interrupted()

    def wait(self) -> None:
        """Blocks until requests may be sent; one of the waiting threads shows the countdown"""
        while True:
            with self._lock:
                left = self._resume_at - self._clock()
                if left <= 0:
                    return
                show_countdown = not self._showing_countdown and left >= 5
                if show_countdown:
                    self._showing_countdown = True
            if self._stopped.is_set():
                raise Interrupted()
            if show_countdown:
                try:
                    self._countdown()
                finally:
                    with self._lock:
                        self._showing_countdown = False
            else:
                self.sleep(min(left, 1.0))

    def _countdown(self) -> None:
        # Follows the current resume time, as other threads may be throttled again and move it later
        interactive = self._out.isatty()
        announced_resume_at = None
        last_report = 0.0
        while True:
            with self._lock:
                resume_at = self._resume_at
            left = resume_at - self._clock()
            if left <= 0 or self._stopped.is_set():
                break
            resume_time = datetime.datetime.fromtimestamp(resume_at).strftime("%H:%M:%S")
            if announced_resume_at is None or resume_at - announced_resume_at > 5:
                if interactive and announced_resume_at is not None:
                    self._out.write("\n")
                print(f"Rate limit reached: pausing until {resume_time} ({format_duration(left)})", file=self._out, flush=True)
                announced_resume_at = resume_at
                last_report = self._clock()
            elif interactive:
                self._out.write(f"\r  resuming at {resume_time}, in {format_duration(left)}   ")
                self._out.flush()
            elif self._clock() - last_report >= 60:
                print(f"  resuming at {resume_time}, in {format_duration(left)}", file=self._out, flush=True)
                last_report = self._clock()
            self.sleep(min(left, 1.0))
        if interactive:
            self._out.write("\r" + " " * 60 + "\r")
            self._out.flush()


class CloudsmithClient:
    def __init__(self, owner: str, api_key: Optional[str], limiter: Optional[RateLimiter] = None, urlopen=None):
        self.owner = owner
        self.api_key = api_key
        self.limiter = limiter or RateLimiter()
        self._urlopen = urlopen or urllib.request.urlopen

    def _request(self, method: str, url: str, body: Optional[dict] = None):
        """Sends a request and returns (json body, headers)

        Throttled requests are retried for as long as the API asks to wait,
        as throttling is expected during a large clean up.
        Server and network errors are retried up to MAX_RETRIES times.
        """
        headers = {
            "Accept": "application/json",
            "User-Agent": "cloudsmith-cleanup-script",
        }
        if self.api_key:
            headers["X-Api-Key"] = self.api_key
        data = None
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"

        failed_attempts = 0
        while True:
            self.limiter.wait()
            request = urllib.request.Request(url, data=data, headers=headers, method=method)
            try:
                with self._urlopen(request, timeout=120) as response:
                    self.limiter.update(response.headers)
                    return json.load(response), response.headers
            except urllib.error.HTTPError as error:
                if error.code == 429:
                    self.limiter.pause_until(self.limiter.now() + throttle_delay(error.headers, self.limiter.now()))
                    continue
                if error.code < 500 or failed_attempts == MAX_RETRIES:
                    detail = error.read().decode(errors="replace")
                    raise RuntimeError(f"{method} {url} failed with HTTP {error.code}: {detail}") from error
                reason = f"HTTP {error.code}"
            except (OSError, http.client.HTTPException) as error:
                # URLError, and dropped connections (e.g. http.client.RemoteDisconnected)
                reason = str(getattr(error, "reason", None) or error) or type(error).__name__
                if failed_attempts == MAX_RETRIES:
                    raise RuntimeError(f"{method} {url} failed: {reason}") from error
            failed_attempts += 1
            delay = 2**failed_attempts
            print(f"{method} {url} failed ({reason}), retrying in {delay}s", file=sys.stderr)
            self.limiter.sleep(delay)

    def _list_page(self, repository: str, page: int):
        query = urllib.parse.urlencode({"query": "version:g", "page": page, "page_size": LIST_PAGE_SIZE})
        return self._request("GET", f"{API_URL}/packages/{self.owner}/{repository}/?{query}")

    def list_packages(self, repository: str, workers: int) -> List[Package]:
        """Lists the development packages of a repository, reading the pages in parallel"""
        first_page, headers = self._list_page(repository, 1)
        page_total = int(headers.get("X-Pagination-PageTotal", "1"))

        pages = [first_page]
        pages.extend(
            response
            for response, _ in run_in_parallel(
                [lambda page=page: self._list_page(repository, page) for page in range(2, page_total + 1)],
                workers,
                self.limiter.stop,
            )
        )

        packages = []
        for page in pages:
            for item in page:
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

    def bulk_delete(self, repository: str, identifiers: Sequence[str]) -> Tuple[int, dict]:
        """Deletes up to BULK_ACTION_LIMIT packages; returns (number deleted, failures by identifier)"""
        response, _ = self._request(
            "POST",
            f"{API_URL}/bulk-action/{self.owner}/",
            # Setting the repository stops the action from reaching packages in any other repository
            {"action": "Delete", "repository": repository, "identifiers": list(identifiers)},
        )
        return len(response.get("packages_actioned", [])), response.get("packages_failed_to_action") or {}


def parse_number(value: Optional[str]) -> Optional[float]:
    try:
        return float(value) if value is not None else None
    except ValueError:
        return None


def throttle_delay(headers, now: float) -> float:
    """Returns how long to wait after a throttled request, at least one second"""
    retry_after = parse_number(headers.get("Retry-After"))
    if retry_after is not None:
        return max(1.0, retry_after)
    reset = parse_number(headers.get("X-RateLimit-Reset"))
    if reset is not None:
        return max(1.0, reset - now)
    return 10.0


def format_duration(seconds: float) -> str:
    seconds = int(seconds + 0.5)
    hours, rest = divmod(seconds, 3600)
    minutes, seconds = divmod(rest, 60)
    if hours:
        return f"{hours}h {minutes:02d}m {seconds:02d}s"
    if minutes:
        return f"{minutes}m {seconds:02d}s"
    return f"{seconds}s"


def completed(futures) -> Iterable[concurrent.futures.Future]:
    """Yields the futures as they complete

    Unlike as_completed, the main thread never blocks for long, so Ctrl-C is handled
    straight away on every platform, even while the workers wait out a long rate limit pause.
    """
    pending = set(futures)
    while pending:
        done, pending = concurrent.futures.wait(pending, timeout=0.5, return_when=concurrent.futures.FIRST_COMPLETED)
        yield from done


def run_in_parallel(tasks: Sequence[Callable], workers: int, stop: Callable[[], None]) -> List:
    """Runs the tasks in threads and returns their results in order

    On Ctrl-C, `stop` is called so that threads waiting on the rate limit end instead of holding the script open.
    """
    executor = concurrent.futures.ThreadPoolExecutor(max_workers=workers)
    try:
        futures = [executor.submit(task) for task in tasks]
        for _ in completed(futures):
            pass
        return [future.result() for future in futures]
    except KeyboardInterrupt:
        stop()
        executor.shutdown(wait=False, cancel_futures=True)
        raise
    finally:
        executor.shutdown(wait=True)


def delete_packages(
    packages: Sequence[Package],
    bulk_delete: Callable[[str, Sequence[str]], Tuple[int, dict]],
    workers: int,
    stop: Callable[[], None] = lambda: None,
) -> Tuple[int, dict]:
    """Deletes the packages in batches; returns (number deleted, failures by identifier)"""
    by_repository: Dict[str, List[str]] = defaultdict(list)
    for package in packages:
        by_repository[package.repository].append(package.identifier)

    jobs = [
        (repository, batch)
        for repository, identifiers in by_repository.items()
        for batch in batches(identifiers, BULK_ACTION_LIMIT)
    ]

    deleted = 0
    failures: dict = {}
    started = time.monotonic()
    executor = concurrent.futures.ThreadPoolExecutor(max_workers=workers)
    try:
        futures = {executor.submit(bulk_delete, repository, batch): (repository, batch) for repository, batch in jobs}
        for future in completed(futures):
            repository, batch = futures[future]
            try:
                count, failed = future.result()
            except RuntimeError as error:
                print(f"  {repository}: {error}", file=sys.stderr)
                failures.update({identifier: str(error) for identifier in batch})
                continue
            deleted += count
            failures.update(failed)
            elapsed = format_duration(time.monotonic() - started)
            print(f"  {repository}: deleted {count} packages ({deleted}/{len(packages)}, {elapsed} elapsed)", flush=True)
    except KeyboardInterrupt:
        stop()
        executor.shutdown(wait=False, cancel_futures=True)
        raise
    finally:
        executor.shutdown(wait=True)
    return deleted, failures


def print_failures(failures: dict, verbose: bool) -> None:
    by_error: Dict[str, List[str]] = defaultdict(list)
    for identifier, error in failures.items():
        by_error[str(error)].append(identifier)
    print(f"Failed to delete {len(failures)} packages:", file=sys.stderr)
    for error, identifiers in by_error.items():
        print(f"  {len(identifiers)} packages: {error}", file=sys.stderr)
        if verbose:
            print(f"    {' '.join(identifiers)}", file=sys.stderr)
    print("Run the same command again to retry them; their commits are still selected", file=sys.stderr)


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


def non_negative_int(value: str) -> int:
    number = int(value)
    if number < 0:
        raise argparse.ArgumentTypeError(f"must be a non-negative integer: {value}")
    return number


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=__doc__.split("\n\n", 1)[0],
        epilog=__doc__.split("\n\n", 1)[1],
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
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

    keep = args.keep
    max_age = args.max_age
    if keep is None and max_age is None:
        keep = DEFAULT_KEEP
    print(f"Settings: keep={keep}, max_age_days={max_age}, repositories={', '.join(repositories)}")

    client = CloudsmithClient(args.owner, api_key)
    started = time.monotonic()
    packages: List[Package] = []
    for repository in repositories:
        repository_packages = client.list_packages(repository, args.workers)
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
    if client.limiter.latest:
        remaining, limit, reset = client.limiter.latest
        reset_time = datetime.datetime.fromtimestamp(reset).strftime("%H:%M:%S")
        print(
            f"API rate limit: {remaining:.0f} of {limit:.0f} requests left, reset at {reset_time}. "
            "Deleted packages have counted as one request each, so the deletion may pause until the reset"
        )

    if args.dry_run:
        print("Dry run: nothing was removed")
        return 0
    if not confirm(f"Delete {len(to_delete)} packages from {len(to_remove)} commits?", args.yes):
        print("Aborted: nothing was removed")
        return 1

    started = time.monotonic()
    deleted, failures = delete_packages(
        to_delete, client.bulk_delete, workers=min(args.workers, 4), stop=client.limiter.stop
    )
    print(f"Deleted {deleted} packages in {format_duration(time.monotonic() - started)}")
    if failures:
        print_failures(failures, args.verbose)
        return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
    except RuntimeError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
