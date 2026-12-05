//! CasaOS Compose template resolver, pre-install schema extractor,
//! compatibility classifier, safe policy builder, and port conflict detector.
//!
//! Default AppData conventions follow CasaOS (`/DATA/AppData/<app_id>` and
//! `/DATA` folders) so migrations and new installs behave consistently without
//! breaking existing CasaOS data layouts.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    config::Config,
    docker::{
        compose::{self, ComposePolicy},
        DockerManager,
    },
    error::{AppError, AppResult},
};

use super::yaml;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityStatus {
    Supported,
    RequiresOverride,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatibilityReport {
    pub status: CompatibilityStatus,
    pub reasons: Vec<String>,
    pub requested_host_network: bool,
    pub requested_caps: Vec<String>,
    pub requested_devices: Vec<String>,
    pub requested_bind_roots: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplatePort {
    pub service: String,
    pub host_port: String,
    pub container_port: String,
    pub protocol: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateVolume {
    pub service: String,
    pub source: String,
    pub target: String,
    pub read_only: bool,
    pub kind: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateEnv {
    pub service: String,
    pub key: String,
    pub value: String,
    pub secret: bool,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallSchema {
    pub app_id: String,
    pub main_service: String,
    pub project_name: String,
    pub default_appdata_dir: String,
    pub ports: Vec<TemplatePort>,
    pub volumes: Vec<TemplateVolume>,
    pub env: Vec<TemplateEnv>,
    pub compatibility: CompatibilityReport,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortOverride {
    pub service: String,
    pub container_port: String,
    pub host_port: String,
    pub protocol: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeOverride {
    pub service: String,
    pub target: String,
    pub source: String,
    pub read_only: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvOverride {
    pub service: String,
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub secret: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallOverrides {
    pub appdata_dir: Option<String>,
    pub project_name: Option<String>,
    #[serde(default)]
    pub ports: Vec<PortOverride>,
    #[serde(default)]
    pub volumes: Vec<VolumeOverride>,
    #[serde(default)]
    pub env: Vec<EnvOverride>,
    #[serde(default)]
    pub approve_overrides: bool,
}

#[derive(Debug, Clone)]
pub struct RenderedInstallPlan {
    pub project_name: String,
    pub appdata_dir: String,
    pub compose_yaml: String,
    pub env_entries: Vec<(String, String, bool)>,
    pub policy: ComposePolicy,
    pub compatibility: CompatibilityReport,
    pub host_ports: Vec<u16>,
    pub webui_port: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortConflict {
    pub port: u16,
    pub protocol: String,
    pub owner: String,
}

const DANGEROUS_CAPS: &[&str] = &[
    "ALL",
    "SYS_ADMIN",
    "SYS_PTRACE",
    "SYS_MODULE",
    "SYS_RAWIO",
    "SYS_BOOT",
    "SYS_TIME",
    "DAC_READ_SEARCH",
    "DAC_OVERRIDE",
];

pub fn normalize_app_id(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches(['-', '_']).to_string();
    if trimmed.is_empty() {
        "casa-app".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

pub fn default_appdata_dir(app_id: &str) -> String {
    format!("/DATA/AppData/{}", normalize_app_id(app_id))
}

pub fn host_timezone() -> String {
    if let Ok(tz) = std::fs::read_to_string("/etc/timezone") {
        let trimmed = tz.trim();
        if !trimmed.is_empty() && !trimmed.contains('\n') {
            return trimmed.to_string();
        }
    }
    "UTC".to_string()
}

pub fn substitute_casa_vars(input: &str, app_id: &str, appdata_dir: &str, tz: &str) -> String {
    let norm_id = normalize_app_id(app_id);
    // Replace `$AppID` inside `/DATA/AppData/$AppID/...` first if custom appdata_dir is used.
    let prefix_a = "/DATA/AppData/$AppID";
    let prefix_b = "/DATA/AppData/${AppID}";
    let mut s = input
        .replace(prefix_a, appdata_dir)
        .replace(prefix_b, appdata_dir);
    for (pat, val) in [
        ("${AppID}", norm_id.as_str()),
        ("$AppID", norm_id.as_str()),
        ("${APP_ID}", norm_id.as_str()),
        ("$APP_ID", norm_id.as_str()),
        ("${DATA}", "/DATA"),
        ("$DATA", "/DATA"),
        ("${PUID}", "1000"),
        ("$PUID", "1000"),
        ("${PGID}", "1000"),
        ("$PGID", "1000"),
        ("${TZ}", tz),
        ("$TZ", tz),
    ] {
        s = s.replace(pat, val);
    }
    s
}

fn is_secret_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "PASSWORD",
        "PASSWD",
        "PASS",
        "SECRET",
        "TOKEN",
        "API_KEY",
        "APIKEY",
        "PRIVATE_KEY",
        "AUTH_KEY",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

fn localized_desc(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.trim().to_string();
    }
    if let Some(map) = v.as_object() {
        for key in ["en_us", "en_US", "en", "default"] {
            if let Some(s) = map.get(key).and_then(Value::as_str) {
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            }
        }
        for val in map.values() {
            if let Some(s) = val.as_str() {
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            }
        }
    }
    String::new()
}

fn casa_descriptions(service: &Value, section: &str, key_field: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(arr) = service
        .get("x-casaos")
        .and_then(|x| x.get(section))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for item in arr {
        let key = match item.get(key_field) {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        let desc = localized_desc(item.get("description"));
        if !key.is_empty() && !desc.is_empty() {
            out.insert(key, desc);
        }
    }
    out
}

fn parse_port_entry(entry: &Value) -> Option<(String, String, String)> {
    match entry {
        Value::String(s) => {
            // Formats: "8080:80/tcp", "8080:80", "127.0.0.1:8080:80/tcp", "[::]:8080:80", "80"
            let (base, proto) = match s.rsplit_once('/') {
                Some((b, p)) => (b, p.to_ascii_lowercase()),
                None => (s.as_str(), "tcp".to_string()),
            };
            if base.starts_with('[') {
                let bracket_end = base.find(']')?;
                let rest = base.get(bracket_end + 1..)?.strip_prefix(':')?;
                let parts: Vec<&str> = rest.split(':').collect();
                return match parts.len() {
                    1 => Some((
                        parts[0].trim().to_string(),
                        parts[0].trim().to_string(),
                        proto,
                    )),
                    2 => Some((
                        parts[0].trim().to_string(),
                        parts[1].trim().to_string(),
                        proto,
                    )),
                    _ => None,
                };
            }
            let parts: Vec<&str> = base.split(':').collect();
            match parts.len() {
                1 => Some((
                    parts[0].trim().to_string(),
                    parts[0].trim().to_string(),
                    proto,
                )),
                2 => Some((
                    parts[0].trim().to_string(),
                    parts[1].trim().to_string(),
                    proto,
                )),
                3 => Some((
                    parts[1].trim().to_string(),
                    parts[2].trim().to_string(),
                    proto,
                )),
                _ => None,
            }
        }
        Value::Object(obj) => {
            let target = match obj.get("target") {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(Value::Number(n)) => n.to_string(),
                _ => return None,
            };
            let published = match obj.get("published") {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(Value::Number(n)) => n.to_string(),
                _ => target.clone(),
            };
            let protocol = obj
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("tcp")
                .trim()
                .to_ascii_lowercase();
            Some((published, target, protocol))
        }
        _ => None,
    }
}

fn parse_volume_entry(entry: &Value) -> Option<(String, String, bool, String)> {
    match entry {
        Value::String(s) => {
            let parts: Vec<&str> = s.split(':').collect();
            if parts.len() < 2 {
                return None;
            }
            let source = parts[0].trim().to_string();
            let target = parts[1].trim().to_string();
            let ro = parts
                .get(2)
                .map(|m| m.split(',').any(|f| f.trim() == "ro"))
                .unwrap_or(false);
            let kind =
                if source.starts_with('/') || source.starts_with('$') || source.starts_with('.') {
                    "bind".to_string()
                } else {
                    "volume".to_string()
                };
            Some((source, target, ro, kind))
        }
        Value::Object(obj) => {
            let kind = obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("bind")
                .trim()
                .to_string();
            let source = obj
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let target = obj
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let ro = obj
                .get("read_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if target.is_empty() {
                return None;
            }
            Some((source, target, ro, kind))
        }
        _ => None,
    }
}

fn parse_env_entries(env_val: Option<&Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    match env_val {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    if let Some((k, v)) = s.split_once('=') {
                        out.push((k.trim().to_string(), v.to_string()));
                    } else if !s.trim().is_empty() {
                        out.push((s.trim().to_string(), String::new()));
                    }
                }
            }
        }
        Some(Value::Object(map)) => {
            for (k, v) in map {
                let val_str = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                out.push((k.clone(), val_str));
            }
        }
        _ => {}
    }
    out
}

/// Extract pre-install form fields and compatibility assessment from a CasaOS
/// Compose template.
pub fn extract_install_schema(compose_yaml: &str, raw_app_id: &str) -> AppResult<InstallSchema> {
    let doc = yaml::parse_yaml(compose_yaml)
        .map_err(|e| AppError::bad_request(format!("invalid compose template: {e}")))?;
    let services = doc
        .get("services")
        .and_then(Value::as_object)
        .ok_or_else(|| AppError::bad_request("compose template has no services"))?;
    if services.is_empty() {
        return Err(AppError::bad_request(
            "compose template defines no services",
        ));
    }

    let app_id = doc
        .get("name")
        .and_then(Value::as_str)
        .map(normalize_app_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| normalize_app_id(raw_app_id));
    let appdata_dir = default_appdata_dir(&app_id);
    let tz = host_timezone();

    let main_service = doc
        .get("x-casaos")
        .and_then(|x| x.get("main"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && services.contains_key(*s))
        .map(str::to_string)
        .unwrap_or_else(|| services.keys().next().cloned().unwrap_or_default());

    let mut ports = Vec::new();
    let mut volumes = Vec::new();
    let mut env = Vec::new();

    let mut unsupported_reasons = Vec::new();
    let mut override_reasons = Vec::new();
    let mut requested_host_network = false;
    let mut requested_caps = BTreeSet::new();
    let mut requested_devices = BTreeSet::new();
    let mut requested_bind_roots = BTreeSet::new();

    for (svc_name, svc) in services {
        let port_descs = casa_descriptions(svc, "ports", "container");
        let vol_descs = casa_descriptions(svc, "volumes", "container");
        let env_descs = casa_descriptions(svc, "envs", "container");

        if svc
            .get("privileged")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            unsupported_reasons.push(format!("service '{svc_name}' requires privileged: true"));
        }
        if svc.get("build").is_some() {
            unsupported_reasons.push(format!(
                "service '{svc_name}' requires a local Docker build"
            ));
        }
        if svc.get("env_file").is_some()
            || svc.get("extends").is_some()
            || svc.get("volumes_from").is_some()
        {
            unsupported_reasons.push(format!(
                "service '{svc_name}' uses env_file/extends/volumes_from which cannot be safely sandboxed"
            ));
        }
        if svc.get("pid").is_some() {
            unsupported_reasons.push(format!("service '{svc_name}' sets host PID namespace"));
        }
        if let Some(net_mode) = svc.get("network_mode").and_then(Value::as_str) {
            if net_mode == "host" {
                requested_host_network = true;
                override_reasons.push(format!("service '{svc_name}' requests host network mode"));
            } else if !matches!(net_mode, "bridge" | "none") {
                unsupported_reasons.push(format!(
                    "service '{svc_name}' uses unsupported network_mode '{net_mode}'"
                ));
            }
        }
        if let Some(caps) = svc.get("cap_add").and_then(Value::as_array) {
            for cap in caps.iter().filter_map(Value::as_str) {
                let upper = cap.trim().to_ascii_uppercase();
                let norm = upper.strip_prefix("CAP_").unwrap_or(&upper);
                if DANGEROUS_CAPS.contains(&norm) {
                    unsupported_reasons.push(format!(
                        "service '{svc_name}' requires dangerous capability '{cap}'"
                    ));
                } else {
                    requested_caps.insert(norm.to_string());
                    override_reasons
                        .push(format!("service '{svc_name}' requests capability '{norm}'"));
                }
            }
        }
        if let Some(devs) = svc.get("devices").and_then(Value::as_array) {
            for dev in devs {
                let src = match dev {
                    Value::String(s) => s.split(':').next().unwrap_or("").trim(),
                    Value::Object(obj) => obj
                        .get("source")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim(),
                    _ => "",
                };
                if !src.is_empty() {
                    if compose::is_safe_device_path(src) {
                        requested_devices.insert(src.to_string());
                        override_reasons.push(format!(
                            "service '{svc_name}' requests device pass-through '{src}'"
                        ));
                    } else {
                        unsupported_reasons.push(format!(
                            "service '{svc_name}' requests restricted device '{src}'"
                        ));
                    }
                }
            }
        }

        if let Some(arr) = svc.get("ports").and_then(Value::as_array) {
            for p in arr {
                if let Some((host_port, container_port, protocol)) = parse_port_entry(p) {
                    let description = port_descs.get(&container_port).cloned().unwrap_or_default();
                    ports.push(TemplatePort {
                        service: svc_name.clone(),
                        host_port,
                        container_port,
                        protocol,
                        description,
                    });
                } else {
                    unsupported_reasons.push(format!(
                        "service '{svc_name}' has an unsupported port specification: {p}"
                    ));
                }
            }
        }

        if let Some(arr) = svc.get("volumes").and_then(Value::as_array) {
            for v in arr {
                if let Some((raw_src, target, read_only, kind)) = parse_volume_entry(v) {
                    let resolved_src = substitute_casa_vars(&raw_src, &app_id, &appdata_dir, &tz);
                    let resolved_target = substitute_casa_vars(&target, &app_id, &appdata_dir, &tz);
                    if kind == "bind" {
                        let p = Path::new(&resolved_src);
                        if resolved_src.contains("docker.sock")
                            || resolved_src.contains("secret.key")
                        {
                            unsupported_reasons.push(format!(
                                "service '{svc_name}' mounts host Docker socket or secret ({resolved_src})"
                            ));
                        } else if !compose::is_safe_policy_root(p) {
                            unsupported_reasons.push(format!(
                                "service '{svc_name}' mounts restricted system directory '{resolved_src}'"
                            ));
                        } else {
                            requested_bind_roots.insert(resolved_src.clone());
                            if !resolved_src.starts_with(&appdata_dir) {
                                override_reasons.push(format!(
                                    "service '{svc_name}' mounts shared host directory '{resolved_src}'"
                                ));
                            }
                        }
                    }
                    let description = vol_descs.get(&resolved_target).cloned().unwrap_or_default();
                    volumes.push(TemplateVolume {
                        service: svc_name.clone(),
                        source: resolved_src,
                        target: resolved_target,
                        read_only,
                        kind,
                        description,
                    });
                }
            }
        }

        for (k, v) in parse_env_entries(svc.get("environment")) {
            let resolved_v = substitute_casa_vars(&v, &app_id, &appdata_dir, &tz);
            let description = env_descs.get(&k).cloned().unwrap_or_default();
            env.push(TemplateEnv {
                service: svc_name.clone(),
                secret: is_secret_key(&k),
                key: k,
                value: resolved_v,
                description,
            });
        }
    }

    let status = if !unsupported_reasons.is_empty() {
        CompatibilityStatus::Unsupported
    } else if !override_reasons.is_empty() {
        CompatibilityStatus::RequiresOverride
    } else {
        CompatibilityStatus::Supported
    };

    let mut reasons = unsupported_reasons;
    reasons.extend(override_reasons);

    Ok(InstallSchema {
        app_id: app_id.clone(),
        main_service,
        project_name: app_id,
        default_appdata_dir: appdata_dir,
        ports,
        volumes,
        env,
        compatibility: CompatibilityReport {
            status,
            reasons,
            requested_host_network,
            requested_caps: requested_caps.into_iter().collect(),
            requested_devices: requested_devices.into_iter().collect(),
            requested_bind_roots: requested_bind_roots.into_iter().collect(),
        },
    })
}

/// Render a CasaOS Compose template into a safe, RAST-validated Compose file,
/// encrypted-ready `.env` entries, and a scoped [`ComposePolicy`].
pub fn render_install_plan(
    compose_yaml: &str,
    raw_app_id: &str,
    overrides: &InstallOverrides,
) -> AppResult<RenderedInstallPlan> {
    let schema = extract_install_schema(compose_yaml, raw_app_id)?;
    if schema.compatibility.status == CompatibilityStatus::Unsupported {
        return Err(AppError::bad_request(format!(
            "this app template is not supported yet: {}",
            schema.compatibility.reasons.join("; ")
        )));
    }
    if schema.compatibility.status == CompatibilityStatus::RequiresOverride
        && !overrides.approve_overrides
    {
        return Err(AppError::bad_request(format!(
            "admin override confirmation required: {}",
            schema.compatibility.reasons.join("; ")
        )));
    }

    let app_id = schema.app_id.clone();
    let appdata_dir = overrides
        .appdata_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| schema.default_appdata_dir.clone());
    if !compose::is_safe_policy_root(Path::new(&appdata_dir)) {
        return Err(AppError::bad_request(
            "appdataDir must be a safe non-system absolute directory",
        ));
    }

    let project_name = overrides
        .project_name
        .as_deref()
        .map(normalize_app_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| schema.project_name.clone());

    let tz = host_timezone();
    let mut doc = yaml::parse_yaml(compose_yaml)
        .map_err(|e| AppError::bad_request(format!("invalid compose template: {e}")))?;

    let mut env_entries: Vec<(String, String, bool)> = Vec::new();
    let mut env_seen = BTreeSet::new();
    let mut allowed_bind_roots = BTreeSet::new();
    allowed_bind_roots.insert(PathBuf::from(&appdata_dir));
    let mut host_ports = Vec::new();
    let mut webui_port: Option<String> = None;

    if let Some(root_obj) = doc.as_object_mut() {
        root_obj.remove("x-casaos");
        root_obj.insert("name".to_string(), Value::String(project_name.clone()));

        if let Some(services) = root_obj.get_mut("services").and_then(Value::as_object_mut) {
            for (svc_name, svc_val) in services.iter_mut() {
                let Some(svc_obj) = svc_val.as_object_mut() else {
                    continue;
                };
                svc_obj.remove("x-casaos");

                // Ports
                if let Some(Value::Array(port_arr)) = svc_obj.get_mut("ports") {
                    let mut new_ports = Vec::new();
                    for item in port_arr.iter() {
                        if let Some((orig_host, target, proto)) = parse_port_entry(item) {
                            let ov = overrides
                                .ports
                                .iter()
                                .find(|p| p.service == *svc_name && p.container_port == target);
                            let host = ov
                                .map(|p| p.host_port.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .unwrap_or(orig_host);
                            let final_proto = ov
                                .and_then(|p| p.protocol.as_deref())
                                .map(|s| s.trim().to_ascii_lowercase())
                                .filter(|s| !s.is_empty())
                                .unwrap_or(proto);
                            if let Ok(port_num) = host.parse::<u16>() {
                                host_ports.push(port_num);
                            }
                            if svc_name == &schema.main_service && webui_port.is_none() {
                                webui_port = Some(host.clone());
                            }
                            new_ports.push(Value::String(format!("{host}:{target}/{final_proto}")));
                        }
                    }
                    *port_arr = new_ports;
                }

                // Volumes
                if let Some(Value::Array(vol_arr)) = svc_obj.get_mut("volumes") {
                    let mut new_vols = Vec::new();
                    for item in vol_arr.iter() {
                        if let Some((raw_src, raw_target, orig_ro, kind)) = parse_volume_entry(item)
                        {
                            let target =
                                substitute_casa_vars(&raw_target, &app_id, &appdata_dir, &tz);
                            let ov = overrides
                                .volumes
                                .iter()
                                .find(|v| v.service == *svc_name && v.target == target);
                            let source = ov
                                .map(|v| v.source.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| {
                                    substitute_casa_vars(&raw_src, &app_id, &appdata_dir, &tz)
                                });
                            let ro = ov.and_then(|v| v.read_only).unwrap_or(orig_ro);
                            if kind == "bind" {
                                let p = Path::new(&source);
                                if !compose::is_safe_policy_root(p) {
                                    return Err(AppError::bad_request(format!(
                                        "bind mount source '{source}' is not an allowed directory"
                                    )));
                                }
                                allowed_bind_roots.insert(p.to_path_buf());
                            }
                            let mut spec = Map::new();
                            spec.insert("type".into(), Value::String(kind));
                            spec.insert("source".into(), Value::String(source));
                            spec.insert("target".into(), Value::String(target));
                            if ro {
                                spec.insert("read_only".into(), Value::Bool(true));
                            }
                            new_vols.push(Value::Object(spec));
                        }
                    }
                    *vol_arr = new_vols;
                }

                // Environment -> extract into `.env` + reference `${KEY}` in compose
                let parsed_envs = parse_env_entries(svc_obj.get("environment"));
                if !parsed_envs.is_empty() || overrides.env.iter().any(|e| e.service == *svc_name) {
                    let mut svc_env_map = Map::new();
                    for (k, v) in parsed_envs {
                        let ov = overrides
                            .env
                            .iter()
                            .find(|e| e.service == *svc_name && e.key == k);
                        let val = ov.map(|e| e.value.clone()).unwrap_or_else(|| {
                            substitute_casa_vars(&v, &app_id, &appdata_dir, &tz)
                        });
                        let secret = ov.map(|e| e.secret).unwrap_or_else(|| is_secret_key(&k));
                        if env_seen.insert(k.clone()) {
                            env_entries.push((k.clone(), val, secret));
                        }
                        svc_env_map.insert(k.clone(), Value::String(format!("${{{k}}}")));
                    }
                    for ov in overrides.env.iter().filter(|e| e.service == *svc_name) {
                        if env_seen.insert(ov.key.clone()) {
                            env_entries.push((ov.key.clone(), ov.value.clone(), ov.secret));
                        }
                        svc_env_map
                            .entry(ov.key.clone())
                            .or_insert_with(|| Value::String(format!("${{{}}}", ov.key)));
                    }
                    svc_obj.insert("environment".into(), Value::Object(svc_env_map));
                }
            }
        }
    }

    // Render clean YAML so both `compose::check_compose_text` and `docker compose` accept it.
    let rendered_yaml = value_to_yaml(&doc);

    let policy = ComposePolicy {
        allowed_bind_roots: allowed_bind_roots.into_iter().collect(),
        allow_host_network: schema.compatibility.requested_host_network,
        allowed_caps: schema.compatibility.requested_caps.clone(),
        allowed_devices: schema.compatibility.requested_devices.clone(),
    };
    compose::validate_policy(&policy).map_err(AppError::bad_request)?;
    compose::check_compose_text(&rendered_yaml, &project_name).map_err(AppError::bad_request)?;

    Ok(RenderedInstallPlan {
        project_name,
        appdata_dir,
        compose_yaml: rendered_yaml,
        env_entries,
        policy,
        compatibility: schema.compatibility,
        host_ports,
        webui_port,
    })
}

#[derive(Debug, Clone, Default)]
pub struct AdoptionMetadata {
    pub title: String,
    pub icon_url: String,
    pub category: String,
    pub scheme: String,
    pub index_path: String,
    pub port: Option<u16>,
}

/// Extract display metadata only; never return the raw x-casaos document,
/// which can contain examples of credentials and environment defaults.
pub fn adoption_metadata(compose_yaml: &str) -> AppResult<AdoptionMetadata> {
    let doc = yaml::parse_yaml(compose_yaml)
        .map_err(|_| AppError::bad_request("invalid adoption Compose document"))?;
    let metadata = &doc["x-casaos"];
    let literal = |key: &str| {
        metadata
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.contains('$') && !text.chars().any(char::is_control))
            .unwrap_or_default()
            .to_string()
    };
    let port = metadata
        .get("port_map")
        .and_then(|value| {
            value
                .as_str()
                .and_then(|text| text.parse::<u16>().ok())
                .or_else(|| value.as_u64().and_then(|number| u16::try_from(number).ok()))
        })
        .filter(|port| *port != 0);
    Ok(AdoptionMetadata {
        title: localized_desc(metadata.get("title")),
        icon_url: literal("icon"),
        category: literal("category"),
        scheme: literal("scheme"),
        index_path: literal("index"),
        port,
    })
}

/// Resolve only CasaOS AppID tokens in bind sources. Adoption must not guess
/// host environment values or reuse install-time defaults/ID normalization.
fn resolve_adoption_bind_source(source: &str, app_dir: &Path) -> AppResult<String> {
    let invalid = || AppError::bad_request("unresolved or unsafe adoption bind source");
    if !source.contains('$') {
        return Ok(source.to_string());
    }
    let app_id = app_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| crate::host_storage::protocol::valid_casaos_app_name(s))
        .ok_or_else(invalid)?;
    let mut resolved = String::new();
    let mut rest = source;
    while let Some(index) = rest.find('$') {
        resolved.push_str(&rest[..index]);
        rest = &rest[index..];
        if let Some(tail) = rest.strip_prefix("${AppID}") {
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("$AppID") {
            // `$AppID_SUFFIX` is a different variable, not an AppID prefix.
            if tail.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
                return Err(invalid());
            }
            rest = tail;
        } else {
            return Err(invalid());
        }
        resolved.push_str(app_id);
    }
    resolved.push_str(rest);
    if (!Path::new(&resolved).is_absolute() && !resolved.starts_with('.'))
        || Path::new(&resolved)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(invalid());
    }
    Ok(resolved)
}

/// A deliberately conservative adoption planner. Unlike store installation it
/// never normalizes project names, ports, container names or named volumes.
/// Only bind-source AppID tokens are resolved from the original app directory;
/// the resolved document still passes all literal-path and sandbox checks.
/// Values are kept out of the saved Compose document and all imported values
/// are encrypted, including keys that do not look like passwords.
pub fn prepare_adoption(
    compose_yaml: &str,
    dotenv: &str,
    app_dir: &Path,
    approve_overrides: bool,
) -> AppResult<RenderedInstallPlan> {
    let invalid = || {
        AppError::bad_request("adoption requires a literal Compose project name and fully resolved paths; review the original configuration first")
    };
    if !app_dir.is_absolute()
        || app_dir
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(invalid());
    }
    let mut variables = BTreeMap::new();
    for line in dotenv.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, raw) = line
            .strip_prefix("export ")
            .unwrap_or(line)
            .split_once('=')
            .ok_or_else(|| {
                AppError::bad_request(
                    "unsupported .env syntax; adoption does not guess environment values",
                )
            })?;
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .enumerate()
                .all(|(i, c)| c.is_ascii_alphabetic() || c == '_' || (i > 0 && c.is_ascii_digit()))
        {
            return Err(AppError::bad_request("invalid .env key"));
        }
        let raw = raw.trim();
        let value = match raw.as_bytes() {
            [b'\'', .., b'\''] | [b'"', .., b'"'] => &raw[1..raw.len() - 1],
            _ => raw,
        };
        // Refuse expansion, escape and inline-comment ambiguities rather than
        // silently changing credentials when Compose reads the staged .env.
        if value.contains(['$', '\\', '\'', '"', '\0', '#']) {
            return Err(AppError::bad_request(
                "unsupported .env value syntax; explicit environment review required",
            ));
        }
        variables.insert(key.to_string(), value.to_string());
    }
    let mut doc = yaml::parse_yaml(compose_yaml)
        .map_err(|_| AppError::bad_request("invalid adoption Compose document"))?;
    let project = doc
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?
        .to_string();
    crate::docker::protocol::validate_project_name(&project).map_err(|_| invalid())?;
    let mut env_entries = Vec::new();
    let services = doc
        .get_mut("services")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| AppError::bad_request("Compose services are required"))?;
    for (service_index, (_name, service)) in services.iter_mut().enumerate() {
        let service = service.as_object_mut().ok_or_else(invalid)?;
        let mut environment = BTreeMap::new();
        if let Some(files) = service.remove("env_file") {
            let valid = files.as_str() == Some(".env")
                || files
                    .as_array()
                    .is_some_and(|a| a.len() == 1 && a[0].as_str() == Some(".env"));
            if !valid {
                return Err(AppError::bad_request(
                    "adoption currently supports only env_file: .env",
                ));
            }
            environment.extend(variables.clone());
        }
        if let Some(original) = service.remove("environment") {
            let entries: Vec<(String, Value)> = match original {
                Value::Object(map) => map.into_iter().collect(),
                Value::Array(items) => items
                    .into_iter()
                    .map(|item| {
                        let text = item.as_str().ok_or_else(invalid)?;
                        Ok(match text.split_once('=') {
                            Some((key, value)) => {
                                (key.to_string(), Value::String(value.to_string()))
                            }
                            None => (text.to_string(), Value::Null),
                        })
                    })
                    .collect::<AppResult<_>>()?,
                _ => return Err(invalid()),
            };
            for (key, value) in entries {
                let text = match value {
                    Value::Null => variables.get(&key).cloned().ok_or_else(|| {
                        AppError::bad_request("environment depends on an unknown host variable")
                    })?,
                    Value::String(value) => {
                        if let Some(reference) =
                            value.strip_prefix("${").and_then(|v| v.strip_suffix('}'))
                        {
                            variables.get(reference).cloned().ok_or_else(|| {
                                AppError::bad_request("unresolved environment reference")
                            })?
                        } else if value.contains('$') {
                            return Err(AppError::bad_request(
                                "unsupported environment interpolation; explicit review required",
                            ));
                        } else {
                            value
                        }
                    }
                    Value::Bool(v) => v.to_string(),
                    Value::Number(v) => v.to_string(),
                    _ => return Err(invalid()),
                };
                environment.insert(key, text);
            }
        }
        let mut references = Map::new();
        for (index, (key, value)) in environment.into_iter().enumerate() {
            let stored_key = format!("RAST_ADOPT_{service_index}_{index}");
            references.insert(key, Value::String(format!("${{{stored_key}}}")));
            env_entries.push((stored_key, value, true));
        }
        if !references.is_empty() {
            service.insert("environment".into(), Value::Object(references));
        }
        service.remove("x-casaos");
        if let Some(volumes) = service.get_mut("volumes").and_then(Value::as_array_mut) {
            for volume in volumes {
                if let Some((source, _target, _read_only, kind)) = parse_volume_entry(volume) {
                    if kind != "bind" {
                        continue;
                    }
                    let mut resolved = resolve_adoption_bind_source(&source, app_dir)?;
                    if resolved.starts_with('.') {
                        // Relative sources would otherwise resolve under RAST's
                        // staging directory, not the original AppData directory.
                        if Path::new(&resolved)
                            .components()
                            .any(|c| matches!(c, std::path::Component::ParentDir))
                        {
                            return Err(invalid());
                        }
                        resolved = app_dir.join(&resolved).to_string_lossy().into_owned();
                    }
                    if resolved != source {
                        match volume {
                            Value::String(text) => {
                                // Preserve all original mount flags, not just ro.
                                let suffix = text.split_once(':').ok_or_else(invalid)?.1;
                                *text = format!("{resolved}:{suffix}");
                            }
                            Value::Object(map) => {
                                map.insert("source".into(), Value::String(resolved));
                            }
                            _ => return Err(invalid()),
                        }
                    }
                }
            }
        }
    }
    doc.as_object_mut().ok_or_else(invalid)?.remove("x-casaos");
    // Interpolation outside environment could change mounts, identities or ports
    // after policy review. Reject it instead of using the install-time defaults.
    let mut structural = doc.clone();
    if let Some(services) = structural
        .get_mut("services")
        .and_then(Value::as_object_mut)
    {
        for service in services.values_mut() {
            if let Some(map) = service.as_object_mut() {
                map.remove("environment");
            }
        }
    }
    if structural.to_string().contains('$') {
        return Err(invalid());
    }
    let rendered = value_to_yaml(&doc);
    let schema = extract_install_schema(&rendered, &project)?;
    if schema.compatibility.status == CompatibilityStatus::Unsupported {
        return Err(AppError::bad_request(
            "Compose features are not supported for safe adoption",
        ));
    }
    if schema.compatibility.status == CompatibilityStatus::RequiresOverride && !approve_overrides {
        return Err(AppError::bad_request(
            "admin override confirmation required",
        ));
    }
    let policy = ComposePolicy {
        allowed_bind_roots: schema
            .compatibility
            .requested_bind_roots
            .iter()
            .map(PathBuf::from)
            .collect(),
        allow_host_network: schema.compatibility.requested_host_network,
        allowed_caps: schema.compatibility.requested_caps.clone(),
        allowed_devices: schema.compatibility.requested_devices.clone(),
    };
    compose::validate_policy(&policy)
        .map_err(|_| AppError::bad_request("unsafe adoption policy"))?;
    compose::check_compose_text(&rendered, &project)
        .map_err(|_| AppError::bad_request("unsupported adoption Compose configuration"))?;
    Ok(RenderedInstallPlan {
        project_name: project,
        appdata_dir: app_dir.to_string_lossy().into_owned(),
        compose_yaml: rendered,
        env_entries,
        policy,
        host_ports: schema
            .ports
            .iter()
            .filter_map(|p| p.host_port.parse().ok())
            .collect(),
        webui_port: schema.ports.first().map(|p| p.host_port.clone()),
        compatibility: schema.compatibility,
    })
}

#[cfg(test)]
mod adoption_tests {
    use super::*;

    #[test]
    fn adoption_preserves_identity_mount_flags_and_service_scoped_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let compose = r#"
name: original_project
services:
  web:
    image: alpine:3
    container_name: CasaOS-Original
    ports:
      - "127.0.0.1:8181:80/tcp"
    volumes:
      - ./data:/config:ro,z
      - original_volume:/shared
    env_file: .env
    environment:
      PASSWORD: ${PASSWORD}
      IDENTICAL_KEY: web-value
  database:
    image: alpine:3
    environment:
      IDENTICAL_KEY: db-value
volumes:
  original_volume: {}
"#;
        let plan =
            prepare_adoption(compose, "PASSWORD=never-show-this\n", dir.path(), true).unwrap();
        assert_eq!(plan.project_name, "original_project");
        assert_eq!(plan.appdata_dir, dir.path().to_string_lossy());
        let doc = yaml::parse_yaml(&plan.compose_yaml).unwrap();
        assert_eq!(doc["services"]["web"]["container_name"], "CasaOS-Original");
        assert_eq!(doc["services"]["web"]["ports"][0], "127.0.0.1:8181:80/tcp");
        assert!(doc["services"]["web"]["volumes"][0]
            .as_str()
            .unwrap()
            .ends_with("data:/config:ro,z"));
        assert_eq!(
            doc["services"]["web"]["volumes"][1],
            "original_volume:/shared"
        );
        assert!(!plan.compose_yaml.contains("never-show-this"));
        assert!(!plan.compose_yaml.contains("web-value"));
        assert!(!plan.compose_yaml.contains("db-value"));
        assert!(!plan.compose_yaml.contains("env_file"));
        assert!(plan.env_entries.iter().all(|(_, _, secret)| *secret));
        assert!(plan
            .env_entries
            .iter()
            .any(|(_, v, _)| v == "never-show-this"));
        assert_ne!(
            doc["services"]["web"]["environment"]["IDENTICAL_KEY"],
            doc["services"]["database"]["environment"]["IDENTICAL_KEY"]
        );
        compose::check_compose_text(&plan.compose_yaml, &plan.project_name).unwrap();
    }

    #[test]
    fn adoption_resolves_only_casaos_appid_in_bind_sources() {
        // The directory identity, not a normalized/truncated project name or
        // host/.env variable, is the CasaOS AppID.
        let dir = Path::new("/DATA/AppData/casa-app");
        let relative = dir.join("./casa-app/data").to_string_lossy().into_owned();
        for (source, expected) in [
            ("/DATA/AppData/$AppID/data", "/DATA/AppData/casa-app/data"),
            ("/DATA/AppData/${AppID}/data", "/DATA/AppData/casa-app/data"),
            ("./$AppID/data", relative.as_str()),
            ("./${AppID}/data", relative.as_str()),
        ] {
            let compose = format!(
                "name: different-project\nservices:\n  web:\n    image: alpine\n    volumes:\n      - type: bind\n        source: {source}\n        target: /config\n        read_only: true\n        bind:\n          create_host_path: false\n      - {source}:/short:ro,z\n"
            );
            let plan = prepare_adoption(&compose, "AppID=wrong-id", dir, true).unwrap();
            let doc = yaml::parse_yaml(&plan.compose_yaml).unwrap();
            let volumes = &doc["services"]["web"]["volumes"];
            assert_eq!(volumes[0]["source"], expected);
            assert_eq!(volumes[0]["read_only"], true);
            assert_eq!(volumes[0]["bind"]["create_host_path"], false);
            assert_eq!(volumes[1], format!("{expected}:/short:ro,z"));
            assert_eq!(plan.project_name, "different-project");
        }
    }

    #[test]
    fn adoption_resolved_appid_keeps_restricted_mounts_unsupported() {
        // Minimal structural reproductions of the native alist and dockhand
        // blockers. Resolving AppID must not turn metadata adoption into a
        // way to grant system roots or daemon sockets to managed apps.
        for restricted in [
            "/",
            "/var/run/docker.sock",
            "/etc",
            "/proc",
            "/etc/${AppID}",
            "/var/run/${AppID}/docker.sock",
        ] {
            let compose = format!(
                "name: casa-app\nservices:\n  web:\n    image: alpine\n    volumes:\n      - /DATA/AppData/$AppID/data:/data\n      - {restricted}:/host\n"
            );
            let error = prepare_adoption(
                &compose,
                "",
                Path::new("/var/lib/casaos/apps/casa-app"),
                true,
            )
            .unwrap_err();
            assert!(error
                .to_string()
                .contains("Compose features are not supported for safe adoption"));
        }
    }

    #[test]
    fn adoption_appid_does_not_normalize_directory_identity_or_auto_approve() {
        let id = format!("Mixed.ID_{}", "a".repeat(60));
        let dir = Path::new("/var/lib/casaos/apps").join(&id);
        let compose = "name: literal-project\nservices:\n  web:\n    image: alpine\n    volumes:\n      - /DATA/AppData/${AppID}/data:/config\n";
        assert!(prepare_adoption(compose, "", &dir, false).is_err());
        let plan = prepare_adoption(compose, "", &dir, true).unwrap();
        let doc = yaml::parse_yaml(&plan.compose_yaml).unwrap();
        assert_eq!(
            doc["services"]["web"]["volumes"][0],
            format!("/DATA/AppData/{id}/data:/config")
        );
        assert_eq!(plan.project_name, "literal-project");
    }

    #[test]
    fn adoption_appid_does_not_bypass_interpolation_or_mount_policy() {
        let dir = Path::new("/var/lib/casaos/apps/casa-app");
        for source in [
            "/DATA/AppData/$AppID_SUFFIX/data",
            "/DATA/AppData/${AppID:-other}/data",
            "/DATA/AppData/$$AppID/data",
            "/DATA/AppData/$UNKNOWN/data",
            "/DATA/AppData/${AppID}/$UNKNOWN",
            "/DATA/AppData/$APP_ID/data",
            "/DATA/AppData/$AppID/../other",
            "./${AppID}/../other",
            "/var/run/docker.sock",
            "/",
        ] {
            let compose = format!(
                "name: casa-app\nservices:\n  web:\n    image: alpine\n    volumes:\n      - type: bind\n        source: {source}\n        target: /config\n"
            );
            assert!(
                prepare_adoption(&compose, "", dir, true).is_err(),
                "{source}"
            );
        }
        for field in [
            "ports: [\"$AppID:80\"]",
            "environment: {TZ: $TZ}",
            "command: $AppID",
            "volumes: [\"/DATA/AppData/casa-app:/etc/$AppID\"]",
        ] {
            let compose =
                format!("name: casa-app\nservices:\n  web:\n    image: alpine\n    {field}\n");
            assert!(
                prepare_adoption(&compose, "", dir, true).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn adoption_refuses_ambiguous_identity_paths_environment_and_unsafe_features() {
        let dir = tempfile::tempdir().unwrap();
        for source in [
            "services:\n  web:\n    image: alpine\n",
            "name: ProjectToNormalize\nservices:\n  web:\n    image: alpine\n",
            "name: original\nservices:\n  web:\n    image: alpine\n    env_file: /etc/passwd\n",
            "name: original\nservices:\n  web:\n    image: alpine\n    volumes:\n      - ../data:/data\n",
            "name: original\nservices:\n  web:\n    image: alpine\n    ports:\n      - ${PORT}:80\n",
            "name: original\nservices:\n  web:\n    image: alpine\n    environment:\n      - UNKNOWN_HOST_VALUE\n",
            "name: original\nservices:\n  web:\n    image: alpine\n    privileged: true\n",
        ] {
            assert!(prepare_adoption(source, "", dir.path(), true).is_err());
        }
        let source = "name: original\nservices:\n  web:\n    image: alpine\n";
        for dotenv in [
            "TOKEN=${HOST_SECRET}",
            "TOKEN=abc # comment",
            "TOKEN=\"unterminated",
            "not-an-assignment",
        ] {
            assert!(prepare_adoption(source, dotenv, dir.path(), true).is_err());
        }
    }
}

/// Check whether any requested host ports conflict with RAST's bind port or
/// currently running Docker containers.
pub async fn detect_port_conflicts(
    config: &Config,
    docker: &DockerManager,
    ports: &[u16],
) -> Vec<PortConflict> {
    if ports.is_empty() {
        return Vec::new();
    }
    let containers_payload = docker.all_containers().await.ok();
    collect_port_conflicts(config.bind.port(), containers_payload.as_ref(), ports)
}

fn collect_port_conflicts(
    rast_port: u16,
    containers_payload: Option<&Value>,
    ports: &[u16],
) -> Vec<PortConflict> {
    let mut conflicts = Vec::new();
    if ports.is_empty() {
        return conflicts;
    }
    let wanted: BTreeSet<u16> = ports.iter().copied().collect();
    let mut seen: BTreeSet<(u16, String, String)> = BTreeSet::new();

    let mut push_conflict = |port: u16, protocol: &str, owner: String| {
        if wanted.contains(&port) {
            let proto = protocol.trim().to_ascii_lowercase();
            let proto = if proto.is_empty() {
                "tcp".to_string()
            } else {
                proto
            };
            if seen.insert((port, proto.clone(), owner.clone())) {
                conflicts.push(PortConflict {
                    port,
                    protocol: proto,
                    owner,
                });
            }
        }
    };

    push_conflict(rast_port, "tcp", "RAST web server".into());

    let containers = match containers_payload {
        Some(Value::Object(map)) => map.get("items").and_then(Value::as_array),
        Some(Value::Array(items)) => Some(items),
        _ => None,
    };
    if let Some(containers) = containers {
        for c in containers {
            let name = c
                .get("names")
                .or_else(|| c.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("docker container")
                .to_string();
            match c.get("ports") {
                Some(Value::Array(port_objs)) => {
                    for entry in port_objs {
                        if let Some(host_port) = entry
                            .get("hostPort")
                            .and_then(Value::as_u64)
                            .and_then(|p| u16::try_from(p).ok())
                        {
                            let proto = entry
                                .get("protocol")
                                .and_then(Value::as_str)
                                .unwrap_or("tcp");
                            push_conflict(host_port, proto, name.clone());
                        }
                    }
                }
                Some(Value::String(ports_str)) => {
                    for segment in ports_str.split(',') {
                        let seg = segment.trim();
                        if let Some((host_side, _)) = seg.split_once("->") {
                            if let Some((_, p)) = host_side.rsplit_once(':') {
                                if let Ok(port_num) = p.parse::<u16>() {
                                    let proto = if seg.contains("/udp") { "udp" } else { "tcp" };
                                    push_conflict(port_num, proto, name.clone());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    conflicts
}

/// Deterministic YAML serializer for normalized `serde_json::Value` trees.
pub fn value_to_yaml(val: &Value) -> String {
    let mut out = String::new();
    write_yaml_value(val, 0, &mut out);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn write_yaml_value(val: &Value, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    match val {
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}\n");
                return;
            }
            for (k, v) in map {
                out.push_str(&pad);
                out.push_str(&yaml_key(k));
                out.push(':');
                match v {
                    Value::Object(m) if !m.is_empty() => {
                        out.push('\n');
                        write_yaml_value(v, indent + 2, out);
                    }
                    Value::Array(a) if !a.is_empty() => {
                        out.push('\n');
                        write_yaml_value(v, indent + 2, out);
                    }
                    _ => {
                        out.push(' ');
                        out.push_str(&yaml_scalar(v));
                        out.push('\n');
                    }
                }
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]\n");
                return;
            }
            for item in arr {
                out.push_str(&pad);
                match item {
                    Value::Object(m) if !m.is_empty() => {
                        out.push_str("- ");
                        let mut first = true;
                        let child_pad = " ".repeat(indent + 2);
                        for (k, v) in m {
                            if !first {
                                out.push_str(&child_pad);
                            }
                            first = false;
                            out.push_str(&yaml_key(k));
                            out.push(':');
                            match v {
                                Value::Object(cm) if !cm.is_empty() => {
                                    out.push('\n');
                                    write_yaml_value(v, indent + 4, out);
                                }
                                Value::Array(ca) if !ca.is_empty() => {
                                    out.push('\n');
                                    write_yaml_value(v, indent + 4, out);
                                }
                                _ => {
                                    out.push(' ');
                                    out.push_str(&yaml_scalar(v));
                                    out.push('\n');
                                }
                            }
                        }
                    }
                    Value::Array(a) if !a.is_empty() => {
                        out.push_str("-\n");
                        write_yaml_value(item, indent + 2, out);
                    }
                    _ => {
                        out.push_str("- ");
                        out.push_str(&yaml_scalar(item));
                        out.push('\n');
                    }
                }
            }
        }
        _ => {
            out.push_str(&yaml_scalar(val));
            out.push('\n');
        }
    }
}

fn yaml_key(k: &str) -> String {
    if !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        k.to_string()
    } else {
        serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\""))
    }
}

fn yaml_scalar(val: &Value) -> String {
    match val {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")),
        Value::Array(_) => "[]".into(),
        Value::Object(_) => "{}".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_casaos_vars_and_marks_secrets() {
        let yaml = r#"
name: alist
services:
  alist:
    image: xhofe/alist:v3.28.0
    ports:
      - target: 5244
        published: "5244"
        protocol: tcp
    volumes:
      - type: bind
        source: /DATA/AppData/$AppID/data
        target: /opt/alist/data
    environment:
      - PUID=$PUID
      - ADMIN_PASSWORD=changeme
    x-casaos:
      ports:
        - container: "5244"
          description:
            en_us: WebUI Port
x-casaos:
  main: alist
  port_map: "5244"
"#;
        let schema = extract_install_schema(yaml, "alist").unwrap();
        assert_eq!(schema.default_appdata_dir, "/DATA/AppData/alist");
        assert_eq!(schema.compatibility.status, CompatibilityStatus::Supported);
        assert_eq!(schema.volumes[0].source, "/DATA/AppData/alist/data");
        assert_eq!(schema.ports[0].description, "WebUI Port");
        assert!(schema
            .env
            .iter()
            .any(|e| e.key == "ADMIN_PASSWORD" && e.secret));
        assert!(schema
            .env
            .iter()
            .any(|e| e.key == "PUID" && e.value == "1000" && !e.secret));
    }

    #[test]
    fn classifies_host_network_as_requires_override_and_privileged_as_unsupported() {
        let host_net_yaml = r#"
services:
  adguard:
    image: adguard/adguardhome:latest
    network_mode: host
    volumes:
      - /DATA/AppData/$AppID/conf:/opt/adguardhome/conf
"#;
        let schema = extract_install_schema(host_net_yaml, "adguard").unwrap();
        assert_eq!(
            schema.compatibility.status,
            CompatibilityStatus::RequiresOverride
        );
        assert!(schema.compatibility.requested_host_network);

        // Rendering without approve_overrides fails.
        assert!(
            render_install_plan(host_net_yaml, "adguard", &InstallOverrides::default()).is_err()
        );
        // Rendering with approve_overrides succeeds and enables allow_host_network in policy.
        let plan = render_install_plan(
            host_net_yaml,
            "adguard",
            &InstallOverrides {
                approve_overrides: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(plan.policy.allow_host_network);

        let priv_yaml = r#"
services:
  bad:
    image: alpine
    privileged: true
"#;
        let bad = extract_install_schema(priv_yaml, "bad").unwrap();
        assert_eq!(bad.compatibility.status, CompatibilityStatus::Unsupported);
        assert!(render_install_plan(
            priv_yaml,
            "bad",
            &InstallOverrides {
                approve_overrides: true,
                ..Default::default()
            }
        )
        .is_err());
    }

    #[test]
    fn renders_valid_compose_and_scoped_policy() {
        let yaml = r#"
name: karakeep
services:
  web:
    image: ghcr.io/karakeep-app/karakeep:latest
    ports:
      - "3000:3000"
    volumes:
      - /DATA/AppData/$AppID/data:/data
    environment:
      - NEXTAUTH_SECRET=supersecret
"#;
        let plan = render_install_plan(
            yaml,
            "karakeep",
            &InstallOverrides {
                ports: vec![PortOverride {
                    service: "web".into(),
                    container_port: "3000".into(),
                    host_port: "3100".into(),
                    protocol: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(plan.appdata_dir, "/DATA/AppData/karakeep");
        assert_eq!(plan.host_ports, vec![3100]);
        assert!(plan
            .env_entries
            .iter()
            .any(|(k, v, sec)| k == "NEXTAUTH_SECRET" && v == "supersecret" && *sec));
        assert!(plan
            .policy
            .allowed_bind_roots
            .contains(&PathBuf::from("/DATA/AppData/karakeep")));
        assert!(compose::check_compose_text(&plan.compose_yaml, &plan.project_name).is_ok());
        let parsed = yaml::parse_yaml(&plan.compose_yaml).unwrap();
        assert_eq!(parsed["services"]["web"]["ports"][0], "3100:3000/tcp");
    }

    #[test]
    fn detects_port_conflicts_against_rast_and_docker_items_payload() {
        let payload = serde_json::json!({
            "items": [
                {
                    "name": "alist",
                    "ports": [
                        {"containerPort": 5244, "hostPort": 5244, "protocol": "tcp"},
                        {"containerPort": 5244, "hostPort": 5244, "protocol": "tcp"}
                    ]
                },
                {
                    "name": "adguard",
                    "ports": [
                        {"containerPort": 53, "hostPort": 53, "protocol": "udp"}
                    ]
                }
            ]
        });

        let conflicts = collect_port_conflicts(8080, Some(&payload), &[8080, 5244, 53, 9999]);
        assert_eq!(conflicts.len(), 3);
        assert_eq!(conflicts[0].port, 8080);
        assert_eq!(conflicts[0].owner, "RAST web server");
        assert_eq!(conflicts[1].port, 5244);
        assert_eq!(conflicts[1].owner, "alist");
        assert_eq!(conflicts[1].protocol, "tcp");
        assert_eq!(conflicts[2].port, 53);
        assert_eq!(conflicts[2].owner, "adguard");
        assert_eq!(conflicts[2].protocol, "udp");
    }

    #[test]
    fn parses_bracketed_ipv6_ports_and_rejects_malformed() {
        assert_eq!(
            parse_port_entry(&Value::String("[::]:8080:80".into())),
            Some(("8080".into(), "80".into(), "tcp".into()))
        );
        assert_eq!(
            parse_port_entry(&Value::String("[::]:8080:80/udp".into())),
            Some(("8080".into(), "80".into(), "udp".into()))
        );
        assert_eq!(
            parse_port_entry(&Value::String("[::1]:9090:90".into())),
            Some(("9090".into(), "90".into(), "tcp".into()))
        );
        assert_eq!(
            parse_port_entry(&Value::String("[2001:db8::1]:7000:70".into())),
            Some(("7000".into(), "70".into(), "tcp".into()))
        );

        let yaml = r#"
name: bad-port
services:
  web:
    image: nginx:alpine
    ports:
      - "[::]:8080:80:too:many"
"#;
        let schema = extract_install_schema(yaml, "bad-port").unwrap();
        assert_eq!(
            schema.compatibility.status,
            CompatibilityStatus::Unsupported
        );
        assert!(schema
            .compatibility
            .reasons
            .iter()
            .any(|r| r.contains("unsupported port specification")));
    }
}
