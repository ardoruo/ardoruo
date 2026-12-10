use crate::core::network_bridge::NetToEcsSender;
use crate::infra::config::ServerConfig;
use crate::network::session::ClientSession;
use crate::persistence::{AccountStore, EntityStore};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tracing::{error, info};

#[derive(Debug)]
pub struct ConnectionAcceptor {
    listener: TcpListener,
    account_store: Arc<dyn AccountStore>,
    entity_store: Option<Arc<dyn EntityStore>>,
    ecs_tx: Option<NetToEcsSender>,
    addr: SocketAddr,
    config: ServerConfig,
}

impl ConnectionAcceptor {
    pub async fn new(
        host: &str,
        port: u16,
        account_store: Arc<dyn AccountStore>,
        config: ServerConfig,
    ) -> io::Result<Self> {
        let addr = format!("{}:{}", host, port);
        let listener = TcpListener::bind(&addr).await?;
        let local_addr = listener.local_addr()?;

        info!("🚀 服務器已就緒，監聽地址: {}", local_addr);

        Ok(Self {
            listener,
            account_store,
            entity_store: None,
            ecs_tx: None,
            addr: local_addr,
            config,
        })
    }

    /// 注入實體持久化儲存
    pub fn with_entity_store(mut self, entity_store: Arc<dyn EntityStore>) -> Self {
        self.entity_store = Some(entity_store);
        self
    }

    /// 注入網路層 → ECS 有界命令發送端
    pub fn with_ecs_bridge(mut self, ecs_tx: NetToEcsSender) -> Self {
        self.ecs_tx = Some(ecs_tx);
        self
    }

    #[allow(dead_code)]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// 接受並派發單筆連入連線（適合與 `tokio::select!` 搭配監聽關機訊號）
    pub async fn accept_once(&self) -> io::Result<()> {
        match self.listener.accept().await {
            Ok((socket, addr)) => {
                info!("📡 收到新連接: {}", addr);
                self.handle_connection(socket, addr).await;
                Ok(())
            }
            Err(e) => {
                error!("⚠️ 接受連接失敗: {}", e);
                Err(e)
            }
        }
    }

    #[allow(dead_code)]
    pub async fn accept(&self) -> io::Result<()> {
        loop {
            let _ = self.accept_once().await;
        }
    }

    async fn handle_connection(&self, socket: TcpStream, addr: SocketAddr) {
        if let Err(e) = socket.set_nodelay(true) {
            error!("❌ 設置 TCP_NODELAY 失敗: {}", e);
            return;
        }

        info!("🔌 新客戶端連接: {}", addr);

        let account_store_ref = Arc::clone(&self.account_store);
        let config = self.config.clone();
        let mut session = ClientSession::new(socket, addr, account_store_ref, config);
        if let Some(entity_store) = &self.entity_store {
            session = session.with_entity_store(Arc::clone(entity_store));
        }
        if let Some(ecs_tx) = &self.ecs_tx {
            session = session.with_ecs_bridge(ecs_tx.clone());
        }

        tokio::spawn(async move {
            if let Err(e) = session.run().await {
                error!("❌ 會話錯誤 ({}): {}", addr, e);
            }
            info!("🔌 連接已斷開: {}", addr);
        });
    }
}
