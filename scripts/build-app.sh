#!/usr/bin/env bash
# Assemble the macOS .app bundle for Heterion Code (hc-gpui).
#
# Usage: scripts/build-app.sh [--no-build]
#
#   --no-build   skip cargo and reuse the release binary already in target/release
#
# The bundle is signed ad-hoc (not notarized) and runs on the machine that built it.
# Bundle output goes to target/dist/ (covered by /target/ in .gitignore).
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"

APP_NAME="Heterion Code"
APP_BIN_NAME="hc-gpui"
BUNDLE_ID="com.heterion.code"
DIST_DIR="$REPO/target/dist"
APP_DIR="$DIST_DIR/$APP_NAME.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

PACKAGING_DIR="$REPO/packaging"
ICON_DIR="$PACKAGING_DIR/icons"
INFO_PLIST_SRC="$PACKAGING_DIR/Info.plist"

die() {
	echo "build-app: $*" >&2
	exit 1
}

usage() {
	cat <<'EOF'
Usage: scripts/build-app.sh [--no-build]

  --no-build   do not run cargo; reuse target/release/hc-gpui
EOF
}

NO_BUILD=0
for arg in "$@"; do
	case "$arg" in
	--no-build) NO_BUILD=1 ;;
	-h | --help)
		usage
		exit 0
		;;
	*) die "unknown argument: $arg (try --help)" ;;
	esac
done

CARGO_BIN="${CARGO:-}"
if [ -z "$CARGO_BIN" ]; then
	if command -v netac-cargo >/dev/null 2>&1; then
		CARGO_BIN="netac-cargo"
	elif [ -x "$HOME/.local/bin/netac-cargo" ]; then
		CARGO_BIN="$HOME/.local/bin/netac-cargo"
	else
		CARGO_BIN="cargo"
	fi
fi

if [ "$NO_BUILD" -eq 0 ]; then
	echo "== build hc-gpui ($CARGO_BIN) =="
	"$CARGO_BIN" build --locked --release -p "$APP_BIN_NAME"
fi

APP_BIN="$REPO/target/release/$APP_BIN_NAME"
[ -f "$APP_BIN" ] || die "no release binary at $APP_BIN — run without --no-build first"
[ -d "$ICON_DIR" ] || die "missing icon set: $ICON_DIR (run packaging/icon-src/make-icons.sh)"
[ -f "$ICON_DIR/icon.icns" ] || die "missing $ICON_DIR/icon.icns"
[ -f "$INFO_PLIST_SRC" ] || die "missing bundle metadata: $INFO_PLIST_SRC"

# Guard the one destructive step: only ever remove our .app inside target/dist.
case "$APP_DIR" in
"$DIST_DIR"/*.app) ;;
*) die "refusing to remove $APP_DIR" ;;
esac

echo "== assemble =="
rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"

cp "$APP_BIN" "$MACOS_DIR/$APP_BIN_NAME"
chmod +x "$MACOS_DIR/$APP_BIN_NAME"
cp "$ICON_DIR/icon.icns" "$ICON_DIR/icon.png" "$RESOURCES_DIR/"
cp "$INFO_PLIST_SRC" "$CONTENTS_DIR/Info.plist"

echo "== sign (ad-hoc, not notarized) =="
codesign --force --sign - "$MACOS_DIR/$APP_BIN_NAME"
codesign --force --deep --sign - "$APP_DIR"

echo "== verify =="
[ -x "$MACOS_DIR/$APP_BIN_NAME" ] || die "$APP_BIN_NAME is not executable"
plutil -lint "$CONTENTS_DIR/Info.plist" >/dev/null || die "Info.plist does not parse"

plist_exe="$(plutil -extract CFBundleExecutable raw -o - "$CONTENTS_DIR/Info.plist")"
[ "$plist_exe" = "$APP_BIN_NAME" ] || die "Info.plist executable is $plist_exe, expected $APP_BIN_NAME"

plist_id="$(plutil -extract CFBundleIdentifier raw -o - "$CONTENTS_DIR/Info.plist")"
[ "$plist_id" = "$BUNDLE_ID" ] || die "Info.plist identifier is $plist_id, expected $BUNDLE_ID"

codesign --verify --deep --strict "$APP_DIR" || die "bundle does not verify against its signature"

echo
echo "bundle: $APP_DIR"
echo "run:    open '$APP_DIR'"
