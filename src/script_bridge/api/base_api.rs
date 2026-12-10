use rhai::{Engine, exported_module};

pub struct BaseAPI;

impl BaseAPI {
    pub fn new() -> Self {
        Self
    }

    pub fn register(&self, engine: &mut Engine) {
        let module = exported_module!(base_module);
        engine.register_static_module("Base", module.into());
    }
}

impl Default for BaseAPI {
    fn default() -> Self {
        Self::new()
    }
}

#[rhai::export_module]
mod base_module {
    use crate::core::script_host_bridge::{current_script_host, server_monotonic_uptime_ms};
    use rhai::plugin::*;
    use rhai::{Array, Dynamic, FuncRegistration, Module, NativeCallContext};
    use std::any::TypeId;
    use std::mem;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tracing::{info, warn};

    static SLEEP_TASK_SEQ: AtomicU64 = AtomicU64::new(1);

    pub fn get_current_time() -> i64 {
        server_monotonic_uptime_ms()
    }

    pub fn log_info(message: &str) {
        info!("[Script] {}", message);
    }

    pub fn log_warn(message: &str) {
        tracing::warn!("[Script] {}", message);
    }

    pub fn log_error(message: &str) {
        tracing::error!("[Script] {}", message);
    }

    pub fn log_debug(message: &str) {
        tracing::debug!("[Script] {}", message);
    }

    /// 非阻塞延遲（將延遲轉入 ECS 宿主非阻塞排程器，絕不呼叫 `std::thread::sleep` 阻塞伺服器執行緒）
    pub fn sleep(ms: i64) -> bool {
        if ms <= 0 {
            warn!("Base::sleep({}) 無效的延遲時間（必須大於 0），已忽略", ms);
            return false;
        }
        let Some(host) = current_script_host() else {
            warn!("Base::sleep({}) 尚未配置受控腳本宿主，無法排程延遲", ms);
            return false;
        };
        let seq = SLEEP_TASK_SEQ.fetch_add(1, Ordering::Relaxed);
        let task_id = format!("sleep_{}", seq);
        match host.schedule_delay(task_id, ms) {
            Ok(()) => {
                warn!(
                    "Base::sleep({}) 已轉為非阻塞延遲排程，建議改用 Base::schedule_delay",
                    ms
                );
                true
            }
            Err(e) => {
                warn!("Base::sleep({}) 排程失敗: {}", ms, e);
                false
            }
        }
    }

    /// 排程一個具名非阻塞延遲任務
    pub fn schedule_delay(task_id: &str, delay_ms: i64) -> bool {
        let Some(host) = current_script_host() else {
            warn!("Base::schedule_delay({}) 尚未配置受控腳本宿主", task_id);
            return false;
        };
        match host.schedule_delay(task_id, delay_ms) {
            Ok(()) => true,
            Err(e) => {
                warn!(
                    "Base::schedule_delay({}, {}) 失敗: {}",
                    task_id, delay_ms, e
                );
                false
            }
        }
    }

    /// 取消具名非阻塞延遲任務
    pub fn cancel_delay(task_id: &str) -> bool {
        let Some(host) = current_script_host() else {
            warn!("Base::cancel_delay({}) 尚未配置受控腳本宿主", task_id);
            return false;
        };
        match host.cancel_delay(task_id) {
            Ok(()) => true,
            Err(e) => {
                warn!("Base::cancel_delay({}) 失敗: {}", task_id, e);
                false
            }
        }
    }

    /// 查詢目前待執行中的非阻塞延遲任務數量
    pub fn pending_delay_count() -> i64 {
        let Some(host) = current_script_host() else {
            return 0;
        };
        host.snapshot().pending_delayed_tasks as i64
    }

    pub fn random(min: i64, max: i64) -> i64 {
        use rand::Rng;
        let (low, high) = if min <= max { (min, max) } else { (max, min) };
        let mut rng = rand::thread_rng();
        rng.gen_range(low..=high)
    }

    pub fn random_float(min: f64, max: f64) -> f64 {
        use rand::Rng;
        if !min.is_finite() || !max.is_finite() {
            return 0.0;
        }
        let (low, high) = if min <= max { (min, max) } else { (max, min) };
        let mut rng = rand::thread_rng();
        rng.gen_range(low..=high)
    }

    pub fn format_string(template: &str, args: Array) -> String {
        let mut result = template.to_string();
        for (i, arg) in args.iter().enumerate() {
            let placeholder = format!("{{{}}}", i);
            result = result.replace(&placeholder, &arg.to_string());
        }
        result
    }

    pub fn parse_int(value: &str) -> Result<i64, String> {
        value.parse::<i64>().map_err(|e| e.to_string())
    }

    pub fn parse_float(value: &str) -> Result<f64, String> {
        value.parse::<f64>().map_err(|e| e.to_string())
    }

    pub fn is_string_empty(value: &str) -> bool {
        value.trim().is_empty()
    }

    pub fn string_length(value: &str) -> i64 {
        value.len() as i64
    }

    pub fn string_contains(haystack: &str, needle: &str) -> bool {
        haystack.contains(needle)
    }

    pub fn string_replace(text: &str, old: &str, new: &str) -> String {
        text.replace(old, new)
    }

    pub fn string_split(text: String, delimiter: String) -> Array {
        let mut array = Array::new();
        for part in text.split(&delimiter) {
            array.push(Dynamic::from(part.to_string()));
        }
        array
    }

    pub fn array_length(array: &mut Array) -> i64 {
        array.len() as i64
    }

    pub fn array_push(array: &mut Array, value: Dynamic) {
        array.push(value);
    }

    pub fn array_pop(array: &mut Array) -> Dynamic {
        array.pop().unwrap_or(Dynamic::UNIT)
    }

    pub fn array_contains(array: &mut Array, value: Dynamic) -> bool {
        array
            .iter()
            .any(|item| item.to_string() == value.to_string())
    }

    pub fn math_abs(value: f64) -> f64 {
        value.abs()
    }

    pub fn math_sqrt(value: f64) -> f64 {
        value.sqrt()
    }

    pub fn math_pow(base: f64, exponent: f64) -> f64 {
        base.powf(exponent)
    }

    pub fn math_sin(angle: f64) -> f64 {
        angle.sin()
    }

    pub fn math_cos(angle: f64) -> f64 {
        angle.cos()
    }

    pub fn math_tan(angle: f64) -> f64 {
        angle.tan()
    }

    pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
        if value.is_nan() || min.is_nan() || max.is_nan() {
            return if min.is_nan() { 0.0 } else { min };
        }
        let (low, high) = if min <= max { (min, max) } else { (max, min) };
        value.clamp(low, high)
    }

    pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
        a + (b - a) * t.clamp(0.0, 1.0)
    }

    pub fn distance(x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
        let dx = x2 - x1;
        let dy = y2 - y1;
        (dx * dx + dy * dy).sqrt()
    }

    pub fn distance3d(x1: f64, y1: f64, z1: f64, x2: f64, y2: f64, z2: f64) -> f64 {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let dz = z2 - z1;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::script_host_bridge::{
        DEFAULT_SCRIPT_CMD_CAPACITY, ScopedScriptHostGuard, create_script_host_bridge,
    };
    use crate::core::world_manager::WorldManager;
    use std::time::{Duration, Instant};

    #[test]
    fn test_base_sleep_is_non_blocking_and_schedules_delay() {
        let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle.clone());
        let mut wm = WorldManager::new("BaseSleep測試世界", 0).with_script_bridge(bridge);
        wm.start();

        let mut engine = Engine::new();
        BaseAPI::new().register(&mut engine);

        let start = Instant::now();
        let res_ok: bool = engine.eval("Base::sleep(5000)").unwrap();
        let elapsed = start.elapsed();

        assert!(res_ok);
        assert!(
            elapsed < Duration::from_millis(100),
            "Base::sleep 不應阻塞，實際耗時 {:?}",
            elapsed
        );

        wm.update();
        let snap = handle.snapshot();
        assert_eq!(snap.pending_delayed_tasks, 1);

        let res_zero: bool = engine.eval("Base::sleep(0)").unwrap();
        let res_neg: bool = engine.eval("Base::sleep(-5)").unwrap();
        assert!(!res_zero);
        assert!(!res_neg);
    }

    #[test]
    fn test_base_get_current_time_is_monotonic() {
        let (handle, _bridge) = create_script_host_bridge(8);
        let _guard = ScopedScriptHostGuard::install(handle);

        let mut engine = Engine::new();
        BaseAPI::new().register(&mut engine);

        let t1: i64 = engine.eval("Base::get_current_time()").unwrap();
        std::thread::sleep(Duration::from_millis(15));
        let t2: i64 = engine.eval("Base::get_current_time()").unwrap();

        assert!(t2 >= t1 + 10, "t1={}, t2={}", t1, t2);
    }

    #[test]
    fn test_base_random_and_clamp_inverted_bounds_do_not_panic() {
        let mut engine = Engine::new();
        BaseAPI::new().register(&mut engine);

        let r: i64 = engine.eval("Base::random(10, 1)").unwrap();
        assert!((1..=10).contains(&r));

        let rf: f64 = engine.eval("Base::random_float(5.0, 1.0)").unwrap();
        assert!((1.0..=5.0).contains(&rf));

        let c: f64 = engine.eval("Base::clamp(3.0, 10.0, 1.0)").unwrap();
        assert!((c - 3.0).abs() < f64::EPSILON);
    }
}
