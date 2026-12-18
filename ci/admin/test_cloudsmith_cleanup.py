"""Tests for cloudsmith_cleanup.py

Run with: python3 -m unittest discover -s ci/admin
"""

import datetime
import unittest

from cloudsmith_cleanup import Package
from cloudsmith_cleanup import group_by_commit
from cloudsmith_cleanup import parse_commit
from cloudsmith_cleanup import resolve_retention
from cloudsmith_cleanup import select_commits_to_remove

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


def package(commit, days_ago=1, repository="tedge-main", identifier=None):
    return Package(
        commit=commit,
        uploaded_at=NOW - datetime.timedelta(days=days_ago),
        repository=repository,
        identifier=identifier or f"{commit}-{repository}-{days_ago}",
        version=f"2.0.0~1+{commit}",
    )


def select(commits, keep=None, max_age_days=None):
    # As the script does: the options given, with the default applied when neither is
    keep, max_age_days = resolve_retention(keep, max_age_days)
    return [c.commit for c in select_commits_to_remove(commits, keep=keep, max_age_days=max_age_days, now=NOW)]


if __name__ == "__main__":
    unittest.main()
