#!/usr/bin/env bash
set -euo pipefail

REPO="Aokiro112/Reminder"
INSTALL_DIR="${AOKIRO_INSTALL_DIR:-$HOME/.local/bin}"
CONFIG_DIR="${AOKIRO_CONFIG_DIR:-$HOME/.config/aokiro-reminder}"
DATA_DIR="${AOKIRO_DATA_DIR:-$HOME/.local/share/ghost}"
FROM_SOURCE=0

for arg in "$@"; do
  case "$arg" in
    --from-source) FROM_SOURCE=1 ;;
    *)
      echo "Unknown option: $arg" >&2
      echo "Usage: install.sh [--from-source]" >&2
      exit 1
      ;;
  esac
done

detect_target() {
  local os arch
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"
  case "$os" in
    linux) os="linux" ;;
    darwin) os="macos" ;;
    *)
      echo "Unsupported OS: $os" >&2
      exit 1
      ;;
  esac
  case "$arch" in
    x86_64|amd64) arch="x86_64" ;;
    arm64|aarch64) arch="arm64" ;;
    *)
      echo "Unsupported architecture: $arch" >&2
      exit 1
      ;;
  esac
  echo "${os}-${arch}"
}

install_from_release() {
  local target="$1"
  local api_url="https://api.github.com/repos/${REPO}/releases/latest"
  local asset_name="aokiro-reminder-${target}.tar.gz"
  local download_url=""

  if command -v curl >/dev/null 2>&1; then
    download_url="$(curl -fsSL "$api_url" 2>/dev/null | grep -Eo "https://[^\"]+/${asset_name}" | head -n 1 || true)"
  fi

  if [ -z "$download_url" ]; then
    return 1
  fi

  local tmp_dir
  tmp_dir="$(mktemp -d)"
  trap 'rm -rf "$tmp_dir"' RETURN

  echo "Downloading prebuilt binaries (${target}) from GitHub Releases..."
  curl -fsSL "$download_url" -o "${tmp_dir}/${asset_name}"
  tar -xzf "${tmp_dir}/${asset_name}" -C "$tmp_dir"

  mkdir -p "$INSTALL_DIR" "$CONFIG_DIR" "$DATA_DIR"
  install -m 0755 "${tmp_dir}/aokiro-update" "${INSTALL_DIR}/aokiro-update"
  install -m 0755 "${tmp_dir}/aokiro-daemon" "${INSTALL_DIR}/aokiro-daemon"
  install -m 0755 "${tmp_dir}/wa-bridge" "${INSTALL_DIR}/wa-bridge"

  if [ -f "${tmp_dir}/.env.example" ] && [ ! -f "${CONFIG_DIR}/.env" ]; then
    cp "${tmp_dir}/.env.example" "${CONFIG_DIR}/.env"
  fi
  return 0
}

install_from_source() {
  for tool in git cargo go; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      echo "Error: '${tool}' is required to build from source when no release binary is available." >&2
      exit 1
    fi
  done

  local src_dir=""
  local cleanup_dir=""
  if [ -f "./Cargo.toml" ] && [ -d "./bridge/wa-bridge" ]; then
    src_dir="$(pwd)"
  else
    cleanup_dir="$(mktemp -d)"
    trap 'rm -rf "$cleanup_dir"' RETURN
    echo "Cloning https://github.com/${REPO}.git..."
    git clone --depth 1 "https://github.com/${REPO}.git" "$cleanup_dir/repo"
    src_dir="$cleanup_dir/repo"
  fi

  echo "Building Rust binaries (aokiro-update, aokiro-daemon)..."
  cargo build --release --manifest-path "${src_dir}/Cargo.toml"

  echo "Building Go WhatsApp bridge (wa-bridge)..."
  (cd "${src_dir}/bridge/wa-bridge" && go build -o "${src_dir}/target/release/wa-bridge" .)

  mkdir -p "$INSTALL_DIR" "$CONFIG_DIR" "$DATA_DIR"
  install -m 0755 "${src_dir}/target/release/aokiro-update" "${INSTALL_DIR}/aokiro-update"
  install -m 0755 "${src_dir}/target/release/aokiro-daemon" "${INSTALL_DIR}/aokiro-daemon"
  install -m 0755 "${src_dir}/target/release/wa-bridge" "${INSTALL_DIR}/wa-bridge"

  if [ -f "${src_dir}/.env.example" ] && [ ! -f "${CONFIG_DIR}/.env" ]; then
    cp "${src_dir}/.env.example" "${CONFIG_DIR}/.env"
  fi
}

setup_systemd_units() {
  if [ "$(uname -s)" != "Linux" ] || ! command -v systemctl >/dev/null 2>&1; then
    return 0
  fi

  local unit_dir="$HOME/.config/systemd/user"
  mkdir -p "$unit_dir"

  cat > "${unit_dir}/aokiro-daemon.service" <<EOF
[Unit]
Description=aokiro-daemon localhost meeting reminder scheduler
After=network-online.target

[Service]
Type=simple
EnvironmentFile=-${CONFIG_DIR}/.env
ExecStart=${INSTALL_DIR}/aokiro-daemon
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF

  cat > "${unit_dir}/aokiro-wa-bridge.service" <<EOF
[Unit]
Description=wa-bridge localhost WhatsApp unread reader
After=network-online.target

[Service]
Type=simple
EnvironmentFile=-${CONFIG_DIR}/.env
ExecStart=${INSTALL_DIR}/wa-bridge
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
EOF

  systemctl --user daemon-reload >/dev/null 2>&1 || true
  echo "Installed systemd user services in ${unit_dir}."
}

main() {
  local target
  target="$(detect_target)"

  if [ "$FROM_SOURCE" -eq 0 ] && install_from_release "$target"; then
    echo "Installed prebuilt binaries to ${INSTALL_DIR}."
  else
    echo "Falling back to source build..."
    install_from_source
    echo "Built and installed binaries to ${INSTALL_DIR}."
  fi

  setup_systemd_units

  echo ""
  echo "Setup complete!"
  if [[ ":$PATH:" != *":${INSTALL_DIR}:"* ]]; then
    echo "Add ${INSTALL_DIR} to your PATH:"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
  fi
  echo "Next steps:"
  echo "  1. Edit your credentials in ${CONFIG_DIR}/.env (or project .env)"
  echo "  2. Run 'wa-bridge' once in a terminal to scan the WhatsApp QR code"
  echo "  3. Enable background services (Linux):"
  echo "       systemctl --user enable --now aokiro-daemon aokiro-wa-bridge"
  echo "  4. Run 'aokiro-update' every morning!"
}

main "$@"
