"""Cloudsmith API client shared by the thin-edge.io Cloudsmith admin scripts

Only the Python standard library is used, so no virtual environment is needed.
"""

import argparse
import concurrent.futures
import contextlib
import datetime
import http.client
import json
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict
from typing import Callable, Dict, Iterable, Iterator, List, NamedTuple, Optional, Sequence, Tuple

API_URL = "https://api.cloudsmith.io/v1"
DEFAULT_OWNER = "thinedge"
LIST_PAGE_SIZE = 500
# The most identifiers the bulk-action API accepts per request
BULK_ACTION_LIMIT = 100
MAX_RETRIES = 5


class Interrupted(Exception):
    """Raised in worker threads when the user stops the script"""


class ApiError(RuntimeError):
    """A failed API request; `status` is the HTTP status, or None if no response was received"""

    def __init__(self, message: str, status: Optional[int] = None):
        super().__init__(message)
        self.status = status


class PackageRef(NamedTuple):
    repository: str
    identifier: str


class RateLimiter:
    """Makes all requests wait together when the API rate limit is reached

    Bulk actions have been seen to count one request per package against the hourly limit,
    so a large bulk action uses up the limit and has to pause until it is reset.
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

    def describe(self) -> Optional[str]:
        """Describes the rate limit left, as seen in the latest response"""
        if not self.latest:
            return None
        remaining, limit, reset = self.latest
        reset_time = datetime.datetime.fromtimestamp(reset).strftime("%H:%M:%S")
        return f"API rate limit: {remaining:.0f} of {limit:.0f} requests left, reset at {reset_time}"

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

    def _request(self, method: str, url: str, body: Optional[dict] = None, retry_failures: bool = True):
        """Sends a request and returns (json body, headers)

        Throttled requests are retried for as long as the API asks to wait,
        as throttling is expected during large bulk actions; a throttled request was not processed.
        Server and network errors are retried up to MAX_RETRIES times if `retry_failures` is set.
        Leave it unset for requests which must not be sent twice:
        after such an error the server may already have processed the request.
        """
        headers = {
            "Accept": "application/json",
            "User-Agent": "thin-edge-cloudsmith-admin",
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
                with error:
                    if error.code == 429:
                        self.limiter.pause_until(self.limiter.now() + throttle_delay(error.headers, self.limiter.now()))
                        continue
                    if error.code < 500 or not retry_failures or failed_attempts == MAX_RETRIES:
                        detail = error.read().decode(errors="replace")
                        raise ApiError(f"{method} {url} failed with HTTP {error.code}: {detail}", error.code) from error
                reason = f"HTTP {error.code}"
            except (OSError, http.client.HTTPException) as error:
                # URLError, and dropped connections (e.g. http.client.RemoteDisconnected)
                reason = str(getattr(error, "reason", None) or error) or type(error).__name__
                if not retry_failures or failed_attempts == MAX_RETRIES:
                    raise ApiError(f"{method} {url} failed: {reason}") from error
            failed_attempts += 1
            delay = 2**failed_attempts
            print(f"{method} {url} failed ({reason}), retrying in {delay}s", file=sys.stderr)
            self.limiter.sleep(delay)

    def _list_page(self, repository: str, query: str, page: int):
        # Oldest first: packages uploaded while the pages are read are added after the last page,
        # rather than moving packages between pages (the default order is newest first)
        params = urllib.parse.urlencode({"query": query, "page": page, "page_size": LIST_PAGE_SIZE, "sort": "date"})
        return self._request("GET", f"{API_URL}/packages/{self.owner}/{repository}/?{params}")

    def list_packages(self, repository: str, query: str, workers: int = 8) -> List[dict]:
        """Lists the packages of a repository matching a Cloudsmith search query, reading the pages in parallel"""
        first_page, headers = self._list_page(repository, query, 1)
        page_total = int(headers.get("X-Pagination-PageTotal", "1"))

        pages = [first_page]
        pages.extend(
            page_items
            for page_items, _ in run_in_parallel(
                [lambda page=page: self._list_page(repository, query, page) for page in range(2, page_total + 1)],
                workers,
                self.limiter.stop,
            )
        )
        # A package deleted while the pages are read moves the later packages one page back, listing one twice
        unique = {}
        for page_items in pages:
            for item in page_items:
                unique.setdefault(item["slug_perm"], item)
        return list(unique.values())

    def bulk_action(
        self,
        action: str,
        repository: str,
        identifiers: Sequence[str],
        target_repository: Optional[str] = None,
    ) -> Tuple[int, dict]:
        """Applies an action to up to BULK_ACTION_LIMIT packages; returns (number actioned, failures by identifier)"""
        body = {
            "action": action,
            # Setting the repository stops the action from reaching packages in any other repository
            "repository": repository,
            "identifiers": list(identifiers),
        }
        if target_repository:
            body["target_repository"] = target_repository
        response, _ = self._request("POST", f"{API_URL}/bulk-action/{self.owner}/", body, retry_failures=False)
        return len(response.get("packages_actioned", [])), response.get("packages_failed_to_action") or {}

    def copy_package(self, repository: str, identifier: str, destination: str) -> None:
        """Copies one package to another repository"""
        self._request(
            "POST",
            f"{API_URL}/packages/{self.owner}/{repository}/{identifier}/copy/",
            {"destination": destination},
            retry_failures=False,
        )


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


def batches(items: Sequence[str], size: int) -> List[Sequence[str]]:
    return [items[i : i + size] for i in range(0, len(items), size)]


def completed(futures) -> Iterable[concurrent.futures.Future]:
    """Yields the futures as they complete

    Unlike as_completed, the main thread never blocks for long, so Ctrl-C is handled
    straight away on every platform, even while the workers wait out a long rate limit pause.
    """
    pending = set(futures)
    while pending:
        done, pending = concurrent.futures.wait(pending, timeout=0.5, return_when=concurrent.futures.FIRST_COMPLETED)
        yield from done


@contextlib.contextmanager
def interruptible_executor(workers: int, stop: Callable[[], None]) -> Iterator[concurrent.futures.ThreadPoolExecutor]:
    """A thread pool which ends promptly on Ctrl-C

    On Ctrl-C, `stop` is called so that threads waiting on the rate limit end instead of holding the script open.
    """
    executor = concurrent.futures.ThreadPoolExecutor(max_workers=workers)
    try:
        yield executor
    except KeyboardInterrupt:
        stop()
        executor.shutdown(wait=False, cancel_futures=True)
        raise
    finally:
        executor.shutdown(wait=True)


def run_in_parallel(tasks: Sequence[Callable], workers: int, stop: Callable[[], None]) -> List:
    """Runs the tasks in threads and returns their results in order"""
    with interruptible_executor(workers, stop) as executor:
        futures = [executor.submit(task) for task in tasks]
        for _ in completed(futures):
            pass
        return [future.result() for future in futures]


def run_bulk_action(
    packages: Sequence[PackageRef],
    action: Callable[[str, Sequence[str]], Tuple[int, dict]],
    verb: str,
    workers: int,
    stop: Callable[[], None] = lambda: None,
) -> Tuple[int, Dict[str, str]]:
    """Applies `action` to the packages in batches; returns (number actioned, failures by identifier)

    `action(repository, identifiers)` gets up to BULK_ACTION_LIMIT identifiers of one repository.
    """
    by_repository: Dict[str, List[str]] = defaultdict(list)
    for package in packages:
        by_repository[package.repository].append(package.identifier)

    jobs = [
        (repository, batch)
        for repository, identifiers in by_repository.items()
        for batch in batches(identifiers, BULK_ACTION_LIMIT)
    ]

    actioned = 0
    failures: Dict[str, str] = {}
    started = time.monotonic()
    with interruptible_executor(workers, stop) as executor:
        futures = {executor.submit(action, repository, batch): (repository, batch) for repository, batch in jobs}
        for future in completed(futures):
            repository, batch = futures[future]
            try:
                count, failed = future.result()
            except Exception as error:  # noqa: BLE001 - one failed batch must not stop the reporting of the others
                print(f"  {repository}: {error}", file=sys.stderr)
                failures.update({identifier: str(error) for identifier in batch})
                continue
            actioned += count
            failures.update({identifier: str(reason) for identifier, reason in failed.items()})
            elapsed = format_duration(time.monotonic() - started)
            print(f"  {repository}: {verb} {count} packages ({actioned}/{len(packages)}, {elapsed} elapsed)", flush=True)
    return actioned, failures


def print_failures(failures: dict, verb: str, verbose: bool, retry_hint: str) -> None:
    by_error: Dict[str, List[str]] = defaultdict(list)
    for identifier, error in failures.items():
        by_error[str(error)].append(identifier)
    print(f"Failed to {verb} {len(failures)} packages:", file=sys.stderr)
    for error, identifiers in by_error.items():
        print(f"  {len(identifiers)} packages: {error}", file=sys.stderr)
        if verbose:
            print(f"    {' '.join(identifiers)}", file=sys.stderr)
    print(retry_hint, file=sys.stderr)


def non_negative_int(value: str) -> int:
    try:
        number = int(value)
    except ValueError:
        number = -1
    if number < 0:
        raise argparse.ArgumentTypeError(f"Must be a non-negative integer: {value}")
    return number


def argument_parser(doc: str) -> argparse.ArgumentParser:
    """Creates a parser whose help shows a script's documentation: its first paragraph, then the rest"""
    description, _, epilog = doc.partition("\n\n")
    return argparse.ArgumentParser(
        description=description, epilog=epilog, formatter_class=argparse.RawDescriptionHelpFormatter
    )


def run_main(main: Callable[[Sequence[str]], int]) -> None:
    """Runs a script's main function, turning Ctrl-C and API errors into an exit code"""
    # Keeps stdout and stderr in order when the output is not a terminal, e.g. in CI logs
    sys.stdout.reconfigure(line_buffering=True)
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
    except RuntimeError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
