use crate::LinearScaling;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    net::SocketAddr,
    path::Path,
    time::SystemTime,
};

pub type Parameters = BTreeMap<String, serde_json::Value>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum DataType {
    Bool,
    Int16,
    UInt16,
    Int32,
    UInt32,
    Int64,
    UInt64,
    Float,
    Double,
    String,
    ByteArray,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Bool(bool),
    Int16(i16),
    UInt16(u16),
    Int32(i32),
    UInt32(u32),
    Int64(i64),
    UInt64(u64),
    Float(f32),
    Double(f64),
    String(String),
    ByteArray(Vec<u8>),
}

impl Value {
    /// Parse values supported by the field drivers, rejecting ambiguous or non-finite inputs.
    pub fn parse_scalar(kind: DataType, input: &str) -> Result<Self> {
        let input = input.trim();
        let value = match kind {
            DataType::Bool => match input.to_ascii_lowercase().as_str() {
                "true" | "1" => Self::Bool(true),
                "false" | "0" => Self::Bool(false),
                _ => anyhow::bail!("请输入 true、false、1 或 0"),
            },
            DataType::Int16 => Self::Int16(input.parse()?),
            DataType::UInt16 => Self::UInt16(input.parse()?),
            DataType::Int32 => Self::Int32(input.parse()?),
            DataType::UInt32 => Self::UInt32(input.parse()?),
            DataType::Int64 => Self::Int64(input.parse()?),
            DataType::UInt64 => Self::UInt64(input.parse()?),
            DataType::Float => {
                let number: f32 = input.parse()?;
                ensure!(number.is_finite(), "请输入有限数值");
                Self::Float(number)
            }
            DataType::Double => {
                let number: f64 = input.parse()?;
                ensure!(number.is_finite(), "请输入有限数值");
                Self::Double(number)
            }
            DataType::String | DataType::ByteArray => anyhow::bail!("设备写入暂不支持此类型"),
        };
        Ok(value)
    }

    pub fn data_type(&self) -> DataType {
        match self {
            Self::Bool(_) => DataType::Bool,
            Self::Int16(_) => DataType::Int16,
            Self::UInt16(_) => DataType::UInt16,
            Self::Int32(_) => DataType::Int32,
            Self::UInt32(_) => DataType::UInt32,
            Self::Int64(_) => DataType::Int64,
            Self::UInt64(_) => DataType::UInt64,
            Self::Float(_) => DataType::Float,
            Self::Double(_) => DataType::Double,
            Self::String(_) => DataType::String,
            Self::ByteArray(_) => DataType::ByteArray,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Float(v) => write!(f, "{v:.2}"),
            Self::Double(v) => write!(f, "{v:.2}"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::Int16(v) => write!(f, "{v}"),
            Self::UInt16(v) => write!(f, "{v}"),
            Self::Int32(v) => write!(f, "{v}"),
            Self::UInt32(v) => write!(f, "{v}"),
            Self::Int64(v) => write!(f, "{v}"),
            Self::UInt64(v) => write!(f, "{v}"),
            Self::String(v) => write!(f, "{v}"),
            Self::ByteArray(v) => write!(f, "{v:02X?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Good,
    Uncertain,
    Bad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusCode {
    Waiting,
    Ok,
    CommunicationError,
    InvalidData,
    DeviceError,
    Stopped,
}

/// Source time belongs to the device or driver; server time records cache acceptance.
#[derive(Clone, Debug)]
pub struct Sample {
    /// Engineering value when scaling is configured, otherwise the device value.
    pub value: Option<Value>,
    /// Last valid device value for a scaled Tag. Unscaled points use `value` directly.
    pub raw_value: Option<Value>,
    pub quality: Quality,
    pub status: StatusCode,
    pub source_timestamp: Option<SystemTime>,
    pub server_timestamp: SystemTime,
    pub diagnostic: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tag {
    pub id: String,
    pub name: String,
    pub address: String,
    pub data_type: DataType,
    pub access: Access,
    /// None inherits the device scan period.
    pub scan_ms: Option<u64>,
    pub unit: String,
    pub description: String,
    /// Host-side conversion only. The driver always reads and writes `data_type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaling: Option<LinearScaling>,
}

impl Tag {
    pub fn new(name: String, address: String, data_type: DataType, access: Access) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            address,
            data_type,
            access,
            scan_ms: None,
            unit: String::new(),
            description: String::new(),
            scaling: None,
        }
    }

    pub fn published_data_type(&self) -> DataType {
        self.scaling
            .map_or(self.data_type, |scaling| scaling.output_type)
    }

    /// Resolves an operator-facing value to the exact type used by this Tag's driver.
    pub fn device_write_value(&self, value: Value) -> Result<Value> {
        ensure!(
            value.data_type() == self.published_data_type() && value.is_finite(),
            "写入值类型不匹配或不是有限数值"
        );
        match self.scaling {
            Some(scaling) => scaling.device_value(&value, self.data_type),
            None => Ok(value),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TagGroup {
    pub name: String,
    pub tags: Vec<Tag>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanMode {
    #[default]
    Periodic,
    DemandOnly,
}

impl ScanMode {
    pub fn is_periodic(&self) -> bool {
        *self == Self::Periodic
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub address: String,
    pub parameters: Parameters,
    pub scan_ms: u64,
    /// Host scheduling policy. Older project files use periodic collection.
    #[serde(default, skip_serializing_if = "ScanMode::is_periodic")]
    pub scan_mode: ScanMode,
    pub groups: Vec<TagGroup>,
}

impl Device {
    /// Insert a point into the named group, replacing the same ID anywhere in this device.
    pub fn put_tag(&mut self, group: &str, tag: Tag) {
        if let Some(existing) = self
            .groups
            .iter_mut()
            .find(|existing| existing.name == group)
            .and_then(|existing| existing.tags.iter_mut().find(|point| point.id == tag.id))
        {
            *existing = tag;
            return;
        }
        for existing in &mut self.groups {
            existing.tags.retain(|point| point.id != tag.id);
        }
        if let Some(existing) = self
            .groups
            .iter_mut()
            .find(|existing| existing.name == group)
        {
            existing.tags.push(tag);
        } else {
            self.groups.push(TagGroup {
                name: group.to_owned(),
                tags: vec![tag],
            });
        }
    }

    pub fn tags(&self) -> impl Iterator<Item = &Tag> {
        self.groups.iter().flat_map(|group| &group.tags)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Channel {
    pub name: String,
    /// Registry key identifies the protocol implementation.
    pub driver: String,
    pub parameters: Parameters,
    pub timeout_ms: u64,
    pub reconnect_ms: u64,
    /// Optional scheduler policy shared by devices on this channel; state is per device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_backoff: Option<OfflineBackoff>,
    pub devices: Vec<Device>,
}

impl Channel {
    /// Counts consecutive session failures since the device last answered a request.
    pub fn reconnect_delay_ms(&self, consecutive_failures: u32) -> u64 {
        let Some(policy) = self.offline_backoff else {
            return self.reconnect_ms;
        };
        if consecutive_failures < policy.after_failures {
            return self.reconnect_ms;
        }
        let exponent = consecutive_failures
            .saturating_sub(policy.after_failures)
            .saturating_add(1);
        let multiplier = 1_u64.checked_shl(exponent).unwrap_or(u64::MAX);
        self.reconnect_ms
            .saturating_mul(multiplier)
            .min(policy.max_delay_ms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfflineBackoff {
    /// Failure count at which the base reconnect interval first doubles.
    pub after_failures: u32,
    /// Maximum delay between attempts in milliseconds.
    pub max_delay_ms: u64,
}

impl OfflineBackoff {
    pub fn validate(self, reconnect_ms: u64) -> Result<()> {
        ensure!(self.after_failures > 0, "退避起始失败次数必须大于 0");
        ensure!(
            valid_period(self.max_delay_ms) && self.max_delay_ms >= reconnect_ms,
            "最长重连间隔必须大于等于重连间隔，且不超过 86400000 ms"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpcUaConfig {
    pub endpoint: SocketAddr,
    /// Stable namespace identity. Project renames and save-as keep existing NodeIds.
    pub namespace_id: uuid::Uuid,
    pub security: OpcUaSecurity,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub publish_diagnostics: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum OpcUaSecurity {
    LocalReadOnly,
    SignAndEncrypt,
}

impl Default for OpcUaConfig {
    fn default() -> Self {
        Self {
            endpoint: SocketAddr::from(([127, 0, 0, 1], 4840)),
            namespace_id: uuid::Uuid::new_v4(),
            security: OpcUaSecurity::LocalReadOnly,
            publish_diagnostics: false,
        }
    }
}

impl OpcUaConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.endpoint.port() != 0 && !self.endpoint.ip().is_unspecified(),
            "OPC UA 需要明确的本机 IP 和非零端口"
        );
        if self.security == OpcUaSecurity::LocalReadOnly {
            ensure!(
                self.endpoint.ip().is_loopback(),
                "本机只读模式仅允许回环地址"
            );
        }
        ensure!(!self.namespace_id.is_nil(), "OPC UA 命名空间标识不能为空");
        Ok(())
    }

    pub fn namespace_uri(&self) -> String {
        format!("urn:wirehub:project:{}", self.namespace_id)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub client_id: String,
    pub topic_prefix: String,
    pub publish_interval_ms: u64,
    pub username: Option<String>,
    /// Name of the environment variable resolved when the publisher starts.
    pub password_env: Option<String>,
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: "localhost".to_owned(),
            port: 8883,
            tls: true,
            client_id: "wirehub".to_owned(),
            topic_prefix: "wirehub/v1".to_owned(),
            publish_interval_ms: 1_000,
            username: None,
            password_env: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub format_version: u32,
    pub name: String,
    pub channels: Vec<Channel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opc_ua: Option<OpcUaConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt: Option<MqttConfig>,
}

impl Project {
    pub fn empty(name: impl Into<String>) -> Self {
        Self {
            format_version: 1,
            name: name.into(),
            channels: Vec::new(),
            opc_ua: None,
            mqtt: None,
        }
    }

    pub fn validate(&self, registry: &crate::DriverRegistry) -> Result<()> {
        ensure!(
            self.format_version == 1,
            "不支持项目格式版本 {}",
            self.format_version
        );
        ensure!(!self.name.trim().is_empty(), "项目名称不能为空");
        if let Some(config) = &self.opc_ua {
            config.validate()?;
        }
        let mut device_ids = HashSet::new();
        let mut tag_ids = HashSet::new();
        let mut drivers = BTreeMap::new();
        for channel in &self.channels {
            let driver = registry.get(&channel.driver)?;
            drivers.insert(channel.driver.as_str(), driver);
            ensure!(!channel.name.trim().is_empty(), "通道名称不能为空");
            ensure!(
                valid_period(channel.timeout_ms) && valid_period(channel.reconnect_ms),
                "超时或重试间隔无效"
            );
            if let Some(backoff) = channel.offline_backoff {
                backoff
                    .validate(channel.reconnect_ms)
                    .with_context(|| format!("通道 {} 的离线重连配置无效", channel.name))?;
            }
            for device in &channel.devices {
                ensure!(
                    !device.id.is_empty() && device_ids.insert(&device.id),
                    "设备 ID 为空或重复"
                );
                ensure!(
                    !device.name.trim().is_empty() && valid_period(device.scan_ms),
                    "设备名称或扫描周期无效"
                );
                for tag in device.tags() {
                    ensure!(
                        !tag.id.is_empty() && tag_ids.insert(&tag.id),
                        "Tag ID 为空或重复"
                    );
                    ensure!(
                        !tag.name.trim().is_empty()
                            && valid_period(tag.scan_ms.unwrap_or(device.scan_ms)),
                        "Tag 名称或周期无效"
                    );
                    if let Some(scaling) = tag.scaling {
                        scaling
                            .validate(tag.data_type)
                            .with_context(|| format!("Tag {} 的工程量换算无效", tag.name))?;
                    }
                }
                driver
                    .validate(channel, device)
                    .with_context(|| format!("通道 {} / 设备 {}", channel.name, device.name))?;
            }
        }
        for driver in drivers.into_values() {
            driver.validate_project(self)?;
        }
        Ok(())
    }

    pub fn load(path: &Path, registry: &crate::DriverRegistry) -> Result<Self> {
        let project: Self = serde_json::from_reader(std::io::BufReader::new(File::open(path)?))
            .context("项目 JSON 无法解析")?;
        project.validate(registry)?;
        Ok(project)
    }

    /// Replace only after serialization and flushing have succeeded on the same volume.
    pub fn save(&self, path: &Path, registry: &crate::DriverRegistry) -> Result<()> {
        self.validate(registry)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temporary = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(temporary.as_file(), self)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path)?;
        Ok(())
    }
}

fn valid_period(ms: u64) -> bool {
    (10..=86_400_000).contains(&ms)
}
