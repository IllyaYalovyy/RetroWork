#!/usr/bin/env bash
# Stands in for rustdoc where only its warnings count: Cargo runs the program
# named in RUSTDOC. It writes no pages. For each package that has pages,
# rustdoc writes the search index of all packages again, and the packages wait
# for each other for minutes.
#
# The option for this is not stable. The variable permits it to this process
# alone, so that Cargo builds nothing again.
export RUSTC_BOOTSTRAP=1
exec rustdoc -Z unstable-options --check "$@"
