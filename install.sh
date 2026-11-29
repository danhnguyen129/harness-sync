#!/bin/sh
# harness-sync single-command clone & install script.
#
# Remote one-command install:
#   curl -fsSL https://raw.githubusercontent.com/<owner>/<repo>/main/install.sh | sh
#
# Custom repository / ref / install directory:
#   REPO_URL="https://github.com/<owner>/<repo>.git" REPO_REF="main" INSTALL_DIR="$HOME/.local/bin" ./install.sh
#
# Install from an already-cloned local checkout:
#   ./install.sh --from-local .

set -eu

BINARY_NAME="harness-sync"
DEFAULT_REPO_URL="https://github.com/danhnguyen129/harness-sync.git"
REPO_URL="${REPO_URL:-$DEFAULT_REPO_URL}"
REPO_REF="${REPO_REF:-main}"
INSTALL_DIR="${INSTALL_DIR:-}"
NO_RUSTUP="${NO_RUSTUP:-0}"
FROM_LOCAL=""

usage() {
  cat <<EOF
Install $BINARY_NAME from Git or a local checkout.

Usage:
  install.sh [OPTIONS]

Options:
  --from-local <DIR>   Build and install from a local repository checkout instead of cloning
  --repo <URL>         Git repository URL to clone (default: \$REPO_URL)
  --ref <BRANCH|TAG>   Git branch or tag to checkout (default: $REPO_REF)
  --install-dir <DIR>  Destination bin directory (default: ~/.local/bin if on PATH, else ~/.cargo/bin)
  -h, --help           Show this help message

Environment variables:
  REPO_URL             Override Git repository URL
  REPO_REF             Override Git branch or tag
  INSTALL_DIR          Override install directory
  NO_RUSTUP=1          Do not auto-install Rust via rustup if cargo is missing
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --from-local)
      [ $# -ge 2 ] || { echo "error: --from-local requires a directory path" >&2; exit 1; }
      FROM_LOCAL="$2"
      shift 2
      ;;
    --repo)
      [ $# -ge 2 ] || { echo "error: --repo requires a URL" >&2; exit 1; }
      REPO_URL="$2"
      shift 2
      ;;
    --ref)
      [ $# -ge 2 ] || { echo "error: --ref requires a branch or tag" >&2; exit 1; }
      REPO_REF="$2"
      shift 2
      ;;
    --install-dir)
      [ $# -ge 2 ] || { echo "error: --install-dir requires a directory path" >&2; exit 1; }
      INSTALL_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option '$1'" >&2
      usage >&2
      exit 1
      ;;
  esac
done

# Ensure ~/.cargo/bin is checked for existing rustup installs
if [ -d "$HOME/.cargo/bin" ]; then
  PATH="$HOME/.cargo/bin:$PATH"
  export PATH
fi

# Choose default install directory if not explicitly provided
if [ -z "$INSTALL_DIR" ]; then
  case ":${PATH}:" in
    *":$HOME/.local/bin:"*) INSTALL_DIR="$HOME/.local/bin" ;;
    *) INSTALL_DIR="$HOME/.cargo/bin" ;;
  esac
fi

ensure_cargo() {
  if command -v cargo >/dev/null 2>&1; then
    return 0
  fi
  if [ "$NO_RUSTUP" = "1" ]; then
    echo "error: cargo is not installed and NO_RUSTUP=1 was set." >&2
    echo "Install Rust from https://rustup.rs and re-run this script." >&2
    exit 1
  fi
  if ! command -v curl >/dev/null 2>&1; then
    echo "error: curl is required to auto-install Rust via rustup." >&2
    exit 1
  fi
  echo "==> cargo not found; installing stable Rust toolchain via rustup..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable
  PATH="$HOME/.cargo/bin:$PATH"
  export PATH
  command -v cargo >/dev/null 2>&1 || {
    echo "error: cargo still not found after rustup installation" >&2
    exit 1
  }
}

TMP_CLONE=""
cleanup() {
  if [ -n "$TMP_CLONE" ] && [ -d "$TMP_CLONE" ]; then
    rm -rf "$TMP_CLONE"
  fi
}
trap cleanup EXIT INT TERM

ensure_cargo

if [ -n "$FROM_LOCAL" ]; then
  if [ ! -f "$FROM_LOCAL/Cargo.toml" ]; then
    echo "error: '$FROM_LOCAL' does not contain Cargo.toml" >&2
    exit 1
  fi
  SRC_DIR="$FROM_LOCAL"
  echo "==> Building $BINARY_NAME from local directory: $SRC_DIR"
else
  command -v git >/dev/null 2>&1 || {
    echo "error: git is required to clone $REPO_URL" >&2
    exit 1
  }
  TMP_CLONE="$(mktemp -d "${TMPDIR:-/tmp}/harness-sync-install.XXXXXX")"
  echo "==> Cloning $REPO_URL (ref: $REPO_REF)..."
  git clone --depth 1 --branch "$REPO_REF" "$REPO_URL" "$TMP_CLONE"
  SRC_DIR="$TMP_CLONE"
fi

echo "==> Compiling $BINARY_NAME in release mode..."
if [ -f "$SRC_DIR/Cargo.lock" ]; then
  (cd "$SRC_DIR" && cargo build --release --locked --bin "$BINARY_NAME")
else
  (cd "$SRC_DIR" && cargo build --release --bin "$BINARY_NAME")
fi

BUILT_BIN="$SRC_DIR/target/release/$BINARY_NAME"
if [ ! -f "$BUILT_BIN" ]; then
  echo "error: expected compiled binary at $BUILT_BIN" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
DEST_BIN="$INSTALL_DIR/$BINARY_NAME"
cp "$BUILT_BIN" "$DEST_BIN.tmp.$$"
chmod 755 "$DEST_BIN.tmp.$$"
mv "$DEST_BIN.tmp.$$" "$DEST_BIN"

echo "==> Installed $BINARY_NAME to $DEST_BIN"
"$DEST_BIN" --version

case ":${PATH}:" in
  *":$INSTALL_DIR:"*)
    echo "==> Ready! Run: $BINARY_NAME --help"
    ;;
  *)
    echo ""
    echo "Note: $INSTALL_DIR is not currently in your PATH."
    echo "Add this line to your shell profile (~/.zshrc or ~/.bashrc):"
    echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
    ;;
esac
