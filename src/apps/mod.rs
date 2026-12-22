//! Every app lives in its own folder here and is switched on in `client.toml`.
//! This file is the only place that connects them to the rest of the program.

pub mod staff;

use crate::auth::Role;
use crate::config::Config;
use crate::db::Writer;
use crate::error::Result;
use crate::{alerts, App};
use axum::Router;

pub fn create_tables(w: &Writer) -> Result<()> {
    staff::create_tables(w)?;
    Ok(())
}

pub fn routes(config: &Config) -> Router<App> {
    let mut router = Router::new();
    if config.apps.staff {
        router = router.merge(staff::routes());
    }
    if config.apps.use_alerts() {
        router = router.merge(alerts::routes());
    }
    router
}

/// Menu entries of the enabled apps: address, label and the role that sees it.
/// The first one a person may see is their start page.
pub fn menu(config: &Config) -> Vec<(&'static str, &'static str, Role)> {
    let mut menu = Vec::new();
    if config.apps.staff {
        menu.extend(staff::MENU);
    }
    if config.apps.use_alerts() {
        menu.push(alerts::MENU);
    }
    menu
}

