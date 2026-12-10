use ardor_uo::script_bridge::performance_monitor::PerformanceMonitor;
use std::path::Path;
use std::time::Duration;
use tokio::time::sleep;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("開始性能監控測試...");

    let monitor = PerformanceMonitor::new();

    println!("測試基本監控...");
    let script_path = Path::new("test_script.rhai");
    let context_id = "test_context_1";

    let start_time = monitor
        .record_execution_start(script_path, context_id)
        .await;
    sleep(Duration::from_millis(50)).await;
    monitor
        .record_function_call(script_path, "test_function")
        .await;
    monitor
        .record_api_call(script_path, "get_player_stats")
        .await;
    monitor
        .record_execution_end(script_path, context_id, start_time, 1024 * 1024, true)
        .await;

    if let Some(stats) = monitor.get_script_stats(script_path).await {
        println!("基本監控測試通過");
        println!("執行次數: {}", stats.total_executions);
        println!("平均時間: {:.2}ms", stats.avg_execution_time);
    }

    println!("測試性能數據記錄...");
    for i in 0..10 {
        let context_id = format!("test_context_{}", i);
        let start_time = monitor
            .record_execution_start(script_path, &context_id)
            .await;
        let sleep_time = Duration::from_millis(10 + i * 5);
        sleep(sleep_time).await;

        for j in 0..(i + 1) {
            monitor
                .record_function_call(script_path, &format!("function_{}", j))
                .await;
        }

        monitor.record_api_call(script_path, "api_call").await;

        monitor
            .record_execution_end(
                script_path,
                &context_id,
                start_time,
                512 * 1024 * (i + 1) as u64,
                i % 3 == 0,
            )
            .await;
    }

    let data_points = monitor.get_data_points(None, Some(script_path), 5).await;
    println!("數據點數量: {}", data_points.len());

    println!("測試性能報告生成...");
    let report = monitor.generate_report().await;
    println!("性能報告:\n{}", report);

    println!("測試性能警告...");
    let slow_script = Path::new("slow_script.rhai");

    for i in 0..5 {
        let context_id = format!("slow_context_{}", i);
        let start_time = monitor
            .record_execution_start(slow_script, &context_id)
            .await;
        sleep(Duration::from_millis(200)).await;

        monitor
            .record_execution_end(
                slow_script,
                &context_id,
                start_time,
                20 * 1024 * 1024,
                i == 2,
            )
            .await;
    }

    if let Some(stats) = monitor.get_script_stats(slow_script).await {
        let warnings = stats.check_performance_warnings();
        println!("警告數量: {}", warnings.len());
        for warning in warnings {
            println!("警告: {}", warning);
        }
    }

    println!("測試句柄功能...");
    let handle = monitor.get_handle();
    handle
        .record_function_call(script_path, "handle_function")
        .await;
    handle.record_api_call(script_path, "handle_api").await;

    let brief_report = handle.generate_brief_report().await;
    println!("簡要報告: {}", brief_report);

    println!("性能監控測試完成!");
    Ok(())
}
