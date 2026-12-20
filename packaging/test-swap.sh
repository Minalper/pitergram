#!/bin/bash
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/Pitergram.app"
mkdir "$app"
touch "$app/old"
for result in fail success; do
  stage=$(mktemp -d "$work/.pitergram.XXXXXXXX")
  mkdir "$stage/Pitergram.app"
  touch "$stage/Pitergram.app/new"
  (source native/src/update/swap.sh; launch() { test "$result" = success || test -e "$1/old"; }; replace "$app" "$stage") || test "$result" = fail
  if test "$result" = fail; then test -e "$app/old"; else test -e "$app/new"; fi
done
