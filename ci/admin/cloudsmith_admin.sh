#!/usr/bin/env bash
set -e

help() {
  cat <<EOF
Cloudsmith admin script to perform cleanups on the repositories

This script is not intended for common use, and should only be executed by an admin!

Usage:
    $0 <ACTION>

Args:
    ACTION     Which action to execute

ACTION

    cleanup     Remove development versions from the tedge-main and tedge-main-armv6 repositories.
                Runs ci/admin/cloudsmith_cleanup.py, which takes the remaining arguments,
                see: $0 cleanup --help

    promote     Promote already published packages from the dev repo to the release repo

Env:
    PUBLISH_TOKEN       Cloudsmith API token used for authorize the delete commands

Flags:
    --help|-h           Show this help

Examples:
    $0 cleanup --keep 30 --dry-run
    # Show which versions would be removed when keeping the 30 most recent

    $0 promote 1.2.3
    # Promote a version to the release repositories
EOF
}

if [ "$1" = cleanup ]; then
    shift
    exec python3 "$(dirname "$0")/cloudsmith_cleanup.py" "$@"
fi

REST_ARGS=()
while [ $# -gt 0 ]; do
    case "$1" in
        -h|--help)
            help
            exit 0
            ;;

        *)
            REST_ARGS+=("$1")
            ;;
    esac
    shift
done

# Only set if rest arguments are defined
if [ ${#REST_ARGS[@]} -gt 0 ]; then
    set -- "${REST_ARGS[@]}"
fi

if [ $# -lt 1 ]; then
    echo "Missing argument" >&2
    exit 1
fi

COMMAND="$1"
shift

COMMON_ARGS=()

if [ -n "$PUBLISH_TOKEN" ]; then
    COMMON_ARGS+=(
        --api-key "${PUBLISH_TOKEN}"
    )
fi

# Install tooling if missing
if ! [ -x "$(command -v cloudsmith)" ]; then
    echo 'Install cloudsmith cli' >&2
    if command -v pip3 &>/dev/null; then
        pip3 install --no-cache-dir --upgrade cloudsmith-cli
    elif command -v pip &>/dev/null; then
        pip install --no-cache-dir --upgrade cloudsmith-cli
    else
        echo "Could not install cloudsmith cli. Reason: pip3/pip is not installed"
        exit 2
    fi
fi

#
# Functions
#
promote_version() {
    #
    # Promote version from the main repo to the official release repo
    #

    # Get the versions
    # shellcheck disable=SC1091
    . ./ci/build_scripts/version.sh all --version "$1"

    if [ -z "$APK_VERSION" ]; then
        echo "APK_VERSION variable is empty" >&2
        return 1
    fi
    if [ -z "$RPM_VERSION" ]; then
        echo "RPM_VERSION variable is empty" >&2
        return 1
    fi
    if [ -z "$DEB_VERSION" ]; then
        echo "DEB_VERSION variable is empty" >&2
        return 1
    fi
    if [ -z "$TARBALL_VERSION" ]; then
        echo "TARBALL_VERSION variable is empty" >&2
        return 1
    fi

    # Build cloudsmith query using the different package version variants
    APK_VERSION_QUERY="(version:^${APK_VERSION}-r0\$ AND format:alpine)"
    RPM_VERSION_QUERY="(version:^${RPM_VERSION}-1\$ AND format:rpm)"
    DEB_VERSION_QUERY="(version:^${DEB_VERSION}\$ AND format:deb)"
    TARBALL_VERSION_QUERY="(version:^${TARBALL_VERSION}\$ AND format:raw)"
    query="$APK_VERSION_QUERY OR $RPM_VERSION_QUERY OR $DEB_VERSION_QUERY OR $TARBALL_VERSION_QUERY"

    if [ -z "$query" ]; then
        echo "Unknown package query"
        exit 1
    fi

    printf "Cloudsmith package selection query:\n    %s\n\n" "$query" >&2

    cloudsmith ls pkg thinedge/tedge-main -q "$query" -F json -l 500 \
    | jq '.data[] | .namespace + "/" + .repository + "/" + .slug' -r \
    | xargs -Ipackage cloudsmith cp "${COMMON_ARGS[@]}" --no-wait-for-sync "package" tedge-release

    cloudsmith ls pkg thinedge/tedge-main-armv6 -q "$query" -F json -l 500 \
    | jq '.data[] | .namespace + "/" + .repository + "/" + .slug' -r \
    | xargs -Ipackage cloudsmith cp "${COMMON_ARGS[@]}" --no-wait-for-sync "package" tedge-release-armv6
}

#
# Main
#
case "$COMMAND" in
    promote)
        if [ $# -lt 1 ]; then
            echo "Missing version. Please provide the version as the first positional argument" >&2
            exit 1
        fi
        promote_version "$1"
        ;;
    *)
        echo "Unknown action" >&2
        help
        exit 1
        ;;
esac
