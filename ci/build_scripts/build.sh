#!/usr/bin/env bash
# Allow user to use a more modern (locally) installed bash
# version by adding it to their PATH variable.

# Note: Don't use the -u option (for undefined variables), as the handling
# of empty arrays across bash versions is very inconsistent (e.g. Bash v3),
# and we rely on this to add optional arguments in this script. Bash v3 is still
# the default for some reason on MacOS as of 13.2.1 (Ventura).
# References: https://stackoverflow.com/questions/7577052/bash-empty-array-expansion-with-set-u
set -eo pipefail

# enable debugging  by default in ci
if [ "$CI" = "true" ]; then
    set -x
fi

help() {
  cat <<EOF
Compile and build the tedge components and linux packages.
Cross is automatically used if you are trying to build for a foreign target (e.g. build for arm64 on a x86_64 machine)

By default, if the project is cloned using git (with all history), the version will be determined
via the tag and git history (e.g. using "git describe"). This enable the version to be automatically
incremented between official releases.

Alternatively, if you would like to set a custom version (for development/testing purposes), you can set
the 'GIT_SEMVER' environment variable before calling this script.

Usage:
    $0 [TARGET]

Args:
    TARGET   RUST target architecture which can be a value listed from the command 'rustc --print target-list'
             If left blank then the TARGET will be set to the linux musl variant appropriate for your machine.
             For example, if building on MacOS M1, 'aarch64-unknown-linux-musl' will be selected, for linux x86_64,
             'x86_64-unknown-linux-musl' will be selected.

    Example TARGET values:

        Linux MUSL variants
        * x86_64-unknown-linux-musl
        * aarch64-unknown-linux-musl
        * armv7-unknown-linux-musleabihf
        * arm-unknown-linux-musleabihf

        Linux GNU variants
        * x86_64-unknown-linux-gnu
        * aarch64-unknown-linux-gnu
        * armv7-unknown-linux-gnueabihf
        * arm-unknown-linux-gnueabihf

        Apple
        * aarch64-apple-darwin
        * x86_64-apple-darwin

Flags:
    --help|-h   Show this help
    --build-with <auto|zig|clang|native>    Choose which tooling to use to build the binaries. If set to 'auto',
                                            then the build tool will be selected based on the binary
    --bin <name>    Override which binary to build. By default the binaries form the package_list.sh will be used
    --features <list>   Cargo features to enable, e.g. 'tedge/mapper-config'
    --glibc-version <version>   GLIBC version to use when compiling for libc targets
    --profile <release|debug|dev-stripped>   Cargo build profile to use. Defaults to release. Use 'debug' for unoptimized builds with debug info, or 'dev-stripped' for unoptimized builds with symbols stripped
    --skip-build    Skip building the binaries and only package them (e.g. just create the linux packages)
    --package-types <csv_string>    CSV list of package types to build. Accepted values: deb, rpm, apk, ipk, tarball
                                    Defaults to all types supported by the given target
    --deb-arch <string>     Override the architecture used for the deb package
    --rpm-arch <string>     Override the architecture used for the rpm package
    --apk-arch <string>     Override the architecture used for the apk package
    --ipk-arch <string>     Override the architecture used for the ipk package
                            e.g. OpenWRT/opkg feeds mandate values such as 'aarch64_cortex-a53'

Env:
    GIT_SEMVER      Use a custom version when building the packages. Only use for dev/testing purposes!

Examples:
    $0
    # Build for the linux/musl target appropriate for the current CPU architecture

    $0 aarch64-unknown-linux-musl
    # Build for arm64 linux (musl)

    $0 aarch64-unknown-linux-musl --build-with clang
    # Build for arm64 linux (musl) using clang (for linux only)

    $0 x86_64-unknown-linux-musl
    # Build for x86_64 linux (musl)

    $0 armv7-unknown-linux-musleabihf
    # Build for armv7 (armhf) linux (musl)

    $0 arm-unknown-linux-musleabihf
    # Build for armv6 (armhf) linux (musl)

    $0 aarch64-unknown-linux-gnu
    # Build for arm64 linux (gnu lib)

    export GIT_SEMVER=0.9.0-experiment-0.1
    $0
    # Build using an manual version

    $0 aarch64-unknown-linux-musl --package-types ipk --ipk-arch aarch64_cortex-a53
    # Build only the ipk packages using an OpenWRT specific architecture
EOF
}

# Load the release package list as $RELEASE_PACKAGES, BINARIES
# shellcheck disable=SC1091
source ./ci/package_list.sh

TARGET="${TARGET:-}"
BUILD_WITH="${BUILD_WITH:-zig}"
BUILD_PROFILE="${BUILD_PROFILE:-release}"
COMMON_BUILD_OPTIONS=()
TOOLCHAIN="${TOOLCHAIN:-+1.92}"
# Note: Minimum version that is supported with riscv64gc-unknown-linux-gnu is 2.27
GLIBC_VERSION="${GLIBC_VERSION:-2.17}"
RISCV_GLIBC_VERSION="${RISCV_GLIBC_VERSION:-2.27}"
OVERRIDE_BINARIES=()
# Options which are passed through as-is to the packaging script
PACKAGE_ARGS=()
ARTIFACT_DIR="${ARTIFACT_DIR:-}"
ZIGLANG_BIN=()

BUILD=1

REST_ARGS=()
while [ $# -gt 0 ]
do
    case "$1" in
        --build-with)
            BUILD_WITH="$2"
            shift
            ;;
        --bin)
            OVERRIDE_BINARIES=( "$2" )
            shift
            ;;
        --features)
            COMMON_BUILD_OPTIONS+=("--features" "$2")
            shift
            ;;
        --toolchain)
            TOOLCHAIN="+$2"
            shift
            ;;
        --glibc-version)
            GLIBC_VERSION="$2"
            shift
            ;;
        --profile)
            BUILD_PROFILE="$2"
            shift
            ;;
        --skip-build)
            BUILD=0
            ;;
        --package-types)
            PACKAGE_ARGS+=("$1" "$2")
            shift
            ;;
        --deb-arch|--rpm-arch|--apk-arch|--ipk-arch)
            PACKAGE_ARGS+=("$1" "$2")
            shift
            ;;
        --artifact-dir)
            ARTIFACT_DIR="$2"
            shift
            ;;
        # deprecated option. To be removed after usage of it is removed from the build-workflow
        --skip-deprecated-packages)
            ;;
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

if [ ${#OVERRIDE_BINARIES[@]} -gt 0 ]; then
    # Override the list of binaries to build
    BINARIES=("${OVERRIDE_BINARIES[@]}")
fi

if [ $# -eq 1 ]; then
    TARGET="$1"
fi

if [ -z "$TARGET" ]; then
    TARGET=$(./ci/build_scripts/detect_target.sh)
fi

# Set version from scm
# Run before installing any dependencies so that it
# can be called from other tools without requiring cargo
# shellcheck disable=SC1091
source ./ci/build_scripts/version.sh

install_rust() {
    # Install toolchain if missing
    if command -V rustup >/dev/null 2>&1; then
        rustup toolchain install "${TOOLCHAIN//+/}" --no-self-update
    fi
}

install_zig_tools() {
    # zig provides better cross compiling support
    # shellcheck disable=SC2086
    cargo +stable install cargo-zigbuild --version ">=0.17.3"

    # Allow users to install zig by other package managers
    ZIGLANG_BIN=(
        zig
    )
    # cargo-zigbuild prefers the ziglang Python package to a zig binary on the PATH,
    # so if the package is installed, its version has to be supported too
    if python3 -m ziglang version &>/dev/null || ! zig version &>/dev/null; then
        # zig 0.15 crashes when linking the macOS binaries
        PIP_ROOT_USER_ACTION=ignore pip3 install "ziglang>=0.16,<0.18" --break-system-packages 2>/dev/null || PIP_ROOT_USER_ACTION=ignore pip3 install "ziglang>=0.16,<0.18"
        ZIGLANG_BIN=(
            python3
            -m
            ziglang
        )
    fi

    # Display zig version to help with debugging
    echo "zig version: $("${ZIGLANG_BIN[@]}" version 2>/dev/null ||:)"
}

build() {
    build_tool="$1"
    shift
    case "$build_tool" in
        zig|ziglang|cargo-zigbuild)
            # shellcheck disable=SC2086
            cargo-zigbuild $TOOLCHAIN zigbuild "$@"
            ;;
        clang)
            # shellcheck disable=SC2086
            mk/cargo.sh $TOOLCHAIN build "$@"
            ;;
        native|*)
            # shellcheck disable=SC2086
            cargo $TOOLCHAIN build "$@"
            ;;
    esac
}

configure_macos_cross_compile() {
    target="$1"

    # zig does not include the Apple frameworks, so link against stubs which list the symbols that are used
    target_env=$(echo "$target" | tr '[:lower:]-' '[:upper:]_')
    export "CARGO_TARGET_${target_env}_RUSTFLAGS=-L framework=$PWD/ci/build_scripts/macos-frameworks"

    # zig ignores the minimum macOS version requested by rustc, and defaults to a much newer one.
    # rustc prints its minimum version as MACOSX_DEPLOYMENT_TARGET=<version>
    # shellcheck disable=SC2086
    deployment_target=$(rustc $TOOLCHAIN --print deployment-target --target "$target")
    export "${deployment_target?}"
}

get_build_tool_for_binary() {
    # Different binaries have different requirements / build dependencies
    # which influence which build tools can be used.
    # Previously tedge has been using clang to build the binaries, so clang
    # should still be preferred to reduce risk of unexpected differences between
    # different compiler optimizations (not sure if this is true, but less changes are generally safer)
    binary="$1"
    case "$binary" in
        tedge-p11-server)
            echo "zig"
            ;;
        *)
            echo "clang"
    esac
}

get_target_for_binary() {
    binary_name="$1"
    target="$2"
    case "$binary_name" in
        tedge-p11-server)
            # requires gnu target as loading .so files requires to be dynamically compiled
            # This can return the same output, but this is fine as apple targets support
            # loading by default
            echo "${target//musl/gnu}"
            ;;
        *)
            echo "$target"
            ;;
    esac
}

if [ -z "$ARTIFACT_DIR" ]; then
    ARTIFACT_DIR="target/$TARGET/$BUILD_PROFILE"
fi
mkdir -p "$ARTIFACT_DIR"

if [ "$BUILD_PROFILE" = "release" ]; then
    COMMON_BUILD_OPTIONS+=("--release")
elif [ "$BUILD_PROFILE" = "debug" ]; then
    # The unstripped binaries are hundreds of MB, so the (uncompressed) packages are large and slow to install
    echo "WARNING: The 'debug' profile keeps debug info in the packaged binaries. Use 'dev-stripped' for much smaller packages unless you need it" >&2
else
    COMMON_BUILD_OPTIONS+=("--profile" "$BUILD_PROFILE")
fi

install_clang_if_required() {
    # Only install clang if it is not available to keep build times
    # quicker and avoiding unnecessary usage of sudo which is required to install packages
    # note: clang is required by bindgen
    if command -V ldconfig >/dev/null 2>&1; then
        # linux
        if ! grep -q "libclang.*\.so" < <(ldconfig -p 2>/dev/null); then
            # shellcheck disable=SC2086
            ./mk/install-build-tools.sh $TOOLCHAIN --target="$BINARY_TARGET"
        fi
    elif command -V brew >/dev/null 2>&1; then
        # macOS
        if ! brew list llvm >/dev/null 2>&1; then
            brew install llvm
        fi
        LLVM_DIR="$(brew --prefix)/opt/llvm/bin"
        if [ -d "$LLVM_DIR" ]; then
            export PATH="$LLVM_DIR:$PATH"
        fi
    fi
}

# build release for target
# GIT_SEMVER should be referenced in the build.rs scripts
if [ "$BUILD" = 1 ] && [ ${#BINARIES[@]} -gt 0 ]; then
    install_rust

    for name in "${BINARIES[@]}"; do
        BINARY_TARGET=$(get_target_for_binary "$name" "$TARGET")
        # shellcheck disable=SC2086
        rustup $TOOLCHAIN target add "$BINARY_TARGET"
        BUILD_DIR="target/$BINARY_TARGET/$BUILD_PROFILE"

        # Each binary should have its preferred build tool (unless if the user overrides this)
        BUILD_TOOL=$(get_build_tool_for_binary "$name")
        if [ -n "$BUILD_WITH" ] && [ "$BUILD_WITH" != "auto" ]; then
            BUILD_TOOL="$BUILD_WITH"
        fi

        case "$BUILD_TOOL" in
            zig)
                install_zig_tools
                install_clang_if_required

                case "$BINARY_TARGET" in
                    riscv64gc-unknown-linux-musl)
                        # find ziglang includes files and provide the paths to bindgen otherwise the
                        # rquickjs bindgen build step will fail due to missing dependencies
                        ZIGLANG_LIB_DIR=$("${ZIGLANG_BIN[@]}" env | awk -F"\"" '/.lib_dir/ {print $2}')
                        
                        # Explicitly set the target due to a different between rust and bindgen targets for riscv64
                        # note: BINDGEN_EXTRA_CLANG_ARGS is used instead of the target specific bindgen env variable
                        # as it is not respected
                        export BINDGEN_EXTRA_CLANG_ARGS="
                            --target=riscv64-unknown-linux-musl
                            -I\"$ZIGLANG_LIB_DIR/libc/include/riscv-linux-gnu\"
                            -I\"$ZIGLANG_LIB_DIR/libc/include/generic-glibc\"
                            "
                        ;;
                    riscv64gc-unknown-linux-gnu)
                        # Explicitly set the target due to a different between rust and bindgen targets for riscv64
                        # note: BINDGEN_EXTRA_CLANG_ARGS is used instead of the target specific bindgen env variable
                        # as it is not respected
                        ZIGLANG_LIB_DIR=$("${ZIGLANG_BIN[@]}" env | awk -F"\"" '/.lib_dir/ {print $2}')
                        export BINDGEN_EXTRA_CLANG_ARGS="
                            --target=riscv64-unknown-linux-gnu
                            -I\"$ZIGLANG_LIB_DIR/libc/include/riscv-linux-gnu\"
                            -I\"$ZIGLANG_LIB_DIR/libc/include/generic-glibc\"
                            "
                        # riscv is a newer processor so the minimum glibc version is higher than for other targets
                        if [ -n "$RISCV_GLIBC_VERSION" ]; then
                            BINARY_TARGET="${BINARY_TARGET}.${RISCV_GLIBC_VERSION}"
                        fi
                        ;;
                    *-apple-darwin)
                        if [ "$(uname -s)" != "Darwin" ]; then
                            configure_macos_cross_compile "$BINARY_TARGET"
                        fi
                        ;;
                    *gnu*)
                        if [ -n "$GLIBC_VERSION" ]; then
                            BINARY_TARGET="${BINARY_TARGET}.${GLIBC_VERSION}"
                        fi
                        ;;
                esac
                ;;
            clang)
                # shellcheck disable=SC2086
                ./mk/install-build-tools.sh $TOOLCHAIN --target="$BINARY_TARGET"
                ;;
            *)
                ;;
        esac

        build "$BUILD_TOOL" --target="$BINARY_TARGET" "${COMMON_BUILD_OPTIONS[@]}" --bin "$name"
        if [ "$BUILD_DIR" != "$ARTIFACT_DIR" ]; then
            cp "$BUILD_DIR/$name" "$ARTIFACT_DIR/"
        fi
    done
fi

# Create release packages (e.g. linux packages like rpm, deb, apk etc.)
OUTPUT_DIR="$(dirname "$ARTIFACT_DIR")/packages"
PACKAGES=( "${RELEASE_PACKAGES[@]}" )
export BUILD_PROFILE
./ci/build_scripts/package.sh build "$TARGET" "${PACKAGES[@]}" --output "$OUTPUT_DIR" "${PACKAGE_ARGS[@]}"
