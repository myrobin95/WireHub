use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use opcua::{
    client::{Client, ClientBuilder, DataChangeCallback, IdentityToken, Session},
    types::{
        AttributeId, BrowseDescription, BrowseDirection, DataTypeId, DataValue, EUInformation,
        MessageSecurityMode, NodeId, ObjectId, QualifiedName, Range, ReferenceTypeId,
        TimestampsToReturn, VariableTypeId, Variant, WriteValue,
    },
};
use std::{
    net::TcpListener,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{
    runtime::Handle,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};
use wirehub_core::*;
use wirehub_opcua::ua_client::OpcUaClient;
use wirehub_opcua::{Credentials, DataBridge, Endpoint};

#[derive(Clone)]
struct TestDriver(Arc<AtomicI32>);
struct SessionDriver {
    data: Arc<AtomicI32>,
    connected: bool,
}

impl ProtocolDriver for TestDriver {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "bench".into(),
            name: "Bench".into(),
            writable: true,
            subscriptions: false,
            parameters: &[],
        }
    }
    fn validate(&self, _: &Channel, _: &Device) -> Result<()> {
        Ok(())
    }
    fn session(&self, _: &Channel, _: &Device) -> Box<dyn DriverSession> {
        Box::new(SessionDriver {
            data: self.0.clone(),
            connected: false,
        })
    }
}

#[async_trait]
impl DriverSession for SessionDriver {
    async fn connect(&mut self) -> Result<()> {
        self.connected = true;
        Ok(())
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.connected = false;
        Ok(())
    }
    fn connected(&self) -> bool {
        self.connected
    }
    fn diagnostics(&self) -> String {
        "OPC UA 测试驱动".into()
    }
    async fn browse(&mut self) -> Result<Vec<String>> {
        Ok(vec!["rw".into()])
    }
    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        Ok(tags
            .iter()
            .map(|_| {
                Ok(Reading {
                    value: Value::Int32(self.data.load(Ordering::SeqCst)),
                    quality: Quality::Good,
                    source_timestamp: Some(SystemTime::now()),
                })
            })
            .collect())
    }
    async fn write(&mut self, _: &Tag, value: Value) -> Result<()> {
        let Value::Int32(value) = value else {
            anyhow::bail!("类型无效")
        };
        self.data.store(value, Ordering::SeqCst);
        Ok(())
    }
}

fn fixture(security: OpcUaSecurity) -> Result<(Project, TestDriver, Acquisition)> {
    let socket = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = socket.local_addr()?;
    drop(socket);
    let mut project = Project::empty("WireHub UA Bench");
    project.opc_ua = Some(OpcUaConfig {
        endpoint,
        security,
        ..OpcUaConfig::default()
    });
    project.channels.push(Channel {
        name: "Bench channel".into(),
        driver: "bench".into(),
        parameters: Default::default(),
        timeout_ms: 500,
        reconnect_ms: 100,
        offline_backoff: None,
        devices: vec![Device {
            id: "device".into(),
            name: "Bench device".into(),
            address: "local".into(),
            parameters: Default::default(),
            scan_ms: 30,
            scan_mode: Default::default(),
            groups: vec![TagGroup {
                name: "Bench group".into(),
                tags: vec![Tag {
                    id: "rw".into(),
                    name: "Counter".into(),
                    address: "rw".into(),
                    data_type: DataType::Int32,
                    access: Access::ReadWrite,
                    scan_ms: None,
                    unit: "".into(),
                    description: "".into(),
                    scaling: None,
                }],
            }],
        }],
    });
    let driver = TestDriver(Arc::new(AtomicI32::new(41)));
    let mut registry = DriverRegistry::default();
    registry.register(driver.clone())?;
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    Ok((project, driver, engine))
}

fn client(id: &str, pki: &Path, generate: bool) -> Result<Client> {
    ClientBuilder::new()
        .application_name(id)
        .application_uri(format!("urn:wirehub-test:{id}"))
        .pki_dir(pki)
        .create_sample_keypair(generate)
        .trust_server_certs(false)
        .session_retry_limit(0)
        .client()
        .map_err(|error| anyhow::anyhow!("{error:?}"))
}

async fn connect(
    client: &mut Client,
    endpoint: &Endpoint,
    mode: MessageSecurityMode,
    identity: IdentityToken,
) -> Result<(Arc<Session>, JoinHandle<opcua::types::StatusCode>)> {
    let descriptions = client.get_server_endpoints_from_url(endpoint.url()).await?;
    let description = descriptions
        .into_iter()
        .find(|item| item.security_mode == mode)
        .ok_or_else(|| anyhow::anyhow!("未发现 {mode:?}"))?;
    assert_eq!(description.endpoint_url.as_ref(), endpoint.url());
    assert!(
        description
            .server
            .discovery_urls
            .as_ref()
            .is_some_and(|urls| { urls.iter().any(|url| url.as_ref() == endpoint.url()) }),
        "服务发现地址应与客户端连接地址一致"
    );
    let (session, event_loop) = client
        .connect_to_matching_endpoint(description, identity)
        .await?;
    let task = event_loop.spawn();
    ensure!(session.wait_for_connection().await, "OPC UA 客户端连接失败");
    Ok((session, task))
}

async fn read_current(session: &Session, tag: &NodeId) -> Result<DataValue> {
    let values = session
        .read(&[tag.clone().into()], TimestampsToReturn::Both, 0.)
        .await?;
    Ok(values.into_iter().next().expect("读取响应应包含一个点"))
}

fn downstream_fixture(endpoint: &Endpoint, namespace: &str, pki: &Path, secure: bool) -> Project {
    let mut parameters = Parameters::from([
        ("pki_dir".into(), pki.to_string_lossy().to_string().into()),
        (
            "security".into(),
            if secure { "secure" } else { "local-read-only" }.into(),
        ),
    ]);
    if secure {
        parameters.insert("username".into(), "operator".into());
        parameters.insert(
            "password_env".into(),
            "WIREHUB_TEST_GATEWAY_PASSWORD".into(),
        );
    }
    let mut tag = Tag::new(
        "下游计数".into(),
        format!("nsu={namespace};s=tag/rw"),
        DataType::Int32,
        if secure {
            Access::ReadWrite
        } else {
            Access::ReadOnly
        },
    );
    tag.id = "mapped-counter".into();
    let mut project = Project::empty("下游客户端");
    project.channels.push(Channel {
        name: "下游连接".into(),
        driver: "opc-ua-client".into(),
        parameters: Default::default(),
        timeout_ms: 3_000,
        reconnect_ms: 150,
        offline_backoff: None,
        devices: vec![Device {
            id: "remote-ua".into(),
            name: "本机测试服务器".into(),
            address: endpoint.url().to_owned(),
            scan_ms: 100,
            scan_mode: Default::default(),
            parameters,
            groups: vec![TagGroup {
                name: "映射".into(),
                tags: vec![tag],
            }],
        }],
    });
    project
}

async fn wait_downstream(
    engine: &Acquisition,
    predicate: impl Fn(&DeviceSnapshot) -> bool,
) -> Result<DeviceSnapshot> {
    timeout(Duration::from_secs(8), async {
        loop {
            if let Some(snapshot) = engine.snapshot("remote-ua")
                && predicate(&snapshot)
            {
                return snapshot;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("下游客户端未达到预期状态")
}

fn enable_gateway_logs() {
    if std::env::var_os("WIREHUB_TEST_TRACE").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .try_init();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn southbound_driver_browses_reads_subscribes_and_recovers_after_restart() -> Result<()> {
    enable_gateway_logs();
    timeout(Duration::from_secs(30), async {
        let temp = tempfile::tempdir()?;
        let (source, driver, engine) = fixture(OpcUaSecurity::LocalReadOnly)?;
        let namespace = source.opc_ua.as_ref().unwrap().namespace_uri();
        let bridge = DataBridge::default();
        bridge.set_acquisition(Some(engine.access()));
        let start = || {
            Endpoint::start(
                source.clone(),
                bridge.clone(),
                temp.path().join("server"),
                Credentials {
                    reader: None,
                    operator: None,
                },
            )
        };
        let endpoint = start().await?;
        let mut project =
            downstream_fixture(&endpoint, &namespace, &temp.path().join("client"), false);
        let channel = &project.channels[0];
        let device = &channel.devices[0];
        let configured = &device.groups[0].tags[0];
        let mut session = OpcUaClient.session(channel, device);
        timeout(Duration::from_secs(5), session.connect()).await??;
        let catalog = session.browse_entries().await?;
        let entry = catalog
            .iter()
            .find(|entry| entry.address == configured.address)
            .with_context(|| {
                let addresses: Vec<_> =
                    catalog.iter().map(|entry| entry.address.as_str()).collect();
                format!(
                    "未找到计数节点 {}，浏览返回 {addresses:?}",
                    configured.address
                )
            })?;
        assert_eq!(entry.name.as_deref(), Some("Counter"));
        assert_eq!(entry.data_type, Some(DataType::Int32));
        let read = session.read_batch(&[configured]).await?.remove(0).unwrap();
        assert_eq!(read.value, Value::Int32(41));
        assert!(read.source_timestamp.is_some());
        assert!(
            session
                .write(configured, Value::Int32(99))
                .await
                .unwrap_err()
                .is::<WriteRejected>()
        );
        let (send, mut updates) = mpsc::channel(4);
        assert_eq!(session.subscribe(device, send).await?, ["mapped-counter"]);
        driver.0.store(73, Ordering::SeqCst);
        timeout(Duration::from_secs(4), async {
            while let Some((id, updated)) = updates.recv().await {
                let sample = updated.unwrap();
                if sample.value == Value::Int32(73) {
                    assert_eq!(id, "mapped-counter");
                    assert!(sample.source_timestamp.is_some());
                    return;
                }
            }
            panic!("订阅未收到数据变化");
        })
        .await?;
        session.disconnect().await?;

        let device = &mut project.channels[0].devices[0];
        let mut missing = device.groups[0].tags[0].clone();
        missing.id = "missing".into();
        missing.address = "nsu=urn:missing;s=counter".into();
        device.groups[0].tags.push(missing);
        let mut registry = DriverRegistry::default();
        registry.register(OpcUaClient)?;
        let downstream = Acquisition::start(&Handle::current(), &project, &registry)?;
        let online = wait_downstream(&downstream, |s| {
            s.last_good.is_some() && s.samples.contains_key("missing")
        })
        .await?;
        assert_eq!(online.samples["missing"].quality, Quality::Bad);
        endpoint.shutdown().await?;
        let disconnected = wait_downstream(&downstream, |s| !s.connected && s.failures > 0).await?;
        assert_eq!(disconnected.samples["mapped-counter"].quality, Quality::Bad);
        assert_eq!(
            disconnected.samples["mapped-counter"].value,
            Some(Value::Int32(73))
        );
        let endpoint = start().await?;
        driver.0.store(102, Ordering::SeqCst);
        let recovered = wait_downstream(&downstream, |s| {
            s.connected
                && s.samples
                    .get("mapped-counter")
                    .and_then(|sample| sample.value.as_ref())
                    == Some(&Value::Int32(102))
        })
        .await?;
        assert_eq!(recovered.samples["mapped-counter"].quality, Quality::Good);
        drop(downstream);
        endpoint.shutdown().await
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an isolated password through WIREHUB_TEST_GATEWAY_PASSWORD"]
async fn southbound_driver_requires_trust_and_confirms_encrypted_writes() -> Result<()> {
    enable_gateway_logs();
    timeout(Duration::from_secs(120), async {
        let temp = tempfile::tempdir()?;
        let (source, driver, engine) = fixture(OpcUaSecurity::SignAndEncrypt)?;
        let namespace = source.opc_ua.as_ref().unwrap().namespace_uri();
        let server_pki = temp.path().join("server");
        let client_pki = temp.path().join("client");
        let bridge = DataBridge::default();
        bridge.set_acquisition(Some(engine.access()));
        let endpoint = Endpoint::start(
            source,
            bridge,
            server_pki.clone(),
            Credentials {
                reader: None,
                operator: Some(std::env::var("WIREHUB_TEST_GATEWAY_PASSWORD")?),
            },
        )
        .await?;
        let project = downstream_fixture(&endpoint, &namespace, &client_pki, true);
        let channel = &project.channels[0];
        let device = &channel.devices[0];
        wirehub_opcua::ua_client::prepare_pki(client_pki.clone()).await?;
        let mut untrusted = OpcUaClient.session(channel, device);
        let rejected = timeout(Duration::from_secs(10), untrusted.connect())
            .await
            .context("等待未受信任的连接退出")?;
        let rejected = rejected.expect_err("未信任的服务器应被拒绝");
        assert!(format!("{rejected:#}").contains("BadCertificateUntrusted"));
        timeout(Duration::from_secs(3), untrusted.disconnect())
            .await
            .context("关闭未受信任的连接")??;
        wirehub_opcua::trust_client_certificate(&client_pki, &server_pki.join("own/cert.der"))?;
        wirehub_opcua::trust_client_certificate(&server_pki, &client_pki.join("own/cert.der"))?;
        let mut session = OpcUaClient.session(channel, device);
        timeout(Duration::from_secs(10), session.connect())
            .await
            .context("等待交换证书后的连接")??;
        let configured = &device.groups[0].tags[0];
        session.write(configured, Value::Int32(-73)).await?;
        assert_eq!(driver.0.load(Ordering::SeqCst), -73);
        session.disconnect().await?;
        endpoint.shutdown().await
    })
    .await?
}

fn write_value(tag: &NodeId, value: i32) -> WriteValue {
    WriteValue {
        node_id: tag.clone(),
        attribute_id: AttributeId::Value as u32,
        index_range: Default::default(),
        value: DataValue::new_now(Variant::Int32(value)),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn anonymous_client_browses_reads_and_subscribes_without_write_access() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let directory = tempfile::tempdir()?;
        let (project, driver, engine) = fixture(OpcUaSecurity::LocalReadOnly)?;
        let expected_url = format!("opc.tcp://{}", project.opc_ua.as_ref().unwrap().endpoint);
        let uri = project.opc_ua.as_ref().unwrap().namespace_uri();
        let bridge = DataBridge::default();
        bridge.set_acquisition(Some(engine.access()));
        let endpoint = Endpoint::start(
            project,
            bridge.clone(),
            directory.path().join("server"),
            Credentials {
                reader: None,
                operator: None,
            },
        )
        .await?;
        assert_eq!(endpoint.url(), expected_url);
        let mut client = client("anonymous", &directory.path().join("client"), false)?;
        let (session, task) = connect(
            &mut client,
            &endpoint,
            MessageSecurityMode::None,
            IdentityToken::Anonymous,
        )
        .await?;
        let namespace = session
            .read_namespace_array()
            .await?
            .get_index(&uri)
            .unwrap();
        let node = NodeId::new(namespace, "tag/rw");
        let objects = session
            .browse(
                &[BrowseDescription {
                    node_id: ObjectId::ObjectsFolder.into(),
                    browse_direction: BrowseDirection::Forward,
                    reference_type_id: NodeId::null(),
                    include_subtypes: true,
                    node_class_mask: 0,
                    result_mask: 63,
                }],
                0,
                None,
            )
            .await?;
        assert!(
            objects[0]
                .references
                .as_ref()
                .unwrap()
                .iter()
                .any(|reference| reference.node_id.node_id == NodeId::new(namespace, "project"))
        );

        let first = read_current(&session, &node).await?;
        assert_eq!(first.value, Some(Variant::Int32(41)));
        assert!(first.source_timestamp.is_some() && first.server_timestamp.is_some());
        let statuses = session.write(&[write_value(&node, 99)]).await?;
        assert_eq!(statuses, vec![opcua::types::StatusCode::BadNotWritable]);
        let (send, mut updates) = mpsc::channel(8);
        let sub = session
            .create_subscription(
                Duration::from_millis(100),
                60,
                10,
                0,
                0,
                true,
                DataChangeCallback::new(move |value, _| {
                    let _ = send.try_send(value);
                }),
            )
            .await?;
        let monitored = session
            .create_monitored_items(sub, TimestampsToReturn::Both, vec![node.clone().into()])
            .await?;
        assert!(monitored[0].result.status_code.is_good());
        driver.0.store(73, Ordering::SeqCst);
        while let Some(value) = updates.recv().await {
            if value.value == Some(Variant::Int32(73)) {
                break;
            }
        }
        bridge.set_acquisition(None);
        assert_eq!(
            read_current(&session, &node).await?.status(),
            opcua::types::StatusCode::UncertainLastUsableValue
        );
        session.disconnect().await?;
        task.abort();
        endpoint.shutdown().await
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_browses_opt_in_statistics_and_reads_live_counters() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let directory = tempfile::tempdir()?;
        for enabled in [false, true] {
            let (mut project, _, engine) = fixture(OpcUaSecurity::LocalReadOnly)?;
            let config = project.opc_ua.as_mut().unwrap();
            config.publish_diagnostics = enabled;
            let uri = config.namespace_uri();
            let bridge = DataBridge::default();
            let endpoint = Endpoint::start(
                project,
                bridge.clone(),
                directory.path().join("statistics-server"),
                Credentials {
                    reader: None,
                    operator: None,
                },
            )
            .await?;
            let mut client = client(
                "statistics",
                &directory.path().join("statistics-client"),
                false,
            )?;
            let (session, task) = connect(
                &mut client,
                &endpoint,
                MessageSecurityMode::None,
                IdentityToken::Anonymous,
            )
            .await?;
            let namespace = session
                .read_namespace_array()
                .await?
                .get_index(&uri)
                .unwrap();
            let browse_children = |node_id: NodeId| BrowseDescription {
                node_id,
                browse_direction: BrowseDirection::Forward,
                reference_type_id: ReferenceTypeId::Organizes.into(),
                include_subtypes: false,
                node_class_mask: 0,
                result_mask: 63,
            };
            let device = session
                .browse(
                    &[browse_children(NodeId::new(namespace, "device/device"))],
                    0,
                    None,
                )
                .await?;
            let statistics = device[0]
                .references
                .as_ref()
                .unwrap()
                .iter()
                .find(|reference| {
                    reference.browse_name == QualifiedName::new(namespace, "_Statistics")
                });
            if enabled {
                use opcua::types::StatusCode;

                let folder = &statistics
                    .context("启用后，设备应有 _Statistics 文件夹")?
                    .node_id
                    .node_id;
                assert_eq!(folder, &NodeId::new(namespace, "statistics/device"));
                let result = session
                    .browse(&[browse_children(folder.clone())], 0, None)
                    .await?;
                let counters = result[0].references.as_ref().unwrap();
                let find_counter = |name: &str| -> Result<&NodeId> {
                    counters
                        .iter()
                        .find(|node| node.browse_name == QualifiedName::new(namespace, name))
                        .map(|reference| &reference.node_id.node_id)
                        .with_context(|| format!("缺少统计计数 {name}"))
                };
                let reads = find_counter("ReadCompleted")?;
                let writes = find_counter("WriteConfirmed")?;
                assert_eq!(
                    writes,
                    &NodeId::new(namespace, "statistics/device/WriteConfirmed")
                );
                let waiting = read_current(&session, reads).await?;
                assert_eq!(waiting.status(), StatusCode::BadWaitingForInitialData);
                assert!(waiting.value.is_none());

                bridge.set_acquisition(Some(engine.access()));
                let mut connected = tokio::time::interval(Duration::from_millis(5));
                while !engine.is_connected("device") {
                    connected.tick().await;
                }
                let report = engine.refresh("device")?.await??;
                assert_eq!(report.good, 1);
                let read_value = read_current(&session, reads).await?;
                assert_eq!(read_value.status(), StatusCode::Good);
                assert!(matches!(read_value.value, Some(Variant::UInt64(count)) if count >= 1));
                let points = read_current(&session, find_counter("ReadGoodPoints")?).await?;
                assert!(matches!(points.value, Some(Variant::UInt64(count)) if count >= 1));
                assert_eq!(
                    read_current(&session, writes).await?.value,
                    Some(Variant::UInt64(0))
                );

                assert_eq!(
                    engine.write("device", "rw", Value::Int32(73))?.await?,
                    WriteOutcome::Confirmed
                );
                assert_eq!(
                    read_current(&session, writes).await?.value,
                    Some(Variant::UInt64(1))
                );
                let mut change = write_value(writes, 11);
                change.value = Variant::UInt64(11).into();
                assert_eq!(
                    session.write(&[change]).await?,
                    vec![StatusCode::BadNotWritable]
                );

                bridge.set_acquisition(None);
                let retained = read_current(&session, writes).await?;
                assert_eq!(retained.value, Some(Variant::UInt64(1)));
                assert_eq!(retained.status(), StatusCode::UncertainLastUsableValue);
            } else {
                assert!(statistics.is_none());
            }
            session.disconnect().await?;
            task.abort();
            endpoint.shutdown().await?;
        }
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_browses_analog_item_and_decodes_read_only_eu_range() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let directory = tempfile::tempdir()?;
        let (mut project, _, _) = fixture(OpcUaSecurity::LocalReadOnly)?;
        let tag = &mut project.channels[0].devices[0].groups[0].tags[0];
        tag.unit = "m³/h".into();
        tag.scaling = Some(LinearScaling {
            method: ScalingMethod::SquareRoot,
            output_type: DataType::Float,
            raw_low: 0.,
            raw_high: 100.,
            engineering_low: 0.7,
            engineering_high: 0.8,
            clamp_low: true,
            clamp_high: false,
        });
        let uri = project.opc_ua.as_ref().unwrap().namespace_uri();
        let endpoint = Endpoint::start(
            project,
            DataBridge::default(),
            directory.path().join("server"),
            Credentials {
                reader: None,
                operator: None,
            },
        )
        .await?;
        let mut client = client("analog-range", &directory.path().join("client"), false)?;
        let (session, task) = connect(
            &mut client,
            &endpoint,
            MessageSecurityMode::None,
            IdentityToken::Anonymous,
        )
        .await?;
        let namespace = session
            .read_namespace_array()
            .await?
            .get_index(&uri)
            .unwrap();
        let node = NodeId::new(namespace, "tag/rw");
        let browse = |reference_type_id: ReferenceTypeId| BrowseDescription {
            node_id: node.clone(),
            browse_direction: BrowseDirection::Forward,
            reference_type_id: reference_type_id.into(),
            include_subtypes: false,
            node_class_mask: 0,
            result_mask: 63,
        };
        let results = session
            .browse(
                &[
                    browse(ReferenceTypeId::HasTypeDefinition),
                    browse(ReferenceTypeId::HasProperty),
                ],
                0,
                None,
            )
            .await?;
        let analog_type = NodeId::from(VariableTypeId::AnalogItemType);
        assert!(
            results[0]
                .references
                .as_ref()
                .unwrap()
                .iter()
                .any(|item| item.node_id.node_id == analog_type)
        );
        let range_node = &results[1]
            .references
            .as_ref()
            .unwrap()
            .iter()
            .find(|property| property.browse_name == QualifiedName::new(0, "EURange"))
            .context("AnalogItemType 缺少标准 EURange 属性")?
            .node_id
            .node_id;
        let mut range_type = opcua::types::ReadValueId::from(range_node.clone());
        range_type.attribute_id = AttributeId::DataType as u32;
        let data_types = session
            .read(&[range_type], TimestampsToReturn::Neither, 0.)
            .await?;
        assert_eq!(
            data_types[0].value,
            Some(Variant::from(NodeId::from(DataTypeId::Range)))
        );
        let range_read = read_current(&session, range_node).await?;
        let Some(Variant::ExtensionObject(range)) = range_read.value else {
            anyhow::bail!("EURange 必须编码为 Range ExtensionObject");
        };
        assert_eq!(
            range.inner_as::<Range>(),
            Some(&Range {
                low: f64::from(0.7f32),
                high: f64::from(0.8f32)
            })
        );
        let statuses = session.write(&[write_value(range_node, 99)]).await?;
        assert_eq!(statuses, vec![opcua::types::StatusCode::BadNotWritable]);
        let units_node = &results[1]
            .references
            .as_ref()
            .unwrap()
            .iter()
            .find(|property| property.browse_name == QualifiedName::new(0, "EngineeringUnits"))
            .context("模拟量缺少标准 EngineeringUnits 属性")?
            .node_id
            .node_id;
        let units_read = read_current(&session, units_node).await?;
        let Some(Variant::ExtensionObject(units)) = units_read.value else {
            anyhow::bail!("EngineeringUnits 必须编码为 EUInformation ExtensionObject");
        };
        let units = units
            .inner_as::<EUInformation>()
            .context("无效 EUInformation")?;
        assert_eq!(units.unit_id, -1);
        assert_eq!(units.display_name.text.as_ref(), "m³/h");
        session.disconnect().await?;
        task.abort();
        endpoint.shutdown().await
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trusted_secure_client_enforces_reader_and_operator_roles() -> Result<()> {
    timeout(Duration::from_secs(30), async {
        let directory = tempfile::tempdir()?;
        let server_pki = directory.path().join("server");
        let client_pki = directory.path().join("client");
        let (mut project, driver, mut engine) = fixture(OpcUaSecurity::SignAndEncrypt)?;
        let device = &mut project.channels[0].devices[0];
        let mut scaled = device.groups[0].tags[0].clone();
        scaled.id = "engineering-counter".into();
        scaled.name = "Engineering counter".into();
        scaled.scaling = Some(LinearScaling {
            method: ScalingMethod::Linear,
            output_type: DataType::Double,
            raw_low: 0.,
            raw_high: 100.,
            engineering_low: 0.,
            engineering_high: 200.,
            clamp_low: false,
            clamp_high: true,
        });
        device.groups[0].tags.push(scaled);
        let mut drivers = DriverRegistry::default();
        drivers.register(driver.clone())?;
        engine.detach("device");
        engine.attach_new_devices(&Handle::current(), &project, &drivers)?;
        let uri = project.opc_ua.as_ref().unwrap().namespace_uri();
        let bridge = DataBridge::default();
        bridge.set_acquisition(Some(engine.access()));
        let endpoint = Endpoint::start(
            project,
            bridge,
            server_pki.clone(),
            Credentials {
                reader: Some("local-test-reader".into()),
                operator: Some("local-test-operator".into()),
            },
        )
        .await?;
        let mut client = client("secure", &client_pki, true)?;
        wirehub_opcua::trust_client_certificate(&client_pki, &server_pki.join("own/cert.der"))?;
        wirehub_opcua::trust_client_certificate(&server_pki, &client_pki.join("own/cert.der"))?;
        let mode = MessageSecurityMode::SignAndEncrypt;
        let (reader, reader_task) = connect(
            &mut client,
            &endpoint,
            mode,
            IdentityToken::new_user_name("reader", "local-test-reader"),
        )
        .await?;
        let namespace = reader
            .read_namespace_array()
            .await?
            .get_index(&uri)
            .unwrap();
        let node = NodeId::new(namespace, "tag/rw");
        let scaled_node = NodeId::new(namespace, "tag/engineering-counter");
        assert_eq!(
            read_current(&reader, &node).await?.value,
            Some(Variant::Int32(41))
        );
        assert_eq!(
            reader.write(&[write_value(&node, 59)]).await?,
            vec![opcua::types::StatusCode::BadUserAccessDenied]
        );
        let scaled_read = read_current(&reader, &scaled_node).await?;
        let Some(Variant::Double(engineering)) = scaled_read.value else {
            panic!("换算后的 OPC UA 节点应发布 Double");
        };
        assert!((engineering - 82.).abs() < 1e-9);
        reader.disconnect().await?;
        reader_task.abort();

        let (operator, operator_task) = connect(
            &mut client,
            &endpoint,
            mode,
            IdentityToken::new_user_name("operator", "local-test-operator"),
        )
        .await?;
        let missing = NodeId::new(namespace, "tag/missing");
        let write = operator
            .write(&[
                write_value(&node, -41),
                write_value(&missing, 0),
                write_value(&node, -42),
            ])
            .await?;
        use opcua::types::StatusCode;
        assert_eq!(
            write,
            vec![
                StatusCode::Good,
                StatusCode::BadNotWritable,
                StatusCode::Good
            ]
        );
        assert_eq!(driver.0.load(Ordering::SeqCst), -42);
        loop {
            if read_current(&operator, &node).await?.value == Some(Variant::Int32(-42)) {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
        let scaled_write = |engineering: f64| WriteValue {
            value: DataValue::new_now(Variant::Double(engineering)),
            ..write_value(&scaled_node, 0)
        };
        assert_eq!(
            operator.write(&[scaled_write(201.)]).await?,
            [StatusCode::BadOutOfRange]
        );
        assert_eq!(driver.0.load(Ordering::SeqCst), -42);
        assert_eq!(
            operator.write(&[scaled_write(25.)]).await?,
            [StatusCode::Good]
        );
        assert_eq!(driver.0.load(Ordering::SeqCst), 13);
        loop {
            if let Some(Variant::Double(value)) = read_current(&operator, &scaled_node).await?.value
                && (value - 26.).abs() < 1e-9
            {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
        operator.disconnect().await?;
        operator_task.abort();
        endpoint.shutdown().await
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a Python environment with the independent asyncua client"]
async fn independent_python_client_verifies_wire_interoperability() -> Result<()> {
    let python =
        std::env::var_os("WIREHUB_TEST_EXTERNAL_OPCUA").context("未指定 asyncua Python")?;
    let directory = tempfile::tempdir()?;
    let (project, driver, engine) = fixture(OpcUaSecurity::LocalReadOnly)?;
    let namespace = project.opc_ua.as_ref().unwrap().namespace_uri();
    let bridge = DataBridge::default();
    bridge.set_acquisition(Some(engine.access()));
    let endpoint = Endpoint::start(
        project,
        bridge,
        directory.path().to_owned(),
        Credentials {
            reader: None,
            operator: None,
        },
    )
    .await?;
    let url = endpoint.url().to_owned();
    let feed = tokio::spawn(async move {
        loop {
            sleep(Duration::from_millis(450)).await;
            driver.0.store(73, Ordering::SeqCst);
            sleep(Duration::from_millis(450)).await;
            driver.0.store(41, Ordering::SeqCst);
        }
    });
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/external_client.py");
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(python)
            .arg(script)
            .arg(url)
            .arg(namespace)
            .output()
    })
    .await??;
    feed.abort();
    endpoint.shutdown().await?;
    ensure!(
        output.status.success(),
        "独立 OPC UA 客户端失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());
    Ok(())
}
