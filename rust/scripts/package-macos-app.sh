#!/usr/bin/env bash
# Build rust/dist/lailaisay.app from the release lailaisay-app binary.
# Ad-hoc builds use a separate privacy identity (com.yikai.lailaisay.preview).
#
# On a Mac (Apple Silicon):
#   ./scripts/package-macos-app.sh
#   CODESIGN_IDENTITY='Developer ID Application: Henyi Lai (S6EDV86VSB)' \
#     ./scripts/package-macos-app.sh --developer-id
#   open dist/lailaisay.app
#
# --developer-id signs locally (Hardened Runtime + entitlements). It does not
# notarize and does not require Apple's notary service. Follow with:
#   ./scripts/notarize-macos.sh
#
# --app-store builds the sandboxed Mac App Store variant (cargo feature
# `appstore`), embeds macos/lailaisay-appstore.provisionprofile, signs with the
# Mac App Distribution identity and writes dist/lailaisay.pkg. For all three
# release channels use prepare_release.py as described in RELEASE_CHECKLIST.md.
#
# On Linux CI this script can validate the layout without linking whisper/mic:
#   ./scripts/package-macos-app.sh --layout-only
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
BUNDLE_ID="com.yikai.lailaisay"

LAYOUT_ONLY=0
UNIVERSAL=0
SKIP_BUILD=0
ZIP=0
DEVELOPER_ID=0
APP_STORE=0
FEATURES="${TOK_FEATURES:-}"
CARGO_TARGET="${TOK_CARGO_TARGET:-}"
# SHA-1 of the G2 Sub-CA certificate (issued 2026-10-02, expires 2031-09-17). A name is ambiguous while the
# old Sub-CA certificate (expires 2027-02-01) is still in the keychain.
DEFAULT_IDENTITY="59AB8A1C4CFF401054F0D3CE0287208BB0032156"
APPSTORE_APP_IDENTITY="${APPSTORE_APP_IDENTITY:-3rd Party Mac Developer Application: Henyi Lai (S6EDV86VSB)}"
APPSTORE_INSTALLER_IDENTITY="${APPSTORE_INSTALLER_IDENTITY:-3rd Party Mac Developer Installer: Henyi Lai (S6EDV86VSB)}"

# 32-bit Intel never had Metal or a 64-bit Rust target here; only x86_64 and arm64 are products.
reject_unsupported_mac_target() {
  local triple="${1:-}"
  if [[ "$triple" == i686-apple-darwin ]]; then
    echo "32-bit Intel Mac ($triple) is not a supported lailaisay.app product path." >&2
    echo "Use --target x86_64-apple-darwin, --target aarch64-apple-darwin or --universal." >&2
    exit 2
  fi
}

# Lowest macOS the app claims to run on (Info.plist LSMinimumSystemVersion). Exported to the
# cargo build so the C++ shared libraries (ggml / transcribe.cpp) do not inherit the build
# machine's OS version as their own minimum.
min_macos_version() {
  /usr/libexec/PlistBuddy -c "Print :LSMinimumSystemVersion" "$PLIST_SRC" 2>/dev/null \
    || sed -n '/LSMinimumSystemVersion/{n;s/.*<string>\(.*\)<\/string>.*/\1/p;}' "$PLIST_SRC"
}

usage() {
  cat <<'EOF'
Usage: package-macos-app.sh [--layout-only] [--skip-build] [--zip] [--universal]
                            [--target TRIPLE] [--developer-id | --app-store]

  --layout-only   Assemble lailaisay.app with a stub executable (Linux CI / plist check).
  --skip-build    Reuse an existing lailaisay-app (host or --target dir, or TOK_APP_BIN).
  --zip           Also write dist/lailaisay.app.zip (macOS ditto, else zip).
  --target TRIPLE cargo --target (one product: still dist/lailaisay.app).
                  aarch64-apple-darwin or x86_64-apple-darwin (32-bit Intel is rejected).
  --universal     Build aarch64 and x86_64, then lipo the executable and every bundled
                  dylib into one universal2 lailaisay.app (Apple Silicon + Intel).
                  With --skip-build, reuses both target/<triple>/release trees.
  --developer-id  Sign with CODESIGN_IDENTITY (Developer ID + Hardened Runtime
                  + macos/lailaisay.entitlements). Does not notarize and does
                  not contact notarytool. Follow with ./scripts/notarize-macos.sh.
  --app-store     Mac App Store variant: cargo feature `appstore`, App Sandbox
                  entitlements (macos/lailaisay-appstore.entitlements), embedded
                  macos/lailaisay-appstore.provisionprofile, signed with the
                  "3rd Party Mac Developer Application" identity, then
                  productbuild → dist/lailaisay.pkg signed with the
                  "3rd Party Mac Developer Installer" identity.

Default builds the host architecture with a separate preview bundle ID.
Use --developer-id before notarization.

Environment:
  LAILAISAY_DIST_DIR  Absolute output directory (default: rust/dist).
  TOK_FEATURES        Cargo features (default: mic,whisper,qwen; with --app-store
                      mic,whisper,appstore,qwen). Ignored with --layout-only.
  TOK_APP_BIN         Path to an already-built lailaisay-app binary.
  TOK_CARGO_TARGET    Default cargo target if --target is omitted.
  CODESIGN_IDENTITY   Override the pinned Developer ID Application identity.
  APPSTORE_APP_IDENTITY        --app-store app signing identity (default: 3rd Party Mac Developer Application).
  APPSTORE_INSTALLER_IDENTITY  --app-store pkg signing identity (default: 3rd Party Mac Developer Installer).
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --layout-only) LAYOUT_ONLY=1 ;;
    --skip-build) SKIP_BUILD=1 ;;
    --zip) ZIP=1 ;;
    --universal) UNIVERSAL=1 ;;
    --intel)
      echo "--intel is not an option: use --target x86_64-apple-darwin or --universal." >&2
      usage >&2
      exit 2
      ;;
    --developer-id) DEVELOPER_ID=1 ;;
    --app-store) APP_STORE=1 ;;
    --target)
      if [[ $# -lt 2 ]]; then
        echo "--target needs a rustc triple (e.g. aarch64-apple-darwin)" >&2
        exit 2
      fi
      CARGO_TARGET="$2"
      shift
      ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

reject_unsupported_mac_target "$CARGO_TARGET"
if [[ "$UNIVERSAL" -eq 1 && -n "$CARGO_TARGET" ]]; then
  echo "--universal builds both architectures; do not combine it with --target." >&2
  exit 2
fi

if [[ "$DEVELOPER_ID" -eq 1 && "$APP_STORE" -eq 1 ]]; then
  echo "--developer-id and --app-store are different products; pick one." >&2
  exit 2
fi
if [[ -z "$FEATURES" ]]; then
  if [[ "$APP_STORE" -eq 1 ]]; then
    FEATURES="mic,whisper,appstore,qwen"
  else
    # qwen: Qwen3-ASR GGUF via transcribe.cpp shared libraries (bundled in Contents/Frameworks).
    FEATURES="mic,whisper,qwen"
  fi
fi

DIST="${LAILAISAY_DIST_DIR:-$ROOT/dist}"
if [[ "$DIST" != /* || "$DIST" == / ]]; then
  echo "LAILAISAY_DIST_DIR must be an absolute output directory." >&2
  exit 2
fi
APP="$DIST/lailaisay.app"
MACOS="$APP/Contents/MacOS"
RES="$APP/Contents/Resources"
PLIST_SRC="$ROOT/macos/Info.plist"
ENTITLEMENTS="$ROOT/macos/lailaisay.entitlements"
APPSTORE_ENTITLEMENTS="$ROOT/macos/lailaisay-appstore.entitlements"
APPSTORE_PROFILE="$ROOT/macos/lailaisay-appstore.provisionprofile"
PKG="$DIST/lailaisay.pkg"

if [[ "$APP_STORE" -eq 1 ]]; then
  if [[ ! -f "$APPSTORE_ENTITLEMENTS" ]]; then
    echo "missing $APPSTORE_ENTITLEMENTS" >&2
    exit 1
  fi
  if ! grep -A1 '<key>com.apple.security.app-sandbox</key>' "$APPSTORE_ENTITLEMENTS" | grep -q '<true/>'; then
    echo "App Store entitlements must enable com.apple.security.app-sandbox." >&2
    exit 1
  fi
  if grep -q 'com.apple.security.automation.apple-events' "$APPSTORE_ENTITLEMENTS"; then
    echo "App Store entitlements must not request Apple Events automation (sandbox build is clipboard-only)." >&2
    exit 1
  fi
  if [[ "$LAYOUT_ONLY" -eq 0 ]]; then
    if [[ "$(uname -s)" != "Darwin" ]]; then
      echo "--app-store requires macOS (codesign + productbuild)." >&2
      exit 1
    fi
    if [[ ! -f "$APPSTORE_PROFILE" ]]; then
      echo "missing $APPSTORE_PROFILE (Mac App Store provisioning profile for $BUNDLE_ID; see APP_STORE.md)" >&2
      exit 1
    fi
    for identity in "$APPSTORE_APP_IDENTITY" "$APPSTORE_INSTALLER_IDENTITY"; do
      if ! security find-identity -v 2>/dev/null | grep -F "$identity" | grep -q .; then
        echo "signing identity not found in the keychain: $identity" >&2
        echo "Install the certificate (APP_STORE.md §1) or override APPSTORE_APP_IDENTITY / APPSTORE_INSTALLER_IDENTITY." >&2
        exit 1
      fi
    done
    if ! command -v productbuild >/dev/null 2>&1; then
      echo "productbuild not found (install Xcode)" >&2
      exit 1
    fi
  fi
fi

if [[ "$DEVELOPER_ID" -eq 1 ]]; then
  if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "--developer-id requires macOS (codesign + Developer ID keychain)." >&2
    echo "On Linux use --layout-only, then notarize on the maintainer Mac." >&2
    exit 1
  fi
  CODESIGN_IDENTITY="${CODESIGN_IDENTITY:-$DEFAULT_IDENTITY}"
  if [[ "$CODESIGN_IDENTITY" == "-" ]]; then
    echo "--developer-id requires CODESIGN_IDENTITY." >&2
    echo "  CODESIGN_IDENTITY='$DEFAULT_IDENTITY' $0 --developer-id" >&2
    exit 1
  fi
  if [[ ! -f "$ENTITLEMENTS" ]]; then
    echo "missing $ENTITLEMENTS" >&2
    exit 1
  fi
  if grep -A1 '<key>com.apple.security.app-sandbox</key>' "$ENTITLEMENTS" | grep -q '<true/>'; then
    echo "App Sandbox must not be enabled for Developer ID outside the Mac App Store." >&2
    exit 1
  fi
  if ! command -v codesign >/dev/null 2>&1; then
    echo "codesign not found (install Xcode or Command Line Tools)" >&2
    exit 1
  fi
  if ! security find-identity -v -p codesigning 2>/dev/null | grep -F "$CODESIGN_IDENTITY" | grep -q .; then
    echo "signing identity not found in the keychain: $CODESIGN_IDENTITY" >&2
    echo "Install the Developer ID Application certificate, or set CODESIGN_IDENTITY." >&2
    exit 1
  fi
fi

if [[ ! -f "$PLIST_SRC" ]]; then
  echo "missing $PLIST_SRC" >&2
  exit 1
fi

if [[ "$(python3 -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1],"rb"))["CFBundleIdentifier"])' "$PLIST_SRC")" != "$BUNDLE_ID" ]]; then
  echo "Info.plist must set CFBundleIdentifier $BUNDLE_ID" >&2
  exit 1
fi
if ! grep -q 'LSUIElement' "$PLIST_SRC"; then
  echo "Info.plist must set LSUIElement (menu-bar accessory)" >&2
  exit 1
fi
if ! grep -q 'CFBundleIconFile' "$PLIST_SRC"; then
  echo "Info.plist must set CFBundleIconFile to AppIcon.icns" >&2
  exit 1
fi
# CFBundleIconName is an asset-catalog name. Without Assets.car, Dock/Launch
# Services skip the icns and synthesize a bundle-id monogram (the “e” in ekai).
if grep -q 'CFBundleIconName' "$PLIST_SRC" && [[ ! -f "$ROOT/macos/Assets.car" ]]; then
  echo "Info.plist must not set CFBundleIconName unless macos/Assets.car exists" >&2
  exit 1
fi
if ! grep -q 'NSMicrophoneUsageDescription' "$PLIST_SRC"; then
  echo "Info.plist must include NSMicrophoneUsageDescription" >&2
  exit 1
fi

rm -rf "$APP"
mkdir -p "$MACOS" "$RES"
# TCC associates an ad-hoc binary with its code hash. Sharing the release
# identifier would let granting this build displace the installed app's grants.
PACKAGE_ID="$BUNDLE_ID"
if [[ "$DEVELOPER_ID" -eq 0 && "$APP_STORE" -eq 0 ]]; then
  PACKAGE_ID="$BUNDLE_ID.preview"
  python3 - "$PLIST_SRC" "$APP/Contents/Info.plist" "$PACKAGE_ID" <<'PY'
import plistlib, sys

with open(sys.argv[1], "rb") as src:
    info = plistlib.load(src)
info["CFBundleIdentifier"] = sys.argv[3]
info["CFBundleDisplayName"] = info["CFBundleName"] = "lailaisay 測試版"
with open(sys.argv[2], "wb") as dest:
    plistlib.dump(info, dest, sort_keys=False)
PY
else
  cp "$PLIST_SRC" "$APP/Contents/Info.plist"
fi
cp "$ROOT/crates/lailaisay-app/assets/fonts/OFL.txt" "$RES/FONT-LICENSE.txt"
printf 'APPL????' > "$APP/Contents/PkgInfo"

ICON_SRC="$ROOT/macos/AppIcon.icns"
if [[ -f "$ICON_SRC" ]]; then
  cp "$ICON_SRC" "$RES/AppIcon.icns"
else
  echo "missing $ICON_SRC" >&2
  exit 1
fi
if grep -q 'CFBundleIconName' "$APP/Contents/Info.plist" && [[ ! -f "$RES/Assets.car" ]]; then
  echo "packaged Info.plist has CFBundleIconName but no Assets.car" >&2
  exit 1
fi

BIN=""
if [[ "$LAYOUT_ONLY" -eq 1 ]]; then
  BIN="$MACOS/lailaisay-app"
  cat > "$BIN" <<'STUB'
#!/bin/sh
echo "lailaisay.app layout stub (not a real lailaisay-app). Build on macOS without --layout-only." >&2
exit 1
STUB
  chmod +x "$BIN"
  echo "Laid out $APP (stub executable; Linux CI / plist check)."
else
  MIN_MACOS="$(min_macos_version)"
  if [[ -z "$MIN_MACOS" ]]; then
    echo "could not read LSMinimumSystemVersion from $PLIST_SRC" >&2
    exit 1
  fi
  export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"
  USE_QWEN=0
  if [[ ",$FEATURES," == *",qwen,"* && -z "${TOK_APP_BIN:-}" ]]; then USE_QWEN=1; fi

  # Directory holding the transcribe.cpp / ggml dylibs for a binary built into $2.
  find_qwen_lib() {
    local bin="$1" release_dir="$2" rp d first_dylib
    while read -r rp; do
      if [[ -n "$rp" && -d "$rp" ]] && ls "$rp"/libtranscribe*.dylib >/dev/null 2>&1; then
        echo "$rp"; return 0
      fi
    done < <(otool -l "$bin" | awk '/LC_RPATH/{f=1} f&&/path /{print $2; f=0}' | grep -v '^@' || true)
    for d in $(ls -td "$release_dir"/build/transcribe-cpp-sys-*/out/lib* "$release_dir"/build/transcribe-cpp-sys/*/out/lib* 2>/dev/null || true); do
      if ls "$d"/libtranscribe*.dylib >/dev/null 2>&1; then echo "$d"; return 0; fi
    done
    first_dylib="$(find "$release_dir" -path '*transcribe-cpp-sys*' -name 'libtranscribe*.dylib' 2>/dev/null | head -n 1 || true)"
    if [[ -n "$first_dylib" ]]; then dirname "$first_dylib"; return 0; fi
    return 1
  }

  # Drop build-tree rpaths; the bundle resolves via @executable_path/../Frameworks.
  strip_build_rpaths() {
    local bin="$1" rp
    while read -r rp; do
      [[ -n "$rp" ]] && install_name_tool -delete_rpath "$rp" "$bin"
    done < <(otool -l "$bin" | awk '/LC_RPATH/{f=1} f&&/path /{print $2; f=0}' | grep -v '^@' || true)
  }

  build_target() {
    local triple="$1"
    local cmd=(cargo build --locked --release -p lailaisay-app --features "$FEATURES")
    if [[ -n "$triple" ]]; then
      if command -v rustup >/dev/null 2>&1; then rustup target add "$triple"; fi
      cmd+=(--target "$triple")
    fi
    echo "MACOSX_DEPLOYMENT_TARGET=$MIN_MACOS ${cmd[*]}"
    "${cmd[@]}"
  }

  FW="$APP/Contents/Frameworks"
  if [[ "$UNIVERSAL" -eq 1 ]]; then
    if [[ "$(uname -s)" != "Darwin" ]]; then
      echo "--universal needs macOS (lipo, cargo cross-targets)." >&2
      exit 1
    fi
    if [[ -n "${TOK_APP_BIN:-}" ]]; then
      echo "--universal cannot be combined with TOK_APP_BIN (it needs both architectures)." >&2
      exit 1
    fi
    ARM_T="aarch64-apple-darwin"
    X86_T="x86_64-apple-darwin"
    if [[ "$SKIP_BUILD" -eq 0 ]]; then
      build_target "$ARM_T"
      build_target "$X86_T"
    fi
    STAGE="$(mktemp -d)"
    trap 'rm -rf "$STAGE"' EXIT
    for t in "$ARM_T" "$X86_T"; do
      rel="$ROOT/target/$t/release"
      if [[ ! -x "$rel/lailaisay-app" ]]; then
        echo "missing $rel/lailaisay-app (run without --skip-build)" >&2
        exit 1
      fi
      mkdir -p "$STAGE/$t/Frameworks"
      cp "$rel/lailaisay-app" "$STAGE/$t/lailaisay-app"
      if [[ "$USE_QWEN" -eq 1 ]]; then
        lib="$(find_qwen_lib "$rel/lailaisay-app" "$rel")" || { echo "no transcribe.cpp dylibs under $rel/build" >&2; exit 1; }
        cp -a "$lib"/lib*.dylib "$STAGE/$t/Frameworks"/
        strip_build_rpaths "$STAGE/$t/lailaisay-app"
      fi
    done
    lipo -create "$STAGE/$ARM_T/lailaisay-app" "$STAGE/$X86_T/lailaisay-app" -output "$MACOS/lailaisay-app"
    chmod +x "$MACOS/lailaisay-app"
    if [[ "$USE_QWEN" -eq 1 ]]; then
      mkdir -p "$FW"
      # Both architectures must ship the same library set, or one of them cannot load.
      if ! diff <(cd "$STAGE/$ARM_T/Frameworks" && ls) <(cd "$STAGE/$X86_T/Frameworks" && ls) >/dev/null; then
        echo "arm64 and x86_64 builds produced different dylib sets:" >&2
        diff <(cd "$STAGE/$ARM_T/Frameworks" && ls) <(cd "$STAGE/$X86_T/Frameworks" && ls) >&2 || true
        exit 1
      fi
      for f in "$STAGE/$ARM_T/Frameworks"/lib*.dylib; do
        name="$(basename "$f")"
        if [[ -L "$f" ]]; then
          cp -a "$f" "$FW/$name"   # keep the version symlinks
        else
          lipo -create "$f" "$STAGE/$X86_T/Frameworks/$name" -output "$FW/$name"
        fi
      done
      echo "Embedded universal transcribe.cpp libraries → $FW"
    fi
    BIN="$MACOS/lailaisay-app"
    echo "universal build: $ARM_T + $X86_T (min macOS $MIN_MACOS)"
  else
    RELEASE_DIR="$ROOT/target/release"
    if [[ -n "$CARGO_TARGET" ]]; then
      RELEASE_DIR="$ROOT/target/$CARGO_TARGET/release"
    fi
    if [[ -n "${TOK_APP_BIN:-}" ]]; then
      BIN="$TOK_APP_BIN"
    elif [[ "$SKIP_BUILD" -eq 1 && -x "$RELEASE_DIR/lailaisay-app" ]]; then
      BIN="$RELEASE_DIR/lailaisay-app"
    else
      if [[ "$(uname -s)" != "Darwin" ]]; then
        echo "Full lailaisay.app needs macOS (whisper.cpp + mic). On Linux use --layout-only." >&2
        echo "  $0 --layout-only" >&2
        exit 1
      fi
      build_target "$CARGO_TARGET"
      BIN="$RELEASE_DIR/lailaisay-app"
    fi
    if [[ ! -x "$BIN" ]]; then
      echo "lailaisay-app binary not executable: $BIN" >&2
      exit 1
    fi
    cp "$BIN" "$MACOS/lailaisay-app"
    chmod +x "$MACOS/lailaisay-app"
    if [[ "$USE_QWEN" -eq 1 ]]; then
      # transcribe.cpp is linked as shared libraries (a static copy would collide with
      # whisper.cpp's ggml). Ship the newest build's dylibs next to the binary.
      QWEN_LIB="$(find_qwen_lib "$MACOS/lailaisay-app" "$RELEASE_DIR")" || {
        echo "qwen feature is on but no transcribe.cpp dylibs were found under $RELEASE_DIR/build" >&2
        exit 1
      }
      mkdir -p "$FW"
      cp -a "$QWEN_LIB"/lib*.dylib "$FW"/
      echo "Embedded transcribe.cpp libraries from $QWEN_LIB → $FW"
      strip_build_rpaths "$MACOS/lailaisay-app"
    fi
  fi
  echo "Embedded $(basename "$BIN") → $MACOS/lailaisay-app"
  if command -v file >/dev/null 2>&1; then
    file "$MACOS/lailaisay-app" || true
  fi
  if [[ -n "$CARGO_TARGET" ]]; then
    echo "cargo target: $CARGO_TARGET"
  fi
fi

if [[ "$APP_STORE" -eq 1 ]]; then
  if [[ -f "$APPSTORE_PROFILE" ]]; then
    cp "$APPSTORE_PROFILE" "$APP/Contents/embedded.provisionprofile"
    echo "Embedded provisioning profile → Contents/embedded.provisionprofile"
  fi
  if [[ "$LAYOUT_ONLY" -eq 1 ]]; then
    echo "App Store layout OK (stub executable; not signed, no pkg)."
  else
    codesign --force --deep --timestamp \
      --entitlements "$APPSTORE_ENTITLEMENTS" \
      --sign "$APPSTORE_APP_IDENTITY" \
      "$APP"
    codesign --verify --deep --strict --verbose=2 "$APP"
    if ! codesign -d --entitlements :- "$APP" 2>/dev/null | grep -q 'com.apple.security.app-sandbox'; then
      echo "signed app is missing the App Sandbox entitlement" >&2
      exit 1
    fi
    echo "App Store codesign OK ($APPSTORE_APP_IDENTITY)."
    rm -f "$PKG"
    productbuild --component "$APP" /Applications \
      --sign "$APPSTORE_INSTALLER_IDENTITY" \
      "$PKG"
    echo "Wrote $PKG (verify locally with fastlane mac verify_package)"
  fi
elif [[ "$DEVELOPER_ID" -eq 1 ]]; then
  # Preflight already checked Darwin, CODESIGN_IDENTITY, entitlements, and the
  # keychain. No --timestamp / notarytool here so packaging stays offline.
  codesign --force --deep --options runtime \
    --entitlements "$ENTITLEMENTS" \
    --sign "$CODESIGN_IDENTITY" \
    "$APP"
  echo "Developer ID codesign OK ($CODESIGN_IDENTITY). Notarize next: ./scripts/notarize-macos.sh"
elif command -v codesign >/dev/null 2>&1; then
  # Ad-hoc sign so Gatekeeper can at least attach TCC to this bundle.
  # Developer ID + notarization are a follow-up (see MAC_SMOKE.md).
  if codesign --force --deep --sign - "$APP"; then
    echo "Ad-hoc codesign OK (−)."
  else
    echo "warning: ad-hoc codesign failed (continuing)" >&2
  fi
fi

if [[ "$ZIP" -eq 1 ]]; then
  ZIP_PATH="$DIST/lailaisay.app.zip"
  rm -f "$ZIP_PATH"
  if command -v ditto >/dev/null 2>&1; then
    ditto -c -k --keepParent --norsrc --noextattr --noqtn "$APP" "$ZIP_PATH"
  else
    (cd "$DIST" && zip -qr "lailaisay.app.zip" "lailaisay.app")
  fi
  echo "Wrote $ZIP_PATH"
fi

echo
echo "lailaisay.app: $APP"
echo "Bundle id: $PACKAGE_ID"
if [[ "$UNIVERSAL" -eq 1 ]]; then
  echo "Arch: universal (arm64 + x86_64)"
elif [[ -n "$CARGO_TARGET" ]]; then
  echo "Arch / cargo target: $CARGO_TARGET"
else
  echo "Arch: host ($(uname -m))"
fi
echo "Models dir on Mac: ~/Library/Application Support/${BUNDLE_ID}/models/"
if [[ "$PACKAGE_ID" != "$BUNDLE_ID" ]]; then
  echo "Grant permissions to lailaisay 測試版. Rebuilding the ad-hoc app can require fresh consent."
else
  echo "Grant permissions to lailaisay.app after the first launch."
fi
echo "If that models folder is empty, lailaisay copies model weights from the previous bundle cache once."
