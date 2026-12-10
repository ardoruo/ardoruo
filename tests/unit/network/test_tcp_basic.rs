use std::net::SocketAddr;
use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_env_filter("info").init();

    info!("🚀 启动基本 TCP 测试服务器...");

    let addr: SocketAddr = "127.0.0.1:2593".parse()?;

    // 尝试绑定端口
    match TcpListener::bind(&addr).await {
        Ok(listener) => {
            info!("✅ 服务器已就绪，监听地址: {}", addr);

            // 持续接受连接
            loop {
                match listener.accept().await {
                    Ok((socket, addr)) => {
                        info!("📡 新连接来自: {}", addr);

                        // 发送测试响应
                        let response = b"Hello from ArdorUO!\n";
                        match socket.try_write(response) {
                            Ok(n) => {
                                info!("📤 发送了 {} 字节响应", n);
                            }
                            Err(e) => {
                                error!("❌ 发送响应失败: {}", e);
                            }
                        }

                        // 关闭连接
                        drop(socket);
                        info!("🔌 连接已关闭");
                    }
                    Err(e) => {
                        error!("❌ 接受连接时出错: {}", e);
                    }
                }
            }
        }
        Err(e) => {
            error!("❌ 绑定端口失败: {}", e);
            return Err(e.into());
        }
    }

    info!("👋 测试完成");
    Ok(())
}
