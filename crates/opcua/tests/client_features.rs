use anyhow::{Context, Result};
use opcua::{
    crypto::SecurityPolicy,
    nodes::VariableBuilder,
    server::{
        ANONYMOUS_USER_TOKEN_ID, ServerBuilder, ServerEndpoint,
        address_space::AddressSpace,
        diagnostics::NamespaceMetadata,
        node_manager::memory::{
            InMemoryNodeManagerBuilder, InMemoryNodeManagerImpl, InMemoryNodeManagerImplBuilder,
            SimpleNodeManager, SimpleNodeManagerBuilder,
        },
    },
    types::{DataTypeId, DataValue, MessageSecurityMode, NodeId, ObjectId, QualifiedName},
};
use std::{path::Path, time::Duration};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use wirehub_core::{Access, Channel, DataType, Device, ProtocolDriver, Tag, TagGroup, Value};
use wirehub_opcua::{
    trust_client_certificate,
    ua_client::{OpcUaClient, prepare_pki},
};

const NAMESPACE: &str = "urn:wirehub:test:client-features";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secure_client_browses_branch_and_uses_server_side_deadband() -> Result<()> {
    timeout(Duration::from_secs(60), async {
        let temporary_pki = tempfile::tempdir()?;
        let client_pki = temporary_pki.path().join("client");
        let server_pki = temporary_pki.path().join("server");
        prepare_pki(client_pki.clone()).await?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (server, handle) = ServerBuilder::new()
            .application_name("WireHub client test fixture")
            .application_uri("urn:wirehub:test:client-fixture-server")
            .host("127.0.0.1")
            .port(port)
            .pki_dir(&server_pki)
            .create_sample_keypair(true)
            .trust_client_certs(false)
            .discovery_urls(vec!["/fixture".into()])
            .default_endpoint("aes256")
            .add_endpoint(
                "aes128",
                encrypted_endpoint(SecurityPolicy::Aes128Sha256RsaOaep),
            )
            .add_endpoint(
                "aes256",
                encrypted_endpoint(SecurityPolicy::Aes256Sha256RsaPss),
            )
            .with_node_manager(InMemoryNodeManagerBuilder::new(
                |context, space: &mut AddressSpace| {
                    let manager = SimpleNodeManagerBuilder::new(
                        NamespaceMetadata {
                            namespace_uri: NAMESPACE.into(),
                            ..Default::default()
                        },
                        "Fixture",
                    )
                    .build(context, space);
                    let namespace = manager.namespaces()[0].namespace_index;
                    let area = NodeId::new(namespace, "area");
                    space.add_folder(
                        &area,
                        QualifiedName::new(namespace, "Area"),
                        "Area",
                        &ObjectId::ObjectsFolder.into(),
                    );
                    VariableBuilder::new(
                        &NodeId::new(namespace, "pressure"),
                        "Pressure",
                        "Pressure",
                    )
                    .data_type(DataTypeId::Double)
                    .value_rank(-1)
                    .value(0.0_f64)
                    .organized_by(area)
                    .insert(space);
                    manager
                },
            ))
            .build()
            .map_err(anyhow::Error::msg)?;
        trust_client_certificate(&client_pki, &server_pki.join("own/cert.der"))?;
        trust_client_certificate(&server_pki, &client_pki.join("own/cert.der"))?;
        let manager = handle
            .node_managers()
            .get_by_name::<SimpleNodeManager>("Fixture")
            .context("缺少本地测试节点空间")?;
        let namespace = manager.inner().namespaces()[0].namespace_index;
        let pressure = NodeId::new(namespace, "pressure");
        let server_task = tokio::spawn(server.run_with(listener));

        let channel = fixture(port, &client_pki, "Aes128Sha256RsaOaep");
        let mut session = OpcUaClient.session(&channel, &channel.devices[0]);
        session.connect().await.context("连接 AES128 测试端点")?;
        assert!(
            session
                .diagnostics()
                .contains(SecurityPolicy::Aes128Sha256RsaOaep.to_str())
        );
        session.disconnect().await?;

        let channel = fixture(port, &client_pki, "Aes256Sha256RsaPss");
        let device = &channel.devices[0];
        let tag = &device.groups[0].tags[0];
        let mut session = OpcUaClient.session(&channel, device);
        session.connect().await.context("连接 AES256 测试端点")?;
        assert!(
            session
                .diagnostics()
                .contains(SecurityPolicy::Aes256Sha256RsaPss.to_str())
        );
        let entries = session.browse_entries().await?;
        let entry = entries
            .iter()
            .find(|entry| entry.address == tag.address)
            .with_context(|| {
                let available: Vec<_> =
                    entries.iter().map(|entry| entry.address.as_str()).collect();
                format!(
                    "未浏览到本地测试点 {}，已浏览地址：{available:?}",
                    tag.address
                )
            })?;
        assert_eq!(entry.group_path, ["Area"]);

        let (updates, mut readings) = mpsc::channel(4);
        let accepted = session.subscribe(device, updates).await?;
        assert_eq!(accepted, std::slice::from_ref(&tag.id));
        let (_, initial) = timeout(Duration::from_secs(3), readings.recv())
            .await?
            .context("缺少初始订阅值")?;
        assert_eq!(initial.expect("初始订阅值应有效").value, Value::Double(0.));

        manager.set_value(
            handle.subscriptions(),
            &pressure,
            None,
            DataValue::new_now(1.),
        )?;
        assert!(
            timeout(Duration::from_millis(500), readings.recv())
                .await
                .is_err()
        );
        let read = session
            .read_batch(&[tag])
            .await?
            .pop()
            .context("缺少显式读取结果")?;
        assert_eq!(read.expect("显式读取值应有效").value, Value::Double(1.));
        manager.set_value(
            handle.subscriptions(),
            &pressure,
            None,
            DataValue::new_now(3.),
        )?;
        let (_, changed) = timeout(Duration::from_secs(3), readings.recv())
            .await?
            .context("缺少超出死区后的订阅值")?;
        assert_eq!(
            changed.expect("超出死区后的订阅值应有效").value,
            Value::Double(3.)
        );

        session.disconnect().await?;
        handle.cancel();
        server_task.await?.map_err(anyhow::Error::msg)
    })
    .await?
}

fn encrypted_endpoint(policy: SecurityPolicy) -> ServerEndpoint {
    ServerEndpoint::new(
        "/fixture",
        policy,
        MessageSecurityMode::SignAndEncrypt,
        &[ANONYMOUS_USER_TOKEN_ID.to_owned()],
    )
}

fn fixture(port: u16, pki: &Path, policy: &str) -> Channel {
    Channel {
        name: "Fixture channel".into(),
        driver: "opc-ua-client".into(),
        parameters: Default::default(),
        timeout_ms: 3_000,
        reconnect_ms: 100,
        offline_backoff: None,
        devices: vec![Device {
            id: "opcua-device".into(),
            name: "Local fixture".into(),
            address: format!("opc.tcp://127.0.0.1:{port}/fixture"),
            parameters: [
                ("pki_dir".into(), pki.to_string_lossy().into_owned().into()),
                ("security_policy".into(), policy.into()),
                ("deadband".into(), 2.0.into()),
            ]
            .into(),
            scan_ms: 100,
            scan_mode: Default::default(),
            groups: vec![TagGroup {
                name: "Area".into(),
                tags: vec![Tag::new(
                    "Pressure".into(),
                    format!("nsu={NAMESPACE};s=pressure"),
                    DataType::Double,
                    Access::ReadOnly,
                )],
            }],
        }],
    }
}
