use super::{DataBridge, OPERATOR};
use async_trait::async_trait;
use opcua::{
    nodes::VariableBuilder,
    server::{
        CreateMonitoredItem,
        address_space::AddressSpace,
        diagnostics::NamespaceMetadata,
        node_manager::{
            MonitoredItemRef, MonitoredItemUpdateRef, ParsedReadValueId, RequestContext,
            ServerContext, WriteNode,
            memory::{
                InMemoryNodeManagerImpl, InMemoryNodeManagerImplBuilder, SimpleNodeManagerBuilder,
                SimpleNodeManagerImpl,
            },
        },
    },
    sync::RwLock,
    types::{
        AttributeId, DataTypeId, DataValue, DateTime, EUInformation, ExtensionObject,
        MonitoringMode, NodeId, NumericRange, ObjectId, QualifiedName, Range, StatusCode,
        TimestampsToReturn, UAString, VariableTypeId, Variant,
    },
};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use std::collections::HashMap;
use wirehub_core::{
    Access, DataType, DeviceIoDiagnostics, OpcUaConfig, OpcUaSecurity, Project, Quality, Sample,
    Tag, Value, WriteOutcome,
};

type ReadCounter = fn(&DeviceIoDiagnostics) -> u64;

const STATISTICS: &[(&str, ReadCounter)] = &[
    ("ReadCompleted", |io| io.reads.completed),
    ("ReadFailed", |io| io.reads.failed),
    ("ReadTimeouts", |io| io.reads.timeouts),
    ("ReadInvalidReplies", |io| io.reads.invalid_replies),
    ("WriteConfirmed", |io| io.writes.completed),
    ("WriteRejected", |io| io.writes.rejected),
    ("WriteTimeouts", |io| io.writes.timeouts),
    ("WriteUnknown", |io| io.writes.failed),
    ("ReadGoodPoints", |io| io.read_good_points),
    ("ReadUncertainPoints", |io| io.read_uncertain_points),
    ("ReadBadPoints", |io| io.read_bad_points),
    ("NotificationPoints", |io| io.notification_points),
];

const STATISTICS_ID_ESCAPE: &AsciiSet = &CONTROLS.add(b'/').add(b'%');

pub struct Builder {
    pub project: Project,
    pub config: OpcUaConfig,
    pub bridge: DataBridge,
}

pub struct Manager {
    simple: SimpleNodeManagerImpl,
    tags: HashMap<NodeId, (String, String)>,
    bridge: DataBridge,
}

impl InMemoryNodeManagerImplBuilder for Builder {
    type Impl = Manager;

    fn build(self, context: ServerContext, space: &mut AddressSpace) -> Manager {
        let simple = SimpleNodeManagerBuilder::new(
            NamespaceMetadata {
                namespace_uri: self.config.namespace_uri(),
                ..Default::default()
            },
            "WireHub",
        )
        .build(context, space);
        let namespace = simple.namespaces()[0].namespace_index;
        let root = add_folder(
            space,
            namespace,
            "project",
            &self.project.name,
            &ObjectId::ObjectsFolder.into(),
        );
        let mut tags = HashMap::new();
        for (index, channel) in self.project.channels.iter().enumerate() {
            let channel_id = add_folder(
                space,
                namespace,
                &format!("channel/{index}"),
                &channel.name,
                &root,
            );
            for device in &channel.devices {
                let device_id = add_folder(
                    space,
                    namespace,
                    &format!("device/{}", device.id),
                    &device.name,
                    &channel_id,
                );
                if self.config.publish_diagnostics {
                    add_statistics(space, &simple, &self.bridge, &device_id, &device.id);
                }
                for (index, group) in device.groups.iter().enumerate() {
                    let group_id = add_folder(
                        space,
                        namespace,
                        &format!("group/{index}/{}", device.id),
                        &group.name,
                        &device_id,
                    );
                    for tag in &group.tags {
                        let node = NodeId::new(namespace, format!("tag/{}", tag.id));
                        let mut variable = VariableBuilder::new(
                            &node,
                            QualifiedName::new(namespace, tag.name.as_str()),
                            tag.name.as_str(),
                        )
                        .data_type(data_type(tag.published_data_type()))
                        .value_rank(-1)
                        .description(tag.description.as_str())
                        .organized_by(group_id.clone());
                        let engineering_range = tag.scaling.and_then(|scaling| {
                            match scaling.published_range() {
                                Ok((low, high)) => Some(Range { low, high }),
                                Err(error) => {
                                    tracing::warn!(tag = %tag.id, %error, "Invalid engineering range");
                                    None
                                }
                            }
                        });
                        if engineering_range.is_some() {
                            variable = variable.has_type_definition(VariableTypeId::AnalogItemType);
                        }
                        if self.config.security == OpcUaSecurity::SignAndEncrypt
                            && tag.access == Access::ReadWrite
                        {
                            variable = variable.writable();
                            tags.insert(node.clone(), (device.id.clone(), tag.id.clone()));
                        }
                        variable.insert(space);
                        if let Some(range) = engineering_range {
                            add_analog_metadata(space, &node, tag, range);
                        }
                        let bridge = self.bridge.clone();
                        let device = device.id.clone();
                        let tag = tag.id.clone();
                        simple.add_read_callback(node, move |range, timestamps, _| {
                            if !matches!(range, NumericRange::None) {
                                return Err(StatusCode::BadIndexRangeNoData);
                            }
                            let (sample, running) = bridge.sample(&device, &tag);
                            Ok(data_value(sample, running, timestamps))
                        });
                    }
                }
            }
        }
        Manager {
            simple,
            tags,
            bridge: self.bridge,
        }
    }
}

fn add_folder(space: &mut AddressSpace, ns: u16, id: &str, label: &str, parent: &NodeId) -> NodeId {
    let node = NodeId::new(ns, id);
    space.add_folder(&node, QualifiedName::new(ns, label), label, parent);
    node
}

fn add_statistics(
    space: &mut AddressSpace,
    simple: &SimpleNodeManagerImpl,
    bridge: &DataBridge,
    device_node: &NodeId,
    device_id: &str,
) {
    // A device ID is a single path segment even if the project supplied '/' or '%'.
    let path = format!(
        "statistics/{}",
        utf8_percent_encode(device_id, STATISTICS_ID_ESCAPE)
    );
    let namespace = device_node.namespace;
    let folder = add_folder(space, namespace, &path, "_Statistics", device_node);
    for &(name, counter) in STATISTICS {
        let node = NodeId::new(namespace, format!("{path}/{name}"));
        VariableBuilder::new(&node, QualifiedName::new(namespace, name), name)
            .organized_by(folder.clone())
            .has_type_definition(VariableTypeId::BaseDataVariableType)
            .data_type(DataTypeId::UInt64)
            .value_rank(-1)
            .insert(space);
        let bridge = bridge.clone();
        let device_id = device_id.to_owned();
        simple.add_read_callback(node, move |range, timestamps, _| {
            if !matches!(range, NumericRange::None) {
                return Err(StatusCode::BadIndexRangeNoData);
            }
            Ok(statistic_value(&bridge, &device_id, counter, timestamps))
        });
    }
}

fn statistic_value(
    bridge: &DataBridge,
    device_id: &str,
    counter: ReadCounter,
    timestamps: TimestampsToReturn,
) -> DataValue {
    let bridge = bridge.0.read().expect("OPC UA bridge lock");
    let Some(io) = bridge.access.io_diagnostics(device_id) else {
        return DataValue {
            status: Some(StatusCode::BadWaitingForInitialData),
            ..Default::default()
        };
    };
    let status = if bridge.running {
        StatusCode::Good
    } else {
        StatusCode::UncertainLastUsableValue
    };
    let server_timestamp = match timestamps {
        TimestampsToReturn::Server | TimestampsToReturn::Both => {
            let observed_at = if bridge.running {
                None
            } else {
                bridge.stopped_at
            };
            Some(observed_at.map_or_else(DateTime::now, |time| {
                DateTime::from(chrono::DateTime::<chrono::Utc>::from(time))
            }))
        }
        _ => None,
    };
    DataValue {
        value: Some(Variant::UInt64(counter(&io))),
        status: Some(status),
        server_timestamp,
        ..Default::default()
    }
}

fn add_analog_metadata(space: &mut AddressSpace, tag_node: &NodeId, tag: &Tag, range: Range) {
    add_analog_property(
        space,
        tag_node,
        &tag.id,
        "EURange",
        DataTypeId::Range,
        ExtensionObject::new(range),
    );
    let unit = tag.unit.trim();
    if unit.is_empty() {
        return;
    }
    // Project units are free text and have no standardized machine-readable ID.
    let units = EUInformation {
        namespace_uri: "urn:wirehub".into(),
        unit_id: -1,
        display_name: unit.into(),
        ..Default::default()
    };
    add_analog_property(
        space,
        tag_node,
        &tag.id,
        "EngineeringUnits",
        DataTypeId::EUInformation,
        ExtensionObject::new(units),
    );
}

fn add_analog_property(
    space: &mut AddressSpace,
    tag_node: &NodeId,
    tag_id: &str,
    name: &str,
    data_type: DataTypeId,
    value: ExtensionObject,
) {
    let property_node = NodeId::new(tag_node.namespace, format!("analog/{tag_id}/{name}"));
    VariableBuilder::new(&property_node, QualifiedName::new(0, name), name)
        .property_of(tag_node.clone())
        .has_type_definition(VariableTypeId::PropertyType)
        .data_type(data_type)
        .value_rank(-1)
        .value(value)
        .insert(space);
}

#[async_trait]
impl InMemoryNodeManagerImpl for Manager {
    fn name(&self) -> &str {
        self.simple.name()
    }
    fn namespaces(&self) -> Vec<NamespaceMetadata> {
        self.simple.namespaces()
    }

    async fn init(&self, space: &mut AddressSpace, context: ServerContext) {
        self.simple.init(space, context).await;
    }

    async fn read_values(
        &self,
        context: &RequestContext,
        space: &RwLock<AddressSpace>,
        nodes: &[&ParsedReadValueId],
        age: f64,
        timestamps: TimestampsToReturn,
    ) -> Vec<DataValue> {
        self.simple
            .read_values(context, space, nodes, age, timestamps)
            .await
    }

    async fn create_value_monitored_items(
        &self,
        context: &RequestContext,
        space: &RwLock<AddressSpace>,
        items: &mut [&mut &mut CreateMonitoredItem],
    ) {
        self.simple
            .create_value_monitored_items(context, space, items)
            .await;
    }

    async fn set_monitoring_mode(
        &self,
        context: &RequestContext,
        mode: MonitoringMode,
        items: &[&MonitoredItemRef],
    ) {
        self.simple.set_monitoring_mode(context, mode, items).await;
    }

    async fn modify_monitored_items(
        &self,
        context: &RequestContext,
        items: &[&MonitoredItemUpdateRef],
    ) {
        self.simple.modify_monitored_items(context, items).await;
    }

    async fn delete_monitored_items(&self, context: &RequestContext, items: &[&MonitoredItemRef]) {
        self.simple.delete_monitored_items(context, items).await;
    }

    async fn write(
        &self,
        context: &RequestContext,
        space: &RwLock<AddressSpace>,
        items: &mut [&mut WriteNode],
    ) -> Result<(), StatusCode> {
        let mut batches: HashMap<&str, Vec<(usize, String, Value)>> = HashMap::new();
        for (index, item) in items.iter_mut().enumerate() {
            let request = item.value();
            let result = if request.attribute_id != AttributeId::Value {
                StatusCode::BadNotWritable
            } else if !matches!(request.index_range, NumericRange::None) {
                StatusCode::BadIndexRangeInvalid
            } else if let Some((device, tag)) = self.tags.get(&request.node_id) {
                if context.user_token().0 != OPERATOR {
                    StatusCode::BadUserAccessDenied
                } else {
                    // Release the address-space lock before awaiting any southbound I/O.
                    let valid = {
                        let type_tree = context.type_tree().read();
                        space
                            .write()
                            .validate_node_write(context, request, &*type_tree)
                            .map(|_| ())
                    };
                    match valid {
                        Ok(()) => match request.value.value.clone().and_then(from_variant) {
                            Some(value) => {
                                batches.entry(device).or_default().push((
                                    index,
                                    tag.clone(),
                                    value,
                                ));
                                continue;
                            }
                            None => StatusCode::BadTypeMismatch,
                        },
                        Err(status) => status,
                    }
                }
            } else {
                StatusCode::BadNotWritable
            };
            item.set_status(result);
        }

        // Queue each device before awaiting any result so a slow device cannot delay dispatch
        // to its neighbors. A device still executes its own writes in the client's order.
        let mut pending = Vec::with_capacity(batches.len());
        for (device, batch) in batches {
            let (indices, entries): (Vec<_>, Vec<_>) = batch
                .into_iter()
                .map(|(index, tag, value)| (index, (tag, value)))
                .unzip();
            match self.bridge.enqueue_batch(device, entries) {
                Ok(confirmation) => pending.push((indices, confirmation)),
                Err(_) => {
                    for index in indices {
                        items[index].set_status(StatusCode::BadNotConnected);
                    }
                }
            }
        }
        for (indices, confirmation) in pending {
            match confirmation.await {
                Ok(outcomes) if outcomes.len() == indices.len() => {
                    for (index, outcome) in indices.into_iter().zip(outcomes) {
                        items[index].set_status(status_for_write(outcome));
                    }
                }
                _ => {
                    for index in indices {
                        items[index].set_status(StatusCode::BadCommunicationError);
                    }
                }
            }
        }
        Ok(())
    }
}

fn status_for_write(outcome: WriteOutcome) -> StatusCode {
    match outcome {
        WriteOutcome::Confirmed => StatusCode::Good,
        WriteOutcome::Rejected(_) | WriteOutcome::InvalidValue(_) => StatusCode::BadOutOfRange,
        WriteOutcome::NotSent(_) => StatusCode::BadTimeout,
        WriteOutcome::Unknown(_) => StatusCode::BadCommunicationError,
    }
}

fn data_type(kind: DataType) -> DataTypeId {
    match kind {
        DataType::Bool => DataTypeId::Boolean,
        DataType::Int16 => DataTypeId::Int16,
        DataType::UInt16 => DataTypeId::UInt16,
        DataType::Int32 => DataTypeId::Int32,
        DataType::UInt32 => DataTypeId::UInt32,
        DataType::Int64 => DataTypeId::Int64,
        DataType::UInt64 => DataTypeId::UInt64,
        DataType::Float => DataTypeId::Float,
        DataType::Double => DataTypeId::Double,
        DataType::String => DataTypeId::String,
        DataType::ByteArray => DataTypeId::ByteString,
    }
}

fn data_value(sample: Option<Sample>, running: bool, timestamps: TimestampsToReturn) -> DataValue {
    let Some(sample) = sample else {
        return DataValue {
            status: Some(StatusCode::BadWaitingForInitialData),
            ..Default::default()
        };
    };
    let status = if !running && sample.value.is_some() {
        StatusCode::UncertainLastUsableValue
    } else {
        match (sample.quality, sample.status) {
            (Quality::Good, _) => StatusCode::Good,
            (Quality::Uncertain, _) => StatusCode::Uncertain,
            (_, wirehub_core::StatusCode::CommunicationError) => StatusCode::BadCommunicationError,
            (_, wirehub_core::StatusCode::InvalidData) => StatusCode::BadTypeMismatch,
            _ => StatusCode::BadDeviceFailure,
        }
    };
    let make_time = |time| DateTime::from(chrono::DateTime::<chrono::Utc>::from(time));
    DataValue {
        value: sample.value.map(to_variant),
        status: Some(status),
        source_timestamp: if matches!(
            timestamps,
            TimestampsToReturn::Source | TimestampsToReturn::Both
        ) {
            sample.source_timestamp.map(make_time)
        } else {
            None
        },
        server_timestamp: if matches!(
            timestamps,
            TimestampsToReturn::Server | TimestampsToReturn::Both
        ) {
            Some(make_time(sample.server_timestamp))
        } else {
            None
        },
        ..Default::default()
    }
}

pub(super) fn to_variant(value: Value) -> Variant {
    match value {
        Value::Bool(value) => Variant::Boolean(value),
        Value::Int16(value) => Variant::Int16(value),
        Value::UInt16(value) => Variant::UInt16(value),
        Value::Int32(value) => Variant::Int32(value),
        Value::UInt32(value) => Variant::UInt32(value),
        Value::Int64(value) => Variant::Int64(value),
        Value::UInt64(value) => Variant::UInt64(value),
        Value::Float(value) => Variant::Float(value),
        Value::Double(value) => Variant::Double(value),
        Value::String(value) => Variant::String(UAString::from(value)),
        Value::ByteArray(value) => Variant::ByteString(value.into()),
    }
}

pub(super) fn from_variant(value: Variant) -> Option<Value> {
    match value {
        Variant::Boolean(value) => Some(Value::Bool(value)),
        Variant::Int16(value) => Some(Value::Int16(value)),
        Variant::UInt16(value) => Some(Value::UInt16(value)),
        Variant::Int32(value) => Some(Value::Int32(value)),
        Variant::UInt32(value) => Some(Value::UInt32(value)),
        Variant::Int64(value) => Some(Value::Int64(value)),
        Variant::UInt64(value) => Some(Value::UInt64(value)),
        Variant::Float(value) => Some(Value::Float(value)),
        Variant::Double(value) => Some(Value::Double(value)),
        Variant::String(value) => value
            .value()
            .as_ref()
            .map(|text| Value::String(text.clone())),
        Variant::ByteString(value) => value.value.map(Value::ByteArray),
        _ => None,
    }
}
