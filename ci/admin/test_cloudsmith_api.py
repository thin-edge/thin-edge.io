"""Tests for cloudsmith_api.py

Run with: python3 -m unittest discover -s ci/admin
"""

import email.message
import http.client
import io
import json
import unittest
import urllib.error
import urllib.parse
from dataclasses import dataclass
from typing import Optional

from cloudsmith_api import MAX_RETRIES
from cloudsmith_api import ApiError
from cloudsmith_api import CloudsmithClient
from cloudsmith_api import PackageRef
from cloudsmith_api import RateLimiter
from cloudsmith_api import run_bulk_action
from cloudsmith_api import throttle_delay


class RateLimitTest(unittest.TestCase):
    def test_keeps_retrying_throttled_requests_beyond_the_retry_limit(self):
        clock = FakeClock()
        responses = [throttled(retry_after="2")] * (MAX_RETRIES + 3) + [ok(bulk_result(["a"]))]
        client, sent = fake_client(clock, responses)

        count, _ = client.bulk_action("Delete", "tedge-main", ["a"])

        self.assertEqual(count, 1)
        self.assertEqual(len(sent), MAX_RETRIES + 4)
        # Each throttled request waited for the time the API asked for
        self.assertGreaterEqual(clock.now, 2 * (MAX_RETRIES + 3))

    def test_waits_until_reset_when_limit_is_used_up(self):
        clock = FakeClock()
        reset = clock.now + 3000
        used_up = {"X-RateLimit-Remaining": "0", "X-RateLimit-Limit": "5400", "X-RateLimit-Reset": str(reset)}
        client, sent = fake_client(clock, [ok([], used_up), ok([])])

        client.list_packages("tedge-main", "version:g")
        client.list_packages("tedge-main", "version:g")

        self.assertEqual([request.time for request in sent], [1000.0, reset])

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

        # Another worker is throttled a moment later, moving the pause back by a second
        def wait_and_extend(seconds):
            if clock.now == 1000.0:
                limiter.pause_until(clock.now + 601)
            return clock.wait(seconds)

        limiter = RateLimiter(clock=clock.time, out=out, wait_for_stop=wait_and_extend)
        limiter.pause_until(clock.now + 600)
        limiter.wait()

        self.assertEqual(out.getvalue().count("Rate limit reached"), 1)
        self.assertGreaterEqual(clock.now, 1601)

    def test_waits_at_least_one_second_when_throttled(self):
        for response_headers, expected in (
            ({"Retry-After": "0.0062"}, 1.0),
            ({"Retry-After": "30"}, 30.0),
            ({"X-RateLimit-Reset": "2965"}, 2965.0),
        ):
            with self.subTest(headers=response_headers):
                self.assertEqual(throttle_delay(headers(response_headers), now=0), expected)


class RetryTest(unittest.TestCase):
    def test_gives_up_on_server_errors_after_retry_limit(self):
        clock = FakeClock()
        client, sent = fake_client(clock, [server_error()] * (MAX_RETRIES + 5))

        with self.assertRaisesRegex(ApiError, "HTTP 503"):
            client.list_packages("tedge-main", "version:g")
        self.assertEqual(len(sent), MAX_RETRIES + 1)

    def test_retries_dropped_connections(self):
        clock = FakeClock()
        client, sent = fake_client(clock, [http.client.RemoteDisconnected("closed"), ok([{"slug_perm": "a"}])])

        items = client.list_packages("tedge-main", "version:g")

        self.assertEqual(items, [{"slug_perm": "a"}])
        self.assertEqual(len(sent), 2)

    def test_does_not_resend_actions_after_a_server_error(self):
        # The server may have carried out the first request, so sending it again could copy a package twice
        actions = {
            "bulk": lambda client: client.bulk_action("Copy", "tedge-main", ["a"], target_repository="tedge-release"),
            "single": lambda client: client.copy_package("tedge-main", "a", "tedge-release"),
        }
        for name, action in actions.items():
            for failure in (server_error(), http.client.RemoteDisconnected("closed")):
                with self.subTest(action=name, failure=failure):
                    client, sent = fake_client(FakeClock(), [failure, ok(bulk_result(["a"]))])

                    with self.assertRaises(ApiError):
                        action(client)
                    self.assertEqual(len(sent), 1)


class ListPackagesTest(unittest.TestCase):
    def test_lists_every_page(self):
        clock = FakeClock()
        pages = [ok([{"slug_perm": "a"}], {"X-Pagination-PageTotal": "3"}), ok([{"slug_perm": "b"}]), ok([{"slug_perm": "c"}])]
        client, _ = fake_client(clock, pages)

        items = client.list_packages("tedge-main", "version:g", workers=1)

        self.assertEqual([item["slug_perm"] for item in items], ["a", "b", "c"])

    def test_lists_oldest_packages_first(self):
        # Packages uploaded while the pages are read then go to the end, rather than moving others between pages
        clock = FakeClock()
        client, sent = fake_client(clock, [ok([])])

        client.list_packages("tedge-main", "version:g")

        self.assertEqual(sent[0].query["sort"], ["date"])

    def test_lists_a_package_once_when_it_moves_to_the_next_page(self):
        clock = FakeClock()
        pages = [
            ok([{"slug_perm": "a"}, {"slug_perm": "b"}], {"X-Pagination-PageTotal": "2"}),
            ok([{"slug_perm": "b"}, {"slug_perm": "c"}]),
        ]
        client, _ = fake_client(clock, pages)

        items = client.list_packages("tedge-main", "version:g", workers=1)

        self.assertEqual([item["slug_perm"] for item in items], ["a", "b", "c"])


class BulkActionTest(unittest.TestCase):
    def test_sends_target_repository_for_copies(self):
        clock = FakeClock()
        client, sent = fake_client(clock, [ok(bulk_result(["a", "b"]))])

        count, failures = client.bulk_action("Copy", "tedge-main", ["a", "b"], target_repository="tedge-release")

        self.assertEqual((count, failures), (2, {}))
        self.assertEqual(
            sent[0].body,
            {"action": "Copy", "repository": "tedge-main", "identifiers": ["a", "b"], "target_repository": "tedge-release"},
        )

    def test_copies_one_package_to_the_destination(self):
        clock = FakeClock()
        client, sent = fake_client(clock, [ok({})])

        client.copy_package("tedge-main", "abc", "tedge-release")

        self.assertEqual(sent[0].path, "/v1/packages/owner/tedge-main/abc/copy/")
        self.assertEqual(sent[0].body, {"destination": "tedge-release"})

    def test_batches_at_most_100_identifiers_per_repository(self):
        packages = [PackageRef("tedge-main", f"m{i}") for i in range(250)]
        packages += [PackageRef("tedge-main-armv6", f"v{i}") for i in range(3)]
        requests = []

        def action(repository, identifiers):
            requests.append((repository, list(identifiers)))
            return len(identifiers), {}

        count, failures = run_bulk_action(packages, action, "copied", workers=1)

        self.assertEqual((count, failures), (253, {}))
        self.assertEqual(
            sorted((repository, len(ids)) for repository, ids in requests),
            [("tedge-main", 50), ("tedge-main", 100), ("tedge-main", 100), ("tedge-main-armv6", 3)],
        )
        # Every package is sent exactly once, to its own repository
        sent = sorted(identifier for _, ids in requests for identifier in ids)
        self.assertEqual(sent, sorted(package.identifier for package in packages))

    def test_reports_failed_batches_and_packages_and_continues(self):
        packages = [PackageRef(repository, repository) for repository in ("ok", "partial", "refused", "garbled")]

        def action(repository, identifiers):
            if repository == "refused":
                raise ApiError("HTTP 403", 403)
            if repository == "garbled":
                raise ValueError("Expecting value: line 1 column 1")
            if repository == "partial":
                return 0, {"partial": {"detail": "locked"}}
            return len(identifiers), {}

        count, failures = run_bulk_action(packages, action, "deleted", workers=1)

        self.assertEqual(count, 1)
        self.assertEqual(sorted(failures), ["garbled", "partial", "refused"])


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


@dataclass
class SentRequest:
    time: float
    path: str
    query: dict
    body: Optional[dict]


def headers(values=None):
    message = email.message.Message()
    for key, value in (values or {}).items():
        message[key] = value
    return message


def ok(body, response_headers=None):
    return FakeResponse(body, headers(response_headers))


def bulk_result(actioned, failed=None):
    return {"packages_actioned": actioned, "packages_failed_to_action": failed or {}}


def throttled(retry_after):
    # A new error each time, as the client closes the errors it handles
    return lambda: urllib.error.HTTPError(
        "url", 429, "Too Many Requests", headers({"Retry-After": retry_after}), io.BytesIO(b"{}")
    )


def server_error():
    return lambda: urllib.error.HTTPError("url", 503, "Service Unavailable", headers(), io.BytesIO(b"{}"))


def fake_client(clock, responses):
    """Returns a client answering with `responses`, and the list of requests it sent"""
    responses = list(responses)
    sent = []

    def urlopen(request, timeout):
        url = urllib.parse.urlsplit(request.full_url)
        body = json.loads(request.data) if request.data else None
        sent.append(SentRequest(clock.now, url.path, urllib.parse.parse_qs(url.query), body))
        response = responses.pop(0)
        if callable(response):
            response = response()
        if isinstance(response, Exception):
            raise response
        return response

    limiter = RateLimiter(clock=clock.time, out=io.StringIO(), wait_for_stop=clock.wait)
    return CloudsmithClient("owner", "key", limiter=limiter, urlopen=urlopen), sent


if __name__ == "__main__":
    unittest.main()
