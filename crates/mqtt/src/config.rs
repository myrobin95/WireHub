use anyhow::{Context, Result, ensure};
use rumqttc::{MqttOptions, Transport};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use std::{env, net::IpAddr, time::Duration};

use crate::{MAX_INCOMING_PACKET_BYTES, MAX_OUTGOING_PACKET_BYTES, MqttConfig};

/// Validate saved broker settings without reading credentials or connecting.
pub fn validate_config(config: &MqttConfig) -> Result<()> {
    ensure!(
        ServerName::try_from(config.host.as_str()).is_ok(),
        "MQTT 主机应为域名或 IP，不包含协议或端口"
    );
    ensure!(config.port != 0, "MQTT 端口不能为 0");
    ensure!(
        valid_mqtt_text(&config.client_id) && !config.client_id.trim().is_empty(),
        "MQTT 客户端 ID 不能为空、包含控制字符或超出长度限制"
    );
    ensure!(
        valid_mqtt_text(&config.topic_prefix)
            && !config.topic_prefix.starts_with('$')
            && !config.topic_prefix.contains(['+', '#'])
            && config
                .topic_prefix
                .split('/')
                .all(|level| !level.trim().is_empty()),
        "MQTT 主题前缀不能包含空层级、通配符、控制字符或以 $ 开头"
    );
    ensure!(
        (10..=86_400_000).contains(&config.publish_interval_ms),
        "MQTT 发布间隔须在 10 到 86400000 毫秒之间"
    );
    if !config.tls {
        ensure!(
            config.host.eq_ignore_ascii_case("localhost")
                || config
                    .host
                    .parse::<IpAddr>()
                    .is_ok_and(|host| host.is_loopback()),
            "明文 MQTT 仅允许连接本机回环地址"
        );
        ensure!(
            config.username.is_none() && config.password_env.is_none(),
            "使用 MQTT 用户名和密码时必须启用 TLS"
        );
    }
    match (&config.username, &config.password_env) {
        (Some(username), Some(password_env)) => {
            ensure!(
                valid_mqtt_text(username) && !username.trim().is_empty(),
                "MQTT 用户名不能为空、包含控制字符或超出长度限制"
            );
            ensure!(valid_env_name(password_env), "MQTT 密码环境变量名无效");
        }
        (None, None) => {}
        _ => anyhow::bail!("MQTT 用户名与密码环境变量名须同时填写"),
    }
    Ok(())
}

pub(super) fn mqtt_options(config: &MqttConfig) -> Result<MqttOptions> {
    validate_config(config)?;
    // Resolve the plaintext `localhost` form locally instead of trusting DNS or the hosts file.
    let host = if !config.tls && config.host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else {
        &config.host
    };
    let mut options = MqttOptions::new(&config.client_id, host, config.port);
    options
        .set_clean_session(true)
        .set_keep_alive(Duration::from_secs(15))
        .set_max_packet_size(MAX_INCOMING_PACKET_BYTES, MAX_OUTGOING_PACKET_BYTES);
    if let (Some(username), Some(password_env)) = (&config.username, &config.password_env) {
        // Return only the variable name if resolution fails. Never report a credential value.
        let password = env::var(password_env)
            .ok()
            .with_context(|| format!("MQTT 密码环境变量 {password_env} 未设置或内容不是 UTF-8"))?;
        ensure!(
            !password.is_empty() && password.len() <= usize::from(u16::MAX),
            "MQTT 密码环境变量内容为空或超出长度限制"
        );
        options.set_credentials(username, password);
    }
    if config.tls {
        options.set_transport(tls_transport()?);
    }
    Ok(options)
}

fn tls_transport() -> Result<Transport> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    ensure!(!roots.is_empty(), "未能加载 MQTT TLS 所需的系统信任根证书");
    // Select the provider here so this endpoint does not depend on process-wide initialization.
    let client =
        ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(Transport::tls_with_config(client.into()))
}

fn valid_mqtt_text(text: &str) -> bool {
    text.len() <= usize::from(u16::MAX)
        && text.chars().all(|character| {
            let code_point = u32::from(character);
            !character.is_control()
                && !(0xfdd0..=0xfdef).contains(&code_point)
                && (code_point & 0xffff) < 0xfffe
        })
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first == b'_' || first.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}
