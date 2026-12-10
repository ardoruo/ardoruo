// ============================================================================
// economy.rhai - 經濟系統腳本
// ============================================================================
// 功能：實現完整的遊戲經濟系統，包括貨幣、交易、物價波動、市場機制
// 版本：1.0.0
// 作者：ArdorUO 開發團隊
// ============================================================================

// ----------------------------------------------------------------------------
// 1. 配置系統
// ----------------------------------------------------------------------------

// 貨幣配置
let CURRENCY_CONFIG = #{
    base_currency: "Gold",          // 基礎貨幣
    currency_types: ["Gold", "Silver", "Copper"],  // 貨幣類型
    exchange_rates: #{              // 兌換率
        Gold: 100,                  // 1 Gold = 100 Silver
        Silver: 100,                // 1 Silver = 100 Copper
        Copper: 1
    },
    max_currency_per_player: 1000000,  // 單一玩家最大貨幣量
    tax_rate: 0.05,                 // 交易稅率 5%
    inflation_rate: 0.001,          // 每日通脹率 0.1%
    deflation_threshold: 0.8        // 通縮閾值（貨幣流通量低於80%）
};

// 物品價格配置
let ITEM_PRICE_CONFIG = #{
    price_categories: #{            // 價格類別
        common: #{ base: 10, variance: 0.3 },      // 普通物品
        uncommon: #{ base: 50, variance: 0.5 },    // 稀有物品
        rare: #{ base: 200, variance: 0.8 },       // 稀有物品
        epic: #{ base: 1000, variance: 1.2 },      // 史詩物品
        legendary: #{ base: 5000, variance: 2.0 }  // 傳說物品
    },
    supply_demand_factors: #{       // 供需因素
        high_demand: 1.5,           // 高需求價格倍數
        low_demand: 0.7,            // 低需求價格倍數
        high_supply: 0.6,           // 高供給價格倍數
        low_supply: 1.4             // 低供給價格倍數
    },
    seasonal_modifiers: #{          // 季節性調整
        spring: #{ modifier: 1.0, items: ["Herbs", "Seeds"] },
        summer: #{ modifier: 0.9, items: ["Armor", "Weapons"] },
        autumn: #{ modifier: 1.1, items: ["Food", "Potions"] },
        winter: #{ modifier: 1.2, items: ["Clothing", "Fuel"] }
    }
};

// 市場配置
let MARKET_CONFIG = #{
    max_listings_per_player: 50,    // 單一玩家最大掛單數
    listing_fee: 10,                // 掛單手續費（銅幣）
    transaction_fee: 0.02,          // 交易手續費 2%
    auction_duration: #{            // 拍賣持續時間（秒）
        short: 3600,                // 1小時
        medium: 86400,              // 24小時
        long: 604800                // 7天
    },
    price_fluctuation_range: 0.15,  // 價格波動範圍 ±15%
    market_update_interval: 300     // 市場更新間隔（秒）
};

// ----------------------------------------------------------------------------
// 2. 經濟管理器類別
// ----------------------------------------------------------------------------

// 經濟管理器
    // 建構子
        economy_state.currency_supply = #{ Gold: 0, Silver: 0, Copper: 0 };
        economy_state.item_prices = #{};
        economy_state.market_listings = #{};
        economy_state.transaction_history = [];
        economy_state.inflation_index = 1.0;
        economy_state.last_update_time = WorldAPI.get_game_time();
        
        // 初始化事件監聽器
        economy_state.init_event_listeners();
        
        print("經濟管理器初始化完成");
    
    // 初始化事件監聽器
    fn init_event_listeners() {
        // 物品交易事件
        ScriptEventAPI.register_event_handler("item_traded", |event| {
            economy_state.handle_item_trade(event);
        });
        
        // 貨幣獲取事件
        ScriptEventAPI.register_event_handler("currency_obtained", |event| {
            economy_state.handle_currency_obtained(event);
        });
        
        // 市場掛單事件
        ScriptEventAPI.register_event_handler("market_listing_created", |event| {
            economy_state.handle_market_listing(event);
        });
        
        // 每日更新事件
        ScriptEventAPI.register_event_handler("daily_update", |event| {
            update_economy();
        });
        
        print("經濟事件監聽器註冊完成");
    }
    
    // ------------------------------------------------------------------------
    // 3. 貨幣管理方法
    // ------------------------------------------------------------------------
    
    // 轉換貨幣
    fn convert_currency(amount, from_currency, to_currency) {
        if !CURRENCY_CONFIG.currency_types.contains(from_currency) {
            print(`錯誤：無效的來源貨幣 ${from_currency}`);
            return 0;
        }
        
        if !CURRENCY_CONFIG.currency_types.contains(to_currency) {
            print(`錯誤：無效的目標貨幣 ${to_currency}`);
            return 0;
        }
        
        // 轉換為基礎貨幣單位（銅幣）
        let base_amount = amount * CURRENCY_CONFIG.exchange_rates[from_currency];
        
        // 轉換為目標貨幣
        let result = base_amount / CURRENCY_CONFIG.exchange_rates[to_currency];
        
        // 應用通脹調整
        result = result * economy_state.inflation_index;
        
        // 四捨五入到小數點後2位
        return round(result, 2);
    }
    
    // 檢查貨幣限制
    fn check_currency_limit(player_id, amount, currency_type) {
        let player_wealth = EntityAPI.get_player_wealth(player_id);
        let current_amount = player_wealth[currency_type] ?? 0;
        let new_total = current_amount + amount;
        
        if new_total > CURRENCY_CONFIG.max_currency_per_player {
            print(`錯誤：玩家 ${player_id} 超過貨幣上限`);
            return false;
        }
        
        return true;
    }
    
    // 轉移貨幣
    fn transfer_currency(from_player, to_player, amount, currency_type) {
        // 檢查來源玩家是否有足夠貨幣
        let from_wealth = EntityAPI.get_player_wealth(from_player);
        if (from_wealth[currency_type] ?? 0) < amount {
            print(`錯誤：玩家 ${from_player} 貨幣不足`);
            return false;
        }
        
        // 檢查目標玩家貨幣限制
        if !check_currency_limit(to_player, amount, currency_type) {
            return false;
        }
        
        // 計算稅金
        let tax = amount * CURRENCY_CONFIG.tax_rate;
        let net_amount = amount - tax;
        
        // 執行轉移
        EntityAPI.adjust_player_wealth(from_player, currency_type, -amount);
        EntityAPI.adjust_player_wealth(to_player, currency_type, net_amount);
        
        // 記錄交易
        economy_state.record_transaction(#{
            type: "currency_transfer",
            from: from_player,
            to: to_player,
            amount: amount,
            currency: currency_type,
            tax: tax,
            timestamp: WorldAPI.get_game_time()
        });
        
        // 觸發事件
        ScriptEventAPI.trigger_event("currency_transferred", #{
            from_player: from_player,
            to_player: to_player,
            amount: net_amount,
            currency: currency_type,
            tax: tax
        });
        
        print(`貨幣轉移成功：${amount} ${currency_type} (稅金：${tax})`);
        return true;
    }
    
    // ------------------------------------------------------------------------
    // 4. 價格計算方法
    // ------------------------------------------------------------------------
    
    // 計算物品基礎價格
    fn calculate_base_price(item_id, quality, rarity) {
        let item_info = ItemAPI.get_item_info(item_id);
        if item_info.is_empty() {
            print(`錯誤：物品 ${item_id} 不存在`);
            return 0;
        }
        
        // 獲取價格類別
        let category = item_info.category ?? "common";
        let price_config = ITEM_PRICE_CONFIG.price_categories[category];
        
        if price_config.is_empty() {
            price_config = ITEM_PRICE_CONFIG.price_categories.common;
        }
        
        // 計算基礎價格
        let base_price = price_config.base;
        
        // 品質加成（0-100，50為標準）
        let quality_modifier = 1.0 + (quality - 50) * 0.01;
        
        // 稀有度加成
        let rarity_modifier = 1.0;
        switch rarity {
            "uncommon" => rarity_modifier = 1.5,
            "rare" => rarity_modifier = 2.5,
            "epic" => rarity_modifier = 4.0,
            "legendary" => rarity_modifier = 8.0,
            _ => rarity_modifier = 1.0
        }
        
        // 計算最終價格
        let final_price = base_price * quality_modifier * rarity_modifier;
        
        // 應用隨機波動
        let variance = price_config.variance;
        let random_factor = 1.0 + (random() * 2 - 1) * variance;
        
        final_price = final_price * random_factor;
        
        // 應用通脹調整
        final_price = final_price * economy_state.inflation_index;
        
        return round(final_price, 2);
    }
    
    // 計算市場價格（考慮供需）
    fn calculate_market_price(item_id) {
        let base_price = calculate_base_price(item_id, 50, "common");
        
        // 獲取供需數據
        let supply = WorldAPI.get_item_supply(item_id);
        let demand = WorldAPI.get_item_demand(item_id);
        
        // 計算供需調整
        let supply_demand_ratio = supply / (demand + 1);  // 避免除以零
        
        let adjustment = 1.0;
        if supply_demand_ratio > 2.0 {
            // 供過於求
            adjustment = ITEM_PRICE_CONFIG.supply_demand_factors.high_supply;
        } else if supply_demand_ratio < 0.5 {
            // 供不應求
            adjustment = ITEM_PRICE_CONFIG.supply_demand_factors.low_supply;
        } else if demand > supply * 3 {
            // 高需求
            adjustment = ITEM_PRICE_CONFIG.supply_demand_factors.high_demand;
        } else if demand < supply * 0.3 {
            // 低需求
            adjustment = ITEM_PRICE_CONFIG.supply_demand_factors.low_demand;
        }
        
        // 季節性調整
        let season = WorldAPI.get_current_season();
        let seasonal_config = ITEM_PRICE_CONFIG.seasonal_modifiers[season];
        
        let seasonal_adjustment = 1.0;
        if !seasonal_config.is_empty() {
            let item_info = ItemAPI.get_item_info(item_id);
            let item_category = item_info.category ?? "";
            
            if seasonal_config.items.contains(item_category) {
                seasonal_adjustment = seasonal_config.modifier;
            }
        }
        
        // 計算最終市場價格
        let market_price = base_price * adjustment * seasonal_adjustment;
        
        // 應用市場波動
        let fluctuation = (random() * 2 - 1) * MARKET_CONFIG.price_fluctuation_range;
        market_price = market_price * (1.0 + fluctuation);
        
        return round(market_price, 2);
    }
    
    // 更新物品價格
    fn update_item_prices() {
        let all_items = ItemAPI.get_all_item_types();
        
        for item_id in all_items {
            let market_price = calculate_market_price(item_id);
            economy_state.item_prices[item_id] = market_price;
            
            // 更新世界中的物品價格
            WorldAPI.set_item_base_price(item_id, market_price);
        }
        
        print(`已更新 ${all_items.len()} 個物品的價格`);
    }
    
    // ------------------------------------------------------------------------
    // 5. 市場交易方法
    // ------------------------------------------------------------------------
    
    // 創建市場掛單
    fn create_market_listing(player_id, item_id, quantity, price_per_unit, duration_type) {
        // 檢查玩家是否有足夠物品
        let player_inventory = EntityAPI.get_player_inventory(player_id);
        let item_count = player_inventory.count_item(item_id);
        
        if item_count < quantity {
            print(`錯誤：玩家 ${player_id} 物品數量不足`);
            return ();
        }
        
        // 檢查掛單限制
        let player_listings = get_player_listings(player_id);
        if player_listings.len() >= MARKET_CONFIG.max_listings_per_player {
            print(`錯誤：玩家 ${player_id} 達到掛單上限`);
            return ();
        }
        
        // 計算手續費
        let listing_fee = MARKET_CONFIG.listing_fee;
        if !check_currency_limit(player_id, -listing_fee, "Copper") {
            print(`錯誤：玩家 ${player_id} 貨幣不足支付手續費`);
            return ();
        }
        
        // 支付手續費
        EntityAPI.adjust_player_wealth(player_id, "Copper", -listing_fee);
        
        // 從玩家庫存移除物品
        EntityAPI.remove_item_from_player(player_id, item_id, quantity);
        
        // 創建掛單
        let listing_id = WorldAPI.generate_unique_id();
        let duration = MARKET_CONFIG.auction_duration[duration_type] || MARKET_CONFIG.auction_duration.medium;
        let expiry_time = WorldAPI.get_game_time() + duration;
        
        let listing = #{
            id: listing_id,
            player_id: player_id,
            item_id: item_id,
            quantity: quantity,
            price_per_unit: price_per_unit,
            total_price: quantity * price_per_unit,
            created_time: WorldAPI.get_game_time(),
            expiry_time: expiry_time,
            status: "active",
            bids: []
        };
        
        economy_state.market_listings[listing_id] = listing;
        
        // 記錄交易
        economy_state.record_transaction(#{
            type: "market_listing_created",
            listing_id: listing_id,
            player_id: player_id,
            item_id: item_id,
            quantity: quantity,
            price: price_per_unit,
            fee: listing_fee,
            timestamp: WorldAPI.get_game_time()
        });
        
        // 觸發事件
        ScriptEventAPI.trigger_event("market_listing_created", #{
            listing_id: listing_id,
            player_id: player_id,
            item_id: item_id,
            quantity: quantity,
            price: price_per_unit
        });
        
        print(`市場掛單創建成功：${listing_id}`);
        return listing_id;
    }
    
    // 購買市場物品
    fn purchase_market_listing(buyer_id, listing_id, quantity) {
        let listing = economy_state.market_listings[listing_id];
        
        if listing.is_empty() {
            print(`錯誤：掛單 ${listing_id} 不存在`);
            return false;
        }
        
        if listing.status != "active" {
            print(`錯誤：掛單 ${listing_id} 狀態為 ${listing.status}`);
            return false;
        }
        
        if WorldAPI.get_game_time() > listing.expiry_time {
            print(`錯誤：掛單 ${listing_id} 已過期`);
            listing.status = "expired";
            return false;
        }
        
        if quantity > listing.quantity {
            print(`錯誤：購買數量超過可用數量`);
            return false;
        }
        
        // 計算總價和手續費
        let total_price = quantity * listing.price_per_unit;
        let transaction_fee = total_price * MARKET_CONFIG.transaction_fee;
        let final_price = total_price + transaction_fee;
        
        // 檢查買家貨幣
        let buyer_wealth = EntityAPI.get_player_wealth(buyer_id);
        if (buyer_wealth.Gold ?? 0) < final_price {
            print(`錯誤：買家 ${buyer_id} 貨幣不足`);
            return false;
        }
        
        // 執行交易
        // 1. 買家支付貨幣
        EntityAPI.adjust_player_wealth(buyer_id, "Gold", -final_price);
        
        // 2. 賣家獲得貨幣（扣除手續費）
        let seller_income = total_price - transaction_fee;
        EntityAPI.adjust_player_wealth(listing.player_id, "Gold", seller_income);
        
        // 3. 買家獲得物品
        EntityAPI.add_item_to_player(buyer_id, listing.item_id, quantity);
        
        // 4. 更新掛單
        listing.quantity -= quantity;
        if listing.quantity <= 0 {
            listing.status = "sold";
            economy_state.market_listings.remove(listing_id);
        }
        
        // 記錄交易
        economy_state.record_transaction(#{
            type: "market_purchase",
            listing_id: listing_id,
            buyer_id: buyer_id,
            seller_id: listing.player_id,
            item_id: listing.item_id,
            quantity: quantity,
            price: total_price,
            fee: transaction_fee,
            timestamp: WorldAPI.get_game_time()
        });
        
        // 觸發事件
        ScriptEventAPI.trigger_event("market_purchase_completed", #{
            listing_id: listing_id,
            buyer_id: buyer_id,
            seller_id: listing.player_id,
            item_id: listing.item_id,
            quantity: quantity,
            price: total_price,
            fee: transaction_fee
        });
        
        print(`市場購買成功：${quantity} 個 ${listing.item_id}`);
        return true;
    }
    
    // 取消市場掛單
    fn cancel_market_listing(player_id, listing_id) {
        let listing = economy_state.market_listings[listing_id];
        
        if listing.is_empty() {
            print(`錯誤：掛單 ${listing_id} 不存在`);
            return false;
        }
        
        if listing.player_id != player_id {
            print(`錯誤：玩家 ${player_id} 無權取消此掛單`);
            return false;
        }
        
        if listing.status != "active" {
            print(`錯誤：掛單 ${listing_id} 狀態為 ${listing.status}`);
            return false;
        }
        
        // 返還物品給玩家
        EntityAPI.add_item_to_player(player_id, listing.item_id, listing.quantity);
        
        // 更新掛單狀態
        listing.status = "cancelled";
        economy_state.market_listings.remove(listing_id);
        
        // 記錄交易
        economy_state.record_transaction(#{
            type: "market_listing_cancelled",
            listing_id: listing_id,
            player_id: player_id,
            item_id: listing.item_id,
            quantity: listing.quantity,
            timestamp: WorldAPI.get_game_time()
        });
        
        print(`市場掛單取消成功：${listing_id}`);
        return true;
    }
    
    // ------------------------------------------------------------------------
    // 6. 經濟更新方法
    // ------------------------------------------------------------------------
    
    // 更新經濟系統
    fn update_economy() {
        let current_time = WorldAPI.get_game_time();
        let time_since_update = current_time - economy_state.last_update_time;
        
        // 每5分鐘更新一次市場價格
        if time_since_update >= MARKET_CONFIG.market_update_interval {
            update_item_prices();
            economy_state.last_update_time = current_time;
        }
        
        // 每日更新通脹指數
        if WorldAPI.is_new_day() {
            economy_state.update_inflation();
            economy_state.cleanup_expired_listings();
            generate_economic_report();
        }
        
        // 更新市場掛單狀態
        economy_state.update_market_listings();
    }
    
    // 更新通脹指數
    fn update_inflation() {
        // 計算貨幣流通量
        let total_currency = 0;
        for currency in CURRENCY_CONFIG.currency_types {
            total_currency += economy_state.currency_supply[currency] ?? 0;
        }
        
        // 計算玩家總財富
        let total_player_wealth = WorldAPI.get_total_player_wealth();
        
        // 計算流通比率
        let circulation_ratio = total_player_wealth / (total_currency + 1);
        
        // 調整通脹率
        let inflation_adjustment = 1.0;
        if circulation_ratio < CURRENCY_CONFIG.deflation_threshold {
            // 通縮：流通量不足
            inflation_adjustment = 0.99;
        } else {
            // 正常通脹
            inflation_adjustment = 1.0 + CURRENCY_CONFIG.inflation_rate;
        }
        
        // 更新通脹指數
        economy_state.inflation_index *= inflation_adjustment;
        
        // 更新貨幣供給
        for currency in CURRENCY_CONFIG.currency_types {
            economy_state.currency_supply[currency] = WorldAPI.get_currency_supply(currency);
        }
        
        print(`通脹指數更新：${round(economy_state.inflation_index, 4)} (調整：${inflation_adjustment})`);
    }
    
    // 清理過期掛單
    fn cleanup_expired_listings() {
        let current_time = WorldAPI.get_game_time();
        let expired_count = 0;
        
        for (listing_id, listing) in economy_state.market_listings {
            if listing.status == "active" && current_time > listing.expiry_time {
                // 返還物品給賣家
                EntityAPI.add_item_to_player(listing.player_id, listing.item_id, listing.quantity);
                
                // 更新狀態
                listing.status = "expired";
                expired_count += 1;
                
                // 記錄交易
                let transaction = #{
                    type: "market_listing_expired",
                    listing_id: listing_id,
                    player_id: listing.player_id,
                    item_id: listing.item_id,
                    quantity: listing.quantity,
                    timestamp: current_time
                };
                economy_state.record_transaction(transaction);
            }
        }
        
        if expired_count > 0 {
            print(`清理了 ${expired_count} 個過期掛單`);
        }
    }
    
    // 更新市場掛單狀態
    fn update_market_listings() {
        let current_time = WorldAPI.get_game_time();
        
        for (listing_id, listing) in economy_state.market_listings {
            if listing.status == "active" {
                // 檢查是否接近過期（最後1小時）
                let time_remaining = listing.expiry_time - current_time;
                if time_remaining <= 3600 && time_remaining > 0 {
                    // 發送提醒
                    let remaining_minutes = round(time_remaining / 60, 0);
                    let expiry_message = "您的掛單 " + listing_id + " 將在 " + remaining_minutes + " 分鐘後過期";
                    WorldAPI.send_notification_to_player(listing.player_id, expiry_message);
                }
            }
        }
    }
    
    // ------------------------------------------------------------------------
    // 7. 報告和統計方法
    // ------------------------------------------------------------------------
    
    // 生成經濟報告
    fn generate_economic_report() {
        let report = #{
            timestamp: WorldAPI.get_game_time(),
            inflation_index: round(economy_state.inflation_index, 4),
            currency_supply: economy_state.currency_supply,
            total_listings: economy_state.market_listings.len(),
            active_listings: economy_state.count_active_listings(),
            total_transactions_today: economy_state.count_todays_transactions(),
            average_item_price: economy_state.calculate_average_price(),
            richest_players: economy_state.get_top_wealthy_players(5),
            most_traded_items: economy_state.get_most_traded_items(10)
        };
        
        // 保存報告
        WorldAPI.save_economic_report(report);
        
        // 發送給管理員
        WorldAPI.send_report_to_admins("每日經濟報告", report);
        
        print("每日經濟報告已生成");
        return report;
    }
    
    // 計算平均價格
    fn calculate_average_price() {
        if economy_state.item_prices.is_empty() {
            return 0;
        }
        
        let total = 0;
        let count = 0;
        
        for (item_id, price) in economy_state.item_prices {
            total += price;
            count += 1;
        }
        
        return round(total / count, 2);
    }
    
    // 統計活躍掛單
    fn count_active_listings() {
        let count = 0;
        for (listing_id, listing) in economy_state.market_listings {
            if listing.status == "active" {
                count += 1;
            }
        }
        return count;
    }
    
    // 統計今日交易
    fn count_todays_transactions() {
        let today_start = WorldAPI.get_today_start_time();
        let count = 0;
        
        for transaction in economy_state.transaction_history {
            if transaction.timestamp >= today_start {
                count += 1;
            }
        }
        
        return count;
    }
    
    // 獲取最富有的玩家
    fn get_top_wealthy_players(limit) {
        let all_players = WorldAPI.get_all_online_players();
        let player_wealths = [];
        
        for player_id in all_players {
            let wealth = EntityAPI.get_player_wealth(player_id);
            let total_wealth = 0;
            
            for currency in CURRENCY_CONFIG.currency_types {
                let amount = wealth[currency] ?? 0;
                // 轉換為金幣
                total_wealth += convert_currency(amount, currency, "Gold");
            }
            
            player_wealths.push(#{ player_id: player_id, wealth: total_wealth });
        }
        
        // 排序（降序）
        player_wealths.sort(|a, b| if b.wealth > a.wealth { -1 } else if b.wealth < a.wealth { 1 } else { 0 });
        
        // 返回前N名
        return player_wealths.slice(0, limit);
    }
    
    // 獲取交易最頻繁的物品
    fn get_most_traded_items(limit) {
        let item_counts = #{};
        let today_start = WorldAPI.get_today_start_time();
        
        for transaction in economy_state.transaction_history {
            if transaction.timestamp >= today_start && transaction.item_id {
                let item_id = transaction.item_id;
                item_counts[item_id] = (item_counts[item_id] ?? 0) + 1;
            }
        }
        
        // 轉換為陣列並排序
        let items_array = [];
        for (item_id, count) in item_counts {
            items_array.push(#{ item_id: item_id, trade_count: count });
        }
        
        items_array.sort(|a, b| if b.trade_count > a.trade_count { -1 } else if b.trade_count < a.trade_count { 1 } else { 0 });
        
        // 返回前N名
        return items_array.slice(0, limit);
    }
    
    // ------------------------------------------------------------------------
    // 8. 事件處理方法
    // ------------------------------------------------------------------------
    
    // 處理物品交易事件
    fn handle_item_trade(event) {
        let buyer_id = event.buyer_id;
        let seller_id = event.seller_id;
        let item_id = event.item_id;
        let quantity = event.quantity;
        let price = event.price;
        
        // 記錄交易
        economy_state.record_transaction(#{
            type: "player_trade",
            buyer_id: buyer_id,
            seller_id: seller_id,
            item_id: item_id,
            quantity: quantity,
            price: price,
            timestamp: WorldAPI.get_game_time()
        });
        
        // 更新物品供需數據
        WorldAPI.increment_item_demand(item_id, quantity * 0.1);
        WorldAPI.decrement_item_supply(item_id, quantity * 0.1);
        
        print(`玩家交易記錄：${quantity} 個 ${item_id}，價格 ${price}`);
    }
    
    // 處理貨幣獲取事件
    fn handle_currency_obtained(event) {
        let player_id = event.player_id;
        let amount = event.amount;
        let currency_type = event.currency_type;
        let source = event.source ?? "unknown";
        
        // 記錄貨幣獲取
        economy_state.record_transaction(#{
            type: "currency_obtained",
            player_id: player_id,
            amount: amount,
            currency: currency_type,
            source: source,
            timestamp: WorldAPI.get_game_time()
        });
        
        // 更新貨幣供給
        economy_state.currency_supply[currency_type] = (economy_state.currency_supply[currency_type] ?? 0) + amount;
        
        print(`貨幣獲取記錄：玩家 ${player_id} 獲得 ${amount} ${currency_type} (來源：${source})`);
    }
    
    // 處理市場掛單事件
    fn handle_market_listing(event) {
        let listing_id = event.listing_id;
        let player_id = event.player_id;
        let item_id = event.item_id;
        let quantity = event.quantity;
        let price = event.price;
        
        // 更新物品供需數據
        WorldAPI.increment_item_supply(item_id, quantity * 0.5);
        
        print(`市場掛單記錄：${listing_id}，物品 ${item_id}，數量 ${quantity}`);
    }
    
    // ------------------------------------------------------------------------
    // 9. 輔助方法
    // ------------------------------------------------------------------------
    
    // 記錄交易
    fn record_transaction(transaction) {
        economy_state.transaction_history.push(transaction);
        
        // 限制歷史記錄大小
        if economy_state.transaction_history.len() > 10000 {
            economy_state.transaction_history = economy_state.transaction_history.slice(-5000);
        }
    }
    
    // 獲取玩家掛單
    fn get_player_listings(player_id) {
        let player_listings = [];
        
        for (listing_id, listing) in economy_state.market_listings {
            if listing.player_id == player_id && listing.status == "active" {
                player_listings.push(listing);
            }
        }
        
        return player_listings;
    }
    
    // 獲取物品市場價格
    fn get_item_market_price(item_id) {
        return economy_state.item_prices[item_id] || calculate_market_price(item_id);
    }
    
    // 獲取經濟統計
    fn get_economic_stats() {
        return #{
            inflation_index: economy_state.inflation_index,
            currency_supply: economy_state.currency_supply,
            total_listings: economy_state.market_listings.len(),
            active_listings: economy_state.count_active_listings(),
            total_transactions: economy_state.transaction_history.len(),
            average_price: economy_state.calculate_average_price()
        };
    }
    
    // 四捨五入函數
    fn round(value, decimals) {
        let factor = 10.0 ^ decimals;
        return (value * factor).round() / factor;
    }

// ----------------------------------------------------------------------------
// 10. 初始化經濟管理器
// ----------------------------------------------------------------------------

// 創建經濟管理器實例
let economy_manager = #{ currency_supply: #{ Gold: 0, Silver: 0, Copper: 0 }, item_prices: #{}, market_listings: #{}, transaction_history: [], inflation_index: 1.0, last_update_time: () };

// 初始化經濟事件監聽器
init_event_listeners();

print("經濟管理器初始化完成");

// 導出公共 API
// 公共 API 以腳本內函式形式提供（Rhai 不支援 export 語法）

// ----------------------------------------------------------------------------
// 11. 啟動經濟系統
// ----------------------------------------------------------------------------

print("================================================");
print("經濟系統腳本加載完成");
print("版本：1.0.0");
print("功能：貨幣管理、價格計算、市場交易、經濟統計");
print("================================================");

// 初始價格更新
economy_manager.update_item_prices();

// 註冊定期更新
WorldAPI.register_periodic_update(60, || {
    economy_manager.update_economy();
});

print("經濟系統已啟動，定期更新已註冊");

// ============================================================================
// 腳本結束
// ============================================================================