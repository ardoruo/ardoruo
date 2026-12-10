//! 天候狀態機與六位面氣候設定（對應任務 `T-05-01`）。
//!
//! 本模組維護每個 `MapFacet` 的獨立天候狀態，並以內建 64-bit LCG 偽隨機數產生器
//! 做「平滑相鄰演變」，避免引入外部 `rand` crate。天候變更可透過
//! [`crate::network::packets::server::SetWeatherPacket`] 下發至客戶端。

use std::time::{Duration, Instant};

use bevy_ecs::message::{MessageCursor, Messages};
use bevy_ecs::prelude::*;
use tracing::debug;

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::events::TransformChangedEvent;
use crate::core::ecs::systems::region_notice::{RegionRegistryResource, RegionTransitionEvent};
use crate::core::map::MapFacet;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink};
use crate::core::region::RegionKind;
use crate::network::codec::UoPacket;
use crate::network::packets::server::{
    MAX_WEATHER_DENSITY, SetWeatherPacket, WEATHER_THUNDER_SOUND_ID,
};

/// UO 協議天候類型（u8 對應：`0=晴`、`1=雨`、`2=暴雨`、`3=雪`、`4=暴風雪`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WeatherKind {
    /// `0`：晴天（無降水）
    None = 0,
    /// `1`：雨
    Rain = 1,
    /// `2`：暴雨
    FierceRain = 2,
    /// `3`：雪
    Snow = 3,
    /// `4`：暴風雪
    Storm = 4,
}

/// ASCII 大小寫不敏感的位元組比較（供 `const fn` 的 GM 指令剖析使用）。
const fn ascii_eq_ignore_case(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index].to_ascii_lowercase() != right[index].to_ascii_lowercase() {
            return false;
        }
        index += 1;
    }
    true
}

impl WeatherKind {
    /// 全部天候種類（依協議 `u8` 值排序）。
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Rain,
        Self::FierceRain,
        Self::Snow,
        Self::Storm,
    ];

    /// 取得 UO 協議天候數值。
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// 取得繁體中文可讀標籤。
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::None => "晴",
            Self::Rain => "雨",
            Self::FierceRain => "暴雨",
            Self::Snow => "雪",
            Self::Storm => "暴風雪",
        }
    }

    /// 是否屬於降水天候（雨／暴雨／雪／暴風雪）。
    pub fn is_precipitation(self) -> bool {
        matches!(
            self,
            Self::Rain | Self::FierceRain | Self::Snow | Self::Storm
        )
    }

    /// 由 GM 天氣指令的 token 反解天候種類（大小寫不敏感）。
    ///
    /// 對應：`clear -> None`、`rain -> Rain`、`storm -> FierceRain`、
    /// `snow -> Snow`、`blizzard -> Storm`；其餘 token 回傳 `None`。
    pub const fn parse_gm_token(token: &str) -> Option<Self> {
        let bytes = token.as_bytes();
        if ascii_eq_ignore_case(bytes, b"clear") {
            Some(Self::None)
        } else if ascii_eq_ignore_case(bytes, b"rain") {
            Some(Self::Rain)
        } else if ascii_eq_ignore_case(bytes, b"storm") {
            Some(Self::FierceRain)
        } else if ascii_eq_ignore_case(bytes, b"snow") {
            Some(Self::Snow)
        } else if ascii_eq_ignore_case(bytes, b"blizzard") {
            Some(Self::Storm)
        } else {
            None
        }
    }
}

/// 單一位面的當前天候狀態。
#[derive(Debug, Clone, Copy)]
pub struct FacetWeatherState {
    kind: WeatherKind,
    density: u8,
    temperature: i8,
    evolve_at: Instant,
}

impl FacetWeatherState {
    /// 當前天候類型。
    pub fn kind(&self) -> WeatherKind {
        self.kind
    }

    /// 當前天氣密度（`0..=70`）。
    pub fn density(&self) -> u8 {
        self.density
    }

    /// 當前溫度。
    pub fn temperature(&self) -> i8 {
        self.temperature
    }

    /// 下次演變時間點。
    pub fn evolve_at(&self) -> Instant {
        self.evolve_at
    }

    /// 套用新的天候狀態（`density` 自動鉗制至 [`MAX_WEATHER_DENSITY`]）。
    pub fn apply(&mut self, kind: WeatherKind, density: u8, temperature: i8, evolve_at: Instant) {
        self.kind = kind;
        self.density = density.min(MAX_WEATHER_DENSITY);
        self.temperature = temperature;
        self.evolve_at = evolve_at;
    }
}

/// 單位面氣候常數表（密度／溫度皆以 [`WeatherKind::as_u8`] 為索引）。
pub struct FacetClimateProfile {
    /// 此位面允許出現的天候種類（其餘種類永不生成）。
    allowed: &'static [WeatherKind],
    /// 各天候之密度區間 `(min, max)`，索引對應 `WeatherKind as u8`。
    density: [(u8, u8); 5],
    /// 各天候之溫度閉區間 `(min, max)`，索引對應 `WeatherKind as u8`。
    temperature: [(i8, i8); 5],
    /// 天候演變週期秒數閉區間 `(min, max)`。
    evolution_secs: (u64, u64),
}

impl FacetClimateProfile {
    const fn new(
        allowed: &'static [WeatherKind],
        density: [(u8, u8); 5],
        temperature: [(i8, i8); 5],
        evolution_secs: (u64, u64),
    ) -> Self {
        Self {
            allowed,
            density,
            temperature,
            evolution_secs,
        }
    }

    /// 取得指定位面的氣候常數表。
    pub fn for_map(map: MapFacet) -> &'static Self {
        &FACET_PROFILES[map.as_index()]
    }

    /// 此位面允許的天候種類切片。
    pub fn allowed_kinds(&self) -> &'static [WeatherKind] {
        self.allowed
    }

    /// 指定天候之密度區間 `(min, max)`。
    pub fn density_range(&self, kind: WeatherKind) -> (u8, u8) {
        self.density[kind.as_u8() as usize]
    }

    /// 指定天候之溫度閉區間 `(min, max)`。
    pub fn temperature_range(&self, kind: WeatherKind) -> (i8, i8) {
        self.temperature[kind.as_u8() as usize]
    }

    /// 天候演變週期秒數閉區間 `(min, max)`。
    pub fn evolution_secs_range(&self) -> (u64, u64) {
        self.evolution_secs
    }
}

/// 六位面氣候常數表（索引對應 [`MapFacet::as_index`]）。
///
/// 所有門檻數值皆標註 `[待確認規格]`，待與遊戲設計定稿後微調。
static FACET_PROFILES: [FacetClimateProfile; 6] = [
    // 0 - Felucca（溫帶）：None/Rain/FierceRain/Snow，Snow 偶發（由演變權重控制）。
    // [待確認規格] 溫帶密度與溫度門檻
    FacetClimateProfile::new(
        &[
            WeatherKind::None,
            WeatherKind::Rain,
            WeatherKind::FierceRain,
            WeatherKind::Snow,
        ],
        [(0, 0), (10, 35), (40, 70), (15, 40), (0, 0)],
        [(10, 24), (6, 16), (4, 12), (-2, 2), (0, 0)],
        (90, 300),
    ),
    // 1 - Trammel（溫帶，與 Felucca 同）。
    // [待確認規格] 溫帶密度與溫度門檻
    FacetClimateProfile::new(
        &[
            WeatherKind::None,
            WeatherKind::Rain,
            WeatherKind::FierceRain,
            WeatherKind::Snow,
        ],
        [(0, 0), (10, 35), (40, 70), (15, 40), (0, 0)],
        [(10, 24), (6, 16), (4, 12), (-2, 2), (0, 0)],
        (90, 300),
    ),
    // 2 - Ilshenar（多雨霧山地）：溫度較低、演化較快。
    // [待確認規格] 山地密度與溫度門檻
    FacetClimateProfile::new(
        &[
            WeatherKind::None,
            WeatherKind::Rain,
            WeatherKind::FierceRain,
            WeatherKind::Snow,
        ],
        [(0, 0), (10, 35), (40, 70), (15, 40), (0, 0)],
        [(4, 16), (0, 12), (-2, 8), (-8, 0), (0, 0)],
        (60, 240),
    ),
    // 3 - Malas（冷冽空域）：整體溫度偏低。
    // [待確認規格] 冷冽域密度與溫度門檻（Rain/FierceRain 溫度為暫定值）
    FacetClimateProfile::new(
        &[
            WeatherKind::None,
            WeatherKind::Rain,
            WeatherKind::FierceRain,
            WeatherKind::Snow,
        ],
        [(0, 0), (5, 25), (30, 60), (10, 30), (0, 0)],
        [(-10, 6), (-5, 8), (-8, 4), (-15, -5), (0, 0)],
        (120, 360),
    ),
    // 4 - Tokuno（海島季風）：禁止 Snow/Storm，演化快速。
    // [待確認規格] 季風密度與溫度門檻
    FacetClimateProfile::new(
        &[
            WeatherKind::None,
            WeatherKind::Rain,
            WeatherKind::FierceRain,
        ],
        [(0, 0), (15, 45), (45, 70), (0, 0), (0, 0)],
        [(18, 32), (18, 28), (20, 30), (0, 0), (0, 0)],
        (45, 180),
    ),
    // 5 - Ter Mur（地下深淵岩域）：僅晴天，永不演變雨雪，溫度固定 12。
    // [待確認規格] 岩域固定溫度 12
    FacetClimateProfile::new(
        &[WeatherKind::None],
        [(0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
        [(12, 12), (12, 12), (12, 12), (12, 12), (12, 12)],
        (3600, 3600),
    ),
];

/// 簡易 64-bit LCG 偽隨機數產生器（禁止外部 crate）。
#[derive(Debug, Clone, Copy)]
pub struct WeatherRng {
    state: u64,
}

impl WeatherRng {
    /// 以 `seed` 建立 PRNG；`seed == 0` 時以固定非零常數替代避免退化。
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// 產生下一個 64-bit 偽隨機值。
    pub fn next_u64(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.state
    }

    /// 產生半開區間 `[min, max)` 的 `u64`；`max <= min` 時回傳 `min`。
    pub fn gen_range_u64(&mut self, min: u64, max: u64) -> u64 {
        if max <= min {
            return min;
        }
        min + (self.next_u64() % (max - min))
    }

    /// 產生閉區間 `[min, max]` 的 `i32`；`max <= min` 時回傳 `min`。
    pub fn gen_range_i32(&mut self, min: i32, max: i32) -> i32 {
        if max <= min {
            return min;
        }
        let span = (max - min) as u64 + 1;
        min + (self.next_u64() % span) as i32
    }

    /// 以百分比機率（`0..=100`）回傳 `true`。
    pub fn chance(&mut self, percent: u8) -> bool {
        if percent >= 100 {
            return true;
        }
        if percent == 0 {
            return false;
        }
        (self.next_u64() % 100) < u64::from(percent)
    }
}

/// 世界級天候狀態資源：六位面各自獨立的 [`FacetWeatherState`] 與共享 PRNG。
#[derive(Resource)]
pub struct WorldWeatherState {
    facets: [FacetWeatherState; 6],
    rng: WeatherRng,
}

impl WorldWeatherState {
    /// 以 `seed` 建立六位面初始狀態（皆為晴天，`evolve_at` 由隨機演化秒數決定）。
    pub fn new_seeded(seed: u64) -> Self {
        let mut rng = WeatherRng::new(seed);
        let facets = std::array::from_fn(|index| {
            let map = MapFacet::ALL[index];
            let profile = FacetClimateProfile::for_map(map);
            let (t_min, t_max) = profile.temperature_range(WeatherKind::None);
            let mid_temperature = ((i32::from(t_min) + i32::from(t_max)) / 2) as i8;
            let (e_min, e_max) = profile.evolution_secs_range();
            let delay = rng.gen_range_u64(e_min, e_max);
            FacetWeatherState {
                kind: WeatherKind::None,
                density: 0,
                temperature: mid_temperature,
                evolve_at: Instant::now() + Duration::from_secs(delay),
            }
        });
        Self { facets, rng }
    }

    /// 取得指定位面天候狀態。
    pub fn facet(&self, map: MapFacet) -> &FacetWeatherState {
        &self.facets[map.as_index()]
    }

    /// 取得指定位面天候狀態的可變參考。
    pub fn facet_mut(&mut self, map: MapFacet) -> &mut FacetWeatherState {
        &mut self.facets[map.as_index()]
    }

    /// 若已到期則平滑演變指定天候狀態；實際演變回傳 `true`。
    ///
    /// Ter Mur 恆定晴天，永遠回傳 `false`。
    pub fn advance_facet_at(&mut self, map: MapFacet, now: Instant) -> bool {
        if map == MapFacet::TerMur {
            return false;
        }
        let index = map.as_index();
        if now < self.facets[index].evolve_at {
            return false;
        }

        let profile = FacetClimateProfile::for_map(map);
        let current = self.facets[index].kind;
        let next = self.choose_next_kind(profile, current);

        let (d_min, d_max) = profile.density_range(next);
        let density = self.rng.gen_range_u64(u64::from(d_min), u64::from(d_max)) as u8;

        let (t_min, t_max) = profile.temperature_range(next);
        let temperature = self.rng.gen_range_i32(i32::from(t_min), i32::from(t_max)) as i8;

        let (e_min, e_max) = profile.evolution_secs_range();
        let delay = self.rng.gen_range_u64(e_min, e_max);
        let evolve_at = now + Duration::from_secs(delay);

        self.facets[index].apply(next, density, temperature, evolve_at);
        true
    }

    /// 依相鄰約束與權重挑選下一種天候（確保不跳階且與當前不同）。
    fn choose_next_kind(
        &mut self,
        profile: &FacetClimateProfile,
        current: WeatherKind,
    ) -> WeatherKind {
        // 允許相鄰轉移與權重：None↔Rain↔FierceRain 為主，Snow/Storm 低機率。
        let candidates: &[(WeatherKind, u32)] = match current {
            WeatherKind::None => &[
                (WeatherKind::Rain, 6),
                (WeatherKind::Snow, 1),
                (WeatherKind::Storm, 1),
            ],
            WeatherKind::Rain => &[
                (WeatherKind::None, 4),
                (WeatherKind::FierceRain, 4),
                (WeatherKind::Snow, 1),
            ],
            WeatherKind::FierceRain => &[
                (WeatherKind::None, 4),
                (WeatherKind::Rain, 4),
                (WeatherKind::Storm, 1),
            ],
            WeatherKind::Snow => &[(WeatherKind::None, 3), (WeatherKind::Rain, 3)],
            WeatherKind::Storm => &[(WeatherKind::None, 3), (WeatherKind::FierceRain, 3)],
        };

        let allowed = profile.allowed_kinds();
        let filtered: Vec<(WeatherKind, u32)> = candidates
            .iter()
            .copied()
            .filter(|(kind, _)| allowed.contains(kind))
            .collect();

        if filtered.is_empty() {
            // 安全回退：無可用相鄰狀態時，若允許晴則回晴，否則維持原狀態。
            return if allowed.contains(&WeatherKind::None) {
                WeatherKind::None
            } else {
                current
            };
        }

        let total: u32 = filtered.iter().map(|(_, weight)| *weight).sum();
        let roll = self.rng.gen_range_u64(0, u64::from(total)) as u32;
        let mut chosen = filtered.first().map_or(current, |(kind, _)| *kind);
        let mut acc = 0u32;
        for &(kind, weight) in &filtered {
            acc += weight;
            if roll < acc {
                chosen = kind;
                break;
            }
        }
        chosen
    }
}

impl Default for WorldWeatherState {
    /// 建立預設世界天候狀態（固定種子，確保可重現）。
    fn default() -> Self {
        Self::new_seeded(0x5EED_0A12_3456_789A)
    }
}

/// 天候事件游標資源：讓以 `&mut World` 運作的系統能各自穩定消費事件，
/// 而不會與其他 `MessageReader` 消費者互相竊取訊息。
#[derive(Resource, Default)]
struct WeatherMessageCursors {
    transform: MessageCursor<TransformChangedEvent>,
    region: MessageCursor<RegionTransitionEvent>,
}

/// 將浮點座標轉為 UO 封包使用的 `u16`（四捨五入並鉗制至合法範圍）。
fn coord_to_u16(value: f32) -> u16 {
    value.round().clamp(0.0, f32::from(u16::MAX)) as u16
}

/// 以系統時間導出本次廣播用的 PRNG 種子（零值由 [`WeatherRng::new`] 自動替換）。
fn broadcast_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
}

/// 判斷指定座標是否位於地下城區域；資源缺失、位面非法或無區域皆視為非地下城。
pub fn is_dungeon_position(world: &World, map_id: u8, x: u16, y: u16) -> bool {
    let Ok(facet) = crate::core::region::MapFacet::try_from(map_id) else {
        return false;
    };
    let Some(registry) = world.get_resource::<RegionRegistryResource>() else {
        return false;
    };
    registry
        .0
        .resolve_at(facet, x, y)
        .map(|region| region.kind() == RegionKind::Dungeon)
        .unwrap_or(false)
}

/// 依位面與座標組裝當前應下發的 `0x65` Set Weather 原始封包。
///
/// 地下城或無降水（含 Ter Mur）時回傳清除型封包（保留該位面溫度）；
/// 資源缺失時回傳安全預設 `[0x65, 0, 0, 0]`。
fn build_weather_raw_for(world: &World, map_id: u8, x: u16, y: u16) -> Vec<u8> {
    let Ok(facet) = MapFacet::try_from(map_id) else {
        return SetWeatherPacket::new(0, 0, 0).encode();
    };
    let Some(state) = world.get_resource::<WorldWeatherState>() else {
        return vec![0x65, 0, 0, 0];
    };
    let facet_state = state.facet(facet);
    if is_dungeon_position(world, map_id, x, y) {
        return SetWeatherPacket::new(0, 0, facet_state.temperature()).encode();
    }
    if !facet_state.kind().is_precipitation() {
        // 含 Ter Mur：即使 kind() == None 也照樣回傳溫度封包。
        return SetWeatherPacket::new(0, 0, facet_state.temperature()).encode();
    }
    SetWeatherPacket::new(
        facet_state.kind().as_u8(),
        facet_state.density(),
        facet_state.temperature(),
    )
    .encode()
}

/// 將原始封包送往指定會話；橋接缺失或發送失敗僅記錄 debug，不中斷流程。
fn send_raw_to_session(world: &mut World, session_id: SessionId, raw: Vec<u8>) {
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendRawPacket(raw))
    {
        debug!(session_id = %session_id, error = %err, "下發原始封包失敗");
    }
}

/// 依玩家當前位面與座標下發對應天氣封包（地下城自動抑制降水）。
pub fn send_weather_to_player(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    map_id: u8,
    x: u16,
    y: u16,
) {
    let raw = build_weather_raw_for(world, map_id, x, y);
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendRawPacket(raw))
    {
        debug!(
            session_id = %session_id,
            player_serial,
            error = %err,
            "下發天氣封包失敗"
        );
    }
}

/// 位面天候演變後，向該位面所有非地下城玩家廣播當前天氣；強降水額外擲骰觸發遠雷。
fn broadcast_facet_weather(world: &mut World, map: MapFacet, new_kind: WeatherKind) {
    let raw = {
        let Some(state) = world.get_resource::<WorldWeatherState>() else {
            return;
        };
        let facet_state = state.facet(map);
        SetWeatherPacket::new(
            facet_state.kind().as_u8(),
            facet_state.density(),
            facet_state.temperature(),
        )
        .encode()
    };

    let candidates: Vec<(SessionId, u16, u16)> = {
        let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .filter(|(transform, _)| transform.map_id == map.as_u8())
            .map(|(transform, link)| {
                (
                    link.session_id,
                    coord_to_u16(transform.position.x),
                    coord_to_u16(transform.position.y),
                )
            })
            .collect()
    };

    let recipients: Vec<(SessionId, u16, u16)> = candidates
        .into_iter()
        .filter(|(_, x, y)| !is_dungeon_position(world, map.as_u8(), *x, *y))
        .collect();

    let thunder = matches!(new_kind, WeatherKind::FierceRain | WeatherKind::Storm);
    let mut rng = WeatherRng::new(broadcast_seed());
    for (session_id, x, y) in recipients {
        send_raw_to_session(world, session_id, raw.clone());
        if thunder && rng.chance(35) {
            let sound =
                crate::core::sound::build_raw_sound_packet(WEATHER_THUNDER_SOUND_ID, x, y, 0);
            send_raw_to_session(world, session_id, sound);
        }
    }
}

// [T-05-03] 系統訊息常數（對齊 `region_notice.rs` 之私有常數；因未對外公開而於此重複定義）。
/// 系統訊息來源序列號（UO 慣例 `0xFFFF_FFFF`）。
const WEATHER_SYSTEM_SERIAL: u32 = 0xFFFF_FFFF;
/// 系統訊息來源外觀（UO 慣例 `0xFFFF`）。
const WEATHER_SYSTEM_BODY_TYPE: u16 = 0xFFFF;
/// `[待確認規格]` 系統訊息封包色相（對齊 `region_notice` 之 `DEFAULT_NOTICE_HUE`）。
const WEATHER_DEFAULT_NOTICE_HUE: u16 = 0x03B2;
/// `[待確認規格]` 系統訊息封包語音類型（對齊 `region_notice` 之 `DEFAULT_SPEECH_TYPE`）。
const WEATHER_DEFAULT_SPEECH_TYPE: u8 = 0x00;
/// `[待確認規格]` 系統訊息封包字型（對齊 `region_notice` 之 `DEFAULT_FONT`）。
const WEATHER_DEFAULT_FONT: u16 = 3;

/// GM 天氣管理指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeatherGmCommand {
    /// `[weather`：查詢六位面當前天候。
    Status,
    /// `[weather <token>`：將當前位面天候設為指定種類。
    Set(WeatherKind),
}

/// GM 天氣管理員名冊（帳號名，儲存時全轉小寫）。
#[derive(Resource, Default)]
pub struct WeatherAdminRegistry(pub std::collections::HashSet<String>);

impl WeatherAdminRegistry {
    /// 判斷指定帳號是否具備 GM 天氣管理權限（大小寫不敏感）。
    pub fn contains_account(&self, account: &str) -> bool {
        self.0.contains(&account.to_ascii_lowercase())
    }
}

/// 解析 GM 天氣管理指令文字；非 `[weather` 開頭者回傳 `None`（不攔截）。
pub fn parse_weather_gm_command(text: &str) -> Option<WeatherGmCommand> {
    let mut words = text.split_whitespace();
    let marker = words.find(|word| word.starts_with('['))?;
    if !marker
        .trim_start_matches('[')
        .eq_ignore_ascii_case("weather")
    {
        return None;
    }
    let Some(sub) = words.next().map(|word| word.trim_end_matches(']')) else {
        return Some(WeatherGmCommand::Status);
    };
    match WeatherKind::parse_gm_token(sub) {
        Some(kind) => Some(WeatherGmCommand::Set(kind)),
        None => Some(WeatherGmCommand::Status),
    }
}

/// 組裝六位面天候摘要（繁中，每位面一行語意合併為單一訊息）。
fn build_weather_status_text(world: &World) -> String {
    let Some(state) = world.get_resource::<WorldWeatherState>() else {
        return "天氣狀態暫不可用。".to_string();
    };
    let mut lines = Vec::with_capacity(MapFacet::ALL.len());
    for map in MapFacet::ALL {
        let facet = state.facet(map);
        lines.push(format!(
            "{}={}(密度{},溫度{})",
            map.name(),
            facet.kind().label_zh(),
            facet.density(),
            facet.temperature()
        ));
    }
    format!("【天氣狀態】{}", lines.join("，"))
}

/// 以系統訊息封包回覆指定會話；橋接缺失或發送失敗僅記錄 debug。
fn send_weather_system_message(world: &mut World, session_id: SessionId, text: String) {
    let packet = UoPacket::MessageUnicode {
        serial: WEATHER_SYSTEM_SERIAL,
        body_type: WEATHER_SYSTEM_BODY_TYPE,
        speech_type: WEATHER_DEFAULT_SPEECH_TYPE,
        hue: WEATHER_DEFAULT_NOTICE_HUE,
        font: WEATHER_DEFAULT_FONT,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text,
    };
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!(
            session_id = %session_id,
            error = %err,
            "下發天氣 GM 指令回覆失敗"
        );
    }
}

/// 於世界內處理 GM 天氣管理指令（`[weather` / `[weather <token>`）。
///
/// 非 GM、語音會話未就緒或非本指令時回傳 `false`（回歸一般聊天流程）；
/// 已攔截處理則回傳 `true`。發送失敗僅記錄 debug，不中斷流程。
pub fn handle_weather_gm_command_in_world(
    world: &mut World,
    session_id: SessionId,
    speaker_serial: u32,
    text: &str,
) -> bool {
    let Some(command) = parse_weather_gm_command(text) else {
        return false;
    };

    let Some(entity) = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .filter(|entry| entry.in_world && entry.player_serial == Some(speaker_serial))
        .and_then(|entry| entry.ecs_entity)
    else {
        return false;
    };

    let Some(account_name) = world
        .get::<Player>(entity)
        .map(|player| player.account_name.clone())
    else {
        return false;
    };
    let Some(map_id) = world
        .get::<Transform>(entity)
        .map(|transform| transform.map_id)
    else {
        return false;
    };

    let Some(registry) = world.get_resource::<WeatherAdminRegistry>() else {
        return false;
    };
    if !registry.contains_account(&account_name) {
        // 非 GM：視為一般聊天，不提示、不攔截。
        return false;
    }

    match command {
        WeatherGmCommand::Status => {
            if world.get_resource::<WorldWeatherState>().is_none() {
                world.insert_resource(WorldWeatherState::default());
            }
            let summary = build_weather_status_text(world);
            send_weather_system_message(world, session_id, summary);
            true
        }
        WeatherGmCommand::Set(kind) => {
            let Ok(map) = MapFacet::try_from(map_id) else {
                send_weather_system_message(
                    world,
                    session_id,
                    format!("無法設定天氣：未知位面（map_id={map_id}）。"),
                );
                return true;
            };

            let profile = FacetClimateProfile::for_map(map);
            let (d_min, d_max) = profile.density_range(kind);
            let density = ((u16::from(d_min) + u16::from(d_max)) / 2) as u8;
            let (t_min, t_max) = profile.temperature_range(kind);
            let temperature = ((i16::from(t_min) + i16::from(t_max)) / 2) as i8;
            let (e_min, e_max) = profile.evolution_secs_range();
            let evolve_at = Instant::now() + Duration::from_secs((e_min + e_max) / 2);

            if world.get_resource::<WorldWeatherState>().is_none() {
                world.insert_resource(WorldWeatherState::default());
            }
            if let Some(mut state) = world.get_resource_mut::<WorldWeatherState>() {
                state
                    .facet_mut(map)
                    .apply(kind, density, temperature, evolve_at);
            }

            broadcast_facet_weather(world, map, kind);

            send_weather_system_message(
                world,
                session_id,
                format!(
                    "已將 {} 天氣設為 {}（密度 {}，溫度 {}）",
                    map.name(),
                    kind.label_zh(),
                    density,
                    temperature
                ),
            );
            true
        }
    }
}

/// Bevy ECS 排程系統：六位面到期演變、廣播與雷聲觸發。
pub fn weather_evolution_tick_system(world: &mut World) {
    let now = Instant::now();
    if world.get_resource::<WorldWeatherState>().is_none() {
        world.insert_resource(WorldWeatherState::default());
    }

    let changed: Vec<(MapFacet, WeatherKind)> = {
        let mut state = world.resource_mut::<WorldWeatherState>();
        let mut evolved = Vec::new();
        for map in MapFacet::ALL {
            if state.advance_facet_at(map, now) {
                evolved.push((map, state.facet(map).kind()));
            }
        }
        evolved
    };

    for (map, kind) in changed {
        broadcast_facet_weather(world, map, kind);
    }
}

/// Bevy ECS 排程系統：消費 [`TransformChangedEvent`]，位面切換時重新下發天氣。
pub fn handle_facet_weather_sync(world: &mut World) {
    if world
        .get_resource::<Messages<TransformChangedEvent>>()
        .is_none()
    {
        world.insert_resource(Messages::<TransformChangedEvent>::default());
    }
    if world.get_resource::<WeatherMessageCursors>().is_none() {
        world.insert_resource(WeatherMessageCursors::default());
    }

    let events: Vec<TransformChangedEvent> =
        world.resource_scope(|world, mut cursors: Mut<WeatherMessageCursors>| {
            let Some(messages) = world.get_resource::<Messages<TransformChangedEvent>>() else {
                return Vec::new();
            };
            cursors.transform.read(messages).cloned().collect()
        });

    for event in events {
        if event.old_position.2 == event.new_position.2 {
            continue;
        }
        let (session_id, player_serial) = match (
            world.get::<Player>(event.entity),
            world.get::<SessionLink>(event.entity),
        ) {
            (Some(_), Some(link)) => (link.session_id, link.player_serial),
            _ => continue,
        };
        let map_id = event.new_position.2;
        let x = coord_to_u16(event.new_position.0);
        let y = coord_to_u16(event.new_position.1);
        send_weather_to_player(world, session_id, player_serial, map_id, x, y);
    }
}

/// Bevy ECS 排程系統：消費 [`RegionTransitionEvent`]，處理地下城進出的天氣抑制與還原。
pub fn handle_weather_region_transition(world: &mut World) {
    if world
        .get_resource::<Messages<RegionTransitionEvent>>()
        .is_none()
    {
        world.insert_resource(Messages::<RegionTransitionEvent>::default());
    }
    if world.get_resource::<WeatherMessageCursors>().is_none() {
        world.insert_resource(WeatherMessageCursors::default());
    }

    let events: Vec<RegionTransitionEvent> =
        world.resource_scope(|world, mut cursors: Mut<WeatherMessageCursors>| {
            let Some(messages) = world.get_resource::<Messages<RegionTransitionEvent>>() else {
                return Vec::new();
            };
            cursors.region.read(messages).cloned().collect()
        });

    for event in events {
        let (to_dungeon, from_dungeon) = {
            let Some(registry) = world.get_resource::<RegionRegistryResource>() else {
                continue;
            };
            let to_dungeon = event
                .to_region
                .as_ref()
                .and_then(|id| registry.0.get(id))
                .map(|region| region.kind() == RegionKind::Dungeon)
                .unwrap_or(false);
            let from_dungeon = event
                .from_region
                .as_ref()
                .and_then(|id| registry.0.get(id))
                .map(|region| region.kind() == RegionKind::Dungeon)
                .unwrap_or(false);
            (to_dungeon, from_dungeon)
        };

        if to_dungeon {
            let session_id = match (
                world.get::<Player>(event.entity),
                world.get::<SessionLink>(event.entity),
            ) {
                (Some(_), Some(link)) => link.session_id,
                _ => continue,
            };
            send_raw_to_session(world, session_id, SetWeatherPacket::new(0, 0, 0).encode());
        } else if from_dungeon {
            let restore = match (
                world.get::<Player>(event.entity),
                world.get::<Transform>(event.entity),
                world.get::<SessionLink>(event.entity),
            ) {
                (Some(_), Some(transform), Some(link)) => Some((
                    link.session_id,
                    link.player_serial,
                    transform.map_id,
                    coord_to_u16(transform.position.x),
                    coord_to_u16(transform.position.y),
                )),
                _ => None,
            };
            if let Some((session_id, player_serial, map_id, x, y)) = restore {
                send_weather_to_player(world, session_id, player_serial, map_id, x, y);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use glam::Vec3;
    use tokio::sync::mpsc;

    use super::*;
    use crate::core::network_bridge::NetToEcsCommand;
    use crate::core::region::{MapBounds, RegionDefinition, RegionId, RegionRegistry, RegionRules};
    use crate::network::packets::server::SetWeatherPacket;

    fn is_adjacent(from: WeatherKind, to: WeatherKind) -> bool {
        matches!(
            (from, to),
            (WeatherKind::None, WeatherKind::Rain)
                | (WeatherKind::Rain, WeatherKind::None)
                | (WeatherKind::Rain, WeatherKind::FierceRain)
                | (WeatherKind::FierceRain, WeatherKind::Rain)
                | (WeatherKind::None, WeatherKind::Snow)
                | (WeatherKind::Snow, WeatherKind::None)
                | (WeatherKind::Rain, WeatherKind::Snow)
                | (WeatherKind::Snow, WeatherKind::Rain)
                | (WeatherKind::None, WeatherKind::Storm)
                | (WeatherKind::Storm, WeatherKind::None)
                | (WeatherKind::FierceRain, WeatherKind::Storm)
                | (WeatherKind::Storm, WeatherKind::FierceRain)
        )
    }

    #[test]
    fn set_weather_packet_encodes_four_bytes_and_clamps_density() {
        let clamped = SetWeatherPacket::new(1, 200, 15).encode();
        assert_eq!(clamped, vec![0x65, 1, 70, 15]);
        assert_eq!(clamped.len(), 4);

        let zero = SetWeatherPacket::new(0, 0, 0).encode();
        assert_eq!(zero, vec![0x65, 0, 0, 0]);
        assert_eq!(zero.len(), 4);

        // 超過上限之密度應鉗制為 70。
        assert_eq!(SetWeatherPacket::new(2, 71, -3).density, 70);
        assert_eq!(
            SetWeatherPacket::new(2, 71, -3).encode(),
            vec![0x65, 2, 70, (-3i8) as u8]
        );
    }

    #[test]
    fn ter_mur_never_generates_precipitation() {
        for seed in [0u64, 1, 2, 42, 12_345, 999_999] {
            let mut state = WorldWeatherState::new_seeded(seed);
            let mut now = Instant::now();
            for _ in 0..100 {
                now += Duration::from_secs(3600);
                let evolved = state.advance_facet_at(MapFacet::TerMur, now);
                assert!(!evolved, "Ter Mur 不應演變");
                let facet = state.facet(MapFacet::TerMur);
                assert_eq!(facet.kind(), WeatherKind::None);
                assert_eq!(facet.density(), 0);
                assert!(!facet.kind().is_precipitation());
            }
        }
    }

    #[test]
    fn facets_evolve_independently() {
        let mut state = WorldWeatherState::new_seeded(0xABCD_1234);
        let before: [WeatherKind; 6] =
            std::array::from_fn(|i| state.facet(MapFacet::ALL[i]).kind());
        let before_density: [u8; 6] =
            std::array::from_fn(|i| state.facet(MapFacet::ALL[i]).density());

        let mut now = Instant::now() + Duration::from_secs(10_000);
        assert!(state.advance_facet_at(MapFacet::Felucca, now));

        // 僅 Felucca 改變，其餘五位面維持。
        for (i, map) in MapFacet::ALL.iter().enumerate() {
            if *map == MapFacet::Felucca {
                continue;
            }
            assert_eq!(state.facet(*map).kind(), before[i], "{map} 不應改變");
            assert_eq!(
                state.facet(*map).density(),
                before_density[i],
                "{map} 密度不應改變"
            );
        }
        let first_evolved = state.facet(MapFacet::Felucca).kind();
        assert_ne!(first_evolved, before[0]);
        assert!(
            is_adjacent(before[0], first_evolved),
            "首次演變須為相鄰轉移"
        );
        assert_ne!(
            first_evolved,
            WeatherKind::FierceRain,
            "None 不得直接跳 FierceRain"
        );

        // 連續演變，驗證每次皆為允許相鄰且無 None→FierceRain 直跳。
        let mut prev = first_evolved;
        for _ in 0..40 {
            now += Duration::from_secs(10_000);
            let evolved = state.advance_facet_at(MapFacet::Felucca, now);
            assert!(evolved);
            let next = state.facet(MapFacet::Felucca).kind();
            assert!(is_adjacent(prev, next), "非相鄰轉移 {prev:?} -> {next:?}");
            assert!(
                !(prev == WeatherKind::None && next == WeatherKind::FierceRain),
                "None 不得直接跳 FierceRain"
            );
            prev = next;
        }
    }

    #[test]
    fn tokuno_profile_excludes_snow_and_storm() {
        let profile = FacetClimateProfile::for_map(MapFacet::Tokuno);
        let allowed = profile.allowed_kinds();
        assert!(!allowed.contains(&WeatherKind::Snow));
        assert!(!allowed.contains(&WeatherKind::Storm));
        assert!(allowed.contains(&WeatherKind::Rain));
        assert!(allowed.contains(&WeatherKind::FierceRain));
    }

    fn setup_bridge(world: &mut World, session_id: SessionId) -> mpsc::Receiver<EcsToNetEvent> {
        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(16);
        let mut bridge = EcsNetworkBridge::new(in_rx, 16);
        let (out_tx, out_rx) = mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("測試位址");
        bridge.register_session(session_id, addr, out_tx);
        world.insert_resource(bridge);
        out_rx
    }

    fn drain_raw(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let EcsToNetEvent::SendRawPacket(raw) = event {
                out.push(raw);
            }
        }
        out
    }

    fn make_registry_with_dungeon(map: crate::core::region::MapFacet) -> RegionRegistry {
        let mut registry = RegionRegistry::new();
        let dungeon = RegionDefinition::new(
            RegionId::new("test_dungeon").expect("區域識別碼"),
            "Test Dungeon",
            map,
            RegionKind::Dungeon,
            60,
            vec![MapBounds::new(1000, 1000, 1100, 1100).expect("區域邊界")],
            RegionRules::default_for_kind(RegionKind::Dungeon),
        )
        .expect("建立區域定義");
        registry.register(dungeon).expect("註冊區域");
        registry
    }

    #[test]
    fn dungeon_position_detected_from_registry() {
        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(make_registry_with_dungeon(
            crate::core::region::MapFacet::Trammel,
        )));
        let map_id = MapFacet::Trammel.as_u8();
        assert!(is_dungeon_position(&world, map_id, 1050, 1050));
        assert!(!is_dungeon_position(&world, map_id, 10, 10));
    }

    #[test]
    fn send_weather_to_player_sends_four_byte_raw_packet() {
        let mut world = World::new();
        let session_id = SessionId(7);
        let mut rx = setup_bridge(&mut world, session_id);
        world.insert_resource(WorldWeatherState::default());

        send_weather_to_player(
            &mut world,
            session_id,
            1,
            MapFacet::Felucca.as_u8(),
            100,
            100,
        );

        let raws = drain_raw(&mut rx);
        assert_eq!(raws.len(), 1);
        let raw = &raws[0];
        assert_eq!(raw.len(), 4);
        assert_eq!(raw[0], 0x65);
        assert!(raw[2] <= MAX_WEATHER_DENSITY);
    }

    #[test]
    fn dungeon_suppresses_precipitation() {
        let mut world = World::new();
        let session_id = SessionId(8);
        let mut rx = setup_bridge(&mut world, session_id);
        world.insert_resource(RegionRegistryResource(make_registry_with_dungeon(
            crate::core::region::MapFacet::Felucca,
        )));
        let mut state = WorldWeatherState::default();
        state.facet_mut(MapFacet::Felucca).apply(
            WeatherKind::FierceRain,
            60,
            10,
            Instant::now() + Duration::from_secs(3600),
        );
        world.insert_resource(state);

        let map_id = MapFacet::Felucca.as_u8();

        // 地下城內：抑制降水。
        send_weather_to_player(&mut world, session_id, 1, map_id, 1050, 1050);
        let inside = drain_raw(&mut rx);
        assert_eq!(inside.len(), 1);
        assert_eq!(inside[0][1], 0);
        assert_eq!(inside[0][2], 0);

        // 地下城外：維持該位面 FierceRain。
        send_weather_to_player(&mut world, session_id, 1, map_id, 10, 10);
        let outside = drain_raw(&mut rx);
        assert_eq!(outside.len(), 1);
        assert_eq!(outside[0][1], WeatherKind::FierceRain.as_u8());
    }

    #[test]
    fn facet_change_resends_weather() {
        let mut world = World::new();
        let session_id = SessionId(9);
        let mut rx = setup_bridge(&mut world, session_id);

        let mut state = WorldWeatherState::default();
        state.facet_mut(MapFacet::Trammel).apply(
            WeatherKind::FierceRain,
            55,
            8,
            Instant::now() + Duration::from_secs(3600),
        );
        world.insert_resource(state);

        let player = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(200.0, 200.0, 0.0), MapFacet::Trammel.as_u8(), 0),
                SessionLink {
                    session_id,
                    player_serial: 1,
                    persistent_entity_id: 1,
                },
            ))
            .id();

        world.insert_resource(Messages::<TransformChangedEvent>::default());
        world
            .resource_mut::<Messages<TransformChangedEvent>>()
            .write(TransformChangedEvent {
                entity: player,
                old_position: (200.0, 200.0, MapFacet::Felucca.as_u8()),
                new_position: (200.0, 200.0, MapFacet::Trammel.as_u8()),
                old_rotation: 0.0,
                new_rotation: 0.0,
                timestamp: Instant::now(),
            });

        handle_facet_weather_sync(&mut world);

        let raws = drain_raw(&mut rx);
        assert_eq!(raws.len(), 1);
        assert_eq!(raws[0][1], WeatherKind::FierceRain.as_u8());
    }

    fn setup_gm_bridge(
        world: &mut World,
        session_id: SessionId,
        entity: Entity,
        account: &str,
        player_serial: u32,
    ) -> mpsc::Receiver<EcsToNetEvent> {
        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(16);
        let mut bridge = EcsNetworkBridge::new(in_rx, 16);
        let (out_tx, out_rx) = mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("測試位址");
        bridge.register_session(session_id, addr, out_tx);
        bridge.bind_player_entity(
            session_id,
            entity,
            account.to_string(),
            "Tester".to_string(),
            player_serial,
            u64::from(player_serial),
        );
        world.insert_resource(bridge);
        out_rx
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = event {
                out.push(packet);
            }
        }
        out
    }

    #[test]
    fn parse_weather_gm_command_accepts_prefix_and_tokens() {
        assert_eq!(
            parse_weather_gm_command("[weather"),
            Some(WeatherGmCommand::Status)
        );
        assert_eq!(
            parse_weather_gm_command("[Weather Rain"),
            Some(WeatherGmCommand::Set(WeatherKind::Rain))
        );
        assert_eq!(parse_weather_gm_command("weather"), None);
        assert_eq!(
            parse_weather_gm_command("[weather fog"),
            Some(WeatherGmCommand::Status)
        );
        assert_eq!(parse_weather_gm_command("[weatherlist"), None);
    }

    #[test]
    fn gm_status_reports_all_facets() {
        let mut world = World::new();
        let session_id = SessionId(21);
        let gm_entity = world
            .spawn((
                Player {
                    account_name: "admin".to_string(),
                    ..Player::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), MapFacet::Felucca.as_u8(), 0),
                SessionLink {
                    session_id,
                    player_serial: 1,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        let mut rx = setup_gm_bridge(&mut world, session_id, gm_entity, "admin", 1);

        let mut registry = WeatherAdminRegistry::default();
        registry.0.insert("admin".to_string());
        world.insert_resource(registry);

        assert!(handle_weather_gm_command_in_world(
            &mut world, session_id, 1, "[weather"
        ));

        let packets = drain_packets(&mut rx);
        let text = packets
            .iter()
            .find_map(|packet| match packet {
                UoPacket::MessageUnicode { text, .. } => Some(text.clone()),
                _ => None,
            })
            .expect("應收到天氣摘要系統訊息");
        assert!(text.contains("Felucca"), "摘要應含 Felucca：{text}");
        assert!(text.contains("Ter Mur"), "摘要應含 Ter Mur：{text}");
    }

    #[test]
    fn gm_set_updates_facet_and_broadcasts() {
        let mut world = World::new();
        let gm_sid = SessionId(31);
        let normal_sid = SessionId(32);
        let gm = world
            .spawn((
                Player {
                    account_name: "admin".to_string(),
                    ..Player::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), MapFacet::Felucca.as_u8(), 0),
                SessionLink {
                    session_id: gm_sid,
                    player_serial: 1,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        let normal = world
            .spawn((
                Player {
                    account_name: "guest".to_string(),
                    ..Player::default()
                },
                Transform::new(Vec3::new(120.0, 120.0, 0.0), MapFacet::Felucca.as_u8(), 0),
                SessionLink {
                    session_id: normal_sid,
                    player_serial: 2,
                    persistent_entity_id: 2,
                },
            ))
            .id();

        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(16);
        let mut bridge = EcsNetworkBridge::new(in_rx, 16);
        let (gm_tx, mut gm_rx) = mpsc::channel::<EcsToNetEvent>(16);
        let (normal_tx, mut normal_rx) = mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("測試位址");
        bridge.register_session(gm_sid, addr, gm_tx);
        bridge.register_session(normal_sid, addr, normal_tx);
        bridge.bind_player_entity(gm_sid, gm, "admin".to_string(), "GM".to_string(), 1, 1);
        bridge.bind_player_entity(
            normal_sid,
            normal,
            "guest".to_string(),
            "Guest".to_string(),
            2,
            2,
        );
        world.insert_resource(bridge);

        let mut registry = WeatherAdminRegistry::default();
        registry.0.insert("admin".to_string());
        world.insert_resource(registry);
        world.insert_resource(WorldWeatherState::default());

        let trammel_before = world
            .resource::<WorldWeatherState>()
            .facet(MapFacet::Trammel)
            .kind();

        assert!(handle_weather_gm_command_in_world(
            &mut world,
            gm_sid,
            1,
            "[weather rain"
        ));

        for rx in [&mut gm_rx, &mut normal_rx] {
            let raws = drain_raw(rx);
            assert!(
                raws.iter()
                    .any(|raw| raw.len() == 4 && raw[0] == 0x65 && raw[1] == 1),
                "兩位面玩家應收到 rain(1) 的 4-byte 0x65 封包"
            );
        }

        let state = world.resource::<WorldWeatherState>();
        assert_eq!(state.facet(MapFacet::Felucca).kind(), WeatherKind::Rain);
        assert_eq!(
            state.facet(MapFacet::Trammel).kind(),
            trammel_before,
            "另一位面不應改變"
        );
    }

    #[test]
    fn non_gm_player_command_not_intercepted() {
        let mut world = World::new();
        let session_id = SessionId(41);
        let entity = world
            .spawn((
                Player {
                    account_name: "guest".to_string(),
                    ..Player::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), MapFacet::Felucca.as_u8(), 0),
                SessionLink {
                    session_id,
                    player_serial: 1,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        let _rx = setup_gm_bridge(&mut world, session_id, entity, "guest", 1);

        let mut registry = WeatherAdminRegistry::default();
        registry.0.insert("admin".to_string());
        world.insert_resource(registry);

        assert!(!handle_weather_gm_command_in_world(
            &mut world, session_id, 1, "[weather"
        ));
    }
}
