mod nodes;
pub mod ua_client;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use opcua::{
    crypto::SecurityPolicy,
    nodes::AccessLevel,
    server::{
        ANONYMOUS_USER_TOKEN_ID, Limits, ServerBuilder, ServerEndpoint, ServerHandle,
        ServerUserToken,
        authenticator::{AuthManager, DefaultAuthenticator, Password, UserToken},
        node_manager::memory::InMemoryNodeManagerBuilder,
    },
    types::{Error, MessageSecurityMode, NodeId, UserTokenPolicy},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, RwLock},
};
use tokio::{net::TcpListener, task::JoinHandle};
use wirehub_core::{
    AcquisitionAccess, MAX_WRITE_BATCH, OpcUaConfig, OpcUaSecurity, Project, Sample, Value,
    WriteOutcome,
};

const ROOT_ENDPOINT_PATH: &str = "";
const READER: &str = "reader";
const OPERATOR: &str = "operator";

/// A snapshot view of acquisition, reachable from worker threads. Stopping acquisition retains the
/// last sample but gates every write before it can reach a device.
#[derive(Clone, Default)]
pub struct DataBridge(Arc<RwLock<BridgeState>>);

#[derive(Default)]
struct BridgeState {
    access: AcquisitionAccess,
    running: bool,
    stopped_at: Option<std::time::SystemTime>,
}

impl DataBridge {
    pub fn set_acquisition(&self, access: Option<AcquisitionAccess>) {
        let mut bridge = self.0.write().expect("OPC UA bridge lock");
        if bridge.running && access.is_none() {
            bridge.stopped_at = Some(std::time::SystemTime::now());
        }
        bridge.running = access.is_some();
        if let Some(access) = access {
            bridge.access = access;
        }
    }

    fn sample(&self, device: &str, tag: &str) -> (Option<Sample>, bool) {
        let bridge = self.0.read().expect("OPC UA bridge lock");
        let mut sample = bridge.access.sample(device, tag);
        if let (false, Some(sample), Some(stopped)) =
            (bridge.running, &mut sample, bridge.stopped_at)
        {
            sample.server_timestamp = stopped;
        }
        (sample, bridge.running)
    }

    fn enqueue_batch(
        &self,
        device: &str,
        entries: Vec<(String, Value)>,
    ) -> Result<tokio::sync::oneshot::Receiver<Vec<WriteOutcome>>> {
        let bridge = self.0.read().expect("OPC UA bridge lock");
        ensure!(bridge.running, "采集已停止");
        bridge.access.write_batch(device, entries)
    }
}

/// Credentials are supplied by the host process and never serialized to a project.
pub struct Credentials {
    pub reader: Option<String>,
    pub operator: Option<String>,
}

impl Credentials {
    pub fn from_environment() -> Self {
        Self {
            reader: std::env::var("WIREHUB_OPCUA_READER_PASSWORD").ok(),
            operator: std::env::var("WIREHUB_OPCUA_OPERATOR_PASSWORD").ok(),
        }
    }
}

struct Roles(DefaultAuthenticator);

#[async_trait]
impl AuthManager for Roles {
    async fn authenticate_anonymous_token(&self, endpoint: &ServerEndpoint) -> Result<(), Error> {
        self.0.authenticate_anonymous_token(endpoint).await
    }

    async fn authenticate_username_identity_token(
        &self,
        endpoint: &ServerEndpoint,
        username: &str,
        password: &Password,
    ) -> Result<UserToken, Error> {
        self.0
            .authenticate_username_identity_token(endpoint, username, password)
            .await
    }

    fn user_token_policies(&self, endpoint: &ServerEndpoint) -> Vec<UserTokenPolicy> {
        self.0.user_token_policies(endpoint)
    }

    fn effective_user_access_level(
        &self,
        user: &UserToken,
        mut level: AccessLevel,
        _: &NodeId,
    ) -> AccessLevel {
        if user.0 != OPERATOR {
            level.remove(AccessLevel::CURRENT_WRITE);
        }
        level
    }
}

pub struct Endpoint {
    handle: ServerHandle,
    task: JoinHandle<Result<(), String>>,
    url: String,
}

impl Endpoint {
    /// Binds the configured endpoint before reporting success and runs on the host Tokio runtime.
    pub async fn start(
        project: Project,
        bridge: DataBridge,
        pki: PathBuf,
        credentials: Credentials,
    ) -> Result<Self> {
        let config = project.opc_ua.clone().context("项目尚未配置 OPC UA")?;
        config.validate()?;
        let url = format!("opc.tcp://{}", config.endpoint);
        let discovery_url = url.clone();
        let host = match config.endpoint.ip() {
            std::net::IpAddr::V4(ip) => ip.to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
        };
        let mut tokens = BTreeMap::new();
        let endpoint = make_endpoint(&config, credentials, &mut tokens)?;
        let socket = TcpListener::bind(config.endpoint)
            .await
            .context("无法绑定 OPC UA 地址")?;
        let secure = config.security == OpcUaSecurity::SignAndEncrypt;
        let mut limits = Limits {
            max_sessions: 16,
            ..Limits::default()
        };
        limits.subscriptions.max_subscriptions_per_session = 8;
        limits.subscriptions.max_monitored_items_per_sub = 2048;
        limits.subscriptions.max_monitored_item_queue_size = 16;
        limits.subscriptions.max_queued_notifications = 4096;
        limits.subscriptions.min_sampling_interval_ms = 100.;
        limits.subscriptions.min_publishing_interval_ms = 100.;
        limits.operational.max_nodes_per_write = MAX_WRITE_BATCH;

        let (server, handle) = tokio::task::spawn_blocking(move || {
            let mut builder = ServerBuilder::new()
                .application_name("WireHub")
                .application_uri(format!("urn:wirehub:server:{}", config.namespace_id))
                .product_uri("urn:wirehub")
                .host(host)
                .port(config.endpoint.port())
                .discovery_urls(vec![discovery_url])
                .default_endpoint("wirehub")
                .add_endpoint("wirehub", endpoint)
                .pki_dir(pki)
                .create_sample_keypair(secure)
                .trust_client_certs(false)
                .check_cert_time(true)
                .limits(limits)
                .max_timeout_ms(30_000)
                .with_node_manager(InMemoryNodeManagerBuilder::new(nodes::Builder {
                    project,
                    config,
                    bridge,
                }));
            for (name, token) in &tokens {
                builder = builder.add_user_token(name.clone(), token.clone());
            }
            builder
                .with_authenticator(Arc::new(Roles(DefaultAuthenticator::new(tokens))))
                .build()
        })
        .await
        .context("OPC UA 初始化任务异常")?
        .map_err(anyhow::Error::msg)?;
        let task = tokio::spawn(server.run_with(socket));
        Ok(Self { handle, task, url })
    }

    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.handle.cancel();
        (&mut self.task)
            .await
            .context("OPC UA 服务任务异常")?
            .map_err(anyhow::Error::msg)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.handle.cancel();
    }
}

/// Adds one explicitly approved public certificate and clears its previous rejection.
pub fn trust_client_certificate(pki: &std::path::Path, source: &std::path::Path) -> Result<String> {
    use opcua::crypto::CertificateStore;
    use std::{
        fs::File,
        io::{Read, Write},
        path::{Component, Path},
    };

    let mut input = File::open(source)?.take(65_537);
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65_536, "证书超过 64 KiB");
    let store = pki.join("trusted");
    std::fs::create_dir_all(&store)?;
    let mut staged = tempfile::Builder::new()
        .suffix(".der")
        .tempfile_in(&store)?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    let certificate = CertificateStore::read_cert(staged.path()).map_err(anyhow::Error::msg)?;
    let filename = CertificateStore::cert_file_name(&certificate);
    ensure!(
        !filename.contains(['/', '\\', ':'])
            && matches!(
                Path::new(&filename)
                    .components()
                    .collect::<Vec<_>>()
                    .as_slice(),
                [Component::Normal(_)]
            ),
        "证书 CN 不能用于本地文件名"
    );
    let destination = store.join(&filename);
    if !destination.exists() {
        staged.persist_noclobber(destination)?;
    }
    // The protocol library checks rejected certificates before trusted ones. Promote only the
    // exact approved fingerprint, leaving all other rejected certificates in place.
    match std::fs::remove_file(pki.join("rejected").join(&filename)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).context("证书已加入信任列表，但无法清理相同证书的拒绝记录");
        }
    }
    Ok(filename)
}

fn make_endpoint(
    config: &OpcUaConfig,
    credentials: Credentials,
    tokens: &mut BTreeMap<String, ServerUserToken>,
) -> Result<ServerEndpoint> {
    if config.security == OpcUaSecurity::LocalReadOnly {
        return Ok(ServerEndpoint::new_none(
            ROOT_ENDPOINT_PATH,
            &[ANONYMOUS_USER_TOKEN_ID.to_owned()],
        ));
    }
    for (user, password) in [
        (READER, credentials.reader),
        (OPERATOR, credentials.operator),
    ] {
        if let Some(password) = password {
            ensure!(!password.trim().is_empty(), "OPC UA 账号 {user} 的口令为空");
            tokens.insert(
                user.to_owned(),
                ServerUserToken::user_pass(user, password.as_str()),
            );
        }
    }
    ensure!(
        !tokens.is_empty(),
        "安全模式需要配置 OPC UA 读者或操作员口令"
    );
    Ok(ServerEndpoint::new(
        ROOT_ENDPOINT_PATH,
        SecurityPolicy::Basic256Sha256,
        MessageSecurityMode::SignAndEncrypt,
        &tokens.keys().cloned().collect::<Vec<_>>(),
    ))
}
