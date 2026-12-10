//! GM 目標檢視與即時改屬性（`[props`／`[set`）。
//!
//! 兩者共用 `0x6C` 物件準星與既有稽核流程；所有修改皆同步客戶端狀態封包
//! （`0x11`／`0xA1`／`0xA2`／`0xA3`）並以非阻塞方式落盤。

use std::cmp::Ordering;

use bevy_ecs::prelude::*;

use crate::core::ai_model_runtime::AiModelRuntime;
use crate::core::ecs::components::{AccessLevel, Item, Mobile, Player, Transform};
use crate::core::ecs::systems::ai_model::ModelKind;
use crate::core::ecs::systems::ai_tiered::{AiTierMode, TieredAiComponent};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::gm::{
    record_gm_audit, request_object_target, send_gm_system_message,
};
use crate::core::ecs::systems::gm_world_ops::{self, persist_entity_async};
use crate::core::ecs::systems::npc::FunctionalNpc;
use crate::core::ecs::systems::skill::SkillSet;
use crate::core::item_network::{
    ItemLocation, broadcast_in_aoi, refresh_ground_item_in_aoi, send_packet,
    send_player_backpack_to, send_player_bank_box_to,
};
use crate::core::network_bridge::{
    SessionId, SessionLink, build_status_bar_packet, send_player_status_bar_refresh,
    send_raw_packet_to_session,
};
use crate::network::codec::UoPacket;

/// `[set` 可修改的欄位（GM 指令與 Web 屬性面板共用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetAttribute {
    Strength,
    Dexterity,
    Intelligence,
    HitPoints,
    MaxHitPoints,
    Mana,
    MaxMana,
    Stamina,
    MaxStamina,
    AiMode,
    /// 啟用／停用 LLM（`AI-06b`）
    LlmToggle,
    /// 啟用／停用 LightGBM（`AI-06b`）
    LightGbmToggle,
    Amount,
    Hue,
}

impl SetAttribute {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "str" | "strength" => Some(Self::Strength),
            "dex" | "dexterity" => Some(Self::Dexterity),
            "int" | "intelligence" => Some(Self::Intelligence),
            "hp" | "hitpoints" | "hit_points" => Some(Self::HitPoints),
            "maxhp" | "max_hp" => Some(Self::MaxHitPoints),
            "mana" | "mp" => Some(Self::Mana),
            "maxmana" | "max_mana" => Some(Self::MaxMana),
            "stam" | "stamina" => Some(Self::Stamina),
            "maxstam" | "max_stamina" => Some(Self::MaxStamina),
            "ai" | "ai_mode" | "aimode" => Some(Self::AiMode),
            "llm" => Some(Self::LlmToggle),
            "lightgbm" | "light_gbm" | "lgbm" => Some(Self::LightGbmToggle),
            "amount" | "amt" => Some(Self::Amount),
            "hue" | "color" => Some(Self::Hue),
            _ => None,
        }
    }

    /// 雙模型開關屬性對應的模型種類。
    fn model_toggle(self) -> Option<ModelKind> {
        match self {
            Self::LlmToggle => Some(ModelKind::Llm),
            Self::LightGbmToggle => Some(ModelKind::LightGbm),
            _ => None,
        }
    }

    const fn label_zh(self) -> &'static str {
        match self {
            Self::Strength => "力量",
            Self::Dexterity => "敏捷",
            Self::Intelligence => "智力",
            Self::HitPoints => "生命值",
            Self::MaxHitPoints => "生命上限",
            Self::Mana => "法力值",
            Self::MaxMana => "法力上限",
            Self::Stamina => "耐力值",
            Self::MaxStamina => "耐力上限",
            Self::AiMode => "AI 模式",
            Self::LlmToggle => "LLM 開關",
            Self::LightGbmToggle => "LightGBM 開關",
            Self::Amount => "堆疊數量",
            Self::Hue => "染色",
        }
    }
}

/// `[props`：準星檢視目標核心屬性
pub(crate) fn handle_props_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "props",
        args.to_string(),
        "請點選要檢視的玩家、NPC 或物品".to_string(),
        move |world, target, serial| describe_target(world, target, serial),
    );
}

/// `[set <屬性> <值>`：準星點選目標後即時修改欄位
pub(crate) fn handle_set_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str = "用法：[set <str|dex|int|hp|mana|stam|maxhp|maxmana|maxstam|ai_mode|llm|lightgbm|amount|hue> <值>";
    let mut parts = args.split_whitespace();
    let Some(attribute_raw) = parts.next() else {
        send_gm_system_message(world, session_id, USAGE.to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "set",
            args,
            None,
            None,
            "failed",
        );
        return;
    };
    let Some(attribute) = SetAttribute::parse(attribute_raw) else {
        send_gm_system_message(
            world,
            session_id,
            format!("不支援的屬性 `{attribute_raw}`。{USAGE}"),
        );
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "set",
            args,
            None,
            Some(format!("attribute={attribute_raw}")),
            "failed",
        );
        return;
    };
    let Some(value_raw) = parts.next() else {
        send_gm_system_message(world, session_id, USAGE.to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "set",
            args,
            None,
            None,
            "failed",
        );
        return;
    };

    if let Some(kind) = attribute.model_toggle() {
        let Some(enabled) = parse_toggle_value(value_raw) else {
            send_gm_system_message(
                world,
                session_id,
                format!("開關值 `{value_raw}` 格式錯誤（請用 on／off）。"),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "set",
                args,
                None,
                Some(format!("{}={value_raw}", kind.as_str())),
                "failed",
            );
            return;
        };
        match apply_model_toggle(world, kind, enabled) {
            Ok(detail) => {
                send_gm_system_message(world, session_id, detail.clone());
                record_gm_audit(
                    world,
                    entity,
                    session_id,
                    player_serial,
                    access_level,
                    "set",
                    args,
                    None,
                    Some(detail),
                    "ok",
                );
            }
            Err(reason) => {
                send_gm_system_message(world, session_id, reason.clone());
                record_gm_audit(
                    world,
                    entity,
                    session_id,
                    player_serial,
                    access_level,
                    "set",
                    args,
                    None,
                    Some(format!("{}={value_raw}", kind.as_str())),
                    "failed",
                );
            }
        }
        return;
    }

    let numeric_value = if matches!(attribute, SetAttribute::AiMode) {
        0
    } else {
        match parse_u16_ext(value_raw) {
            Some(value) => value,
            None => {
                send_gm_system_message(
                    world,
                    session_id,
                    format!("數值 `{value_raw}` 格式錯誤（0~65535，支援 0x 前綴）。"),
                );
                record_gm_audit(
                    world,
                    entity,
                    session_id,
                    player_serial,
                    access_level,
                    "set",
                    args,
                    None,
                    Some(format!("value={value_raw}")),
                    "failed",
                );
                return;
            }
        }
    };
    let ai_mode = if matches!(attribute, SetAttribute::AiMode) {
        match parse_ai_mode(value_raw) {
            Some(mode) => Some(mode),
            None => {
                send_gm_system_message(
                    world,
                    session_id,
                    "AI 模式僅支援 utility / goap / llm。".to_string(),
                );
                record_gm_audit(
                    world,
                    entity,
                    session_id,
                    player_serial,
                    access_level,
                    "set",
                    args,
                    None,
                    Some(format!("ai_mode={value_raw}")),
                    "failed",
                );
                return;
            }
        }
    } else {
        None
    };

    let prompt = format!(
        "請點選要修改{}的目標（{}）",
        attribute.label_zh(),
        if let Some(mode) = ai_mode {
            ai_mode_label(mode).to_string()
        } else {
            format!("0x{numeric_value:04X} / {numeric_value}")
        }
    );
    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "set",
        args.to_string(),
        prompt,
        move |world, target, serial| {
            crate::core::gm::world_service::WorldService::set_attribute(
                world,
                target,
                serial,
                session_id,
                attribute,
                numeric_value,
                ai_mode,
            )
        },
    );
}

/// `[viewpack`：以準星點選玩家後，在 GM 端開啟其背包容器
pub(crate) fn handle_viewpack_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "viewpack",
        args.to_string(),
        "請點選要檢視背包的玩家".to_string(),
        move |world, target, serial| {
            if world.get::<Player>(target).is_none() {
                return Err("目標不是玩家，無法檢視背包。".to_string());
            }
            send_player_backpack_to(world, session_id, target, serial);
            Ok((
                "ok".to_string(),
                format!("已開啟玩家背包（serial 0x{serial:08X}）"),
            ))
        },
    );
}

/// `[viewbank`：以準星點選玩家後，在 GM 端開啟其銀行箱容器
pub(crate) fn handle_viewbank_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "viewbank",
        args.to_string(),
        "請點選要檢視銀行箱的玩家".to_string(),
        move |world, target, serial| {
            if world.get::<Player>(target).is_none() {
                return Err("目標不是玩家，無法檢視銀行箱。".to_string());
            }
            match send_player_bank_box_to(world, session_id, target) {
                Some(result) => Ok((
                    "ok".to_string(),
                    format!(
                        "已開啟玩家銀行箱（serial 0x{:08X}，{} 件物品）",
                        result.serial, result.item_count
                    ),
                )),
                None => Err(format!(
                    "無法建立或載入玩家銀行箱（serial 0x{serial:08X}）。"
                )),
            }
        },
    );
}

fn describe_target(world: &World, target: Entity, serial: u32) -> Result<(String, String), String> {
    let mut lines = vec![format!("【目標屬性】serial=0x{serial:08X}")];

    if let Some(player) = world.get::<Player>(target) {
        lines.push(format!(
            "玩家：{}（帳號 {}，player_id {}）",
            player.character_name, player.account_name, player.player_id
        ));
    } else if let Some(npc) = world.get::<FunctionalNpc>(target) {
        lines.push(format!("NPC：{}", npc.display_name()));
    } else if let Some(item) = world.get::<Item>(target) {
        let location = match world.get::<ItemLocation>(target) {
            Some(ItemLocation::Ground) => "地面".to_string(),
            Some(ItemLocation::Backpack { .. }) => "背包".to_string(),
            Some(ItemLocation::BankBox { .. }) => "銀行箱".to_string(),
            Some(ItemLocation::TradeContainer { .. }) => "交易容器".to_string(),
            Some(ItemLocation::Corpse { .. }) => "屍體".to_string(),
            Some(ItemLocation::Carried { .. }) => "游標".to_string(),
            Some(ItemLocation::Equipped { layer, .. }) => format!("裝備 layer=0x{layer:02X}"),
            None => "未知".to_string(),
        };
        lines.push(format!(
            "物品：{}（item_id=0x{:04X}，數量 {}，色碼 0x{:04X}，耐久 {}/{}，位置 {}）",
            item.name,
            item.item_id,
            item.amount,
            item.color,
            item.durability,
            item.max_durability,
            location
        ));
    } else if world.get::<Mobile>(target).is_some() {
        lines.push("生物（Mobile）".to_string());
    } else {
        lines.push("未分類實體".to_string());
    }

    if let Some(transform) = world.get::<Transform>(target) {
        lines.push(format!(
            "座標：map={} x={:.0} y={:.0} z={:.0} facing={}",
            transform.map_id,
            transform.position.x,
            transform.position.y,
            transform.position.z,
            transform.facing
        ));
    }

    if let Some(stats) = world.get::<CombatStats>(target) {
        lines.push(format!(
            "屬性：STR {} / DEX {} / INT {}",
            stats.strength, stats.dexterity, stats.intelligence
        ));
        lines.push(format!(
            "生命 {}/{}　法力 {}/{}　耐力 {}/{}",
            stats.hit_points,
            stats.max_hit_points,
            stats.mana,
            stats.max_mana,
            stats.stamina,
            stats.max_stamina
        ));
        lines.push(format!(
            "抗性：物理 {} 火焰 {} 寒冰 {} 毒素 {} 能量 {}",
            stats.physical_resistance,
            stats.fire_resistance,
            stats.cold_resistance,
            stats.poison_resistance,
            stats.energy_resistance
        ));
    }

    if let Some(skills) = world.get::<SkillSet>(target) {
        let mut learned: Vec<_> = skills
            .skills
            .values()
            .filter(|skill| skill.value > 0.0)
            .collect();
        learned.sort_by(|a, b| b.value.partial_cmp(&a.value).unwrap_or(Ordering::Equal));
        if learned.is_empty() {
            lines.push("技能：無".to_string());
        } else {
            let summary = learned
                .iter()
                .take(8)
                .map(|skill| format!("{} {:.1}", skill.name, skill.value))
                .collect::<Vec<_>>()
                .join("、");
            lines.push(format!("技能：{summary}"));
        }
    }

    if let Some(ai) = world.get::<TieredAiComponent>(target) {
        lines.push(format!(
            "NPC AI：mode={}（template {}，決策 {} 次）",
            ai_mode_label(ai.config.mode),
            ai.template_id,
            ai.decisions_total
        ));
    } else if world
        .get::<crate::core::ecs::systems::monster_ai::MonsterAiConfig>(target)
        .is_some()
    {
        lines.push("NPC AI：怪物基礎 AI（無三階模式）".to_string());
    }

    if let Some(runtime) = world.get_resource::<AiModelRuntime>() {
        let status = runtime.status_snapshot();
        lines.push(format!(
            "雙模型：LLM {}（{}）／ LightGBM {}（{}）",
            toggle_label(status.is_enabled(ModelKind::Llm)),
            status.state(ModelKind::Llm).status_code(),
            toggle_label(status.is_enabled(ModelKind::LightGbm)),
            status.state(ModelKind::LightGbm).status_code()
        ));
    }

    let bindings = script_bindings_for(world, target, serial);
    if bindings.is_empty() {
        lines.push("Rhai 腳本：未綁定".to_string());
    } else {
        lines.push(format!("Rhai 腳本：{}", bindings.join("、")));
    }

    let detail = lines.join("\n");
    Ok(("ok".to_string(), detail))
}

fn script_bindings_for(world: &World, target: Entity, serial: u32) -> Vec<String> {
    let Some(state) = world
        .get_resource::<crate::core::ecs::systems::script_integration::ScriptIntegrationState>()
    else {
        return Vec::new();
    };
    let entity_bits = target.to_bits() as u32;
    state
        .entity_bindings
        .iter()
        .filter(|binding| binding.entity_id == serial || binding.entity_id == entity_bits)
        .map(|binding| {
            format!(
                "{}（{}，執行 {} 次）",
                binding.script_path,
                if binding.enabled { "啟用" } else { "停用" },
                binding.execution_count
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
/// 套用已解析的屬性修改（`GM-24`：GM 指令與 Web 管理後台共用的唯一實作）
pub(crate) fn apply_setting(
    world: &mut World,
    target: Entity,
    serial: u32,
    gm_session: SessionId,
    attribute: SetAttribute,
    numeric_value: u16,
    ai_mode: Option<AiTierMode>,
) -> Result<(String, String), String> {
    if let Some(kind) = attribute.model_toggle() {
        let detail = apply_model_toggle(world, kind, numeric_value != 0)?;
        return Ok(("ok".to_string(), detail));
    }

    if matches!(attribute, SetAttribute::AiMode) {
        let Some(mode) = ai_mode else {
            return Err("AI 模式參數缺失。".to_string());
        };
        let Some(mut ai) = world.get_mut::<TieredAiComponent>(target) else {
            return Err("目標沒有三階 AI 設定，無法切換模式。".to_string());
        };
        ai.config.mode = mode;
        let detail = format!("AI 模式已切換為 {}", ai_mode_label(mode));
        persist_entity_async(world, target);
        return Ok(("ok".to_string(), detail));
    }

    if matches!(attribute, SetAttribute::Amount) {
        if numeric_value == 0 {
            return Err("堆疊數量必須大於 0。".to_string());
        }
        let Some(mut item) = world.get_mut::<Item>(target) else {
            return Err("目標不是物品，無法修改數量。".to_string());
        };
        item.amount = numeric_value;
        let detail = format!("堆疊數量已設為 {numeric_value}");
        if matches!(
            world.get::<ItemLocation>(target),
            Some(ItemLocation::Ground)
        ) {
            refresh_ground_item_in_aoi(world, target);
        }
        persist_entity_async(world, target);
        return Ok(("ok".to_string(), detail));
    }

    if matches!(attribute, SetAttribute::Hue) {
        let detail = gm_world_ops::apply_entity_hue(world, target, numeric_value)?;
        persist_entity_async(world, target);
        return Ok(("ok".to_string(), detail));
    }

    let Some(mut stats) = world.get_mut::<CombatStats>(target) else {
        return Err("目標沒有戰鬥屬性，無法修改。".to_string());
    };
    match attribute {
        SetAttribute::Strength => stats.strength = numeric_value.max(1),
        SetAttribute::Dexterity => stats.dexterity = numeric_value.max(1),
        SetAttribute::Intelligence => stats.intelligence = numeric_value.max(1),
        SetAttribute::MaxHitPoints => {
            stats.max_hit_points = numeric_value.max(1);
            stats.hit_points = stats.hit_points.min(stats.max_hit_points);
        }
        SetAttribute::MaxMana => {
            stats.max_mana = numeric_value;
            stats.mana = stats.mana.min(stats.max_mana);
        }
        SetAttribute::MaxStamina => {
            stats.max_stamina = numeric_value.max(1);
            stats.stamina = stats.stamina.min(stats.max_stamina);
        }
        SetAttribute::HitPoints => {
            stats.hit_points = numeric_value.min(stats.max_hit_points.max(1))
        }
        SetAttribute::Mana => stats.mana = numeric_value.min(stats.max_mana),
        SetAttribute::Stamina => stats.stamina = numeric_value.min(stats.max_stamina.max(1)),
        SetAttribute::AiMode
        | SetAttribute::LlmToggle
        | SetAttribute::LightGbmToggle
        | SetAttribute::Amount
        | SetAttribute::Hue => {
            return Err("屬性路由錯誤。".to_string());
        }
    }
    let values = (
        stats.strength,
        stats.dexterity,
        stats.intelligence,
        stats.hit_points,
        stats.max_hit_points,
        stats.mana,
        stats.max_mana,
        stats.stamina,
        stats.max_stamina,
    );
    drop(stats);

    if let Some(mut player) = world.get_mut::<Player>(target) {
        player.strength = values.0;
        player.dexterity = values.1;
        player.intelligence = values.2;
        player.hit_points = values.3;
        player.max_hit_points = values.4;
        player.mana = values.5;
        player.max_mana = values.6;
        player.stamina = values.7;
        player.max_stamina = values.8;
    }

    notify_vitals(world, target, serial, gm_session);
    persist_entity_async(world, target);

    let detail = format!(
        "{}已設為 {}（HP {}/{}，MP {}/{}，STAM {}/{}）",
        attribute.label_zh(),
        numeric_value,
        values.3,
        values.4,
        values.5,
        values.6,
        values.7,
        values.8
    );
    Ok(("ok".to_string(), detail))
}

/// 以純文字屬性名稱與數值套用修改（`GM-24`：Web 管理後台入口）。
///
/// 解析規則與 `[set` 指令完全一致：既有的 `apply_setting` 為唯一套用實作。
pub(crate) fn apply_attribute_text(
    world: &mut World,
    target: Entity,
    serial: u32,
    gm_session: SessionId,
    attribute_raw: &str,
    value_raw: &str,
) -> Result<(String, String), String> {
    let attribute = SetAttribute::parse(attribute_raw)
        .ok_or_else(|| format!("不支援的屬性 `{attribute_raw}`"))?;
    let (numeric_value, ai_mode) = if matches!(attribute, SetAttribute::AiMode) {
        let mode = parse_ai_mode(value_raw)
            .ok_or_else(|| "AI 模式僅支援 utility / goap / llm。".to_string())?;
        (0, Some(mode))
    } else if attribute.model_toggle().is_some() {
        let enabled = parse_toggle_value(value_raw)
            .ok_or_else(|| format!("開關值 `{value_raw}` 格式錯誤（請用 on／off）。"))?;
        (if enabled { 1 } else { 0 }, None)
    } else {
        let value = parse_u16_ext(value_raw)
            .ok_or_else(|| format!("數值 `{value_raw}` 格式錯誤（0~65535，支援 0x 前綴）。"))?;
        (value, None)
    };
    apply_setting(
        world,
        target,
        serial,
        gm_session,
        attribute,
        numeric_value,
        ai_mode,
    )
}

fn notify_vitals(world: &mut World, target: Entity, serial: u32, gm_session: SessionId) {
    let Some((max_hp, hp)) = world
        .get::<CombatStats>(target)
        .map(|stats| (stats.max_hit_points.max(1), stats.hit_points))
    else {
        return;
    };
    let position = world
        .get::<Transform>(target)
        .map(|transform| (transform.map_id, transform.position));
    let target_session = world.get::<SessionLink>(target).map(|link| link.session_id);

    let health = UoPacket::UpdateHealth {
        serial,
        max_hp,
        hp: hp.min(max_hp),
    };
    if let Some((map_id, position)) = position {
        broadcast_in_aoi(
            world,
            map_id,
            position.x.round() as i32,
            position.y.round() as i32,
            &health,
            None,
        );
    }
    if let Some(target_session) = target_session {
        send_packet(world, target_session, health.clone());
        if world.get::<Player>(target).is_some() {
            send_player_status_bar_refresh(world, target_session, target, serial);
        }
    }
    if target_session != Some(gm_session) {
        let for_self = world.get::<Player>(target).is_some();
        if let Some(packet) = build_status_bar_packet(world, target, serial, for_self) {
            send_raw_packet_to_session(world, gm_session, packet.encode());
        }
    }
}

fn parse_u16_ext(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u16>().ok()
    }
}

/// 解析 `[set llm|lightgbm` 的開關值。
fn parse_toggle_value(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "enable" | "enabled" | "true" | "1" => Some(true),
        "off" | "disable" | "disabled" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// 切換雙模型開關（經 [`AiModelRuntime`] 共享 Handle，熔斷器開啟時拒絕啟用）。
fn apply_model_toggle(world: &World, kind: ModelKind, enabled: bool) -> Result<String, String> {
    let Some(runtime) = world.get_resource::<AiModelRuntime>() else {
        return Err("雙模型執行期尚未初始化。".to_string());
    };
    let toggles = runtime.set_toggle(kind, enabled)?;
    Ok(format!(
        "{} 已{}（LLM {}、LightGBM {}）",
        kind.display_name(),
        if enabled { "啟用" } else { "停用" },
        toggle_label(toggles.llm_enabled),
        toggle_label(toggles.lightgbm_enabled)
    ))
}

/// 開關狀態中文標示。
const fn toggle_label(enabled: bool) -> &'static str {
    if enabled { "開" } else { "關" }
}

fn parse_ai_mode(raw: &str) -> Option<AiTierMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "utility" | "utility_ai" | "utilityai" => Some(AiTierMode::UtilityAi),
        "goap" => Some(AiTierMode::Goap),
        "llm" | "llm_lightgbm" => Some(AiTierMode::LlmLightGbm),
        _ => None,
    }
}

fn ai_mode_label(mode: AiTierMode) -> &'static str {
    match mode {
        AiTierMode::UtilityAi => "utility",
        AiTierMode::Goap => "goap",
        AiTierMode::LlmLightGbm => "llm",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Transform;
    use crate::core::ecs::systems::ai_model::RuntimeModelStatus;

    fn test_world() -> (World, Entity) {
        let mut world = World::new();
        let entity = world
            .spawn((
                Player {
                    character_name: "Tester".to_string(),
                    account_name: "acc".to_string(),
                    player_id: 7,
                    strength: 10,
                    dexterity: 10,
                    intelligence: 10,
                    hit_points: 50,
                    max_hit_points: 50,
                    mana: 20,
                    max_mana: 20,
                    stamina: 30,
                    max_stamina: 30,
                    ..Player::default()
                },
                CombatStats {
                    strength: 10,
                    dexterity: 10,
                    intelligence: 10,
                    hit_points: 50,
                    max_hit_points: 50,
                    mana: 20,
                    max_mana: 20,
                    stamina: 30,
                    max_stamina: 30,
                    ..CombatStats::default()
                },
                Transform::new(glam::Vec3::new(100.0, 200.0, 5.0), 1, 0),
            ))
            .id();
        (world, entity)
    }

    #[test]
    fn props_description_includes_core_fields() {
        let (world, entity) = test_world();
        let (_, detail) = describe_target(&world, entity, 0x0000_0001).expect("玩家屬性檢視應成功");
        assert!(detail.contains("Tester"));
        assert!(detail.contains("map=1"));
        assert!(detail.contains("生命 50/50"));
        assert!(detail.contains("Rhai 腳本：未綁定"));
    }

    #[test]
    fn set_strength_updates_stats_and_player_mirror() {
        let (mut world, entity) = test_world();
        let result = apply_setting(
            &mut world,
            entity,
            0x0000_0001,
            SessionId(1),
            SetAttribute::Strength,
            120,
            None,
        );
        assert!(result.is_ok());
        assert_eq!(
            world.get::<CombatStats>(entity).map(|s| s.strength),
            Some(120)
        );
        assert_eq!(world.get::<Player>(entity).map(|p| p.strength), Some(120));
    }

    #[test]
    fn model_toggle_attribute_uses_shared_runtime_resource() {
        assert_eq!(SetAttribute::parse("llm"), Some(SetAttribute::LlmToggle));
        assert_eq!(
            SetAttribute::parse("light_gbm"),
            Some(SetAttribute::LightGbmToggle)
        );
        assert_eq!(parse_toggle_value("ON"), Some(true));
        assert_eq!(parse_toggle_value("off"), Some(false));
        assert_eq!(parse_toggle_value("maybe"), None);

        let mut world = World::new();
        let runtime = AiModelRuntime::new(
            AiModelRuntime::shared_status(RuntimeModelStatus::default()),
            None,
            None,
        );
        world.insert_resource(runtime.clone());
        let detail = apply_model_toggle(&world, ModelKind::Llm, true).expect("應可切換開關");
        assert!(detail.contains("LLM 已啟用"));
        assert!(runtime.status_snapshot().toggles().llm_enabled);
        assert!(!runtime.status_snapshot().toggles().lightgbm_enabled);

        assert!(
            apply_model_toggle(&World::new(), ModelKind::LightGbm, true).is_err(),
            "未掛載 runtime 時應回報錯誤而非 panic"
        );
    }
}
