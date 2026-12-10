// 天氣系統腳本示例
// 這是一個動態天氣系統，會影響遊戲環境和玩家狀態

// 天氣類型配置
let WEATHER_TYPES = #{
    clear: #{
        name: "晴朗",
        description: "萬里無雲的好天氣",
        sky_color: "light_blue",
        light_level: 1.0,
        temperature: 22,  // 攝氏度
        humidity: 0.3,
        wind_speed: 1.0,
        particle_effect: (),
        sound_effect: (),
        duration_min: 30,  // 分鐘
        duration_max: 120,
        transition_time: 5,  // 過渡時間（分鐘）
        
        // 對玩家的影響
        player_effects: #{
            health_regen_bonus: 0.1,  // 生命恢復加成
            stamina_regen_bonus: 0.1,  // 耐力恢復加成
            movement_speed_bonus: 0.0,
            visibility_bonus: 0.2      // 視野加成
        },
        
        // 對環境的影響
        environment_effects: #{
            plant_growth_bonus: 0.2,
            animal_spawn_bonus: 0.1,
            fire_spread_chance: 0.0
        }
    },
    
    cloudy: #{
        name: "多雲",
        description: "天空布滿雲層",
        sky_color: "gray",
        light_level: 0.7,
        temperature: 18,
        humidity: 0.5,
        wind_speed: 2.0,
        particle_effect: "clouds",
        sound_effect: "wind_light",
        duration_min: 20,
        duration_max: 90,
        transition_time: 3,
        
        player_effects: #{
            health_regen_bonus: 0.0,
            stamina_regen_bonus: 0.0,
            movement_speed_bonus: 0.0,
            visibility_bonus: -0.1
        },
        
        environment_effects: #{
            plant_growth_bonus: 0.0,
            animal_spawn_bonus: 0.0,
            fire_spread_chance: 0.0
        }
    },
    
    rainy: #{
        name: "下雨",
        description: "細雨綿綿",
        sky_color: "dark_gray",
        light_level: 0.5,
        temperature: 15,
        humidity: 0.8,
        wind_speed: 3.0,
        particle_effect: "rain",
        sound_effect: "rain",
        duration_min: 15,
        duration_max: 60,
        transition_time: 2,
        
        player_effects: #{
            health_regen_bonus: -0.1,
            stamina_regen_bonus: -0.1,
            movement_speed_bonus: -0.1,
            visibility_bonus: -0.3,
            wet_effect: true  // 潮濕效果
        },
        
        environment_effects: #{
            plant_growth_bonus: 0.3,
            animal_spawn_bonus: -0.2,
            fire_spread_chance: -0.5,
            extinguishes_fire: true
        }
    },
    
    stormy: #{
        name: "暴風雨",
        description: "狂風暴雨，電閃雷鳴",
        sky_color: "black",
        light_level: 0.3,
        temperature: 12,
        humidity: 0.9,
        wind_speed: 8.0,
        particle_effect: "heavy_rain",
        sound_effect: "thunderstorm",
        duration_min: 10,
        duration_max: 30,
        transition_time: 1,
        
        player_effects: #{
            health_regen_bonus: -0.2,
            stamina_regen_bonus: -0.2,
            movement_speed_bonus: -0.2,
            visibility_bonus: -0.5,
            wet_effect: true,
            cold_effect: true  // 寒冷效果
        },
        
        environment_effects: #{
            plant_growth_bonus: 0.1,
            animal_spawn_bonus: -0.5,
            fire_spread_chance: -1.0,
            extinguishes_fire: true,
            lightning_strikes: true
        }
    },
    
    snowy: #{
        name: "下雪",
        description: "雪花飄飄",
        sky_color: "white_gray",
        light_level: 0.8,
        temperature: -5,
        humidity: 0.6,
        wind_speed: 2.0,
        particle_effect: "snow",
        sound_effect: "wind_snow",
        duration_min: 25,
        duration_max: 80,
        transition_time: 4,
        
        player_effects: #{
            health_regen_bonus: -0.1,
            stamina_regen_bonus: -0.1,
            movement_speed_bonus: -0.15,
            visibility_bonus: -0.2,
            cold_effect: true
        },
        
        environment_effects: #{
            plant_growth_bonus: -0.1,
            animal_spawn_bonus: -0.3,
            fire_spread_chance: -0.3,
            snow_accumulation: true
        }
    },
    
    foggy: #{
        name: "霧天",
        description: "濃霧瀰漫，能見度低",
        sky_color: "light_gray",
        light_level: 0.6,
        temperature: 10,
        humidity: 0.95,
        wind_speed: 0.5,
        particle_effect: "fog",
        sound_effect: (),
        duration_min: 20,
        duration_max: 50,
        transition_time: 3,
        
        player_effects: #{
            health_regen_bonus: 0.0,
            stamina_regen_bonus: 0.0,
            movement_speed_bonus: -0.05,
            visibility_bonus: -0.7  // 大幅降低能見度
        },
        
        environment_effects: #{
            plant_growth_bonus: 0.1,
            animal_spawn_bonus: 0.0,
            fire_spread_chance: 0.0,
            hides_creatures: true  // 隱藏生物
        }
    }
};

// 季節配置
let SEASONS = #{
    spring: #{
        name: "春季",
        temperature_range: #{ min: 10, max: 25 },
        humidity_range: #{ min: 0.4, max: 0.7 },
        common_weather: ["clear", "cloudy", "rainy"],
        rare_weather: ["foggy"],
        weather_changes_fast: true,
        day_length: 14,  // 小時
        plant_growth_multiplier: 1.5
    },
    
    summer: #{
        name: "夏季",
        temperature_range: #{ min: 20, max: 35 },
        humidity_range: #{ min: 0.3, max: 0.6 },
        common_weather: ["clear", "cloudy"],
        rare_weather: ["stormy"],
        weather_changes_slow: true,
        day_length: 16,
        plant_growth_multiplier: 2.0
    },
    
    autumn: #{
        name: "秋季",
        temperature_range: #{ min: 5, max: 20 },
        humidity_range: #{ min: 0.5, max: 0.8 },
        common_weather: ["clear", "cloudy", "rainy", "foggy"],
        rare_weather: ["stormy"],
        weather_changes_moderate: true,
        day_length: 12,
        plant_growth_multiplier: 1.0
    },
    
    winter: #{
        name: "冬季",
        temperature_range: #{ min: -10, max: 5 },
        humidity_range: #{ min: 0.4, max: 0.7 },
        common_weather: ["cloudy", "snowy"],
        rare_weather: ["clear", "stormy"],
        weather_changes_slow: true,
        day_length: 10,
        plant_growth_multiplier: 0.5
    }
};

// 天氣系統狀態
let current_weather = "clear";
let previous_weather = "clear";
let next_weather = "clear";
let weather_start_time = 0;
let weather_duration = 0;
let weather_transition_progress = 0;  // 0.0 到 1.0
let is_transitioning = false;

let current_season = "spring";
let season_start_day = 0;
let season_duration_days = 90;  // 每個季節90天

let current_temperature = 20;
let current_humidity = 0.5;
let current_wind_speed = 1.0;
let current_wind_direction = 0;  // 角度，0=北，90=東，180=南，270=西

let time_of_day = 12;  // 小時 (0-23)
let day_length = 24;   // 實際遊戲時間中的一天長度（小時）

// 區域天氣（不同區域可能有不同天氣）
let regional_weather = #{};  // 區域ID -> 天氣類型

// 天氣預報
let weather_forecast = [];  // 未來幾小時的天氣預測

// 初始化天氣系統
fn init_weather_system() {
    print("初始化天氣系統...");
    
    // 設置初始天氣
    set_weather("clear", true);
    
    // 設置初始季節
    set_season("spring");
    
    // 註冊更新事件
    world.register_event_handler("game_update", |delta_time| {
        update_weather(delta_time);
        update_time_of_day(delta_time);
    });
    
    // 註冊每日更新事件
    world.register_event_handler("new_day", || {
        update_season();
        generate_weather_forecast();
    });
    
    // 生成天氣預報
    generate_weather_forecast();
    
    print("天氣系統初始化完成！");
    print("當前天氣: " + WEATHER_TYPES[current_weather].name);
    print("當前季節: " + SEASONS[current_season].name);
}

// 設置天氣
fn set_weather(weather_type, immediate) {
    if immediate == () {
        immediate = false;
    }
    if !WEATHER_TYPES.has(weather_type) {
        print("錯誤：未知的天氣類型: " + weather_type);
        return false;
    }
    
    let new_weather = WEATHER_TYPES[weather_type];
    
    if immediate {
        // 立即切換天氣
        previous_weather = current_weather;
        current_weather = weather_type;
        weather_start_time = world.get_current_time();
        weather_duration = random(new_weather.duration_min, new_weather.duration_max) * 60;  // 轉換為秒
        
        // 應用天氣效果
        apply_weather_effects(current_weather);
        
        print("天氣立即變更為: " + new_weather.name);
        print("預計持續時間: " + (weather_duration / 60).to_int() + " 分鐘");
        
        // 廣播天氣變化
        broadcast_weather_change(previous_weather, current_weather);
        
        return true;
    } else {
        // 設置為下一個天氣，開始過渡
        next_weather = weather_type;
        is_transitioning = true;
        weather_transition_progress = 0;
        
        print("開始天氣過渡到: " + new_weather.name);
        print("過渡時間: " + new_weather.transition_time + " 分鐘");
        
        return true;
    }
}

// 應用天氣效果
fn apply_weather_effects(weather_type) {
    let weather = WEATHER_TYPES[weather_type];
    
    // 更新環境變量
    current_temperature = weather.temperature;
    current_humidity = weather.humidity;
    current_wind_speed = weather.wind_speed;
    
    // 隨機風向
    current_wind_direction = random(0, 360);
    
    // 設置天空顏色和亮度
    world.set_sky_color(weather.sky_color);
    world.set_light_level(weather.light_level);
    
    // 播放粒子效果
    if weather.particle_effect != () {
        world.start_particle_effect(weather.particle_effect, weather_duration);
    }
    
    // 播放音效
    if weather.sound_effect != () {
        world.play_ambient_sound(weather.sound_effect, weather_duration);
    }
    
    // 應用玩家效果
    apply_player_weather_effects(weather.player_effects);
    
    // 應用環境效果
    apply_environment_weather_effects(weather.environment_effects);
    
    // 觸發天氣變化事件
    world.trigger_event("weather_changed", #{
        old_weather: previous_weather,
        new_weather: current_weather,
        weather_data: weather,
        temperature: current_temperature,
        humidity: current_humidity,
        wind_speed: current_wind_speed,
        wind_direction: current_wind_direction
    });
}

// 應用玩家天氣效果
fn apply_player_weather_effects(effects) {
    // 獲取所有在線玩家
    let online_players = world.get_online_players();
    
    for player in online_players {
        // 應用效果加成
        if effects.health_regen_bonus != 0 {
            let current_regen = entity.get_player_health_regen(player);
            entity.set_player_health_regen(player, current_regen + effects.health_regen_bonus);
        }
        
        if effects.stamina_regen_bonus != 0 {
            let current_regen = entity.get_player_stamina_regen(player);
            entity.set_player_stamina_regen(player, current_regen + effects.stamina_regen_bonus);
        }
        
        if effects.movement_speed_bonus != 0 {
            let current_speed = entity.get_entity_speed(player);
            entity.set_entity_speed(player, current_speed * (1.0 + effects.movement_speed_bonus));
        }
        
        if effects.visibility_bonus != 0 {
            let current_visibility = entity.get_player_visibility(player);
            entity.set_player_visibility(player, current_visibility * (1.0 + effects.visibility_bonus));
        }
        
        // 應用特殊效果
        if effects.wet_effect {
            entity.add_status_effect(player, "wet", weather_duration);
        }
        
        if effects.cold_effect {
            entity.add_status_effect(player, "cold", weather_duration);
        }
        
        // 通知玩家
        world.show_message_to_player(player, "天氣變化: " + WEATHER_TYPES[current_weather].name);
        world.show_message_to_player(player, WEATHER_TYPES[current_weather].description);
        
        if effects.health_regen_bonus > 0 {
            world.show_message_to_player(player, "效果: 生命恢復速度增加");
        } else if effects.health_regen_bonus < 0 {
            world.show_message_to_player(player, "效果: 生命恢復速度降低");
        }
    }
}

// 應用環境天氣效果
fn apply_environment_weather_effects(effects) {
    // 植物生長加成
    if effects.plant_growth_bonus != 0 {
        world.set_plant_growth_rate(1.0 + effects.plant_growth_bonus);
    }
    
    // 動物生成加成
    if effects.animal_spawn_bonus != 0 {
        world.set_animal_spawn_rate(1.0 + effects.animal_spawn_bonus);
    }
    
    // 火災傳播機率
    if effects.fire_spread_chance != 0 {
        world.set_fire_spread_chance(world.get_fire_spread_chance() + effects.fire_spread_chance);
    }
    
    // 熄滅火焰
    if effects.extinguishes_fire {
        world.extinguish_all_fires();
    }
    
    // 閃電
    if effects.lightning_strikes {
        start_lightning_strikes();
    }
    
    // 積雪
    if effects.snow_accumulation {
        start_snow_accumulation();
    }
    
    // 隱藏生物
    if effects.hides_creatures {
        world.set_creature_visibility(0.3);  // 降低生物可見度
    }
}

// 開始閃電打擊
fn start_lightning_strikes() {
    let strike_count = random(3, 10);
    let strike_interval = weather_duration / strike_count;
    
    for i in range(0, strike_count) {
        world.set_timeout(|| {
            strike_lightning();
        }, i * strike_interval);
    }
}

// 閃電打擊
fn strike_lightning() {
    // 隨機選擇位置
    let x = random(-500, 500);
    let y = random(-500, 500);
    let z = world.get_ground_height(x, y);
    
    // 創建閃電效果
    world.create_particle_effect("lightning", #{ x: x, y: y, z: z + 50 }, 0.5);
    world.play_sound_effect("thunder", #{ x: x, y: y, z: z });
    
    // 檢查是否有實體被擊中
    let nearby_entities = world.find_entities_near_position(x, y, z, 5.0);
    for entity_id in nearby_entities {
        if entity.has_tag(entity_id, "flammable") {
            // 點燃可燃物
            world.ignite_entity(entity_id);
        } else if entity.has_tag(entity_id, "player") || entity.has_tag(entity_id, "creature") {
            // 造成傷害
            let damage = random(20, 50);
            let current_health = entity.get_entity_health(entity_id);
            entity.set_entity_health(entity_id, current_health - damage);
            
            // 顯示傷害數字
            world.show_floating_text(entity_id, "-" + damage, "yellow");
            
            // 添加觸電效果
            entity.add_status_effect(entity_id, "electrocuted", 5.0);
        }
    }
    
    print("閃電擊中位置: (" + x + ", " + y + ", " + z + ")");
}

// 開始積雪
fn start_snow_accumulation() {
    let accumulation_rate = 0.1;  // 每分鐘積雪厚度（單位）
    let total_accumulation = (weather_duration / 60) * accumulation_rate;
    
    world.start_snow_accumulation(total_accumulation, weather_duration);
}

// 更新天氣
fn update_weather(delta_time) {
    let current_time = world.get_current_time();
    
    // 更新天氣過渡
    if is_transitioning {
        update_weather_transition(delta_time);
    }
    
    // 檢查當前天氣是否應該結束
    if current_time - weather_start_time >= weather_duration && ! is_transitioning {
        // 隨機選擇下一個天氣
        let next_weather_type = get_random_next_weather();
        set_weather(next_weather_type, false);  // 開始過渡
    }
    
    // 更新區域天氣
    update_regional_weather(delta_time);
    
    // 更新天氣效果（每5秒一次）
    if (current_time % 5) < delta_time {
        update_weather_effects();
    }
}

// 更新天氣過渡
fn update_weather_transition(delta_time) {
    let target_weather = WEATHER_TYPES[next_weather];
    let transition_duration = target_weather.transition_time * 60;  // 轉換為秒
    
    weather_transition_progress += delta_time / transition_duration;
    
    if weather_transition_progress >= 1.0 {
        // 過渡完成
        previous_weather = current_weather;
        current_weather = next_weather;
        weather_start_time = world.get_current_time();
        weather_duration = random(target_weather.duration_min, target_weather.duration_max) * 60;
        is_transitioning = false;
        weather_transition_progress = 0;
        
        // 應用新天氣效果
        apply_weather_effects(current_weather);
        
        print("天氣過渡完成！現在是: " + target_weather.name);
        broadcast_weather_change(previous_weather, current_weather);
    } else {
        // 正在過渡，混合兩種天氣的效果
        let prev_weather = WEATHER_TYPES[previous_weather];
        let next_weather_data = WEATHER_TYPES[next_weather];
        
        // 線性插值
        let progress = weather_transition_progress;
        
        // 混合溫度
        current_temperature = lerp(prev_weather.temperature, next_weather_data.temperature, progress);
        
        // 混合濕度
        current_humidity = lerp(prev_weather.humidity, next_weather_data.humidity, progress);
        
        // 混合風速
        current_wind_speed = lerp(prev_weather.wind_speed, next_weather_data.wind_speed, progress);
        
        // 混合亮度
        let light_level = lerp(prev_weather.light_level, next_weather_data.light_level, progress);
        world.set_light_level(light_level);
        
        // 顯示過渡效果
        if progress > 0.5 && next_weather_data.particle_effect != () {
            // 開始顯示新天氣的粒子效果（半透明）
            world.start_particle_effect(next_weather_data.particle_effect, 1.0, progress);
        }
    }
}

// 更新時間
fn update_time_of_day(delta_time) {
    // 計算遊戲時間流逝（假設現實1秒 = 遊戲1分鐘）
    let game_minutes_per_real_second = 1.0;
    let game_hours_passed = delta_time * game_minutes_per_real_second / 60;
    
    time_of_day += game_hours_passed;
    
    // 處理日循環
    if time_of_day >= 24 {
        time_of_day -= 24;
        
        // 新的一天開始
        world.trigger_event("new_day", #{});
    }
    
    // 更新光照（基於時間）
    update_lighting_based_on_time();
}

// 基於時間更新光照
fn update_lighting_based_on_time() {
    // 計算太陽高度（簡單的正弦波模型）
    let hour_angle = (time_of_day - 12) * 15;  // 每小時15度
    let sun_altitude = math::sin(hour_angle * math::pi / 180) * 45 + 45;  // 0-90度
    
    // 計算光照強度
    let light_intensity = 0;
    if sun_altitude > 0 {
        light_intensity = math::sin(sun_altitude * math::pi / 180);
    }
    
    // 考慮天氣影響
    let weather_light = WEATHER_TYPES[current_weather].light_level;
    let final_light = light_intensity * weather_light;
    
    // 設置環境光
    world.set_ambient_light(final_light);
    
    // 設置太陽位置
    let sun_direction = #{ x: math::cos(hour_angle * math::pi / 180), y: math::sin(hour_altitude * math::pi / 180), z: math::sin(hour_angle * math::pi / 180) };
    world.set_sun_direction(sun_direction);
    
    // 設置天空顏色（基於時間和天氣）
    let sky_color = get_sky_color_for_time();
    world.set_sky_color(sky_color);
}

// 獲取基於時間的天空顏色
fn get_sky_color_for_time() {
    let hour = time_of_day;
    
    if hour >= 6 && hour < 18 {
        // 白天
        return WEATHER_TYPES[current_weather].sky_color;
    } else if hour >= 5 && hour < 6 {
        // 黎明
        return "orange";
    } else if hour >= 18 && hour < 19 {
        // 黃昏
        return "purple";
    } else {
        // 夜晚
        return "dark_blue";
    }
}

// 設置季節
fn set_season(season_type) {
    if ! SEASONS.has(season_type) {
        print("錯誤：未知的季節: " + season_type);
        return false;
    }
    
    current_season = season_type;
    season_start_day = world.get_current_day();
    
    let season = SEASONS[season_type];
    day_length = season.day_length;
    
    print("季節變更為: " + season.name);
    
    // 觸發季節變化事件
    world.trigger_event("season_changed", #{
        old_season: previous_season,
        new_season: current_season,
        season_data: season
    });
    
    return true;
}

// 更新季節
fn update_season() {
    let current_day = world.get_current_day();
    let days_in_season = current_day - season_start_day;
    
    if days_in_season >= season_duration_days {
        // 切換到下一個季節
        let season_order = ["spring", "summer", "autumn", "winter"];
        let current_index = season_order.index_of(current_season);
        let next_index = (current_index + 1) % season_order.len();
        
        let previous_season = current_season;
        set_season(season_order[next_index]);
        
        print("季節從 " + SEASONS[previous_season].name + " 變為 " + SEASONS[current_season].name);
    }
}

// 獲取隨機下一個天氣
fn get_random_next_weather() {
    let season = SEASONS[current_season];
    
    // 80% 機率選擇常見天氣，20% 機率選擇稀有天氣
    let use_common = math::rand() / math::rand_max() < 0.8;
    let weather_pool = if use_common { season.common_weather } else { season.rare_weather };
    
    if weather_pool.len() == 0 {
        // 如果沒有稀有天氣，使用常見天氣
        weather_pool = season.common_weather;
    }
    
    // 隨機選擇
    let index = random(0, weather_pool.len() - 1);
    return weather_pool[index];
}

// 生成天氣預報
fn generate_weather_forecast() {
    weather_forecast = [];
    
    // 生成未來24小時的預報（每3小時一個點）
    let current_time = world.get_current_time();
    let simulated_weather = current_weather;
    let simulated_duration = weather_duration - (current_time - weather_start_time);
    
    for hour in range(0, 24, 3) {
        let forecast_time = current_time + hour * 3600;  // 轉換為秒
        
        // 簡單模擬天氣變化
        if simulated_duration <= 0 {
            // 需要切換到下一個天氣
            simulated_weather = get_random_next_weather();
            simulated_duration = random(WEATHER_TYPES[simulated_weather].duration_min, WEATHER_TYPES[simulated_weather].duration_max) * 60;
        }
        
        let forecast = #{
            hour: hour,
            weather: simulated_weather,
            temperature: WEATHER_TYPES[simulated_weather].temperature,
            chance: 0.8  // 預報準確率
        };
        
        weather_forecast.push(forecast);
        
        // 減少模擬時間
        simulated_duration -= 3 * 3600;  // 3小時
    }
    
    print("天氣預報已生成！");
}

// 獲取天氣預報
fn get_weather_forecast(hours_ahead) {
    if hours_ahead == () {
        hours_ahead = 24;
    }
    let forecast_text = "=== 天氣預報 ===\n";
    forecast_text += "當前: " + WEATHER_TYPES[current_weather].name + "，溫度: " + current_temperature + "°C\n\n";
    
    let max_entries = math::min(hours_ahead / 3, weather_forecast.len());
    
    for i in range(0, max_entries) {
        let forecast = weather_forecast[i];
        let weather_name = WEATHER_TYPES[forecast.weather].name;
        
        forecast_text += "+" + forecast.hour + "小時: " + weather_name + "，溫度: " + forecast.temperature + "°C\n";
    }
    
    return forecast_text;
}

// 更新區域天氣
fn update_regional_weather(delta_time) {
    // 這裡可以實現不同區域有不同的天氣
    // 簡化版本：所有區域使用相同天氣
}

// 更新天氣效果
fn update_weather_effects() {
    // 更新玩家效果（如潮濕、寒冷效果的持續時間）
    let online_players = world.get_online_players();
    
    for player in online_players {
        // 檢查是否需要應用新的效果
        let weather = WEATHER_TYPES[current_weather];
        
        if weather.player_effects.wet_effect && ! entity.has_status_effect(player, "wet") {
            entity.add_status_effect(player, "wet", 30);  // 30秒效果
        }
        
        if weather.player_effects.cold_effect && ! entity.has_status_effect(player, "cold") {
            entity.add_status_effect(player, "cold", 30);
        }
    }
}

// 廣播天氣變化
fn broadcast_weather_change(old_weather_type, new_weather_type) {
    let old_weather = WEATHER_TYPES[old_weather_type];
    let new_weather = WEATHER_TYPES[new_weather_type];
    
    let message = "天氣從 " + old_weather.name + " 變為 " + new_weather.name;
    message += "。溫度: " + new_weather.temperature + "°C";
    
    world.broadcast_message(message);
}

// 檢查天氣狀態
fn check_weather_status() {
    let status = "=== 天氣系統狀態 ===\n";
    status += "當前天氣: " + WEATHER_TYPES[current_weather].name + "\n";
    status += "天氣描述: " + WEATHER_TYPES[current_weather].description + "\n";
    status += "溫度: " + current_temperature + "°C\n";
    status += "濕度: " + (current_humidity * 100).to_int() + "%\n";
    status += "風速: " + current_wind_speed + " m/s\n";
    status += "風向: " + current_wind_direction + "°\n";
    status += "當前季節: " + SEASONS[current_season].name + "\n";
    status += "時間: " + time_of_day.to_int() + ":00\n";
    
    if is_transitioning {
        status += "狀態: 正在過渡到 " + WEATHER_TYPES[next_weather].name + "\n";
        status += "過渡進度: " + (weather_transition_progress * 100).to_int() + "%\n";
    } else {
        let elapsed = world.get_current_time() - weather_start_time;
        let remaining = weather_duration - elapsed;
        status += "狀態: 穩定\n";
        status += "已持續: " + (elapsed / 60).to_int() + " 分鐘\n";
        status += "預計剩餘: " + (remaining / 60).to_int() + " 分鐘\n";
    }
    
    print(status);
    return status;
}

// 控制天氣（管理員命令）
fn set_weather_command(weather_type) {
    if ! WEATHER_TYPES.has(weather_type) {
        return "錯誤：未知的天氣類型。可選: " + WEATHER_TYPES.keys().join(", ");
    }
    
    set_weather(weather_type, true);
    return "天氣已設置為: " + WEATHER_TYPES[weather_type].name;
}

fn set_season_command(season_type) {
    if ! SEASONS.has(season_type) {
        return "錯誤：未知的季節。可選: " + SEASONS.keys().join(", ");
    }
    
    set_season(season_type);
    return "季節已設置為: " + SEASONS[season_type].name;
}

// 輔助函數：線性插值
fn lerp(a, b, t) {
    return a + (b - a) * t;
}

// 輔助函數：生成隨機數
fn random(min, max) {
    let range = max - min + 1;
    return min + (math::rand() % range);
}

// 主函數 - 天氣系統初始化
fn init() {
    print("天氣系統腳本已加載！");
    print("支持天氣類型: " + WEATHER_TYPES.keys().join(", "));
    print("支持季節: " + SEASONS.keys().join(", "));
    
    // 初始化系統
    init_weather_system();
    
    // 註冊命令
    let weather_handler = |args| {
        if args.len() == 0 {
            return check_weather_status();
        }
        return set_weather_command(args[0]);
    };
    world.register_command("weather", weather_handler);
    
    let season_handler = |args| {
        if args.len() == 0 {
            return "當前季節: " + SEASONS[current_season].name;
        }
        return set_season_command(args[0]);
    };
    world.register_command("season", season_handler);
    
    let forecast_handler = |args| {
        let hours = 24;
        if args.len() > 0 {
            hours = args[0].to_int();
        }
        return get_weather_forecast(hours);
    };
    world.register_command("forecast", forecast_handler);
}

// 自動初始化
init();