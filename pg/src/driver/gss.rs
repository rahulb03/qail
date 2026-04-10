//! Linux Kerberos/GSS provider for PostgreSQL enterprise auth.
//!
//! This module is intentionally behind `enterprise-gssapi` + Linux cfg.

use super::{EnterpriseAuthMechanism, GssTokenProvider, GssTokenRequest};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Configuration for the built-in Linux Kerberos/GSS token provider.
#[derive(Debug, Clone)]
pub struct LinuxKrb5ProviderConfig {
    /// PostgreSQL service name (defaults to `postgres` in most deployments).
    pub service: String,
    /// PostgreSQL host used for host-based target naming.
    pub host: String,
    /// Optional full GSS host-based target override (e.g. `postgres@db.internal`).
    pub target_name: Option<String>,
}

impl LinuxKrb5ProviderConfig {
    fn target_name(&self) -> Result<String, String> {
        if let Some(target) = self.target_name.as_ref() {
            let target = target.trim();
            if target.is_empty() {
                return Err("LinuxKrb5ProviderConfig.target_name must not be empty".to_string());
            }
            return Ok(target.to_string());
        }

        let service = self.service.trim();
        if service.is_empty() {
            return Err("LinuxKrb5ProviderConfig.service must not be empty".to_string());
        }

        let host = self.host.trim();
        if host.is_empty() {
            return Err("LinuxKrb5ProviderConfig.host must not be empty".to_string());
        }

        Ok(format!("{}@{}", service, host))
    }
}

/// Result of Linux Kerberos environment preflight checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxKrb5PreflightReport {
    /// Resolved GSS host-based target name (`service@host`).
    pub target_name: String,
    /// Non-fatal diagnostics detected during validation.
    pub warnings: Vec<String>,
}

/// Validate Linux Kerberos runtime prerequisites and emit actionable diagnostics.
///
/// This check is intentionally conservative:
/// - hard-fails on invalid explicit paths (`KRB5_CONFIG`, `KRB5CCNAME=FILE:...`, keytabs)
/// - emits warnings when runtime source cannot be validated statically
pub fn linux_krb5_preflight(
    config: &LinuxKrb5ProviderConfig,
) -> Result<LinuxKrb5PreflightReport, String> {
    let target_name = config.target_name()?;
    let mut warnings = Vec::new();

    if let Ok(raw_cfg) = std::env::var("KRB5_CONFIG") {
        let mut found = false;
        for candidate in raw_cfg.split(':').filter(|v| !v.trim().is_empty()) {
            if Path::new(candidate).exists() {
                found = true;
                break;
            }
        }
        if !found {
            return Err(format!(
                "Kerberos preflight failed: KRB5_CONFIG is set but no listed file exists: {}",
                raw_cfg
            ));
        }
    } else if !Path::new("/etc/krb5.conf").exists() {
        warnings.push(
            "Kerberos preflight: /etc/krb5.conf not found and KRB5_CONFIG is unset; relying on system defaults"
                .to_string(),
        );
    }

    let mut explicit_cred_source = false;

    if let Ok(ccache) = std::env::var("KRB5CCNAME") {
        explicit_cred_source = true;
        validate_cache_env("KRB5CCNAME", &ccache, &mut warnings)?;
    }

    for env_name in ["KRB5_CLIENT_KTNAME", "KRB5_KTNAME"] {
        if let Ok(keytab) = std::env::var(env_name) {
            explicit_cred_source = true;
            validate_keytab_env(env_name, &keytab)?;
        }
    }

    if !explicit_cred_source {
        warnings.push(
            "Kerberos preflight: no explicit credential source set (KRB5CCNAME/KRB5_CLIENT_KTNAME/KRB5_KTNAME); relying on default cache discovery"
                .to_string(),
        );
    }

    Ok(LinuxKrb5PreflightReport {
        target_name,
        warnings,
    })
}

/// Wrapper that tracks when a GSS session was last active.
struct TrackedSession {
    session: LinuxKrb5Session,
    last_seen: Instant,
}

// SAFETY: LinuxKrb5Session contains *mut c_void (GSSAPI context handle),
// which is only accessed under a Mutex lock in `linux_krb5_token_provider`.
// The GSS context is never shared across threads without synchronisation.
unsafe impl Send for TrackedSession {}
// SAFETY: Access to the wrapped session is synchronized by the provider Mutex,
// so sharing the tracked session wrapper does not permit unsynchronized GSS use.
unsafe impl Sync for TrackedSession {}

/// Sessions older than this are pruned on every callback entry.
const GSS_SESSION_TTL: Duration = Duration::from_secs(120);

/// Hard cap on concurrent in-flight GSS handshakes.
const GSS_MAX_SESSIONS: usize = 256;

/// Prune sessions older than `GSS_SESSION_TTL`.
fn prune_stale_sessions(sessions: &mut HashMap<u64, TrackedSession>) {
    let now = Instant::now();
    let cutoff = now.checked_sub(GSS_SESSION_TTL).unwrap_or(now);
    sessions.retain(|_, ts| ts.last_seen > cutoff);
}

/// Create a built-in Linux Kerberos provider for PostgreSQL GSS auth flow.
///
/// Requirements:
/// - process has valid Kerberos credentials (ticket cache / keytab)
/// - PostgreSQL server is configured for GSS/Kerberos auth
/// - crate built with `enterprise-gssapi` feature on Linux
pub fn linux_krb5_token_provider(
    config: LinuxKrb5ProviderConfig,
) -> Result<GssTokenProvider, String> {
    let target_name = linux_krb5_preflight(&config)?.target_name;
    let sessions: Arc<Mutex<HashMap<u64, TrackedSession>>> = Arc::new(Mutex::new(HashMap::new()));

    Ok(Arc::new(
        move |request: GssTokenRequest<'_>| -> Result<Vec<u8>, String> {
            match request.mechanism {
                EnterpriseAuthMechanism::KerberosV5 | EnterpriseAuthMechanism::GssApi => {}
                EnterpriseAuthMechanism::Sspi => {
                    return Err(
                    "SSPI is Windows-specific; linux_krb5_token_provider supports Kerberos/GSSAPI only"
                        .to_string(),
                );
                }
            }

            let mut sessions = sessions
                .lock()
                .map_err(|_| "linux_krb5_token_provider session lock poisoned".to_string())?;

            // Prune stale sessions on every entry to bound memory.
            prune_stale_sessions(&mut sessions);

            if request.server_token.is_none() {
                // Fresh handshake start. Drop stale session if it exists.
                sessions.remove(&request.session_id);

                // Enforce max sessions cap after pruning.
                if sessions.len() >= GSS_MAX_SESSIONS {
                    return Err(format!(
                        "GSS session limit reached ({} active); cannot start new handshake",
                        GSS_MAX_SESSIONS
                    ));
                }

                let mut inner = LinuxKrb5Session::new(&target_name, request.mechanism)?;
                let (token, complete) = inner.step(None)?;
                if !complete {
                    sessions.insert(
                        request.session_id,
                        TrackedSession {
                            session: inner,
                            last_seen: Instant::now(),
                        },
                    );
                }
                return Ok(token);
            }

            let mut tracked = sessions.remove(&request.session_id).ok_or_else(|| {
                format!(
                "No active Kerberos session for session_id={} (received GSSContinue before init)",
                request.session_id
            )
            })?;

            if tracked.session.mechanism != request.mechanism {
                return Err(format!(
                    "Kerberos mechanism mismatch for session_id={} (expected {:?}, got {:?})",
                    request.session_id, tracked.session.mechanism, request.mechanism
                ));
            }

            let (token, complete) = tracked.session.step(request.server_token)?;
            if !complete {
                tracked.last_seen = Instant::now();
                sessions.insert(request.session_id, tracked);
            }
            Ok(token)
        },
    ))
}

fn validate_cache_env(env_name: &str, raw: &str, warnings: &mut Vec<String>) -> Result<(), String> {
    if let Some(path) = raw.strip_prefix("FILE:") {
        if path.is_empty() {
            return Err(format!(
                "Kerberos preflight failed: {} uses FILE: but path is empty",
                env_name
            ));
        }
        if !Path::new(path).exists() {
            return Err(format!(
                "Kerberos preflight failed: {} points to missing credential cache file: {}",
                env_name, path
            ));
        }
        return Ok(());
    }

    if let Some(path) = raw.strip_prefix("DIR:") {
        if path.is_empty() {
            return Err(format!(
                "Kerberos preflight failed: {} uses DIR: but path is empty",
                env_name
            ));
        }
        if !Path::new(path).is_dir() {
            return Err(format!(
                "Kerberos preflight failed: {} points to missing credential cache directory: {}",
                env_name, path
            ));
        }
        return Ok(());
    }

    for scheme in ["KEYRING:", "KCM:", "MEMORY:", "API:"] {
        if raw.starts_with(scheme) {
            warnings.push(format!(
                "Kerberos preflight: {} uses {} cache; path validation skipped",
                env_name,
                scheme.trim_end_matches(':')
            ));
            return Ok(());
        }
    }

    if raw.contains(':') {
        warnings.push(format!(
            "Kerberos preflight: {} uses unsupported cache spec '{}'; validation skipped",
            env_name, raw
        ));
        return Ok(());
    }

    if !Path::new(raw).exists() {
        return Err(format!(
            "Kerberos preflight failed: {} points to missing credential cache file: {}",
            env_name, raw
        ));
    }

    Ok(())
}

fn validate_keytab_env(env_name: &str, raw: &str) -> Result<(), String> {
    if let Some(path) = raw.strip_prefix("FILE:") {
        if path.is_empty() {
            return Err(format!(
                "Kerberos preflight failed: {} uses FILE: but path is empty",
                env_name
            ));
        }
        if !Path::new(path).exists() {
            return Err(format!(
                "Kerberos preflight failed: {} points to missing keytab file: {}",
                env_name, path
            ));
        }
        return Ok(());
    }

    if raw.contains(':') {
        return Err(format!(
            "Kerberos preflight failed: {} has unsupported keytab spec '{}'",
            env_name, raw
        ));
    }

    if !Path::new(raw).exists() {
        return Err(format!(
            "Kerberos preflight failed: {} points to missing keytab file: {}",
            env_name, raw
        ));
    }

    Ok(())
}

type OmUint32 = u32;

#[repr(C)]
struct GssOidDesc {
    length: OmUint32,
    elements: *mut c_void,
}

#[repr(C)]
struct GssBufferDesc {
    length: usize,
    value: *mut c_void,
}

type GssOid = *mut GssOidDesc;
type GssName = *mut c_void;
type GssContext = *mut c_void;
type GssCredential = *mut c_void;
type GssChannelBindings = *mut c_void;

const GSS_S_COMPLETE: OmUint32 = 0;
const GSS_S_CONTINUE_NEEDED: OmUint32 = 1;
const GSS_C_GSS_CODE: i32 = 1;
const GSS_C_MECH_CODE: i32 = 2;
const GSS_C_MUTUAL_FLAG: OmUint32 = 0x0000_0002;
const GSS_C_SEQUENCE_FLAG: OmUint32 = 0x0000_0008;
const GSS_C_CONF_FLAG: OmUint32 = 0x0000_0010;

#[link(name = "gssapi_krb5")]
unsafe extern "C" {
    static GSS_C_NT_HOSTBASED_SERVICE: GssOid;

    fn gss_import_name(
        minor_status: *mut OmUint32,
        input_name_buffer: *const GssBufferDesc,
        input_name_type: GssOid,
        output_name: *mut GssName,
    ) -> OmUint32;

    fn gss_release_name(minor_status: *mut OmUint32, input_name: *mut GssName) -> OmUint32;

    fn gss_init_sec_context(
        minor_status: *mut OmUint32,
        initiator_cred_handle: GssCredential,
        context_handle: *mut GssContext,
        target_name: GssName,
        mech_type: GssOid,
        req_flags: OmUint32,
        time_req: OmUint32,
        input_chan_bindings: GssChannelBindings,
        input_token: *const GssBufferDesc,
        actual_mech_type: *mut GssOid,
        output_token: *mut GssBufferDesc,
        ret_flags: *mut OmUint32,
        time_rec: *mut OmUint32,
    ) -> OmUint32;

    fn gss_delete_sec_context(
        minor_status: *mut OmUint32,
        context_handle: *mut GssContext,
        output_token: *mut GssBufferDesc,
    ) -> OmUint32;

    fn gss_release_buffer(minor_status: *mut OmUint32, buffer: *mut GssBufferDesc) -> OmUint32;

    fn gss_display_status(
        minor_status: *mut OmUint32,
        status_value: OmUint32,
        status_type: i32,
        mech_type: GssOid,
        message_context: *mut OmUint32,
        status_string: *mut GssBufferDesc,
    ) -> OmUint32;

    fn gss_wrap(
        minor_status: *mut OmUint32,
        context_handle: GssContext,
        conf_req_flag: i32,
        qop_req: OmUint32,
        input_message_buffer: *const GssBufferDesc,
        conf_state: *mut i32,
        output_message_buffer: *mut GssBufferDesc,
    ) -> OmUint32;

    fn gss_unwrap(
        minor_status: *mut OmUint32,
        context_handle: GssContext,
        input_message_buffer: *const GssBufferDesc,
        output_message_buffer: *mut GssBufferDesc,
        conf_state: *mut i32,
        qop_state: *mut OmUint32,
    ) -> OmUint32;
}

struct LinuxKrb5Session {
    context: GssContext,
    target_name: GssName,
    mechanism: EnterpriseAuthMechanism,
}

impl LinuxKrb5Session {
    fn new(target: &str, mechanism: EnterpriseAuthMechanism) -> Result<Self, String> {
        let mut minor: OmUint32 = 0;
        let mut output_name: GssName = std::ptr::null_mut();
        let input = GssBufferDesc {
            length: target.len(),
            value: target.as_ptr() as *mut c_void,
        };

        // SAFETY: This reads the platform-provided immutable GSS OID symbol.
        let name_type = unsafe { GSS_C_NT_HOSTBASED_SERVICE };
        if name_type.is_null() {
            return Err("GSS_C_NT_HOSTBASED_SERVICE resolved to null pointer".to_string());
        }

        // SAFETY: `input` points to `target` bytes alive for the call, `name_type`
        // was checked for null, and `output_name` is an out-parameter we own.
        let major = unsafe {
            gss_import_name(
                &mut minor,
                &input as *const GssBufferDesc,
                name_type,
                &mut output_name,
            )
        };

        if is_gss_error(major) {
            return Err(format!(
                "gss_import_name failed for target '{}': {}",
                target,
                format_gss_error(major, minor)
            ));
        }

        Ok(Self {
            context: std::ptr::null_mut(),
            target_name: output_name,
            mechanism,
        })
    }

    fn step(&mut self, input_token: Option<&[u8]>) -> Result<(Vec<u8>, bool), String> {
        let mut minor: OmUint32 = 0;
        let mut output = GssBufferDesc {
            length: 0,
            value: std::ptr::null_mut(),
        };
        let mut input = GssBufferDesc {
            length: 0,
            value: std::ptr::null_mut(),
        };

        let input_ptr = if let Some(bytes) = input_token {
            input.length = bytes.len();
            input.value = bytes.as_ptr() as *mut c_void;
            &input as *const GssBufferDesc
        } else {
            std::ptr::null()
        };

        let mut context = self.context;
        // SAFETY: Input/output buffers and context pointers remain valid for the
        // duration of the GSS call; output is released through `take_gss_buffer`.
        let major = unsafe {
            gss_init_sec_context(
                &mut minor,
                std::ptr::null_mut(),
                &mut context,
                self.target_name,
                std::ptr::null_mut(),
                GSS_C_MUTUAL_FLAG | GSS_C_SEQUENCE_FLAG,
                0,
                std::ptr::null_mut(),
                input_ptr,
