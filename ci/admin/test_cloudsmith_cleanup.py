"""Tests for cloudsmith_cleanup.py

Run with: python3 -m unittest discover -s ci/admin
"""

import datetime
import email.message
import http.client
import io
import json
import unittest
import urllib.error

from cloudsmith_cleanup import MAX_RETRIES
from cloudsmith_cleanup import CloudsmithClient
from cloudsmith_cleanup import Package
from cloudsmith_cleanup import RateLimiter
from cloudsmith_cleanup import delete_packages
from cloudsmith_cleanup import group_by_commit
from cloudsmith_cleanup import parse_commit
from cloudsmith_cleanup import select_commits_to_remove
from cloudsmith_cleanup import throttle_delay

NOW = datetime.datetime(2026, 12, 16, tzinfo=datetime.timezone.utc)


class ParseCommitTest(unittest.TestCase):
    def test_finds_commit_in_every_package_format(self):
        for version in (
            "2.1.2~44+gd46aba4",
            "2.1.2~44+gd46aba4-1",
            "2.1.2_rc44+gd46aba4-r0",
            "2.1.2-rc44+gd46aba4",
        ):
            with self.subTest(version=version):
                self.assertEqual(parse_commit(version), "gd46aba4")

    def test_ignores_official_releases(self):
        for version in ("2.0.0", "2.0.0-1", "2.0.0-r0", "1.0.0_rc.1-r0", "1.0.0-rc.1"):
            with self.subTest(version=version):
                self.assertIsNone(parse_commit(version))

    def test_ignores_suffix_which_is_not_a_commit_id(self):
        self.assertIsNone(parse_commit("2.1.2+gfoo"))
        self.assertIsNone(parse_commit("2.1.2+g12345"))


class SelectCommitsTest(unittest.TestCase):
    def test_keep_removes_all_but_newest_commits(self):
        commits = group_by_commit([package(f"g{i}000000", days_ago=i) for i in range(1, 5)])
        removed = select(commits, keep=2)
        self.assertEqual(removed, ["g3000000", "g4000000"])

    def test_max_age_removes_only_older_commits(self):
        commits = group_by_commit([package("gaaaaaaa", days_ago=5), package("gbbbbbbb", days_ago=50)])
        self.assertEqual(select(commits, max_age_days=10), ["gbbbbbbb"])

    def test_keep_and_max_age_remove_only_commits_matching_both(self):
        commits = group_by_commit(
            [
                package("gaaaaaaa", days_ago=1),
                package("gbbbbbbb", days_ago=2),
                package("gccccccc", days_ago=30),
                package("gddddddd", days_ago=40),
            ]
        )
        # gbbbbbbb is outside the newest 1 but too young to remove
        self.assertEqual(select(commits, keep=1, max_age_days=10), ["gccccccc", "gddddddd"])

    def test_defaults_to_keeping_fifty_newest_commits_of_any_age(self):
        # 52 commits uploaded on consecutive days, all of them recent enough to have been kept by an age limit
        commits = group_by_commit([package(f"g{i:07x}", days_ago=i) for i in range(1, 53)])
        self.assertEqual(select(commits), ["g0000033", "g0000034"])

    def test_max_age_alone_has_no_version_limit(self):
        commits = group_by_commit([package(f"g{i:07x}", days_ago=i) for i in range(1, 101)])
        # Only the commits 97 or more days old are removed, so 96 commits are kept: more than the default of 50
        self.assertEqual(select(commits, max_age_days=97), ["g0000061", "g0000062", "g0000063", "g0000064"])

    def test_keep_zero_removes_everything(self):
        commits = group_by_commit([package("gaaaaaaa", days_ago=1), package("gbbbbbbb", days_ago=2)])
        self.assertEqual(select(commits, keep=0), ["gaaaaaaa", "gbbbbbbb"])

    def test_keep_larger_than_commit_count_removes_nothing(self):
        commits = group_by_commit([package("gaaaaaaa", days_ago=100)])
        self.assertEqual(select(commits, keep=5), [])

    def test_commit_age_is_its_newest_package(self):
        # A commit whose newest package is recent is kept, even though its other packages are old
        commits = group_by_commit(
            [
                package("gaaaaaaa", days_ago=90),
                package("gaaaaaaa", days_ago=1),
                package("gbbbbbbb", days_ago=80),
            ]
        )
        self.assertEqual(select(commits, max_age_days=30), ["gbbbbbbb"])

    def test_removes_every_package_of_a_commit_in_every_repository(self):
        commits = group_by_commit(
            [
                package("gaaaaaaa", days_ago=90, repository="tedge-main", identifier="a1"),
                package("gaaaaaaa", days_ago=90, repository="tedge-main-armv6", identifier="a2"),
                package("gbbbbbbb", days_ago=1, repository="tedge-main", identifier="b1"),
            ]
        )
        removed = select_commits_to_remove(commits, keep=None, max_age_days=30, now=NOW)
        self.assertEqual(sorted(p.identifier for c in removed for p in c.packages), ["a1", "a2"])


class DeletePackagesTest(unittest.TestCase):
    def test_deletes_in_batches_of_100_per_repository(self):
        packages = [package("gaaaaaaa", repository="tedge-main", identifier=f"m{i}") for i in range(250)]
        packages += [package("gaaaaaaa", repository="tedge-main-armv6", identifier=f"v{i}") for i in range(3)]
        requests = []

        def bulk_delete(repository, identifiers):
            requests.append((repository, list(identifiers)))
            return len(identifiers), {}

        deleted, failures = delete_packages(packages, bulk_delete, workers=1)

        self.assertEqual(deleted, 253)
        self.assertEqual(failures, {})
        self.assertEqual(
            sorted((repository, len(ids)) for repository, ids in requests),
            [("tedge-main", 50), ("tedge-main", 100), ("tedge-main", 100), ("tedge-main-armv6", 3)],
        )
        # Every package is sent exactly once, to its own repository
        sent = sorted(identifier for _, ids in requests for identifier in ids)
        self.assertEqual(sent, sorted(p.identifier for p in packages))

    def test_reports_failed_requests_and_packages(self):
        packages = [package("gaaaaaaa", repository=r, identifier=r) for r in ("ok", "partial", "error")]

        def bulk_delete(repository, identifiers):
            if repository == "error":
                raise RuntimeError("HTTP 403")
            if repository == "partial":
                return 0, {"partial": {"detail": "locked"}}
            return len(identifiers), {}

        deleted, failures = delete_packages(packages, bulk_delete, workers=1)

        self.assertEqual(deleted, 1)
        self.assertEqual(sorted(failures), ["error", "partial"])


class RateLimitTest(unittest.TestCase):
    def test_keeps_retrying_throttled_requests_beyond_the_retry_limit(self):
        clock = FakeClock()
        responses = [throttled(retry_after="2")] * (MAX_RETRIES + 3) + [ok({"deleted": True})]
        client, requests = fake_client(clock, responses)

        body, _ = client._request("POST", "https://example.invalid/bulk-action/")

        self.assertEqual(body, {"deleted": True})
        self.assertEqual(len(requests), MAX_RETRIES + 4)
        # Each throttled request waited for the time the API asked for
        self.assertGreaterEqual(clock.now, 2 * (MAX_RETRIES + 3))

    def test_waits_until_reset_when_limit_is_used_up(self):
        clock = FakeClock()
        reset = clock.now + 3000
        responses = [ok([], {"X-RateLimit-Remaining": "0", "X-RateLimit-Limit": "5400", "X-RateLimit-Reset": str(reset)}), ok([])]
        client, requests = fake_client(clock, responses)

        client._request("GET", "https://example.invalid/packages/")
        client._request("GET", "https://example.invalid/packages/")

        self.assertEqual(requests, [1000.0, reset])

    def test_shows_when_requests_will_resume(self):
        clock = FakeClock()
        out = io.StringIO()
        limiter = RateLimiter(clock=clock.time, out=out, wait_for_stop=clock.wait)
        limiter.pause_until(clock.now + 2965)

        limiter.wait()

        output = out.getvalue()
        self.assertIn("Rate limit reached: pausing until", output)
        self.assertIn("(49m 25s)", output)
        # Not a terminal: progress is reported every minute rather than every second
        self.assertIn("resuming at", output)
        self.assertLess(output.count("resuming at"), 60)

    def test_announces_a_pause_once_when_it_is_extended_slightly(self):
        clock = FakeClock()
        out = io.StringIO()
        limiter = RateLimiter(clock=clock.time, out=out, wait_for_stop=clock.wait)
        limiter.pause_until(clock.now + 600)

        # Another worker is throttled a moment later, moving the pause back by a second
        def wait_and_extend(seconds):
            if clock.now == 1000.0:
                limiter.pause_until(clock.now + 601)
            return clock.wait(seconds)

        limiter._wait_for_stop = wait_and_extend
        limiter.wait()

        self.assertEqual(out.getvalue().count("Rate limit reached"), 1)
        self.assertGreaterEqual(clock.now, 1601)

    def test_gives_up_on_server_errors_after_retry_limit(self):
        clock = FakeClock()
        client, requests = fake_client(clock, [server_error()] * (MAX_RETRIES + 5))

        with self.assertRaisesRegex(RuntimeError, "HTTP 503"):
            client._request("GET", "https://example.invalid/packages/")
        self.assertEqual(len(requests), MAX_RETRIES + 1)

    def test_retries_dropped_connections(self):
        clock = FakeClock()
        client, requests = fake_client(clock, [http.client.RemoteDisconnected("closed"), ok({"done": True})])

        body, _ = client._request("GET", "https://example.invalid/packages/")

        self.assertEqual(body, {"done": True})
        self.assertEqual(len(requests), 2)

    def test_waits_at_least_one_second_when_throttled(self):
        self.assertEqual(throttle_delay(headers({"Retry-After": "0.0062"}), now=0), 1.0)
        self.assertEqual(throttle_delay(headers({"Retry-After": "30"}), now=0), 30.0)
        self.assertEqual(throttle_delay(headers({"X-RateLimit-Reset": "2965"}), now=0), 2965.0)


def package(commit, days_ago=1, repository="tedge-main", identifier=None):
    return Package(
        commit=commit,
        uploaded_at=NOW - datetime.timedelta(days=days_ago),
        repository=repository,
        identifier=identifier or f"{commit}-{repository}-{days_ago}",
        version=f"2.0.0~1+{commit}",
    )


def select(commits, keep=None, max_age_days=None):
    return [c.commit for c in select_commits_to_remove(commits, keep=keep, max_age_days=max_age_days, now=NOW)]


class FakeClock:
    def __init__(self):
        self.now = 1000.0

    def time(self):
        return self.now

    def wait(self, seconds):
        self.now += seconds
        return False


class FakeResponse(io.BytesIO):
    def __init__(self, body, response_headers):
        super().__init__(json.dumps(body).encode())
        self.headers = response_headers

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False


def headers(values=None):
    message = email.message.Message()
    for key, value in (values or {}).items():
        message[key] = value
    return message


def ok(body, response_headers=None):
    return FakeResponse(body, headers(response_headers))


def throttled(retry_after):
    return urllib.error.HTTPError("url", 429, "Too Many Requests", headers({"Retry-After": retry_after}), io.BytesIO(b"{}"))


def server_error():
    return urllib.error.HTTPError("url", 503, "Service Unavailable", headers(), io.BytesIO(b"{}"))


def fake_client(clock, responses):
    """Returns a client answering with `responses`, and the list of times at which requests were sent"""
    responses = list(responses)
    requests = []

    def urlopen(request, timeout):
        requests.append(clock.now)
        response = responses.pop(0)
        if isinstance(response, Exception):
            raise response
        return response

    limiter = RateLimiter(clock=clock.time, out=io.StringIO(), wait_for_stop=clock.wait)
    return CloudsmithClient("owner", "key", limiter=limiter, urlopen=urlopen), requests


if __name__ == "__main__":
    unittest.main()
