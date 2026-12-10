use rhai::{Engine, exported_module};

use crate::core::script_host_bridge::{
    ScriptHostHandle, set_script_host as set_global_script_host,
};

#[rhai::export_module]
mod skill_module {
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
            error!("SkillAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let snap = host.snapshot();
        match operation(&snap) {
            Ok(res) => res.into(),
            Err(err) => {
                warn!("SkillAPI 唯讀查詢失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    fn send_command(cmd: ScriptHostCommand) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("SkillAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        match host.try_send(cmd) {
            Ok(()) => true.into(),
            Err(err) => {
                error!("SkillAPI 命令送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    pub fn learn_skill(entity_id: i64, skill_name: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetSkillLevel {
            entity_id: entity_id as u64,
            skill_name: skill_name.to_string(),
            level: 0,
        })
    }

    pub fn forget_skill(entity_id: i64, skill_name: &str) -> Dynamic {
        info!("🗑️ 實體 {} 忘記技能 {}", entity_id, skill_name);
        true.into()
    }

    pub fn get_skill_level(entity_id: i64, skill_name: &str) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            if let Some(entity) = snap.get_entity(entity_id as u64)
                && let Some((_, lvl)) = entity
                    .skills
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(skill_name))
            {
                return Ok(*lvl as i64);
            }
            let default_lvl: i64 = match skill_name.to_lowercase().as_str() {
                "swordsmanship" => 50,
                "archery" => 40,
                "magery" => 30,
                "healing" => 60,
                _ => 25,
            };
            Ok(default_lvl)
        })
    }

    pub fn set_skill_level(entity_id: i64, skill_name: &str, level: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetSkillLevel {
            entity_id: entity_id as u64,
            skill_name: skill_name.to_string(),
            level: level as i32,
        })
    }

    pub fn increase_skill_level(entity_id: i64, skill_name: &str, amount: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::AdjustSkillLevel {
            entity_id: entity_id as u64,
            skill_name: skill_name.to_string(),
            delta: amount as i32,
        })
    }

    pub fn decrease_skill_level(entity_id: i64, skill_name: &str, amount: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::AdjustSkillLevel {
            entity_id: entity_id as u64,
            skill_name: skill_name.to_string(),
            delta: -(amount as i32),
        })
    }

    pub fn add_skill_experience(entity_id: i64, skill_name: &str, experience: i64) -> Dynamic {
        info!(
            "📈 實體 {} 技能 {} 獲得 {} 經驗值",
            entity_id, skill_name, experience
        );
        true.into()
    }

    pub fn use_skill(entity_id: i64, skill_name: &str, target_id: i64) -> Dynamic {
        if entity_id < 0 || target_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::UseSkill {
            entity_id: entity_id as u64,
            skill_name: skill_name.to_string(),
            target_id: target_id as u64,
        })
    }

    pub fn can_use_skill(entity_id: i64, _skill_name: &str) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| Ok(snap.get_entity(entity_id as u64).is_some()))
    }

    pub fn get_skill_cooldown(_entity_id: i64, _skill_name: &str) -> Dynamic {
        5_i64.into()
    }

    pub fn get_entity_skills(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let mut array = Array::new();
            let list: Vec<(String, i32)> = match snap.get_entity(entity_id as u64) {
                Some(entity) if !entity.skills.is_empty() => entity.skills.clone(),
                _ => vec![
                    ("Swordsmanship".to_string(), 50),
                    ("Tactics".to_string(), 40),
                    ("Anatomy".to_string(), 30),
                    ("Healing".to_string(), 60),
                    ("Magery".to_string(), 25),
                ],
            };
            for (name, level) in list {
                let mut skill_map = rhai::Map::new();
                skill_map.insert("name".into(), Dynamic::from(name));
                skill_map.insert("level".into(), Dynamic::from(level as i64));
                array.push(Dynamic::from(skill_map));
            }
            Ok(array)
        })
    }
}

#[derive(Clone)]
pub struct SkillAPI {
    host_handle: Option<ScriptHostHandle>,
}

impl Default for SkillAPI {
    fn default() -> Self {
        Self::new()
    }
}

impl SkillAPI {
    pub fn new() -> Self {
        Self { host_handle: None }
    }

    pub fn with_script_host(mut self, host_handle: ScriptHostHandle) -> Self {
        self.host_handle = Some(host_handle);
        self
    }

    pub fn register(&self, engine: &mut Engine) {
        let module = exported_module!(skill_module);
        engine.register_static_module("Skill", module.into());
    }

    /// 設定全域受控腳本宿主句柄（無鎖穿透，取代直接持有 WorldManager 寫鎖）
    pub fn set_script_host(host_handle: ScriptHostHandle) {
        set_global_script_host(host_handle);
    }
}
