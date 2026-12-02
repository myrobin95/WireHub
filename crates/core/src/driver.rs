use crate::{Channel, DataType, Device, Project, Quality, Tag, Value};
use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::BTreeMap, sync::Arc, time::SystemTime};
use tokio::sync::mpsc;

pub struct DriverInfo {
    pub key: Cow<'static, str>,
    pub name: Cow<'static, str>,
    pub writable: bool,
    pub subscriptions: bool,
    pub parameters: &'static [ParameterDefinition],
}

pub struct ParameterDefinition {
    pub key: &'static str,
    pub description: &'static str,
    pub default: &'static str,
}

/// An individual point can fail while the transport and the other points stay healthy.
pub type TagRead = Result<Reading, TagReadError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDirection {
    Tx,
    Rx,
}

/// Receives complete transport frames synchronously. The bytes are only valid during the callback.
pub type FrameObserver = Arc<dyn Fn(FrameDirection, &[u8]) + Send + Sync>;

/// Optional metadata lets the editor prefill a valid configuration for a browsed point.
#[derive(Clone)]
pub struct BrowseEntry {
    pub address: String,
    pub name: Option<String>,
    pub data_type: Option<DataType>,
    /// Object names from the browse root to the variable's parent.
    pub group_path: Vec<String>,
}

impl From<String> for BrowseEntry {
    fn from(address: String) -> Self {
        Self {
            address,
            name: None,
            data_type: None,
            group_path: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TagReadError(pub String);

/// Signals a confirmed protocol rejection. Other write errors leave the outcome unknown.
#[derive(Debug)]
pub struct WriteRejected(pub String);

impl std::fmt::Display for WriteRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WriteRejected {}

#[derive(Serialize, Deserialize)]
pub struct Reading {
    pub value: Value,
    pub quality: Quality,
    pub source_timestamp: Option<SystemTime>,
}

/// Factories are shared. Each created session belongs to exactly one device task.
pub trait ProtocolDriver: Send + Sync {
    fn info(&self) -> DriverInfo;
    fn validate(&self, channel: &Channel, device: &Device) -> Result<()>;
    /// Validate constraints that involve more than one of this driver's devices.
    fn validate_project(&self, _project: &Project) -> Result<()> {
        Ok(())
    }
    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession>;
}

#[async_trait]
pub trait DriverSession: Send {
    /// Returns whether this session exposes complete frames for optional local diagnostics.
    fn set_frame_observer(&mut self, _observer: FrameObserver) -> bool {
        false
    }

    async fn connect(&mut self) -> Result<()>;
    async fn disconnect(&mut self) -> Result<()>;
    fn connected(&self) -> bool;
    fn diagnostics(&self) -> String;
    async fn browse(&mut self) -> Result<Vec<String>>;
    async fn browse_entries(&mut self) -> Result<Vec<BrowseEntry>> {
        Ok(self
            .browse()
            .await?
            .into_iter()
            .map(BrowseEntry::from)
            .collect())
    }
    /// Apply the request timeout per chunk rather than to an entire scan of the device.
    fn max_batch_size(&self) -> usize {
        usize::MAX
    }
    /// Return one reading per requested tag in request order. Missing items invalidate the batch.
    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>>;
    async fn write(&mut self, _tag: &Tag, _value: Value) -> Result<()> {
        Err(WriteRejected("此驱动为只读".into()).into())
    }
    /// Returns the IDs accepted for push updates. All other points continue to be polled.
    async fn subscribe(
        &mut self,
        _device: &Device,
        _updates: mpsc::Sender<(String, TagRead)>,
    ) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

#[derive(Default, Clone)]
pub struct DriverRegistry(BTreeMap<String, Arc<dyn ProtocolDriver>>);

impl DriverRegistry {
    pub fn register(&mut self, driver: impl ProtocolDriver + 'static) -> Result<()> {
        let key = driver.info().key;
        ensure!(!self.0.contains_key(key.as_ref()), "驱动已注册：{key}");
        self.0.insert(key.into_owned(), Arc::new(driver));
        Ok(())
    }

    pub fn drivers(&self) -> impl Iterator<Item = DriverInfo> + '_ {
        self.0.values().map(|driver| driver.info())
    }

    pub fn get(&self, key: &str) -> Result<&Arc<dyn ProtocolDriver>> {
        self.0
            .get(key)
            .ok_or_else(|| anyhow::anyhow!("缺少协议驱动：{key}"))
    }
}
