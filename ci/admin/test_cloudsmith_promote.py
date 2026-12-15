"""Tests for cloudsmith_promote.py

Run with: python3 -m unittest discover -s ci/admin
"""

import argparse
import pathlib
import unittest
from unittest import mock

import cloudsmith_promote
from cloudsmith_api import ApiError
from cloudsmith_promote import Copier
from cloudsmith_promote import ReleasePackage
from cloudsmith_promote import build_query
from cloudsmith_promote import format_versions
from cloudsmith_promote import missing_formats
from cloudsmith_promote import package_key
from cloudsmith_promote import plan_promotion
from cloudsmith_promote import release_packages
from cloudsmith_promote import release_version

VERSIONS_2_1_1 = {"alpine": "2.1.1-r0", "rpm": "2.1.1-1", "deb": "2.1.1", "raw": "2.1.1"}
RC_VERSIONS = {"alpine": "1.0.0_rc.1-r0", "rpm": "1.0.0~rc.1-1", "deb": "1.0.0~rc.1", "raw": "1.0.0-rc.1"}


class VersionTest(unittest.TestCase):
    def test_gets_each_format_version_from_version_script(self):
        self.assertEqual(format_versions("1.0.0-rc.1"), RC_VERSIONS)

    def test_official_release_uses_the_same_version_in_every_format(self):
        self.assertEqual(
            format_versions("2.1.1"), {"alpine": "2.1.1-r0", "rpm": "2.1.1-1", "deb": "2.1.1", "raw": "2.1.1"}
        )

    def test_accepts_release_versions(self):
        for version in ("2.1.1", "1.0.0-rc.1", "10.20.30-rc.12"):
            with self.subTest(version=version):
                self.assertEqual(release_version(version), version)

    def test_rejects_versions_which_are_not_releases(self):
        # version.sh would use `git describe` for an empty version, which names a development build
        for version in ("", "2.1", "2.1.1~44+gd46aba4", "v2.1.1", "2.1.1-rc1", "2.1.1 --help"):
            with self.subTest(version=version), self.assertRaises(argparse.ArgumentTypeError):
                release_version(version)

    def test_shows_why_the_version_script_failed(self):
        missing = pathlib.Path("/nonexistent/version.sh")
        with mock.patch.object(cloudsmith_promote, "VERSION_SCRIPT", missing):
            with self.assertRaisesRegex(RuntimeError, r"/nonexistent/version.sh .*failed: .*No such file"):
                format_versions("2.1.1")


class SelectPackagesTest(unittest.TestCase):
    def test_query_matches_each_format_by_its_own_version(self):
        self.assertEqual(
            build_query(RC_VERSIONS),
            "(version:^1.0.0_rc.1-r0$ AND format:alpine) OR (version:^1.0.0~rc.1-1$ AND format:rpm)"
            " OR (version:^1.0.0~rc.1$ AND format:deb) OR (version:^1.0.0-rc.1$ AND format:raw)",
        )

    def test_keeps_only_packages_with_the_exact_release_version(self):
        items = [
            item("deb", "1.0.0~rc.1", "tedge_1.0.0~rc.1_arm64.deb"),
            item("rpm", "1.0.0~rc.1-1", "tedge-1.0.0~rc.1-1.aarch64.rpm"),
            # Development builds of the release candidate
            item("deb", "1.0.0~rc.1~5+gabcdef0", "tedge_1.0.0~rc.1~5+gabcdef0_arm64.deb"),
            # The deb version, but not a deb package
            item("alpine", "1.0.0~rc.1", "tedge-1.0.0~rc.1.apk"),
        ]
        selected = release_packages(items, RC_VERSIONS)
        self.assertEqual(
            [p.filename for p in selected], ["tedge_1.0.0~rc.1_arm64.deb", "tedge-1.0.0~rc.1-1.aarch64.rpm"]
        )


class PlanPromotionTest(unittest.TestCase):
    def test_skips_packages_already_in_the_release_repository(self):
        source = [package("deb", "a.deb", "s1"), package("deb", "b.deb", "s2"), package("rpm", "a.rpm", "s3")]
        target = [package("deb", "a.deb", "t1")]

        to_copy, already = plan_promotion(source, target)

        self.assertEqual([p.identifier for p in to_copy], ["s2", "s3"])
        self.assertEqual([p.identifier for p in already], ["s1"])

    def test_copies_architectures_which_share_a_filename_with_a_promoted_package(self):
        # Alpine packages of every architecture are named alike, e.g. tedge-2.1.1-r0.apk
        source = release_packages(
            [
                item("alpine", "2.1.1-r0", "tedge-2.1.1-r0.apk", identifier="x86_64", architecture="x86_64"),
                item("alpine", "2.1.1-r0", "tedge-2.1.1-r0.apk", identifier="aarch64", architecture="aarch64"),
            ],
            VERSIONS_2_1_1,
        )
        target = release_packages(
            [item("alpine", "2.1.1-r0", "tedge-2.1.1-r0.apk", identifier="copied", architecture="x86_64")],
            VERSIONS_2_1_1,
        )

        to_copy, already = plan_promotion(source, target)

        self.assertEqual([p.identifier for p in to_copy], ["aarch64"])
        self.assertEqual([p.identifier for p in already], ["x86_64"])

    def test_raw_packages_with_the_same_filename_are_told_apart_by_name(self):
        source = release_packages(
            [
                item("raw", "2.1.1", "tedge.tar.gz", identifier="arm", name="tedge-armv7"),
                item("raw", "2.1.1", "tedge.tar.gz", identifier="x86", name="tedge-i386"),
            ],
            VERSIONS_2_1_1,
        )
        target = release_packages([item("raw", "2.1.1", "tedge.tar.gz", name="tedge-armv7")], VERSIONS_2_1_1)

        to_copy, _ = plan_promotion(source, target)

        self.assertEqual([p.identifier for p in to_copy], ["x86"])

    def test_package_copied_with_a_new_checksum_is_already_promoted(self):
        # rpm packages are signed again with the target repository's key
        source = item("rpm", "2.1.1-1", "tedge-2.1.1-1.x86_64.rpm", architecture="x86_64", checksum="signed-for-tedge-main")
        target = item("rpm", "2.1.1-1", "tedge-2.1.1-1.x86_64.rpm", architecture="x86_64", checksum="signed-for-tedge-release")
        self.assertEqual(package_key(source), package_key(target))

    def test_reports_formats_with_no_packages(self):
        packages = [package("deb", "a.deb"), package("rpm", "a.rpm")]
        self.assertEqual(missing_formats(packages), ["alpine", "raw"])

    def test_complete_release_has_no_missing_formats(self):
        packages = [package(fmt, f"a.{fmt}") for fmt in ("alpine", "rpm", "deb", "raw")]
        self.assertEqual(missing_formats(packages), [])


class CopierTest(unittest.TestCase):
    def test_copies_in_bulk(self):
        client = FakeCopyClient()

        result = Copier(client, "tedge-release").copy("tedge-main", ["a", "b"])

        self.assertEqual(result, (2, {}))
        self.assertEqual(client.bulk_calls, [("tedge-main", ["a", "b"], "tedge-release")])
        self.assertEqual(client.single_calls, [])

    def test_copies_one_at_a_time_when_the_bulk_copy_is_refused(self):
        client = FakeCopyClient(bulk_error=ApiError("HTTP 400: unsupported action", 400), single_failures={"b"})
        copier = Copier(client, "tedge-release")

        first = copier.copy("tedge-main", ["a", "b"])
        second = copier.copy("tedge-main", ["c"])

        self.assertEqual(first[0], 1)
        self.assertEqual(list(first[1]), ["b"])
        self.assertEqual(second, (1, {}))
        # Once refused, the bulk copy is not tried again
        self.assertEqual(len(client.bulk_calls), 1)
        self.assertEqual(client.single_calls, [("tedge-main", "a", "tedge-release"), ("tedge-main", "b", "tedge-release"), ("tedge-main", "c", "tedge-release")])

    def test_does_not_copy_one_at_a_time_after_a_server_error(self):
        # The bulk copy may have been carried out, so the batch fails and the next run skips what was copied
        for error in (ApiError("HTTP 503", 503), ApiError("Connection reset")):
            with self.subTest(error=error):
                client = FakeCopyClient(bulk_error=error)
                with self.assertRaises(ApiError):
                    Copier(client, "tedge-release").copy("tedge-main", ["a"])
                self.assertEqual(client.single_calls, [])


class FakeCopyClient:
    def __init__(self, bulk_error=None, single_failures=()):
        self.bulk_error = bulk_error
        self.single_failures = set(single_failures)
        self.bulk_calls = []
        self.single_calls = []

    def bulk_action(self, action, repository, identifiers, target_repository=None):
        assert action == "Copy"
        self.bulk_calls.append((repository, list(identifiers), target_repository))
        if self.bulk_error:
            raise self.bulk_error
        return len(identifiers), {}

    def copy_package(self, repository, identifier, destination):
        self.single_calls.append((repository, identifier, destination))
        if identifier in self.single_failures:
            raise ApiError("HTTP 409: duplicate", 409)


def item(fmt, version, filename, identifier=None, name="tedge", architecture=None, checksum=None):
    return {
        "format": fmt,
        "version": version,
        "name": name,
        "filename": filename,
        "architectures": [{"name": architecture}] if architecture else [],
        "distro": None,
        "distro_version": None,
        "checksum_sha256": checksum or filename,
        "slug_perm": identifier or filename,
    }


def package(fmt, filename, identifier=None):
    return ReleasePackage(format=fmt, filename=filename, key=(fmt, filename), identifier=identifier or filename)


if __name__ == "__main__":
    unittest.main()
