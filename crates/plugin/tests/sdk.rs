use anyhow::{Context, Result};
use std::{path::PathBuf, time::Duration};
use tokio::{
    runtime::Handle,
    time::{sleep, timeout},
};
use wirehub_core::{
    Access, Acquisition, Channel, DataType, Device, DriverRegistry, Project, Tag, TagGroup, Value,
    WriteOutcome,
};
use wirehub_plugin::PluginStore;

#[tokio::test]
#[ignore = "requires the independently built SDK sample library"]
async fn independently_built_plugin_installs_loads_reads_writes_updates_and_disables() -> Result<()>
{
    let manifest = PathBuf::from(
        std::env::var_os("WIREHUB_TEST_PLUGIN_MANIFEST").context("未指定示例插件清单")?,
    );
    let bundle = manifest.parent().context("无插件包目录")?;
    let temp = tempfile::tempdir()?;
    let store = PluginStore::new(temp.path().join("installed"));
    let original = std::fs::read(&manifest)?;
    let mut descriptor: serde_json::Value = serde_json::from_slice(&original)?;

    assert_eq!(store.install(&manifest)?, "sdk-counter");
    let mut registry = DriverRegistry::default();
    assert!(store.register(&mut registry).is_empty());
    let mut project = Project::empty("外部协议测试");
    project.channels.push(Channel {
        name: "SDK".into(),
        driver: "sdk-counter".into(),
        parameters: Default::default(),
        timeout_ms: 1000,
        reconnect_ms: 100,
        offline_backoff: None,
        devices: vec![Device {
            id: "sdk".into(),
            name: "SDK Counter".into(),
            address: "local".into(),
            parameters: Default::default(),
            scan_ms: 50,
            scan_mode: Default::default(),
            groups: vec![TagGroup {
                name: "计数".into(),
                tags: vec![Tag {
                    id: "count".into(),
                    ..Tag::new(
                        "计数".into(),
                        "counter".into(),
                        DataType::Int32,
                        Access::ReadWrite,
                    )
                }],
            }],
        }],
    });
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    timeout(Duration::from_secs(3), async {
        loop {
            if engine
                .access()
                .sample("sdk", "count")
                .and_then(|sample| sample.value)
                == Some(Value::Int32(41))
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let entries = engine.browse("sdk")?.await??;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].address, "counter");
    assert_eq!(
        engine.write("sdk", "count", Value::Int32(73))?.await?,
        WriteOutcome::Confirmed
    );
    timeout(Duration::from_secs(3), async {
        loop {
            if engine
                .access()
                .sample("sdk", "count")
                .and_then(|sample| sample.value)
                == Some(Value::Int32(73))
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    drop(engine);
    drop(registry);

    let update = temp.path().join("update");
    std::fs::create_dir(&update)?;
    let library = descriptor["library"]
        .as_str()
        .context("插件清单缺少库路径")?;
    std::fs::copy(bundle.join(library), update.join(library))?;
    let update_manifest = update.join("plugin.json");
    descriptor["abi_major"] = 2.into();
    std::fs::write(&update_manifest, serde_json::to_vec(&descriptor)?)?;
    assert!(store.install(&update_manifest).is_err());
    assert!(store.entries()[0].label.contains("0.0.0"));
    descriptor["abi_major"] = 1.into();
    descriptor["version"] = "0.0.1-dev.1".into();
    std::fs::write(&update_manifest, serde_json::to_vec(&descriptor)?)?;
    store.install(&update_manifest)?;
    assert!(store.entries()[0].label.contains("0.0.1-dev.1"));

    store.set_enabled("sdk-counter", false)?;
    let mut registry = DriverRegistry::default();
    assert!(store.register(&mut registry).is_empty());
    assert!(registry.get("sdk-counter").is_err());
    Ok(())
}
