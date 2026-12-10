#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail

fail() { printf '%s\n' "$*" >&2; exit 1; }
if (($# < 2 || $# > 3)); then
  fail "Usage: $0 <linux-x86_64-binary> <output-directory> [vX.Y.Z]"
fi

project_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
binary=$1
output=$2
expected_tag=${3:-}
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail 'Run packaging on Linux x86_64.'
[[ -f $binary && -x $binary ]] || fail "Missing executable: $binary"
elf_header=$(LC_ALL=C readelf -h -- "$binary")
[[ $elf_header == *'Machine:'*'Advanced Micro Devices X86-64'* ]] || fail 'Expected an x86_64 ELF binary.'

# The packaged binary is the source of truth for its version.
version_output=$("$binary" --version)
[[ $version_output =~ ^wechat-ui-daemon\ ([0-9]+\.[0-9]+\.[0-9]+)$ ]] ||
  fail 'Expected a daemon binary with a stable X.Y.Z version.'
tag=v${BASH_REMATCH[1]}
[[ -z $expected_tag || $expected_tag == "$tag" ]] ||
  fail "Tag $expected_tag does not match binary version $tag."

bundle=wechat-ui-daemon-$tag-linux-x86_64
archive=$bundle.tar.gz
staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT
install -d -- "$staging/$bundle/scripts" "$staging/$bundle/deploy"
install -m 0755 -- "$binary" "$staging/$bundle/wechat-ui-daemon"
install -m 0755 -- "$project_root"/scripts/install{,-ubuntu-deps}.sh "$staging/$bundle/scripts/"
install -m 0755 -- "$project_root/scripts/enable-https.sh" "$staging/$bundle/scripts/"
install -m 0644 -- "$project_root/LICENSE" "$staging/$bundle/"
install -m 0644 -- "$project_root/deploy/wechat-ui-daemon.service.in" "$staging/$bundle/deploy/"

tar -C "$staging" --owner=0 --group=0 -czf "$staging/$archive" "$bundle"
(cd -- "$staging" && sha256sum "$archive" > SHA256SUMS)
mkdir -p -- "$output"
mv -- "$staging/$archive" "$staging/SHA256SUMS" "$output/"
printf '%s\n' "$output/$archive" "$output/SHA256SUMS"
