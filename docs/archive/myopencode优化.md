✅ Rust 專案優化完成！
🎯 針對 Rust 開發的優化策略
核心架構任務（使用高品質模型）：

- Sisyphus (協調器): claude-opus-4.5 - 複雜系統協調

- Oracle (架構): gpt-5.2-codex - Rust 架構設計

- Prometheus (規劃): claude-opus-4.5 - 複雜任務規劃

- Metis (顧問): gpt-5.2-codex - 技術決策
  Rust 特定任務類別：

- rust-development: gpt-5.2-codex - Rust 核心開發

- async-tokio: claude-sonnet-4.5 - 異步編程

- ecs-system: gpt-5.2-codex - ECS 系統設計

- database-persistence: claude-sonnet-4.5 - Sled 資料庫

- network-protocol: claude-sonnet-4.5 - 網路協議

- game-logic: claude-sonnet-4.5 - 遊戲邏輯

- performance-optimization: claude-opus-4.5 - 性能優化
  成本優化任務（使用 DeepSeek）：

- Librarian: deepseek-reasoner - 文件搜索

- Explore: deepseek-chat - 代碼探索

- Testing/Debug: deepseek-reasoner - 測試調試

- Documentation: deepseek-chat - 文檔編寫

- Quick Tasks: deepseek-chat - 快速任務
  📊 性價比分析
  
  | 任務類型                                            | 模型                | 成本/1M tokens | 使用場景         |
  | ----------------------------------------------- | ----------------- | ------------ | ------------ |
  | 核心架構                                            | Claude Opus 4.5   | ~$75         | 複雜系統設計、性能優化  |
  | Rust 開發                                         | GPT-5.2 Codex     | ~$50         | Rust 代碼生成、重構 |
  | 日常開發                                            | Claude Sonnet 4.5 | ~$15         | 網路協議、資料庫操作   |
  | 次要任務                                            | DeepSeek Chat     | ~$0.14       | 代碼探索、文檔編寫    |
  | 推理任務                                            | DeepSeek Reasoner | ~$0.28       | 測試調試、問題分析    |
  | 預計成本節省： 將 70% 的日常任務分配給 DeepSeek，可節省 60% 以上的總成本。 |                   |              |              |
  | 🚀 使用指南                                         |                   |              |              |
  | 針對 ArdorUO 專案的最佳實踐：                             |                   |              |              |
1. 複雜系統設計：
      opencode "設計 ECS 系統的移動組件" --category ecs-system

2. 網路協議開發：
      opencode "實現 UO 協議的 Twofish 加密" --category network-protocol

3. 性能優化：
      opencode "優化 Sled 資料庫的批量寫入" --category performance-optimization

4. 完整任務流程（使用 ultrawork）：
      opencode "ultrawork: 實現會話狀態機完善（任務 2.4）"

📁 專案配置位置

- 全域配置: ~/.config/opencode/oh-my-opencode.json
- 專案配置: /Users/lai/Project/ArdorUO/ardor-uo-server/.opencode/oh-my-opencode.json
- 開發指南: /Users/lai/Project/ArdorUO/ardor-uo-server/AGENTS.md
  🔧 自動化功能
1. 背景任務: 自動分配次要任務給 DeepSeek
2. 類別路由: 根據任務類型自動選擇最佳模型
3. 成本控制: 限制高成本模型的使用頻率
4. 專案感知: 自動讀取 AGENTS.md 了解專案規範
