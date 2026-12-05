#!/usr/bin/env bash
# Builds .deb, .rpm and .apk packages and .tar.gz archives of tocat, for the
# architecture of the machine it runs on, in two variants: tocat with every
# plugin, and tocat-nowasm with every plugin but wasm.
#
# Environment:
#   FORMATS     formats to build, default "deb rpm apk tar"
#   OUT         output directory, default target/packages
#   MAINTAINER  "Name <email>", default from git config
#
# Alongside the packages it writes SHA256SUMS, covering exactly the packages
# this run built, and a <package>.sha256 for each, all for `sha256sum -c`.

set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

case $(uname -m) in
x86_64)
  target=x86_64-unknown-linux-musl
  export ARCH=amd64
  ;;
aarch64 | arm64)
  target=aarch64-unknown-linux-musl
  export ARCH=arm64
  ;;
*)
  echo "no static target for $(uname -m)" >&2
  exit 1
  ;;
esac

out=${OUT:-$root/target/packages}
read -r -a formats <<<"${FORMATS:-deb rpm apk tar}"

# The cargo flags for each variant. The no-wasm list names schema again
# because --no-default-features turns it off.
variants=(tocat tocat-nowasm)
declare -A features=(
  [tocat]=""
  [tocat-nowasm]="--no-default-features --features all-plugins-no-wasm,schema"
)

cc_var=CC_${target//-/_}
if [[ -z ${!cc_var:-} ]]; then
  echo "$cc_var is not set: run this inside 'nix develop'" >&2
  echo "or point it at a musl C compiler" >&2
  exit 1
fi

if ! command -v nfpm >/dev/null; then
  echo "nfpm not found: run this inside 'nix develop'" >&2
  exit 1
fi

pkgid=$(cargo pkgid -p tocat)
export VERSION=${pkgid##*[#@]}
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
# nfpm stamps file times and the build date from this, and the archives use it
# for every entry. The dev shell sets it to 1980, so pin it to the commit being
# packaged instead.
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
export SOURCE_DATE_EPOCH

# Binaries are staged per variant at paths that do not depend on the
# architecture, because nfpm does not expand variables in contents paths and
# packaging/*.yaml name them literally. Finished files land in a fresh
# directory first, so SHA256SUMS lists this run's files and never a stale one
# left in $out by an earlier version.
work=$root/target/packaging
stage=$work/stage
built=$work/out
rm -rf "$work"
mkdir -p "$stage" "$built" "$out"

# Every variant builds to the same path, so each is copied out before the next.
for variant in "${variants[@]}"; do
  read -r -a flags <<<"${features[$variant]}"
  cargo build --locked --profile dist --target "$target" -p tocat "${flags[@]}"
  install -D -m 0755 "target/$target/dist/tocat" "$stage/$variant/tocat"
done

# A tarball with one top-level directory named after itself. Modes, owners,
# order and times are all fixed, and gzip -n leaves the name and time out of
# its header, so the same commit gives the same archive on any machine.
#
# gzip rather than xz or zstd: the archives are for systems without a package
# manager to hand, and minimal images such as debian:stable-slim have gzip but
# no xz.
archive() {
  local variant=$1
  local name=$variant-$VERSION-$target
  local dir=$stage/archive/$name

  install -D -m 0755 "$stage/$variant/tocat" "$dir/tocat"
  install -m 0644 LICENSE-MIT LICENSE-APACHE tocat.schema.json \
    crates/tocat-cli/README.md "$dir/"

  tar --format=gnu --sort=name --mtime="@$SOURCE_DATE_EPOCH" \
    --owner=0 --group=0 --numeric-owner --mode=u+rwX,go+rX,go-w \
    -C "$stage/archive" -cf - "$name" |
    gzip -9 -n >"$built/$name.tar.gz"
}

for format in "${formats[@]}"; do
  for variant in "${variants[@]}"; do
    case $format in
    tar) archive "$variant" ;;
    *)
      nfpm package --config "packaging/$variant.yaml" \
        --packager "$format" --target "$built/"
      ;;
    esac
  done
done

(
  cd "$built"
  for file in *; do
    sha256sum -- "$file" >"$file.sha256"
  done
  cat -- *.sha256 >SHA256SUMS
)
mv -f "$built"/* "$out"/
cat "$out/SHA256SUMS"
