//! GM 測試指令：快速設定技能、三圍與立即存檔（`GM-TEST`）。
//!
//! 三個指令皆以 GM 自身角色為目標，避免額外的 `0x6C` 準星步驟，
//! 方便在 ClassicUO 客戶端反覆驗證技能跨越整數點、三圍上限重算與 SQLite WAL 持久化。

use bevy_ecs::prelude::*;

use crate::core::ecs::components::{
    AccessLevel, Player, calculate_max_hp, calculate_max_mana, calculate_max_stamina,
    calculate_max_weight,
};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::gm::{record_gm_audit, send_gm_system_message};
use crate::core::ecs::systems::persistence_system::PersistenceSystem;
use crate::core::ecs::systems::skill::skill_learning::{
    SKILL_GAIN_DEFAULT_HUE, SKILL_GAIN_INTEGER_HUE, build_skill_single_update_packet,
    skill_value_to_scaled,
};
use crate::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use crate::core::item_network::send_packet;
use crate::core::network_bridge::{
    SessionId, persist_player_entity_immediate, persist_player_entity_non_blocking,
    send_player_status_bar_refresh,
};
use crate::network::codec::UoPacket;

/// `[setskill <技能名稱|ID> <值>`：將 GM 自身指定技能基礎值設為 `0.0~100.0`。
pub(crate) fn handle_setskill_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str = "用法：[setskill <技能名稱|ID> <0.0~100.0>，例如 [setskill magery 0.9";
    let Some((skill_raw, value_raw)) = split_args(args) else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setskill",
            args,
            USAGE,
        );
        return;
    };
    let Some(skill_id) = parse_skill_id(skill_raw) else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setskill",
            args,
            &format!("找不到技能 `{skill_raw}`（可輸入英文名稱或 0~57 的 ID）。"),
        );
        return;
    };
    let Some(value) = parse_skill_value(value_raw) else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setskill",
            args,
            &format!("技能值 `{value_raw}` 格式錯誤（0.0~100.0，支援一位小數）。"),
        );
        return;
    };

    let skill_name = skill_id.name().to_string();
    let Some(mut skill_set) = world.get_mut::<SkillSet>(entity) else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setskill",
            args,
            "目標角色沒有技能組件，無法設定技能。",
        );
        return;
    };
    let skill = skill_set
        .skills
        .entry(skill_id)
        .or_insert_with(|| Skill::new(skill_id, &skill_name));
    let before = skill.value;
    skill.value = value;
    skill.cap = skill.cap.max(value);
    let updated = skill.clone();
    drop(skill_set);

    send_packet(
        world,
        session_id,
        build_skill_single_update_packet(&updated),
    );
    let scaled = skill_value_to_scaled(value);
    let hue = if scaled.is_multiple_of(10) {
        SKILL_GAIN_INTEGER_HUE
    } else {
        SKILL_GAIN_DEFAULT_HUE
    };
    send_packet(
        world,
        session_id,
        UoPacket::MessageUnicode {
            serial: 0xFFFF_FFFF,
            body_type: 0xFFFF,
            speech_type: 0,
            hue,
            font: 3,
            language: "ENU".to_string(),
            name: "System".to_string(),
            text: format!("技能 {skill_name} 已設為 {value:.1}（原 {before:.1}），0x3A 已同步。"),
        },
    );

    persist_player_entity_non_blocking(world, entity);
    record_gm_audit(
        world,
        entity,
        session_id,
        player_serial,
        access_level,
        "setskill",
        args,
        Some(player_serial),
        Some(format!("{skill_name}={value:.1}")),
        "ok",
    );
    send_gm_system_message(
        world,
        session_id,
        format!("技能 {skill_name} 已設為 {value:.1}，並標記存檔。"),
    );
}

/// `[setstat <str|dex|int> <值>`：設定 GM 自身三圍並重算生命／耐力／魔力上限。
pub(crate) fn handle_setstat_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str = "用法：[setstat <str|dex|int> <1~65535>";
    let Some((attribute_raw, value_raw)) = split_args(args) else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setstat",
            args,
            USAGE,
        );
        return;
    };
    let Some(attribute) = StatAttribute::parse(attribute_raw) else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setstat",
            args,
            &format!("不支援的屬性 `{attribute_raw}`。{USAGE}"),
        );
        return;
    };
    let Some(value) = parse_u16(value_raw) else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setstat",
            args,
            &format!("數值 `{value_raw}` 格式錯誤（1~65535，支援 0x 前綴）。"),
        );
        return;
    };
    let value = value.max(1);

    let Some((old_strength, old_dexterity, old_intelligence)) = world
        .get::<Player>(entity)
        .map(|player| (player.strength, player.dexterity, player.intelligence))
    else {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            "setstat",
            args,
            "目標角色沒有玩家三圍，無法設定屬性。",
        );
        return;
    };

    let (new_strength, new_dexterity, new_intelligence) = match attribute {
        StatAttribute::Strength => (value, old_dexterity, old_intelligence),
        StatAttribute::Dexterity => (old_strength, value, old_intelligence),
        StatAttribute::Intelligence => (old_strength, old_dexterity, value),
    };
    let max_hit_points = calculate_max_hp(new_strength);
    let max_stamina = calculate_max_stamina(new_dexterity);
    let max_mana = calculate_max_mana(new_intelligence);

    if let Some(mut player) = world.get_mut::<Player>(entity) {
        player.strength = new_strength;
        player.dexterity = new_dexterity;
        player.intelligence = new_intelligence;
        player.max_hit_points = max_hit_points;
        player.hit_points = player.hit_points.min(max_hit_points);
        player.max_stamina = max_stamina;
        player.stamina = player.stamina.min(max_stamina);
        player.max_mana = max_mana;
        player.mana = player.mana.min(max_mana);
        player.backpack_capacity = calculate_max_weight(new_strength);
    }
    if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
        stats.strength = new_strength;
        stats.dexterity = new_dexterity;
        stats.intelligence = new_intelligence;
        stats.max_hit_points = max_hit_points;
        stats.hit_points = stats.hit_points.min(max_hit_points);
        stats.max_stamina = max_stamina;
        stats.stamina = stats.stamina.min(max_stamina);
        stats.max_mana = max_mana;
        stats.mana = stats.mana.min(max_mana);
    }

    send_player_status_bar_refresh(world, session_id, entity, player_serial);
    persist_player_entity_non_blocking(world, entity);

    let detail = format!(
        "STR {new_strength} / DEX {new_dexterity} / INT {new_intelligence}（HP {max_hit_points}、STAM {max_stamina}、MP {max_mana}）"
    );
    record_gm_audit(
        world,
        entity,
        session_id,
        player_serial,
        access_level,
        "setstat",
        args,
        Some(player_serial),
        Some(detail.clone()),
        "ok",
    );
    send_gm_system_message(
        world,
        session_id,
        format!("三圍已更新：{detail}；0x11 已同步並標記存檔。"),
    );
}

/// `[savechar`／`[forcesave`：立即派發 GM 自身角色快照至 SQLite WAL 背景管線。
pub(crate) fn handle_savechar_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    command: &str,
    args: &str,
) {
    let has_worker = world
        .get_resource::<PersistenceSystem>()
        .is_some_and(|system| system.snapshot_worker.is_some());
    if !has_worker {
        reply_failure(
            world,
            session_id,
            entity,
            player_serial,
            access_level,
            command,
            args,
            "背景持久化管線未啟動，無法立即存檔。",
        );
        return;
    }

    match persist_player_entity_immediate(world, entity) {
        Some(snapshot) => {
            let detail = format!(
                "entity_id={} components={}",
                snapshot.entity_id,
                snapshot.components.len()
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                command,
                args,
                Some(player_serial),
                Some(detail.clone()),
                "ok",
            );
            send_gm_system_message(
                world,
                session_id,
                format!("已派發立即存檔（{detail}），請於重啟後比對 SQLite WAL 數值。"),
            );
        }
        None => {
            reply_failure(
                world,
                session_id,
                entity,
                player_serial,
                access_level,
                command,
                args,
                "無法擷取角色快照（實體可能已不存在或無可序列化組件）。",
            );
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum StatAttribute {
    Strength,
    Dexterity,
    Intelligence,
}

impl StatAttribute {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "str" | "strength" => Some(Self::Strength),
            "dex" | "dexterity" => Some(Self::Dexterity),
            "int" | "intelligence" => Some(Self::Intelligence),
            _ => None,
        }
    }
}

fn split_args(args: &str) -> Option<(&str, &str)> {
    let mut parts = args.split_whitespace();
    let first = parts.next()?;
    let second = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    Some((first, second))
}

fn parse_skill_id(raw: &str) -> Option<SkillId> {
    let trimmed = raw.trim();
    if let Ok(id) = trimmed.parse::<u16>() {
        return Some(SkillId::from(id));
    }
    SkillId::from_name(trimmed)
}

fn parse_skill_value(raw: &str) -> Option<f32> {
    let value = raw.trim().parse::<f32>().ok()?;
    if !value.is_finite() || !(0.0..=100.0).contains(&value) {
        return None;
    }
    Some((value * 10.0).round() / 10.0)
}

fn parse_u16(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u16>().ok().filter(|value| *value > 0)
    }
}

#[allow(clippy::too_many_arguments)]
fn reply_failure(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    command: &str,
    args: &str,
    message: &str,
) {
    send_gm_system_message(world, session_id, message.to_string());
    record_gm_audit(
        world,
        entity,
        session_id,
        player_serial,
        access_level,
        command,
        args,
        Some(player_serial),
        None,
        "failed",
    );
}
