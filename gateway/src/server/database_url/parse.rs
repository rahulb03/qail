use crate::config::GatewayConfig;
use crate::error::GatewayError;

use qail_pg::{PoolConfig, TlsConfig};

use super::{gss::apply_gss_provider, parse_bool_query};

fn percent_decode_component(value: &str, label: &str) -> Result<String, GatewayError> {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len()
                || hex_value(bytes[idx + 1]).is_none()
                || hex_value(bytes[idx + 2]).is_none()
            {
                return Err(GatewayError::Config(format!(
                    "Invalid percent encoding in {label}: '%' must be followed by two hex digits"
                )));
            }
            idx += 3;
        } else {
            idx += 1;
        }
    }

    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .map_err(|e| GatewayError::Config(format!("Invalid UTF-8 in {label}: {}", e)))
        .map(std::borrow::Cow::into_owned)
}

pub(super) fn parse_database_url(
    url_str: &str,
    gateway_config: &GatewayConfig,
) -> Result<PoolConfig, GatewayError> {
    use qail_pg::driver::{AuthSettings, ScramChannelBindingMode, TlsMode};

    let url = url::Url::parse(url_str)
        .map_err(|e| GatewayError::Config(format!("Invalid database URL: {}", e)))?;

    let host = url
        .host_str()
        .ok_or_else(|| GatewayError::Config("Missing host in database URL".to_string()))?;

    let port = url.port().unwrap_or(5432);

    let user = if url.username().is_empty() {
        "postgres".to_string()
    } else {
        percent_decode_component(url.username(), "username")?
    };

    let database = percent_decode_component(url.path().trim_start_matches('/'), "database name")?;
    if database.is_empty() {
        return Err(GatewayError::Config(
            "Missing database name in URL".to_string(),
        ));
    }

    let mut config =
        PoolConfig::new(host, port, &user, &database).io_uring(gateway_config.pg_io_uring);

    if let Some(mode) = TlsMode::parse_sslmode(&gateway_config.pg_sslmode) {
        config = config.tls_mode(mode);
    }
    let mut auth_settings: AuthSettings = config.auth_settings;
    if let Some(mode) = ScramChannelBindingMode::parse(&gateway_config.pg_channel_binding) {
        auth_settings.channel_binding = mode;
    }

    if let Some(password) = url.password() {
        let decoded = percent_decode_component(password, "password")?;
        config = config.password(&decoded);
    }

    let mut sslcert_path: Option<String> = None;
    let mut sslkey_path: Option<String> = None;
    let mut gss_provider: Option<String> = None;
    let mut gss_service = "postgres".to_string();
    let mut gss_target: Option<String> = None;

    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "max_connections" => {
                let n = value.parse::<usize>().map_err(|_| {
                    GatewayError::Config(format!("Invalid max_connections value: {}", value))
                })?;
                if n == 0 {
                    return Err(GatewayError::Config(
                        "max_connections must be greater than 0".to_string(),
                    ));
                }
                config = config.max_connections(n);
            }
            "min_connections" => {
                let n = value.parse::<usize>().map_err(|_| {
                    GatewayError::Config(format!("Invalid min_connections value: {}", value))
                })?;
                config = config.min_connections(n);
            }
            "sslmode" => {
                let mode = TlsMode::parse_sslmode(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid sslmode value: {}", value))
                })?;
                if gateway_config.production_strict && mode != TlsMode::Require {
                    return Err(GatewayError::Config(format!(
                        "SECURITY: production_strict=true — URL sslmode='{}' rejected (must be 'require')",
                        value
                    )));
                }
                config = config.tls_mode(mode);
            }
            "sslrootcert" => {
                let ca_pem = std::fs::read(value.as_ref()).map_err(|e| {
                    GatewayError::Config(format!("Failed to read sslrootcert '{}': {}", value, e))
                })?;
                config = config.tls_ca_cert_pem(ca_pem);
            }
            "sslcert" => sslcert_path = Some(value.to_string()),
            "sslkey" => sslkey_path = Some(value.to_string()),
            "channel_binding" => {
                let mode = ScramChannelBindingMode::parse(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid channel_binding value: {}", value))
                })?;
                if gateway_config.production_strict && mode != ScramChannelBindingMode::Require {
                    return Err(GatewayError::Config(format!(
                        "SECURITY: production_strict=true — URL channel_binding='{}' rejected (must be 'require')",
                        value
                    )));
                }
                auth_settings.channel_binding = mode;
            }
            "io_uring" => {
                let enabled = parse_bool_query(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid io_uring value: {}", value))
                })?;
                config = config.io_uring(enabled);
            }
            "auth_scram" => {
                let enabled = parse_bool_query(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid auth_scram value: {}", value))
                })?;
                auth_settings.allow_scram_sha_256 = enabled;
            }
            "auth_md5" => {
                if gateway_config.production_strict {
                    return Err(GatewayError::Config(
                        "SECURITY: production_strict=true — auth_md5 URL param rejected (use SCRAM only)".to_string(),
                    ));
                }
                let enabled = parse_bool_query(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid auth_md5 value: {}", value))
                })?;
                auth_settings.allow_md5_password = enabled;
            }
            "auth_cleartext" => {
                if gateway_config.production_strict {
                    return Err(GatewayError::Config(
                        "SECURITY: production_strict=true — auth_cleartext URL param rejected"
                            .to_string(),
                    ));
                }
                let enabled = parse_bool_query(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid auth_cleartext value: {}", value))
                })?;
                auth_settings.allow_cleartext_password = enabled;
            }
            "auth_kerberos" => {
                let enabled = parse_bool_query(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid auth_kerberos value: {}", value))
                })?;
                auth_settings.allow_kerberos_v5 = enabled;
            }
            "auth_gssapi" => {
                let enabled = parse_bool_query(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid auth_gssapi value: {}", value))
                })?;
                auth_settings.allow_gssapi = enabled;
            }
            "auth_sspi" => {
                let enabled = parse_bool_query(value.as_ref()).ok_or_else(|| {
                    GatewayError::Config(format!("Invalid auth_sspi value: {}", value))
                })?;
                auth_settings.allow_sspi = enabled;
            }
            "auth_mode" => {
                if gateway_config.production_strict
                    && !value.eq_ignore_ascii_case("scram_only")
                    && !value.eq_ignore_ascii_case("gssapi_only")
                {
                    return Err(GatewayError::Config(format!(
                        "SECURITY: production_strict=true — auth_mode='{}' rejected (only scram_only or gssapi_only allowed)",
                        value
                    )));
                }
                if value.eq_ignore_ascii_case("scram_only") {
                    auth_settings = AuthSettings::scram_only();
                } else if value.eq_ignore_ascii_case("gssapi_only") {
                    auth_settings = AuthSettings::gssapi_only();
                } else if value.eq_ignore_ascii_case("default") {
                    // The 1.x "compat" alias was removed in 2.0.
                    auth_settings = AuthSettings::default();
                } else {
                    return Err(GatewayError::Config(format!(
                        "Invalid auth_mode value: {}",
                        value
                    )));
                }
            }
            "gss_provider" => gss_provider = Some(value.to_string()),
