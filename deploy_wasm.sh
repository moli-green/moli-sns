#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WASM_DIR="$SCRIPT_DIR/moli-wasm"

DEPLOY_HOST="${DEPLOY_HOST:-moli@192.168.11.6}"
DEPLOY_DIR="${DEPLOY_DIR:-/var/www/moli-sns}"
SSH_KEY="${SSH_KEY:-$HOME/.ssh/id_moli_pi_new}"

echo "==> Building moli-wasm (release)..."
cd "$WASM_DIR"
wasm-pack build --target web --release

echo "==> Building Vite production bundle..."
npm run build

echo "==> Deploying dist/ to $DEPLOY_HOST:$DEPLOY_DIR..."
rsync -avz --delete \
  -e "ssh -i $SSH_KEY" \
  "$WASM_DIR/dist/" "$DEPLOY_HOST:$DEPLOY_DIR/"

echo "==> Done! Deployed to https://sns.moli-green.xyz/"
