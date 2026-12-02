mod addresses;
mod subscriptions;

use crate::nodes::{from_variant, to_variant};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use opcua::{
    client::{Client, ClientBuilder, IdentityToken, Session},
    crypto::SecurityPolicy,
    types::{
        AttributeId, DataValue, MessageSecurityMode, NamespaceMap, ReadValueId, StatusCode,
        TimestampsToReturn, UserTokenType, WriteValue,
    },
};
use std::{net::IpAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle};
use url::{Host, Url};
use wirehub_core::{
    Access, BrowseEntry, Channel, Device, DriverInfo, DriverSession, ParameterDefinition,
    ProtocolDriver, Quality, Reading, Tag, TagRead, TagReadError, Value, WriteRejected,
};

use addresses::NodeAddress;

const DRIVER: &str = "opc-ua-client";
const BATCH_LIMIT: usize = 64;
const PARAMETERS: &[ParameterDefinition] = &[
    ParameterDefinition {
        key: "security",
        description: "secure 或 local-read-only",
        default: "secure",
    },
    ParameterDefinition {
        key: "security_policy",
        description: "签名加密策略：Basic256Sha256、Aes128Sha256RsaOaep 或 Aes256Sha256RsaPss",
        default: "Basic256Sha256",
    },
    ParameterDefinition {
        key: "username",
        description: "可选 OPC UA 用户名",
        default: "",
    },
    ParameterDefinition {
        key: "password_env",
        description: "口令的环境变量名",
        default: "",
    },
    ParameterDefinition {
        key: "pki_dir",
        description: "绝对路径的客户端 PKI 目录",
        default: "",
    },
    ParameterDefinition {
        key: "subscribe",
        description: "使用 OPC UA 原生订阅",
        default: "true",
    },
    ParameterDefinition {
        key: "deadband",
        description: "数值监控项的绝对死区（设备原始值单位，0 表示关闭）",
        default: "0",
    },
];

#[derive(Default)]
pub struct OpcUaClient;

impl ProtocolDriver for OpcUaClient {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: DRIVER.into(),
            name: "OPC UA Client".into(),
            writable: true,
            subscriptions: true,
            parameters: PARAMETERS,
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        let settings = Settings::parse(channel, device)?;
        for tag in device.tags() {
            tag.address
                .parse::<NodeAddress>()
                .with_context(|| format!("Tag {} 的节点地址无效", tag.name))?;
            ensure!(
                settings.secure || tag.access == Access::ReadOnly,
                "本机调试端点的 Tag 必须为只读"
            );
        }
        Ok(())
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(ClientSession {
            settings: Settings::parse(channel, device),
            live: None,
            summary: "OPC UA Client 未连接".into(),
            pump: None,
        })
    }
}

struct Settings {
    url: Url,
    secure: bool,
    security_policy: SecurityPolicy,
    identity: Option<(String, String)>,
    pki: Option<PathBuf>,
    subscribe: bool,
    deadband: f64,
    timeout: Duration,
}

impl Settings {
    fn parse(channel: &Channel, device: &Device) -> Result<Self> {
        ensure!(
            channel.parameters.is_empty(),
            "OPC UA Client 通道无需额外参数"
        );
        ensure!(
            device
                .parameters
                .keys()
                .all(|key| PARAMETERS.iter().any(|parameter| parameter.key == key)),
            "未知 OPC UA Client 设备参数"
        );
        let url = Url::parse(&device.address).context("请输入完整的 opc.tcp:// 地址")?;
        ensure!(
            url.scheme() == "opc.tcp"
                && url.host().is_some()
                && url.port().is_some_and(|port| port != 0)
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "端点应包含 opc.tcp://主机:端口，可附带服务器提供的路径，账号信息单独配置"
        );
        let text_parameter = |key: &str| -> Result<Option<&str>> {
            match device.parameters.get(key) {
                Some(value) => Ok(Some(
                    value.as_str().with_context(|| format!("{key} 应为文本"))?,
                )),
                None => Ok(None),
            }
        };
        let secure = match text_parameter("security")?.unwrap_or("secure") {
            "secure" => true,
            "local-read-only" => false,
            _ => anyhow::bail!("security 应为 secure 或 local-read-only"),
        };
        let security_policy = match text_parameter("security_policy")?.unwrap_or("Basic256Sha256") {
            "Basic256Sha256" => SecurityPolicy::Basic256Sha256,
            "Aes128Sha256RsaOaep" => SecurityPolicy::Aes128Sha256RsaOaep,
            "Aes256Sha256RsaPss" => SecurityPolicy::Aes256Sha256RsaPss,
            _ => anyhow::bail!(
                "security_policy 应为 Basic256Sha256、Aes128Sha256RsaOaep 或 Aes256Sha256RsaPss"
            ),
        };
        if !secure {
            // For the non-standard opc.tcp scheme, the URL library can report IPs as domains.
            let is_loopback = match url.host() {
                Some(Host::Ipv4(address)) => address.is_loopback(),
                Some(Host::Ipv6(address)) => address.is_loopback(),
                Some(Host::Domain(address)) => {
                    address.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
                }
                None => false,
            };
            ensure!(is_loopback, "本机只读模式只允许数字回环 IP");
        }
        let username = text_parameter("username")?.filter(|value| !value.is_empty());
        let password_env = text_parameter("password_env")?.filter(|value| !value.is_empty());
        let identity = match (username, password_env) {
            (None, None) => None,
            (Some(username), Some(key)) if secure => {
                ensure!(
                    key.bytes()
                        .next()
                        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                        && key
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
                    "口令环境变量名无效"
                );
                Some((username.to_owned(), key.to_owned()))
            }
            _ => anyhow::bail!("账号认证需要签名加密，并同时设置用户名和口令环境变量"),
        };
        let pki = text_parameter("pki_dir")?
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        ensure!(
            pki.as_ref().is_none_or(|path| path.is_absolute()),
            "PKI 目录必须使用绝对路径"
        );
        let subscribe = match device.parameters.get("subscribe") {
            Some(value) => value.as_bool().context("subscribe 应为布尔值")?,
            None => true,
        };
        let deadband = match device.parameters.get("deadband") {
            Some(value) => value.as_f64().context("deadband 应为有限非负数值")?,
            None => 0.,
        };
        ensure!(
            deadband.is_finite() && deadband >= 0.,
            "deadband 应为有限非负数值"
        );
        Ok(Self {
            url,
            secure,
            security_policy,
            identity,
            pki,
            subscribe,
            deadband,
            timeout: Duration::from_millis(channel.timeout_ms),
        })
    }
}

/// The default identity and trust store belong to the user, independently of the project file.
pub fn default_pki() -> Result<PathBuf> {
    let directory = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .context("无法确定本机 OPC UA Client 证书目录")?;
    Ok(directory.join("WireHub").join("opcua-client").join("pki"))
}

struct ClientSession {
    settings: Result<Settings>,
    live: Option<Live>,
    summary: String,
    pump: Option<subscriptions::Pump>,
}

/// Generate the public certificate before connecting so operators can exchange trust in advance.
pub async fn prepare_pki(pki: PathBuf) -> Result<()> {
    build_client(pki, true, Duration::from_secs(5)).await?;
    Ok(())
}

async fn build_client(pki: PathBuf, secure: bool, timeout: Duration) -> Result<Client> {
    // A timed-out attempt must not leave a queue of blocking key generators behind it.
    static KEY_INITIALIZATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let key_guard = if secure {
        Some(KEY_INITIALIZATION.lock().await)
    } else {
        None
    };
    tracing::debug!(secure, "初始化 OPC UA Client PKI");
    tokio::task::spawn_blocking(move || {
        let _key_guard = key_guard;
        let client = ClientBuilder::new()
            .application_name("WireHub OPC UA Client")
            .application_uri("urn:wirehub:opc-ua:client")
            .pki_dir(&pki)
            .create_sample_keypair(secure)
            .trust_server_certs(false)
            .verify_server_certs(true)
            .request_timeout(timeout)
            .session_retry_limit(0)
            .client()
            .map_err(|errors| anyhow::anyhow!("OPC UA Client 初始化失败：{errors:?}"))?;
        if secure {
            ensure!(
                pki.join("own/cert.der").is_file() && pki.join("private/private.pem").is_file(),
                "缺少 OPC UA Client 证书或私钥"
            );
        }
        Ok(client)
    })
    .await?
}

struct Live {
    session: Arc<Session>,
    task: JoinHandle<StatusCode>,
    namespaces: NamespaceMap,
}

impl Drop for Live {
    fn drop(&mut self) {
        // The engine owns reconnect. Aborting this loop on cancellation leaves no old session
        // able to deliver notifications after a new acquisition attempt has started.
        self.task.abort();
    }
}

impl ClientSession {
    fn live(&self) -> Result<&Live> {
        self.live
            .as_ref()
            .filter(|live| !live.task.is_finished())
            .context("OPC UA 会话未连接")
    }
}

#[async_trait]
impl DriverSession for ClientSession {
    async fn connect(&mut self) -> Result<()> {
        let settings = self
            .settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let (mode, policy) = if settings.secure {
            (
                MessageSecurityMode::SignAndEncrypt,
                settings.security_policy,
            )
        } else {
            (MessageSecurityMode::None, SecurityPolicy::None)
        };
        let (identity, token_type) = match &settings.identity {
            Some((username, key)) => {
                let password =
                    std::env::var(key).with_context(|| format!("未设置口令环境变量 {key}"))?;
                ensure!(!password.is_empty(), "口令环境变量 {key} 为空");
                (
                    IdentityToken::new_user_name(username, &password),
                    UserTokenType::UserName,
                )
            }
            None => (IdentityToken::Anonymous, UserTokenType::Anonymous),
        };
        let pki = settings.pki.clone().map_or_else(default_pki, Ok)?;
        let secure = settings.secure;
        let mut client = build_client(pki, secure, settings.timeout).await?;

        let url = settings.url.as_str();
        tracing::debug!(%url, "获取 OPC UA Server 端点");
        let mut candidate = client
            .get_server_endpoints_from_url(url)
            .await?
            .into_iter()
            .find(|endpoint| {
                endpoint.security_mode == mode
                    && endpoint.security_policy_uri.as_ref() == policy.to_uri()
                    && endpoint
                        .user_identity_tokens
                        .as_ref()
                        .is_some_and(|tokens| {
                            tokens.iter().any(|token| token.token_type == token_type)
                        })
                    && Url::parse(endpoint.endpoint_url.as_ref()).is_ok_and(|advertised| {
                        advertised.path().trim_end_matches('/')
                            == settings.url.path().trim_end_matches('/')
                    })
            })
            .context("未找到匹配端点路径、安全模式和认证方式的 OPC UA 服务")?;
        // Discovery cannot redirect acquisition or credentials to another host.
        candidate.endpoint_url = url.into();
        tracing::debug!(%url, "连接指定的 OPC UA Server 端点");
        let (session, event_loop) = client.connect_to_endpoint_directly(candidate, identity)?;
        self.live = Some(Live {
            session,
            task: event_loop.spawn(),
            namespaces: NamespaceMap::new(),
        });
        let live = self.live.as_mut().context("无法建立 OPC UA 会话")?;
        tokio::select! {
            biased;
            outcome = &mut live.task => {
                let status = outcome.unwrap_or(StatusCode::BadCommunicationError);
                anyhow::bail!("OPC UA 握手失败：{status}");
            }
            connected = live.session.wait_for_connection() => {
                ensure!(connected, "OPC UA 握手未完成，检查端点、账号及双向证书信任");
            }
        }
        live.namespaces = live.session.read_namespace_array().await?;
        self.summary = if secure {
            format!("OPC UA Client · {url} · 签名加密 ({})", policy.to_str())
        } else {
            format!("OPC UA Client · {url} · 本机只读")
        };
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.pump.take();
        if let Some(live) = self.live.take()
            && !live.task.is_finished()
        {
            live.session.disconnect().await?;
        }
        Ok(())
    }

    fn connected(&self) -> bool {
        self.live().is_ok()
    }

    fn diagnostics(&self) -> String {
        self.summary.clone()
    }

    async fn browse(&mut self) -> Result<Vec<String>> {
        Ok(self
            .browse_entries()
            .await?
            .into_iter()
            .map(|entry| entry.address)
            .collect())
    }

    async fn browse_entries(&mut self) -> Result<Vec<BrowseEntry>> {
        let live = self.live()?;
        addresses::browse(&live.session, &live.namespaces).await
    }

    fn max_batch_size(&self) -> usize {
        BATCH_LIMIT
    }

    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let live = self.live()?;
        let nodes: Vec<_> = tags
            .iter()
            .map(|tag| addresses::resolve(tag, &live.namespaces))
            .collect();
        let requests: Vec<_> = nodes
            .iter()
            .filter_map(|node| node.as_ref().ok().cloned().map(ReadValueId::from))
            .collect();
        let mut values = if requests.is_empty() {
            Vec::new()
        } else {
            live.session
                .read(&requests, TimestampsToReturn::Both, 0.)
                .await?
        }
        .into_iter();
        let mut readings = Vec::with_capacity(tags.len());
        for (node, tag) in nodes.into_iter().zip(tags) {
            readings.push(match node {
                Ok(_) => read_value(
                    values.next().context("OPC UA 服务器返回的点数不足")?,
                    tag.data_type,
                ),
                Err(error) => Err(TagReadError(error.to_string())),
            });
        }
        ensure!(values.next().is_none(), "OPC UA 服务器返回的点数超出请求");
        Ok(readings)
    }

    async fn write(&mut self, tag: &Tag, value: Value) -> Result<()> {
        if !self.settings.as_ref().is_ok_and(|settings| settings.secure)
            || tag.access != Access::ReadWrite
            || tag.data_type != value.data_type()
            || !value.is_finite()
        {
            return Err(WriteRejected("端点、点位权限或数据类型不允许写入".into()).into());
        }
        let live = self.live()?;
        let node = addresses::resolve(tag, &live.namespaces)
            .map_err(|error| WriteRejected(error.to_string()))?;
        let operation = WriteValue {
            node_id: node,
            attribute_id: AttributeId::Value as u32,
            value: DataValue {
                value: Some(to_variant(value)),
                ..Default::default()
            },
            ..Default::default()
        };
        let results = live.session.write(&[operation]).await?;
        ensure!(results.len() == 1, "OPC UA 写回执数量无效");
        let status = results[0];
        if status.is_good() {
            return Ok(());
        }
        let reason = format!("OPC UA 写入回执：{status}");
        match status {
            StatusCode::BadUserAccessDenied
            | StatusCode::BadNotWritable
            | StatusCode::BadWriteNotSupported
            | StatusCode::BadAttributeIdInvalid
            | StatusCode::BadNodeIdUnknown
            | StatusCode::BadTypeMismatch
            | StatusCode::BadOutOfRange => Err(WriteRejected(reason).into()),
            // A gateway may fail after forwarding the request. Leave the outcome unknown.
            _ => anyhow::bail!("{reason}"),
        }
    }

    async fn subscribe(
        &mut self,
        device: &Device,
        updates: mpsc::Sender<(String, TagRead)>,
    ) -> Result<Vec<String>> {
        let Some(settings) = self
            .settings
            .as_ref()
            .ok()
            .filter(|settings| settings.subscribe)
        else {
            return Ok(Vec::new());
        };
        let (accepted, pump) =
            subscriptions::subscribe(self.live()?, device, settings.deadband, updates).await?;
        self.pump = pump;
        if !accepted.is_empty() {
            self.summary
                .push_str(&format!(" · {} 点订阅", accepted.len()));
        }
        Ok(accepted)
    }
}

fn read_value(received: DataValue, data_type: wirehub_core::DataType) -> TagRead {
    let status = received.status.unwrap_or(StatusCode::Good);
    if status.is_bad() {
        return Err(TagReadError(format!("OPC UA 服务器返回 {status}")));
    }
    let value = received
        .value
        .and_then(from_variant)
        .filter(|value| value.data_type() == data_type && value.is_finite())
        .ok_or_else(|| TagReadError("OPC UA 节点值为空、非标量或与配置类型不一致".into()))?;
    Ok(Reading {
        value,
        quality: if status.is_good() {
            Quality::Good
        } else {
            Quality::Uncertain
        },
        source_timestamp: received
            .source_timestamp
            .map(|timestamp| timestamp.as_chrono().into()),
    })
}
