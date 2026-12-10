#!/usr/bin/env bash
set -euo pipefail

# ArdorUO Debug 快速編譯與啟動腳本
# 切換至腳本所在目錄（專案根目錄）
cd "$(dirname "${BASH_SOURCE[0]}")"

BIN_NAME="ardor-uo"
BIN_PATH="./target/debug/${BIN_NAME}"
WEB_DIR="web-admin"
WEB_INDEX="${WEB_DIR}/dist/index.html"

# 可依需求開啟 debug 日誌，預設沿用既有設定或 info
export RUST_LOG="${RUST_LOG:-debug}"

# 後端會掛載 web-admin/dist；缺少建置產物時先補建，避免 / 回傳 404
if [[ ! -f "${WEB_INDEX}" ]]; then
    if command -v npm >/dev/null 2>&1; then
        echo "🔨 [ArdorUO] 未偵測到 ${WEB_INDEX}，正在建置 web-admin..."
        if [[ ! -d "${WEB_DIR}/node_modules" ]]; then
            ( cd "${WEB_DIR}" && npm install --no-audit --no-fund )
        fi
        ( cd "${WEB_DIR}" && npm run build )
    else
        echo "⚠️ [ArdorUO] 找不到 npm，略過 web-admin 建置；首頁將回傳 404" >&2
    fi
fi

if [[ "${1:-}" == "--no-build" && -x "${BIN_PATH}" ]]; then
    echo "⚡ [ArdorUO] 略過編譯，直接啟動 Debug 二進位檔..."
else
    echo "🔨 [ArdorUO] 正在執行 Debug 增量編譯 (${BIN_NAME})..."
    cargo build --bin "${BIN_NAME}"
fi

echo "🚀 [ArdorUO] 啟動伺服器 (${BIN_PATH})..."
exec "${BIN_PATH}"
