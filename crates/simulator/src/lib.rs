use anyhow::{Result, ensure};
use async_trait::async_trait;
use std::time::{Instant, SystemTime};
use wirehub_core::*;

/// A fixed, read-only data source provided by every local simulator device.
pub struct SimulatorPoint {
    pub address: &'static str,
    pub name: &'static str,
    pub data_type: DataType,
    pub unit: &'static str,
    pub description: &'static str,
}

pub const POINTS: [SimulatorPoint; 4] = [
    SimulatorPoint {
        address: "temperature",
        name: "出口温度",
        data_type: DataType::Double,
        unit: "°C",
        description: "模拟换热回路的出口温度",
    },
    SimulatorPoint {
        address: "pressure",
        name: "管线压力",
        data_type: DataType::Double,
        unit: "bar",
        description: "模拟供水管路压力",
    },
    SimulatorPoint {
        address: "cycles",
        name: "循环计数",
        data_type: DataType::UInt32,
        unit: "次",
        description: "本次连接以来的采集节拍",
    },
    SimulatorPoint {
        address: "valve",
        name: "阀门反馈",
        data_type: DataType::Bool,
        unit: "",
        description: "每两秒切换一次的阀位反馈",
    },
];

pub struct Simulator;

impl ProtocolDriver for Simulator {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "simulator".into(),
            name: "Simulator".into(),
            writable: false,
            subscriptions: false,
            parameters: &[],
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        ensure!(
            channel.parameters.is_empty() && device.parameters.is_empty(),
            "模拟驱动无需通信参数"
        );
        for tag in device.tags() {
            ensure!(
                POINTS
                    .iter()
                    .any(|point| point.address == tag.address && point.data_type == tag.data_type),
                "不支持的模拟地址或类型：{}",
                tag.address
            );
            ensure!(tag.access == Access::ReadOnly, "模拟点为只读：{}", tag.name);
        }
        Ok(())
    }

    fn session(&self, _: &Channel, _: &Device) -> Box<dyn DriverSession> {
        Box::new(SimulatorSession { started: None })
    }
}

struct SimulatorSession {
    started: Option<Instant>,
}

#[async_trait]
impl DriverSession for SimulatorSession {
    async fn connect(&mut self) -> Result<()> {
        self.started = Some(Instant::now());
        Ok(())
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.started = None;
        Ok(())
    }
    fn connected(&self) -> bool {
        self.started.is_some()
    }
    fn diagnostics(&self) -> String {
        "本地模拟回路已连接".into()
    }
    async fn browse(&mut self) -> Result<Vec<String>> {
        Ok(POINTS
            .iter()
            .map(|point| point.address.to_owned())
            .collect())
    }

    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let elapsed = self
            .started
            .ok_or_else(|| anyhow::anyhow!("模拟设备未连接"))?
            .elapsed()
            .as_secs_f64();
        let timestamp = SystemTime::now();
        tags.iter()
            .map(|tag| {
                let value = match tag.address.as_str() {
                    "temperature" => Value::Double(64.0 + 4.0 * (elapsed / 5.0).sin()),
                    "pressure" => Value::Double(3.2 + 0.4 * (elapsed / 3.0).cos()),
                    "cycles" => Value::UInt32((elapsed * 2.0) as u32),
                    "valve" => Value::Bool((elapsed as u64 / 2).is_multiple_of(2)),
                    other => anyhow::bail!("未知模拟地址：{other}"),
                };
                Ok(Ok(Reading {
                    value,
                    quality: Quality::Good,
                    source_timestamp: Some(timestamp),
                }))
            })
            .collect()
    }
}

/// Add a complete device so the first scan works without manual address entry.
pub fn add_device(project: &mut Project) -> String {
    let mut sequence = 1;
    let (id, group) = loop {
        let id = format!("sim-{sequence:03}");
        let group = TagGroup {
            name: "过程变量".into(),
            tags: POINTS
                .iter()
                .map(|point| Tag {
                    id: format!("{id}.{}", point.address),
                    name: point.name.into(),
                    address: point.address.into(),
                    data_type: point.data_type,
                    access: Access::ReadOnly,
                    scan_ms: None,
                    unit: point.unit.into(),
                    description: point.description.into(),
                    scaling: None,
                })
                .collect(),
        };
        if project
            .channels
            .iter()
            .flat_map(|channel| &channel.devices)
            .all(|d| {
                d.id != id
                    && d.tags()
                        .all(|tag| group.tags.iter().all(|new| new.id != tag.id))
            })
        {
            break (id, group);
        }
        sequence += 1;
    };
    let channel_index = project
        .channels
        .iter()
        .position(|channel| channel.driver == "simulator")
        .unwrap_or_else(|| {
            project.channels.push(Channel {
                name: "本地模拟通道".into(),
                driver: "simulator".into(),
                parameters: Default::default(),
                timeout_ms: 1500,
                reconnect_ms: 1000,
                offline_backoff: None,
                devices: Vec::new(),
            });
            project.channels.len() - 1
        });
    project.channels[channel_index].devices.push(Device {
        id: id.clone(),
        name: format!("模拟设备 {sequence:02}"),
        address: format!("local/{id}"),
        parameters: Default::default(),
        scan_ms: 500,
        scan_mode: Default::default(),
        groups: vec![group],
    });
    id
}
