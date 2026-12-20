//! Authenticated saves for restart-required runtime configuration groups.

use super::{
    AppError, AppState, CookieJar, Form, HeaderMap, Response, Result, SESSION_COOKIE, State,
    admin_panel_redirect_anchor, require_admin_post_origin_and_csrf, require_admin_session_sid,
};
use crate::config::admin::runtime::RuntimeSection;
use axum::{extract::Path, response::IntoResponse as _};
use std::collections::BTreeMap;

/// Validate and atomically save one complete related configuration group.
pub(in crate::server) async fn update_runtime_settings(
    State(state): State<AppState>,
    Path(section): Path<RuntimeSection>,
    jar: CookieJar,
    headers: HeaderMap,
    secure_context: crate::middleware::SecureCookieContext,
    Form(form): Form<BTreeMap<String, String>>,
) -> Result<Response> {
    require_admin_post_origin_and_csrf(
        &jar,
        &headers,
        secure_context,
        form.get("_csrf").map(String::as_str),
    )?;
    let current_theme = crate::handlers::board::current_theme_from_jar(&jar);
    let session_id = jar
        .get(SESSION_COOKIE)
        .map(|cookie| cookie.value().to_owned());
    crate::middleware::data_access::spawn_blocking(move || -> Result<Response> {
        let conn = state.db.get()?;
        require_admin_session_sid(&conn, session_id.as_deref()).map(|_completed_value| ())?;
        let save_result = crate::config::admin::runtime::save_section(section, &form);
        match save_result {
            Ok(()) => Ok(admin_panel_redirect_anchor(if crate::config::admin::restart_pending().unwrap_or(true) { "Settings saved. Stop and start RustChan using your usual launcher or service manager to apply these changes." } else { "Settings saved. No restart is required for the effective configuration." }, section.key()).into_response()),
            Err(error) => {
                let mut fields = crate::config::admin::runtime::section_snapshot(section).map_err(|snapshot_error| { tracing::warn!(target: "rustchan_cli::server::handlers::admin::settings::runtime", error = %snapshot_error, "operator settings snapshot unavailable"); "unavailable".to_owned() });
                if let Ok(fields) = &mut fields {
                    for field in fields {
                        if let Some(value) = form.get(field.definition.key) { field.input.clone_from(value); }
                    }
                }
                let csrf = form.get("_csrf").map_or("", String::as_str);
                let body = format!("<div class=\"admin-panel\"><p role=\"alert\" class=\"admin-flash flash-error\">No changes saved: {}</p><p><a href=\"/admin/panel#{}\">Return to admin panel</a></p>{}</div>", crate::utils::sanitize::escape_html(&error.to_string()), section.key(), crate::templates::admin::render_runtime_settings(section, &fields, csrf));
                let html = crate::templates::base_layout("Configuration validation", None, &body, csrf, &[], current_theme.as_deref(), None, false, "/admin/panel");
                Ok((axum::http::StatusCode::UNPROCESSABLE_ENTITY, axum::response::Html(html)).into_response())
            }
        }
    }).await.map_err(|error| AppError::Internal(anyhow::anyhow!(error)))?
}
