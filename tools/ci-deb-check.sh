#!/usr/bin/env bash
# ci-deb-check.sh DEB - installs a Hoppy .deb in a clean Ubuntu container (CI job `deb-install`,
# .github/workflows/ci.yml, as root) and checks it the way a user's machine would see it:
#   apt-get install ./DEB (dependencies resolve from the archive), expected files in dpkg -L,
#   desktop-file-validate on every .desktop, appstreamcli validate on the metainfo (and its
#   launchable naming a packaged .desktop), hoppy --version, the CLI not linking WebKitGTK,
#   clean removal. lintian findings become warning annotations only (never a failure).
# Failures become ::error annotations (agents read annotations, not logs).
set -u
deb=$1
export DEBIAN_FRONTEND=noninteractive
. /etc/os-release
label="deb on Ubuntu $VERSION_ID"
log=$PWD/deb-check.log
fail=0
err() { echo "::error title=$label::$1"; fail=1; }

run() { # run a command, keep its output in the log; on failure annotate and stop
  local what=$1; shift
  echo "== $what" | tee -a "$log"
  "$@" >>"$log" 2>&1 && return 0
  bash "$(dirname "$0")/ci-annotate.sh" "$label: $what" "$log" 30
  exit 1
}

run "apt-get update" apt-get update -q
run "validators" apt-get install -y -q --no-install-recommends desktop-file-utils appstream lintian binutils
# Recommends on, like a desktop install from App Center.
run "apt-get install ./$(basename "$deb")" apt-get install -y -q "./$deb"

files=$(dpkg -L hoppy)
for f in /usr/bin/hoppy /usr/bin/hoppyw /usr/lib/hoppy/install-update \
  /usr/share/polkit-1/actions/app.hoppy.update.policy \
  /usr/share/metainfo/app.hoppy.Hoppy.metainfo.xml \
  /usr/share/nautilus-python/extensions/hoppy.py /usr/share/contractor/hoppy.contract \
  /usr/share/icons/hicolor/scalable/apps/hoppy.svg /usr/share/icons/hicolor/256x256/apps/hoppy.png \
  /usr/share/doc/hoppy/LICENSE; do
  grep -qx "$f" <<<"$files" || err "missing from the package: $f"
  # Container images exclude /usr/share/doc from installs (dpkg path-exclude).
  [[ $f == /usr/share/doc/* || -e $f ]] || err "not installed: $f"
done

desktops=$(grep -E '^/usr/share/applications/.+\.desktop$' <<<"$files")
[ -n "$desktops" ] || err "no .desktop file in /usr/share/applications"
for d in $desktops; do
  out=$(desktop-file-validate "$d" 2>&1) || err "desktop-file-validate $d: $out"
  [ -n "$out" ] && echo "::warning title=$label::desktop-file-validate $d: $out"
done

for m in $(grep -E '^/usr/share/metainfo/.+\.xml$' <<<"$files"); do
  out=$(appstreamcli validate --no-net "$m" 2>&1) || err "appstreamcli validate $m:%0A${out//$'\n'/%0A}"
  # The launchable must name a .desktop file of this package (desktop id = file name).
  for id in $(sed -n 's|.*<launchable type="desktop-id">\(.*\)</launchable>.*|\1|p' "$m"); do
    grep -qx "/usr/share/applications/$id" <<<"$files" || err "$m: launchable $id is not in /usr/share/applications"
  done
done

if v=$(hoppy --version 2>&1); then echo "hoppy --version: $v"; else err "hoppy --version failed: $v"; fi
# The CLI must stay usable without a desktop: it never links WebKitGTK/GTK (only hoppyw does).
readelf -d /usr/bin/hoppy | grep -qiE 'NEEDED.*(webkit|gtk)' && err "/usr/bin/hoppy links WebKitGTK/GTK"
[ "$(stat -c %U /usr/lib/hoppy/install-update)" = root ] || err "/usr/lib/hoppy/install-update is not root-owned"

# lintian: advisory only (a Rust binary trips a few generic tags), shown as warnings.
lintian --tag-display-limit 0 --suppress-tags no-manual-page "$deb" 2>/dev/null | grep -E '^[EW]: ' | head -n 9 |
  while IFS= read -r line; do echo "::warning title=lintian (Ubuntu $VERSION_ID)::$line"; done

run "apt-get remove hoppy" apt-get remove -y -q hoppy
for f in /usr/bin/hoppy /usr/bin/hoppyw /usr/share/metainfo/app.hoppy.Hoppy.metainfo.xml; do
  [ -e "$f" ] && err "still present after apt-get remove: $f"
done

[ "$fail" -eq 0 ] && echo "✓ $label: install, files, desktop entries, AppStream, --version, removal"
exit "$fail"
