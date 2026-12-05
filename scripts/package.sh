#!/usr/bin/env bash
# Builds .deb, .rpm and .apk packages of tocat.
#
# Environment:
#   FORMATS     packagers to run, default "deb rpm apk"
#   OUT         output directory, default target/packages
#   MAINTAINER  "Name <email>", default from git config
#
# Alongside the packages it writes SHA256SUMS, covering exactly the packages
# this run built, and a <package>.sha256 for each, all for `sha256sum -c`.

set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

target=x86_64-unknown-linux-musl
out=${OUT:-$root/target/packages}
read -r -a formats <<<"${FORMATS:-deb rpm apk}"

if [[ -z ${CC_x86_64_unknown_linux_musl:-} ]]; then
  echo "CC_x86_64_unknown_linux_musl is not set: run this inside 'nix develop'" >&2
  echo "or point it at a musl C compiler" >&2
  exit 1
fi

if ! command -v nfpm >/dev/null; then
  echo "nfpm not found: run this inside 'nix develop'" >&2
  exit 1
fi

pkgid=$(cargo pkgid -p tocat)
export VERSION=${pkgid##*[#@]}
export ARCH=amd64
if [[ -z ${MAINTAINER:-} ]]; then
  name=$(git config user.name || true)
  email=$(git config user.email || true)
  if [[ -z $name || -z $email ]]; then
    echo "MAINTAINER is not set and git config has no user.name or user.email" >&2
    exit 1
  fi
  MAINTAINER="$name <$email>"
fi
export MAINTAINER
# nfpm stamps file times and the build date from this. The dev shell sets it
# to 1980, so pin it to the commit being packaged instead.
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
export SOURCE_DATE_EPOCH

# nfpm does not expand variables in contents paths, so packaging/tocat.yaml
# names target/$target/dist literally.
cargo build --locked --profile dist --target "$target" -p tocat

# Packages land in a fresh directory first, so SHA256SUMS lists this run's
# files and never a stale package left in $out by an earlier version.
work=$root/target/packaging
rm -rf "$work"
mkdir -p "$work" "$out"
for format in "${formats[@]}"; do
  nfpm package --config packaging/tocat.yaml \
    --packager "$format" --target "$work/"
done

(
  cd "$work"
  for package in *; do
    sha256sum -- "$package" >"$package.sha256"
  done
  cat -- *.sha256 >SHA256SUMS
)
mv -f "$work"/* "$out"/
cat "$out/SHA256SUMS"
