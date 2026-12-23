#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$ROOT_DIR/moli-app"

show_menu() {
  echo ""
  echo "========================================="
  echo "  Dewil (moli-sns) 操作メニュー"
  echo "========================================="
  echo "  1) デバッグ用ローカルサーバーを起動 (port 3001)"
  echo "  2) デスクトップアプリ (Mac) を開発起動 (tauri dev)"
  echo "  3) デスクトップアプリ (Mac) をリリースビルド (.app)"
  echo "  4) iPhone (iOS) アプリをビルドして Xcode を開く"
  echo "  5) Wasm版をビルド & デプロイ (deploy_wasm.sh)"
  echo "  6) リレーサーバーをリリースビルド (moli-relay)"
  echo "  7) ビルドキャッシュ (target/・Android/iOS build) とテストデータを削除"
  echo "  8) ディスク使用量・空き容量を確認"
  echo "  9) テストとコンパイルチェックを実行"
  echo "  0) 終了"
  echo "-----------------------------------------"
}

run_choice() {
  local choice="$1"
  case "$choice" in
    1)
      echo "==> デバッグ用ローカルサーバーを起動します (終了は Ctrl+C)..."
      echo "    URL: http://127.0.0.1:3001"
      cd "$ROOT_DIR"
      cargo run -- --name TestPeer --port 3001 --data-dir ./data/peer
      ;;
    2)
      echo "==> Mac デスクトップアプリを開発モードで起動します (終了は Ctrl+C)..."
      cd "$APP_DIR"
      npx tauri dev
      ;;
    3)
      echo "==> Mac デスクトップアプリをリリースビルドします..."
      cd "$APP_DIR"
      npx tauri build
      echo ""
      echo "==> ビルド完了！"
      echo "    アプリ: $APP_DIR/src-tauri/target/release/bundle/macos/Dewil.app"
      echo "    Finder で開くには: open \"$APP_DIR/src-tauri/target/release/bundle/macos\""
      ;;
    4)
      echo "==> iPhone (iOS) アプリをビルドして Xcode を開きます..."
      echo "    ※ Xcode が開いたら、左上の ▶（再生ボタン）を押して iPhone へ転送してください。"
      echo "    ※ 転送が完了するまでこのターミナルは閉じずにお待ちください。"
      cd "$APP_DIR"
      npx tauri ios build --debug --open
      ;;
    5)
      echo "==> Wasm版をビルド & デプロイします..."
      "$ROOT_DIR/deploy_wasm.sh"
      ;;
    6)
      echo "==> リレーサーバー (moli-relay) をリリースビルドします..."
      cd "$ROOT_DIR/crates/moli-relay"
      cargo build --release
      echo "==> 完了: $ROOT_DIR/crates/moli-relay/target/release/moli-relay"
      ;;
    7)
      echo "==> 現在の使用量:"
      du -sh "$ROOT_DIR" \
        "$ROOT_DIR/target" \
        "$APP_DIR/src-tauri/target" \
        "$ROOT_DIR/moli-wasm/target" \
        "$ROOT_DIR/crates/moli-relay/target" \
        "$ROOT_DIR/crates/moli-core/target" \
        "$APP_DIR/src-tauri/gen/android/app/build" \
        "$APP_DIR/src-tauri/gen/android/build" \
        "$APP_DIR/src-tauri/gen/android/.gradle" \
        "$APP_DIR/src-tauri/gen/apple/build" \
        "$APP_DIR/src-tauri/gen/apple/Externals" \
        "$ROOT_DIR/data" 2>/dev/null || true
      echo ""
      read -r -p "上記のビルドキャッシュとテストデータ (data/) を削除しますか？ [y/N]: " ans
      if [[ "$ans" =~ ^[Yy]$ ]]; then
        rm -rf \
          "$ROOT_DIR/target" \
          "$APP_DIR/src-tauri/target" \
          "$ROOT_DIR/moli-wasm/target" \
          "$ROOT_DIR/crates/moli-relay/target" \
          "$ROOT_DIR/crates/moli-core/target" \
          "$APP_DIR/src-tauri/gen/android/app/build" \
          "$APP_DIR/src-tauri/gen/android/build" \
          "$APP_DIR/src-tauri/gen/android/.gradle" \
          "$APP_DIR/src-tauri/gen/apple/build" \
          "$APP_DIR/src-tauri/gen/apple/Externals" \
          "$ROOT_DIR/data/"*
        echo "==> 削除完了！ 現在のプロジェクト容量と空き容量:"
        du -sh "$ROOT_DIR"
        df -h "$ROOT_DIR"
      else
        echo "==> キャンセルしました。"
      fi
      ;;
    8)
      echo "==> プロジェクト全体の容量と空き容量:"
      du -sh "$ROOT_DIR" \
        "$ROOT_DIR/target" \
        "$APP_DIR/src-tauri/target" \
        "$ROOT_DIR/moli-wasm/target" \
        "$ROOT_DIR/crates/moli-relay/target" \
        "$ROOT_DIR/crates/moli-core/target" \
        "$APP_DIR/src-tauri/gen/android/app/build" \
        "$APP_DIR/src-tauri/gen/android/build" \
        "$APP_DIR/src-tauri/gen/android/.gradle" \
        "$APP_DIR/src-tauri/gen/apple/build" \
        "$APP_DIR/src-tauri/gen/apple/Externals" \
        "$ROOT_DIR/data" 2>/dev/null || true
      echo ""
      df -h "$ROOT_DIR"
      ;;
    9)
      echo "==> cargo test / Vite build / cargo check を実行します..."
      cd "$ROOT_DIR"
      cargo test
      cd "$APP_DIR"
      npm run build
      cd "$APP_DIR/src-tauri"
      cargo check
      echo "==> すべて正常に完了しました！"
      ;;
    0|q|Q)
      echo "終了します。"
      exit 0
      ;;
    *)
      echo "無効な番号です: $choice"
      ;;
  esac
}

if [[ $# -ge 1 ]]; then
  run_choice "$1"
  exit 0
fi

while true; do
  show_menu
  read -r -p "番号を入力してください [0-9]: " input
  run_choice "$input"
done
