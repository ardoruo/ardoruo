//! 銀行語句解析與附近銀行家（Banker）距離驗證（`T-01-21`）
//!
//! 假設模組路徑：`crate::core::ecs::systems::bank`
//! （於 `src/core/ecs/systems/mod.rs` 匯出 `pub mod bank;`，
//! 語句攔截入口位於 `crate::core::network_bridge::handle_player_speech_in_world`）。
//!
//! 本模組負責攔截玩家語句中的 `"bank"` 指令（以及相容的 `balance` / `withdraw` 與
//! `speech.mul` keyword `0x0002`），驗證施放者安全狀態（存在、活體、未暈眩）與周邊有效距離內
//! 是否存在活體 Banker NPC（同時相容 `T-01-12` 的 [`FunctionalNpcRole::Banker`] 與既有
//! [`Banker`] 標記組件），並透過 [`dispatch_npc_interaction`] 產生開箱請求。
//!
//! ## `[待確認規格]` 標註項
//! - **有效距離格數** (`[待確認規格]`)：預設 [`DEFAULT_BANKER_INTERACT_RANGE`]（`8` 格，
//!   Chebyshev 距離且需同 `map_id`，對齊 `crate::core::item_network::BANKER_RANGE`）。
//!   實際對標 ServUO / ClassicUO `7.0.102.3` 之 Banker 語音感應格數（如 8 或 12 格）與是否檢查視線（LOS）待確認。
//! - **大小寫／子字串匹配規則** (`[待確認規格]`)：預設 [`BankSpeechMatchMode::LeadingWordCaseInsensitive`]
//!   （首詞去除前導 `[` 後不分大小寫比對 `"bank"`）；另有 `ExactWordCaseInsensitive` 與
//!   `ContainsSubstringCaseInsensitive` 可供切換，實際是否允許句子中任意位置出現 `"bank"` 或子字串匹配待確認。
//! - **施放者安全檢查項目** (`[待確認規格]`)：目前檢查施放者是否存在、具備 `Transform`、
//!   為活體（`Player::is_alive` 且 `CombatStats::is_alive`）以及非暈眩（`!Mobile::is_stunned`）；
//!   是否禁止隱身（`hidden`）、戰鬥中或紅名／罪犯於特定條件開箱待確認。

use bevy_ecs::prelude::*;

use crate::core::ecs::components::{Mobile, Player, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::npc::{
    DefaultNpcRouter, FunctionalNpc, FunctionalNpcRole, NpcDispatchAction, NpcInteractionRequest,
    NpcInteractionTrigger, dispatch_npc_interaction,
};
use crate::core::item_network::{BANKER_RANGE, Banker};
use crate::core::network_bridge::is_within_aoi;

/// `[待確認規格]` Banker 語音互動有效距離（Chebyshev 距離，單位：格）
pub const DEFAULT_BANKER_INTERACT_RANGE: i32 = BANKER_RANGE;

/// `speech.mul` 中 `"bank"` 對應之關鍵字索引
pub const SPEECH_KEYWORD_BANK: u16 = 0x0002;

/// `[待確認規格]` `"bank"` 語句匹配規則
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BankSpeechMatchMode {
    /// 首詞去除前導 `[` 後不分大小寫比對（預設，相容現有客戶端指令）
    #[default]
    LeadingWordCaseInsensitive,
    /// 語句內任一獨立單詞不分大小寫比對 `"bank"`
    ExactWordCaseInsensitive,
    /// 語句轉小寫後包含 `"bank"` 子字串（`[待確認規格]`）
    ContainsSubstringCaseInsensitive,
}

/// 銀行語句系統設定資源
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankSpeechConfig {
    /// `[待確認規格]` 有效距離格數
    pub interact_range: i32,
    /// `[待確認規格]` 語句匹配模式
    pub match_mode: BankSpeechMatchMode,
}

impl Default for BankSpeechConfig {
    fn default() -> Self {
        Self {
            interact_range: DEFAULT_BANKER_INTERACT_RANGE,
            match_mode: BankSpeechMatchMode::default(),
        }
    }
}

/// 攔截到的銀行相關語句指令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BankSpeechCommand {
    /// 開啟個人銀行箱（`"bank"` 或 keyword `0x0002`）
    Open,
    /// 查詢銀行箱黃金餘額（`"balance"`）
    Balance,
    /// 從銀行箱提領黃金（`"withdraw [數量]"`）
    Withdraw(Option<u32>),
    /// 由銀行箱開立支票（`"check <金額>"`）
    Check(Option<u64>),
}

/// 銀行語句安全檢查或距離驗證失敗原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BankAccessDenial {
    /// 施放者實體不存在
    PlayerNotFound,
    /// 施放者缺少座標組件
    PlayerMissingTransform,
    /// 施放者已死亡（鬼魂狀態不可使用銀行）
    PlayerDead,
    /// 施放者處於暈眩狀態
    PlayerStunned,
    /// 有效距離內不存在活體 Banker NPC
    NoBankerNearby,
}

/// 通過所有檢查後產生的開啟銀行箱請求
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankOpenRequest {
    pub player: Entity,
    pub banker: Entity,
}

/// 銀行語句指令分派結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BankCommandDispatch {
    /// 觸發開啟個人銀行箱
    OpenBox(BankOpenRequest),
    /// 觸發查詢餘額
    Balance { player: Entity, banker: Entity },
    /// 觸發提領黃金
    Withdraw {
        player: Entity,
        banker: Entity,
        amount: Option<u32>,
    },
    /// 觸發開立銀行支票
    Check {
        player: Entity,
        banker: Entity,
        amount: Option<u64>,
    },
    /// 未通過安全檢查或附近無活體 Banker
    Denied(BankAccessDenial),
}

/// 解析玩家語句是否為銀行指令（支援 `keywords` 中的 `0x0002` 與 `mode` 指定之文字匹配規則）
pub fn parse_bank_speech_command(
    keywords: &[u16],
    text: &str,
    mode: BankSpeechMatchMode,
) -> Option<BankSpeechCommand> {
    let mut words = text.split_whitespace();
    let first = words
        .next()
        .map(|word| word.trim_start_matches('[').to_ascii_lowercase());

    match first.as_deref() {
        Some("bank") => return Some(BankSpeechCommand::Open),
        Some("balance") => return Some(BankSpeechCommand::Balance),
        Some("withdraw") => {
            return Some(BankSpeechCommand::Withdraw(
                words.next().and_then(|value| value.parse::<u32>().ok()),
            ));
        }
        Some("check") => {
            return Some(BankSpeechCommand::Check(
                words.next().and_then(|value| value.parse::<u64>().ok()),
            ));
        }
        _ => {}
    }

    if keywords.contains(&SPEECH_KEYWORD_BANK) {
        return Some(BankSpeechCommand::Open);
    }

    match mode {
        BankSpeechMatchMode::LeadingWordCaseInsensitive => None,
        BankSpeechMatchMode::ExactWordCaseInsensitive => text
            .split(|c: char| !c.is_alphanumeric())
            .any(|token| token.eq_ignore_ascii_case("bank"))
            .then_some(BankSpeechCommand::Open),
        BankSpeechMatchMode::ContainsSubstringCaseInsensitive => text
            .to_ascii_lowercase()
            .contains("bank")
            .then_some(BankSpeechCommand::Open),
    }
}

/// 檢查施放者是否通過安全檢查（存在、具備座標、活體、未暈眩）
pub fn validate_bank_speaker(world: &World, player: Entity) -> Result<(), BankAccessDenial> {
    let Ok(entity_ref) = world.get_entity(player) else {
        return Err(BankAccessDenial::PlayerNotFound);
    };

    if entity_ref.get::<Transform>().is_none() {
        return Err(BankAccessDenial::PlayerMissingTransform);
    }

    let player_alive = entity_ref
        .get::<Player>()
        .is_none_or(|player_comp| player_comp.is_alive());
    let combat_alive = entity_ref
        .get::<CombatStats>()
        .is_none_or(|stats| stats.is_alive());

    if !player_alive || !combat_alive {
        return Err(BankAccessDenial::PlayerDead);
    }

    if entity_ref.get::<Mobile>().is_some_and(|m| m.is_stunned) {
        return Err(BankAccessDenial::PlayerStunned);
    }

    Ok(())
}

/// 判斷候選 NPC 實體是否為活體 Banker（相容 [`FunctionalNpcRole::Banker`] 與 [`Banker`] 標記）
fn is_living_banker(
    functional_npc: Option<&FunctionalNpc>,
    banker_marker: Option<&Banker>,
    combat_stats: Option<&CombatStats>,
) -> bool {
    let is_banker_role = functional_npc.is_some_and(|npc| npc.role() == FunctionalNpcRole::Banker);
    if !is_banker_role && banker_marker.is_none() {
        return false;
    }

    combat_stats.is_none_or(|stats| stats.is_alive())
}

/// 在施放者周邊 `range`（Chebyshev 距離）內搜尋最近的活體 Banker NPC
pub fn find_nearest_living_banker(
    world: &mut World,
    player_x: i32,
    player_y: i32,
    map_id: u8,
    range: i32,
) -> Option<Entity> {
    if range < 0 {
        return None;
    }

    let mut query = world.query_filtered::<(
        Entity,
        &Transform,
        Option<&FunctionalNpc>,
        Option<&Banker>,
        Option<&CombatStats>,
    ), Without<Player>>();

    let mut nearest: Option<(i32, Entity)> = None;

    for (entity, transform, functional_npc, banker_marker, combat_stats) in query.iter(world) {
        if transform.map_id != map_id {
            continue;
        }
        if !is_living_banker(functional_npc, banker_marker, combat_stats) {
            continue;
        }

        let bx = transform.position.x.round() as i32;
        let by = transform.position.y.round() as i32;
        if !is_within_aoi(player_x, player_y, bx, by, range) {
            continue;
        }

        let dist = (player_x - bx).abs().max((player_y - by).abs());
        let should_replace = match nearest {
            None => true,
            Some((best_dist, _)) => dist < best_dist,
        };
        if should_replace {
            nearest = Some((dist, entity));
        }
    }

    nearest.map(|(_, entity)| entity)
}

/// 檢查施放者周邊有效距離內是否存在活體 Banker NPC
pub fn has_living_banker_nearby(
    world: &mut World,
    player_x: i32,
    player_y: i32,
    map_id: u8,
    range: i32,
) -> bool {
    find_nearest_living_banker(world, player_x, player_y, map_id, range).is_some()
}

/// 評估銀行語句指令：依序執行施放者安全檢查、活體 Banker 距離驗證與 `T-01-12` 互動分派
pub fn evaluate_bank_speech_command(
    world: &mut World,
    player: Entity,
    command: BankSpeechCommand,
    config: &BankSpeechConfig,
) -> BankCommandDispatch {
    if let Err(denial) = validate_bank_speaker(world, player) {
        return BankCommandDispatch::Denied(denial);
    }

    let Some((px, py, map_id)) = world.get::<Transform>(player).map(|t| {
        (
            t.position.x.round() as i32,
            t.position.y.round() as i32,
            t.map_id,
        )
    }) else {
        return BankCommandDispatch::Denied(BankAccessDenial::PlayerMissingTransform);
    };

    let Some(banker) = find_nearest_living_banker(world, px, py, map_id, config.interact_range)
    else {
        return BankCommandDispatch::Denied(BankAccessDenial::NoBankerNearby);
    };

    match command {
        BankSpeechCommand::Open => {
            if world.get::<FunctionalNpc>(banker).is_some() {
                let request = NpcInteractionRequest::new(
                    player,
                    banker,
                    NpcInteractionTrigger::Speech {
                        text: "bank".to_string(),
                    },
                );
                match dispatch_npc_interaction(world, &request, &DefaultNpcRouter) {
                    Ok(NpcDispatchAction::OpenBank {
                        player: p,
                        banker: b,
                    }) => BankCommandDispatch::OpenBox(BankOpenRequest {
                        player: p,
                        banker: b,
                    }),
                    _ => BankCommandDispatch::Denied(BankAccessDenial::NoBankerNearby),
                }
            } else {
                BankCommandDispatch::OpenBox(BankOpenRequest { player, banker })
            }
        }
        BankSpeechCommand::Balance => BankCommandDispatch::Balance { player, banker },
        BankSpeechCommand::Withdraw(amount) => BankCommandDispatch::Withdraw {
            player,
            banker,
            amount,
        },
        BankSpeechCommand::Check(amount) => BankCommandDispatch::Check {
            player,
            banker,
            amount,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::npc::spawn_functional_npc;
    use glam::Vec3;

    fn spawn_player(world: &mut World, x: f32, y: f32, map_id: u8, hp: u16) -> Entity {
        let mut player = Player::new("acc", "Hero", 1);
        player.hit_points = hp;
        world
            .spawn((
                player,
                Transform::new(Vec3::new(x, y, 0.0), map_id, 0),
                Mobile::default(),
            ))
            .id()
    }

    #[test]
    fn test_parse_bank_speech_modes_and_keywords() {
        assert_eq!(
            parse_bank_speech_command(&[], "bank", BankSpeechMatchMode::LeadingWordCaseInsensitive),
            Some(BankSpeechCommand::Open)
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "  BaNk ",
                BankSpeechMatchMode::LeadingWordCaseInsensitive
            ),
            Some(BankSpeechCommand::Open)
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "[bank",
                BankSpeechMatchMode::LeadingWordCaseInsensitive
            ),
            Some(BankSpeechCommand::Open)
        );
        assert_eq!(
            parse_bank_speech_command(
                &[SPEECH_KEYWORD_BANK],
                "",
                BankSpeechMatchMode::LeadingWordCaseInsensitive
            ),
            Some(BankSpeechCommand::Open)
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "please open bank",
                BankSpeechMatchMode::LeadingWordCaseInsensitive
            ),
            None
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "please open bank!",
                BankSpeechMatchMode::ExactWordCaseInsensitive
            ),
            Some(BankSpeechCommand::Open)
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "mybanker",
                BankSpeechMatchMode::ExactWordCaseInsensitive
            ),
            None
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "mybanker",
                BankSpeechMatchMode::ContainsSubstringCaseInsensitive
            ),
            Some(BankSpeechCommand::Open)
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "check 2500",
                BankSpeechMatchMode::LeadingWordCaseInsensitive
            ),
            Some(BankSpeechCommand::Check(Some(2500)))
        );
        assert_eq!(
            parse_bank_speech_command(
                &[],
                "check abc",
                BankSpeechMatchMode::LeadingWordCaseInsensitive
            ),
            Some(BankSpeechCommand::Check(None))
        );
    }

    #[test]
    fn test_nearby_functional_banker_triggers_open_request() {
        let mut world = World::new();
        let player = spawn_player(&mut world, 100.0, 100.0, 0, 100);
        let banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Garrick",
            Transform::new(Vec3::new(108.0, 100.0, 0.0), 0, 0),
        );

        let dispatch = evaluate_bank_speech_command(
            &mut world,
            player,
            BankSpeechCommand::Open,
            &BankSpeechConfig::default(),
        );

        assert_eq!(
            dispatch,
            BankCommandDispatch::OpenBox(BankOpenRequest { player, banker })
        );
    }

    #[test]
    fn test_out_of_range_or_different_map_banker_is_denied() {
        let mut world = World::new();
        let player = spawn_player(&mut world, 100.0, 100.0, 0, 100);

        // 距離 9 格（預設上限 8 格）
        spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "FarBanker",
            Transform::new(Vec3::new(109.0, 100.0, 0.0), 0, 0),
        );
        // 不同地圖但在座標內
        spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "TrammelBanker",
            Transform::new(Vec3::new(101.0, 100.0, 0.0), 1, 0),
        );

        let dispatch = evaluate_bank_speech_command(
            &mut world,
            player,
            BankSpeechCommand::Open,
            &BankSpeechConfig::default(),
        );

        assert_eq!(
            dispatch,
            BankCommandDispatch::Denied(BankAccessDenial::NoBankerNearby)
        );
    }

    #[test]
    fn test_dead_banker_or_non_banker_npc_is_ignored() {
        let mut world = World::new();
        let player = spawn_player(&mut world, 100.0, 100.0, 0, 100);

        // 非 Banker 功能性 NPC
        spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Vendor,
            "Vendor",
            Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
        );

        // 已死亡的 Banker NPC
        let dead_banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "DeadBanker",
            Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
        );
        let mut dead_stats = CombatStats::default();
        dead_stats.hit_points = 0;
        world.entity_mut(dead_banker).insert(dead_stats);

        let dispatch = evaluate_bank_speech_command(
            &mut world,
            player,
            BankSpeechCommand::Open,
            &BankSpeechConfig::default(),
        );

        assert_eq!(
            dispatch,
            BankCommandDispatch::Denied(BankAccessDenial::NoBankerNearby)
        );
    }

    #[test]
    fn test_dead_or_stunned_player_fails_safety_check() {
        let mut world = World::new();
        spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Garrick",
            Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
        );

        let dead_player = spawn_player(&mut world, 100.0, 100.0, 0, 0);
        assert_eq!(
            evaluate_bank_speech_command(
                &mut world,
                dead_player,
                BankSpeechCommand::Open,
                &BankSpeechConfig::default(),
            ),
            BankCommandDispatch::Denied(BankAccessDenial::PlayerDead)
        );

        let stunned_player = spawn_player(&mut world, 100.0, 100.0, 0, 100);
        if let Some(mut mobile) = world.get_mut::<Mobile>(stunned_player) {
            mobile.is_stunned = true;
        }
        assert_eq!(
            evaluate_bank_speech_command(
                &mut world,
                stunned_player,
                BankSpeechCommand::Open,
                &BankSpeechConfig::default(),
            ),
            BankCommandDispatch::Denied(BankAccessDenial::PlayerStunned)
        );
    }

    #[test]
    fn test_nearest_living_banker_is_selected_when_multiple_exist() {
        let mut world = World::new();
        let player = spawn_player(&mut world, 100.0, 100.0, 0, 100);
        let _far = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Far",
            Transform::new(Vec3::new(106.0, 100.0, 0.0), 0, 0),
        );
        let near = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Near",
            Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
        );

        let dispatch = evaluate_bank_speech_command(
            &mut world,
            player,
            BankSpeechCommand::Open,
            &BankSpeechConfig::default(),
        );
        assert_eq!(
            dispatch,
            BankCommandDispatch::OpenBox(BankOpenRequest {
                player,
                banker: near
            })
        );
    }
}
