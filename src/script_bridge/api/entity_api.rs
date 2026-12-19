use rhai::{Engine, exported_module};

use crate::core::script_host_bridge::{
    ScriptHostHandle, set_script_host as set_global_script_host,
};

#[derive(Clone, Default)]
pub struct EntityAPI {
    host_handle: Option<ScriptHostHandle>,
}

impl EntityAPI {
    pub fn new() -> Self {
        Self { host_handle: None }
    }

    pub fn with_script_host(mut self, host_handle: ScriptHostHandle) -> Self {
        self.host_handle = Some(host_handle);
        self
    }

    pub fn get_script_host(&self) -> Option<&ScriptHostHandle> {
        self.host_handle.as_ref()
    }

    pub fn register(&self, engine: &mut Engine) {
        let module = exported_module!(entity_module);
        engine.register_static_module("Entity", module.into());
    }

    /// 設定全域受控腳本宿主句柄（無鎖穿透，取代直接持有 WorldManager 寫鎖）
    pub fn set_script_host(host_handle: ScriptHostHandle) {
        set_global_script_host(host_handle);
    }
}

#[rhai::export_module]
mod entity_module {
    use crate::core::ecs::systems::skill::BuffStat;
    use crate::core::script_host_bridge::{
        ScriptHostCommand, WorldReadSnapshot, current_script_host,
    };
    use rhai::plugin::*;
    use rhai::{Array, Dynamic, FuncRegistration, Module, NativeCallContext};
    use std::any::TypeId;
    use std::mem;
    use tracing::{error, info, warn};

    fn with_snapshot<F, T>(operation: F) -> Dynamic
    where
        F: FnOnce(&WorldReadSnapshot) -> Result<T, String>,
        T: Into<Dynamic>,
    {
        let Some(host) = current_script_host() else {
            error!("EntityAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let snapshot = host.snapshot();
        match operation(&snapshot) {
            Ok(res) => res.into(),
            Err(err) => {
                warn!("EntityAPI 快照查詢失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    fn send_command(cmd: ScriptHostCommand) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("EntityAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        match host.try_send(cmd) {
            Ok(()) => true.into(),
            Err(err) => {
                error!("EntityAPI 命令送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    pub fn get_entity_position(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            let (x, y, z) = entity
                .position
                .ok_or_else(|| format!("實體 {} 沒有 Transform 組件", entity_id))?;
            let mut array = Array::new();
            array.push(Dynamic::from(x as i64));
            array.push(Dynamic::from(y as i64));
            array.push(Dynamic::from(z as i64));
            Ok(array)
        })
    }

    pub fn get_entity_position_f64(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            let (x, y, z) = entity
                .position_f64
                .ok_or_else(|| format!("實體 {} 沒有原始座標", entity_id))?;
            let mut array = Array::new();
            array.push(Dynamic::from(x));
            array.push(Dynamic::from(y));
            array.push(Dynamic::from(z));
            Ok(array)
        })
    }

    pub fn set_entity_position(entity_id: i64, x: i64, y: i64, z: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetEntityPosition {
            entity_id: entity_id as u64,
            x: x as i32,
            y: y as i32,
            z: z as i32,
        })
    }

    pub fn get_entity_health(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.health.map(|(cur, _)| cur as i64).unwrap_or(100))
        })
    }

    pub fn set_entity_health(entity_id: i64, health: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetEntityHealth {
            entity_id: entity_id as u64,
            health: health as i32,
        })
    }

    pub fn get_entity_max_health(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.health.map(|(_, max)| max as i64).unwrap_or(100))
        })
    }

    /// 回傳玩家聖騎士什一稅點數（只讀快照）。
    pub fn get_tithing_points(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.tithing_points as i64)
        })
    }

    /// 消耗玩家什一稅點數。點數不足時回傳 `false`，且不會下溢。
    pub fn consume_tithing_points(entity_id: i64, amount: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        let amount = amount.max(0) as u32;
        if amount == 0 {
            return true.into();
        }
        let Some(host) = current_script_host() else {
            return false.into();
        };
        let snap = host.snapshot();
        let Some(entity) = snap.get_entity(entity_id as u64) else {
            return false.into();
        };
        if u64::from(entity.tithing_points) < u64::from(amount) {
            return false.into();
        }
        send_command(ScriptHostCommand::ConsumeTithingPoints {
            entity_id: entity_id as u64,
            amount,
        })
    }

    /// 增加玩家什一稅點數（飽和於上限 `100_000`）。
    pub fn add_tithing_points(entity_id: i64, amount: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::AddTithingPoints {
            entity_id: entity_id as u64,
            amount: amount.max(0) as u32,
        })
    }

    /// 設定玩家什一稅點數（飽和於上限 `100_000`）。
    pub fn set_tithing_points(entity_id: i64, points: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetTithingPoints {
            entity_id: entity_id as u64,
            points: points.max(0) as u32,
        })
    }

    /// 回傳玩家 Karma 值。
    pub fn get_karma(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.karma as i64)
        })
    }

    /// 設定玩家 Karma 值（飽和於安全邊界）。
    pub fn set_karma(entity_id: i64, value: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetKarma {
            entity_id: entity_id as u64,
            value: value as i32,
        })
    }

    /// 回傳玩家 Fame 值。
    pub fn get_fame(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.fame as i64)
        })
    }

    /// 設定玩家 Fame 值（飽和於安全邊界）。
    pub fn set_fame(entity_id: i64, value: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetFame {
            entity_id: entity_id as u64,
            value: value as i32,
        })
    }

    pub fn damage_entity(entity_id: i64, amount: i64, damage_type: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::DamageEntity {
            entity_id: entity_id as u64,
            amount: amount as i32,
            damage_type: damage_type.to_string(),
            attacker_id: 0,
        })
    }

    pub fn heal_entity(entity_id: i64, amount: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::HealEntity {
            entity_id: entity_id as u64,
            amount: amount as i32,
        })
    }

    pub fn get_entity_name(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.name.clone())
        })
    }

    pub fn set_entity_name(entity_id: i64, name: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetEntityName {
            entity_id: entity_id as u64,
            name: name.to_string(),
        })
    }

    /// 套用變身／外觀覆寫。`hue` 傳入負值表示沿用原始染色（避免 Rhai 無法建構 `Option`）。
    pub fn set_entity_body_mod(entity_id: i64, body_id: i64, hue: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        let body_id = body_id.clamp(0, u16::MAX as i64) as u16;
        let hue = if (0..=u16::MAX as i64).contains(&hue) {
            Some(hue as u16)
        } else {
            None
        };
        send_command(ScriptHostCommand::SetBodyMod {
            entity_id: entity_id as u64,
            body_id,
            hue,
        })
    }

    pub fn clear_entity_body_mod(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::ClearBodyMod {
            entity_id: entity_id as u64,
        })
    }

    pub fn is_entity_alive(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            Ok(snap
                .get_entity(entity_id as u64)
                .map(|e| e.is_alive)
                .unwrap_or(false))
        })
    }

    pub fn get_entity_level(_entity_id: i64) -> Dynamic {
        1.into()
    }

    /// Rhai 腳本可用的 Buff／Debuff 模板（對應 ClassicUO 標準狀態圖示）
    struct BuffTemplate {
        icon: u16,
        stat: BuffStat,
        amount: i16,
        cliloc: u32,
    }

    /// 依腳本名稱解析 Buff 模板；未知名稱回傳 `None` 由呼叫端記錄警告
    fn resolve_buff_template(name: &str) -> Option<BuffTemplate> {
        match name.trim().to_ascii_lowercase().as_str() {
            // 三圍增益
            "strength" => Some(BuffTemplate {
                icon: 0x0461,
                stat: BuffStat::Strength,
                amount: 10,
                cliloc: 1075845,
            }),
            "agility" => Some(BuffTemplate {
                icon: 0x045F,
                stat: BuffStat::Dexterity,
                amount: 10,
                cliloc: 1075841,
            }),
            "cunning" => Some(BuffTemplate {
                icon: 0x0460,
                stat: BuffStat::Intelligence,
                amount: 10,
                cliloc: 1075842,
            }),
            "bless" => Some(BuffTemplate {
                icon: 0x0468,
                stat: BuffStat::Strength,
                amount: 5,
                cliloc: 1075844,
            }),
            // 三圍減益
            "weaken" => Some(BuffTemplate {
                icon: 0x0466,
                stat: BuffStat::Strength,
                amount: -10,
                cliloc: 1075846,
            }),
            "clumsy" => Some(BuffTemplate {
                icon: 0x0464,
                stat: BuffStat::Dexterity,
                amount: -10,
                cliloc: 1075848,
            }),
            "feeblemind" => Some(BuffTemplate {
                icon: 0x0465,
                stat: BuffStat::Intelligence,
                amount: -10,
                cliloc: 1075847,
            }),
            "curse" => Some(BuffTemplate {
                icon: 0x0467,
                stat: BuffStat::Strength,
                amount: -5,
                cliloc: 1075835,
            }),
            // 防護類
            "reactivearmor" | "reactive_armor" => Some(BuffTemplate {
                icon: 0x045D,
                stat: BuffStat::PhysicalResistance,
                amount: 10,
                cliloc: 1075812,
            }),
            "protection" => Some(BuffTemplate {
                icon: 0x046B,
                stat: BuffStat::PhysicalResistance,
                amount: 15,
                cliloc: 1075814,
            }),
            "magicreflection" | "magic_reflection" => Some(BuffTemplate {
                icon: 0x046A,
                stat: BuffStat::DamageReflection,
                amount: 20,
                cliloc: 1075815,
            }),
            // 死靈法術：變身與輔助（[W-31]）
            "horrific_beast" => Some(BuffTemplate {
                icon: 0x046E,
                stat: BuffStat::PhysicalResistance,
                amount: 5,
                cliloc: 1075900,
            }),
            "lich_form" => Some(BuffTemplate {
                icon: 0x0470,
                stat: BuffStat::PhysicalResistance,
                amount: 10,
                cliloc: 1075901,
            }),
            "wraith_form" => Some(BuffTemplate {
                icon: 0x0471,
                stat: BuffStat::ColdResistance,
                amount: 10,
                cliloc: 1075902,
            }),
            "vampiric_embrace" => Some(BuffTemplate {
                icon: 0x0472,
                stat: BuffStat::Mana,
                amount: 5,
                cliloc: 1075903,
            }),
            "mind_rot" => Some(BuffTemplate {
                icon: 0x0473,
                stat: BuffStat::Intelligence,
                amount: -10,
                cliloc: 1075904,
            }),
            "corpse_skin" => Some(BuffTemplate {
                icon: 0x0474,
                stat: BuffStat::PhysicalResistance,
                amount: -10,
                cliloc: 1075905,
            }),
            "curse_weapon" => Some(BuffTemplate {
                icon: 0x0475,
                stat: BuffStat::DamageReflection,
                amount: 0,
                cliloc: 1075906,
            }),
            "evil_omen" => Some(BuffTemplate {
                icon: 0x0476,
                stat: BuffStat::PhysicalResistance,
                amount: -5,
                cliloc: 1075907,
            }),
            // Bushido（武士道）架勢標記：圖示避開既有區間，amount 皆為標記性質，
            // 實際數值由腳本透過 apply_stat_buff 自行指定。
            "honorable_execution" => Some(BuffTemplate {
                icon: 0x04A0,
                stat: BuffStat::SwingSpeedIncrease,
                amount: 0,
                cliloc: 0,
            }),
            "confidence" => Some(BuffTemplate {
                icon: 0x04A4,
                stat: BuffStat::HitPoints,
                amount: 0,
                cliloc: 0,
            }),
            "evasion" => Some(BuffTemplate {
                icon: 0x04A5,
                stat: BuffStat::Defense,
                amount: 0,
                cliloc: 0,
            }),
            "counter_attack" => Some(BuffTemplate {
                icon: 0x04A6,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "lightning_strike" => Some(BuffTemplate {
                icon: 0x04A7,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "momentum_strike" => Some(BuffTemplate {
                icon: 0x04A8,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            // Ninjitsu（忍術）狀態標記：動物變身、跑速加成與鏡像替身。
            "animal_form" => Some(BuffTemplate {
                icon: 0x04B0,
                stat: BuffStat::HitPoints,
                amount: 0,
                cliloc: 1075908,
            }),
            "animal_form_speed" => Some(BuffTemplate {
                icon: 0x04B1,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 1075909,
            }),
            "mirror_image" => Some(BuffTemplate {
                icon: 0x04B2,
                stat: BuffStat::DamageReflection,
                amount: 0,
                cliloc: 1075910,
            }),
            // Ninjitsu（忍術）潛行／隱藏狀態標記：Backstab 與 Death Strike 的前置與加成條件。
            "stealth" => Some(BuffTemplate {
                icon: 0x0500,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 0,
            }),
            // 武器戰技（[W-42]）：狀態標記，amount 為標記性質，實際數值由腳本層自行指定。
            "armor_ignore" => Some(BuffTemplate {
                icon: 0x04C0,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "bleed_attack" => Some(BuffTemplate {
                icon: 0x04C1,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "concussion_blow" => Some(BuffTemplate {
                icon: 0x04C2,
                stat: BuffStat::PhysicalResistance,
                amount: 0,
                cliloc: 0,
            }),
            "double_strike" => Some(BuffTemplate {
                icon: 0x04C3,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "mortal_strike" => Some(BuffTemplate {
                icon: 0x04C4,
                stat: BuffStat::HitPoints,
                amount: 0,
                cliloc: 0,
            }),
            "whirlwind_attack" => Some(BuffTemplate {
                icon: 0x04C5,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "moving_shot" => Some(BuffTemplate {
                icon: 0x04C6,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 0,
            }),
            "armor_pierce" => Some(BuffTemplate {
                icon: 0x04C7,
                stat: BuffStat::PhysicalResistance,
                amount: 0,
                cliloc: 0,
            }),
            // 武器戰技控場與擴充（[W-43]）：狀態標記（0x04C8..=0x04D6）
            "disarm" => Some(BuffTemplate {
                icon: 0x04C8,
                stat: BuffStat::Defense,
                amount: 0,
                cliloc: 0,
            }),
            "dismount" => Some(BuffTemplate {
                icon: 0x04C9,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 0,
            }),
            "paralyzing_blow" => Some(BuffTemplate {
                icon: 0x04CA,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 0,
            }),
            "infectious_strike" => Some(BuffTemplate {
                icon: 0x04CB,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "shadow_strike" => Some(BuffTemplate {
                icon: 0x04CC,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 0,
            }),
            "nerve_strike" => Some(BuffTemplate {
                icon: 0x04CD,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 0,
            }),
            "talon_strike" => Some(BuffTemplate {
                icon: 0x04CE,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "feint" => Some(BuffTemplate {
                icon: 0x04CF,
                stat: BuffStat::Damage,
                amount: 0,
                cliloc: 0,
            }),
            "defense_mastery" => Some(BuffTemplate {
                icon: 0x04D0,
                stat: BuffStat::PhysicalResistance,
                amount: 0,
                cliloc: 0,
            }),
            "force_arrow" => Some(BuffTemplate {
                icon: 0x04D1,
                stat: BuffStat::Defense,
                amount: 0,
                cliloc: 0,
            }),
            "psychic_attack" => Some(BuffTemplate {
                icon: 0x04D2,
                stat: BuffStat::Mana,
                amount: 0,
                cliloc: 0,
            }),
            "block" => Some(BuffTemplate {
                icon: 0x04D3,
                stat: BuffStat::Defense,
                amount: 0,
                cliloc: 0,
            }),
            "dual_wield" => Some(BuffTemplate {
                icon: 0x04D4,
                stat: BuffStat::SwingSpeedIncrease,
                amount: 0,
                cliloc: 0,
            }),
            "serpent_arrow" => Some(BuffTemplate {
                icon: 0x04D5,
                stat: BuffStat::PoisonResistance,
                amount: 0,
                cliloc: 0,
            }),
            "mounted" => Some(BuffTemplate {
                icon: 0x04D6,
                stat: BuffStat::Speed,
                amount: 0,
                cliloc: 0,
            }),
            _ => None,
        }
    }

    /// 將屬性名稱映射到 `BuffStat`；不區分大小寫、接受蛇形命名。
    fn parse_buff_stat(name: &str) -> Option<BuffStat> {
        match name
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "strength" => Some(BuffStat::Strength),
            "dexterity" => Some(BuffStat::Dexterity),
            "intelligence" => Some(BuffStat::Intelligence),
            "hit_points" | "hp" => Some(BuffStat::HitPoints),
            "mana" => Some(BuffStat::Mana),
            "stamina" => Some(BuffStat::Stamina),
            "physical_resistance" | "physicalresistance" => Some(BuffStat::PhysicalResistance),
            "magical_resistance" | "magicalresistance" => Some(BuffStat::MagicalResistance),
            "fire_resistance" | "fireresistance" => Some(BuffStat::FireResistance),
            "cold_resistance" | "coldresistance" => Some(BuffStat::ColdResistance),
            "poison_resistance" | "poisonresistance" => Some(BuffStat::PoisonResistance),
            "energy_resistance" | "energyresistance" => Some(BuffStat::EnergyResistance),
            "damage" => Some(BuffStat::Damage),
            "damage_reflection" | "damagereflection" => Some(BuffStat::DamageReflection),
            "swing_speed_increase" | "swingspeedincrease" | "ssi" => {
                Some(BuffStat::SwingSpeedIncrease)
            }
            "faster_casting" | "fastercasting" => Some(BuffStat::FasterCasting),
            "faster_cast_recovery" | "fastercastrecovery" => Some(BuffStat::FasterCastRecovery),
            "defense" => Some(BuffStat::Defense),
            "speed" => Some(BuffStat::Speed),
            "stealth" => Some(BuffStat::Speed),
            // 武器戰技（[W-42]）：狀態標記屬性。
            "armor_ignore" => Some(BuffStat::Damage),
            "bleed_attack" => Some(BuffStat::Damage),
            "concussion_blow" => Some(BuffStat::PhysicalResistance),
            "double_strike" => Some(BuffStat::Damage),
            "mortal_strike" => Some(BuffStat::HitPoints),
            "whirlwind_attack" => Some(BuffStat::Damage),
            "moving_shot" => Some(BuffStat::Speed),
            "armor_pierce" => Some(BuffStat::PhysicalResistance),
            // 武器戰技控場與擴充（[W-43]）
            "disarm" => Some(BuffStat::Defense),
            "dismount" => Some(BuffStat::Speed),
            "paralyzing_blow" => Some(BuffStat::Speed),
            "infectious_strike" => Some(BuffStat::Damage),
            "shadow_strike" => Some(BuffStat::Speed),
            "nerve_strike" => Some(BuffStat::Speed),
            "talon_strike" => Some(BuffStat::Damage),
            "feint" => Some(BuffStat::Damage),
            "defense_mastery" => Some(BuffStat::PhysicalResistance),
            "force_arrow" => Some(BuffStat::Defense),
            "psychic_attack" => Some(BuffStat::Mana),
            "block" => Some(BuffStat::Defense),
            "dual_wield" => Some(BuffStat::SwingSpeedIncrease),
            "serpent_arrow" => Some(BuffStat::PoisonResistance),
            "mounted" => Some(BuffStat::Speed),
            _ => None,
        }
    }

    pub fn add_buff(entity_id: i64, buff_id: &str, duration: i64) -> Dynamic {
        if entity_id < 0 || duration <= 0 {
            return false.into();
        }
        let Some(template) = resolve_buff_template(buff_id) else {
            warn!("EntityAPI add_buff: 未知的 Buff 名稱 '{}'", buff_id);
            return false.into();
        };
        send_command(ScriptHostCommand::ApplyBuff {
            entity_id: entity_id as u64,
            buff_id: template.icon,
            stat: template.stat,
            amount: template.amount,
            duration_seconds: duration as u64,
            cliloc: template.cliloc,
        })
    }

    pub fn remove_buff(entity_id: i64, buff_id: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        let Some(template) = resolve_buff_template(buff_id) else {
            warn!("EntityAPI remove_buff: 未知的 Buff 名稱 '{}'", buff_id);
            return false.into();
        };
        send_command(ScriptHostCommand::RemoveBuff {
            entity_id: entity_id as u64,
            buff_id: template.icon,
        })
    }

    pub fn has_buff(entity_id: i64, buff_id: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        let Some(template) = resolve_buff_template(buff_id) else {
            warn!("EntityAPI has_buff: 未知的 Buff 名稱 '{}'", buff_id);
            return false.into();
        };
        with_snapshot(|snap| {
            Ok(snap
                .get_entity(entity_id as u64)
                .map(|e| e.active_buffs.contains(&template.icon))
                .unwrap_or(false))
        })
    }

    /// 查詢實體主手裝備物品 ID；無裝備或無效實體回傳 `-1`。
    pub fn get_equipped_weapon(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return (-1_i64).into();
        }
        with_snapshot(|snap| {
            Ok(snap
                .get_entity(entity_id as u64)
                .and_then(|e| e.main_hand_item)
                .map(|id| id as i64)
                .unwrap_or(-1_i64))
        })
    }

    /// 檢查實體是否處於 Disarm 禁裝狀態（0x04C8）。
    pub fn is_disarmed(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            Ok(snap
                .get_entity(entity_id as u64)
                .map(|e| e.active_buffs.contains(&0x04C8))
                .unwrap_or(false))
        })
    }

    /// 檢查實體是否處於麻痺狀態（0x04CA 或 paralyzed 標籤）。
    pub fn is_paralyzed(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            Ok(snap
                .get_entity(entity_id as u64)
                .map(|e| e.active_buffs.contains(&0x04CA) || e.tag.as_deref() == Some("paralyzed"))
                .unwrap_or(false))
        })
    }

    /// 檢查實體是否處於騎乘狀態（0x04D6 或 mounted 標籤）。
    pub fn is_mounted(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            Ok(snap
                .get_entity(entity_id as u64)
                .map(|e| e.active_buffs.contains(&0x04D6) || e.tag.as_deref() == Some("mounted"))
                .unwrap_or(false))
        })
    }

    /// 施加帶圖示的屬性 Buff（圖示/差量由腳本傳入，可支援 Karma 縮放數值）。
    pub fn apply_stat_buff(
        entity_id: i64,
        stat_name: &str,
        amount: i64,
        duration_seconds: i64,
        icon: i64,
        cliloc: i64,
    ) -> Dynamic {
        if entity_id < 0 || duration_seconds <= 0 {
            return false.into();
        }
        let Some(stat) = parse_buff_stat(stat_name) else {
            warn!("EntityAPI apply_stat_buff: 未知的屬性名稱 '{}'", stat_name);
            return false.into();
        };
        if icon < 0 || icon > u16::MAX as i64 || cliloc < 0 || cliloc > u32::MAX as i64 {
            warn!(
                "EntityAPI apply_stat_buff: 圖示/CLILOC 範圍超限 (icon={}, cliloc={})",
                icon, cliloc
            );
            return false.into();
        }
        send_command(ScriptHostCommand::ApplyBuff {
            entity_id: entity_id as u64,
            buff_id: icon as u16,
            stat,
            amount: amount as i16,
            duration_seconds: duration_seconds as u64,
            cliloc: cliloc as u32,
        })
    }

    /// 查詢實體五項抗性，順序為 [物理、火、冷、毒、能量]。
    pub fn get_entity_resistances(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let values: Vec<i64> = snap
                .get_entity(entity_id as u64)
                .and_then(|e| e.resistances)
                .map(|r| r.iter().map(|&v| v as i64).collect())
                .unwrap_or_default();
            Ok(values)
        })
    }

    pub fn get_entity_inventory(_entity_id: i64) -> Array {
        Array::new()
    }

    pub fn get_entity_transform(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            let (x, y, z) = entity
                .position
                .ok_or_else(|| format!("實體 {} 沒有 Transform 組件", entity_id))?;
            let mut array = Array::new();
            array.push(Dynamic::from(x as i64));
            array.push(Dynamic::from(y as i64));
            array.push(Dynamic::from(z as i64));
            array.push(Dynamic::from(entity.map_id as i64));
            array.push(Dynamic::from(entity.facing as i64));
            Ok(array)
        })
    }

    pub fn set_entity_transform(
        entity_id: i64,
        x: i64,
        y: i64,
        z: i64,
        map_id: i64,
        facing: i64,
    ) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetEntityTransform {
            entity_id: entity_id as u64,
            x: x as i32,
            y: y as i32,
            z: z as i32,
            map_id: map_id.clamp(0, u8::MAX as i64) as u8,
            facing: facing.clamp(0, u8::MAX as i64) as u8,
        })
    }

    pub fn move_entity(entity_id: i64, dx: i64, dy: i64, dz: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::MoveEntity {
            entity_id: entity_id as u64,
            dx: dx as i32,
            dy: dy as i32,
            dz: dz as i32,
        })
    }

    pub fn teleport_entity(entity_id: i64, x: i64, y: i64, z: i64, map_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::TeleportEntity {
            entity_id: entity_id as u64,
            x: x as i32,
            y: y as i32,
            z: z as i32,
            map_id: Some(map_id.clamp(0, u8::MAX as i64) as u8),
        })
    }

    pub fn get_entity_facing(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.facing as i64)
        })
    }

    pub fn set_entity_facing(entity_id: i64, facing: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        let Some(host) = current_script_host() else {
            return Dynamic::UNIT;
        };
        let snap = host.snapshot();
        let Some(entity) = snap.get_entity(entity_id as u64) else {
            return false.into();
        };
        let (x, y, z) = entity.position.unwrap_or((0, 0, 0));
        send_command(ScriptHostCommand::SetEntityTransform {
            entity_id: entity_id as u64,
            x,
            y,
            z,
            map_id: entity.map_id,
            facing: facing.clamp(0, u8::MAX as i64) as u8,
        })
    }

    pub fn get_entity_speed(_entity_id: i64) -> Dynamic {
        1.0.into()
    }

    pub fn set_entity_speed(entity_id: i64, speed: f64) -> Dynamic {
        info!("🏃 設置實體 {} 移動速度為 {}", entity_id, speed);
        true.into()
    }

    pub fn get_entity_acceleration(_entity_id: i64) -> Dynamic {
        0.1.into()
    }

    pub fn set_entity_acceleration(entity_id: i64, acceleration: f64) -> Dynamic {
        info!("🚀 設置實體 {} 加速度為 {}", entity_id, acceleration);
        true.into()
    }

    pub fn get_entity_path(_entity_id: i64) -> Array {
        Array::new()
    }

    pub fn set_entity_path(entity_id: i64, path_points: Array) -> Dynamic {
        info!(
            "🗺️ 設置實體 {} 路徑點: {} 個點",
            entity_id,
            path_points.len()
        );
        true.into()
    }

    pub fn clear_entity_path(entity_id: i64) -> Dynamic {
        info!("🗺️ 清除實體 {} 路徑", entity_id);
        true.into()
    }

    pub fn is_player(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.is_player)
        })
    }

    pub fn get_player_account(entity_id: i64) -> Dynamic {
        format!("player_{}", entity_id).into()
    }

    pub fn get_player_skills(entity_id: i64) -> Array {
        let Some(host) = current_script_host() else {
            return Array::new();
        };
        if entity_id < 0 {
            return Array::new();
        }
        let snap = host.snapshot();
        match snap.get_entity(entity_id as u64) {
            Some(e) => e
                .skills
                .iter()
                .map(|(name, _)| Dynamic::from(name.clone()))
                .collect(),
            None => Array::new(),
        }
    }

    pub fn get_player_skill_level(entity_id: i64, skill_name: &str) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let Some(entity) = snap.get_entity(entity_id as u64) else {
                return Err(format!("實體 {} 不存在", entity_id));
            };
            Ok(entity
                .skills
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(skill_name))
                .map(|(_, lvl)| *lvl as i64)
                .unwrap_or(0))
        })
    }

    pub fn set_player_skill_level(entity_id: i64, skill_name: &str, level: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetSkillLevel {
            entity_id: entity_id as u64,
            skill_name: skill_name.to_string(),
            level: level as i32,
        })
    }

    /// 查詢實體是否處於隱身狀態。
    pub fn is_hidden(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.is_hidden)
        })
    }

    /// 查詢實體剩餘潛行步數。
    pub fn get_stealth_steps(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return 0_i64.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.stealth_steps as i64)
        })
    }

    /// 查詢實體已裝備防具總重量。
    pub fn get_armor_weight(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return 0_i64.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.armor_weight)
        })
    }

    /// 設定實體隱身與潛行允許步數。
    pub fn set_hidden(entity_id: i64, hidden: bool, stealth_steps: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetHidden {
            entity_id: entity_id as u64,
            hidden,
            stealth_steps: stealth_steps.clamp(0, u8::MAX as i64) as u8,
        })
    }

    /// 查詢實體是否處於戰鬥中。
    pub fn is_in_combat(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.in_combat.unwrap_or(false))
        })
    }

    /// 查詢實體對應的 UO 網路序列號（無則回傳 0）。
    pub fn get_serial(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return 0_i64.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.serial.unwrap_or(0) as i64)
        })
    }

    pub fn get_player_backpack(_entity_id: i64) -> Array {
        Array::new()
    }

    pub fn get_player_bank(_entity_id: i64) -> Array {
        Array::new()
    }

    pub fn get_player_gold(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            if !entity.is_player {
                return Err(format!("實體 {} 不是玩家", entity_id));
            }
            Ok(0_i64)
        })
    }

    pub fn add_player_gold(entity_id: i64, amount: i64) -> Dynamic {
        info!("💰 給玩家 {} 添加 {} 金幣", entity_id, amount);
        true.into()
    }

    pub fn remove_player_gold(entity_id: i64, amount: i64) -> Dynamic {
        info!("💰 從玩家 {} 移除 {} 金幣", entity_id, amount);
        true.into()
    }

    pub fn get_entity_stats(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            let vals = entity.stats.unwrap_or([100, 50, 80, 100, 50, 80]);
            Ok(vals
                .into_iter()
                .map(|v| Dynamic::from(v as i64))
                .collect::<Array>())
        })
    }

    pub fn set_entity_stats(
        entity_id: i64,
        strength: i64,
        dexterity: i64,
        intelligence: i64,
    ) -> Dynamic {
        info!(
            "📊 設置實體 {} 屬性: STR={} DEX={} INT={}",
            entity_id, strength, dexterity, intelligence
        );
        true.into()
    }

    pub fn get_entity_status(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let alive = snap
                .get_entity(entity_id as u64)
                .map(|e| e.is_alive)
                .unwrap_or(false);
            Ok(if alive { "alive" } else { "dead" }.to_string())
        })
    }

    pub fn set_entity_status(entity_id: i64, status: &str) -> Dynamic {
        info!("📋 設置實體 {} 狀態為 {}", entity_id, status);
        true.into()
    }

    pub fn add_entity_tag(entity_id: i64, tag: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::AddEntityTag {
            entity_id: entity_id as u64,
            tag: tag.to_string(),
        })
    }

    pub fn remove_entity_tag(entity_id: i64, tag: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::RemoveEntityTag {
            entity_id: entity_id as u64,
            tag: tag.to_string(),
        })
    }

    pub fn has_entity_tag(entity_id: i64, tag: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在", entity_id))?;
            Ok(entity.tag.as_deref() == Some(tag))
        })
    }

    pub fn get_entity_tags(entity_id: i64) -> Array {
        let Some(host) = current_script_host() else {
            return Array::new();
        };
        if entity_id < 0 {
            return Array::new();
        }
        let snap = host.snapshot();
        let mut tags = Array::new();
        if let Some(entity) = snap.get_entity(entity_id as u64)
            && let Some(tag) = &entity.tag
        {
            tags.push(Dynamic::from(tag.clone()));
        }
        tags
    }

    pub fn sync_entity_to_client(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SaveEntity {
            entity_id: entity_id as u64,
        })
    }

    pub fn sync_entity_property(entity_id: i64, property: &str) -> Dynamic {
        info!("📡 同步實體 {} 屬性 {} 到客戶端", entity_id, property);
        true.into()
    }

    pub fn get_entity_owner(entity_id: i64) -> Dynamic {
        if entity_id <= 0 {
            return 0i64.into();
        }
        with_snapshot(|snap| {
            Ok(snap
                .get_entity(entity_id as u64)
                .and_then(|e| e.owner_serial)
                .map(|s| s as i64)
                .unwrap_or(0))
        })
    }

    pub fn set_entity_owner(entity_id: i64, owner_id: i64) -> Dynamic {
        tame_entity(entity_id, owner_id, 1)
    }

    /// 馴服既有野生生物，附加 `SummonComponent.is_tamed = true` 並佔用／轉移主人跟隨者槽位
    pub fn tame_entity(entity_id: i64, owner_id: i64, control_slots: i64) -> Dynamic {
        if entity_id <= 0 || owner_id <= 0 {
            return false.into();
        }
        let slots = control_slots.clamp(1, u8::MAX as i64) as u8;
        send_command(ScriptHostCommand::TameEntity {
            entity_id: entity_id as u64,
            owner_id: owner_id as u64,
            control_slots: slots,
        })
    }

    pub fn get_entity_followers(_entity_id: i64) -> Array {
        Array::new()
    }

    pub fn add_entity_follower(entity_id: i64, follower_id: i64) -> Dynamic {
        info!("👥 添加跟隨者 {} 到實體 {}", follower_id, entity_id);
        true.into()
    }

    pub fn remove_entity_follower(entity_id: i64, follower_id: i64) -> Dynamic {
        info!("👥 從實體 {} 移除跟隨者 {}", entity_id, follower_id);
        true.into()
    }

    pub fn control_entity(entity_id: i64, controller_id: i64) -> Dynamic {
        info!("🎮 設置實體 {} 控制器為 {}", entity_id, controller_id);
        true.into()
    }

    pub fn release_entity_control(entity_id: i64) -> Dynamic {
        info!("🎮 釋放實體 {} 的控制", entity_id);
        true.into()
    }

    pub fn get_entity_controller(_entity_id: i64) -> Dynamic {
        0.into()
    }

    pub fn trigger_entity_event(entity_id: i64, event_type: &str, data: &str) -> Dynamic {
        info!("🎭 觸發實體 {} 事件: {} - {}", entity_id, event_type, data);
        true.into()
    }

    pub fn subscribe_entity_event(entity_id: i64, event_type: &str, callback: &str) -> Dynamic {
        info!(
            "🎭 訂閱實體 {} 事件: {} -> {}",
            entity_id, event_type, callback
        );
        true.into()
    }

    pub fn unsubscribe_entity_event(entity_id: i64, event_type: &str) -> Dynamic {
        info!("🎭 取消訂閱實體 {} 事件: {}", entity_id, event_type);
        true.into()
    }

    pub fn save_entity(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SaveEntity {
            entity_id: entity_id as u64,
        })
    }

    pub fn load_entity(entity_id: i64) -> Dynamic {
        info!("📂 載入實體 {}", entity_id);
        true.into()
    }

    pub fn delete_entity(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::DespawnEntity {
            entity_id: entity_id as u64,
        })
    }

    pub fn find_entities_by_tag(tag: &str) -> Array {
        let Some(host) = current_script_host() else {
            return Array::new();
        };
        let snap = host.snapshot();
        snap.find_entities_by_tag(tag)
            .into_iter()
            .map(|id| Dynamic::from(id as i64))
            .collect()
    }

    pub fn find_entities_by_type(_entity_type: &str) -> Array {
        Array::new()
    }

    pub fn find_entities_by_property(_property: &str, _value: &str) -> Array {
        Array::new()
    }

    pub fn find_entities_near_position(x: i64, y: i64, radius: i64) -> Array {
        let Some(host) = current_script_host() else {
            return Array::new();
        };
        let snap = host.snapshot();
        snap.find_entities_in_range(x as i32, y as i32, radius as i32)
            .into_iter()
            .map(|id| Dynamic::from(id as i64))
            .collect()
    }
}
