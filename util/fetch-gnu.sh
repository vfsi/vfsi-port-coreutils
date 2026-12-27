#!/bin/bash
set -eo pipefail
ver="9.12"
repo=https://github.com/coreutils/coreutils
curl -fL "${repo}/releases/download/v${ver}/coreutils-${ver}.tar.xz" | tar --strip-components=1 -xJf -

# TODO stop backporting tests from master at GNU coreutils > $ver
backport=(
  # https://github.com/coreutils/coreutils/issues/355
  env/env.sh
  env/printenv.sh
)
# Fetch directly from the raw host. A failed redirect can otherwise leave
# an XML error response in place of a test and look like a regression.
for f in "${backport[@]}"; do
  curl -fsSL --retry 4 --retry-all-errors --output "tests/$f.tmp" \
    "https://raw.githubusercontent.com/coreutils/coreutils/refs/heads/master/tests/$f"
  test -s "tests/$f.tmp"
  bash -n "tests/$f.tmp"
  cat "tests/$f.tmp" > "tests/$f"
  rm "tests/$f.tmp"
done

# A test that does not exist in $ver at all is absent from its test list, so
# `make check` would silently never run it.  Register those in both the automake
# input and the generated Makefile.in: configure derives Makefile from the
# latter, and build-gnu.sh deliberately keeps automake from re-running.
for f in "${backport[@]}"; do
  grep -qF "tests/$f" tests/local.mk ||
    sed -i "s|^all_tests =.*|&\n  tests/$f\t\t\t\t\\\\|" tests/local.mk
  grep -qF "tests/$f" Makefile.in ||
    sed -i "s|^all_tests =.*|&\n  tests/$f\t\t\t\t\\\\|" Makefile.in
done

# Tests that master moved or rewrote: the $ver copy expects the old behavior and
# contradicts its backported replacement, so drop it from the test lists.
superseded=(
  misc/printenv.sh # replaced by env/printenv.sh
)
for f in "${superseded[@]}"; do
  sed -i "\|^  tests/${f}[[:space:]]|d" tests/local.mk Makefile.in
done
