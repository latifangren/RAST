//! Read-only metadata mapping for root-private native CasaOS Compose sources.

use std::path::Path;

use crate::{
    casaos_store::{template, yaml},
    error::{AppError, AppResult},
};

use super::{
    casaos::{self, ComposeMapping},
    client::{HelperError, StorageHelperClient},
    protocol,
};

/// Reuse the helper's bounded, no-follow source reader. Never relax native file
/// permissions or stage credentials to make the unprivileged worker read them.
pub(crate) async fn native_mapping(
    helper: &StorageHelperClient,
    app: &str,
) -> AppResult<Option<ComposeMapping>> {
    if !protocol::valid_casaos_app_name(app) {
        return Err(AppError::bad_request("invalid CasaOS application name"));
    }
    let source = match helper.casaos_adoption_source(app).await {
        Ok(Some(source)) => source,
        Ok(None) => return Ok(None),
        Err(HelperError::Unavailable(_)) if !casaos::native_adoption_source(app) => {
            return Ok(None)
        }
        Err(HelperError::Failed { code, .. }) if code == "unsafe_casaos_source" => {
            return Err(AppError::bad_request(
                "cannot safely read native CasaOS configuration",
            ));
        }
        Err(_) => {
            return Err(AppError::unavailable(
                "cannot read native CasaOS configuration; check that the RAST storage helper is up to date and running",
            ));
        }
    };
    map_native_source(app, &source).map(Some)
}

pub(crate) fn map_native_source(
    app: &str,
    source: &protocol::CasaosSource,
) -> AppResult<ComposeMapping> {
    if !protocol::valid_casaos_app_name(app) {
        return Err(AppError::bad_request("invalid CasaOS application name"));
    }
    let dir = Path::new(protocol::CASAOS_INSTALL_ROOT).join(app);
    // The existing safe-adoption renderer resolves relative bind sources and
    // extracts environment names without exposing values. It refuses unresolved
    // structural interpolation rather than silently losing a port claim.
    // `true` permits describing override-requiring configuration, not deploying it.
    let plan = template::prepare_adoption(&source.compose, &source.dotenv, &dir, true)
        .map_err(|_| AppError::bad_request("cannot safely map native CasaOS configuration; review its Compose features and interpolation"))?;
    let document = yaml::parse_yaml(&plan.compose_yaml)
        .map_err(|_| AppError::bad_request("cannot safely map native CasaOS configuration"))?;
    let mut mapping = casaos::map_compose(&document, &dir);
    mapping.compose_path = dir
        .join(protocol::CASAOS_NATIVE_COMPOSE_FILENAME)
        .display()
        .to_string();
    Ok(mapping)
}
