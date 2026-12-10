#!/bin/bash

# 快速運行單元測試腳本

set -e

echo "🚀 運行單元測試..."

# 運行格式化檢查
echo "📝 檢查代碼格式化..."
cargo fmt --check || {
    echo "⚠️  格式化檢查失敗，正在自動格式化..."
    cargo fmt
}

# 運行 lint
echo "🔍 運行代碼檢查..."
cargo clippy -- -D warnings || {
    echo "⚠️  代碼檢查有警告"
}

# 運行單元測試
echo "🧪 運行單元測試..."
cargo test --lib -- --test-threads=1 --nocapture

echo "✅ 單元測試完成！"